# Edit the Reference and Value text of placed footprints

Origin: takurot/Konnect-xai#37 ("Move a placed footprint's Reference/Value text"), upstream mixelpixx/Konnect#829.
Branch `feat/edit-footprint-field`, based on `main` (v0.17.0). Spec reviewed in three rounds (section 10), measured against KiCad 10.0.8 (section 6), implemented and accepted live (section 8).

## 1. Goal

After placement and routing, silkscreen DRC findings (`silk_overlap`, `silk_over_copper`, `silk_edge_clearance`) can only be cleared by moving, rotating, shrinking or hiding Reference or Value text. Konnect had no tool for that: `move_component` moves the whole footprint and breaks the routing.

New: `edit_footprint_fields` changes only the `Reference` and `Value` fields of placed footprints, live in KiCad, as one undo step, proven by readback.

## 2. Scope

In scope:

- Tool `edit_footprint_fields` in the **`placement`** toolset, always a batch; one entry is the single case.
  - `pcb_components` already holds the allowed 20 tools (`MAX_TOOLS_PER_TOOLSET`).
  - `placement` grows from 5 to 6 tools and is also the natural home for a later automatic silk placer.
- Per field: position, angle, visibility, height/width, stroke thickness, layer.
- `dry_run` returns the pre-check and the computed end state without writing.
- Live over IPC only (`BoardAccess::LiveOnly`). A board KiCad does not hold is refused and its file is not touched. (Superseded by the file path in `footprint-field-text-ext.md`.)

Out of scope:

- Automatic silk placement (later tool).
- Field content; `edit_component` still changes the value. (Datasheet, Description and user fields were added later, see `footprint-field-text-ext.md`.)
- Footprint user texts (`fp_text user`, e.g. a second `REF**`). They are `BoardText`, not `Field`, in the API, and since KiCad 9.0.1 plain texts have no visibility of their own. **Follow-up issue.**
- A file fallback for closed boards (added later, see `footprint-field-text-ext.md`).
- Warnings about the board's minimum text height/thickness; `run_drc` reports those (`text_height`, `text_thickness`).

## 3. Interface

```json
{
  "board": "C:/.../ampel.kicad_pcb",
  "dry_run": false,
  "edits": [
    { "reference": "R5", "field": "Reference", "dx": -2.0 },
    { "reference": "C13", "field": "Reference", "rotation": 90,
      "height_mm": 0.8, "width_mm": 0.8, "thickness_mm": 0.12, "layer": "B.SilkS" },
    { "reference": "R10", "field": "Value", "visible": false }
  ]
}
```

| Parameter | Required | Meaning |
|---|---|---|
| `reference` | yes | footprint reference; empty and `REF**` are not addressable |
| `field` | yes | `Reference` or `Value` |
| `x`, `y` | no | absolute board coordinates in mm; one alone keeps the other |
| `dx`, `dy` | no | offset in mm; one alone means 0 on the other axis |
| `rotation` | no | absolute text angle in degrees in board coordinates, as KiCad stores it in the file and over IPC |
| `visible` | no | show or hide the field (`Field.visible`, KiCad ≥ 9.0.1) |
| `height_mm`, `width_mm` | no | text size, each on its own |
| `thickness_mm` | no | stroke thickness |
| `layer` | no | `F.SilkS`/`F.Fab` for a front footprint, `B.SilkS`/`B.Fab` for a back footprint |

Input rules, checked before any IPC call; one violation refuses the whole batch:

- `x` with `dx` or `y` with `dy` is refused; mixing axes (`x` with `dy`) is allowed.
- Every entry must change something; unknown keys are refused; a (`reference`, `field`) pair may occur once.
- All numbers must be finite; coordinates go through `checked_board_mm`; the target point is computed in whole nanometres with `checked_add` and range-checked.
- Size and thickness within [0.001, 250] mm (KiCad's `TEXT_MIN_SIZE_MM`/`TEXT_MAX_SIZE_MM`); a smaller thickness would round to a zero stroke.
- The stroke may be at most 25 % of the smaller resulting dimension (KiCad clamps only when drawing and stores the wider value silently, see 6). Checked against the *resulting* size whenever size or thickness is part of the edit.
- KiCad derives the stroke of bold text itself; `thickness_mm` on bold text is refused.
- A field on another layer today (e.g. `User.*`) may be edited as long as `layer` is not given.

Content, `mirrored`, `keep_upright`, bold, italic, knockout, justification and font are not editable and are part of the readback comparison.

Success result: per entry `index`, `reference`, `field`, `changed` and the state `before`/`after` (x, y, rotation, visible, width/height/thickness, layer, bold, italic, mirrored, keep_upright, text), plus `"source": "ipc"`, `count`, `changed` and `"undo": "One KiCad undo step reverses the whole batch."`. An entry that changes nothing reports `changed: false`; a batch that changes nothing sends no commit, so no empty undo step appears.

## 4. Flow

1. **Validate input** locally.
2. **Version gate.** If any entry uses `visible` and KiCad is older than 9.0.1, the whole call is refused with `unsupported_capability` and `kicad_version`, before any other check and without writing.
3. **Pre-check on a snapshot.**
   - One `get_items_in` for the footprints; entries are matched locally.
   - `save_document_to_string_in` plus `field_edit_loss_diagnostics` (see 6, P3) blocks footprints that KiCad would damage on write-back.
   - All refusals of the batch are collected into **one** `plan_blocked`; `reasons` names the entry index, the reference and a fixed code: `missing_footprint`, `ambiguous_footprint`, `unsupported_live_state`, `locked`, `wrong_side`, `missing_field`, `invalid_position`, `bold_thickness`, `stroke_too_thick`.
   - Locked footprints are refused. This is stricter than `move_component` and stricter than KiCad itself (P4); it is what the request asked for. An `allow_locked` option is possible later.
   - Each planned entry keeps the footprint KIID, a guard (lock state, layer, position, orientation) and the field before and after.
   - `dry_run: true` ends here.
4. **Write in one commit** through `run_commit_recovering_in` (which requires the target board to be KiCad's active document and takes a recovery snapshot).
   - Re-read the footprints and match **by KIID**. If a footprint is gone, its guard differs or the field is no longer the planned "before", the commit is dropped with `FieldEditStale`; the handler reports `stale_target` and nothing is written.
   - Only the instance fields (`reference_field`/`value_field`) are changed; `TextAttributes.visible` (deprecated) is left alone.
   - All touched footprints go back in **one** `UpdateItems` (one undo step); nothing else is sent.
   - Stage 1 of the proof: every sent footprint must come back `ISC_OK` with its item and KIID. KiCad 10.0.8 echoes the request (P5), so stage 1 checks status and identity only. For this `konnect-ipc` gains `update_items_in_returning`; `update_items_in` delegates to it.
5. **Read back after `EndCommit`** (stage 2). KiCad shows the change through `GetItems` only after the commit.
   - Each touched footprint is matched by KIID; a missing one is an error.
   - The expected footprint is the in-commit "before" with the planned fields put in. It must equal the readback **exactly** (whole `FootprintInstance`: pads with nets, graphics, models, attributes, the other field), except that field angles are compared modulo 360°. P3 showed a no-op write-back reads back identical, so this strict comparison gives no false alarms.
   - Then the board text is saved again (`save_document_to_string_in`) and every touched footprint must serialise exactly as in the pre-check snapshot, apart from the edited `property` clauses. This catches state the API does not carry (as `component_classes` and `units` in P3), including a blocked clause added between pre-check and commit.
   - A difference or a failed readback is `ipc_outcome_unknown` with `board_state: "committed"` and `retry_safe: false`; never success. There is no automatic undo; one Ctrl+Z reverts the batch.
   - A late or lost KiCad reply is handled by `run_commit_recovering_in` (`ipc_batch_recovered` or `ipc_outcome_unknown`).
6. **Cost:** KiCad serialises the board three times per call (loss diagnostics, recovery snapshot, post-commit check). Acceptable for boards of this size.

## 5. Code

- `crates/konnect-ipc/src/client.rs`: `update_items_in_returning`; `update_items_in` delegates to it.
- `crates/konnect-core/src/tools/footprint_fields.rs` (new): tool definition, input parsing, planning (`plan_edits`, `apply_edit`), `field_edit_loss_diagnostics`, `footprint_difference`, `FieldEditStale`, commit and readback, handler. Tests in `footprint_fields_tests.rs`.
- `placement.rs` registers the tool; `router/registry.rs` sets `placement` to 6 tools and extends its description.
- Docs: tool count 232 → 233 (239 → 240 with the meta tools) wherever it is stated; `tool-directory.md`; skill `kicad-pcb` gains "Clearing silkscreen warnings".

## 6. Measurements on KiCad 10.0.8 (2026-12-12)

Measured on copies of a real two-layer board with a temporary probe over the repository's IPC client; board texts compared through `save_document_to_string_in` before and after each write.

| Point | Result | Consequence |
|---|---|---|
| P1 position | absolute board coordinates (R5 at 140.5/82.47, reference local 0/1.65 → 140.5/84.12) | as planned |
| P1 angle | absolute, as in the file (C12: footprint 90°, reference 270°) | `rotation` is the absolute angle; a relative angle was dropped because the back-side mirror makes it misleading |
| P1 `keep_upright` | 180° stays 180°; KiCad does not rewrite the angle | compare modulo 360° |
| P2 | the definition field is always absent; editing it has no effect | write the instance field only |
| P3 no-op | writing a footprint back unchanged reads back identical; board text unchanged | strict stage-2 comparison |
| P3 field edit | exactly one line of the board text changes | as planned |
| P3 group | group membership survives | groups are not blocked |
| P3 component class, units | even a no-op `UpdateItems` drops `component_classes` and `units` of the footprint | refuse such footprints (also `point`/`variant`, as `live_loss_diagnostics` does) |
| P4 | KiCad accepts field edits on locked footprints without asking | Konnect refuses itself |
| P5 | the response item is an echo of the request | stage 1 checks status and KIID only |
| stroke | 0.5 mm on 0.8 mm text is stored silently | Konnect refuses an over-thick stroke |
| `Field.visible`, size, layer | applied and read back | as planned |

## 7. Tests

A stateful KiCad double (on top of `board_mock`) counts `BeginCommit`/`EndCommit`/`UpdateItems`, can change items between pre-check and commit, can corrupt the post-commit state, reports a configurable version and serves a board text.

- Parsing: mixed axes and every property; every invalid request (axis conflict, empty edit, duplicate pair, unknown key, non-finite or out-of-range numbers, bad layer, `REF**`).
- Planning: positions, angles, sizes and layers; unchanged entries; all refusals of one batch collected; positions outside the board range.
- Planning treats −90° and 270° as the same angle (no commit for a full turn).
- `field_edit_loss_diagnostics` blocks exactly `component_classes`, `units`, `point`, `variant(s)` and not groups; `footprint_difference` is exact except for full turns; `file_difference` ignores only the edited fields and reports a changed or lost clause and a missing footprint.
- Handler: a batch of ten is one commit and reports the readback; `dry_run` and no-op batches never commit; a mixed batch sends only the changed entries; both fields of one footprint go out as one item; refusals write nothing; a footprint moved or a field changed before the commit drops it (`stale_target`); a differing readback and a clause lost in the saved board text are `ipc_outcome_unknown` with `board_state: "committed"`; `visible` needs KiCad 9.0.1; a board KiCad does not hold is refused as `wrong_document`.

Deviations from the planned test list:

- The tests were written after the code, not before. To show they guard the behaviour, six checks were disabled one at a time (lock check, in-commit guard, readback comparison, component-class block, stroke limit, saved-text comparison); each mutation was caught, then reverted.
- A late KiCad reply (planned test 11) and a wrong active document (planned test 13) have no dedicated test here; both are handled and tested inside the existing `run_commit_recovering_in`.
- A corrupted `UpdateItemsResponse` (planned test 9) is covered by the status/count/`ISC_OK` checks in `update_items_in_returning`.

Other deviations from the reviewed spec: the guard is a direct field comparison instead of a hash; loss diagnostics and the strict comparison live in `footprint_fields.rs` instead of `library_footprint.rs`/`konnect-ipc`; the planned relative angle was dropped (P1).

## 8. Acceptance (live, KiCad 10.0.8, 2026-12-12)

Run on a fresh copy of the two-layer test board through a temporary, uncommitted harness that called the handler against the running KiCad.

1. **Move:** R5 Reference `dx: -2` moved the field from (140 500 000, 84 120 000) nm to (138 500 000, 84 120 000) nm, exactly −2 mm. The rest of R5, every other footprint and all 623 copper items (tracks, vias, arcs, zones) read back identical. ✔
2. **Properties:** C13 rotation 90°, size 0.6 mm, stroke 0.1 mm and R10 `visible: false` applied and read back. A second identical call reported `changed: 0` and sent no commit. ✔
3. **One undo step:** a batch of 21 fields was one commit; a single Ctrl+Z in the KiCad GUI reverted all of them (checked on five fields: position, angle, size, stroke, visibility). ✔
4. **Refusals without change:** unknown reference (`missing_footprint`), wrong side (`wrong_side`), locked footprint (`locked`, board unchanged), closed board (refused, file unchanged), all as `plan_blocked` except the closed board. Component class and units were refused in the stateful-double tests and measured in P3. ✔
5. **End to end:** moves for seven Reference fields were found against `kicad-cli pcb drc` on a scratch copy and applied live in one batch with the tool; the board was saved and checked again with `kicad-cli`:

   | Finding | Before | After |
   |---|---|---|
   | `silk_overlap` | 14 | 11 |
   | `silk_over_copper` | 22 | 17 |
   | `text_height` | 0 | 0 |
   | unconnected items | 0 | 0 |
   | all other types | unchanged | unchanged |

   A first attempt shrank 18 fields to 0.6 mm; that cleared more silk findings but created 19 `text_height` findings against the board's 0.8 mm minimum, so it was reverted. The skill tells agents to stay above the board's minimum text size. ✔
6. **Docs:** tool description, `tool-directory.md` and skill `kicad-pcb` updated. ✔

## 9. Follow-ups

- Issue for footprint user texts (`fp_text user`, `REF**`).
- `allow_locked` if users ask for it.
- Automatic silk placement on top of this tool.

## 10. Review history (AGENTS.md stage 2)

Three review rounds by a separate subagent before implementation:

- Round 1 (20 findings), main changes: toolset `placement` instead of the full `pcb_components`; readback after `EndCommit` (KiCad shows nothing inside the commit); error kinds `ipc_outcome_unknown`/`ipc_batch_recovered`; KIID plus guard between pre-check and commit; group block only if measured; `Field.visible` for visibility; `dry_run` and no-op handling; a stateful test double; bounds with a KiCad source.
- Round 2 (N1–N7): one `plan_blocked` with per-entry codes; `FieldEditStale` → `stale_target`; a strict comparison instead of the pad counter from `pcb_sync`; measure the `UpdateItemsResponse` (P5); compare against KiCad's own "before" to avoid normalisation false alarms; version gate up front.
- Round 3: no blocker; the version gate applies to the whole call and runs first.

Code review of the pull request (AGENTS.md stage 6, separate subagent): no blocker. Fixed: post-commit comparison of the saved board text (the API readback cannot see file-only clauses); tests for both fields of one footprint, a field changed before the commit, a mixed batch and the closed-board error kind; `changed` compares angles modulo 360°; minimum thickness 0.001 mm; a missing item in the `UpdateItems` result is an error; the placement purpose line. Kept as in the rest of the repository: a dropped commit after a non-OK item status is reported as `editor_unavailable`, and a failed pre-check read as `ipc_outcome_unknown` (shared classification). The live acceptance was repeated after the fixes with the same results.
