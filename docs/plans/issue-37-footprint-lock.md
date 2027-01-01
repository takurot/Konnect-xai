# Issue #37: set or clear a footprint lock

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "PCB" item "Set or clear a
footprint lock". Upstream mixelpixx/Konnect#455 is a design reference only.

## Premise as found on this fork (b9db428a)

- `auto_place_from_schematic` and `refine_placement_force_directed` hold a footprint
  that KiCad has locked, and `edit_footprint_fields` refuses one. No tool sets or
  clears the lock, and no footprint read reports it.
- KiCad 10 writes `(locked yes)` right after the library name and nothing for an
  unlocked footprint. KiCad 7 and older write a bare `locked`. The footprint boolean
  came with format 20231212 (`pcb_io_kicad_sexpr.h`).
- Measured with `kicad-cli pcb upgrade --force` 10.0.8: `(locked yes)`, bare `locked`,
  `(locked)` and `(locked true)` are locked, `(locked no)` is not. Konnect reads
  `(locked)` and `(locked true)` as unlocked today.
- A footprint's lock is its own flag: `FOOTPRINT::IsLocked` does not look at the group,
  unlike zones and tracks. In the same measurement a footprint in a locked group stayed
  without a lock. IPC uses the same function.
- Writing a footprint back over IPC drops `component_classes` and `units`
  (`docs/plans/footprint-field-text.md`). `edit_footprint_fields` refuses such a
  footprint on the live path.

Measured later against the PCB Editor 10.0.8, with this change:

- A pad of a locked footprint reads as locked (`PAD::IsLocked` asks the footprint), but
  KiCad stores the value it is sent as the pad's own lock. An unlock that sends the pads
  back as read would leave each of them locked.
- KiCad sends fields that Konnect's bindings do not know: pad teardrops, embedded files,
  and from 10.0.8 `symbol_units`. Decoding and encoding a footprint again drops them. That
  is what deleted `units`. Sent back as KiCad's own bytes, they stay.
- KiCad builds the teardrops of an edited pad anew, as after any edit.

## Decision: a `locked` argument on `edit_component`

`edit_component` already edits one placed footprint by reference, live first with a
checked closed-file fallback, and without an argument to set it is a read. A new tool
would repeat all of that. `edit_footprint_fields` is a list of field edits, and the
lock is not a field.

| Argument | Rule |
|---|---|
| `locked` | optional boolean: `true` locks, `false` unlocks |

`find_component`, `get_component_list` and the `edit_component` result report `locked`
on both paths. It is null if KiCad sends no lock state.

### Closed file

`plan_lock_edit` in `pcb_saved_reads.rs`, next to `plan_value_edit`: find the one
footprint, remove every lock clause among its direct children, and for a lock insert
one after the library name. The form follows the board's `version`: `(locked yes)` from
20231212, bare `locked` before. Then parse the planned text. Every other board item, and
every other clause of the footprint, must be equal to before, and the lock must read as
requested. The write is `write_atomic_if_unchanged`. On a footprint without a lock clause,
lock then unlock gives back the first bytes.

`footprint_locked` in `konnect-sexp` changes to match the measurement: only `no` and
`false` are unlocked. An existing test expects `(locked)` to be unlocked; the measurement
says otherwise, so that test changes. The placement planners and the closed-file path of
`edit_footprint_fields` use the same function.

### Live

A new child module of `footprint_fields.rs`, `footprint_lock.rs`, so that it can use the
checked write path of `edit_footprint_fields`: read the footprints of the bound document,
stop if the lock already is as requested, refuse what the API would drop, then in one
commit read again, stop if any part of the footprint changed, and send KiCad's own message
back with only the lock changed in place. An unlock also clears the lock of each pad.
`units` is refused only if KiCad did not send `symbol_units`; synced boards have `units` on
most footprints. After the commit the board text and the footprint are read
again. Both must show the requested lock, and nothing else of the footprint may differ.
Anything else is `ipc_outcome_unknown`. No error after the commit leaves the live call as
an error, since that could be reported as "not modified".

### Results

| Case | Result |
|---|---|
| already in the requested state | `changed: false`, no write, no commit |
| no such reference, or several | `invalid_argument`, field `reference` |
| live footprint with a component class, a point, a variant, or units KiCad did not send | `plan_blocked` |
| KiCad sends no lock state | `unsupported_capability`, nothing written |
| live footprint changed before the commit | `stale_target`, nothing written |
| readback missing or different | `ipc_outcome_unknown` |

## Undecided points and the choice made

- **`value` and `locked` in one call: refused.** They use different live write paths, and
  a half-applied pair could not be reported clearly. Two calls do the same.
- **One footprint per call.** Same as the tool today. A batch can follow if it is needed.
- **Value edits on a locked footprint: unchanged.** `edit_component` accepts them today.
- **`move_component`, `rotate_component`, `set_component_placements`, `flip_component`
  and `delete_component` do not check the lock.** That is today's behaviour. A refusal
  would break callers, so the description says it instead.
- **Group locks are not changed or reported.** They belong to the group.
- **No `(locked no)` is written.** KiCad never writes it.

## Out of scope

Locks of zones, tracks, groups and pads; the live Value path, which has no check for
dropped clauses; the writer defect #320.

## Tests (Red first)

1. Closed file through served calls: lock and unlock give exact bytes (LF and CRLF, old
   format, adversarial text `locked` in the name and in a property, locked pads kept),
   a repeat writes nothing, both readers report it, and a placement plan holds the part.
2. Refusals without a write: `locked` of a wrong type (schema and handler), together with
   `value`, unknown and duplicate reference, editor lock file present.
3. Live double: one commit with only the lock changed, repeat without a commit,
   component class refused (but not if already locked), no lock state, a pad changed before
   the commit, altered child, lost clause or unlocked board text after the commit,
   duplicate reference.
4. `footprint_locked` for each measured form.

Outside unit tests: the built server over stdio, then kicad-cli 10.0.8: the locked board
loads, and `pcb upgrade --force` keeps the lock. The live path needs a run against the PCB
Editor 10.0.8 with a footprint that has pads, because no earlier measurement changed a
lock over IPC. Done: on the demo board `complex_hierarchy`, 65 footprints were locked and
unlocked, 3 with a `point` were refused, and every item but the teardrop zones stayed
the same.

## Documents

`tool-directory.md`, `docs/API_MIGRATIONS.md`, the `kicad-pcb` skill, and the "unlock it in
KiCad first" text of `edit_footprint_fields`.

## Plan review

One round by a separate architect agent, five findings, all in the text above: live
evidence for the lock write, the lock checked in the board text too, the whole footprint
compared before the commit, no write on an unknown lock state, and four corrections of
detail.
