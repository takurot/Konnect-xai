# Plan: extending `edit_footprint_fields`: more fields and closed boards

Status: implemented on branch `feat/edit-footprint-field` (PR Coimbra1984/Konnect-xai#1).
Version 3, after two review rounds (section 8) and measurements M1–M6 (section 1a); results in section 9.
Based on `docs/plans/footprint-field-text.md`.
Prompted by a comparison with mixelpixx/Konnect#829, which asks for two things the first version lacked:

1. `field` accepts user fields (any field name).
2. A guarded file path for closed boards, as `move_component` has.

This plan also covers evidence for `silk_edge_clearance` and a check against `docs/RELIABILITY_CONTRACT.md`.
Unchanged: no new tool and no change to the toolset `placement` or to the tool count.

## 1. Fields

`field` becomes a string with `minLength: 1` instead of an enum:

- **Mandatory fields:** `Reference`, `Value`, `Datasheet`, `Description`.
- **User fields:** any other name, matched case-sensitively and exactly (leading or trailing whitespace is refused).

Internally `FieldKind` becomes an enum of the four mandatory fields plus `User(String)`. `edited` becomes `BTreeMap<String, Vec<String>>`.

**Live (IPC):**

- **Mandatory fields** go through the instance fields `reference_field`, `value_field`, `datasheet_field`, `description_field`.
- **User fields** go through the `kiapi.board.types.Field` items in `definition.items`, matched by `Field.name`. `FieldId` cannot be used: it is 0 on every user field (M1).
  - No field with that name → `missing_field`.
  - More than one → `ambiguous_field`. KiCad does not allow duplicate names anyway; one test is enough.
- **Guard inside the commit:**
  - The user field is looked up again by name and must be unique.
  - Its whole content, including `BoardText.id`, must equal the planned before-state, otherwise `stale_target`. This also catches a field that was renamed and re-created in between.
- **Expected footprint for the readback:** the item is replaced by name and `BoardText.id`, not by the index from planning.
- **`file_difference`** ignores the `property` clauses with the edited names.
- **Version:** user fields live need KiCad 10.0.8 (the measured version), following the pattern of `FIELD_VISIBLE_MIN_KICAD`. Below it: `unsupported_capability` with capability `user_fields`. The file path has no KiCad version to check. Datasheet and Description use the same instance fields as Reference and Value and get no limit of their own; they were only measured on 10.0.8.
- **Empty mandatory fields:** an empty Datasheet or Description may be made visible; KiCad accepts that (M4).

## 1a. Measurements on KiCad 10.0.8 (copy of the user's board with an `MPN` user field on R5 at the bottom and D15 at the top)

| No. | Result | Consequence |
|---|---|---|
| M1 | User fields arrive as `Field` items in `definition.items`, with name, absolute position, size, layer and visibility; `FieldId` is 0 | match by name |
| M2 | `UpdateItems` applies position, visibility, size, stroke and layer of a user field; the readback equals the expected state exactly, item order is stable | as planned |
| M3 | Only the `MPN` clause changes in the board text | `file_difference` applies here too |
| M4 | The (empty, hidden) Description can be moved and shown, readback exact | Datasheet and Description allowed live |
| M5 | All 350 fields: board = position + (lx·cos θ + ly·sin θ, −lx·sin θ + ly·cos θ), **without** an extra mirror on the back side, 0 nm deviation. Checked on F.Cu at 0° and 180°, and on B.Cu at 0°, 90°, −90° and 180°. This is `konnect_sexp::geometry::transform_pad` | reuse `transform_pad` |
| M5b | For IPC size width 0.5 / height 0.9 KiCad writes `(size 0.9 0.5)`: **height first** | as in `pcb_components.rs`; `parse_library_property` reads it the other way round → follow-up issue |
| M6 | The first version of the tool changes Reference/Value on footprints with a user field (R5, D15) without a false alarm from the strict post-check | review finding 9 closed |

## 2. File path

### 2.1 When

The tool switches to `BoardAccess::LivePreferredWithFallback` and takes over the repo's semantics (review finding 1, option a):

| `live_board::observe` | Behaviour |
|---|---|
| `Answered` | live, as before |
| `NotOpen` (KiCad runs but does not hold this board: another board or none) | file path; `fallback_reason.kind = "board_not_open"` |
| `NeverReached` (KiCad unreachable) | file path, if the gate allows it |
| `Unserved` (project window without a PCB editor), `Rejected` | refused with today's error kinds (`editor_unavailable`) |
| `Recovered`, `Uncertain` | as before |
| `Unresolved` (document list ambiguous or unreadable, stale binding) | as before, via `ipc_target_error_result` |
| `LostAfterObservation`, KiCad unreachable but the lock file is still there | `unsafe_file_fallback`, reason `kicad_lock_present` |
| The board was live in this server session and there is no proof it was closed cleanly | `unsafe_file_fallback`, reason `board_previously_observed_live` (gate in `live_board.rs`/`board_session.rs`) |

- **Call:** the handler calls `live_board::observe` itself, not `attempt_ipc_write`. Only then does the `DocumentSpecifier` survive for the live path (finding 2). The mapping of variants to live / file / refusal moves into **one** shared function next to `attempt_ipc_write` in `pcb_board.rs` (`board_write_route`), which both use. That gives the rule one owner, as the contract requires. It contains the lock check and `lost_board_refusal`.
- **Test that flips:** the old test `a_board_kicad_does_not_hold_is_refused_without_touching_the_file` now expects the file path.
- **Lock file:** the lock of exactly this board is checked, `~<board>.kicad_pcb.lck`. Refusal: `unsafe_file_fallback` with `kicad_lock_present` or `kicad_lock_unreadable` from the gate. If the lock appears between the gate and the write, the writer returns `SexpError::KiCadEditorLocked`, which also becomes `unsafe_file_fallback`.
- **Gap in the repo:** `RELIABILITY_CONTRACT.md` says board writers also check the project lock `~<project>.kicad_pro.lck`. The code does not. This is a repo gap, reported separately, and not part of this PR.

### 2.2 Flow

1. **Read:** `read_consistent`. The bytes read are the revision.
2. **Find footprints** like `prepare_closed_board_footprint_update`: the reference is searched among the direct `footprint` children, including `check_single_board_form`. All refusals are collected into **one** `plan_blocked`, with the same codes as live: `missing_footprint`, `ambiguous_footprint`, `locked`, `wrong_side`, `missing_field`, `ambiguous_field`, `bold_thickness`, `stroke_too_thick`, `invalid_position`, plus the new code `unsupported_field`.
   - `locked` is checked with `konnect_sexp::board::footprint_locked`, which lives in another crate and becomes `pub` for this.
   - The private helpers used from `pcb_components.rs` become `pub(crate)`: `format_at`, `footprint_reference`, `persist_board_replacement`, `at_components`, `format_at_with_suffix`, `check_single_board_form`.
   - `unsupported_field` exists only on the file path (KiCad converts `fp_text` on load). It applies to a field that exists only as a legacy `fp_text reference`/`value`, to a legacy bare `hide` atom (in the property or in its `effects`) when visibility is edited, to a `property` without `(at …)` such as `ki_fp_filters`, and to a resize of a field that has no `(effects (font (size …)))`. A property without `uuid` is accepted: the file path guards with the byte-level CAS of the writer, not with ids.
   - The `ClosedBoardError` variants `ReferenceNotFound` and `ReferenceAmbiguous` are **not** used, because they would become `invalid_argument`.
3. **Geometry** (M5):
   - local → board with `konnect_sexp::geometry::transform_pad`;
   - board → local with a new inverse next to it (`board_to_footprint_local`), with a round-trip test;
   - `dx`/`dy` and absolute `x`/`y` both become an absolute board target in nanometres (shared with the live path), which is converted back into the local frame; on non-orthogonal footprints a local coordinate may pick up 1 nm of rounding, within the documented ±1 nm (finding 16 resolved this way instead of a separate delta path);
   - the angle is absolute and written directly, normalised to [0, 360), rounded to the file's six decimals already in the plan, and always written, as KiCad does;
   - the size is stored as `(size height width)`.
4. **Edit the text**, only inside the affected `property` clauses:
   - `at` via `at_components` and `format_at_with_suffix`/`format_at`;
   - `layer`;
   - set or remove `(hide yes)`; a `(hide no)` becomes `(hide yes)`. Visibility is read from `(hide yes)` and the legacy atoms, skipping the property's name and value; `(hide yes)` is inserted after `(layer …)` and before `(uuid …)`, as KiCad 10 writes it;
   - `effects/font/size` and `thickness`. If `thickness` is missing it is inserted after `size`.
   - Numbers go through `fmt_mm`; the board's line ending (CRLF or LF) is kept.
5. **Semantic check of the prepared text, before writing** (finding 5):
   - re-parse the edited fields and compare them with the request (position converted back within ±1 nm, angle modulo 360, size, stroke, layer, visibility);
   - `file_difference` may only find the edited clauses;
   - outside the affected footprints the text is byte-identical;
   - `check_single_board_form`.
   - A failed check is a programming error, not a request error: error kind `handler_error`, stating that nothing was written.
6. **No-op:** if no entry changes anything, nothing is written; bytes and mtime stay. Response `changed: 0`.
7. **Write:** `persist_board_replacement` (`write_atomic_if_unchanged`), one write for the whole batch. The writer compares the bytes before replacing and reads the result back. Its errors go to the dispatcher as `Err`, which already maps them to typed kinds (`mcp/handler.rs`):
   - `SexpError::Conflict` → `conflict`: nothing written; read and plan again;
   - lock on the `.kicad_pcb` → `unsafe_file_fallback` with `kicad_lock_present`/`kicad_lock_unreadable`;
   - `MutationOutcomeUncertain` → `mutation_outcome_uncertain` with an outcome envelope.
   - This is tested through the router, because the mapping only happens there.
8. **Response:** built from the planned fields, which step 5 has just proven equal to the written content (position within ±1 nm, everything else exact). As live, but with:
   - `"source": "file"`;
   - `fallback_reason` and `warning` from `NoLiveBoard`;
   - instead of `undo`, a note that there is no KiCad undo and the file was written directly.
9. **`dry_run`** stops after step 5.

## 3. Check against `RELIABILITY_CONTRACT.md`

| Item | Implementation |
|---|---|
| Inputs | structured errors naming the field, range checks before the nanometre conversion, unknown keys refused |
| State | target by path and document; `source` (`ipc`/`file`) and `fallback_reason` in every response; existing helpers: `live_board::observe`, `read_consistent`, `persist_board_replacement`, `transform_pad`, `format_at`, `run_commit_recovering_in` |
| Mutation | pre-check and semantic check before any write; the whole batch is atomic (one commit or one file write), documented |
| Evidence | live: readback via the API and the board text; file: the writer's CAS readback, response built from the written content |
| Recovery | refusal (`plan_blocked`, `stale_target`, `conflict`, `unsafe_file_fallback`) kept apart from an uncertain outcome (`ipc_outcome_unknown`, `mutation_outcome_uncertain`) |
| Negative control | one counter-test per new guard: lock on the file path, `locked` and `wrong_side` on the file path, semantic check before writing, name and id guard in the commit (results in section 9) |
| Fixtures | file-path tests use excerpts of a board KiCad 10.0.8 saved; expected values come from the IPC measurements (M5), not from the code's formula |

The behaviour table from the PR template is filled in on the PR.

## 4. Follow-up changes

- **Tool description:** "saved file is never edited" goes; the conditions of the file path are described.
- **Schema:** `field` as a string.
- **Parser tests:** extend `parse_refuses_invalid_requests`.
- **`BoardAccess`:** with the switch, the tool moves from hook `pre-pcb-ipc` to `pre-pcb-fallback` (`install.rs`/`manifest.rs`); the matchers are derived from the registered contracts.
- **Docs:** `tool-directory.md`, skill `kicad-pcb`, "Out of scope" in the original plan.
- **Follow-up issue:** `parse_library_property` reads `(size A B)` as (width, height); per M5b height comes first.
- **Separate report:** board writers do not check the project lock (2.1).
- **Follow-up issue:** `pcb_components::text_hidden` treats any atom `hide` among a property's children as hidden, including a field whose value is the text "hide". The file path no longer uses it.

## 5. Tests

- **Live:**
  - move and hide a user field;
  - `missing_field`, `ambiguous_field`;
  - user field renamed or changed before the commit → `stale_target`;
  - readback that lost another item;
  - show Datasheet or Description;
  - Reference of a footprint that has a user field;
  - version limit for user fields.
- **Route choice:**
  - `NotOpen` → file path with `board_not_open`;
  - `Unserved` → refused;
  - board seen live before → `unsafe_file_fallback`/`board_previously_observed_live` (shared `board_write_route`, covered by its own tests);
  - lock file → `unsafe_file_fallback`/`kicad_lock_present`;
  - lock between gate and write: through the router to the typed error kind.
- **File path:**
  - success with every property on footprints at the bottom at 180° and 90° and at the top at 0° and 180°; expected values from M5;
  - asymmetric size;
  - set and remove `hide`; insert `thickness`;
  - user field;
  - only the affected clauses change;
  - refusals without writing (`locked`, `wrong_side`, `missing_field`, `unsupported_field`);
  - a no-op does not write;
  - `dry_run`.
- **Geometry:** round trip local ↔ board for all four angles.
- **Dispatch:** a file case and a lock case through the router.

## 6. Acceptance

1. Live on the board copy: move and hide `MPN` on R5; readback matches, one undo step.
2. Live: show and move the Description of R5.
3. **File path:**
   - KiCad holds another board, or KiCad is closed. The copy is fresh and was never live in this Konnect session; otherwise `board_previously_observed_live` applies.
   - Apply a batch with every property to a copy, including a user field and a bottom footprint at 90°.
   - Then open it in KiCad: everything is where the response says. Positions are checked over IPC against the response.
   - `kicad-cli pcb drc` shows no new violations.
4. **`silk_edge_clearance`:** at least one of the board's 4 warnings is removed by moving a field, without new violations.

## 7. Out of scope

- Footprint-owned user texts (`fp_text user`, `REF**`); they stay a follow-up issue.
- Changing field content, creating or deleting fields.
- Name and toolset stay `edit_footprint_fields` in `placement`. The difference from #829 is explained in the PR: `pcb_components` is full, and the name covers more than moving.

## 8. Review round 1 (version 1)

| No. | Finding | Handling |
|---|---|---|
| 1 | `NotOpen`/`WrongDocument` leads to the file path in this repo | adopted, option a (2.1) |
| 2 | `attempt_ipc_write` loses the `DocumentSpecifier` and the error kinds | adopted: `live_board::observe` directly |
| 3 | The lock file is the board's, not the project's | adopted; the repo gap is reported separately |
| 4 | Conflict without an error kind | adopted: `conflict`, `unsafe_file_fallback`, `mutation_outcome_uncertain` |
| 5 | Readback after writing proves nothing of its own | adopted: semantic check before writing |
| 6, 7 | Geometry helper and mirroring already settled in the repo | adopted: `transform_pad`; M5 confirms it |
| 8 | Order of `size` contradictory | measured (M5b), follow-up issue |
| 9 | Item order and ids unmeasured | measured (M2, M6): stable |
| 10 | Guard for user fields | adopted: name plus `BoardText.id` |
| 11 | legacy `fp_text`, properties without `at`, `hide` | adopted: `unsupported_field`, `text_hidden`, `footprint_locked` |
| 12 | No-op on the file path | adopted |
| 13 | Consequences of the schema and `BoardAccess` change | adopted (4) |
| 14 | Empty Datasheet/Description | measured (M4), allowed |
| 15 | Test gaps | adopted (5) |
| 16 | Rounding | adopted: `dx`/`dy` in the local frame |
| 17 | Version limit for user fields | adopted: from 10.0.8 |
| 18 | Over-engineering | M5 was scripted anyway; the check after writing is dropped |

Review round 2 (version 2): no blocker. Adopted: rows `Unresolved` and `LostAfterObservation` in 2.1; shared mapping function in `pcb_board.rs`; helper visibility (`pub(crate)`, `footprint_locked` as `pub`); write errors as `Err` to the dispatcher; programming errors as `handler_error` instead of `plan_blocked`; version limit live only; `unsupported_field` file path only; fresh copy for acceptance; error-mapping tests through the router.

## 9. Implementation results

- **Negative controls** (each guard disabled, tests run):
  - commit guard on the field (`lookup == Found(before)`): caught by `a_field_changed_before_the_commit_drops_it`;
  - user-field version limit: caught by `user_fields_need_kicad_10_0_8`;
  - `locked` on the file path: caught by `refusals_are_collected_and_nothing_is_written`;
  - `wrong_side` on the file path: caught by two file-path tests;
  - removing the `check_prepared` call: not caught by the handler tests, because correct rewriting never trips it; the check itself is tested directly (`the_prepared_text_is_checked_before_anything_is_written`);
  - the `BoardText.id` filter in `put`: not caught, because `lookup` refuses duplicate names before `put` runs; it stays as a second line of defence.
- **Conflict between read and write** is not tested per tool; it is the shared writer's behaviour (`write_atomic_if_unchanged`) and covered there.
- **Acceptance (KiCad 10.0.8, copies of the user's board):**
  1. Live: `MPN` (dx 1, visible) and `Description` (dy 1, visible) of R5 in one batch. Readback equals the response field by field; `MPN` moved by exactly 1 000 000 nm; no other footprint changed; R5's other fields, position and orientation unchanged.
  2. File path, KiCad holding another board (`board_not_open`), fresh copy: a batch of five (user field `MPN`; C10 bottom at 90° with dx and rotation; D15 size, stroke and visibility; C13 layer; C1 dy and rotation). The file diff shows exactly the requested clauses, nothing else. After opening the copy in KiCad, all five fields read over IPC equal the response.
  3. `kicad-cli pcb drc` on the file before and after: no new violations (103 → 101, two fewer silk warnings), 0 unconnected items.
  4. **Found in acceptance:** KiCad 10.0.8 writes no `keep_upright` token; without one it reports `false` for Reference and Value and `true` for Datasheet, Description and user fields (all 87 footprints). The file reader reported `false` for all; it now follows the measured rule, with a fixture test and a negative control. Afterwards, all 350 fields of the board read from the file equal KiCad's IPC view.
  5. **`silk_edge_clearance`:** all 4 warnings on this board come from footprint silkscreen lines (U2, J8), not from fields, so this tool cannot clear them. Acceptance item 4 is not met on this board; it would need a board where a field crosses the edge.
- **Code review (subagent, after acceptance):** no blocker, no major finding. Fixed: an angle with more than six decimals failed the semantic check as `handler_error` (now rounded in the plan); `(hide no)` and a bare `hide` atom in the property hit `handler_error` (now rewritten or refused as `unsupported_field`); a resize without a size clause was `handler_error` (now `unsupported_field`). The tests for these found the `text_hidden` issue above. Spec corrected where the code was deliberately different: `dx`/`dy` path, properties without `uuid`, response source.
