# Issue #37: title block on schematic sheets and the board

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "Schematic" item
"Title block (title, date, revision, company, comments 1–9) on sheets and the
board". The upstream issue and PRs (mixelpixx/Konnect#714, #943, #944) are
design references only.

## Premise as found on this fork (3dfb4ae)

- No tool writes a title block (`git grep title_block` finds only readers and
  the schematic model's pass-through). Today a caller asks the user to open
  Page Settings in eeschema or pcbnew.
- `get_board_info` already reads `title`, `date`, `revision` and `company`
  (live over IPC `GetTitleBlockInfo`, else from the file). It does not report
  comments, although the IPC `TitleBlockInfo` message carries `comment1` …
  `comment9`. No tool reads a schematic sheet's title block.
- `sch_hierarchy` (sheet files, `set_schematic_page`) holds 15 of 20 tools;
  `pcb_board` holds 13.
- KiCad 10.0.8, probed with `kicad-cli sch|pcb upgrade --force` and
  `sch export svg` (KICAD_CONFIG_HOME isolated):
  - KiCad writes `(title_block (title …) (date …) (rev …) (company …)
    (comment N …)…)` in that order, comments ascending, directly after
    `(paper …)`. A field with an empty value is not written, and an empty
    `(title_block)` is not written at all (`upgrade --force` drops both).
  - Strings use KiCad's escaping: `\"`, `\\`, `\n`. A `\n` in a value renders
    as two lines in the frame; UTF-8 (Japanese) round-trips and renders.
  - The title block is per sheet file. A sub-sheet shows its own title block,
    not the root's (root `rev "R1"`, child without `rev`: the child page shows
    `Rev:` empty). Two sheet instances of one file both show that file's
    title block. `${TITLE}` / `${REVISION}` in sheet text resolve to the
    title block of the file holding the text.
  - The default drawing sheet shows comments 1–4 only; 5–9 are stored and
    available as `${COMMENT5}` … `${COMMENT9}` for a custom drawing sheet.

## Decision: three tools, one shared core, plus comments in `get_board_info`

| Tool | Toolset | Count |
|---|---|---|
| `get_schematic_title_block` | `sch_hierarchy` | 15 → 17 |
| `set_schematic_title_block` | `sch_hierarchy` | |
| `set_board_title_block` | `pcb_board` | 13 → 14 |

- `sch_hierarchy` owns sheet files and page settings (`set_schematic_page`),
  so the title block, another page setting, belongs there.
- The board already has a title-block reader (`get_board_info`); it gains
  `comment1` … `comment9` on both its IPC and file paths instead of a second
  board reader. That is an additive response change (API_MIGRATIONS).
- One module, `tools/title_block.rs`, owns parsing, planning, formatting,
  write and readback for both documents; the two setters differ only in the
  document check and the board's live-editor guard.

## Arguments

Both setters take the same fields; the reader takes only `schematic`.

| Argument | Rule |
|---|---|
| `schematic` / `board` | required path; `.kicad_sch` with a `kicad_sch` root, or `.kicad_pcb` with a `kicad_pcb` root. Another extension or root: `invalid_argument` naming the field, nothing written |
| `title`, `date`, `revision`, `company`, `comment1` … `comment9` | optional; a string sets the field, `""` clears it, absent or `null` leaves it unchanged |

- Any other key is `invalid_argument` naming it (the served schema is
  closed; the handler repeats the check for direct calls), so a misspelt
  `rev` or `comment10` is refused rather than silently dropped.
- At least one field must be present and non-null, else `invalid_argument`
  (field `title`, reason names every accepted field).
- A non-string, non-null value: `invalid_argument` naming the field (the
  served schema already refuses it as `type: ["string","null"]`; the handler
  repeats the check for direct calls).
- Control characters other than `\n` (line feed) are refused with
  `invalid_argument` naming the field: KiCad renders `\n` as a line break
  (probed); `\r`, `\t` and other C0/C1 controls have no rendering in the
  frame and are not something Page Settings can enter.
- `date` is free text, as in KiCad (the Page Settings dialog writes ISO
  `YYYY-MM-DD`, but the file accepts any string). It is not validated beyond
  the control-character rule. A non-empty date that is not `YYYY-MM-DD` and
  holds no `${` text variable succeeds and adds an advisory to `warnings`.
- `${VAR}` text is accepted and written as given; KiCad resolves it when it
  draws the frame. The response reports the stored text, not a resolution.
- Values are written with `konnect_sexp::quoted` (#11), which escapes `"`, `\`
  and `\n` exactly as KiCad does.

## Which file

- `set_schematic_title_block` edits the one sheet file named by `schematic`.
  The title block is a property of the file, so every instance of a reused
  sheet shows the change, and other sheet files (the root or other sub-sheets)
  are untouched. There is no sheet-path argument: a sheet path selects an
  instance, and instances cannot have different title blocks. To set every
  sheet, call the tool once per file (KiCad's "Export to other sheets" is not
  reproduced; out of scope).
- `set_board_title_block` edits the `.kicad_pcb` file. It is file mode only:
  KiCad's API defines `SetTitleBlockInfo`, but Konnect has no client for it
  and its availability across KiCad 10 patch releases is unverified. The
  handler calls `refuse_if_board_open_in_kicad` before reading, so a board
  KiCad holds open (or a sibling KiCad lock, or a board observed live this
  session and now unreachable) is refused without writing, with the existing
  messages and kinds. The tool is registered `ClosedBoardOnly`. A file
  success carries `source: "file"` and the existing `FILE_ONLY_EDIT_WARNING`.
- The shared atomic writer refuses a schematic or board whose own KiCad
  sibling lock (`~name.lck`) exists. Whether eeschema also locks each
  sub-sheet file of an open project is not verified here (probing needs the
  GUI); if it does not, a sub-sheet edited while eeschema holds the project
  can be overwritten by eeschema's next save. Every schematic writer shares
  this gap; it is filed as a follow-up rather than fixed for one tool:
  https://github.com/takurot/Konnect-xai/issues/217.
- Readers and setters report `source: "file"`: the result is the saved file,
  not an editor's unsaved state.

## Plan and write

1. Read the file (`read_consistent`), parse it (`parse_sexp`), check the root.
2. Locate the root's direct children (`find_direct_child_blocks_at`). Collect
   the `(title_block …)` children:
   - more than one: `plan_blocked`, nothing written;
   - one: read its children. Accepted: `(title S)`, `(date S)`, `(rev S)`,
     `(company S)`, `(comment N S)` with N in 1..=9, each at most once, S a
     string. Anything else (an unknown child, a duplicate, a comment index out
     of range, a non-string value) is `plan_blocked` naming it: the tool will
     not rewrite content it does not model.
3. Merge: the current fields, with each present argument applied (`""`
   clears). Missing fields read as `""`, as KiCad treats them.
4. No-op: when the merged fields equal the current fields, return success with
   `changed: false`, `changed_fields: []`, no write, file byte-identical. This
   is checked after the board live guard (a no-op on a live board would
   report a stale file as current).
5. Candidate text:
   - merged block non-empty and a block exists: replace the block's byte span
     with the KiCad-format block (one child per line, KiCad order, only
     non-empty fields), indented like the existing block's line (child
     indent = that indent twice; tabs in KiCad files);
   - merged block non-empty and no block: insert it on a new line directly
     after the last child of the leading header run (`version`, `generator`,
     `generator_version`, `uuid`, `general`, `paper`), with that child's
     indent. A file with no header child is `plan_blocked`.
   - merged block empty: remove the existing block with its leading
     whitespace and newline (KiCad does not write an empty block).
   Every byte outside the block (uuids, every other section) is unchanged.
6. Check the plan in memory: re-parse the candidate, confirm the root's
   children other than `title_block` are byte-identical in order, and the
   parsed title block equals the merged fields. A failure is an error, nothing
   written.
7. `write_schematic_if_unchanged` / `write_atomic_if_unchanged` against the
   bytes read in step 1 (revision check: a concurrent edit is a `conflict`,
   nothing written).
8. Read back through `committed_read_fault(CommittedRead::Reload)`: re-read
   the file, confirm it equals the candidate and its parsed title block equals
   the merged fields. A failed read or a mismatch is `saved_file_uncertain`
   (`mutation_outcome_uncertain`), never success.

## Responses

- Field keys everywhere (arguments, `title_block` objects, `get_board_info`)
  are the argument names `title`, `date`, `revision`, `company`,
  `comment1` … `comment9`, never the file tokens (`rev`, `comment N`).
- Setters: `file`, `source: "file"`, `changed` (bool), `changed_fields` (argument names whose
  stored value changed, in field order), `title_block` (all 13 fields as
  read back; `""` for an absent field), `title_block_present` (whether the
  file now holds a block), `warnings`, and for the board
  `warning`.
- `get_schematic_title_block`: `file`, `source: "file"`, `title_block`
  (13 fields), `title_block_present`. A malformed block (step 2) is refused the same way,
  never reported as empty.
- `get_board_info`: adds `comment1` … `comment9` (strings, `""` when absent).
  IPC path: `konnect-ipc`'s `IpcTitleBlock` gains `comments: [String; 9]`,
  mapped from `TitleBlockInfo.comment1..comment9` in `get_title_block_in`
  (the mock in `board_info_source_tests` sets one). File path: kept lenient
  like its existing four fields (a reader of everything on the board should
  not fail over one odd title-block child): comment N is the first
  `(comment N S)` child whose index is N, `""` otherwise. Only the setters
  and `get_schematic_title_block` use the strict parser.

## Out of scope

- Writing the board title block over IPC (`SetTitleBlockInfo`).
- Copying a title block to every sheet (KiCad's "Export to other sheets").
- Drawing-sheet (`.kicad_wks`) editing, e.g. to show comments 5–9.
- Text-variable resolution in the response.

## Registry and docs

- `sch_hierarchy` `tool_count` 15 → 17, description names the title block;
  `pcb_board` 13 → 14, description names the title block.
- `crates/konnect/assets/skills/konnect/SKILL.md` stops sending agents to
  read title-block metadata from files and names the new tools.
- `tool-directory.md`: three rows, toolset counts, `get_board_info` row;
  `cargo xtask fix-doc-counts` for totals.
- `docs/API_MIGRATIONS.md`: a new section.

## Acceptance

- T1: setting `title`, `revision`, `date` on a KiCad-saved sheet with a block
  rewrites only the block; every other byte (uuids included) is identical;
  response lists `changed_fields` and the read-back block.
- T2: the same call twice: second is `changed: false`, file byte-identical.
- T3: partial update: fields not given keep their values; `""` clears one
  field (it disappears from the file); `null` leaves it; clearing every field
  removes the block.
- T4: a sheet without a block gets one directly after `(paper …)` with the
  file's indentation; `kicad-cli sch upgrade --force` then leaves the file
  byte-identical (KiCad's own format), and the same for a board after
  `pcb upgrade --force`.
- T5: values with `"`, `\`, a newline, Japanese and `${TITLE}`-style text are
  written escaped, read back exactly, and kicad-cli loads the file.
- T6: invalid input (no field, non-string field, `\t`/`\r`/other control
  character, wrong extension, wrong root) is `invalid_argument` naming the
  field at the handler; no write. The served schema refuses non-string types.
- T4b: a block in another order (comments out of order, `(title "")`
  present) is rewritten in KiCad order when any field changes; a no-op call
  leaves it as it is, an all-empty block included.
- T7: a block with an unknown child, a duplicate field, a comment index 0 or
  10, or two `title_block`s is `plan_blocked`; no write; the reader refuses
  it too.
- T8: a write raced by an external edit is refused by the revision check; the
  external edit survives.
- T9: a failed reload after the write is `mutation_outcome_uncertain`; the
  file holds the new block.
- T10: `set_board_title_block` on a board that KiCad (mocked IPC) holds open
  is refused with nothing written; on a closed board it writes and reports
  `source: "file"`.
- T11: `get_board_info` reports `comment1` … `comment9` on the file path and
  the IPC path (mock).
- T12: the sub-sheet rule: setting the child file's block leaves the root
  file byte-identical; exporting SVG shows the new title on both instances'
  pages (real kicad-cli).
- T13 (real KiCad): after T1 / T4, `kicad-cli sch export svg` and
  `pcb export svg` show the new title, revision, date, company and comment 1
  in the frame; recorded in the PR with a `verify` stdio drive.

## Tests

- Unit and handler tests in `crates/konnect-core/src/tools/title_block_tests.rs`
  (T1–T11), on KiCad-saved fixtures and hand-written edge files.
- Schema test: every field is advertised as `["string","null"]`, and the
  advertised field set equals the parser's.
- Ignored real-kicad-cli tests for T4, T5 and T12 (upgrade round-trip, SVG
  `<desc>` text) next to the existing `kicad_*` ignored tests.
- The in-memory plan check (step 6) is unit-tested on a deliberately wrong
  candidate (a changed byte outside the block, a wrong field), so the check
  is shown able to fail.
- Negative controls: disable the unknown-child refusal (T7 fails), the
  control-character check (T6 fails), and the no-op check (T2 fails).
