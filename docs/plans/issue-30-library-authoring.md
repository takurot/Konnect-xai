# Issue #30: remaining library authoring work

Tracker: https://github.com/takurot/Konnect-xai/issues/30. The upstream PRs and
issues it cites (mixelpixx/Konnect#909, #948, #621, #962 and issues #891, #879,
#565, #878, #877, #894) are design references only.

The issue was written against `676efce`. This plan re-checks every gap on
`9d5604ba` (main after PR #291) and plans only what is still open.

## Status of each gap on `9d5604ba`

Line numbers are in `crates/konnect-core/src/tools/` unless a path is given.
"Live" means the #14 typed IPC placement path (`place_component`,
`update_pcb_from_schematic`, `update_footprints_from_library`).

| # | Gap | Status | Evidence |
|---|---|---|---|
| G1 | `create_symbol` writes empty `Footprint` and `Description`; no keywords, `ki_fp_filters` or custom fields | Open. Only `datasheet` was added (`1685de5e`, upstream PR #235) | `library.rs:4911-4913` still writes `hidden_property("Footprint", "")` and `hidden_property("Description", "")`. The schema (`library.rs:248-295`) has no `footprint`, `description`, `keywords`, `fp_filters` or `fields` |
| G2 | No tool sets those properties on an existing library symbol | Open | No `set_symbol_properties` or other `.kicad_sym` editor: `git log -S set_symbol_properties` is empty, `tool-directory.md:353-374` lists only `create_symbol`, `delete_symbol` and readers. `edit_schematic_component` (`tool-directory.md:98`, #37 plan) edits placed instances, not the library |
| G3 | Hide individual pins | Open | `emit_pin` (`library.rs:3446-3472`) never writes `(hide yes)`; `pin_item_schema` (`library.rs:58-90`) has no `hide`. Only symbol-wide `show_pin_names` / `show_pin_numbers` exist (`library.rs:4869-4884`) |
| G4 | Edit a library symbol's pins in place | Open | No `edit_symbol_pin`: `git log -S edit_symbol_pin` is empty, not in `tool-directory.md` |
| G5 | Oval (slot) drills | Partial. Read and live are done; authoring is open | Authoring: `create_footprint` schema `drill` is a number (`library.rs:119`), writer emits `(drill {d})` (`library.rs:842-846`). Read: `file_pad_drill` (`pcb_components.rs:3652-3667`). Live: `extract_pad_definitions` (`pcb_components.rs:272-288`) and `DsOblong` (`konnect-ipc/src/client.rs:4296-4300`), PR #65. **Defect found:** `edit_footprint_pad` with `drill` rewrites the clause by substring (`library.rs:1554-1564`), so `(drill oval 1 2)` silently becomes `(drill 1)`, a round hole (inferred from the code, not run) |
| G6 | Drill offset | Open on every path | Authoring has no argument. Live refuses any nested drill clause (`library_footprint.rs:456-462`), a named refusal. **Defect found:** the saved-file pad reader looks for `offset` as a direct pad child (`pcb_components.rs:3732-3737`, `SexpNode::find` is direct-child only, `konnect-sexp/src/parser.rs:54`), but KiCad writes it inside `(drill … (offset x y))`, so `get_footprint_info include_pads` and saved `get_component_pads` report no offset for a pad that has one (inferred from the code) |
| G7 | Pad fabrication property (castellated, heatsink, testpoint, BGA, fiducial) | Open for authoring. Live refuses by name, and must keep refusing | `property` is not in the live pad clause allowlist (`library_footprint.rs:434-446`). The vendored KiCad 10 proto `Pad` message has no fabrication-property field (`konnect-ipc/proto/board/board_types.proto:632-663`; field 12 is "used in 11.0"), so the typed path cannot carry it |
| G8 | Chamfered pad corners | Partial. Read and live are done by #14 (PR #65, `0d3813e9` … `2fae11d8`); authoring is open | Live: `pcb_components.rs:240-255`, `client.rs:4253-4281`, chamfer readback in `pcb_footprint_update.rs`. Authoring: `PAD_SHAPES` (`library.rs:23`) lacks `chamfered_rect`; `edit_footprint_pad` deletes `chamfer_ratio` / `chamfer` on any shape change (`library.rs:1427`) |
| G9a | Footprint text items | Open | `create_footprint` writes only reference and value text (`library.rs:727-736`); `set_footprint_graphics` has line, arc, rect, circle and poly only (`footprint_graphics.rs:107-138`). Live already carries `fp_text user` (`library_footprint.rs:171-178`) |
| G9b | Footprint keepout / rule area | Open | No writer. Live refuses a footprint `zone` child by name (`library_footprint.rs:162-164`); closed-board file placement keeps it |
| G10 | `create_footprint` always draws silk; back-side pads get no `B.CrtYd` | Partial. A two-call workaround exists; `create_footprint` itself is unchanged | Unconditional `F.SilkS` rect (`library.rs:677-681`) and hard-coded `F.CrtYd` (`library.rs:672-676`). Afterwards, `set_footprint_graphics` (`91e99866`) can delete `F.SilkS` items (which also removes the pin-1 dot) and append `B.CrtYd` primitives |

Other findings that the slices below must fix because they touch the same code:

- `create_footprint` writes `(version 20240108)` and `fp_text reference/value`
  (`library.rs:885`, `library.rs:727-736`). KiCad 10 saves `(version 20260206)`
  with `(property "Reference" …)` (`tests/fixtures/c_0603_1608metric_kicad10.kicad_mod`).
  `kicad-cli fp upgrade` therefore always rewrites a created footprint, so
  "passes upgrade unchanged" cannot mean byte-identical today (open question Q1).
- `edit_footprint_pad` locates `(at `, `(size ` and `(drill ` by substring
  (`library.rs:1480-1565`), which `konnect-tool-write-safety` forbids.
- `create_symbol` updates the library header with a whole-file
  `content.replace("(version 20240108)", …)` and `find("(generator \"")`
  (`library.rs:4938-4946`), and defaults malformed present values with
  `unwrap_or` (`value`, `datasheet`, `show_pin_names`, `show_pin_numbers`,
  `library.rs:4604-4614`).
- `create_footprint` reports an invalid `roundrect_rratio` or pad layer as an
  untyped `anyhow` error (`library.rs:793-810`, `833-837`), and writes the ratio
  unformatted.

The `library` toolset holds 17 of its 20 tools (`router/registry.rs:107-112`,
`router/mod.rs:359`).

## Data shapes

Two shared models, one per document kind. Every tool that reads or writes the
modelled clauses goes through them, so the JSON schema, the file writer, the
file reader and the live IPC payload cannot drift.

### Pad spec: `crates/konnect-core/src/tools/pad_spec.rs` (new)

```rust
pub(crate) struct PadSpec {
    number: String,
    kind: PadKind,                    // Smd | ThruHole | NpThruHole
    shape: PadShape,
    at: PadAt,                        // x, y in nm; rotation in degrees
    size: (i64, i64),                 // nm, both > 0 after rounding
    layers: Vec<PadLayer>,            // canonical names only
    drill: Option<Drill>,
    fab_property: Option<PadFabProperty>,
    margins: PadMargins,              // solder_mask, solder_paste (mm), solder_paste_ratio
    zone_connect: PadZoneConnect,     // moved from library.rs:1155-1207
}
pub(crate) enum PadShape {
    Circle, Rect, Oval,
    RoundRect { ratio: f64 },                                   // 0..=0.5
    ChamferedRect { ratio: f64, corners: Corners, round_ratio: Option<f64> },
}
pub(crate) struct Drill { hole: Hole, offset: Option<(i64, i64)> }
pub(crate) enum Hole { Round { diameter: i64 }, Oval { width: i64, height: i64 } }
pub(crate) enum PadFabProperty {
    Bga, FiducialGlobal, FiducialLocal, Testpoint, Heatsink, Castellated, Mechanical,
}
```

Each enum has one keyword table of `(json_name, kicad_token)` pairs. The
schema `enum` lists and the parsers both read that table, and a test asserts the
advertised set equals the accepted set. The KiCad tokens (`chamfered_rect`,
`pad_prop_castellated`, `(drill oval W H (offset X Y))`, `(chamfer top_left …)`,
`(solder_mask_margin …)`) are confirmed against a KiCad-saved fixture in slice
P1's Red step, not taken from memory.

Operations:

- `pad_item_schema()` builds `create_footprint.pads.items`.
- `PadSpec::from_args(&Value, "pads[3]")` parses one JSON pad at the boundary
  and returns `invalid_argument` naming the exact field.
- `PadPatch::from_args(&Value)` parses `edit_footprint_pad`'s optional fields.
  An absent field leaves the pad alone; an explicit `null` removes an optional
  clause (`fab_property`, a margin, `drill.offset`).
- `PadSpec::from_sexp(&SexpNode) -> (PadSpec, Vec<Unmodelled>)` reads a saved
  pad. Clauses it does not model (`uuid`, `teardrops`, `primitives`,
  `thermal_*`, and others) are returned by name and kept byte-for-byte by
  edits.
- `PadSpec::clauses()` produces each modelled clause in KiCad's child order.
- `PadSpec::to_ipc() -> Result<IpcPadDefinition, LiveUnsupported>` builds the
  live payload. It refuses by clause name what KiCad 10's API cannot carry
  (`fab_property`, margins until a follow-up wires them).

Callers after migration:

| Caller | Today | After |
|---|---|---|
| `create_footprint` | ad-hoc JSON reads and `format!` (`library.rs:776-868`) | `from_args` then `clauses()` |
| `edit_footprint_pad` | substring edits (`library.rs:1444-1568`) | `from_sexp`, apply `PadPatch`, replace or insert only the changed direct children, re-parse and compare |
| Live placement and refresh | `validate_pad` allowlist (`library_footprint.rs:419-465`) and `extract_pad_definitions` (`pcb_components.rs:220-316`) | `from_sexp` then `to_ipc()`; both legacy functions are deleted in the same PR |
| Saved pad reads | `pad_info_from_sexp` (`pcb_components.rs:3676`) | reads drill shape, offset and fab property from `from_sexp` |

`IpcPadDefinition` (`konnect-ipc/src/types.rs:362-378`) gains
`drill_offset: Option<(f64, f64)>`, and `client.rs:4283` sends it as
`PadStackLayer.offset` instead of the fixed `(0, 0)`.

### Symbol spec: `crates/konnect-core/src/tools/library_symbol_spec.rs` (new)

```rust
pub(crate) struct SymbolProperties {
    footprint: String,          // "" or "Nickname:Footprint"
    datasheet: String,          // "~" normalised to "" as today
    description: String,
    keywords: String,           // written as ki_keywords
    fp_filters: Vec<String>,    // written space-joined as ki_fp_filters; no whitespace inside one filter
    fields: Vec<(FieldName, String)>,   // user fields in caller order, hidden by default
}
pub(crate) struct PinSpec {    // the existing parsed pin plus:
    hide: bool,                 // written as (hide yes) after (length …)
}
```

`FieldName` validation moves out of `sch_field_edit.rs` (`MANDATORY_FIELDS`,
`is_kicad_key`, `check_target_name`, `case_variant`, lines 22-37, 216, 366)
into a shared module, so library and schematic fields follow one set of rules:
mandatory names, reserved `ki_*` names (reachable only through `keywords` and
`fp_filters`), `DNP` refused, control characters refused, and case-insensitive
collisions refused.

`create_symbol` and the new library symbol editor both write through
`SymbolProperties::clauses()` and read through `SymbolProperties::from_symbol(&SexpNode)`.

## Slices

Two independent tracks. Footprint slices P1 to P6 run in order. Symbol slices
S1 to S3 run in order and can proceed in parallel with the footprint track in
their own worktree. Sizes count production and test lines together.

### P1. Pad spec foundation, with two read and edit fixes (L, about 700 lines)

- **Scope.** Create `pad_spec.rs` with today's vocabulary (circle, rect, oval,
  roundrect, round drill, zone connect) plus read-only support for oval drills,
  drill offsets, chamfers and fab properties. Migrate all four callers in the
  table above and delete `validate_pad`, `extract_pad_definitions` and the
  substring editors. Fix G5's oval-to-round loss and G6's missed offset read.
  Make the existing invalid-ratio and invalid-layer errors `invalid_argument`.
- **Out of scope.** New authoring arguments. Live drill offset.
- **Behavior changes.** `edit_footprint_pad` with a numeric `drill` on a pad
  whose hole is oval is refused with `invalid_argument` naming the current
  hole shape. It used to write a round hole. An existing drill offset survives
  a diameter change. Both go in `docs/API_MIGRATIONS.md`.
- **Red first.**
  - `edit_footprint_pad` `drill: 1.2` on a KiCad-saved `(drill oval 1 2)` pad
    is refused and the file is byte-identical (fails today: the file holds
    `(drill 1.2)`).
  - `get_footprint_info include_pads` on a fixture with `(drill 1 (offset 0.5 0))`
    reports the offset (fails today: `null`).
  - `edit_footprint_pad` `x` on a pad whose `uuid` or a field contains the text
    `(at 1 2)` moves only the pad's own `at` (adversarial substring case).
  - Every edit of a KiCad-saved pad keeps unmodelled children byte-identical;
    a no-op edit leaves the file byte-identical.
  - The schema-equals-parser test for every keyword table.
  - The #14 refusal matrix (`library_footprint.rs` tests) still refuses the
    same clauses with the same names, now from `to_ipc()`.
  - Negative control: drop the oval branch from `from_sexp` and confirm the
    first test fails again.
- **Acceptance.** All existing `library_pad_edit_tests.rs`,
  `library_validation_tests.rs`, #14 placement and refresh tests pass unchanged
  except the documented oval refusal. The ignored e2e test
  `native_library_loading_survives_rejected_symbol_and_footprint_edits`
  (`crates/konnect/tests/e2e_kicad.rs:281-366`) still upgrades cleanly.
- **Risks.** Largest refactor of the plan. The #14 chamfer readback depends on
  `IpcPadDefinition` staying identical for supported pads; a test compares the
  old and new `IpcPadDefinition` for every committed `*_kicad10.kicad_mod`
  fixture before the old function is deleted.

### P2. Oval drills and drill offsets, authoring and live (M, about 400 lines)

- **Scope.** `create_footprint.pads[].drill` and `edit_footprint_pad.drill`
  accept a number (round hole, unchanged) or
  `{shape: "circle"|"oval", diameter | width+height, offset?: {x, y}}`.
  Live placement sends the offset as `PadStackLayer.offset` and reads it back;
  the nested-drill refusal is removed for `offset` only. The courtyard and silk
  envelope in `build_footprint_graphics` include the offset copper.
- **Out of scope.** Non-plated slot routing on `Edge.Cuts`. Padstacks.
- **Red first.** A USB-C receptacle footprint (four oval plated slots with
  offsets, SMD signal pads) written by `create_footprint`; a JSON oval with
  `height <= 0` after nm rounding is `invalid_argument`; an oval hole larger
  than its pad is refused; a live mock readback that drops the offset returns
  `ipc_outcome_unknown` with `retry_safe: false`.
- **Acceptance.** The USB-C footprint passes the upgrade round trip
  (defined below) and `pcb drc` on a one-footprint board reports no
  `hole_clearance` or `annular_width` finding caused by the generator.
  Live: the offset survives `place_component` on a real KiCad (local, recorded
  in the PR, since hosted CI has no live IPC).
- **Risk.** `PadStackLayer.offset` is documented as the shape offset from the
  hole center. That matches the file's `(drill … (offset))` (inferred, not
  verified). The live readback test is what proves it.

### P3. Chamfers, fab properties and mask/paste margins, authoring (M, about 400 lines)

- **Scope.** `shape: "chamfered_rect"` with `chamfer: {ratio, corners[]}` and
  optional `roundrect_rratio`; `fab_property`; `solder_mask_margin`,
  `solder_paste_margin`, `solder_paste_ratio`. Both tools.
- **Out of scope.** Live margins: they stay a named refusal, with a follow-up
  issue filed when this PR opens. Live fab property: KiCad 10's API has no
  field for it, so it stays a named refusal that points to closed-board
  placement.
- **Red first.** A castellated module footprint (`fab_property: "castellated"`
  on edge pads, `pad_prop_heatsink` on the paddle); `chamfer.corners` with an
  unknown or repeated corner is refused; a chamfer on a non-rect shape is
  refused; `fab_property` on an `np_thru_hole` pad follows KiCad's rule
  (confirmed against the fixture first); repeating the call is `changed: false`
  with no write.
- **Acceptance.** Castellated module and chamfered pads pass the upgrade round
  trip. Live placement of the castellated footprint is refused before any
  mutation, naming the pad and `property`, and closed-board placement keeps it.

### P4. Silk outline control and back-side courtyard (S, about 200 lines)

- **Scope.** `create_footprint.silkscreen: "outline" | "none"`, default
  `"outline"` (today's output). Courtyard layers follow pad copper: front-only
  pads give `F.CrtYd`, back-only give `B.CrtYd`, SMD pads on both sides give
  both, through-hole (`*.Cu`) gives `F.CrtYd` as KiCad's own libraries do. The
  response adds `courtyard_layers`.
- **Red first.** An all-`B.Cu` footprint gets `B.CrtYd` and no `F.CrtYd`;
  `silkscreen: "none"` writes no `F.SilkS` items but keeps the pin-1 mark on
  `F.Fab`.
- **Acceptance.** On a test board, `pcb drc` reports `courtyards_overlap` for
  two overlapping back-only footprints and none for a back-only footprint
  under a front-only one. Today the back-only footprint's courtyard sits on
  `F.CrtYd`, so it should give the opposite result (inferred, confirmed in Red).

### P5. Footprint text items (M, about 350 lines)

- **Scope.** `create_footprint.texts[]` and a `text` kind in
  `set_footprint_graphics` (`text`, `at`, `rotation`, `layer`, font size and
  thickness, `hide`, `knockout`). Written as `fp_text user`, which the live
  path already carries.
- **Red first.** Text containing `"`, `\`, a newline and `${REFERENCE}` is
  written escaped and read back exactly; a control character is refused;
  `replace` on a layer replaces that layer's user text and keeps reference and
  value.
- **Acceptance.** Upgrade round trip keeps every text item; live placement of
  the footprint keeps the text (existing #14 validator).

### P6. Footprint keepouts (M, about 400 lines)

- **Scope.** `create_footprint.keepouts[]`: `layers`, polygon `points`, and
  the five KiCad restrictions (`tracks`, `vias`, `pads`, `copperpour`,
  `footprints`), each `allowed` or `not_allowed`. Written in the form a
  KiCad-saved fixture shows.
- **Out of scope.** Editing keepouts after creation (re-run with
  `overwrite: true`). Live placement: a footprint `zone` stays refused by
  name, as today.
- **Red first.** A self-intersecting or under-three-point polygon is refused;
  a keepout on a non-copper layer is refused; the upgrade round trip keeps all
  restrictions.
- **Acceptance.** A board with the footprint and a track through the keepout
  gets KiCad's own keepout DRC finding (`pcb drc`), proving KiCad applies it.

### S1. `create_symbol` properties and hidden pins (M, about 400 lines)

- **Scope.** `footprint`, `description`, `keywords`, `fp_filters`,
  `fields: {name: value}` and per-pin `hide`. Replace the whole-file header
  rewrite with a tree edit of the root's direct `version` and
  `generator_version` children. Refuse malformed present values that are
  defaulted today.
- **Red first.** A symbol with `LCSC`, `MPN`, `Footprint` and `ki_fp_filters`
  reads back through `get_symbol_info`; `fields` naming `Footprint`, `ki_x`,
  `DNP` or a case variant of another field is refused; a library containing
  `(version 20240108)` inside a property value keeps that value (fails today);
  a pin with `hide: true` writes `(hide yes)`.
- **Acceptance.** `sym upgrade` round trip keeps every property and hidden
  pin. Placing the symbol with `add_schematic_component` copies the library
  `Footprint` (existing behavior, now non-empty), and `sch erc` raises no
  `lib_symbol_mismatch`.

### S2. Edit an existing library symbol's properties (M, about 500 lines)

- **Scope.** New tool (name in Q2). Set, remove and rename user fields and set
  `footprint`, `datasheet`, `description`, `keywords`, `fp_filters` on one
  symbol in a `.kicad_sym`, with #37's field rules and idempotency
  (`unchanged_fields`, `already_absent`). A derived symbol (`extends`) is
  editable for its own properties.
- **Out of scope.** Placed schematic instances. The response states that
  placed copies change only through `update_symbols_from_library`.
- **Red first.** Edit with a concurrent external write is refused by the
  revision check and the external edit survives; repeating the call writes
  nothing; a second symbol in the same library stays byte-identical.

### S3. Edit an existing library symbol's pins (M, about 450 lines)

- **Scope.** Select a pin by `unit` (optional when the number is unique) and
  `number`; set `name`, `number`, `type`, `style`, `length`, `hide`, and
  position. A derived symbol is refused, naming the parent that owns its pins.
  A renumber onto an existing number in the same unit is refused unless the
  symbol already allows duplicate numbers as jumpers.
- **Red first.** Hiding duplicate power pins on a multi-unit symbol; a moved
  pin is reported so that `update_symbols_from_library` will later refuse it
  without `allow_pin_moves` (existing guard, `tool-directory.md:112`).
- **Acceptance.** `sym upgrade` round trip; `sch erc` on a sheet that places
  the edited symbol after `update_symbols_from_library`.

## Upgrade round trip, CI and local runs

The round trip is the issue's "passes `kicad-cli fp upgrade` / `sym upgrade`
unchanged" criterion, under default Q1:

1. Write with the served tool.
2. `kicad-cli fp upgrade --force --output <dir> <lib.pretty>` or
   `kicad-cli sym upgrade --force --output <file> <lib.kicad_sym>`; exit 0 is
   necessary but not sufficient.
3. Parse both the written and the upgraded document with `PadSpec::from_sexp`
   / `SymbolProperties::from_symbol` and assert they are equal, including every
   pad's drill, offset, chamfer, fab property and margins, every text item and
   keepout, every property and every pin's `hide`.
4. Where the slice says so, run `pcb drc` or `sch erc` and compare finding
   kinds against a frozen expectation, not the exit code.

In CI, these are `#[ignore]` tests in `crates/konnect/tests/e2e_kicad.rs`,
next to the existing upgrade test at lines 281-366. The `e2e-kicad-unix.yml`
lane runs them with `--ignored` on hosted Linux and macOS (lines 139-141). The
PR must grep the job log for each new test name's `ok` line, because an
early-return skip passes silently.

Locally, run the same tests on a machine with KiCad 10 with
`KICAD_CLI` set and `CARGO_TARGET_DIR` under `~/.cache`, through the serialized
verification lane this 8 GiB host requires. Drive the served tool once with the
project `verify` skill and keep the transcript. Live IPC checks (P2 offset
readback, P3 and P6 refusals) run only locally against a real PCB editor and
are recorded in the PR as such.

Fixtures are authored for this issue, saved through
`kicad-cli fp upgrade --force` / `sym upgrade --force`, and committed with a
`.README.md` recording the KiCad version and commands. Stock KiCad footprints
are not committed (CC BY-SA, same choice as
`library_footprint.rs:530-532`).

## Write safety rules

These apply to every slice and follow `konnect-tool-write-safety`.

- **Boundary parsing.** Each argument is parsed once into `PadSpec`,
  `PadPatch` or `SymbolProperties`. A malformed present value is
  `invalid_argument` naming the field; nothing is defaulted. Dimensions are
  checked after rounding to nm (`checked_pad_dimension`, `round6`). Explicit
  `null` versus absent is decided per field and tested at the handler, not
  only through the compiled schema.
- **Document checks.** Exact extension (`.kicad_mod`, `.kicad_sym`) and parsed
  root (`footprint`, `kicad_symbol_lib`) before any byte range is used;
  pre-6.0 `module` roots keep today's named refusal.
- **Escaping.** Every string goes through `konnect_sexp::escaped_string` or
  `quoted`. Control characters in names, field values, text items and pin
  names are refused. Symbol and field names also pass `valid_library_identifier`.
- **Tree edits only.** Edits replace, insert or delete direct children found
  through `konnect-sexp`; new clauses go where KiCad writes them (the
  `PAD_CHILDREN_AFTER_ZONE_CONNECT` pattern at `library.rs:1228-1240`).
  Unmodelled children, other pads and other symbols stay byte-identical.
- **Revision-checked writes.** Edits read with `read_consistent`, build the
  candidate in memory, re-parse it, compare the parsed model with the plan,
  then `write_atomic_if_unchanged`. New files use `write_new_library_document`
  and refuse an existing destination unless `overwrite: true` was passed after
  inspection. Each slice unit-tests the plan-mismatch path so the check is
  shown able to fail.
- **Readback.** Responses report the values parsed from the written file,
  never the request. A failed reload after publication is
  `mutation_outcome_uncertain`.
- **Idempotency.** The same call twice writes nothing the second time and says
  so.
- **Live honesty.** A clause the typed IPC path cannot carry is refused before
  mutation by name, pointing to closed-board placement. A live readback
  mismatch after commit is `ipc_outcome_unknown`, `retry_safe: false`.
- **Shared definitions.** Library edits never touch schematics or boards. The
  response points to `update_symbols_from_library` /
  `update_footprints_from_library`, which keep their existing pin-move and
  `include_shared` guards.

## Compatibility

All new arguments are optional and additive; today's calls produce the same
files except for the changes below, each recorded in `docs/API_MIGRATIONS.md`
in its slice:

- P1: `edit_footprint_pad` refuses a numeric `drill` on an oval hole instead of
  converting it to round, and keeps an existing offset.
- P1: invalid pad layer and ratio errors become structured `invalid_argument`.
- P2: live placement of a footprint with a drill offset succeeds instead of
  being refused.
- S1: non-string `value` or `datasheet` and non-boolean pin-visibility flags
  sent directly to the handler are refused instead of defaulted.
- S2/S3: one or two new tools in the `library` toolset (17 of 20 today);
  `ToolsetMeta.tool_count` and `tool-directory.md` change with them.

## Throughput checkpoint

- Blocking first step: P1, because P2, P3 and the #14 live path all read pads
  through it. S1 blocks S2 and S3 through `SymbolProperties`.
- Independent workstreams: the footprint track and the symbol track share no
  files except `library.rs`'s tool list; each slice gets its own worktree and
  branch from the latest main.
- Shared mutable state: Rust gates run one at a time on this host.
- Smallest safe decomposition: one PR per slice, each ending in its own
  upgrade round trip.

## Open questions

- **Q1. What does "passes upgrade unchanged" mean?** Default: the semantic
  round trip above (the parsed model is equal after `upgrade`). The
  alternative is byte-identical output, which needs `create_footprint` and
  `create_symbol` to emit KiCad 10's exact format and layout (version
  `20260206`, `property` instead of `fp_text` for reference and value, tab
  indentation) and is about one more M slice before P2.
- **Q2. Public shape of the library symbol editor.** Default: one tool,
  `edit_library_symbol`, carrying `properties`, `remove_fields`,
  `rename_fields` and `pins`, applied in one revision-checked write and using
  one toolset slot. The alternative is the issue's two tools. Either way the
  name avoids `set_symbol_properties`, because upstream uses that name for
  placed schematic symbols (#37 plan, `issue-37-symbol-fields.md:1-37`), and
  reusing it for library symbols would give one name two meanings.
