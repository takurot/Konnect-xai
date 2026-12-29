# Issue #37: power symbols on named pins, and one symbol for a row of pins

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "Schematic" items

- (a) "`add_power_symbol` on a named pin". Upstream mixelpixx/Konnect#727,
  PR mixelpixx/Konnect#782.
- (b) "Join nearby pins on one rail under a single power symbol"
  (`batch_add_power_symbol`). Upstream mixelpixx/Konnect#856, PR
  mixelpixx/Konnect#857.

Both upstream PRs are open and are design references only. Nothing is ported.

## Premise as found on this fork (27f6811)

- The issue's line reference (`sch_wiring.rs:2121-2128`) is stale. The
  schema of `add_power_symbol` is now `tools/sch_wiring.rs:239-258`. It
  requires `schematic`, `power_net`, `x`, `y` and takes `rotation` (default
  0). Nothing in it names a pin, so item (a) is still missing.
- No tool named `batch_add_power_symbol` exists, and no tool joins pins under
  one power symbol (grep of `tools/` and `router/registry.rs`). Item (b) is
  still missing.
- `handle_add_power_symbol` (`sch_wiring.rs:2313-2505`):
  - reads `power_net` with `require_str` (`:2318`) and builds
    `lib_id = "power:{power_net}"` (`:2356`). The net name is also the
    library symbol name. A rail without a `power:<name>` symbol in the
    resolved libraries is `lib_symbol_not_found` (`:2361-2363`).
  - snaps `x`/`y` to 1.27 mm (`:2339`) and takes `rotation` through
    `schematic_rotation_arg` (`:2330`).
  - loads the model (`cse::Schematic::load`), checks sheet-instance state
    (`:2342-2348`), and numbers `#PWR` with the lowest free number
    (`next_pwr_number`, `:2302`; `format_designator`, `:2353`).
  - embeds the library definition with `cse::library::ensure_lib_symbol`
    (`:2361`). That call keeps an embedded `power:<name>` as it is and
    otherwise embeds the flattened library node
    (`konnect-schematic-editor/src/library.rs:242-267`). The Value is
    `power_net` through `PlacementFields::resolve` (`:2365`).
  - writes with `sch.overwrite()` (`:2466`). That save is revision-checked
    against the bytes read (`atomic_write_revision`,
    `schematic/mod.rs:162-188`). It then calls `add_pin_midwire_junctions`
    (`tools/mod.rs:1583-1638`), which re-reads the file and, when the power
    pin lands mid-wire, writes a second time. The response is the placement
    readback (`placed_component_readback`, `:2487`), with `added_power` and
    `junctions_added`. A failure after the first write is
    `saved_file_uncertain` (#196).
  - has no net-join guard and no `allow_join`. A symbol placed on a net that
    already carries another name gives that net a second name, and nothing
    refuses it (defect D1 below).
- `connect_to_net` (`sch_wiring.rs:2924-3041`) takes `reference` +
  `pin_number` or `pin_x` + `pin_y` (`:2948-2994`), with `direction`
  (`auto`, `right`, `left`, `up`, `down`) and `stub_length` (default 2.54).
  It resolves the pin with `resolve_placed_pin` (`:3232-3295`), which refuses
  a reference that names two placements of one unit or of different symbols
  as `ambiguous_reference` (`:3252-3262`). It takes the endpoint from
  `pin_endpoint` and the outward direction from `pin_outward_direction`
  (`konnect-sexp/src/schematic.rs:1149`, which is the pin's own angle plus
  180, transformed and snapped to a quadrant). Its join guard is
  `check_named_stub_route` (`sch_route_safety.rs:120-160`).
  `resolve_pin_endpoint` (`:3218`) is the same lookup returning only the
  point.
- Power symbols in the connectivity model:
  - `power_symbol_labels` (`konnect-sexp/src/schematic.rs:883-920`) turns
    each placed symbol whose embedded definition carries `(power)` into a
    `Label { kind: PowerSymbol, net: <Value>, uuid: <symbol uuid> }` at each
    `power_in` pin endpoint. The name is the placed Value, not the library
    name. A symbol whose definition is not embedded is skipped, so the guard
    must read a candidate that already holds the embedded definition.
    `PWR_FLAG` has a `power_out` pin and names no net.
  - `extract_legacy_power_pin_labels` (`schematic.rs:928`) turns hidden
    `power_in` pins on ordinary symbols into labels named by the pin name.
  - `analysis_net_labels` (`sch_connectivity.rs:747-757`) feeds both to
    `analysis_net_graph`, which joins same-name points through
    `merge_named_nets` (`:465`). On one sheet a local label `N`, a global
    label `N`, a hierarchical label `N` and a power symbol `N` are one net,
    as measured with kicad-cli 10.0.8 for `rename_schematic_net_label`
    (`docs/plans/issue-37-rename-net-label.md`, Premise).
  - `SheetNets` (`sch_label_rename_guard.rs:162-412`) keys items by uuid. It
    skips `#`-prefixed placements as pins (`:271`), so a power symbol is an
    `Item::Label` with kind `power symbol` and id = its uuid.
    `names_on_label_net(uuid)` (`:356`) works on it unchanged.
    `merges_from_additions` (`:579-620`) is the merges-only variant added for
    `batch_add_hierarchical_labels`.
- KiCad 10.0.8's stock `power.kicad_sym`
  (`/Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols/`) has 102
  symbols. All are `(power global)`, none `(power local)`. Of the 101
  `power_in` pins, all sit at `(at 0 0 a)` with `a` = 270 for 12 symbols
  (GND, GNDA and the other grounds) and 90 for 89, which include `VCC`,
  `-12V`, `VEE`, `VSS` and `VSSA`. The pin angle points from the connection
  point into the body. A rule that picks up or down from the net name would
  therefore turn `VSS` and `-12V` the wrong way. Orientation must come from
  the embedded definition's pin angle.
- The batch tools in `sch_batch.rs` write per item ("valid items land, each
  refused item is listed by index", `:53`, `:114`, `:154`, `:184`, `:216`,
  `:244`, `:304`), except `batch_add_hierarchical_labels`
  (`sch_hier_labels.rs:36-88`), which is all-or-nothing, and the
  remove/rename form of `batch_edit_schematic_components` (`:249`). The
  hierarchical-labels tool is the template for (b): one read, a plan, the
  join guard on `SheetNets::of(before)` and `SheetNets::of(candidate)`, an
  in-memory plan check, `write_schematic_if_unchanged`, a readback through
  `committed_read_fault(CommittedRead::Reload)`, and the shared
  `BatchOutcome` envelope (`sch_hier_labels.rs:347-408`).
- Toolset slots (`router/registry.rs`): `sch_wiring` 20 of 20 (`:45`; 20
  `tool!(` in `sch_wiring.rs`), `sch_batch` 14 of 20 (`:63`). The cap test is
  `no_toolset_exceeds_max_size` (`router/mod.rs:424`).
- `sch_wiring.rs` is 5775 lines and `sch_batch.rs` 6049.

## Defects found while reading (not fixed here)

Each is inferred from the code. A Red test confirms or refutes it before it
is filed.

- D1. `add_power_symbol` has no join guard. A GND symbol placed on a point of
  a net labelled `SIG` names that net `GND` as well. A point on a crossing of
  two unconnected wires gets a junction from `add_pin_midwire_junctions` and
  joins the two wires' nets. `connect_to_net` refuses the first case through
  `check_named_stub_route` (`sch_wiring.rs:3008`). Slice A fixes this for
  both anchor modes.
- D2. `add_power_symbol` writes twice (`sch_wiring.rs:2466`, then
  `tools/mod.rs:1631-1636`). Each write is revision-checked, but the second
  is checked against its own re-read. A concurrent edit made between the two
  writes is kept, and the junction lands on top of it unchecked against the
  plan. Slice A replaces this with one write.
- D3. `power_net` is not validated (`sch_wiring.rs:2318`). A blank name or a
  name with a control character becomes `lib_symbol_not_found` instead of
  `invalid_argument`.
- D4. `connect_to_net` reads `direction` with `opt_str` (`sch_wiring.rs:2933`)
  and `stub_direction` falls back to `right` for an unknown value
  (`tools/mod.rs:1557-1560`). Only direct calls reach it, because the served
  schema has an enum. It is the same class as F3 in the hierarchical-labels
  plan.

## Decision

Slice A extends `add_power_symbol` with a pin anchor. Slice B adds a new tool,
`batch_add_power_symbol`, in `sch_batch`. B is a new tool, not a `pins` mode
of `add_power_symbol`, for three reasons:

1. **The contract differs.** `add_power_symbol` returns one placement
   readback. B plans a layout over a set of pins, writes stubs, a bar,
   junctions and several symbols, and needs the `BatchOutcome` envelope. One
   tool with two response shapes and two failure contracts, chosen by which
   arguments are present, is the split contract that #210 argued against.
2. **The arguments differ.** B needs `pins[]`, `max_gap` and `stub_length`.
   A needs `x`/`y`/`rotation` or `reference`/`pin_number`/`direction`. Folding
   B into A's schema makes every argument conditional on two others.
3. **The toolset fits.** A batch tool belongs in `sch_batch`, which has room
   (14 of 20). A mode of `add_power_symbol` would stay in `sch_wiring`, where
   it costs no slot but drags the batch envelope into a full toolset's
   single-item tool.

B reuses everything A builds: the anchor resolution, the orientation rule, the
symbol builder and the join guard. That is why A lands first.

## Shared pieces (built in slice A, reused in slice B)

### Module

A new module `tools/sch_power.rs` holds the tool definition, the handler, the
symbol builder and the orientation rule. `sch_wiring::tools()` keeps its slot
and registers `super::sch_power::tool()`, the way `sch_batch` registers
`sch_hier_labels::tool()`. The first commit of slice A moves
`handle_add_power_symbol` and `next_pwr_number` out of `sch_wiring.rs`
unchanged. The tests stay in `sch_wiring.rs` and import the moved handler.
Later commits change behaviour in the new file only, so the move is reviewable
on its own.

### Symbol builder

`handle_add_power_symbol` lines 2350-2448 become one function:

```rust
pub(crate) struct PowerSymbolPlan {
    uuid: String,
    reference: String,      // "#PWR<n>", lowest free, one per new symbol
    lib_id: String,         // "power:<power_net>"
    at: (f64, f64),         // the power pin's endpoint, as written
    rotation: f64,          // 0 | 90 | 180 | 270
}

fn add_power_symbol_to(
    sch: &mut cse::Schematic,
    context: &SheetInstanceContext,
    power_net: &str,
    plan: &PowerSymbolPlan,
) -> ComponentTargetUnit;   // the bound placement that the readback checks
```

It embeds the definition, builds the fields from the library anchors, writes
one instance entry per `context.instance_paths`, and returns the placement for
`placed_component_readback`. B calls it once per symbol, with references
allocated in one pass so two new symbols never share a number.

### Definition checks

After `ensure_lib_symbol`, the embedded definition must carry `(power)`.
Otherwise the call is `invalid_argument` on `power_net` ("not a power symbol"),
because the symbol would not name the net that the response claims. For a pin
anchor the definition must also have exactly one pin. Its angle is the input
to the orientation rule. `PWR_FLAG` passes both checks. Its `power_out` pin
names no net, so the join guard sees nothing to refuse.

### Orientation rule

The power symbol's pin is at its origin, angled into the body at `a`, which
is read from the embedded definition. For a requested body direction `d` (a
quadrant, Y up, as `pin_outward_direction` returns it), the rotation is the
`r` in {0, 90, 180, 270} for which
`transform_direction(a, PinTransform { rotation_deg: r, .. })` equals `d`.
The rule searches the four quadrants instead of writing `d - a`, so it uses
the transform that every other placement uses and cannot disagree with it in
sign. Examples, from stock definitions: GND (`a` = 270) on a bottom-facing pin
gets 0, VCC (`a` = 90) on a top-facing pin gets 0, and VCC on a right-facing
pin gets 270. A unit test covers all 16 pairs, and an SVG export checks the
rendered direction in acceptance.

### Join guard (#22)

Adding a power symbol names a net. Both slices run the same check on
`SheetNets::of(before)` and `SheetNets::of(candidate)`. The candidate already
holds the embedded definition, the symbols, the wires and the junctions, so
the guard sees exactly what KiCad will load. The check is skipped when
`allow_join` is true, and each join is then listed in `joins`.

- **Second name.** For each new symbol, `names_on_label_net(uuid)` on the
  candidate, minus `analysis_net_name(power_net)`, must be empty. This
  refuses a pin whose net carries a local, global or hierarchical label of
  another name, another power symbol's name, or a hidden power pin's name
  (`extract_legacy_power_pin_labels`). It also refuses two rails that would
  end up on one net.
- **Foreign merge.** `merges_from_additions(before, after)`. A merge is
  allowed only when every before group in it is either a requested anchor's
  group or a group whose only name is `power_net`. Anything else means a new
  junction, stub or bar reached a net that the caller did not name. This
  needs two small additions in `sch_label_rename_guard.rs`:
  `SheetNets::root_at(x, y)` and the before roots on `AddedMerge`
  (about 30 lines). An existing group named `power_net` is merged on
  purpose. That merge is the point of the call.

A refusal is `would_join_nets` with `nets` and `at`, as in
`batch_add_hierarchical_labels::refuse_joins`. The message tells the caller
to set `allow_join: true` to join the nets explicitly.

### Write, then read back

One read (`read_consistent`), the model built from those bytes
(`cse::Schematic::from_source`), symbols and mid-wire junctions added in
memory, `candidate = sch.to_source()`. The candidate is planned and checked,
then written with `write_schematic_if_unchanged(path, before, candidate)`. A
concurrent edit is a `conflict`, and nothing is written. The shared writer
also refuses a sibling KiCad lock. After the write, the file is re-read
through `committed_read_fault(CommittedRead::Reload)`. It must equal the
candidate, and each new symbol must pass `placed_component_readback`. A
failure after the write is `mutation_outcome_uncertain`, never success.

The mid-wire junction pass moves before the write. A new pure function,
`pin_midwire_junctions(tree, reference) -> Vec<(f64, f64)>`, is split out of
`add_pin_midwire_junctions` (`tools/mod.rs:1583`), and the in-memory model
gets those junctions. The guard must see them because a power pin mid-wire is
not connected in KiCad without a junction. This removes D2's second write for
`add_power_symbol`. `add_schematic_component` (`sch_components.rs:772`) keeps
calling the two-write wrapper. Its fault test for `CommittedRead::Junctions`
stays. The `add_power_symbol` fault test on that read
(`sch_wiring.rs:5766`) is rewritten for `CommittedRead::Reload`, because the
junction read no longer happens after the write.

### Escaping (#11) and coordinates (#18)

`power_net` reaches the file only as `SexpNode::Str` values: the `lib_id`, the
Value property and the instance data. The model writer escapes `"`, `\`,
`\n`, `\t` and `\r` (`sexp/writer.rs:48-60`). The name is validated first by
`sch_values::net_name` (not blank, no control characters) with no leading or
trailing whitespace. That rule is the one `batch_add_hierarchical_labels`
uses, and it fixes D3. Coordinates go through the model writer's `fmt_f64`,
which calls `konnect_sexp::geometry::fmt_mm`. Responses use `round6` of the
written value.

## Slice A: `add_power_symbol` on a named pin

### Data shape

```rust
struct PowerRequest {
    power_net: String,
    anchor: PowerAnchor,
    allow_join: bool,
}

enum PowerAnchor {
    Point { x: f64, y: f64, rotation: f64 },    // snapped to 1.27 mm, rotation normalised
    Pin { reference: String, pin_number: String, direction: BodyDirection },
}

enum BodyDirection { Auto, Right, Left, Up, Down }   // one table for schema and parser
```

The plan is one `PowerSymbolPlan`, or `AlreadyConnected { reference, uuid,
at }` for an existing symbol. The response is built from the plan and the
readback, never from the request.

### Arguments

| Argument | Rule |
|---|---|
| `schematic` | required; `.kicad_sch` with a `kicad_sch` root |
| `power_net` | required; `net_name` rules, no leading or trailing whitespace; must resolve to a `(power)` definition |
| `x`, `y`, `rotation` | point anchor, as today: `schematic_coord`, snapped to 1.27 mm; `rotation` through `schematic_rotation_arg`, default 0 |
| `reference`, `pin_number` | pin anchor; `reference` may be a placement uuid, as in `connect_to_net` |
| `direction` | pin anchor only; `auto` (default), `right`, `left`, `up`, `down`; the way the symbol body points |
| `allow_join` | optional boolean, default `false` |

- A call gives exactly one anchor. Both anchors, neither, half of one (`x`
  without `y`, `reference` without `pin_number`), `rotation` with a pin
  anchor, or `direction` with a point anchor is `invalid_argument` naming the
  field, before the file is read.
- `x` and `y` leave the schema's `required` list. The advertised `rotation`
  default of 0 stays, described as "point anchor only".
- The handler repeats the schema's checks for direct calls, including the
  `direction` enum, so D4 does not repeat here.

### Placement

- **Point anchor.** Unchanged: the symbol origin is the snapped point, with
  `rotation` as given.
- **Pin anchor.** The symbol origin, which is its power pin, is the target
  pin's endpoint from `resolve_placed_pin` + `pin_endpoint`. It is not
  snapped, so an off-grid pin is still reached. Upstream measured this on
  KiCad's `hv_converter` demo: snapping C4 pin 2 at (149.352, 84.328)
  missed the pin. The rotation comes from the orientation rule, with `d` =
  `pin_outward_direction` for `auto`, or the named direction.
- No stub wire in this slice. The symbol sits on the endpoint, as most stock
  demos draw it. A `stub_length` can be added later without breaking callers
  (Q3).
- A missing reference or pin is refused with the existing message, as
  `connect_to_net` refuses it. An ambiguous reference is
  `ambiguous_reference` (`ambiguous_reference_result`). Nothing is written in
  either case.

### Idempotency

- **Pin anchor.** If a placed symbol with the same `lib_id` already has its
  pin on the target pin's net (the same root in the analysis graph of the
  file as read), the call writes nothing. It returns
  `already_connected: true` with that symbol's reference, uuid and position.
  The net test covers a symbol on the pin and a symbol reached through a
  wire. Upstream measured that an endpoint-only test still stacked a
  duplicate after a wired rail. Same-name joins count as the same root, so a
  pin already on `GND` through a local `GND` label and a GND symbol elsewhere
  on the sheet is also `already_connected`. KiCad treats that net as `GND`
  already.
- **Point anchor.** A symbol with the same `lib_id` whose pin is already at
  the snapped point is `already_present`, with no write. A second GND symbol
  elsewhere on a GND net is still placed, because a caller can want two
  arrows on one rail for readability (Q2).

### Response

The current fields stay: the placement readback, `added_power`, and
`junctions_added`. New fields:

- `anchor`, which is `{reference, pin_number, direction}` (the resolved
  direction name) or `null`.
- `already_connected`, a boolean that is `false` after a write.
- `joins`, which is `[]` unless `allow_join` let a join through.
- `warnings`, which lists what KiCad ERC flags but the tool does not refuse:
  a symbol touching nothing, and a hidden target pin.

The no-write responses carry `written: false`. This slice does not move
`add_power_symbol` to the `BatchOutcome` envelope (Q8).

### Compatibility

- Point calls write the same file as before, except when they would join
  nets. Those calls are now refused with `would_join_nets` unless
  `allow_join` is true (D1). An exact duplicate at the same point is now a
  no-op. Both changes go in `docs/API_MIGRATIONS.md` as behaviour changes.
- One write instead of two. A failure that used to leave the symbol without
  its junction now leaves nothing or both.
- `power_net` values that were `lib_symbol_not_found` because they were blank
  or held a control character are now `invalid_argument`.

### Tests (Red first)

The tests go in a new `tools/sch_power_tests.rs`. They use a KiCad-saved
fixture, `power_on_pin_kicad10.kicad_sch` (see the fixture paragraph below),
plus the existing `batch_connect_kicad10.kicad_sch` and small hand-written
sheets for join cases.

1. Red: through the served dispatch, a pin-anchored call is refused by the
   schema today (`x`, `y` required). Each test below is written before its
   code and is seen failing for the intended reason.
2. Pin anchors facing each of the four ways, on a rotated part and a
   mirrored part. Each symbol lands on the endpoint with the expected
   rotation for GND, VCC and `-12V`. The expected endpoints and rotations are
   literals from the fixture's README, not values computed by the code under
   test.
3. The multi-unit power pin of a dual op-amp resolves to the unit that owns
   it. An ambiguous reference is refused, and the file is byte-identical.
4. An off-grid pin gets an unsnapped symbol. A point call at the same spot
   is snapped as before.
5. Argument refusals: both anchors, neither, half anchors, `rotation` with a
   pin, `direction` with a point, an unknown `direction` in a direct call, a
   blank `power_net`, `power_net` with a newline. Each case writes nothing.
6. Join guard. A pin on a net labelled `SIG` is refused. A point on a wire
   labelled `SIG` is refused. A point on a crossing of two unconnected wires
   is refused. A pin whose symbol has a hidden `VCC` power pin on the same
   net is refused for GND. Each case writes with `allow_join: true` and lists
   the join. A pin already on an unnamed net with other pins is allowed,
   because the caller named it.
7. Idempotency: the same pin call twice. The second call writes nothing and
   reports `already_connected` with the first symbol's reference. A pin wired
   to an existing GND symbol is `already_connected`. The same point call
   twice gives `already_present` on the second call.
8. One write: a power pin landing mid-wire gets its junction in the same
   write. A fault injected after the write
   (`fail_next_committed_read(CommittedRead::Reload, ..)`) is
   `mutation_outcome_uncertain`, and the file holds both the symbol and the
   junction.
9. A write raced by an external edit is refused by the revision check, and
   the external edit survives.
10. The orientation rule's 16 pairs, as a unit test.
11. A `power_net` with `"` and `\` that resolves through a project library
    is written escaped and read back exactly.
12. The advertised `direction` enum equals the parser's table.
13. Negative controls after Green, each recorded in the PR: disable the
    second-name check (6, first case, fails), the foreign-merge check (6,
    crossing case, fails), the in-memory junction (8 and the crossing case
    fail), the idempotency check (7 fails), the revision check (9 fails), and
    build the candidate without the embedded definition (every case in 6
    passes vacuously, which proves the guard needs it).
14. The existing `power_symbol_tests` and
    `committed_power_symbol_readback_tests` in `sch_wiring.rs` pass unchanged
    except for imports.

### Fixture

`crates/konnect-core/tests/fixtures/power_on_pin_kicad10.kicad_sch`, with a
`.README.md`. It is built through Konnect against stock `Device`,
`Amplifier_Operational` and `power`, then saved by `kicad-cli sch upgrade
--force` (10.0.8). It holds pins facing each way, a mirrored resistor, an
LM358 with its power unit placed apart, an off-grid pin, and a symbol with a
hidden power pin. The README records the ERC pin positions that KiCad reports
for each target, as the oracle.

### What headless kicad-cli can show

- `kicad-cli sch export netlist` after each acceptance call. Each target pin
  is on the rail net, and no other net changed. The netlist is frozen next to
  the fixture.
- `kicad-cli sch erc --severity-all` before and after. The inventories are
  compared by type. No new `pin_not_connected` or `endpoint_off_grid` for
  the new symbols. `power_pin_not_driven` is reported as it was before,
  because it depends on the design and not on placement.
- `kicad-cli sch upgrade --force` on the written file. A second run changes
  nothing.
- `kicad-cli sch export svg`. The rendered arrow points away from the body
  on each target.

Headless kicad-cli cannot show three things. Eeschema with the project open
might not pick up the change without a reload. How the symbols look next to
neighbouring labels in the GUI is not checked. Eeschema's own auto-junction
on a later hand edit is not checked either. Those stay as stated unverified
items in the PR. Sub-sheet file locking is the existing gap #217.

### Docs

- `tool-directory.md`: the `add_power_symbol` row names the pin anchor,
  `direction`, `allow_join` and the no-op.
- `docs/API_MIGRATIONS.md`: an "Unreleased" entry with the new arguments, the
  join refusal on point calls, the no-op, the single write and the
  `invalid_argument` for bad names.
- `crates/konnect/assets/skills/kicad-schematic/SKILL.md` (`:122`, `:170`)
  and `references/wiring-patterns.md` (`:14`, `:34`, `:40`, `:56`, `:75`):
  the recipes name the pin (`add_power_symbol` with `reference` +
  `pin_number`) instead of a coordinate.
- The tool description: the pin anchor, the orientation rule, the join
  refusal and the no-op.

No toolset count changes. `sch_wiring` stays at 20.

### Size

About 120 lines moved, 250 to 300 lines new or changed in `sch_power.rs`,
40 lines in `sch_label_rename_guard.rs`, 20 lines in `tools/mod.rs` for the
pure junction finder, and 500 to 650 lines of tests, plus the fixture and
docs. One medium PR.

## Slice B: `batch_add_power_symbol`

### Data shape

The per-item record comes first:

```rust
struct RailPin {
    index: usize,
    reference: String,
    pin_number: String,
}
```

Planning folds the items into points, then groups the points:

```rust
struct RailPoint {
    indexes: Vec<usize>,      // stacked pins at one endpoint fold into one point
    at: (f64, f64),           // pin endpoint, unsnapped
    outward: Quadrant,        // pin_outward_direction; stacked pins must agree
    state: PointState,        // Open | AlreadyOnRail { reference, uuid }
}

enum Layout {
    Single { point: RailPoint, symbol: PowerSymbolPlan },
    Bar {
        points: Vec<RailPoint>,              // sorted across the row
        stubs: Vec<((f64, f64), (f64, f64))>,
        bar: ((f64, f64), (f64, f64)),
        junctions: Vec<(f64, f64)>,
        symbol: PowerSymbolPlan,             // on the middle stub's end
    },
}
```

The response, the plan check and the readback are built from `Layout`.

### Arguments

| Argument | Rule |
|---|---|
| `schematic` | required; `.kicad_sch` with a `kicad_sch` root |
| `power_net` | required; the same rules as slice A; one rail per call |
| `pins` | required non-empty array of `{reference, pin_number}`; closed item schema |
| `max_gap` | optional mm, ≥ 0, default 10.16 (four grid steps); the largest gap between neighbours in one row, inclusive |
| `stub_length` | optional mm, > 0, a multiple of 1.27, default 2.54; the stub from each pin to the bar |
| `allow_join` | optional boolean, default `false` |

Malformed items refuse the whole call before the file is read. Every
malformed item is listed in `outcome.failures` with `invalid_item`. Two items
naming the same pin are `plan_blocked`. A refusal never drops an item.

### What "nearby" means

1. Resolve every item with `resolve_placed_pin` + `pin_endpoint` +
   `pin_outward_direction`. A missing pin is `not_found` (`outcome::NOT_FOUND`)
   and an ambiguous reference is `ambiguous_reference`, both as
   `sch_hier_labels::place` records them (`sch_hier_labels.rs:252-258`).
   Collection continues through the remaining items, so all failures are
   listed.
2. Fold items whose endpoints coincide (`COINCIDENT_TOLERANCE`) into one
   point, for example the VSS pins 23, 35 and 47 of an STM32. Stacked pins
   whose outward directions differ cannot share a stub and are
   `plan_blocked`.
3. Mark each point that is already on the rail by the slice A test (a
   symbol with this `lib_id` on its net). Those points are skipped and
   reported as `already_connected`.
4. Group the remaining points by outward direction, then by depth, which is
   the coordinate along that direction. Depth must match exactly within
   `COINCIDENT_TOLERANCE`, so pins that end on one row group together (Q6).
   Within a group, sort across the row and split wherever the gap between
   neighbours exceeds `max_gap`. Pins from different symbols group together,
   which covers a row of decoupling capacitors.
5. A run of two or more points becomes a `Bar`, and a lone point becomes a
   `Single`.

### Layout

- **Bar.** Each stub runs `stub_length` outward from its pin. The bar is one
  wire across the stub ends. A junction goes at each interior stub end, where
  a stub meets the bar mid-span. The symbol goes on the middle stub's end.
  For an even count, that is the lower-index stub of the two middle ones,
  in across-row order. Its rotation is the orientation rule with `d` = the
  group's outward direction. The symbol pin lands mid-bar on a junction
  already planned, so it needs no extra dot. Pin endpoints are not snapped.
  The stubs and the bar start from them and move in multiples of 1.27, so
  points on grid stay on grid.
- **Single.** The symbol sits on the endpoint with the slice A placement.
  There is no stub.
- **Collision fallback.** The stubs and bar of a group may touch something
  other than the group's own pin endpoints: a pin endpoint, label, junction,
  no-connect, sheet pin, wire or bus, or a wire planned earlier in the call.
  Such a group is laid out as Singles instead. Its response entry carries
  `not_joined_reason` naming the obstacle (Q7). The test uses
  `point_on_segment` for points and segment intersection for wires, as
  `sch_route_safety::foreign_hits` does. Symbol bodies are not checked. A
  part pressed against the pins can still be crossed, and the tool
  description says so.

### Join guard

The guard is the shared check above, run once on the whole candidate. The
"requested anchor groups" are the before roots of every open point. Joining
two unnamed pin nets under `power_net` is the request, so the check allows
it. A requested pin net that carries another name is refused (second name).
A merge that reaches any other group is refused (foreign merge). Because of
the collision fallback, a foreign merge should not come from a bar. If one
does, it is still refused, which keeps the guard as the last line.

### All-or-nothing

Slice B is all-or-nothing, like `batch_add_hierarchical_labels`, and unlike
`batch_connect_to_net` and the other per-item batch tools. The layout of a
group depends on which pins are in it. If one refused pin were dropped and
the rest written, the bar ends, the symbol position and the grouping would
depend on the failure. A retry of the fixed pin would then get its own symbol
instead of joining the bar it belonged to. Points that are already on the
rail are not failures. They are skipped, and the call still succeeds.

Any collected failure refuses the call. Nothing is written,
`outcome.status` is `failed`, `written` is `false`, and `outcome.failures`
lists every failing item with its own kind. The top-level kind is
`plan_blocked`, or `would_join_nets` when every failure is a join. That
mirrors `sch_hier_labels.rs:358-397`.

### Idempotency

The same call twice: every point is `already_connected`, nothing is written,
and the file is byte-identical. After a hand edit that removes one symbol,
the call places only what is missing. Those points group among themselves
and do not rebuild the existing bar.

### Write, plan check, readback

The steps follow the shared section. One read, one candidate with every
symbol, stub, bar and junction, and the plan check. The plan check re-parses
the candidate and confirms each new symbol by uuid, each new wire by
endpoints and each junction by position. It also confirms that the parsed
tree with those removed equals the original, apart from the one added
`lib_symbols` entry when it was not embedded before. Then one
revision-checked write and one readback. Each symbol goes through
`placed_component_readback`, and each wire and junction is checked against
the plan.

### Response

- `schematic`, `source: "file"`, `power_net`.
- `groups`, one per `Layout` in plan order:
  `{pins: [{index, reference, pin_number}], kind: "bar" | "single",
  reference, uuid, x, y, rotation, wires: [{x1, y1, x2, y2}], junctions:
  [{x, y}], not_joined_reason}`. The stored values are `round6`.
- `already_connected`: `[{index, reference, pin_number, existing_reference,
  existing_uuid}]`.
- `joins`, `warnings` (a hidden target pin, a stacked fold) and `outcome`,
  the shared envelope. Success is `complete` with every index in `applied`.
  An already-connected index counts as applied with no write.

### Compatibility

The change is additive: one new tool in `sch_batch` (14 to 15). It joins
`ADOPTED_OUTCOME_TOOLS` and `adopted_outcome_tools` in
`docs/reliability-legacy-inventory.json`. With `sch_batch` unloaded, a call
returns `toolset_not_loaded`.

### Module

The new module is `tools/sch_power_rail.rs`. It covers parsing, grouping,
layout, the collision test and the response, and calls `sch_power` for the
builder, the orientation rule and the guard. If parsing grows past about 150
lines, it moves to `sch_power_rail_args.rs`, as `sch_hier_labels_args.rs`
does. `sch_batch.rs` gains one line in `tools()`.

### Tests (Red first)

The tests go in `tools/sch_power_rail_tests.rs`. They use a KiCad-saved
`power_rows_kicad10.kicad_sch`, which holds an STM32F103C8Tx with stacked VSS
pins and VSSA 2.54 mm away, three to eight `Device:C` at 7.62 mm pitch, and
one obstacle (a labelled wire end) between two capacitors.

1. Red: the served dispatch answers "unknown tool". Then each case below.
2. The capacitor row: one bar, one GND symbol, junctions at the interior stub
   ends. The netlist puts every pin 2 on `GND`.
3. Stacked VSS pins fold into one point, and VSSA joins them on one bar.
4. `max_gap` boundaries at 7.6, 7.62 (inclusive) and 20.32. Pins facing
   opposite ways stay separate. Pins on one edge at different depths stay
   separate.
5. Collision fallback: the obstacle between two capacitors splits the row.
   The netlist shows the obstacle's net unchanged.
6. Refusals write nothing and list every item: a missing pin, an ambiguous
   reference, a duplicate item, stacked pins that disagree, a pin on a net
   named `SIG`, a malformed item. A mixed call of valid items and one refused
   item writes nothing.
7. The same call twice is a no-op. After a hand-deleted symbol, the second
   call restores only the missing part.
8. Uncertain readback, the revision race and the escaping round trip, as in
   slice A.
9. The advertised item keys and the parser's set are equal, and a direct
   call refuses what the schema refuses.
10. Negative controls after Green: disable the collision fallback (5 fails
    by `would_join_nets`, which shows the guard behind it), the fold (3
    stacks two symbols), the already-connected skip (7 writes), the
    all-or-nothing refusal (the mixed call in 6 writes), and the gap split (4
    joins 20.32).
11. Ignored real-kicad-cli tests: netlist, ERC inventory, upgrade round trip
    and SVG for cases 2, 3 and 5, next to the existing `kicad_*` ignored
    tests.

Headless kicad-cli can show and cannot show the same things as in slice A.
In addition, how a bar reads in the GUI next to the part outline is not
checked beyond the SVG.

### Docs

- `tool-directory.md`: a `batch_add_power_symbol` row under `sch_batch`, the
  count 14 to 15 and the purpose line. Run `cargo xtask fix-doc-counts` for
  the totals.
- `router/registry.rs`: the `sch_batch` description and `tool_count` 15.
- `docs/API_MIGRATIONS.md`: an "Unreleased" entry for the new tool.
- `crates/konnect/assets/skills/kicad-schematic/SKILL.md`: a bulk-operations
  row ("Many pins to one rail") and a note under `add_power_symbol`.
  `references/wiring-patterns.md`: the decoupling recipe (`:14`) and the
  crystal recipe (`:56`) use the batch tool.
- The tool description states that the call is all-or-nothing, unlike the
  per-item batch tools. It also gives the grouping rule, the collision
  fallback and the fact that symbol bodies are not checked.

### Size

About 450 to 550 lines in `sch_power_rail.rs` and 600 to 800 lines of tests,
plus the fixture and docs. One medium-to-large PR. If review needs it smaller,
the collision fallback can land as a second commit series with its own tests.
The fallback must not be cut, because without it the guard refuses every
crowded row.

## Out of scope

- Net names that have no `power:<name>` library symbol. Creating a power
  symbol definition is a library change.
- `(power local)` symbols. The stock library has none. A project symbol with
  `(power local)` is placed, and the per-sheet guard treats it as it treats
  the others.
- Stub wires for slice A (Q3).
- Several rails in one call of slice B.
- Moving, deleting or re-pointing existing power symbols.
- Avoiding symbol bodies and routing around obstacles.
- `batch_connect_to_net`, which still places one label per pin.
- D2 to D4 in other tools (`connect_to_net`'s `direction`, other two-write
  paths).

## Open questions (defaults apply unless the reviewer objects)

- Q1. Does the join guard cover point anchors? Default: yes, since D1 is the
  same defect for both anchors. The alternative keeps point calls unguarded
  for compatibility and files D1 on its own.
- Q2. Point-anchor idempotency covers only an exact duplicate at the same
  point (default). The pin anchor uses the net-level test.
- Q3. Slice A has no `stub_length` (default). Adding it later is additive.
- Q4. A hidden target pin is allowed with a warning (default). The guard
  still refuses it when its name differs from `power_net`.
- Q5. A definition without `(power)` is refused as `invalid_argument`
  (default). Every stock `power` symbol has the marker, so only a project
  library nicknamed `power` is affected.
- Q6. Slice B groups only pins that end on one row (default). The
  alternative puts the bar at the deepest end and uses stubs of different
  lengths, which needs its own collision rules.
- Q7. A group whose bar or stubs would touch an obstacle falls back to
  Singles and reports why (default). The alternative refuses the call.
- Q8. `add_power_symbol` keeps its response shape and does not adopt the
  `BatchOutcome` envelope (default). Adopting it is a separate migration.
- Q9. Defaults for slice B: `max_gap` 10.16 mm and `stub_length` 2.54 mm,
  upstream's values (default).
