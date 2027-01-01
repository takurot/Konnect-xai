# Issue #37: edit many tracks and vias in one transaction

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "PCB" item "Bulk apply / delete /
re-net of tracks and vias in one transaction, and a via delete". Upstream
mixelpixx/Konnect#825 and mixelpixx/Konnect#500 are design references only.

## Premise as found on this fork (8a032344)

- `route_trace` and `add_via` add one item per call and need a running KiCad. `delete_trace`
  removes one straight segment. Nothing lists, deletes or re-nets a via or an arc.
- `modify_trace` deletes, then adds, as two undo steps (#249).
- In 30 boards shipped with KiCad 10.0.8, all 64951 segments, 4552 arcs and 10159 vias have a
  `uuid` and exactly one `net` clause: a name in the KiCad 10 format, a bare number before it.

Measured on the PCB Editor 10.0.8 (macOS), on copies of `complex_hierarchy` (371 items) and
`vme-wren` (31024 items):

- **KiCad keeps the KIID that the client gives a new item.**
- **KiCad can undo a re-net by itself.** When a commit is published, copper that is
  connected to a pad, also through other copper, goes back to the net of that pad. Only a via with
  `(free yes)` keeps its own. Moving all 371 items to `GND` succeeded in every response
  and changed nothing. Only a read-back shows it.
- **An item sent back in KiCad's own bytes keeps every clause**, on an update and when it is
  created again after a deletion. Measured with a via with `free`, `tenting`, `covering`,
  `plugging`, `filling`, `capping`, `teardrops`, `padstack`, `remove_unused_layers` and
  `zone_layer_connections`, and a segment and an arc with a solder mask. An item decoded and
  encoded with our bindings loses `free`, `teardrops`, the solder mask layer and its margin,
  because the bindings do not know those fields.
- **KiCad removes a group when its last member is deleted.** An item created again is in no group.
- KiCad builds teardrops again after an update. They are zones without a `uuid`.
- 1500 segments and 1500 vias in one commit took 6 s on the large board; the client waits 30 s
  for one answer.

## Decision: two tools in `pcb_routing` (16 → 18)

| Tool | Access | Arguments |
|---|---|---|
| `list_tracks_and_vias` | read, `board_source` auto/live/saved | `board`, `net_name?`, `layer?`, `type?` (`segment`, `arc`, `via`), `limit?` (1–5000, default 500), `board_source?` |
| `edit_tracks_and_vias` | live first, guarded closed-file fallback | `board`, `expected_routing_revision`, and at least one of `add_tracks`, `add_vias`, `delete`, `set_net` |

One edit tool, because replacing a route is a deletion and an addition that must not come
apart. A via delete is `delete` with one UUID.

```
add_tracks: [{net_name, layer, width, x1, y1, x2, y2}]
add_vias:   [{net_name, x, y, pad_size, drill}]
delete:     [uuid, …]
set_net:    [{net_name, uuids: [uuid, …]}]
```

No item value has a default. Unknown keys are refused, at the top level too: a misspelled
`delete` must not leave half a request. At most 2000 items per call.

`list_tracks_and_vias` gives for each item `uuid`, `type`, `net`, geometry, `locked` and
`edit_blocked` (null, or why it cannot be edited), and for the board `routing_revision`,
`matched`, `count` and `truncated`. A value that cannot be read is null.

Both sources are read as board text by the reader of `delete_zone` (`BoardText`). One planner
checks a request against that text for both, and one comparison checks the result.

### Revision

SHA-256 of the text of all top-level segments, arcs and vias, and of the net table of an older
board, with the prefix `live:` or
`saved:`. One value covers the whole request, so a batch does not need a hash for each item. Any
other change of routing makes it stale. A zone refill does not. A success returns the new
revision, so calls can follow each other. It is required also when a call only adds: a repeated
call is then stale and cannot add twice.

### Refusals, all before any mutation and for the whole call

| Case | Result |
|---|---|
| malformed, missing or unknown argument; no operation; too many items; a UUID named twice | `invalid_argument` naming the field, as `add_tracks[3].width` |
| not a copper layer of the board; equal end points, `width`, `drill` ≤ 0 or `drill` ≥ `pad_size`, after rounding to nm | `invalid_argument` |
| a net that no item of the board has, or an empty one | `invalid_argument` |
| the same new item twice in one request | `invalid_argument` |
| revision differs, or a UUID is not a segment, arc or via of the board | `stale_target` |
| another item has the same UUID | `ambiguous_target` |
| locked, in a locked group at any level, or a member of a generated item (tuning pattern) | `plan_blocked`, naming each item |
| any live edit on KiCad older than 10.0.8 | `unsupported_capability` |
| board older than KiCad 6 and an addition | `invalid_argument`, field `board` |

An added item that the board will still have after the deletions and net changes is not added
again. It is reported with its UUID and `already_present: true`. An item that already has the
requested net is counted in `net_unchanged`. If nothing is left to do, nothing is written and
`changed` is false.

### Closed file

Delete each block with its line and its name in `(members …)`, replace only the `(net …)`
clause, and add new blocks after the last item, in the form of the board's format: `(net "N")`
or `(net 5)`, `uuid` or `tstamp`. Parse the planned text, compare it with the expected tree, then
`write_atomic_if_unchanged`. Every other byte stays.

The comparison covers text only. KiCad may still put copper that is connected to a pad back on the net of
the pad, so a file edit that adds copper or changes a net says so. Teardrops are not rebuilt; if the board has any, the result
says that too.

### Live

1. Read the board text and plan from it. Choose the KIIDs of the new items.
2. In one commit: read the text again and stop as `stale_target` if the board changed; read
   the raw items; then `DeleteItems`, `UpdateItems`,
   `CreateItems`. `UpdateItems` gets KiCad's own bytes with only the field `net` replaced. An
   error drops the commit. KiCad has no conditional commit, so an edit in the moment after the
   second read is not seen before the write, only by step 3.
3. Read the text again and compare. Deleted items are gone, also from `(members …)` of their
   groups, and an emptied group may be gone; edited items differ only in the net; new ones are as
   requested; every other item is the same. Teardrops, zone fills and the order of the items are
   left out.
4. If every difference is the net of an item that this call edited or added, KiCad changed it.
   Then reverse in a second commit, after a check that the board is still as in step 3: delete the
   new items, send the old messages of the edited ones, create the deleted ones from their old
   messages. Read the text once more. If the board is as before, the result is `plan_blocked`. It
   says that the edit was published and reversed, which leaves two undo steps, and what KiCad did.
5. Anything else is `mutation_outcome_uncertain` with the differences and no second commit: another
   difference (it can be the user's own edit), a deleted item that was in a
   group, a failed read, or a
   lost answer to the commit. It names the UUIDs of the new items; the caller has the others.

Nothing after the publication is an error out of the live call, because that is reported as "the
board file was not modified".

### Response

`changed`, `deleted_count`, `net_changed_count`, `net_unchanged_count`, `added_tracks` and
`added_vias` (`{uuid, already_present}` in the order of the request), `routing_revision`,
`removed_from_groups`, `note` (refill the zones, run DRC), `source`, and for a file
edit `fallback_reason` and `warning`.

## Undecided points and the choice made

- **Unknown nets: refused, without an override.** `edit_component` with `create_net` makes one.
- **Locked items: refused, without an override**, as in `delete_zone`.
- **Selection by UUID only.** Selection by net or by position can take an item the caller did not
  see. The list filters by net, layer and type.
- **Through vias only for additions; no new arcs.** The single tools have the same limit. Blind
  vias, microvias and arcs can be deleted and re-netted.
- **No clearance check.** DRC is KiCad's; the result says to run it.
- **KiCad's own net change reverses the whole call.** Keeping a part would be a partial success.
- **A failed re-net leaves two undo steps** in KiCad. Undo then goes through the reversed state.

## Out of scope

Moving a via, blind vias and new arcs, `modify_trace` (#249).

## Tests (Red first)

1. Closed file through the handlers: each operation alone and all in one call give exact bytes
   (LF, CRLF, KiCad 9 form, adversarial net name), group members, chained revisions, a repeat.
2. Each refusal of the table leaves the bytes unchanged, one bad entry in a batch included.
3. Live double that holds board text: one commit with everything; raw unknown fields kept; the board
   changed before the commit; KiCad puts a net back and the reversal works, or does not, or may
   not be tried; another item changed; a grouped item deleted; no read-back; a rejected request; a
   lost answer; old KiCad.
4. The comparison refuses each kind of other change.
5. An ignored live test: on the open board, add, re-net, delete (also from a group), and a re-net
   that KiCad undoes, alone and together with a deletion.

Outside unit tests: the built server over stdio on copies of the demo boards, then kicad-cli
10.0.8 `pcb upgrade --force` and `pcb drc`; the live test on the PCB Editor.

## Documents

`tool-directory.md` and counts (`cargo xtask fix-doc-counts`), `docs/API_MIGRATIONS.md`, the
`kicad-pcb` skill.

## Plan review

One round by a separate architect agent, nine findings, all in the text above: groups in the live
comparison, what a reversal can restore, no reversal of the user's own edits, KiCad's net change
after a file edit, the version check for every live edit, a full second read in the commit, the
words of a reversed result, UUIDs in every uncertain result, and teardrops after a file edit.

## Known limits found while testing

- The closed-file writer refuses a board with a tuning pattern (#320). Four of the demo boards of
  KiCad 10.0.8 have one. The refusal changes nothing, and the open board is not affected.
- An edit on the open board can connect a loose piece of copper to a pad. KiCad then changes the net
  of an item that the request does not name. That is `mutation_outcome_uncertain`, not a success.
