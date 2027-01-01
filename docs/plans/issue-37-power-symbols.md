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
- The unit tests of `add_power_symbol` embed a hand-written `power:GND` or
  `power:VCC` that has only Reference and Value properties: no `(power)`
  marker and no pin (`sch_wiring.rs:4650`, `:4718`, `:4776`, `:4816`,
  `sheet_with_power_symbols` at `:4998`, `GND_SHEET` at `:5706`). The
  placement matrix (`schematic_placement_tests.rs:96-110`) and the ecc83
  tests (`:4861`) embed KiCad-saved definitions that carry `(power)` and a
  `power_in` pin.

## Measured with kicad-cli 10.0.8

Hand-made sheets with stock `Device:R`, `power:GND`, `power:VCC` and
`power:PWR_FLAG` embedded, R1 at (101.6, 101.6), so pin 1 ends at
(101.6, 97.79) facing up and pin 2 at (101.6, 105.41) facing down. Each power
symbol sits on a pin endpoint with no stub. `kicad-cli sch erc --severity-all
--format json` and `sch export netlist`, with `KICAD_CONFIG_HOME` isolated.
Every sheet also reports one `lib_symbol_issues` per symbol, because the
isolated configuration has no library table. Those are left out below.

| Sheet | ERC findings | Netlist |
|---|---|---|
| R1 alone (control) | `pin_not_connected` on pins 1 and 2 | `unconnected-(R1-Pad1)`, `unconnected-(R1-Pad2)` |
| VCC on pin 1, GND on pin 2 | `power_pin_not_driven` on #PWR01 and #PWR02; no `pin_not_connected` | `VCC`: R1.1; `GND`: R1.2 |
| the same plus a PWR_FLAG on each endpoint | none | `VCC`: R1.1; `GND`: R1.2 |
| GND on both pins, the one on pin 1 rotated 180 | `power_pin_not_driven` once | `GND`: R1.1, R1.2 |
| GND on pin 1 with its Value edited to `SIG`, GND on pin 2 | `power_pin_not_driven` twice | `SIG`: R1.1; `GND`: R1.2 |

So a power symbol directly on a pin endpoint connects it without a stub, and
`power_pin_not_driven` (one per undriven rail) is the only finding it adds.
The last row shows that the placed Value names the net, not the library name.

Hierarchy, on copies of two committed fixtures:

- `sheet_pin_edges/`: R1 is in the child, on a net that reaches the parent
  only through sheet pin `A`. The parent has no label on it. The net is
  `/child/A`.
- `netlist_pic_programmer/`: `VCC_PIC` reaches the root only through a sheet
  pin, and the net is `/pic_sockets/VCC_PIC`. `CLOCK-RB6` has a local label
  on the root as well, and the net is `/CLOCK-RB6`. This agrees with the
  committed `native-nets.tsv`.

A net that leaves a sheet through a sheet pin with no label beside it is
named after the sub-sheet. A power symbol placed on it renames that net in
both sheets.

## Defects found while reading (not fixed here)

Each is inferred from the code. A Red test confirms or refutes it before it
is filed.

- D1. `add_power_symbol` has no join guard. A GND symbol placed on a point of
  a net labelled `SIG` names that net `GND` as well. A point on a crossing of
  two unconnected wires gets a junction from `add_pin_midwire_junctions` and
  joins the two wires' nets. `connect_to_net` refuses the first case through
  `check_named_stub_route` (`sch_wiring.rs:3008`). Slice A1 fixes this for
  both anchor modes.
- D2. `add_power_symbol` writes twice (`sch_wiring.rs:2466`, then
  `tools/mod.rs:1631-1636`). Each write is revision-checked, but the second
  is checked against its own re-read. A concurrent edit made between the two
  writes is kept, and the junction lands on top of it unchecked against the
  plan. Slice A1 replaces this with one write.
- D3. `power_net` is not validated (`sch_wiring.rs:2318`). A blank name or a
  name with a control character becomes `lib_symbol_not_found` instead of
  `invalid_argument`.
- D5 (fix round 2). The analysis graph (`analysis_net_graph`) reads a power
  symbol's `power_in` pin and a hidden power pin as a label, attached to a
  wire anywhere along it. KiCad 10.0.8 connects them only at a wire end or
  through a junction. The power guard reads them as pins
  (`PowerPinReach::EndsAndJunctions`). The other readers (netlist export,
  the analysis tools, the label rename guard, `batch_add_hierarchical_labels`)
  keep the label reading, so they put a mid-span power symbol with no dot on
  the wire's net. Changing that for every reader is its own change with its
  own tests.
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
`sch_hier_labels::tool()`. The first commit of slice A1 moves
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
to the orientation rule. `PWR_FLAG` passes both checks. Its only pin is
`power_out`, not `power_in`, so `power_symbol_labels` makes no label for it,
and the second-name check has no name of its own to compare. The foreign-merge
check still applies: a PWR_FLAG placed on a crossing that joins two nets is
refused like any other symbol. The already-connected test below reads pins of
every type, so a repeated PWR_FLAG call is still a no-op.

This check makes the hand-written definitions in the `sch_wiring.rs` unit
tests (Premise, last bullet) invalid. Slice A1 rewrites them with `(power)`
and one `power_in` pin at `(at 0 0 270)` for GND or `(at 0 0 90)` for VCC,
copied from the stock library. Their asserted field offsets do not change.

### Orientation rule

The power symbol's pin is at its origin, angled into the body at `a`, which
is read from the embedded definition. The body direction `d` is the way the
power symbol's graphic extends from the target pin's endpoint, away from the
part. It is a quadrant, Y up, as `pin_outward_direction` returns it. For
`auto`, `d` is the target pin's outward direction. The rotation is the
`r` in {0, 90, 180, 270} for which
`transform_direction(a, PinTransform { rotation_deg: r, .. })` equals `d`.
The rule searches the four quadrants instead of writing `d - a`, so it uses
the transform that every other placement uses and cannot disagree with it in
sign. Examples, from stock definitions: GND (`a` = 270) on a bottom-facing pin
gets 0, VCC (`a` = 90) on a top-facing pin gets 0, and VCC on a right-facing
pin gets 270. A unit test covers all 16 pairs, and an SVG export checks the
rendered direction in acceptance.

`auto` uses the outward direction for every symbol, grounds included. GND on
an up-facing pin therefore gets rotation 180 and renders with its bars above
the pin, upside down by drafting convention. Ground-kind symbols (pin angle
270) do not hang downward by default. With no stub, a downward GND on an
up-facing pin would draw its bars across the part's own body. KiCad accepts
either: the inverted GND connects and adds only `power_pin_not_driven`
(Measured, fourth row). A caller who wants the conventional look passes a
`direction` or uses slice B, whose stub moves the symbol off the body. The
tool description says so (Q10).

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
- **Sheet pin.** A sheet pin on the new symbol's net in the candidate whose
  name differs from `power_net` (through `analysis_net_name`) is a second
  name too. `aliases_of_root` reads labels only, and `SheetNets` adds sheet
  pins as `Item::SheetPin`, not as labels, so the check above misses them.
  KiCad names such a net after the sub-sheet (`/pic_sockets/VCC_PIC`,
  Measured), and the power symbol would rename it in both sheets.
- **Foreign merge.** `merges_from_additions(before, after)`. A merge is
  allowed only when every before group in it is either a requested anchor's
  group or a group whose only name is `power_net`. Anything else means a new
  junction, stub or bar reached a net that the caller did not name. The
  names of each before group come from `AddedMerge::before_names` in
  `sch_label_rename_guard.rs` (slice A1). The pin anchor also needs
  `SheetNets::root_at(x, y)` and the before roots on `AddedMerge`, which
  land with it in slice A2. An existing group named `power_net` is merged on
  purpose. That merge is the point of the call.
- **Requested anchor group.** For a pin anchor it is the before root of the
  target pin's endpoint, `SheetNets::root_at(x, y)` on the file as read.
  That is the root its `Item::Pin` carries, because `SheetNets` files every
  item by `root_at` of its point and the graph attaches a point to a wire
  only at the wire's end or through a junction (slice A2 measured this
  against the code: the plan first said the root had to be looked up by the
  item's key instead). A pin whose endpoint lies mid-wire with no junction
  is not on that wire in KiCad, so its before root is its own. The power
  symbol's in-memory junction then joins the wire's group, which is foreign,
  and the call is refused unless `allow_join` is true. For a point anchor
  the requested group is the one net the symbol's pin lands on, which has no
  key. So a merge is foreign when two or more of its before groups carry
  anything other than exactly the name `power_net` (an unnamed group counts).
  One such group is the net the caller pointed at. The first version of this
  rule allowed none, which refused a GND placed on an unnamed pin net
  whenever another GND sat elsewhere on the sheet, because the name joins the
  two groups.
- **A symbol that names no net.** The exemption for groups named only
  `power_net` holds only when the new symbol names that rail, that is when
  its placed definition has a `power_in` pin. A `PWR_FLAG` (`power_out`)
  names nothing, so a group whose label reads `PWR_FLAG` shares no name with
  it, and every merge it makes of two or more before groups is foreign (fix
  round 1).
- **Power pins read as pins (fix round 2).** The guard reads
  `SheetNets::with_power_pins`, not `SheetNets::of`. In it a power symbol's
  `power_in` pin, which the graph carries as a label, meets a wire interior
  only through a junction, and a power symbol pin that names no net (a
  `PWR_FLAG`'s `power_out`) is an `Item::Pin` terminal. kicad-cli 10.0.8
  keeps a GND symbol that sits mid-span on a `SIG` wire with no junction off
  `SIG` (`SIG` = `R1:1`, `GND` = `R2:2`), and a flag's dot at that point
  joins them (`GND` = `R1:1`, `R2:2`). Read as a label, the GND was already
  on `SIG` before the call, so the guard saw no merge. Without the flag as a
  terminal, a wire whose only terminal is a `PWR_FLAG` was in no group, and
  a GND dot on its crossing with R1's wire joined the two unseen.
  `SheetNets::of` keeps the label reading for the label tools, and so does
  the analysis graph every other reader uses (see Defects found while
  reading).
- **Diagonal wires (fix round 2).** The electrical graph and the junction
  finder test a point against a wire of any angle in KiCad's internal
  units. Before, a 45 degree wire covered no point, not even its own ends,
  so the finder wrote no dot for a pin in its middle and the guard saw no
  label, junction or pin on it. kicad-cli 10.0.8 connects both a label and a
  dotted pin in the middle of a 45 degree wire.
- **Every power pin is a terminal (fix round 3).** With `with_power_pins`
  every pin of a power symbol is an `Item::Pin`, not only one that names
  nothing. A `power_in` pin of a symbol with an empty Value carries no
  label (`power_symbol_labels` skips it), so before, a wire whose only
  terminal was such a symbol was in no group, and a dot on its crossing
  with R1's wire joined the two unseen. A `power_in` pin that does carry a
  label sits in its label's group, and its view stays out of the pin lists
  a refusal prints.
- **Saved points past KiCad's range (fix round 3).**
  `sch_connectivity::schematic_point` clamps each coordinate to
  +-151848.5687 mm, as KiCad does on load: kicad-cli 10.0.8 `sch upgrade`
  saves a wire written from -1e15 to 1e15 mm as -151848.5687 to
  151848.5687. Before, a point past about 9.2e14 mm saturated to the i64
  limits and the diagonal wire test overflowed (a panic under overflow
  checks). Every reader of the electrical graph now places such a point
  where KiCad loads it. A document holding a point that far out is then
  refused by the shared writer (`not finite or representable`) with nothing
  written.
- **Where the refusal points (fix round 3).** `at` in `would_join_nets`,
  and the point the message names, is where the new symbol's pin lands,
  not the requested origin. Every join the call can make is at that pin: a
  second name on its net, or a junction the finder places on it.

What the guard does not see:

- **Bare wires.** `SheetNets.roots` holds labels, sheet pins and pins only
  (with `with_power_pins`, `PWR_FLAG` pins count as pins).
  A wire with none of those on its net is in no group, so a new junction or
  bar that reaches it adds no origin, and `merges_from_additions` reports
  nothing (`origins.len() < 2`, `sch_label_rename_guard.rs:597`). Such a
  merge changes no net in KiCad's netlist, because the wire's net has no
  pin and no name. The guard leaves it alone. Slice B's obstacle set still
  counts the wire, so a bar does not land on it.
- **Unresolved symbols.** `SheetNets::unlisted()` names placements whose
  library definition does not resolve. Their pins are in no group, so a
  merge through them is invisible. When `unlisted()` of the file as read or
  of the candidate is non-empty, the call is refused as `plan_blocked`,
  naming those references, unless `allow_join` is true. The file as read
  counts because embedding the new definition can resolve an existing
  placement of the same `lib_id`: its pin then names a net the caller never
  pointed at, and the candidate alone no longer lists it (fix round 1). With `allow_join` the write goes ahead and
  `warnings` names them. Refusing follows the semantics rule that wiring must
  never join a net the caller did not name. It costs only sheets that KiCad
  itself shows with a broken symbol (Q11).
- **Power scope.** The graph compares names, not scopes. KiCad 10.0.8 joins
  a `(power local)` GND and a global GND on the root sheet into one `GND`
  net, but on a child sheet the local one is its own net (`/child/GND`,
  measured with a two-sheet project: R1 pin 2 on a local GND in the child
  and R2 pin 2 on a global GND in the root give `/child/GND` = `R1:2` and
  `GND` = `R2:2`; with a global GND in the child both are on `GND`). So a
  global GND placed on a child-sheet net that a local GND names joins
  `/child/GND` to `GND` without a refusal. Seeing it needs a scope on every
  power label in the shared graph, which is its own change (known limit,
  fix round 3).
- **Other sheets.** The guard reads one sheet. On the sheet it reads, it
  sees a sheet pin (refused above) and a hierarchical label (a second name).
  It does not see what the net carries inside a sub-sheet or a parent, and
  it does not see global labels of other names on other sheets. A GND symbol
  is global by design, so GND symbols on two sheets joining is the intended
  effect, not a join. The tool description states this limit.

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
not connected in KiCad without a junction. Since fix round 1 the finder
compares wire ends and existing dots in KiCad's internal units, as the
electrical graph does, and reads only the placement's active unit and body
style. Within 0.01 mm it took a pin 0.005 mm inside a wire end for the end
and wrote no dot, and it could put a dot on an inactive body style's pin.
`add_schematic_component` shares the finder and gets the same fix. The finder
skips a point that already holds a junction in the tree it reads. So
the order is fixed: planned junctions (slice B's interior stub ends) go into
the model first, and the finder runs on the tree of that model. A power pin
on a planned junction then gets no second dot. A test counts the junctions
at that point. This removes D2's second write for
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

Snapping can move a point out of KiCad's range: `x = 151848.56` is inside
it and snaps to 151848.82. The snapped point is checked again with
`check_schematic_coord`, and so is every active pin the placed definition
puts on the sheet, before the no-op and the guard, because KiCad clamps a
pin as it clamps an origin (fix round 3).

## Slice A: `add_power_symbol` on a named pin

Slice A ships as two PRs, A1 (guard and single write) and A2 (pin anchor).
Slices and sizes, below, says what each holds.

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
| `direction` | pin anchor only; `auto` (default), `right`, `left`, `up`, `down`; the way the power symbol's body extends from the pin endpoint, away from the part (`auto` = the pin's outward direction) |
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
- **Pin anchor.** The symbol is placed so that its one pin lands on the
  target pin's endpoint from `resolve_placed_pin` + `pin_endpoint`. For every
  stock symbol that pin is at the origin, so the origin is the endpoint. A
  project definition whose pin sits off its origin gets the origin moved by
  the rotated offset. It is not snapped, so an off-grid pin is still
  reached. Upstream measured this on
  KiCad's `hv_converter` demo: snapping C4 pin 2 at (149.352, 84.328)
  missed the pin. The rotation comes from the orientation rule, with `d` =
  `pin_outward_direction` for `auto`, or the named direction.
- The pin is the one of the placed unit and body style
  (`extract_lib_pins_for_placement` on the placement node, after
  `resolve_placed_pin` has refused a missing or ambiguous part), and its own
  hide flag decides the hidden-pin warning. The endpoint and the inverse
  offset add the origin and the pin offset as KiCad loads each, in whole
  0.0001 mm units (`pin_endpoint`), and an origin outside
  `SCHEMATIC_COORD_LIMIT_MM` is refused (fix round 1). Known limit: the
  other callers of `resolve_placed_pin` (`connect_pins`, `connect_to_net`,
  `batch_add_hierarchical_labels` and the batch wiring tools) still read a
  pin of any body style.
- No stub wire in this slice. The symbol sits on the endpoint, as most stock
  demos draw it. A `stub_length` can be added later without breaking callers
  (Q3).
- A missing reference or pin is refused with the existing message, as
  `connect_to_net` refuses it. An ambiguous reference is
  `ambiguous_reference` (`ambiguous_reference_result`). Nothing is written in
  either case.

### Idempotency

"On the rail" is decided by the name KiCad gives, never by `lib_id`. A
`power:GND` whose Value was edited to `SIG` names its net `SIG` (Measured,
last row), so it does not make a pin `already_connected` for GND. The test
is: a placed symbol whose embedded definition carries `(power)` and whose
placed Value, through `analysis_net_name`, equals `analysis_net_name(power_net)`,
with a pin on the target root of the electrical type the new symbol's pin
has, and the new symbol's scope. That is the Value `power_symbol_labels`
reads (`konnect-sexp/src/schematic.rs:894`, `:918`), widened to the
`power_out` pin type so `PWR_FLAG` (no label) is covered. Slice A2 narrowed
"a pin of any electrical type" to the new pin's type and scope, as fix
rounds 1 and 3 did for the point anchor: with any type, a `PWR_FLAG` whose
Value reads `GND` would make a GND call on that pin a no-op although the
flag names no net.

- **Pin anchor.** If such a symbol has its pin on the target pin's net (the
  same root in the analysis graph of the file as read), the call writes
  nothing. It returns `already_connected: true` with that symbol's
  reference, uuid and position. The net test covers a symbol on the pin and
  a symbol reached through a wire. Upstream measured that an endpoint-only
  test still stacked a duplicate after a wired rail. Same-name joins count as
  the same root, so a pin already on `GND` through a local `GND` label and a
  GND symbol elsewhere on the sheet is also `already_connected`. KiCad treats
  that net as `GND` already. A Value-edited `power:GND` named `SIG` on the
  pin is not a match. The call then reaches the guard, which refuses it as a
  second name (`SIG`).
- **Point anchor.** Such a symbol is `already_present`, with no write, when
  each pin the new symbol would place has a pin of the same electrical type
  at the same point. Fix round 1 tightened this in four ways. The point is
  where the new pin lands, from the placed definition and rotation, not the
  requested origin, so a definition whose pin sits off its origin is still
  a no-op the second time. Points compare in KiCad's internal units
  (`sch_connectivity::schematic_point`), not within 0.01 mm. Only the
  placement's active unit and body style count
  (`extract_lib_pins_for_placement`). The pin type must match, so a
  `PWR_FLAG` whose Value reads `GND` does not satisfy a GND call and a
  `power:GND` whose Value reads `PWR_FLAG` does not satisfy a flag call. The
  check therefore runs after the definition is embedded, and a call whose
  `power:<name>` does not resolve is `lib_symbol_not_found` even when a
  symbol of that Value is already there. The contact warning reads the same
  planned pin points at the same precision. A second GND symbol elsewhere on a
  GND net is still placed, because a caller can want two arrows on one rail
  for readability (Q2). The no-op response reports the existing symbol's own
  position, which differs from the requested point when that symbol is
  turned or its pin sits off its origin (fix round 2). The contact warning
  counts only active pins and the active power labels
  (`analysis_pin_endpoints`, `analysis_net_labels`), so an inactive body
  style pin at the point is nothing there (fix round 2).
- **No active pin.** A `(power)` definition with no pin in the unit and body
  style it is placed with would connect to nothing, would never be a no-op
  and would give the guard nothing to read. It is `invalid_argument` on
  `power_net` before anything is written (fix round 2).
- **Scope (fix round 3).** The existing symbol must have the scope of the
  new one: `(power local)` against `(power global)`, with a legacy `(power)`
  read as global, as KiCad reads it. A local GND on a child sheet is the
  net `/child/GND`, so it does not put the point on the stock global GND
  (measured, see Power scope under Join guard). On the root sheet KiCad
  joins the two, so the second symbol written there is redundant but joins
  nothing.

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
- A `power_net` whose definition has no `(power)` marker is now
  `invalid_argument` (Q5). So is one with no pin in the placed unit and body
  style (fix round 2).
- The `schematic` extension check is the shared, case-insensitive
  `has_schematic_extension`, so `board.KICAD_SCH` is still accepted (fix
  round 2).

Existing callers, checked against the join refusal, the duplicate no-op, the
`(power)` check, the single write and the optional `x`/`y` schema:

| Caller | Verdict |
|---|---|
| `schematic_placement_tests.rs:126` (`place`, the shared `PLACERS` matrix at `:10-14`, used by `:488`, `:644`, `:1397`) | passes unchanged. The point snaps to (100.33, 80.01). No wire, pin or label of `ampli_ht.kicad_sch` is within 3 mm, each fixture places once, and the embedded GND is the demo's, with `(power)` and a `power_in` pin. The off-grid assertion (`:544-558`) holds, because point anchors still snap. |
| `schematic_placement_tests.rs:453` (`noncardinal_schematic_rotation_refuses_every_write`) | passes unchanged, provided `rotation` 45 is still `invalid_argument` before the file is read. The new parser keeps `schematic_rotation_arg` for point anchors. |
| `schematic_placement_tests.rs:777` (`served_place`, used by `:1147-1416` for `stale_target`) and `:1561` (`a_power_symbol_is_snapped_through_the_served_dispatch`) | pass unchanged, provided the sheet-instance and stale-target preflight keeps running before the guard and the duplicate test. A refusal must still be `stale_target`, not `would_join_nets`. The advertised schema is not asserted there, so `x`/`y` leaving `required` breaks nothing. |
| `tools/mod.rs:3111` (ownership `conflict` for a loose sheet) | passes unchanged, provided ownership is resolved before the file is planned. The test asserts that the file is untouched and the kind is `conflict`. |
| `crates/konnect/tests/e2e_kicad.rs:1218` (ignored real-KiCad test, GND at (55.88, 55.88) rotation -90) | passes unchanged. R1 is rotated 270 at (50.8, 50.8), so its pins end at (46.99, 50.8) and (54.61, 50.8), and the GND touches nothing. The stock `power:GND` carries `(power)`. |
| `sch_wiring.rs` `power_symbol_tests` at `:4643`, `:4713`, `:4771`, `:4812`, and the tests built on `sheet_with_power_symbols` (`:5015` and the one after it) | need edits. Their hand-written definitions lack `(power)` and a pin, which the definition check refuses. Slice A1 adds both to each definition. The asserted values do not change. |
| `sch_wiring.rs` ecc83 tests (`:4911`, `:4948`) | pass unchanged. The spliced definition is eeschema's GND, with `(power)`, and nothing on the sheet is at y = 25.4. |
| `committed_power_symbol_readback_tests` (`:5701`) | need edits. `GND_SHEET` gets `(power)` and a pin. `a_failed_junction_pass_after_adding_power_is_uncertain` (`:5765`) is rewritten, because the `CommittedRead::Junctions` read no longer happens after the write (see Write, then read back). The `Reload` case passes unchanged. |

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
   net is refused for GND. A point on a parent-sheet net that leaves through
   a sheet pin named `VCC_PIC` is refused for GND. Each case writes with
   `allow_join: true` and lists the join. A pin already on an unnamed net
   with other pins is allowed, because the caller named it.
6a. Pin-keyed anchor group: a target pin whose endpoint lies mid-wire with no
   junction, on a wire that reaches another part's pin. The power symbol's
   junction would join that wire. The call is refused as `would_join_nets`
   naming the other pin, the file is byte-identical, and with
   `allow_join: true` it writes the symbol and the junction.
6b. Unresolved symbol: a sheet where one placement's definition is removed
   from `lib_symbols`. The call is refused as `plan_blocked` naming that
   reference. With `allow_join: true` it writes and `warnings` names it.
   Negative control: the same sheet with the definition present writes
   without the warning, and with the `unlisted()` check disabled the refusal
   case writes.
7. Idempotency: the same pin call twice. The second call writes nothing and
   reports `already_connected` with the first symbol's reference. A pin wired
   to an existing GND symbol is `already_connected`. The same point call
   twice gives `already_present` on the second call. A repeated `PWR_FLAG`
   pin call is `already_connected`.
7a. Value, not `lib_id`: a `power:GND` whose Value is `SIG` sits on the
   target pin. A GND call on that pin is not `already_connected`. It is
   refused as a second name (`SIG`). A `power:VCC` whose Value was edited to
   `GND` on the pin makes the GND call `already_connected`.
8. One write: a power pin landing mid-wire gets its junction in the same
   write. A fault injected after the write
   (`fail_next_committed_read(CommittedRead::Reload, ..)`) is
   `mutation_outcome_uncertain`, and the file holds both the symbol and the
   junction.
9. A write raced by an external edit is refused by the revision check, and
   the external edit survives.
10. The orientation rule's 16 pairs, as a unit test.
11. A `power_net` with `"` and `\` whose definition is already embedded in
    the sheet (`ensure_lib_symbol` keeps it, so no library table is needed)
    is written escaped and read back exactly.
12. The advertised `direction` enum equals the parser's table.
13. Negative controls after Green, each recorded in the PR: disable the
    second-name check (6, first case, fails), the foreign-merge check (6,
    crossing case, fails), the in-memory junction (8 and the crossing case
    fail), the idempotency check (7 fails), the revision check (9 fails), and
    build the candidate without the embedded definition (every case in 6
    passes vacuously, which proves the guard needs it).
14. The existing callers in the Compatibility table: those marked "passes
    unchanged" are not edited, and those marked "needs edits" change only
    their embedded definitions, their imports and the `Junctions` fault case.

Slice A1 owns 5 (the `power_net` cases), 6, 6a (with a point anchor on the
pin's endpoint), 6b, the point half of 7, 8, 9, 11, the A1 half of 13 and
14. Slice A2 owns 1 to 4, the `rotation`/`direction` cases of 5, 6a as
written, the pin half of 7, 7a, 10, 12 and the A2 half of 13.

### Fixture

`crates/konnect-core/tests/fixtures/power_on_pin_kicad10.kicad_sch`, with a
`.README.md`. It is composed by a script (`power_on_pin_kicad10.build.py`)
from the stock `Device`, `Amplifier_Operational` and `power` definitions,
then saved by `kicad-cli sch upgrade --force` (10.0.8). It holds pins facing
each way, a mirrored resistor, an LM2904 (the definition LM358 `extends`,
with the same pins) with its power unit placed apart, and an off-grid pin.
The hidden power pin case stays on the hand-written sheet of slice A1, which
already covers it. The README records the ERC pin positions that KiCad
reports for each target, as the oracle.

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

Slice A1:

- `docs/API_MIGRATIONS.md`: an "Unreleased" entry with `allow_join`, the
  join refusal on point calls, the `unlisted` refusal, the duplicate no-op,
  the single write, and `invalid_argument` for a bad name or a definition
  without `(power)`.
- `tool-directory.md`: the `add_power_symbol` row names `allow_join`, the
  join refusal and the no-op.
- The tool description: the join refusal, the one-sheet limit and the no-op.

Slice A2:

- `docs/API_MIGRATIONS.md`: the same "Unreleased" entry gains the pin anchor
  and `direction`, and says `x`/`y` are no longer required.
- `tool-directory.md`: the `add_power_symbol` row names the pin anchor and
  `direction`.
- `crates/konnect/assets/skills/kicad-schematic/SKILL.md` (`:122`, `:170`)
  and `references/wiring-patterns.md` (`:14`, `:34`, `:40`, `:56`, `:75`):
  the recipes name the pin (`add_power_symbol` with `reference` +
  `pin_number`) instead of a coordinate.
- The tool description: the pin anchor, the orientation rule and the
  inverted ground on an up-facing pin.

Neither slice changes a toolset count. `sch_wiring` stays at 20 (the
`ToolsetMeta` at `router/registry.rs:41-46` and the `sch_wiring` heading of
`tool-directory.md`), and `add_power_symbol` stays out of
`ADOPTED_OUTCOME_TOOLS` (Q8).

### Size

See Slices and sizes below.

## Slice B: `batch_add_power_symbol`

Slice B1, as built, differs from this section in these points:

- **Files.** The join guard moved from `sch_power.rs` to
  `sch_power_guard.rs`, and takes several new symbols. `sch_power_rail.rs` is
  a submodule of `sch_power`.
- **Which pin is at fault.** All GND symbols on a sheet are one net by name,
  so the candidate alone blames every pin for one pin's `SIG`. The guard
  blames the symbols whose pins reach the named or foreign net in the file as
  read, directly or through the junction they get. When that net already
  carries the rail's name, or no symbol reaches it directly, every symbol
  joins it by name and all of them are blamed.
- **A flag joins nothing.** A junction that joins two requested pins is part
  of the request for a rail, and is refused for a `PWR_FLAG`, which names no
  net. Only the flags whose own junction joins two nets are blamed.
- **A join is described once.** A join that blames several pins is described
  in the message, and each of their failures refers to it, so a refusal does
  not grow with the square of the call.
- **Plan check.** The candidate without the new symbols and junctions is
  compared with the model's own rewrite of the sheet with the definition
  embedded, not with the original text. The shared writer normalises numbers,
  and a strict comparison would refuse sheets that `add_power_symbol` accepts.
  Instead, every requested pin, the already-connected ones included, must be
  on the rail in the candidate by the same test that makes a second call a
  no-op. The call is `plan_blocked` when the rewrite moved a pin or a wire by
  one of KiCad's internal units and broke that (the gap of
  https://github.com/takurot/Konnect-xai/issues/305, item 1, which
  `add_power_symbol` still has). A rewrite that splits any other net of the
  sheet is refused the same way, with the net named in the message, and
  `allow_join` does not allow it.
- **Missing library symbol.** The shared `lib_symbol_not_found_error` has no
  kind of its own, so the batch envelope reports `batch_failed`.

Slice B2, as built, differs from this section in these points:

- **Files.** Rows, the bar and the obstacle test are in `sch_power_bar.rs`,
  and the arguments in `sch_power_rail_args.rs`.
- **Uneven rows.** Pins within `COINCIDENT_TOLERANCE` of one depth are a row,
  and each stub ends exactly on the bar, which is measured from a pin on
  the grid when the row has one. Stubs of equal length would end beside the bar in KiCad's units.
- **Pins too close for two stubs.** Neighbours at most 0.01 mm apart across
  the row, but not on one point, get their own symbols.
- **A flag gets no bar.** A `PWR_FLAG` names no net, so a bar would join nets
  the caller did not ask to join. Its pins get single symbols with a
  `not_joined_reason`.
- **Obstacles.** Bus entries count too, and one whose ends cannot be read
  keeps the call from drawing any bar. A wire closer than 0.01 mm to a
  planned one counts as touching it. Buses, bus entries and bars planned
  earlier in the call are never on a group's own net.
- **Blame inside a bar.** `would_join_nets` blames only the pins of the bar
  that are on the other net, unless the bar joins that net by the rail's name.

Slice B ships as two PRs, B1 (the tool with single symbols) and B2 (bars).
Slices and sizes, below, says what each holds.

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
    root: NetGraphRoot,       // before root of the point's pins (SheetNets of the file as read)
    state: PointState,        // Open | AlreadyOnRail { reference, uuid }
}

enum Layout {
    // One symbol on points[0]'s endpoint, no new wire. More than one point
    // only when existing wiring already joins them (same `root`).
    Single { points: Vec<RailPoint>, symbol: PowerSymbolPlan },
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
2. Fold items whose endpoints are one point in KiCad's internal units
   (`schematic_point`) into one point, for example the VSS pins 23, 35 and 47
   of an STM32. Stacked pins whose outward directions differ cannot share a
   stub and are `plan_blocked`. The plan first said `COINCIDENT_TOLERANCE`
   (0.01 mm). kicad-cli 10.0.8 leaves a pin 0.005 mm beside a GND symbol off
   `GND`, so folding it would report a connection that is not there (slice
   B1).
3. Mark each point that is already on the rail by the slice A test: a
   `(power)` symbol whose placed Value names `power_net`, with a pin on the
   point's net. The `lib_id` is not read, so a `power:GND` whose Value is
   `SIG` does not count. Those points are skipped and reported as
   `already_connected`.
3a. Fold the open points that share a before root into one set. Existing
   wiring already joins them, for example a bar that survived when a hand
   edit deleted only its symbol. Such a set gets one `Single` symbol on the
   endpoint of its middle point in across-row order (the lower-index one of
   two middles), and no new wire. Its points never join a new bar. When the
   points face different ways, the row is the one the first listed point
   faces out of.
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
  a stub meets the bar mid-span. The two end stubs meet the bar at its
  endpoints, where coincident endpoints connect without a dot. The symbol
  goes on the end of stub `floor((n - 1) / 2)` in across-row order, the
  lower-index one of the two middles for an even count. Its rotation is the
  orientation rule with `d` = the group's outward direction. Pin endpoints
  are not snapped. The stubs and the bar start from them and move in
  multiples of 1.27, so points on grid stay on grid.

  | n | Junctions | Symbol on | Its point |
  |---|---|---|---|
  | 2 | none | stub 0's end | a bar end: stub end, bar end and symbol pin meet end to end, no dot needed |
  | 3 | stub 1's end | stub 1's end | mid-bar, on the planned junction |
  | 4 | stub 1's and stub 2's ends | stub 1's end | mid-bar, on the planned junction |

  For n = 2 the symbol therefore sits at a bar end, not mid-bar. The
  mid-wire finder (`pin_midwire_junctions`) runs after the planned junctions
  are in the model, so for n ≥ 3 it finds the junction already there and
  adds no second one, and for n = 2 the symbol pin is on a wire endpoint,
  not mid-wire, so it adds none.
- **Single.** The symbol sits on the endpoint with the slice A placement.
  There is no stub.
- **Obstacles.** The obstacle set of a group is every existing pin endpoint,
  label, power-symbol pin, junction, no-connect, sheet pin, wire and bus,
  plus every wire, junction and symbol pin planned earlier in the call,
  minus two things:
  1. the group's own pin endpoints, as points;
  2. existing geometry on the before root of one of the group's own points,
     when a planned segment only touches it at a point. Connecting there
     merges only requested groups, which the guard allows.

  A planned segment that runs collinearly along any existing wire, the
  group's own included, is always an obstacle, because two overlapping
  wires cannot be read. So a wire that leaves one of the group's own pin
  endpoints at an angle to the stub is not an obstacle, and one that runs
  out along the stub is. Step 3a has already taken out points that existing
  wiring joins, so a surviving bar never reaches this test as an obstacle.
- **Collision fallback.** A group whose stubs or bar touch an obstacle is
  laid out as Singles instead. Its response entry carries `not_joined_reason`
  naming the obstacle (Q7). The test uses `point_on_segment` for points and
  segment intersection for wires, as `sch_route_safety::foreign_hits` does.
  Symbol bodies are not checked. A part pressed against the pins can still
  be crossed, and the tool description says so.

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
the call places only what is missing:

- If the bar survived, its points share a before root (step 3a). They get
  one symbol on the middle point's endpoint and no wire. No stub is planned
  over the surviving ones, so nothing falls back to N singles.
- If the bar went too, the points group among themselves and get a new bar.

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
`ADOPTED_OUTCOME_TOOLS` (`crates/konnect-core/src/outcome.rs:17-35`) and
`adopted_outcome_tools` in `docs/reliability-legacy-inventory.json`. With
`sch_batch` unloaded, a call returns `toolset_not_loaded`. The tool is
registered in slice B1, so the counts and the inventory change there. B2
changes only behaviour and the description.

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
7a. Surviving bar: delete only the bar's symbol. The second call places one
   symbol on the middle point's endpoint, adds no wire and no junction, and
   reports no `not_joined_reason`. The netlist puts every pin on `GND` again.
   Negative control: without step 3a the call falls back to one symbol per
   pin.
7b. Value, not `lib_id`: a capacitor whose pin 2 already carries a
   `power:GND` with Value `SIG` is not `already_connected`. The call is
   refused as a second name, and the file is byte-identical.
7c. Bar shapes for n = 2, 3 and 4 capacitors: the junction count (0, 1, 2),
   the symbol's position (a bar end for 2, stub 1's end for 3 and 4) and its
   rotation, as literals. For 3 and 4, exactly one junction sits under the
   symbol pin, which shows the dedupe against `pin_midwire_junctions`. The
   netlist puts every pin on `GND` and ERC adds no `pin_not_connected`.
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

Slice B1 owns 1, 3 (as Singles: the stacked pins fold into one point and get
one symbol), 6, 7 and 7a with Singles only, 7b, 8, 9, and the fold,
already-connected and all-or-nothing controls of 10. Slice B2 owns 2, 4, 5,
7c, the bar half of 3 and 7a, the collision and gap controls of 10, and 11.

Headless kicad-cli can show and cannot show the same things as in slice A.
In addition, how a bar reads in the GUI next to the part outline is not
checked beyond the SVG.

### Docs

Slice B1:

- `tool-directory.md`: a `batch_add_power_symbol` row under `sch_batch`, the
  heading count 14 to 15 (`tool-directory.md:176`) and the purpose line.
  Run `cargo xtask fix-doc-counts` for the totals elsewhere.
- `crates/konnect-core/src/router/registry.rs:59-64`: the `sch_batch`
  description and `tool_count` 15.
- `crates/konnect-core/src/outcome.rs` `ADOPTED_OUTCOME_TOOLS` and
  `docs/reliability-legacy-inventory.json` `adopted_outcome_tools`.
- `docs/API_MIGRATIONS.md`: an "Unreleased" entry for the new tool, saying
  that every group is placed as single symbols until bars land.
- The tool description states that the call is all-or-nothing, unlike the
  per-item batch tools, and the one-sheet limit of the guard.

Slice B2:

- `docs/API_MIGRATIONS.md`: the entry gains bars, `max_gap` and
  `stub_length`.
- The tool description gains the grouping rule, the bar shape, the
  collision fallback and the fact that symbol bodies are not checked.
- `crates/konnect/assets/skills/kicad-schematic/SKILL.md`: a bulk-operations
  row ("Many pins to one rail") and a note under `add_power_symbol`.
  `references/wiring-patterns.md`: the decoupling recipe (`:14`) and the
  crystal recipe (`:56`) use the batch tool. The recipes wait for B2,
  because they are about rows of pins.

### Size

See Slices and sizes below.

## Slices and sizes

Four PRs, each reviewable alone and green alone (the four Rust gates, the
toolset cap test `no_toolset_exceeds_max_size` and the doc-count check). The
order puts the guard first, so no pin anchor and no batch tool ever lands
on `main` without it.

| Slice | Content | Code | Tests | Size |
|---|---|---|---|---|
| A1 | Move `handle_add_power_symbol` and `next_pwr_number` to `sch_power.rs` (first commit, no behaviour change); `power_net` validation (D3); the `(power)` definition check; the join guard with `allow_join` (D1), sheet pins and `unlisted`; `AddedMerge::before_names` and `SheetNets::sheet_pins_on_label_net` in `sch_label_rename_guard.rs`; the pure `pin_midwire_junctions` and one write (D2); point-anchor `already_present`; the test fixture edits in the Compatibility table | about 230 moved, 200 to 250 new in `sch_power.rs`, 40 in `sch_label_rename_guard.rs`, 20 in `tools/mod.rs` | 350 to 450 | medium |
| A2 | Pin anchor (`reference`, `pin_number`, `direction`), `root_at` and before roots on `AddedMerge`, `BodyDirection`, the orientation rule, pin-anchor `already_connected` by Value, `x`/`y` out of `required`; the `power_on_pin_kicad10` fixture and README; skill recipes | 150 to 200 in a new `sch_power_anchor.rs` (`sch_power.rs` is 745 lines after A1) | 350 to 450, plus the fixture | medium |
| B1 | `batch_add_power_symbol` in `sch_power_rail.rs`: parsing, resolution, folding (steps 2 and 3a), already-on-rail, every group laid out as Singles, all-or-nothing, the guard, write and readback; registration, counts and outcome inventory; the `power_rows_kicad10` fixture | 300 to 350 | 400 to 500, plus the fixture | medium |
| B2 | Grouping by row and `max_gap`, the bar layout (n = 2, 3, 4 table), the obstacle set and the collision fallback; `max_gap` and `stub_length` arguments; skill recipes | 200 to 250 | 350 to 450 | medium |

Bars are not enabled until B2. In B1 the schema does not advertise
`max_gap` or `stub_length`, so a B1 caller never sees an argument that does
nothing. The collision fallback lands in the same PR as bars, because
without it the guard refuses every crowded row.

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
- Q10. `auto` points every symbol outward from the part, grounds included,
  so GND on an up-facing pin renders inverted (default). The alternative
  hangs ground-kind symbols (pin angle 270) downward, which with no stub
  draws the ground over the part's body.
- Q11. A sheet with unresolved symbols (`SheetNets::unlisted()` non-empty)
  is refused as `plan_blocked` unless `allow_join` is true, which writes and
  warns (default). The alternative only warns, as
  `rename_schematic_net_label` does once a connectivity change is allowed
  (`sch_label_rename.rs:588-594`).
- Q12. Slices land in the order A1, A2, B1, B2, guard first (default). The
  review proposed A1 as the pin anchor and A2 as the guard. That order puts
  an unguarded pin anchor on `main` between the two PRs, so the plan swaps
  the guard into A1.
