# Issue #37: delete a zone

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "PCB" item "Delete a
zone … Must be revision-bound". The upstream issue and PR (mixelpixx/Konnect#431,
#910) are design references only.

## Premise as found on this fork (a545a6e6)

- `add_zone` / `add_copper_pour` create zones. No tool lists or removes one, so
  a caller has no zone UUID to name either.
- `add_zone` goes to live KiCad first and edits the closed file otherwise, through
  `attempt_ipc_write` (pcb_board.rs). `delete_trace` proves the UUID is a trace
  before `DeleteItems` and reads back after it, but has no revision.
- KiCad demo boards (10.0.8 install, 17 boards with a zone survey):
  - Teardrops are zones: 263 of 267 on RoyalBlue54L, 167 of 168 on
    complex_hierarchy, where they have no `uuid`. KiCad generates them.
  - Rule areas are zones with a `keepout` child. Four on multichannel_mixer are
    members of a `(group …)`.
  - `(locked yes)` occurs on real zones (CM5_MINIMA_3).
- `kicad-cli pcb upgrade --force` accepts a group that names a deleted zone. It
  drops the name, and drops the group when no member is left.

## Decision: two tools in `pcb_board` (14 → 16)

| Tool | Access | Arguments |
|---|---|---|
| `list_zones` | read, `board_source` auto/live/saved | `board`, `board_source?` |
| `delete_zone` | live first, guarded closed-file fallback | `board`, `uuid`, `expected_zone_revision` (all required) |

One module, `tools/pcb_zones.rs`, owns both. Both sources are read as board text
and parsed by one reader: the saved file, or the text KiCad gives for the board it
holds (`SaveDocumentToString`). KiCad's `Zone` message cannot be used: in the
repository's captures from a real KiCad 10 the `locked` field is absent, so a live
lock would be unknown. Data shape: one `ZoneRecord`, and one function decides whether that
zone may be deleted. Both tools use it.

`ZoneRecord`: `uuid` (`uuid`, else the older `tstamp`; null when absent), `kind` (`copper`, `rule_area`,
`graphical`, `teardrop`, `unknown`), `name`, `net` (copper only, else null),
`layers`, `priority`, `locked`, `outline_points_bbox` (extent of the outline's
vertices in mm, null when unreadable), `revision`.

`list_zones` returns every record except teardrops, which are only counted
(`teardrop_count`), and adds `delete_blocked`: null, or the reason the zone
itself cannot be deleted (locked, no UUID, a shared UUID, unknown type). It does
not cover editor state (KiCad open, a lock file), which `delete_zone` checks.

The same reader serves the list, the check before deletion and the readback. A
live reply without text, or text that does not parse as a board, is an error, never
an empty board.

### Revision

SHA-256 of the text of the one `(zone …)` block, prefixed with its source (`live:`
or `saved:`). The `filled_polygon` blocks and the `yes` of `(fill yes` are left
out, because KiCad refills in the background and a refill is not an edit.

It covers the zone, not the board, so deleting several zones from one list works
and an unrelated edit does not force a new list. The file is still protected as
a whole: the write is `write_atomic_if_unchanged`. A live revision never matches
a saved one, so an observation from one source cannot authorise a deletion in
the other. On such a mismatch the error names the source that was used and the
`board_source` to list with.

### Refusals, all before any mutation

| Case | Result |
|---|---|
| missing, empty or non-string `uuid` / `expected_zone_revision`; unknown key; not a `.kicad_pcb` with a `kicad_pcb` root | `invalid_argument` naming the field |
| no board-level zone has the UUID (also a second identical call, and a zone inside a footprint) | `stale_target` |
| the revision differs | `stale_target`, asks for a new `list_zones` |
| another zone or any other board item has the same UUID | `ambiguous_target` |
| locked zone, or a zone in a locked group at any level. Only an absent lock or `(locked no)` counts as unlocked; `(locked yes)`, `(locked)` and a bare `locked` are locked | `plan_blocked`: unlock it in KiCad |
| teardrop | `plan_blocked`: KiCad generates it; change the teardrop settings |
| a zone that names no layer (unknown kind) or has no UUID | `plan_blocked` |
| KiCad answered but refused, was lost after it held the board, or a KiCad lock file exists | the existing `attempt_ipc_write` refusals; the file is not touched |

### Live path

Inside one `attempt_ipc_write` call, bound to the document `find_open_board`
returns: read zones, find the one record, check, `DeleteItems` with that UUID,
read zones again. The second read repeats only while KiCad answers `AS_BUSY`, for
at most 30 s. Success needs the UUID absent.

The closure returns `Ok(Deleted | Refused(kind) | Uncertain(reason))`, because a
plain error is reported as "the board file was not modified". An error stays an
error only when nothing can have changed: everything before `DeleteItems`, a
KiCad status refusal of it, or a request that never reached KiCad. A delivered
request without an answer already has its own class. Anything else after
`DeleteItems` is `Uncertain` and becomes `mutation_outcome_uncertain`.

The check and the deletion are two requests, because KiCad's API has no
conditional delete. An edit made in KiCad in the moment between them is not seen.
One KiCad undo brings the zone back.

KiCad owns group membership there, and the deletion is one KiCad undo step.

### Closed-file path

Read, parse, find the top-level `(zone …)` block by its byte range, check,
remove the block with its line, and remove the UUID from the `(members …)` of any
group. Parse the planned text and compare it with the expected tree (the old tree
without that zone and that member name) before `write_atomic_if_unchanged`. All
other bytes stay.

### Response

`deleted_uuid`, `deleted_type: "zone"`, `zone` (the record before deletion),
`postcondition: "absent_from_zone_readback"`, `removed_from_groups` (closed
file; each with `now_empty`, since KiCad drops an empty group on its next save),
`fill_note`, `source`, and for a file edit `fallback_reason` and `warning`, as
`add_zone` reports them.

## Undecided points and the choice made

- **Refill after deletion: no.** The remaining fills keep their clearances, and a
  live refill is a second undo step the caller did not ask for. But they are not
  recomputed: a lower-priority pour does not grow into the gap, and copper that
  was connected only through the deleted zone is now isolated. `fill_note` says
  to refill and run DRC.
- **By name: no.** Names are optional and not unique. `list_zones` reports them.
- **Locked: refuse, no override.** Both placement planners honour locks.
- **Rule areas: deletable.** Upstream #431 was filed for them. A custom rule in
  `.kicad_dru` that names a deleted area stops matching; not checked here.
- **Batch: no.** One zone per call; per-zone revisions make a loop safe.

## Out of scope

Editing a zone, creating rule areas (a separate #37 item), zones inside
footprints, and deleting teardrops.

## Tests (Red first), `pcb_zones_tests.rs`

1. Closed file, KiCad-authored fixture text: list → delete; every other byte kept
   (LF and CRLF); group member removed; adversarial name `a"(zone b\c`.
2. Each refusal in the table, with the file bytes or the mock's `DeleteItems`
   count unchanged.
3. Live mock: success with readback, stale revision, refill between list and
   delete still matches, readback that still shows the zone, failed readback,
   KiCad rejection leaves the file alone, saved revision used live and the
   reverse, a reply without text, a busy readback that then succeeds.
4. Arguments: schema and direct handler.
5. Ignored live test in `live_kicad_tools.rs`.

Evidence outside unit tests: the built server over stdio on copies of KiCad demo
boards, then kicad-cli 10.0.8 `pcb upgrade --force` and `pcb drc` before and
after. A removed rule area or isolated zone may change only findings that name it;
a removed pour may also leave unconnected items.

## Documents

`tool-directory.md`, generated counts (`cargo xtask fix-doc-counts`),
`docs/API_MIGRATIONS.md`, the `kicad-pcb` skill.

## Plan review

One round by a separate architect agent. It returned nine findings, and all are in
the text above: how uncertain outcomes leave the live call, the strict reader,
older lock and identity syntax, live group locks, the source in the
revision, the scope of `delete_blocked`, waiting out a busy KiCad, the fill note
and emptied groups.

The first implementation read live zones from the `Zone` message. Its tests, which
use captures from a real KiCad, showed that the lock is missing there. Live reads
then moved to the board text, which also answers the locked-group question.
