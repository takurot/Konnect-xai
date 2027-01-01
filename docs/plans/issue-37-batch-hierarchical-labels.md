# Issue #37: batch hierarchical labels

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "Schematic" item
"Batch hierarchical labels: a 26-signal sheet interface is 26 round trips
today". Upstream mixelpixx/Konnect#468 (no comments, no linked PR) is a design
reference only.

## Premise as found on this fork (9d5604b)

- `batch_connect_to_net` (`tools/sch_batch.rs:47-102`) advertises
  `label_type` with `enum: ["net_label", "global_label"]` (`:81-85`). The
  handler reads it with `opt_str(args, "label_type").unwrap_or("net_label")`
  (`:521`) and draws labels through `add_stub_label` (`:626`) or the
  `format_net_label` splice (`:628`). It names one net per call: `net_name`
  (or `net`) is a call argument (`:483-495`), and `pins` carries only
  `reference` and `pin_number`.
- `add_stub_label` (`tools/sch_wiring.rs:3092-3113`) knows `global_label`
  (always shape `input`) and treats every other value as a local label. A
  direct call (not through the served schema) with
  `label_type: "hierarchical_label"` would therefore write a local label and
  report success; the served dispatch refuses the value by schema first.
- The single tool `add_schematic_net_label` (`sch_wiring.rs:143-169`,
  handler `:1746-1807`) writes one hierarchical label per call:
  `sch.add_hierarchical_label(&net, shape, x, y)` then `set_rotation`
  (`:1789-1795`). Its keyword sets are `LABEL_TYPES` and `LABEL_SHAPES`
  (`:44-45`), parsed by `label_keyword` (`:1728-1744`; shape default
  `input`, `:1771`). It has no net-join guard and no readback.
- So the item is still missing: no tool writes more than one hierarchical
  label per call. A 26-signal interface is 26 `add_schematic_net_label`
  calls, each a full read, model rewrite and write.
- Pieces this plan reuses, none in `sch_wiring.rs` except as callers:
  - The schematic model (`konnect_schematic_editor`):
    `Schematic::add_hierarchical_label` (`schematic/mod.rs:247`, new uuid,
    `shape` set) and `HierarchicalLabel::set_rotation` (`label.rs:355`,
    writes `justify` from the rotation). Names are written as `SexpNode::Str`
    and escaped by the model writer (`sexp/writer.rs:48-60`: `"`, `\`, `\n`,
    `\t`, `\r`). Coordinates go through `fmt_f64` → `konnect_sexp::geometry::fmt_mm`
    (`types.rs:5-7`), the shared formatter of #18.
  - `sch_values::net_name` (blank and control characters refused) and
    `sch_values::schematic_coord` (finite, KiCad's schematic clamp).
  - Pin anchors: `resolve_placed_pin`, `pin_endpoint`, `pin_outward_direction`
    and `stub_direction(..).label_rotation`, exactly as
    `batch_connect_to_net` uses them (`sch_batch.rs:575-593`).
  - The per-sheet connectivity model of `rename_schematic_net_label`:
    `SheetNets::of(source)` and `changes_between` in
    `tools/sch_label_rename_guard.rs:162-553`. It joins every same-name
    point on a sheet whatever the label kind, which was probed against
    kicad-cli 10.0.8 for that tool (a local label `N`, a global label `N`, a
    hierarchical label `N` and a power symbol `N` on one sheet are one net;
    `docs/plans/issue-37-rename-net-label.md`, Premise).
  - The batch envelope (`outcome::BatchOutcome`, `refuse_batch`,
    `uncertain`) and the readback fault hook
    `committed_read_fault(CommittedRead::Reload)` (`tools/mod.rs:1036-1075`).
- `sch_batch` holds 13 tools (`router/registry.rs:59-64`); the cap is 20.
  `sch_wiring` holds 20 and is full.

Found while reading, not fixed here (each is a follow-up candidate, to be
confirmed by a Red test before filing):

- F1. `batch_connect_to_net` passes the pin's own net as an allowed root to
  `check_route` (`sch_batch.rs:599-605`), so a pin whose wire already
  carries label `SCL` looks like it would get a second name `SDA` without
  `would_join_nets`. The single `connect_to_net` refuses that case through
  `check_named_stub_route`'s alias check (`sch_route_safety.rs:120-160`).
  Inferred from the code; no test covers it
  (`sch_batch_route_safety_tests.rs` has five tests, none for it).
  Confirmed, filed as #293 and fixed there.
- F2. `batch_connect_to_net` reads the net with `opt_string`, not
  `sch_values::net_name`, so a name with a newline or tab is not refused.
- F3. `batch_connect_to_net`'s handler does not check `label_type` against
  its enum (above). Only direct calls reach it.

## Decision: a new tool, `batch_add_hierarchical_labels`, in `sch_batch`

Extending `batch_connect_to_net` with `label_type: "hierarchical_label"`
and `shape` was considered and rejected:

1. **It would not remove the round trips.** `batch_connect_to_net` connects
   many pins to one net. A sheet interface is many nets, one label each, so a
   26-signal interface would still be 26 calls. The request is many names in
   one call, which needs a per-item name.
2. **Its batch contract is per item.** Valid items land and refused ones are
   listed (`sch_batch.rs:53-55`, a public contract per
   `konnect-tool-write-safety`). A sheet interface wants all-or-nothing: half
   an interface leaves `import_sheet_pins` creating half the pins. Making
   the contract depend on one enum value is the split contract that #210
   argued against.
3. **The shape is per label.** One interface mixes `input`, `output` and
   `bidirectional`; a call-level `shape` on `batch_connect_to_net` could not
   express it.

The contract difference is deliberate and stated in both tool descriptions'
neighbourhood: `batch_connect_to_net`, `batch_add_wire` and the other batch
tools write per item; `batch_add_hierarchical_labels` writes all items or
none.

The new tool lives in a new module, `tools/sch_hier_labels.rs`, registered
from `sch_batch::tools()` the way `sch_label_rename::tool()` is
(`sch_batch.rs` gains one line; it is already 6048 lines, so the handler
does not go in it). `sch_batch` 13 → 14.

## Data shape

The per-item record, parsed once at the boundary:

```rust
struct HierLabelItem {
    index: usize,
    name: String,            // as written; compared via analysis_net_name
    shape: LabelShape,       // Input | Output | Bidirectional | TriState | Passive
    anchor: Anchor,
}

enum Anchor {
    Point { x: f64, y: f64, rotation: f64 },          // rotation normalised 0/90/180/270
    Pin { reference: String, pin_number: String, direction: StubDirection },
}
```

Planning turns each item into one `PlannedLabel { index, name, shape, x, y,
rotation, disposition }` with `disposition` `New { uuid }` or
`AlreadyPresent { uuid }`. A pin anchor resolves to the pin endpoint and the
rotation `stub_direction(direction, pin_outward_direction(..)).label_rotation`,
the same rotation `batch_connect_to_net` gives a label on that pin. The
response and the readback are built from `PlannedLabel`, never from the
request.

`LabelShape` is one table (keyword ↔ variant) used for both the
`inputSchema` enum and the parser; a test asserts they are equal. It holds
the same five keywords as `LABEL_SHAPES`. Moving `LABEL_SHAPES` out of
`sch_wiring.rs` so both tools share it is left to a later change that may
touch that file.

## Arguments

| Argument | Rule |
|---|---|
| `schematic` | required; `.kicad_sch` with a `kicad_sch` root, else `invalid_argument` |
| `labels` | required non-empty array of items |
| `labels[i].name` | required; `sch_values::net_name` rules (not blank, no control characters), and no leading or trailing whitespace |
| `labels[i].shape` | optional, one of `input`, `output`, `bidirectional`, `tri_state`, `passive`; default `input`, as `add_schematic_net_label` |
| `labels[i].x`, `.y`, `.rotation` | point anchor; `schematic_coord` for `x`/`y`, `schematic_rotation_arg` for `rotation` (default 0) |
| `labels[i].reference`, `.pin_number`, `.direction` | pin anchor; `direction` one of `auto` (default), `right`, `left`, `up`, `down` |
| `allow_join` | optional boolean, default `false`; `allow_join` as the wiring tools parse it |

- Each item has exactly one anchor: `x`+`y` (with optional `rotation`) or
  `reference`+`pin_number` (with optional `direction`). Both, neither, half
  of one (`x` without `y`), or `rotation` with a pin anchor, is
  `invalid_argument` naming `labels[i]`.
- Unknown item keys are `invalid_argument` naming the key (closed schema; the
  handler repeats the check for direct calls).
- A name with leading or trailing whitespace is `invalid_argument`, not
  trimmed. Measured with kicad-cli 10.0.8: a local label `" A"` and a local
  label `"A"` export as two nets, `/ A` and `/A`, so the space is part of the
  name; a parent sheet pin typed without it would not match. Trimming would
  write a different name than the caller sent; refusing makes the caller say
  which one they mean.
- A name that is bus syntax (`sch_label_rename_guard::is_bus_name`, e.g.
  `D[0..7]` or `{SDA SCL}`) is `invalid_argument`: bus hierarchical labels
  are valid KiCad, but the join guard does not model bus members. Follow-up.
- Malformed input refuses the whole batch before the file is read, with
  every malformed item listed in `outcome.failures` (`invalid_item`) and the
  first one named in the top-level error. Nothing is written.
- There is no stub wire in this slice. A pin anchor puts the label on the
  pin endpoint, as `batch_connect_to_net`'s default `stub_length: 0` does.

## Plan, guard, write (all-or-nothing)

1. Parse and validate every item (above). Read the file once
   (`read_schematic` / `read_consistent`), parse it, check the root.
2. Resolve every anchor against the parsed tree. A missing reference or pin
   is a collected failure (`not_found`); an ambiguous reference is a
   collected failure (`ambiguous_target`). Collection continues through the
   remaining items, unlike `batch_connect_to_net`'s early `refuse`.
3. Duplicates, by name compared through `analysis_net_name` (so `A/B` and
   `A{slash}B` are one name):
   - Two items with the same name: `plan_blocked` naming both indexes. One
     hierarchical label per name is one sheet pin; a fan-out inside the
     child uses local labels of the same name (`batch_connect_to_net`).
   - An existing hierarchical label of that name at the planned point
     (coincident within `COINCIDENT_TOLERANCE`) with the same shape and the
     same rotation (normalised to 0/90/180/270): `AlreadyPresent`, no write
     for that item. This makes the same call twice a no-op, and the
     `already_present` entry's rotation is the file's.
   - An existing hierarchical label of that name elsewhere on the sheet, or at
     the planned point with another shape or rotation: `plan_blocked` naming
     its uuid, position, shape and rotation. Changing an existing label's
     shape, position or rotation is out of scope, so a re-run with another
     `rotation` or `direction` is refused rather than reported present with a
     rotation the file does not hold. Cost, stated in the tool description: after a user moves an
     interface label by hand, re-running the original call is refused rather
     than a no-op; the caller drops that item or moves the label back.
   - Two items whose planned points coincide: `plan_blocked` (two labels on
     one point give that point two names).
4. If any failure was collected, refuse the batch: nothing is written,
   `outcome.status: failed`, `written: false`, empty `applied`,
   `outcome.failures` lists every failing item with its own kind. The
   top-level kind is `plan_blocked` (`operation:
   "batch_add_hierarchical_labels"`, one reason per failing item), built
   with the same `PlanBlocked` kind `sch_field_edit::plan_blocked` uses.
   The join guard (step 6) runs on the items that pass steps 2 and 3, so its
   failures are listed next to theirs in the same refusal; an item that
   failed step 2 or 3 has no join check. When every failure is a join, the
   top-level kind is `would_join_nets` instead, with the union of `nets` and `at`, so a caller
   can retry with `allow_join` without parsing reasons.
5. Candidate: each `New` item is written as a block in KiCad's layout, in
   the file's indentation and line ending (CRLF stays CRLF), and spliced in
   with `insert_before_close` before the first top-level symbol. A sheet with
   no top-level symbol gets the blocks before the root's closing paren,
   after `sheet_instances` and `embedded_fonts`; kicad-cli 10.0.8 loads that
   (`sch upgrade --force` exit 0, the label kept and moved by KiCad's own
   save; ERC reports it, so it is not dropped), measured and pinned by the
   ignored test `kicad_loads_labels_spliced_into_a_symbolless_crlf_sheet`. When every item is
   `AlreadyPresent`, skip to the response with `written: false`.
6. Net-join guard (#22), on the before source and the candidate, skipped
   when `allow_join` is true. Both checks read the analysis graph that
   `SheetNets` builds (`analysis_net_graph`, which joins same-name points
   through `merge_named_nets`, `sch_connectivity.rs` ~465), not the
   physical-links graph `check_named_stub_route` uses
   (`net_graph_for_physical_links`, `sch_route_safety.rs` ~129):
   - Merge on this sheet. `SheetNets::of(before)` and
     `SheetNets::of(candidate)`; any after-group holding items from two or
     more before-groups is a join. The added labels exist only in the
     candidate, so this needs a small variant of `changes_between` that
     accepts `before.items ⊆ after.items` and reports merges only (adding a
     label cannot split a net). It goes in `sch_label_rename_guard.rs`, the
     module that owns `SheetNets`, and its reason text names the nets and
     pins the way rename reports do.
   - Second name on the anchor's net, read on the **candidate** graph. For
     each new label, the names on its root in the candidate (every label and
     power symbol name, compared through `analysis_net_name`) must be exactly
     the item's own name. Otherwise the net would carry two names: the
     sheet's graph sees no merge, but the parent sheet pin of the new label
     joins that net off this sheet. This is the alias rule
     `check_named_stub_route` applies for `connect_to_net`. Refused as a
     join.
     Reading it on the before graph alone would miss two new items with
     different names on one existing unnamed net (two pins on one wire, or a
     point on a wire plus a pin on it): before, the net has no name; after,
     it has two, and no before-group merged. The candidate graph sees both
     names on one root. A same-name label already on the anchor's net (a
     local `P` where the new hierarchical `P` lands) leaves one name and is
     allowed. A same-name local label on another net is a merge (first
     check) and is refused: labelling an unnamed pin net `P` while a local
     `P` sits elsewhere joins the two groups. That is a real join in KiCad,
     and the tool description says so, because a caller may read it as
     over-refusal.
   - Each join is a collected failure (`would_join_nets`) for its item;
     step 4 applies.
7. In-memory plan check: re-parse the candidate, find each `New` label by
   uuid, and confirm its text, shape, `(at x y rotation)` and justify match
   the plan; confirm the candidate with the new blocks removed parses to the
   same tree as the original (every other element unchanged). A mismatch is
   an internal error, nothing written. Unit-tested on a deliberately wrong
   candidate so the check can fail.
8. `write_schematic_if_unchanged(path, &content, &candidate)`: revision
   check against the bytes read in step 1. A concurrent edit is a
   `conflict`, nothing written. The shared writer also refuses a sibling
   KiCad lock.
9. Readback through `committed_read_fault(CommittedRead::Reload)`: re-read
   the file, confirm it equals the candidate and each new uuid reads back as
   planned. A failed read or a mismatch after the write is
   `BatchOutcome::uncertain` (`mutation_outcome_uncertain`,
   `status: uncertain`, `written: null`, unsafe retry), never success.

One read, one revision-checked write, one readback.

## Orientation

- A point anchor takes `rotation` as given (normalised 0/90/180/270), and
  `set_rotation` writes the matching `justify`, as `add_schematic_net_label`
  does.
- A pin anchor takes the rotation that points the label body away from the
  symbol (`direction: "auto"`), or the named direction. This is the rule
  `batch_connect_to_net` and `connect_to_net` already use for local and
  global labels; `set_rotation` on a hierarchical label uses the same
  `reface_justify` as on a global label (`label.rs:267` and `:355`), so the
  flag shape lands outside the body. An acceptance test checks this against
  an SVG export, not only the file text.

## Parent sheet side

This slice only adds hierarchical labels inside the child sheet file. It
does not create, move or check sheet pins on the parent, and it does not
know which sheet instance or parent uses the file. The tool description and
response say so and name the next step: `import_sheet_pins` on the parent
sheet block creates the matching pins (it skips names that already have a
pin), and `validate_sheet_pins` reports labels without pins. A label in a
file reused by several sheet instances applies to every instance, because
the label is a property of the file.

A label written to the project's root sheet has no parent pin. The tool
does not resolve the project, so it cannot tell a root from a child; it
does not refuse. Open question Q3.

## Response

Built from `PlannedLabel` and the readback, never echoed from the request.
KiCad facts the warnings rest on, measured with kicad-cli 10.0.8 `sch erc
--severity-all` on `batch_connect_kicad10.kicad_sch` copies (scratch, not
committed):

- A hierarchical label on a root sheet (standalone, or the root of a
  `.kicad_pro`) gives an ERC **error** of type `pin_not_connected` ("a
  hierarchical label in the root sheet cannot connect to a non-existent
  parent sheet").
- A hierarchical label touching nothing gives `label_dangling`, an **error**
  by default.
- A hierarchical label on a single pin gives `isolated_pin_label`, a
  warning.


- `schematic`, `source: "file"`.
- `labels`: one entry per item in item order: `{index, name, shape, uuid,
  x, y, rotation, anchor, status}`, where `anchor` is `{reference,
  pin_number, direction}` for a pin anchor and `null` for a point,
  `status` is `"added"` or `"already_present"`, and `x`/`y` are the stored
  values (`round6` of what was written).
- `added_count`, `already_present_count`.
- `warnings`: `[]` or advisories that KiCad ERC flags but the tool does not
  refuse. A point anchor that touches nothing on the sheet (dangling label;
  ERC `label_dangling`, an error, until something is wired to it). A name
  that differs only by case from another label name on the sheet (ERC
  "similar labels"). A name equal to a global label or power symbol name on
  the sheet (e.g. `GND`): the parent pin would carry that global net. The
  written file is its project's root sheet (`<stem>.kicad_pro` beside it):
  ERC reports `pin_not_connected` for each hierarchical label there.
- `joins`: `[]` unless `allow_join` let a join through; then one entry per
  join with the nets and pins, as the guard reported them.
- `next_step`: a fixed string naming `import_sheet_pins` and
  `validate_sheet_pins` on the parent.
- `outcome`: the shared batch envelope. Success is `complete` with every
  index in `applied`; there is no `partial`.

## Compatibility

- Additive: one new tool. `batch_connect_to_net` and
  `add_schematic_net_label` are unchanged; `sch_wiring.rs` is not edited.
- The tool joins `ADOPTED_OUTCOME_TOOLS` (`crates/konnect-core/src/outcome.rs`) and
  `adopted_outcome_tools` in `docs/reliability-legacy-inventory.json`; the
  outcome CI gate checks both.
- `sch_batch` `tool_count` 13 → 14; its description names hierarchical
  labels. Calling the tool with `sch_batch` unloaded returns
  `toolset_not_loaded` as for the other `sch_batch` tools.

## Out of scope

- Sheet pins on the parent (use `import_sheet_pins`).
- Stub wires from a pin to the label (`stub_length`); the label sits on the
  pin endpoint.
- Bus hierarchical labels.
- Changing, moving, renaming or deleting an existing hierarchical label
  (#207 covers renames).
- Hierarchical labels in `batch_connect_to_net`.
- F1–F3 above.

## Acceptance

- A1: 26 point-anchored items with mixed shapes on a KiCad-saved child sheet
  write 26 `(hierarchical_label …)` blocks in one write; every other byte
  of the file is unchanged; the response reads back 26 uuids, positions and
  shapes.
- A2: pin-anchored items on `batch_connect_kicad10.kicad_sch` land on the
  pin endpoints with the rotation `batch_connect_to_net` gives those pins
  (left-edge pin → 180, right-edge pin → 0), and the label flag points away
  from the body in an SVG export.
- A3: the same call twice: second call writes nothing (`written: false`,
  file byte-identical), every item `already_present`.
- A4: each refusal writes nothing and lists the item(s) in
  `outcome.failures` with the expected kind: malformed item (both anchors,
  neither, `x` without `y`, unknown key, bad shape, blank or control-character
  name, bus name), missing reference or pin, duplicate name in the batch,
  existing hierarchical label of that name elsewhere or with another shape
  or rotation, two items on one point. Several bad items in one call are all
  listed, a join next to a plan failure included.
- A5: joins are refused with `would_join_nets` and the file is unchanged:
  a name already used by a local label on another net of the sheet; a pin
  whose net already carries another label name; a point on a wire that
  carries another name. With `allow_join: true` the same calls write and
  list the join in `joins`.
- A6: a mixed batch (valid items plus one refused item) writes nothing.
- A7: names with `"`, `\` and non-ASCII text are written escaped and read
  back exactly; a name containing `/` is stored as given, and `A/B` vs
  `A{slash}B` count as one name for duplicates.
- A8: a write raced by an external edit is refused by the revision check;
  the external edit survives.
- A9: a failed readback after the write is `mutation_outcome_uncertain`
  with `status: uncertain`; the file holds the new labels.
- A10: the advertised shape enum equals the parser's set; the advertised
  item keys equal the accepted keys; the handler refuses what the schema
  refuses when called directly.
- A11 (kicad-cli, no GUI): after A1 on a two-sheet project, running
  `import_sheet_pins` on the parent and exporting the netlist shows each
  parent net joined to the child net through the new labels;
  `kicad-cli sch erc --severity-all` on the project reports no
  `hier_label_mismatch` and no new violation type for the new labels other
  than `label_dangling` (an error by default) on point anchors that touch
  nothing and `isolated_pin_label` (a warning) on single-pin nets; `kicad-cli
  sch upgrade --force` on the written file changes nothing a second time
  (KiCad's own format).

## Tests (Red first)

In `crates/konnect-core/src/tools/sch_hier_labels_tests.rs`, on KiCad-saved
fixtures (`batch_connect_kicad10.kicad_sch`, `single_pin_nets_child.kicad_sch`)
and small hand-written sheets for join cases:

1. Red: calling `batch_add_hierarchical_labels` through the served dispatch
   fails with "unknown tool". Then the tests for A1–A10, each written before
   its code and seen failing for the intended reason.
2. Guard unit tests on the additions-only merge variant: a merge through a
   shared name, a merge through a wire, an unconnected label (no change),
   and the alias case.
3. Plan check (step 7) unit-tested on a candidate with one changed byte
   outside the new blocks and on a new label with the wrong rotation.
4. Readback fault: `fail_next_committed_read(CommittedRead::Reload, ..)`.
5. Further cases, each Red first:
   - two new items with different names on one existing unnamed net (two
     pins on one wire; a point on a wire plus a pin on it): `would_join_nets`
     (the candidate-graph alias rule);
   - a name-merged case: new `P` on the net of an existing local `P` is
     allowed; new `P` on another net while a local `P` exists is a merge;
   - a point anchor on a wire midpoint joins that wire's net (refused when
     the wire carries another name, written with `allow_join`);
   - stacked pins at one endpoint: two items on that point are one point
     (`plan_blocked`), one item labels both;
   - a name with a leading or trailing space: `invalid_argument`;
   - a name equal to a power symbol name on the sheet (`GND`): a warning, or
     a join when it lands on another net;
   - a name in `{slash}` form: stored as given, equal to `A/B` for
     duplicates;
   - the `SexpNode::Str` writer round trip: names with `"`, `\`, non-ASCII
     parse back through `parse_sexp` to the same string;
   - splicing into a CRLF sheet (no bare LF afterwards), a sheet without a
     trailing newline, and a sheet without a top-level symbol that ends in
     `embedded_fonts`: every other byte kept, the blocks parse.
6. Negative controls after Green: disable the merge check (A5 first case
   fails), the alias check (A5 second case and the two-names case fail),
   the in-batch duplicate check, the already-present no-op (A3 fails), the
   plan check of step 7 (its unit test fails), and the revision check (A8
   fails). Record each in the PR.
7. Ignored real-kicad-cli tests for A2 (SVG), A11 (netlist, ERC, upgrade),
   next to the existing `kicad_*` ignored tests.

What can be shown without KiCad running: every A1–A10 test (fixtures and the
dispatch), and A11 with `kicad-cli` only (netlist export, ERC, upgrade,
SVG). What cannot: that eeschema, with the project open, picks the labels up
without reload, and how the labels look and behave in the GUI's
"Sync sheet pins" dialog. Those stay as stated unverified items in the PR.
Whether eeschema locks sub-sheet files of an open project is the existing
gap #217, shared by every schematic writer.

## Docs

- `tool-directory.md`: a `batch_add_hierarchical_labels` row under
  `sch_batch`, the toolset count 13 → 14, the toolset purpose line;
  `cargo xtask fix-doc-counts` for the totals.
- `docs/API_MIGRATIONS.md`: a new "Unreleased" section for the added tool.
- `crates/konnect/assets/skills/kicad-schematic/SKILL.md`: the
  bulk-operations table (`:125`) and the `batch_connect_to_net` notes
  (`:155`, `:215`) gain a line sending sheet-interface work to the new tool
  and the parent step to `import_sheet_pins`.
- `crates/konnect/assets/skills/kicad-schematic/references/wiring-patterns.md`:
  the label-scope table (`:86`) names the batch tool for interface labels.
- The tool description and the `sch_batch` registry description. The tool
  description and the `tool-directory.md` row state: all-or-nothing, unlike
  the per-item batch tools; a same-name local label on another net makes the
  label a join (refused without `allow_join`); an existing hierarchical
  label of the name elsewhere blocks the item, including after a hand move.

## Size

About 350–450 lines for `sch_hier_labels.rs`, 40–60 lines for the guard
variant, 500–700 lines of tests, and the doc edits: one medium PR.

## Open questions (defaults applied unless the reviewer objects)

- Q1. Duplicate names inside one batch: refused (default). The alternative
  is to allow them as KiCad does, which gives one sheet pin several labels.
- Q2. Default shape when omitted: `input`, matching
  `add_schematic_net_label` (default). Making `shape` required would avoid a
  silent `input` on an output signal, at the cost of parity.
- Q3. Root sheet: not refused, warned (default). ERC reports an error for a
  hierarchical label on a root sheet (measured above), so silence would hide
  it. The tool warns when a `.kicad_pro` with the file's stem sits beside
  it, which is how KiCad names a project's root sheet; a root sheet without
  a project file beside it is not detected.
- Q4. Stub wires for pin anchors: not in this slice (default). Adding
  `stub_length` later is additive.
- Q5. Whether F1 is a real gap: confirmed or refuted by an ignored Red test
  in its own commit at the end of this branch (`test: pin the alias refusal
  gap of batch_connect_to_net`), filed as its own issue if real. Not fixed
  here.
