# Issue #37: move a region as one rigid block

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "`move_region` as a
rigid block move that carries wires, labels and power symbols with the
symbols". Upstream mixelpixx/Konnect#896 and PR mixelpixx/Konnect#934 are
design references only. Nothing is ported.

## Premise as found on this fork (c0f17e35)

- `handle_move_region` (`tools/sch_components.rs`) moves every placed unit,
  power symbols included, whose origin is in the box. Each one is snapped to
  1.27 mm on its own. No-connects follow their pins and junction dots are
  re-judged. Wires, buses, labels, sheets and drawings stay, so a finished
  block comes apart and the call still succeeds.
- Connectivity in KiCad on one sheet comes from two sources: shared positions
  (points on points or on wires) and shared names.

## Scope

In: a new optional argument `include` on `move_region`, `"symbols"` (default,
today's behaviour) or `"all"`. Everything below is about `"all"`.

Out: stretching wires that cross the edge (`move_connected`), live editor
moves, moving between sheets, rotating a block, checking that the block does
not land on top of other symbol bodies.

## Behaviour

1. The box is closed (edges count as inside), and its corners may come in any
   order, as today.
2. What is in the block. The names are the file's own:
   - `symbol`: its origin is inside, as today;
   - `junction`, `no_connect`, `label`, `global_label`, `hierarchical_label`,
     `netclass_flag` (directive label), `text`, `image`: its anchor is inside.
     Text and image extents are not in the file;
   - `wire`, `bus`, `bus_entry`, `sheet`, `rule_area`: all of it is inside;
   - `polyline`, `bezier` (control points), `arc` (true extent), `circle`
     (centre plus and minus radius), `rectangle`, `text_box`, `table` (its
     cells): all of it is inside.
   - No position, never edited: `version`, `generator`, `generator_version`,
     `uuid`, `paper`, `title_block`, `lib_symbols`, `bus_alias`,
     `sheet_instances`, `symbol_instances`, `embedded_fonts`,
     `embedded_files`, `group` (member uuids only).
3. Every position in a block item moves by exactly (`dx`, `dy`): the `at`,
   `xy`, `start`, `mid`, `end` and `center` of the item and of the nodes in it
   (fields, sheet pins, table cells). Sizes, lengths and radii stay. Nothing is
   snapped. All other bytes of the file stay the same.
4. Refused with `plan_blocked`, one reason per item, file untouched:
   - **Unknown geometry**, checked first and for the whole sheet: a top-level
     item kind not in the table; a position that cannot be read, or that lies
     past KiCad's limit, where KiCad loads it somewhere else; a placed symbol
     that cannot be read (its angle included), has no embedded definition, whose definition
     is an `extends` stub or lacks the unit shown, or has a pin that does not parse. A symbol with no
     pins, such as a logo, is fine.
   - **Crossing the edge.** A wire, bus, bus entry, sheet or rule area partly
     inside the box, including a wire that passes through with both ends
     outside. The exact segment is tested, not its bounding box. A sheet or
     rule area around the whole box does not cross it: it stays, and the two
     checks below decide.
   - **Attached to something outside.** Any block item that touches an item
     that stays, where the block is now ("would detach") or where it would
     land ("would touch").
   - **Rule area.** A move that may change whether a rule area covers a
     symbol, sheet, wire, bus, bus entry, label or directive label on the
     other side of the move. See below.
5. Refused with `invalid_argument`: an unknown `include`; a `dx` or `dy` that
   is not a multiple of 0.0001 mm (within 1e-9), KiCad's schematic unit,
   because rounding each item separately could pull a pin off its wire; both
   offsets zero; a position or pin outside KiCad's coordinate range after the
   move.
6. A drawing partly inside the box stays and is listed in `drawings_left`. It
   carries no connection, and a frame around several blocks must not stop one
   block from moving.
7. A box with nothing to move and nothing to refuse writes nothing and returns
   zero counts, as today. Item 4 comes first.

### Why touching is enough to protect the nets

"Touch" is one test for every pair: a connection point of one item equals a
connection point of the other, or lies on its wire or bus, in KiCad's integer
units. Connection points are symbol pins (by body style, and of every unit that
the placement or one of its sheet instances names, because KiCad shows the unit
of the project it has open), wire and bus
ends, both ends of a bus entry, and the anchors of junctions, no-connects,
labels, directive labels and sheet pins.

Sheet instances are the paths in the symbol's `instances` and, for KiCad 6, the
rows of the root sheet's `symbol_instances`. A KiCad 6 child sheet does not hold
that table, so there only the saved unit and fields are known.

The move keeps every contact inside the block and every contact outside it. If
no block item touches an outside item before or after, the set of contacts on
the sheet is the same. Names are not edited, so joins by name are the same too.
So no net changes. This covers what a comparison of pin nets misses: wires with
no pin, buses and their members, markers and directive labels.

The test is stricter than KiCad in two cases. A pin or wire end in the middle
of a wire without a junction dot does not connect, and a wire end on a bus does
not connect without an entry. Both are refused, because the drawing looks
connected and eeschema may add the dot on a later edit.

On a diagonal wire kicad-cli 10.0.8 also connects a label that is slightly off
the line (0.0003 mm along X on a 1:2 slope, not 0.001 mm). A point within
0.0005 mm of a diagonal therefore counts as touching.

### Rule areas

Measured with kicad-cli 10.0.8: a rule area with `(dnp yes)` marks a symbol DNP
when any part of it overlaps the area. That includes a pin tip alone, and the
drawn extent of visible field text (with the field name when `show_name` is on),
not only its anchor. Free text in the library symbol counts too. Hidden fields,
pin names and pin numbers do not.

A pair is allowed when its relation cannot have changed:

- before and after, the area is an axis-aligned rectangle and every connection
  point, a symbol's body box and a sheet's whole rectangle are strictly inside
  it. An item with neither a point nor a box is never "inside"; or
- before and after, the area's bounding box is apart from the item's largest
  possible box. That box holds the pin lines and adds, around each visible field, label or library
  text, a reach of 1.2 font widths per character (plus two) in every direction. Visible text
  with a `${variable}` or a custom font has no known length, so it is never "apart".

Everything else is refused.

## Write and proof of the write

- New modules `tools/sch_block_move.rs` (the plan and the write),
  `sch_block_items.rs` and `sch_block_symbols.rs` (the strict reading). It edits position numbers in the saved
  text through `SexpEdit` on the direct children of `(kicad_sch ...)`. It does
  not use the typed schematic model, which keeps buses, directive labels and
  text boxes as raw nodes and leaves global label fields behind on a move.
- The candidate is parsed again. Every block item must sit at its old place
  plus the offset and every other item must be unchanged, else nothing is
  written.
- Positions are read strictly from each node. The extractors in
  `konnect_sexp::schematic` drop unreadable items or put them at (0, 0).
- New numbers are old + offset through `fmt_mm`, which keeps a saved sixth
  decimal. Positions are compared in KiCad units.
- One `write_schematic_if_unchanged`, which also compares the file after
  writing. A failed or differing reload is `mutation_outcome_uncertain`.

## Response for `"all"`

The fields of today, plus `include`, `dx`, `dy`, `items_moved` (a count per
item kind, such as `{"wire": 4, "symbol": 3}`) and `drawings_left` (kind, uuid).
`junctions_added_count` and `junctions_pruned_count` are 0, because a rigid
move never needs a dot added or removed. `no_connects_moved` lists the markers
with `uuid`, `from` and `to`.

## Decisions taken without asking

| Question | Choice | Why |
|---|---|---|
| Change the default or add an argument? | Add, default unchanged | `move_region` is public; callers re-route after it today |
| Override such as `allow_connectivity_change`? | None | The caller can move the box, or use `"symbols"` |
| Wire crossing the edge: stretch, leave or refuse? | Refuse | Stretching invents a route; leaving disconnects |
| Snap to the 1.27 mm grid? | No | Snapping items apart breaks the block; the caller picks the offset |
| Symbol with a pin outside the box | Moves, unless that pin touches something that stays | The contact test decides it |

## Acceptance tests

Fixture `region_block_kicad10.kicad_sch`, saved by KiCad 10.0.8, holds one of
each item kind in a block plus parts outside it. Its child sheet file
`region_block_child_kicad10.kicad_sch` goes with it.

- A1 The block moves by (dx, dy): every item at old + offset, outside bytes the
  same. Field text, `Intersheetrefs` and sheet pins move too.
- A2 The kicad-cli netlist (components with their DNP and BOM flags, nets with
  their class and pins) is the same before and after; ERC has the same findings
  by type and count. The test is `#[ignore]` and fails without kicad-cli.
- A3 An off-grid offset keeps every pin on its wire.
- A4 Refusals, each with the file byte-identical: wire across the edge, wire
  passing through, bus across, sheet across, outside wire on a pin, landing on
  an outside wire, landing a wire end on an outside pin, landing a bus on a
  bus, symbol into a rule area, pinless sheet out of a rule area, symbol whose
  library text alone reaches a rule area, missing and `extends` library symbol, unknown item kind,
  unreadable label and wire.
- A5 `invalid_argument` for each case in item 5.
- A6 Without `include`, results are as before (existing tests unedited).
- A7 A partly covered rectangle stays and is listed.
- A8 The advertised `include` enum equals the accepted set.
- A9 A failed reload after the write is uncertain.
- A10 For a landing that the guard refuses, a file written with the guard off
  has a different kicad-cli netlist, so the guard protects something real.
- A11 A `bus_alias`, a group partly in the block and a symbol without pins do
  not stop a move. A small move inside a large rule area is allowed.
- Each guard has a negative control that fails a named test.

## Check on real designs

The built server moved every item of all 115 schematics in KiCad 10.0.8's demo
folder (43,879 items). The kicad-cli netlists of its 35 projects were the same
before and after. This is a manual check, not a test in the repository.

## Plan review

A separate architect agent reviewed the first version. Accepted: the closed
item table, `extends` stubs and unreadable pins, allowed moves inside a rule
area, text by anchor, strict position reading, the order of refusals, the exact
edge test, the diagonal tolerance, and (second round) the boxes used for rule
areas. Two points were settled by measurement:

- A refusal for `(locked yes)` was dropped. kicad-cli 10.0.8 cannot load a
  schematic whose symbol or wire carries it.
- New values are old + offset, not `schematic_unit(old) + offset` as proposed.
  That would drop a saved fifth or sixth decimal. The plan check compares in
  KiCad units and refuses if the rounding ever differs.

## Documents

`docs/API_MIGRATIONS.md`, `tool-directory.md`, the tool description, and the
fixture README.
