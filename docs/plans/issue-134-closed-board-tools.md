# Issue #134: the rest of the closed-board PCB tools

Tracker: https://github.com/takurot/Konnect-xai/issues/134. Stage 1 plan
(spec only, no code). Base: `main` at `1a3c0e2e`.

## Premise as found

PR #201 (merged 2026-12-04, commits `517276ea` and `0eaabb5f`, `Refs #134`)
already delivered both acceptance criteria of the issue. Its PR body leaves
three proposal items unchecked, and those are all this plan covers.

| Tool | Closed board today | Where |
|---|---|---|
| `get_component_list` | Saved file, `source: "file"` | `handle_get_component_list` (`tools/pcb_components.rs:4021`) calls `board_source::read_board` (`:4030`) |
| `find_component` | Saved file | `handle_find_component` (`pcb_components.rs:3525`) goes through `locate_footprint` (`:3554`), which calls `read_board` (`:3561`) |
| `query_traces` | Saved file | `handle_query_traces` (`tools/pcb_routing.rs:1399`), `read_board` at `:1414` |
| `get_nets_list` | Saved file | `handle_get_nets_list` (`pcb_routing.rs:1467`), `read_board` at `:1477` |
| `edit_component` | Value only, revision-checked file write | `handle_edit_component` (`pcb_components.rs:2848`). The write is gated by `attempt_ipc_write` (`:2880`), and the file branch (`:2911`) calls `edit_closed_board_value` (`:2973`): `read_consistent`, then `pcb_saved_reads::plan_value_edit`, then `persist_board_replacement` (`:1090`) |
| `place_component` | Places on the closed board. The `value` argument is optional, and without it Value is the library footprint name | `handle_place_component` (`pcb_components.rs:2344`) and `PreparedFootprintPlacement::from_library` (`:969`). The default is at `:998-1003` (IPC) and in the library block copied into `board_sexp` (file) |

The reference implementations named in the issue use the same seam:
`get_component_pads` (`pcb_components.rs:3763`), `get_pad_position`
(`:3941`), `get_board_extents` (`tools/pcb_board.rs:1996`) and
`get_netclasses` (`pcb_routing.rs:2000`). `tools/board_source.rs` owns the
`Auto`/`Live`/`Saved` choice (`BoardSource`, `:25`) and the `source` /
`source_evidence` vocabulary. Closed-board writes go through
`attempt_ipc_write` (`pcb_board.rs:290`) and `board_write_route` (`:307`), then
`write_atomic_if_unchanged` (compare-and-swap on the bytes read, plus a
readback).

Gaps that remain (unchecked in PR #201):

1. **Reference and field text on the board.** No tool sets the text of a
   footprint's Reference or of a user field (MPN, LCSC and so on), live or
   closed. `edit_footprint_fields` (`tools/footprint_fields.rs:81`, PR #229)
   edits field geometry and visibility only. Its `CHANGE_KEYS` (`:68`) has no
   text key.
2. **Schematic Value on `place_component`.** When `value` is omitted, the
   footprint still gets its library name (for example `R_0603_1608Metric`),
   even when the project schematic has a symbol with that reference.
3. **Live-only descriptions.** 19 `with_board_access(BoardAccess::LiveOnly)`
   call sites exist (`tools/mod.rs:125` defines the enum). Their
   descriptions do not consistently start with that fact. For example,
   `delete_component` says "via KiCAD IPC" (`pcb_components.rs:2084`), and
   `update_pcb_from_schematic` says "the live KiCad PCB" in its first
   sentence (`tools/sch_export.rs:191`). Tools whose handler uses the
   `ipc!` macro (`pcb_components.rs:31`) or prints "KiCAD must be running"
   itself (`pcb_routing.rs:39-44`, `:1204`) may also lack the `LiveOnly`
   marker.

Item 1 has a parity constraint from the `konnect-kicad-semantics` skill: "the
same board call must give the same board whether or not the PCB Editor is
open". A file-only Reference or field edit on `edit_component` would break
it, because that tool's live half (`set_footprint_value`) writes Value only.

## Slices (recommended order)

Each slice is one PR. The slices are independent of each other except where
noted.

### Slice 1: live-only tools say so first (small, about 100 to 200 lines plus docs)

- **Scope.** Every tool registered with `BoardAccess::LiveOnly` starts its
  served description with one fixed sentence, for example "Requires KiCad
  running with this board open; there is no saved-file fallback." Audit the
  tools that are not marked `LiveOnly` but can only answer live, and mark
  them.
- **Out of scope.** Adding file fallbacks to any of those tools.
- **Design.** Put the prefix in one place, `ToolDef::to_mcp_description`
  (`tools/mod.rs:173`), derived from `board_access`. Do not hand-edit 19
  strings. This follows the issue's "say so in the description" without a
  second copy of the rule to drift. Then remove the hand-written duplicates
  ("via KiCAD IPC", "Requires KiCAD running…") from the affected descriptions
  so the sentence appears once. Run the audit as a closed-board sweep (the
  `verify` skill, as in the issue's original E2E). Every tool that answers
  with the unreachable-KiCad error on a closed board must carry `LiveOnly`.
  A description reaches a client by two paths, so one accessor serves both.
  `to_mcp_description` feeds `tools/list` (`mcp/handler.rs:257`), and
  `load_toolbox` copies the raw `tool.description`
  (`router/meta_tools.rs:604`). Add `ToolDef::served_description()` that
  applies the prefix, and call it from both. Toolset and meta-tool
  descriptions (`meta_tools.rs:542`, `:708`) are not tool descriptions and
  stay as they are.

  Before coding, list the tools the audit actually finds and put the list in
  the PR. Known candidates:
  - `save_project` (`project.rs:60-62`) says "via KiCAD IPC" and
    "Requires KiCAD to be running", its handler calls `ipc.save_board()`
    (`project.rs:421-422`), and it has no `board_access`. Reclassifying it
    adds it to the live-only hook set, and the install tests need a look.
  - Other unmarked tools that use `ipc!` or `with_board_ipc` (`drc.rs`,
    `manufacturing.rs`, `placement.rs`, `verification.rs`, `pcb_board.rs`).
    Check each handler. A tool with a file fallback stays unmarked.
  - `update_pcb_from_schematic` (`sch_export.rs:191-216`) is `LiveOnly` but
    its `dry_run` defaults to true. If the plan phase works without a live
    board, the prefix text would be wrong for it. Verify, and if so give it
    its own wording.

  Remove the hand-written live-only wording ("via KiCAD IPC", "Requires
  KiCAD running with the (requested) board open") from the `LiveOnly` tools:
  `pcb_components.rs` (`:2084`, `:2123`, `:2171`, `:2186`, `:2268`, `:2291`,
  `:2307`), `pcb_routing.rs` (`:75`, `:93`, `:113`, `:172`) and the rest of
  the 19 call sites. `tool-directory.md` is hand-maintained and carries
  copies (lines near 67, 272 to 295). Update it by hand, because
  `crates/konnect/tests/doc_tool_counts.rs` checks only counts and names.
  The `HOOK_SKILLS` entry in `manifest.rs:128` is hook text keyed by
  `board_access`, not a tool description, so it is out of scope here.
  The installer hook (`crates/konnect/src/install.rs:151`) already selects
  tools by `board_access`, so a newly marked tool also receives the live-only
  hook. That is intended, and the PR must state it.
- **Acceptance.** `tools/list` shows the prefix on every `LiveOnly` tool and
  on no other tool. The closed-board sweep finds no unmarked tool that
  answers with the unreachable error.
- **Tests (Red first).** One registry test iterates every `ToolDef`. It
  asserts that `to_mcp_description().description` starts with the prefix if
  and only if `board_access == LiveOnly`. Run it once without the
  `to_mcp_description` change and watch it fail. Add per-tool marker
  assertions for any tool the audit reclassifies.
- **Compatibility.** Description text changes, and `tool-directory.md`
  changes with it. Behavior does not change. The hook set grows only by
  reclassified tools.
- **Risks.** Clients that cache tool descriptions see a one-time text change.
  The audit may find tools whose live-only status depends on arguments
  (`ApplyModeDependent`). Those keep their own wording.

### Slice 2: set footprint field text, live and closed (medium to large, about 600 to 900 lines with tests)

- **Scope.** Set the text of a placed footprint's Reference, Value,
  Datasheet, Description or an existing user field, on both the live path and
  the closed-board path, with the same result on both.
- **Out of scope.** Adding or removing user fields, renaming fields,
  footprint-owned `fp_text user` texts, and any schematic write.
- **Design (recommended; see Q2).** Add a `text` change key to
  `edit_footprint_fields`, not to `edit_component`. That tool already has
  the parts this edit needs:
  - field lookup by name, including user fields (`FieldKind`,
    `footprint_fields.rs:146`);
  - a batch with collected `plan_blocked` refusals;
  - `dry_run`;
  - the live path: one commit, a guard inside the commit, then a readback
    compared against the response;
  - the file path (`footprint_fields_file::plan_file`,
    `footprint_fields_file.rs:421`), which rewrites only the affected
    `property` clause, re-parses with `check_prepared` (`:638`) and writes
    with compare-and-swap.

  The `text` key adds the following:
  - Validation: `pcb_saved_reads::validate_value` (`pcb_saved_reads.rs:237`),
    which refuses control characters.
  - Reference uniqueness: this check does not exist in the footprint field
    tools yet, so it is new code. A `text` on `Reference` is refused as
    `reference_conflict` when the final board would hold the same reference
    on two top-level footprints. Evaluate the batch as a whole against the
    final state, not entry by entry:
    - setting a footprint's Reference to its own current value is a no-op,
      not a conflict;
    - an A to B swap inside one batch is allowed, because the final state is
      unique;
    - two entries that end on the same reference are refused;
    - comparison is exact and case-sensitive, as KiCad does it;
    - footprints from child sheets count, because the board is flat.

    This rule comes from the `konnect-kicad-semantics` skill. The check is
    board-wide, because the board is the only document written.
    `place_component` takes `reference` freely today. Giving it the same
    check is out of scope and is noted in the PR.
  - Wiring: the `text` key goes into `CHANGE_KEYS` and the input schema
    (`footprint_fields.rs:68-126`, `additionalProperties: false`), the field
    key list, and the tool description. The "no change" and "nothing to do"
    checks assume geometry keys, so a `text`-only edit and a `text` plus
    geometry edit each need a test.
  - Outcome rules: a live readback that differs from the requested text (for
    example KiCad normalizing it) is `ipc_outcome_unknown`, not success.
    `dry_run` returns the revision the file path would check, as the
    existing keys do. The acceptance list states both.
  - A warning in every response that changes Reference or Value. The edit is
    board-only, and Update PCB from Schematic is expected to restore the
    schematic's text. That behavior was not measured, so the warning says so.
  - `edit_component` keeps its Value contract. Its description points to
    `edit_footprint_fields` for the other fields.
- **Prerequisite measurement.** No one has measured how KiCad 10.0.8 handles
  a live `UpdateItems` that changes the text of `reference_field` or of a
  user field. `docs/plans/footprint-field-text-ext.md` §1a measured geometry
  only. Before writing the live half, measure on a board copy that the change
  lands and that `${REFERENCE}` texts follow it. If KiCad refuses or ignores
  the change, the live half returns `unsupported_capability` for that field.
  The file half then also refuses it, to keep parity, and the PR says so.
- **Acceptance.**
  - On a closed board, `text` on Reference, Value and a user field changes
    exactly that `property` token. `kicad-cli pcb export pos` shows the new
    Reference and Value.
  - The live and file results for the same request agree field by field.
  - A duplicate reference, an unknown field, a legacy `fp_text` form (as
    `unsupported_field` already does) or a control character writes nothing.
  - A batch that repeats the current text writes nothing.
- **Tests (Red first).** On the existing KiCad 10.0.8 fixture
  (`crates/konnect-core/tests/fixtures/footprint_fields_kicad10_0_8.kicad_pcb`):
  - File path: `text` on Reference, Value and `MPN`. Byte diff limited to
    that token. No-op writes nothing.
  - Refusals: `reference_conflict` (board and in-batch), control character,
    unknown field.
  - Live path against the stateful KiCad double: one commit, readback
    mismatch is `ipc_outcome_unknown`, and stale-field guard.
  - Parity: one request on both paths, compared.
  - Negative controls: disable the uniqueness check and the readback
    comparison one at a time, and see a named test fail each time.
- **Compatibility.** Additive key. Existing calls are unchanged.
- **Risks.**
  - A board-only Reference rename diverges from the schematic until the user
    re-annotates. The warning covers it, but users may expect the schematic
    to follow (see Q2).
  - The legacy `fp_text reference` form stays refused on the file path,
    while `edit_component` accepts the legacy Value form.

#### Live field-text measurements (KiCad 10.0.8, 2026-12-28)

This subsection records the prerequisite measurement above.

**Setup.** KiCad 10.0.8 (`GetVersion` reports `10.0.8`, and so does
`kicad-cli version`). A copy of `/Applications/KiCad/demos/ecc83/ecc83-pp.kicad_pcb`
was opened in one standalone PCB Editor. Before opening, the copy gained two
things on R1 (`R_Axial_DIN0207`, F.Cu, rotated -90°): a hidden user field
`MPN` = `MPN-OLD-1`, and an `fp_text user "${VALUE}"` on F.Fab. The demo
already has `fp_text user "${REFERENCE}"` on F.Fab. The API server was enabled
in a private `KICAD_CONFIG_HOME` copy, so the user's preferences were not
touched.

**Path.** No Konnect tool changes field text today, so a throwaway probe did
the work. It was a test file in `crates/konnect-ipc/tests/` that was never
committed and was deleted after the run. The probe drives the real
`KiCadIpcClient` the way `set_footprint_value` does. Each step reads R1 by
KIID with `GetItems`, sets the text of one field on the `FootprintInstance`,
and sends it with `UpdateItems` inside `BeginCommit`/`EndCommit(commit)`. The
step then does the following:

1. Reads R1 back by KIID.
2. Reads the native bounding boxes of the `${REFERENCE}` and `${VALUE}` texts
   with `GetBoundingBox` (item-only).
3. Takes a `SaveDocumentToString` snapshot.
4. Saves with `SaveDocument` and diffs the file on disk against the previous
   save.

Reference, Value, Datasheet and Description were set on the
`FootprintInstance` fields 7 to 10 only. `MPN` was set on its `Field` item in
`definition.items`. The `definition.*_field` copies arrive empty (`None`) and
were left alone.

| Step | Request | `UpdateItems` | Readback (by KIID) | `${...}` text follows | Saved file |
|---|---|---|---|---|---|
| a | Reference `R1` → `R1PROBEWIDE` | `ISC_OK`, echo equal | `R1PROBEWIDE`, exact | yes: `${REFERENCE}` box 2.20 → 10.68 mm long | only `(property "Reference" "R1PROBEWIDE"` changed |
| b | Value `1.5K` → `2K2PROBEWIDE` | `ISC_OK` | exact | yes: `${VALUE}` box 3.63 → 11.63 mm | only the Value token changed |
| c | `MPN` `MPN-OLD-1` → `MPN-NEW-134` | `ISC_OK` | exact | not applicable | only the `MPN` token changed |
| d | Datasheet `""` → `https://example.com/ds134.pdf` | `ISC_OK` | exact | not applicable | only the Datasheet token changed |
| e | Description `""` → `Probe description 134` | `ISC_OK` | exact | not applicable | only the Description token changed |
| f | Reference → `R2`, which R2 already holds | `ISC_OK`, no warning | exact; the board lists `R2` twice | yes | `"R2"` written; `kicad-cli pcb export pos` lists two `R2` rows |
| g | Reference → `""` | `ISC_OK` | `""` | yes (box shrinks to 0.53 × 0.45 mm) | `(property "Reference" ""`; pos export row has an empty Ref |
| h1 | Reference → `R` U+0001 `X` | `ISC_OK` | exact | yes | raw byte 0x01 written inside the quotes; `kicad-cli` reloads it |
| h2 | Reference → `R1` TAB `X` | `ISC_OK` | exact | yes | raw TAB written; reloads |
| h3 | Reference → `R1` LF `X` | `ISC_OK` | exact | yes (box becomes two lines) | written escaped as `"R1\nX"`; reloads; the pos CSV row breaks across two lines |
| i1 | Value → `""` | `ISC_OK` | `""` | yes | `(property "Value" ""` |
| i2 | Value → `V` U+0007 `X` | `ISC_OK` | exact | yes | raw byte 0x07 written; reloads |
| j | `MPN` → `""` | `ISC_OK` | `""` | not applicable | the property stays, as `(property "MPN" ""`; it is not removed |
| k | Reference → `R1PROBEWIDE` again | `ISC_OK` | exact | yes | written |

The "Saved file" column compares each save with the one before it. Every
step from a to j changed exactly the one `property` line it targeted, and
nothing else in the file. The first save rewrote the KiCad 9 demo in KiCad 10
form. That is why step a is diffed against KiCad's own baseline save, not
against the demo.

**What this settles for the spec.**

- **Live half.** Supported for all five kinds: Reference, Value, Datasheet,
  Description, and an existing user field. KiCad 10.0.8 accepts each change,
  the readback by KIID equals the request exactly, and the save writes exactly
  that one `property` token. None of these fields needs
  `unsupported_capability`.
- **What KiCad does not check.** KiCad performs no validation on field text
  over IPC. It silently accepts the following:
  - a duplicate Reference;
  - an empty Reference;
  - an empty Value;
  - control characters (SOH, TAB, BEL, LF).

  It also saves and reloads all of them. The checks the plan assigns to
  Konnect are therefore the only guard on both paths, and they must run
  before the write:
  - `reference_conflict`;
  - `validate_value`, whose `char::is_control` refuses TAB and LF as well.
- **Empty values.** Recommend refusing an empty Reference, which the plan
  does not yet say. KiCad keeps it, and it yields an empty Ref in position
  files. Clearing Datasheet, Description or a user field to `""` is a
  legitimate edit and keeps the property. Whether an empty Value is allowed
  is a product call for the user. KiCad accepts it.
- **Readback rule.** KiCad did not normalize any text in this run. The
  planned `ipc_outcome_unknown` on a readback mismatch stays as a guard, not
  an expected path. The readback must find the footprint by KIID, not by
  reference, because a Reference edit changes the key.
- **`${REFERENCE}` and `${VALUE}`.** Texts that use these variables follow
  the edit live. The saved file keeps the literal `${REFERENCE}`, as
  expected. KiCad resolves the variable when it draws the text.

**Not observed.**

- GUI undo of a text edit.
- How the canvas draws the text. The `${...}` result comes from bounding-box
  lengths, not from a screenshot.
- DRC or Update PCB from Schematic after a rename.
- Non-ASCII text and leading or trailing spaces.
- A locked footprint.
- A footprint on B.Cu.
- A user field on a footprint from a child sheet.
- Setting `definition.*_field` in addition to the instance field. It was not
  needed.

#### Verification of #290 on a real KiCad 10.0.8

**Setup.** On 2026-12-28, PR #290 head `9f1a6eb7` was checked against KiCad
10.0.8. Both `kicad-cli version` and the `pcbnew.app` bundle report 10.0.8.
The `konnect` binary was built from that head with
`cargo build --locked -p konnect`. A Python driver spoke MCP to it over stdio
and reused `Server` from `.claude/skills/verify/scripts/drive.py`, so each run
had its own `HOME`, `KICAD_CONFIG_HOME` and `KONNECT_STATE_DIR`.

The board was `ecc83-pp.kicad_pcb`, copied from the KiCad demos. Before
opening, R1 in the copy gained a hidden user field `MPN` = `MPN-OLD-1`.

For the live run, one PCB Editor was started with
`open -n -a "PCB Editor.app" --env KICAD_CONFIG_HOME=<private copy, API server enabled>`
and the driver got `KICAD_API_SOCKET=ipc:///tmp/kicad/api.sock`. After each
edit the driver called `save_project` and diffed the save against the one
before it. The baseline was KiCad's own save, made before the first edit.

The closed run used a second fresh copy after KiCad had quit. There, the
driver diffed the file itself after each edit.

| Step | Live (`source: ipc`) | Closed (`source: file`) |
|---|---|---|
| Reference `R1` → `R1X` | accepted; `board_only_warning` ends "not verified"; save diff is only `(property "Reference" "R1X"` | same; `fallback_reason.kind: transport_unreachable`; file diff is only that token |
| Value → `2K2` | accepted, warning present; only the Value token changed | same |
| `MPN` → `MPN-NEW-134` | accepted, no warning; only the `MPN` token changed | same |
| Datasheet `""` → URL | accepted; only the Datasheet token changed | same |
| Description `""` → text | accepted; only the Description token changed | same |
| Swap R2 ↔ R3 in one batch | accepted, warning present; exactly the two Reference tokens changed | same |
| `kicad-cli pcb export pos` on the last save | `R1X,2K2`, and the R2 and R3 rows swapped positions and values | same |
| Refuse duplicate `R2`, `""`, `REF**`, `" R1Y "`, `R` U+0001 `X`, Value `V` TAB `X` | each `plan_blocked` (`reference_conflict` or `invalid_value`); `get_component_list` unchanged; the next save is byte-identical | each `plan_blocked`; file bytes unchanged |

Every acceptance line passed, and nothing differed from what the PR claims.

The first live attempt called `save_project` with a `board` argument, which
the tool does not take. That was a mistake in the driver, not in Konnect.
Those edits were never saved. They were undone with `edit_footprint_fields`
itself: one batch of five edits named R1 by its pre-batch Reference `R1X`,
and a second batch swapped R2 and R3 back. The KiCad save made after that
held R1's original Reference, Value and `MPN`, and the run above started
from it.

**Not observed.** GUI undo, how the canvas draws the new text, DRC, and
Update PCB from Schematic after a rename.

### Slice 3: `place_component` takes the schematic Value (medium, about 300 to 500 lines)

- **Scope.** When `value` is omitted and the board's project has a root
  schematic, the placed footprint gets the Value of the schematic component
  with the same reference, on both the live and file paths. The response
  gains `value_source`: `argument`, `schematic` or `library`.
- **Out of scope.** Linking the footprint to the symbol (`path`,
  `sheetname`, `sheetfile`), copying other schematic fields, and checking
  that the schematic's `Footprint` matches the placed one. A mismatch only
  adds a warning.
- **Design.** Resolve the Value from the same netlist parser that
  `update_pcb_from_schematic` uses (`parse_exported_netlist`,
  `tools/pcb_sync.rs:1311`), so that placing a part and later syncing it
  agree. The netlist is KiCad's own resolution of hierarchical instances,
  which the semantics skill requires. The function is not shared as is,
  and two facts from the spec review shape the design:
  - `linked_netlist_components` (`pcb_sync.rs:1276`) returns only
    `design.components`, and `parse_exported_netlist` moves every symbol with
    an empty Footprint into a separate `unassigned` list (`:1329-1349`). The
    caller of `place_component` most likely holds a symbol with no Footprint
    yet, which is the issue's main case. Add a small lookup in `pcb_sync.rs`
    that reads both lists and returns a reference-to-value map. Do not reuse
    `linked_netlist_components` for this, and do not load
    `SchematicIdentity`, which this lookup does not need.
  - The only existing callers of `linked_netlist_components` are in
    `manufacturing.rs` (`:537`, `:1406`). Take the export step from there
    (`cli::export_netlist` into a tempdir, `manufacturing.rs:530-537`, same
    netlist format) and derive the schematic from the board with
    `with_extension("kicad_sch")` (`:538-540`).

  `place_component` already loads the KiCad config (`.with_kicad_config()`).
  Do the lookup before `from_library` (`pcb_components.rs:2382`) and pass the
  result as `value`. That reuses the existing explicit-value plumbing on both
  paths (`:994-1003`). Run the export with a timeout. A timeout counts as an
  export failure.
  - No schematic file, no component with that reference: fall back per Q3.
  - A duplicate reference makes the parse fail with `bail!` (`:1302-1304`),
    so it is the same case as an export failure. There is no list with two
    entries to name.
  - The export or the parse fails, including a duplicate reference or a
    timeout: no schematic value, `value_source: "library"` (per Q3), and a
    warning that carries the error text.
- **Acceptance.** In a project whose schematic has `R1` with Value `10k`,
  `place_component` with reference `R1` and no `value` places a footprint
  whose Value is `10k` (`kicad-cli pcb export pos` confirms it), with
  `value_source: "schematic"`. An explicit `value` still wins. The other
  cases behave as Q3 decides.
- **Tests (Red first).**
  - A closed-board placement in a fixture project with a hierarchical sheet,
    where the reference exists only in the child sheet instance.
  - Explicit `value` overrides the schematic.
  - Reference absent from the schematic gives the fallback.
  - A symbol with no Footprint assigned still supplies its Value (the
    `unassigned` list).
  - A duplicate reference in the schematic gives the fallback with the parse
    error as a warning.
  - Missing `kicad-cli` (fake runner) and a timeout give the fallback with a
    warning.
  - The live path against the IPC double receives the schematic Value.
- **Compatibility.** The default Value changes for schematic-backed
  references when `value` is omitted. That fixes the issue's complaint, but
  a caller that relied on the library name sees a different Value. Record
  the change in `docs/API_MIGRATIONS.md`.
- **Risks.** A `kicad-cli` subprocess runs on every placement without
  `value`, which adds roughly a second per call (an estimate, not measured).
  The `from_library` call inside `handle_add_mounting_hole`
  (`pcb_board.rs:2990`) passes `None` and must keep its current behavior.
  Thread the lookup through `handle_place_component` only.

#### Verification of #291 on a real KiCad 10.0.8

**Setup.** On 2026-12-28, PR #291 head `94b56042` was checked against KiCad
10.0.8. Both `kicad-cli version` and the `pcbnew.app` bundle report 10.0.8.
The `konnect` binary was built from that head with
`cargo build --locked -p konnect`. A Python driver spoke MCP to it over stdio
and reused `Server` from `.claude/skills/verify/scripts/drive.py`.

Each run used a fresh copy of the `ecc83-pp` demo. The copy's schematic
gained three resistors that the board lacks: `R10` (Value `4K7-VERIFY`,
Footprint set), `R11` (Value `4K7-NOFP`, Footprint empty, so it lands in the
netlist's `unassigned` list) and `R12` (Value `SCH-R12`). `R99` exists in
neither file. Every placement used
`Resistor_THT:R_Axial_DIN0207_L6.3mm_D2.5mm_P7.62mm_Horizontal`.

For the live run, one PCB Editor was started the same way as for #290. After
the placements the driver called `get_component_list` and `save_project`, and
`kicad-cli pcb export pos` read the save. The closed run used a new copy after
KiCad had quit. Two more closed copies tested export failures: one with
`kicad_cli` pointing at a missing path, one whose schematic holds `R10` twice.

| Request | Live (`source: ipc`) | Closed (`source: file`) |
|---|---|---|
| `R10`, no `value` | `value_source: "schematic"`; live readback, saved file and pos export all `4K7-VERIFY` | same; `fallback_reason.kind: transport_unreachable` |
| `R11` (no Footprint), no `value` | `value_source: "schematic"`; `4K7-NOFP` in readback, file and pos export | same |
| `R12`, `value: "22K-ARG"` | `value_source: "argument"`; `22K-ARG`, not the schematic's `SCH-R12` | same |
| `R99`, no `value` | `value_source: "library"`; `value_warning` says the schematic has no `R99`; Value is the library name | same |
| `kicad_cli` missing, `R10` | not run | placed; `value_source: "library"`; warning carries `Failed to spawn kicad-cli`; pos export shows the library name |
| `R10` twice in the schematic, `R11` | not run | placed; `value_source: "library"`; warning carries the parse error `component R10 pad 1 appears in more than one net` |

Every acceptance line passed, and nothing differed from what the PR claims.
The duplicate reference failed in the netlist parse at the net check before
the duplicate-reference check. It still took the fallback with the error text.

The first live attempt used the demo's project library
`Footprints:R_Axial_...`. The live path refused it before writing, because
that footprint's `Datasheet` property has an `unlocked` clause that Konnect
does not carry over IPC. That refusal predates #291 and is not part of it.

**Not observed.** GUI undo, how the canvas draws the placed footprints, DRC,
the export-failure cases on the live path, and the 60-second export timeout.

## Open questions for the user

- **Q1. Issue lifecycle.** Both acceptance criteria are already met by PR #201.
  Should #134 stay open for slices 1 to 3, or should it be closed with
  slices 1 to 3 filed as follow-up issues? Default if unanswered: keep #134
  open, reference it from each slice PR, and close it with the last one.
- **Q2. Where field-text editing lives.** The issue names `edit_component`.
  This plan recommends a `text` key on `edit_footprint_fields`, which already
  has the live and file field machinery. Parity rules out a file-only
  extension of `edit_component`. Also, should a Reference change be allowed
  at all as a board-only edit, given that Update PCB from Schematic reverts
  it? Default: `edit_footprint_fields` plus `text`, with Reference included
  under the uniqueness refusal and the warning.
- **Q3. `place_component` fallback when no schematic Value is found.** The
  issue offers two options: a value other than the footprint name, or making
  `value` required. Options:
  - (a) keep the library name, with `value_source: "library"` and a warning;
  - (b) refuse with `invalid_argument` and ask for `value`;
  - (c) write a placeholder such as `~`.

  Default: (a). It is non-breaking, and slice 3 already fixes every
  schematic-backed part.

## Docs touched by the slices

`tool-directory.md` (slices 1 to 3), `docs/API_MIGRATIONS.md` (slice 3, and
slice 1 if a tool is reclassified), and the `kicad-pcb` skill asset if it
describes Value or Reference editing.

## Decisions after the live measurement (slice 2)

KiCad 10.0.8 validates none of these edits, so Konnect's checks are the only guard on both paths.

- All five field kinds (Reference, Value, Datasheet, Description, existing user fields) are supported live and on the file path. None needs `unsupported_capability`.
- Required checks on both paths: `reference_conflict` (batch-final evaluation, as above) and `validate_value` (control characters, including TAB and LF).
- An empty Reference is refused (`invalid_value`). KiCad accepts it, but it breaks the position file and the BOM.
- An empty Value is allowed, because `validate_value` and the existing `edit_component` Value path allow it today, and changing that is outside this slice.
- Clearing Datasheet, Description or a user field to an empty string is allowed and keeps the property.
- The live readback finds the footprint by KIID, not by reference, because a Reference edit changes the lookup key.
- Not observed, so not claimed: GUI undo, what the canvas draws, DRC, Update PCB from Schematic after a rename, non-ASCII text, locked or B.Cu or child-sheet footprints. The PR states them as unverified.
