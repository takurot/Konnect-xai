# Issue #37: write a non-rectangular board outline

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "PCB" item "Non-rectangular
board outline writer". Upstream mixelpixx/Konnect#471 is a design reference only.

## Premise as found on this fork (dc19859f)

- `set_board_size` replaces the outer outline with a rectangle. `add_board_outline`
  appends a rectangle, with optional rounded corners, even on a board that has an
  outline. Nothing writes any other shape.
- The pieces exist: `builders::board_segment` and `board_arc`, `BoardText` (parsed board
  from the file or from KiCad), `live_board::observe` with `board_write_route`,
  `run_commit_recovering_in`, `write_atomic_if_unchanged`.

Measured with kicad-cli 10.0.8 (`pcb drc`, `pcb upgrade --force`, `pcb export gerbers`) on
probe boards:

| Outline | KiCad |
|---|---|
| L shape; line and arc; circle of two arcs | no finding |
| open, crossing itself, a second overlapping outline | `invalid_outline` |
| edge of 141 nm or 707 nm | `invalid_outline`, "very short segment"; 1 µm is accepted |
| arc whose middle point is 10 µm from its start on a 10 mm chord | KiCad mirrors the arc to the other side, on load |
| arc that leaves a corner almost back along the incoming side | `invalid_outline`, crosses itself by 40 nm |
| arc of radius 2500 mm, centre outside ±2147 mm | DRC is clean, but the Gerber has radius 2047 mm |
| arc of radius 2300 mm, centre inside ±2147 mm | DRC is clean, but the Gerber has centre offset -2147.483648 mm |
| 1800 random arcs of radius 0.01 to 1900 mm, loaded and saved | ends exact, often swapped; middle point moved by up to 121 nm |

DRC does not see the two arcs with a wrong Gerber, so it is not enough as a guard.

## Decision: one new tool, `add_board_outline_path`, in `pcb_board` (17 → 18)

Live first, guarded closed-file fallback, as `add_rule_area` does.

| Argument | Rule |
|---|---|
| `board` | a `.kicad_pcb` with a `kicad_pcb` root |
| `points` | 2 to 1000 corners in order, each `{x, y, arc_through?}` in mm |

Each corner starts the edge to the next one, and the last edge returns to the first
corner. So an open outline cannot be written. `arc_through: {x, y}` makes that edge an arc
through that point. Two corners are enough when an edge is an arc (a circle, a D shape).
A last point equal to the first is accepted and dropped. Any other key in a corner is
refused: a misspelled `arc_through` must not become a straight edge.

Data shape: `Outline`, a list of `Edge` (`Line` or `Arc`) in whole nanometres, which only
`Outline::closed` builds from a request. An arc holds its true middle point, calculated
from the point given, since KiCad mirrors an arc whose middle point is near an end.

Code: `tools/outline_path.rs` (geometry, no I/O) and `tools/pcb_outline_path.rs` (tool).
`arc_parameters` and `flatten_arc` of `konnect-sexp` become public.

### Refused before any write (`invalid_argument`, field `points`, naming the edge)

On the rounded values that would be written:

- a coordinate, or the bulge of an arc, outside KiCad's ±2147.48 mm;
- an edge whose ends are closer than 0.01 mm;
- an arc whose three points are on one line, or whose centre or radius is outside KiCad's
  range;
- two neighbouring edges that leave their corner less than 1 degree apart;
- two edges closer than 0.01 mm, which includes every crossing. For neighbouring edges
  the distance near their corner is naturally small, so there a place counts only if its
  distance is also below 0.5 degrees as seen from the corner. Whether neighbours cross a
  second time is calculated on the exact line and circles;
- two edges that form the whole contour with their middles closer than 0.01 mm.

0.01 mm is the distance within which KiCad joins the ends of outline items. Arcs are
compared as chords within 0.001 mm of the arc. An arc that needs more than 2048 chords, or
an outline that needs more than 50000, is refused, which also limits the time of the check.

### An outline that is already there

Every `gr_*` item on `Edge.Cuts` counts, except text and text boxes. Dimensions are not
`gr_*` items and do not count. If these items are exactly the requested edges, in any
order and direction, nothing is written and the result says `already_present: true`. Ends
are compared exactly, and the middle points of arcs within 0.001 mm, since KiCad moves
them (see the table). Anything else is refused as `plan_blocked`, with the number of items
of each kind, and the way out: `delete_graphics` with `layer` and with `types`, so that
text and dimensions stay, first with `dry_run`, then call again. This check comes after the geometry checks, and the
message says that the new outline is valid, so a caller does not delete the old outline
for a shape that is then refused.

A footprint can hold `Edge.Cuts` items too (slots, card edges). They are legitimate
inside a board outline, and only DRC can judge them together. They do not block. The
result names these footprints in `footprints_with_edge_cuts`, and the note then says that
they may cross the outline or already draw one, so DRC must run first.

### Live path

In one call bound to the document: read the board text, check, one
`run_commit_recovering_in` that first asks KiCad again for shapes on `Edge.Cuts` (one drawn
in the meantime is `stale_target`) and then sends one `CreateItems`, read the text again (waiting while KiCad
is busy). A rejected item drops the commit, so KiCad never keeps a part of the outline. An
error of the commit keeps its existing class. After the commit every result is a value,
not an error, since an error could start a file edit. Success needs the `Edge.Cuts` items
read back to be exactly the requested edges. Anything else is `mutation_outcome_uncertain`
with the UUIDs of the new `Edge.Cuts` items.

### Closed-file path

Read, check, insert the items after the last item in KiCad's own layout, with the file's
line ending. Parse the planned text: the old items must be unchanged and the outline must
equal the request. Then `write_atomic_if_unchanged`. Formats before KiCad 8 (20240108) are
refused: they have no `uuid`, so `delete_graphics` could not take the outline away again
by the UUIDs in the response.

### Response

`already_present`, `uuids`, `line_count`, `arc_count`, `bbox` and `width`/`height` in mm,
`footprints_with_edge_cuts`, `note`, `source`, and for a file edit `fallback_reason` and
`warning`. Counts, UUIDs and box come from the items read back. The note says to run DRC,
and to refill zones.

## Undecided points and the choice made

- **New tool, not new arguments of `add_board_outline`.** That tool requires two corners
  and appends. A different argument set with a different rule for an existing outline
  would make one name mean two things.
- **No replace option.** Deleting an outline that may hold cutouts is the caller's
  decision, and `delete_graphics` shows what would go.
- **No cutouts.** One contour only. The issue asks for the outline. Slots and notches at
  the edge are part of the contour.
- **No healing.** Gaps, short edges and crossings are refused, not repaired.
- **No own shapes.** The tool draws the corners it is given. The skill text says to ask
  for a drawing or dimensions of a standard card or enclosure, not to guess them.
- **Line width 0.05 mm,** as the other two outline tools.

## Known limits for the caller, in the tool description

Automatic placement works only with a rectangular outline, and Konnect's Freerouting
export refuses an outline with arcs. Both refuse by themselves already.

## Out of scope

Cutouts, replacing an outline, DXF or SVG import, changing what `add_board_outline` does
on a board with an outline.

## Tests (Red first)

`outline_path_tests.rs`, geometry without a board: accepted shapes (L, circle, D, slot,
card edge with arcs); each refusal at both sides of its limit; 1000 arcs are checked in reasonable time; the middle point is
normalised; equality ignores start, direction and order.

`pcb_outline_path_tests.rs`:

1. Closed file: every old byte kept (LF and CRLF), response equal to what
   the file holds, `delete_graphics` with the UUIDs gives back the first bytes.
2. Same call twice, started elsewhere, reversed.
3. Each refusal with the file unchanged and nothing sent to KiCad: bad arguments, another
   outline, each kind of `Edge.Cuts` item, other documents, old format, lock file.
4. Live mock: success, busy readback, arcs with swapped ends and a moved middle point, rejected item (commit dropped), readback with a
   missing or extra item, failed readback, existing outline only in the live board.

`e2e_kicad.rs` (real kicad-cli): DRC has no `invalid_outline` for a line and arc outline
and has one before it is written; `pcb upgrade --force` keeps the geometry. An ignored
live test in `live_kicad_tools.rs`.

## Documents

`tool-directory.md`, generated counts (`cargo xtask fix-doc-counts`),
`docs/API_MIGRATIONS.md`, the `kicad-pcb` skill.

## Plan review

One round by a separate architect agent, seven findings, all in the text above: the
tolerance for the middle point (measured afterwards), the radius limit (measured), the
note on footprints, `types` in the advice, the chord limits, the rule for neighbouring
edges, and the old formats. For the last one the review proposed to keep KiCad 7 files
with a weaker promise; refusing them is the safer choice.
