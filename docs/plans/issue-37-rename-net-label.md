# Issue #37: rename a placed net label in place

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "Schematic" item
"Rename a placed net label in place, keeping its position and uuid". The
upstream issue (mixelpixx/Konnect#953) is a design reference only.

## Premise as found on this fork (30857db)

- No tool changes the text of a placed label. `git grep
  '"rename_schematic_net_label"'` finds nothing. Today a caller deletes the
  label (`delete_schematic_net_label`) and adds a new one, which loses the
  uuid, the justify/effects, the field placements and any properties.
- The label tools live in `sch_wiring` (`add_schematic_net_label`,
  `delete_schematic_net_label`, `rotate_schematic_label`,
  `move_labels_by_offset`, `batch_rotate_labels`). None fits a rename without
  making its name lie: rotate takes a required `rotation`, move takes offsets
  and moves every same-name label.
- `sch_wiring` has 20 tools, the cap (`MAX_TOOLS_PER_TOOLSET`). `sch_components`
  has 19 and is about symbols. `sch_batch` has 12 and already holds
  non-batch editing tools (`add_schematic_text`, `connect_passthrough`).
- The per-sheet analysis net graph (`analysis_net_graph`) joins every point
  on the sheet that carries the same name, whatever the label kind. Probed
  against kicad-cli 10.0.8 (`sch export netlist`, hand-written sheets): on one
  sheet a local label `N` joins a global label `N`, a hierarchical label `N`
  and a power symbol `N`, pairwise and all together. Across sheets a local
  label `N` on a subsheet does not join a power symbol `N` on the root (net
  `/sub/N` stays apart from `N`). So the per-sheet graph is the right model
  for a local-label rename: every cross-sheet effect passes through a global
  label, power symbol, hierarchical label or sheet pin on this sheet.
  (`sch_project_netlist` scopes local and global names apart on one sheet,
  which disagrees with this probe; filed as
  https://github.com/takurot/Konnect-xai/issues/208, not changed here.)

## Decision: a new tool, `rename_schematic_net_label`, in `sch_batch`

- No existing label tool can take a rename honestly (above).
- `sch_wiring` is at the cap; moving an existing tool out would break callers
  that load `sch_wiring` for it. `sch_batch` ("bulk add, edit, delete and move
  schematic elements") fits: `scope: "net"` renames every label of a net in
  one write. Its toolset description gains "rename"; `sch_wiring`'s
  description names the tool so a caller looking for label editing finds it.
  Calling the tool while `sch_batch` is unloaded already returns
  `toolset_not_loaded` naming `sch_batch`.
- `sch_batch` 12 to 13 tools.

## Behavior

### Label kinds

Only local labels (`(label …)`) are renamed. A selected global or
hierarchical label is refused with `plan_blocked` and nothing is written:

- a global label's name joins nets on every sheet of the project, and a
  hierarchical label's name binds the parent sheet pin. Both changes happen
  in other files that a one-file guard cannot see.
- The refusal names the manual route (rename in eeschema, or for a
  hierarchical label `edit_sheet_pin` on the parent plus a delete/add of the
  label). Filed as https://github.com/takurot/Konnect-xai/issues/207.

### Arguments

| Argument | Rule |
|---|---|
| `schematic` | required path, `.kicad_sch` with a `kicad_sch` root (existing loader, `write_schematic_if_unchanged` refuses another root) |
| `uuid` | the label's uuid (preferred). Non-string or empty is `invalid_argument` |
| `net`, `x`, `y` | the alternative selector, as `delete_schematic_net_label` takes it: exact current text and exact position. All three required when `uuid` is absent |
| `new_name` | required; same rule as `add_schematic_net_label`'s `net` (`sch_values::net_name`): not blank, no control characters. Bus syntax is refused (below) |
| `scope` | optional, `"label"` (default) or `"net"`; one constant for schema and parser. Another value or a non-string is `invalid_argument` |
| `allow_connectivity_change` | optional boolean, default `false`; a non-boolean is `invalid_argument` |

- `uuid` together with any of `net`/`x`/`y` is `invalid_argument` (one
  selector only). Neither selector is `invalid_argument`. `null` counts as
  absent for the optional arguments.
- Selector by uuid: no label (of any kind) with that uuid is `stale_target`;
  two blocks sharing it is `ambiguous_target`.
- Selector by text and position: compared exactly (text byte-equal, position
  within 1e-6 mm as the sibling tools do). None is `stale_target` listing the
  labels of that text and their positions; more than one (any kind) is
  `ambiguous_target`.
- Bus syntax: a vector (`NAME[0..7]`) or a brace group (`{A B}`,
  `NAME{A B}`, `NAME{X}`) in `new_name` is `invalid_argument` on `new_name`,
  and in the selected label's text is `plan_blocked`: renaming would turn a
  net label into a bus label or back. A `{…}` is plain text only when it is
  one of KiCad's escape tokens (`{slash}`, `{backslash}`, `{colon}`,
  `{dblquote}`, `{quote}`, `{lt}`, `{gt}`, `{bar}`, `{comma}`, `{space}`,
  `{dollar}`, `{tab}`, `{return}`, `{brace}`, the set KiCad's
  `UnescapeString` reads; `{brace}` is checked with kicad-cli in E2E) or
  overbar / superscript /
  subscript markup (`~{…}`, `^{…}`, `_{…}`).
- Bus members: when the old or the new name (compared through
  `analysis_net_name`) is a member of a bus label of any kind on this sheet (a vector `D[0..7]` has members `D0`…`D7`; an anonymous group
  `{A B}` has `A`, `B`; a named group `USB{DP DM}` has `USB.DP`, `USB.DM`;
  vector members inside a group expand too), the call is `plan_blocked`. KiCad
  joins a net label to a same-name bus member on the sheet and the analysis
  graph does not expand bus members, so the guard cannot see that join. Bus
  aliases defined in the project are not resolved (limitation, noted in the
  tool description).
- Text variables: `${` in `new_name` is `invalid_argument`, and in the
  selected label's text `plan_blocked`: KiCad resolves the variable and the
  guard compares raw text.
- A selected label (or any `scope: "net"` target) without a `(uuid …)` is
  `plan_blocked` (KiCad always writes one; open and save the sheet in
  eeschema): readback and identity rely on it. So is a target whose uuid
  another label block shares.
- The schema refuses a non-enum `scope`, non-string `new_name` and
  non-boolean `allow_connectivity_change` at dispatch; the handler repeats
  each check for direct calls, and tests reach the handler guards directly.

### Targets

- `scope: "label"`: the selected label only.
- `scope: "net"`: every local label on this sheet whose name equals the
  selected label's name under `analysis_net_name` (so `A/B` and `A{slash}B`
  are renamed together). Same-text local labels on one sheet
  are one net in KiCad, so this renames the net's local labels together.
  Labels of other kinds that carry the same name are not renamed (see the
  old-name rule below).

### Escaping (#11)

The new text is written with `konnect_sexp::quoted` (quotes, backslashes and
the escape characters `quoted` handles), exactly as `add_schematic_net_label`
writes a name through the schematic model. No other normalisation: `/` is
written as given, as `add_schematic_net_label` does. For identity the guard
compares names through `analysis_net_name`, so `A/B` and `A{slash}B` are one
name (konnect-kicad-semantics).

### Plan, guard, write

1. Read the file (`read_consistent`), parse it, locate every label block by
   tag through the parsed tree (`find_block_starts` + parse, as
   `find_label_blocks` does), with its uuid, text, position and the byte span
   of its text token. Resolve the selector and the targets.
2. Same-name no-op: when every target's text already equals `new_name`
   byte-for-byte, return success with `already_named: true`,
   `renamed_count: 0`, no write (file byte-identical). This is checked before
   the guard, so a repeat call never fails on connectivity. A repeat by text
   and position no longer finds `net` after the first call; when no label
   matches `net` at (`x`, `y`) but exactly one local label there has text
   `new_name` byte-for-byte, that is the same no-op (`already_named: true`), not
   `stale_target`; with `scope: "net"` only when no label of the old name is
   left on the sheet. In every no-op `old_name` is the label's current text.
3. Candidate: replace only each target's text token (`SexpEdit::replace`) with
   the quoted new text. Every other byte of the file, including each target's
   `(at …)`, `(uuid …)`, effects, fields and properties, is unchanged.
4. Guard, on the before bytes and the candidate:
   - Build the per-sheet net graph for each (`analysis_net_labels`,
     `analysis_net_graph`, as the mirror guard does): same-name points of any
     kind join, as kicad-cli does on one sheet (Premise).
   - Items: every label of every kind (keyed by kind and uuid; a label without
     a uuid by kind, position and ordinal), every sheet pin (sheet uuid and
     pin name), and every placed pin whose library geometry resolves (keyed as
     the mirror guard keys them). Each item gets its net group (graph root) in
     each state.
   - A rename changes connectivity only by name, and every name joins at a
     label, so label and sheet-pin items alone decide whether the partition
     changed; pins are listed for the report. Symbols whose pin geometry does
     not resolve therefore do not block the call; the report notes them as
     unlisted.
   - Merges and splits are found by comparing which items are grouped
     together, never by root identity or by name (roots of two graphs are
     not comparable, and unlabelled nets carry generated names).
   - Merge: an after-group holds items from two or more before-groups.
     Split: a before-group's items land in two or more after-groups. Each is
     one reason naming the net names before and after and the pins of each
     side (reference and pin number, at most 8 per side then "and N more"),
     e.g. `renaming would join net /SDA (U1 pin 5, R3 pin 2) with net /SCL
     (U1 pin 6, R4 pin 2)`. When an affected group holds a hierarchical
     label, global label, power symbol or sheet pin, the reason says the net
     continues off this sheet through it, so pins on other sheets move too.
   - Old name kept: after the rename the renamed label's group still carries
     the old name (another label of any kind with that name remains on the
     net, e.g. a second local label on the same wire, a hierarchical label).
     The net would then carry two names and KiCad picks one by priority, so
     the rename might not rename the net. Refused with `plan_blocked` naming
     the labels that still carry the old name; local ones can be renamed
     with `scope: "net"`, while global, hierarchical and power holders must be
     renamed or deleted first (the reason says so). Not overridable by
     `allow_connectivity_change` (it is not a connectivity change; the call
     would not do what it says). Skipped when
     old and new names are the same name under `analysis_net_name`.
   - Merges and splits are refused with `plan_blocked`
     (`operation: "rename_schematic_net_label"`, one reason each) unless
     `allow_connectivity_change: true`; then the write proceeds and the
     response lists them in `connectivity_changes`.
   - Typical outcomes: renaming the only label of a net to an unused name
     passes; renaming one of two same-name labels on different wires (the
     name joins them) is a split; renaming to a name another local label on
     the sheet already uses, or that a global label, hierarchical label or
     power symbol on another wire of the sheet carries, is a merge (checked
     against kicad-cli, R13); renaming to a name used only on other sheets is
     neither.
5. `write_schematic_if_unchanged` against the bytes read in step 1 (revision
   check: a concurrent edit is a conflict, nothing written).
6. Read back (through `committed_read_fault(CommittedRead::Reload)` so tests
   can fail it): re-read the file, re-locate each target by uuid, and confirm
   its text is the new name, its `(at …)` is the planned one and the whole
   file equals the candidate (every target has a uuid, step 1). A failed
   read or a mismatch after the write is `mutation_outcome_uncertain` with
   the uncertain `outcome` block
   (`saved_file_uncertain`), never success and never a plain error.

### Response

Read back from the written file, never echoed from the request:

- `old_name`, `new_name`: the selected label's text before and after.
- `scope`: `"label"` or `"net"`.
- `already_named`: `true` when nothing was written.
- `renamed_count`, `renamed`: one entry per renamed label (`uuid`, `type`
  `"label"`, `x`, `y`, `rotation`), in file order.
- `net_name_after`: the name the per-sheet graph gives the renamed label's
  net after the write (KiCad's driver priority, as `name_of_root`); it can
  differ from `new_name` when a higher-priority driver such as a power symbol
  or global label sits on the same net.
- `unlisted_symbols`: references of symbols whose library pin geometry does
  not resolve; their pins are missing from `connectivity_changes` and the
  reasons (a side with none listed reads "no listed pins", never "no pins"),
  and a write with changes adds a warning naming them.
- `warnings`: `[]` or advisory strings for what KiCad ERC flags but the
  guard does not refuse: the new name equals a global label or power symbol
  name on this sheet (ERC "same local/global label"), or differs only by case
  from another label name on this sheet (ERC "similar labels"). A
  same-name global label or power symbol on another wire is a merge and is
  refused, so that warning appears only when it sits on the renamed net
  itself or on a write with `allow_connectivity_change`.
- `connectivity_changes`: `[]` unless `allow_connectivity_change` let a merge
  or split through; each entry `{kind: "merge"|"split", nets_before,
  nets_after, pins_before: [[…], …], pins_after: [[…], …]}`.

## Out of scope

- Global and hierarchical labels:
  https://github.com/takurot/Konnect-xai/issues/207.
- Renaming across sheets, or labels of a reused sheet per instance: the label
  text is a property of the file, so it applies to every instance of the
  sheet; the guard runs on the file, which every instance shares.
- Batch renames of different names in one call.
- Power symbols (their name is the symbol's Value and lib_id, not a label).

## Registry and docs

- `sch_batch` `tool_count` 12 to 13; description names renaming.
- `sch_wiring` description names `rename_schematic_net_label`.
- `tool-directory.md`: a row and the toolset count; `cargo xtask
  fix-doc-counts` for the totals.
- `docs/API_MIGRATIONS.md`: a new section for the added tool.

## Acceptance

- R1: renaming the only local label `SIG` on a wired net to `DATA` rewrites
  only its text token; uuid, `(at …)`, effects and every other byte are
  identical; response `renamed_count: 1`, `old_name: "SIG"`.
- R2: repeating R1 (by uuid, and by the original `net`+`x`+`y`) returns
  `already_named: true`; file byte-identical.
- R3: selecting by `net`+`x`+`y` gives the same result as by uuid;
  both selectors together, neither, a missing label (`stale_target`), and two
  labels at one point (`ambiguous_target`) are refused, no write.
- R4: two `SIG` labels on separate wires (one net by name), `scope: "label"`
  on one is `plan_blocked` (split) naming the pins on both sides; file
  byte-identical. With `allow_connectivity_change: true` it writes and lists
  the split; kicad-cli netlist then shows two nets.
- R5: the R4 sheet with `scope: "net"` renames both labels in one write;
  kicad-cli netlist shows the same pins on one net now named `/DATA`.
- R6: renaming to a name another local label on another net uses is
  `plan_blocked` (merge) naming both nets' pins; with the flag it writes and
  kicad-cli shows the merged net.
- R7: a second `SIG` label on the same wire: `scope: "label"` is
  `plan_blocked` (old name kept) even with `allow_connectivity_change`;
  `scope: "net"` renames both.
- R8: a global or hierarchical label selected is `plan_blocked`, no write.
- R9: `new_name` blank, with a newline, non-string, bus syntax (`D[0..7]`,
  `{A B}`, `X{Y}`), `${VAR}`; `scope` invalid; `allow_connectivity_change`
  non-boolean: `invalid_argument` naming the field at the handler (direct
  call); no write. The served schema refuses the type and enum cases
  (non-string `new_name`, non-enum `scope`, non-boolean flag); the content
  rules are handler-only.
- R10: a name with `"` and `\` is written escaped and reads back exactly;
  kicad-cli loads it.
- R11: a write raced by an external edit between read and write is refused
  by the revision check; the external edit survives.
- R12: a failed reload after the write is `mutation_outcome_uncertain` and
  the file holds the new name.
- R13: renaming a local label to the name of a power symbol, global label or
  hierarchical label on another wire of the same sheet is `plan_blocked`
  (merge); the kicad-cli netlist of the same rename written with the flag
  shows the merge (the guard's model matches KiCad). Plain text with escape
  tokens and markup (`A{slash}B`, `~{RST}`) is accepted.
- R15: renaming to or from a member of a bus label on the sheet (`D3` with a
  `D[0..7]` label; `USB.DP` with `USB{DP DM}`) is `plan_blocked`; no write.
- R16: a label without a uuid is `plan_blocked`; no write.
- R17: `scope: "net"` renames `A/B` and `A{slash}B` labels together.
- R18: `warnings` names a same-name global label on the sheet and a
  case-only difference; `net_name_after` reports a power symbol's name when
  one sits on the renamed net.
- R14 (real KiCad): kicad-cli netlist before and after R1 has the same pin
  partition with the net renamed; ERC loads the file.

## Tests

- Unit and handler tests in
  `crates/konnect-core/src/tools/sch_label_rename_tests.rs` (R1–R13,
  R15–R18), the guard tested directly and through the tool.
- Schema: advertised `scope` enum equals the parser's accepted set; the
  served schema refuses a non-enum `scope`.
- Ignored real-kicad-cli tests for R4, R5, R6, R13 (merge with a global
  label, hierarchical label and power symbol) and R14 next to the existing
  `kicad_netlist_*` tests, plus a `verify` stdio drive recorded in the PR.
- Guard unit tests on hand-built before/after sheets (merge, split, none).
- Negative controls: disable the merge/split check (R4 fails), the old-name
  rule (R7 fails) and the bus-member refusal (R15 fails).
