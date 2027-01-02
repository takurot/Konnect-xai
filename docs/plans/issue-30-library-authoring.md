# Issue #30: remaining library authoring work

Tracker: https://github.com/takurot/Konnect-xai/issues/30. The upstream PRs and
issues it cites (mixelpixx/Konnect#909, #948, #621, #962 and issues #891, #879,
#565, #878, #877, #894) are design references only.

The issue was written against `676efce`. This plan re-checks every gap on
`9d5604ba` (main after PR #291) and plans only what is still open. An
independent spec review was folded in afterwards; each finding was checked
against the code before it changed this plan.

## Status of each gap on `9d5604ba`

Line numbers are in `crates/konnect-core/src/tools/` unless a path is given.
"Live" means the #14 typed IPC placement path (`place_component`,
`update_pcb_from_schematic`, `update_footprints_from_library`).

| # | Gap | Status | Evidence |
|---|---|---|---|
| G1 | `create_symbol` writes empty `Footprint` and `Description`; no keywords, `ki_fp_filters` or custom fields | Done in S1. Was open: only `datasheet` was added (`1685de5e`, upstream PR #235) | `library.rs:4911-4913` still writes `hidden_property("Footprint", "")` and `hidden_property("Description", "")`. The schema (`library.rs:248-295`) has no `footprint`, `description`, `keywords`, `fp_filters` or `fields` |
| G2 | No tool sets those properties on an existing library symbol | Done in S2. Was open | No `set_symbol_properties` or other `.kicad_sym` editor: `git log -S set_symbol_properties` is empty, `tool-directory.md:353-374` lists only `create_symbol`, `delete_symbol` and readers. `edit_schematic_component` (`tool-directory.md:98`, #37 plan) edits placed instances, not the library |
| G3 | Hide individual pins | Done in S1. Was open | `emit_pin` (`library.rs:3446-3472`) never writes `(hide yes)`; `pin_item_schema` (`library.rs:58-90`) has no `hide`. Only symbol-wide `show_pin_names` / `show_pin_numbers` exist (`library.rs:4869-4884`) |
| G4 | Edit a library symbol's pins in place | Done in S3. Was open | No `edit_symbol_pin`: `git log -S edit_symbol_pin` is empty, not in `tool-directory.md` |
| G5 | Oval (slot) drills | Done in P2. Was partial: read and live done, authoring open | Authoring: `create_footprint` schema `drill` is a number (`library.rs:119`), writer emits `(drill {d})` (`library.rs:842-846`). Read: `file_pad_drill` (`pcb_components.rs:3652-3667`). Live: `extract_pad_definitions` (`pcb_components.rs:272-288`) and `DsOblong` (`konnect-ipc/src/client.rs:4296-4300`), PR #65. **Defect found:** `edit_footprint_pad` with `drill` rewrites the clause by substring up to the first `)` (`library.rs:1554-1564`), so `(drill oval 1 2)` silently becomes `(drill 1)`, a round hole. With an offset, `(drill oval 1 2 (offset 0 1))`, the substring stops at the offset's `)` and the edited pad gains a stray `)`; the whole-document balance check (`parse_library_document`, `library.rs:1312-1345`) then refuses the write, so nothing is written, but the error blames a malformed `footprint_path` instead of the drill (both inferred from the code, not run) |
| G6 | Drill offset | Done in P1a (read) and P2 (authoring, live). Was open on every path | Authoring has no argument. Live refuses any nested drill clause (`library_footprint.rs:456-462`), a named refusal. **Defect found:** the saved-file pad reader looks for `offset` as a direct pad child (`pcb_components.rs:3732-3737`, `SexpNode::find` is direct-child only, `konnect-sexp/src/parser.rs:54`), but KiCad writes it inside `(drill … (offset x y))`, so `get_footprint_info include_pads` and saved `get_component_pads` report no offset for a pad that has one (inferred from the code) |
| G7 | Pad fabrication property (castellated, heatsink, testpoint, BGA, fiducial) | Done in P3 (authoring). Was open. Live refuses by name, and must keep refusing | `property` is not in the live pad clause allowlist (`library_footprint.rs:434-446`). The vendored KiCad 10 proto `Pad` message has no fabrication-property field (`konnect-ipc/proto/board/board_types.proto:632-663`; field 12 is "used in 11.0"), so the typed path cannot carry it |
| G8 | Chamfered pad corners | Done in P3. Was partial: read and live were done by #14 (PR #65, `0d3813e9` … `2fae11d8`), authoring was open | Live: `pcb_components.rs:240-255`, `client.rs:4253-4281`, chamfer readback in `pcb_footprint_update.rs`. Authoring: `PAD_SHAPES` (`library.rs:23`) lacks `chamfered_rect`; `edit_footprint_pad` deletes `chamfer_ratio` / `chamfer` on any shape change (`library.rs:1427`) |
| G9a | Footprint text items | Done in P5. Was open | `create_footprint` writes only reference and value text (`library.rs:727-736`); `set_footprint_graphics` has line, arc, rect, circle and poly only (`footprint_graphics.rs:107-138`). Live already carries `fp_text user` (`library_footprint.rs:171-178`) |
| G9b | Footprint keepout / rule area | Done in P6. Was open | No writer. Live refuses a footprint `zone` child by name (`library_footprint.rs:162-164`); closed-board file placement keeps it |
| G10 | `create_footprint` always draws silk; back-side pads get no `B.CrtYd` | Done in P4. Was partial: a two-call workaround existed | Unconditional `F.SilkS` rect (`library.rs:677-681`) and hard-coded `F.CrtYd` (`library.rs:672-676`). Afterwards, `set_footprint_graphics` (`91e99866`) can delete `F.SilkS` items (which also removes the pin-1 dot) and append `B.CrtYd` primitives |

Other findings that the slices below must fix because they touch the same code:

- `create_footprint` writes `(version 20240108)` and `fp_text reference/value`
  (`library.rs:885`, `library.rs:727-736`). KiCad 10 saves `(version 20260206)`
  with `(property "Reference" …)` (`tests/fixtures/c_0603_1608metric_kicad10.kicad_mod`).
  `kicad-cli fp upgrade` therefore always rewrites a created footprint, so
  "passes upgrade unchanged" cannot mean byte-identical today (open question Q1).
- `edit_footprint_pad` locates the number, `(at `, `(size ` and `(drill ` by
  substring (`library.rs:1444-1568`), which `konnect-tool-write-safety` forbids.
  The realistic failure is a pad number that contains the text: for
  `(pad "(at 9)" smd rect (at 1 2) …)`, an `x` edit rewrites the number's text
  and leaves the pad where it was. The result still parses, so it is written
  (inferred from the code, not run).
- `create_symbol` updates the library header with a whole-file
  `content.replace("(version 20240108)", …)` and `find("(generator \"")`
  (`library.rs:4938-4946`), and defaults malformed present values with
  `unwrap_or` (`value`, `datasheet`, `show_pin_names`, `show_pin_numbers`,
  `library.rs:4604-4614`).
- `create_footprint` reports an invalid `roundrect_rratio` or pad layer as an
  untyped `anyhow` error (`library.rs:793-810`, `833-837`), and writes the ratio
  unformatted.

The `library` toolset holds 18 of its 20 tools (`router/registry.rs:107-112`,
`router/mod.rs:359`).

## Data shapes

Two shared models, one per document kind. Every tool that reads or writes the
modelled clauses goes through them, so the JSON schema, the file writer, the
file reader and the live IPC payload cannot drift.

### Pad spec: `crates/konnect-core/src/tools/pad_spec.rs` (new)

```rust
pub(crate) struct PadSpec {
    number: String,
    kind: PadKind,                    // Smd | ThruHole | NpThruHole | Connect
    shape: PadShape,
    at: PadAt,                        // x, y in nm; rotation in degrees
    size: (i64, i64),                 // nm, both > 0 after rounding
    layers: Vec<String>,              // as written; P2's from_args checks canonical names
    drill: Option<Drill>,
    fab_property: Option<PadFabProperty>,
    remove_unused_layers: bool,
    margins: PadMargins,              // solder_mask, solder_paste (nm), solder_paste_ratio
    zone_connect: PadZoneConnect,     // moved from library_pad_edit.rs
}
pub(crate) enum PadShape {
    Circle, Rect, Oval, Trapezoid, Custom,
    RoundRect { round_ratio: Option<f64>, chamfer: Option<Chamfer> },   // 0..=0.5; None: clause absent
    ChamferedRect { round_ratio: Option<f64>, chamfer: Chamfer },       // read-only token
}
pub(crate) struct Chamfer { ratio: Option<f64>, corners: Option<Corners> }
pub(crate) struct Drill { hole: Option<Hole>, offset: Option<(i64, i64)> }   // hole None: an offset without a hole
pub(crate) enum Hole { Round { diameter: i64 }, Oval { width: i64, height: i64 } }
pub(crate) enum PadFabProperty {
    Bga, FiducialGlobal, FiducialLocal, Testpoint, Heatsink, Castellated, Mechanical, PressFit,
}
```

KiCad 10 writes a chamfered pad as `roundrect` with `chamfer_ratio` and
`chamfer` (it refuses the `chamfered_rect` token, measured in P1a), so
`RoundRect` carries the optional chamfer. `ChamferedRect` exists only because
Konnect test text and the live path accept that token today. `Trapezoid` and
`Custom` are read so that `from_sexp` reads every pad a KiCad file holds (the
committed fixtures have 16 custom pads); `to_ipc` refuses them by name.
`connect` is a KiCad pad type that 8 fixture pads use and the live path sends
as an edge connector. `remove_unused_layers` is modelled because KiCad writes it
on every through-hole pad and the live path refuses `yes`.

Each enum has one keyword table of `(json_name, kicad_token)` pairs. The
schema `enum` lists and the parsers both read that table, and a test asserts the
advertised set equals the accepted set. P1b changes no caller, so no schema
reads the tables yet: its test checks that every table entry round-trips
through `from_sexp`, that a token outside the table is refused, and that each
enum an existing schema advertises (`PAD_TYPES`, `PAD_SHAPES`,
`edit_footprint_pad.zone_connect`) is contained in the matching table. P2
moves the schemas onto the tables and makes the check an equality of the
authorable entries.

### KiCad tokens: observed versus unverified

A token goes into a writer only after a KiCad-produced file shows it. Tokens
that only appear in Konnect-authored test text do not count.

| Token or rule | Status today | Measured in |
|---|---|---|
| `(property pad_prop_heatsink)` after `drill`, before `layers` | Observed: stock `placement_fidelity/ESP32-WROOM-32.kicad_mod:577` and `custom_pads_*_kicad10.kicad_mod` | none needed |
| `(zone_connect 2)`, pad child order `at size drill property layers remove_unused_layers zone_connect uuid` | Observed: same ESP32 fixture, `pad_zone_connect_*_kicad10.kicad_mod` | none needed |
| `(drill oval W H)` | Observed: kept by headless KiCad 10.0.8 `fp upgrade --force`, `pad_drill_shapes_kicad10.kicad_mod` | P1a (measured) |
| `(drill oval W H (offset X Y))`, `(drill D (offset X Y))` | Observed: kept, with the offset nested inside `drill` on its own line, same fixture | P1a (measured) |
| `(drill (offset X Y))`, an offset with no hole, on an `smd` or `connect` pad | Observed: kept by the same command, and used by KiCad's stock library. `(drill D (offset X Y))` on an `smd` pad loses the diameter and keeps the offset | P2 (measured) |
| `(drill oval D D)`; `(offset 0 0)` | Written back as `(drill oval D)`; a zero offset is dropped | P2 (measured) |
| `roundrect_rratio` on a `rect` pad | Dropped by the same command | P2 (measured) |
| `(offset X Y)` as a direct pad child, outside `drill` | Rejected: the same command refuses the footprint, exit 2 ("cannot load library") | P1a (measured) |
| `(drill D)` on an `smd` or `connect` pad | Dropped: headless `fp upgrade --force` exits 0 and writes the pad without it; a `thru_hole` control keeps it. `edit_footprint_pad` refuses `drill` on such pads | P1a (measured) |
| Pad child order `at size rect_delta drill property layers remove_unused_layers keep_end_layers roundrect_rratio chamfer_ratio chamfer die_length solder_mask_margin solder_paste_margin solder_paste_margin_ratio clearance zone_connect thermal_bridge_width thermal_bridge_angle thermal_gap options primitives teardrops tenting uuid` | Observed: three scrambled pads (round-trip `fp upgrade --force`, exit 0) were written in this order. `net pinfunction pintype` are dropped from a footprint library; KiCad-saved boards (`drc_ownership_j1.kicad_pcb`) show them after `roundrect_rratio` and before `uuid`. `zone_layer_connections` was dropped and `padstack` not tried: unverified | P1a (measured) |
| `chamfered_rect` as the pad shape token | Rejected: the same command refuses a footprint with an `smd chamfered_rect` pad, exit 2; `roundrect` with `chamfer_ratio` and `chamfer` is accepted | P1a (measured), for P3 |
| `pad_prop_castellated`, `pad_prop_bga`, `pad_prop_testpoint`, `pad_prop_mechanical`, `pad_prop_pressfit` | Kept by headless KiCad 10.0.8 `fp upgrade --force` on a `thru_hole circle` pad, `pad_fab_properties_kicad10.kicad_mod`; an unknown `pad_prop_bogus` is dropped | P1c (measured) |
| `pad_prop_fiducial_glob`, `pad_prop_fiducial_loc` | Kept, same fixture | P1c (measured) |
| Every `pad_prop_*` on every pad type | Kept on `smd`, `connect`, `thru_hole` and `np_thru_hole` pads. `pcb drc` gives a `padstack` warning for `castellated`, `mechanical` and `pressfit` off `thru_hole`, `bga` off `smd`, and all eight on `np_thru_hole` | P3 (measured) |
| `roundrect` with no `roundrect_rratio`; `chamfer` with no `chamfer_ratio` | KiCad reads and writes them as `(roundrect_rratio 0.25)` and `(chamfer_ratio 0.2)` | P1c (measured) |
| `(chamfer …)` corners | Kept in the order `top_left top_right bottom_left bottom_right`, whatever the order read; a repeated corner is merged; an unknown one refuses the footprint, exit 2. On a `rect` pad KiCad turns the pad into a `roundrect` | P3 (measured) |
| Chamfer ratio range | KiCad keeps -0.1, 0, 0.7 and 0.9, and plots what it is given; `pcb drc` reports only the negative one (`padstack_invalid`). Konnect keeps its own cap of 0.5, past which two cuts on one side overlap, and authors only ratios above 0 | P3 (measured) |
| A chamfered pad's `roundrect_rratio` | Always written; an absent one becomes 0.25. Konnect writes 0 unless the call gives one | P3 (measured) |
| Zero `solder_mask_margin`, `solder_paste_margin`, `solder_paste_margin_ratio` | Dropped from a footprint with no version or one up to 20240201; kept from 20240202 | P3 (measured) |
| `solder_mask_margin`, `solder_paste_margin`, `solder_paste_margin_ratio` | Kept, negative too, in the child order above. Paste ratio -2 and 1000 are kept; the Gerber paste opening is gone from -0.5 down | P3 (measured) |
| Pin `(hide yes)` after `(length …)` | Observed in a KiCad 10 schematic's embedded symbol (`rotate_fields_kicad10.kicad_sch:503-506`) and kept there by headless KiCad 10.0.8 `sym upgrade --force`, `symbol_properties_kicad10.kicad_sym`. A bare `hide` is rewritten as `(hide yes)`, and `(hide no)` is dropped | S1 (measured) |
| Symbol property order: mandatory, user fields, `ki_keywords`, `ki_fp_filters` | Kept by the same command; an empty `ki_*` record is dropped | S1 (measured) |
| Hidden `power_in` pin | `sch export netlist` joins every copy to the global net named after the pin; a hidden `passive` pin joins only what it sits on | S1 (measured) |
| `(fp_text user "…" (at X Y R) (layer "L") (effects (font (size H W) (thickness T))))` | Kept with its quotes, backslashes, line break and `${REFERENCE}`, on every layer tried; `R` comes back in [0, 360) | P5 (measured) |
| `(layer "L" knockout)`, `(justify mirror)` | Kept. `pcb drc` gives `nonmirrored_text_on_back_layer` for plain text on `B.SilkS`, `B.Cu`, `B.Mask` and `B.Fab`, and nothing once mirrored | P5 (measured) |
| `(hide yes)` or `hide` on `fp_text user` | Rewritten as a hidden custom field, `(property "Field4" "…")`, from formats 20221018, 20240108 and 20260206. Not written; `hide` is refused | P5 (measured) |
| Text size outside 0.001 to 250 mm | Clamped to that range | P5 (measured) |
| Footprint keepout `zone` layout | Observed in stock `ESP32-WROOM-32.kicad_mod`, and kept by headless KiCad 10.0.8 `fp upgrade --force`, `footprint_keepouts_kicad10.kicad_mod`. A missing `uuid` or `placement` is added | P6 (measured) |
| Keepout layers | One layer is written `(layer "F.Cu")`, also when read as `(layers "F.Cu")`. `*.Cu` becomes the 32 names, in the order `F.Cu B.Cu In1.Cu … In30.Cu`. `F.SilkS` is kept, and refused by Konnect | P6 (measured) |
| Keepout outline | A repeated corner is dropped, also one that closes the outline. A self-crossing outline is kept | P6 (measured) |
| Keepout in DRC | `tracks`, `vias`, `pads` and `copperpour` give `items_not_allowed`, for the footprint's own pads too; `footprints` does only when the keepout has the other footprint's outer layer. An inner layer the board lacks, named next to one it has, gives `lib_footprint_mismatch`; the full `*.Cu` list does not | P6 (measured) |
| Zone corners of a placed footprint | Board positions, unlike every other footprint child, in formats 20211014 to 20260206 | P6 (measured) |

**Measurement step.** The first slice that writes an unverified token starts
with it, before Red. Hand-write a minimal `.kicad_mod` or `.kicad_sym` using
the candidate token, run headless `kicad-cli fp upgrade --force` or
`kicad-cli sym upgrade --force` (never the GUI), and record what KiCad kept,
rewrote or dropped, or the error it raised. The upgraded file is committed as
the fixture with a `.README.md` recording the KiCad version and commands. A
token KiCad drops or rejects is not written; the slice refuses that input by
name instead.

### Pad spec operations

- `pad_item_schema()` builds `create_footprint.pads.items`.
- `PadSpec::from_args(&Value, "pads[3]")` parses one JSON pad at the boundary
  and returns `invalid_argument` naming the exact field.
- `PadPatch::from_args(&Value)` parses `edit_footprint_pad`'s optional fields.
  An absent field leaves the pad alone; an explicit `null` removes an optional
  clause (`fab_property`, a margin, `drill.offset`).
- `PadSpec::from_sexp(&SexpNode) -> Result<(PadSpec, Vec<Unmodelled>), PadRefusal>`
  reads a saved pad. Clauses it does not model (`uuid`, `teardrops`,
  `primitives`, `thermal_*`, and others) are returned by name and kept
  byte-for-byte by edits. A modelled clause that is malformed or repeated is
  refused naming the clause, where the legacy reader defaulted a non-number
  rotation, `roundrect_rratio` or drill to zero or no hole.
- `PadSpec::clauses()` produces each modelled clause in KiCad's child order.
- `PadSpec::to_ipc(&self, &[Unmodelled]) -> Result<IpcPadDefinition, PadRefusal>`
  builds the live payload. It takes the unmodelled clauses because the typed
  path refuses most of them (all but `uuid` and `tstamp`), and a `PadSpec`
  alone does not hold them. It refuses by clause name what the typed path
  cannot carry; with several such clauses it names the first in
  `PAD_CHILD_ORDER`, which is file order for a KiCad-saved pad.
  `PAD_CHILD_ORDER` moves from `library_pad_edit.rs` to `pad_spec.rs`.

Call sites, re-counted on `9d5604ba` with `grep -rn`:

| Legacy function | Production call sites | Test call sites |
|---|---|---|
| `extract_pad_definitions` (`pcb_components.rs:220`) | 6: `pcb_components.rs:986`, `3333`, `4179`, `4377`; `pcb_footprint_update.rs:1105`; `pcb_sync.rs:2686` | 9: `pcb_components.rs:4675`, `5147`, `5752`, `5911`, `6107`; `pcb_footprint_update.rs:5497`; `pcb_sync.rs:3001`; `jlcpcb_midpoints.rs:637`, `668` |
| `validate_pad` (`library_footprint.rs:419`) | 1: `library_footprint.rs:167`, inside `validate_supported_children` | 0 direct; reached through the #14 refusal matrix |

Callers after migration:

| Caller | Today | After | Slice |
|---|---|---|---|
| `edit_footprint_pad` | substring edits (`library.rs:1444-1568`) | span edits of direct pad children (P1a), then `from_sexp` and `PadPatch` (P2) | P1a, P2 |
| Saved pad reads | `pad_info_from_sexp` (`pcb_components.rs:3676`) reads `offset` as a pad child | reads `drill > offset` (P1a), then drill shape, offset and fab property from `from_sexp` (P1c) | P1a, P1c |
| Live placement and refresh | `validate_pad` and `extract_pad_definitions` | `from_sexp` then `to_ipc()`; both legacy functions deleted | P1b adds, P1c migrates and deletes |
| `create_footprint` | ad-hoc JSON reads and `format!` (`library.rs:776-868`) | `from_args` then `clauses()` | P2 |

`IpcPadDefinition` (`konnect-ipc/src/types.rs:362-378`) carries number, type,
shape, position, rotation, size, round or oval drill, layers, roundrect ratio
and chamfer only. It has no margin, fabrication property, zone connect or
offset field, and that is deliberate except for the offset: P2 adds
`drill_offset: Option<(f64, f64)>`, and `client.rs:4283` sends it as
`PadStackLayer.offset` instead of the fixed `(0, 0)`. P3b adds the margins.
Fabrication property and pad `zone_connect` stay off the allowlist
(`library_footprint.rs:434-446`), so live placement keeps refusing them by
clause name (P3).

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
into a shared module in S1, so library and schematic fields follow one set of
rules: mandatory names, reserved `ki_*` names (reachable only through
`keywords` and `fp_filters`), `DNP` refused, control characters refused, and
case-insensitive collisions refused. `sch_field_edit.rs`'s callers move to the
shared module in the same PR.

`create_symbol` and the new library symbol editor both write through
`SymbolProperties::clauses()` and read through `SymbolProperties::from_symbol(&SexpNode)`.

## Slices

Two independent tracks. Footprint slices P1a to P6 run in order. Symbol slices
S1 to S3 run in order and can proceed in parallel with the footprint track in
their own worktree. Sizes count production and test lines together.

| Slice | Size | Blocks |
|---|---|---|
| P1a. Pad edit defect fixes | M, about 450 | P1b |
| P1b. `PadSpec` beside the legacy readers | M, about 550 | P1c |
| P1c. Migrate callers, delete legacy | M, about 400 (net negative production lines) | P2 |
| P2. Oval drills and offsets | L, about 650 | P3 |
| P3. Chamfers, fab properties, margins | M, about 500 | P4 |
| P4. Silk control and back courtyard | S, about 200 | P5 |
| P5. Footprint text items | M, about 350 | P6 |
| P6. Footprint keepouts | M, about 450 | none |
| S1. `create_symbol` properties, hidden pins | M, about 600 | S2 |
| S2. Library symbol property edits | L, about 700 | S3 |
| S3. Library symbol pin edits | L, about 650 | none |

### P1a. Pad edit defect fixes (M, about 450 lines)

- **Scope.** Replace `edit_footprint_pad_block`'s substring edits with span
  edits of direct pad children. Fix G5's oval-to-round loss and G6's missed
  offset read in `pad_info_from_sexp`. Make the existing invalid-ratio and
  invalid-layer errors of `create_footprint` `invalid_argument`. Run the
  measurement step for `(drill oval W H)` and `(drill … (offset X Y))`.
- **Edit mechanism (decision).** Span-based edits that keep source bytes.
  `konnect-sexp` has no node span API; `SexpNode` carries no byte ranges. It
  does have `find_direct_child_blocks` and `find_direct_child_blocks_at`
  (`konnect-sexp/src/writer.rs:917`, `927`), which return each direct child's
  byte range. P1a's module instead tokenizes the pad's direct items
  (`item_ranges`, using `find_balanced_block` for nested lists) so that it can
  address the header tokens as well as the children. P1a adds one helper,
  `set_pad_child(pad_block: &str, head: &str, clause: Option<&str>) -> String`,
  generalised from `set_pad_zone_connect` and `leading_whitespace_start`
  (`library.rs:1222-1260`). It replaces the child whose head matches, deletes
  it for `None`, or inserts before the first sibling that KiCad writes after
  `head`, copying that sibling's leading whitespace so tabs and CRLF survive.
  The siblings that follow each head come from one ordered `PAD_CHILD_ORDER`
  table, taken from the observed child order above (the places of
  `zone_layer_connections` and `padstack` are unverified), that replaces
  `PAD_CHILDREN_AFTER_ZONE_CONNECT` (`library.rs:1228-1240`); separate
  per-head tables would each be a suffix of it. A value inside a child (one
  `at` coordinate, one `size` dimension, the drill diameter) is replaced as
  that child's direct token, keeping every other token's bytes. The pad number
  and shape are edited as the pad's second and fourth tokens, located through
  the parsed pad, not the first `"`. The new code lives in a sibling module,
  `tools/library_pad_edit.rs`, because `library.rs` is far past the 800-line
  limit.
  The alternative, regenerating the pad and rewriting the tests that pin
  layout, was rejected: it breaks byte preservation of unmodelled children,
  which `konnect-tool-write-safety` requires, and churns every layout test.
- **Behavior changes.** `edit_footprint_pad` with a numeric `drill` on a pad
  whose hole is oval is refused with `invalid_argument` on `drill` naming the
  current hole shape. It used to write a round hole, or, with an offset, be
  refused as a malformed `footprint_path`. A numeric `drill` keeps an existing
  offset. A round hole written `(drill D D)` has both numbers replaced; two
  unequal numbers, a quoted `"oval"` (decoded as the readers decode it) and a
  non-numeric first atom are refused on `drill`, file unchanged. So are a
  drill that is not finite (`nan`, `inf`) and a `drill` on an `smd` or
  `connect` pad, which KiCad drops (measured above). A pad with two children
  of the edited head, or with any quoted child head, is refused on the edited
  field before writing, also under `match_all`. A bare number replacing a
  quoted token gets a space where it would touch the next token. A newly added `drill` goes where KiCad writes it, before `property`
  and `layers`, not at the end of the pad. The `(roundrect_rratio 0.25)` that a
  change to `roundrect` adds also goes where KiCad writes it, after `layers`
  and before `net`, `zone_connect` and `uuid`, instead of after the pad's last
  child; and the shape children a shape change removes take their leading
  whitespace with them instead of leaving a blank line. A present
  non-number `x` or `y` is refused instead of ignored, and an `x`, `y`,
  `width` or `height` edit of a pad with no `at` or `size` is refused instead
  of reporting success without a change. All of these go in
  `docs/API_MIGRATIONS.md`.
- **Tests that change.** One existing `edit_footprint_pad` assertion pins the
  old append position: `library_pad_edit_tests.rs:72-76` expects
  `(layers "F.Cu" "F.Paste" "F.Mask") (drill 0.6))`. It becomes
  `(size 1 1.5) (drill 0.6) (layers …)`. Two `create_footprint` tests in
  `library.rs`
  (`create_footprint_rejects_invalid_pad_layer_without_writing`,
  `create_footprint_rejects_invalid_roundrect_ratio_without_writing`) call
  `expect_err`, which pins the untyped `anyhow` error; they become checks of
  the structured `invalid_argument` and its field. Every other existing
  `library_pad_edit_tests.rs`, `library_validation_tests.rs` (which accepts
  either error form) and zone-connect assertion (`library.rs:7284-7390`, which
  compare against KiCad-written pads) holds unchanged, because
  replace-in-place keeps the surrounding bytes. The CRLF and tab test near
  `library.rs:8037` (`get_footprint_info_reads_kicad_style_layout_structurally`)
  is a read test and is unaffected.
- **Same defect elsewhere, out of scope.** The Specctra DSN exporter also reads
  the pad offset as a direct pad child (`specctra.rs:1430`), and its test
  builds that non-KiCad layout (`specctra.rs:2694`), so a real drill offset is
  exported as no offset. It is a separate tool and goes to its own issue.
- **Red first.**
  - `drill: 1.2` on a KiCad-saved `(drill oval 1 2)` pad is refused on `drill`
    and the file is byte-identical (fails today: the file holds `(drill 1.2)`).
  - Adversarial: `drill: 1.2` on `(drill oval 1 2 (offset 0 1))` is refused on
    `drill` naming the oval hole (fails today: refused on `footprint_path` as
    malformed, after building a pad with a stray `)`).
  - `drill: 1.2` on `(drill 1 (offset 0.5 0))` writes `(drill 1.2 (offset 0.5 0))`.
  - Realistic substring case: `x: 5` on `(pad "(at 9)" smd rect (at 1 2) …)`
    moves the pad to `(at 5 2)` and keeps the number `"(at 9)"` (fails today);
    the same for `width` on a pad numbered `"(size 1)"`, and `new_number` on a
    pad numbered `"a\"b"`, whose escaped quote ends today's number search
    early.
  - `x: "5"` sent directly to the handler is refused on `x` (today ignored).
  - `get_footprint_info include_pads` on a fixture with `(drill 1 (offset 0.5 0))`
    reports the offset (fails today: `null`).
  - Every edit of a KiCad-saved CRLF and tab pad changes only the edited
    child's bytes; a no-op edit leaves the file byte-identical.
  - Negative control: point `set_pad_child` at the first `)` again and confirm
    the offset test fails.
- **Deferred to P2.** `edit_footprint_pad` still re-parses only for balance:
  comparing the parsed pad with the plan, reporting read-back values instead
  of the requested `shape`, and `changed: false` for a repeated call come with
  `PadPatch` in P2.
- **Acceptance.** The ignored e2e test
  `native_library_loading_survives_rejected_symbol_and_footprint_edits`
  (`crates/konnect/tests/e2e_kicad.rs:281-366`) still upgrades cleanly, plus
  the round trip below for an edited oval-with-offset pad.

### P1b. `PadSpec` beside the legacy readers (M, about 550 lines)

- **Scope.** Create `PadSpec`, `PadSpec::from_sexp` and `PadSpec::to_ipc` in
  `pad_spec.rs` with today's vocabulary (circle, rect, oval, roundrect,
  chamfered_rect read-only, round and oval drill, offset read-only, zone
  connect, fab property read-only), plus the keyword tables. `validate_pad`
  and `extract_pad_definitions` stay and keep every caller.
- **Out of scope.** Any caller change. New authoring arguments.
- **Red first.**
  - Differential test: for every committed `.kicad_mod` fixture (the ten
    `*_kicad10.kicad_mod` files, P1a's two included, plus
    `placement_fidelity/*.kicad_mod`, found by scanning
    `tests/fixtures`), pad by pad,
    `from_sexp` then `to_ipc` gives the same `Ok(IpcPadDefinition)` as
    `extract_pad_definitions`, field for field, and refuses exactly when
    `validate_pad` or `extract_pad_definitions` refuses, with the same clause
    name. Pad by pad, because the legacy path checks every pad with
    `validate_pad` before it extracts any, so on a whole footprint its first
    error can come from a later pad. Values are compared after the nm round
    trip, which is exact for the six decimals KiCad writes.
  - The #14 refusal matrix (`pcb_components.rs:5100-5115` and the
    `library_footprint.rs` tests) run against `to_ipc()` gives the same
    refusals.
  - The schema-equals-parser test for every keyword table.
  - Negative control: drop the oval branch from `from_sexp` and confirm the
    differential test fails on a fixture with an oval hole.
- **Acceptance.** The differential test passes; no production behavior changes.

### P1c. Migrate callers, then delete the legacy readers (M, about 400 lines)

- **Scope.** Move the 7 production call sites and 9 test call sites in the
  table above to `from_sexp` and `to_ipc()`, move `pad_info_from_sexp` onto
  `from_sexp`, then delete `validate_pad`, `extract_pad_definitions` and the
  P1b differential test's legacy side in the same PR.
  The test call sites also include P1b's own `pad_spec_tests.rs`, whose
  `library_footprint.rs` pad cases call `validate_supported_children` on
  partial pads (no `at`, `size` or `layers`); they are completed into whole
  pads, as P1b's matrix test does, because `from_sexp` refuses a missing `at`
  before `to_ipc` can name the clause under test.
- **Model corrections found while migrating.** Both measured with headless
  KiCad 10.0.8 `fp upgrade --force`.
  - KiCad keeps `(property pad_prop_pressfit)`, a token missing from
    `PAD_FAB_PROPERTIES`, so `from_sexp` refuses a KiCad-written press-fit
    pad. Moving the saved pad readers onto `from_sexp` would turn that into a
    refused read, so P1c adds `PressFit` to the table (read only, like the
    rest until P3). KiCad also keeps the other seven tokens and drops an
    unknown one.
  - KiCad reads a `roundrect` pad with no `roundrect_rratio` as 0.25 and a
    chamfer with no `chamfer_ratio` as 0.2, and writes those values. The
    model's `f64` ratios default an absent clause to 0, which the saved
    readers would then report as a measured 0 where they report `null` today.
    `round_ratio` and `Chamfer::ratio` become `Option<f64>`. `to_ipc` still
    sends 0 for an absent ratio, as the live path does today; that live
    default is a separate defect, issue #303.
- **Not in P1c.** The saved readers' table row above lists the fabrication
  property, but `IpcPad` has no field for it and the live reader cannot fill
  one (the KiCad 10 proto `Pad` has none). P1c keeps the reader output shape;
  reporting the fabrication property moves to P3 with its authoring.
- **Behavior changes for existing callers.** Each goes in
  `docs/API_MIGRATIONS.md`.
  - Live placement, duplicate, array placement, `update_footprints_from_library`
    and `update_pcb_from_schematic` live placement: every input in P1b's
    strictness list (PR #299, Compatibility) is refused on its clause. The
    differential shows no committed fixture hits any of them.
  - `repair_corrupted_footprints` read library pads with
    `extract_pad_definitions` alone, without `validate_pad`, and rebuilt each
    pad from the typed payload, so a library pad clause the typed path cannot
    carry (`property`, `zone_connect`, a drill offset, margins) was dropped
    from the repaired pad. It now reports `library_pad_parse_failed` naming
    that clause and leaves the footprint alone.
  - The saved pad readers (`get_component_pads` file path,
    `get_footprint_info include_pads`) refuse a pad that `from_sexp` refuses,
    naming the clause, where they reported `null` or a default: an unknown
    type or shape, a missing `size` or `layers`, and the strictness list.
- **Red first.** The #14 placement, refresh, sync and JLCPCB midpoint tests
  are the oracle and must pass unchanged. New Red tests for each behavior
  change above: the repair refusal, a saved read of a malformed pad, a
  press-fit pad read, and `null` for an absent ratio. Before the legacy
  `pad_info_from_sexp` body is deleted, a characterization test compares it
  with the `from_sexp`-based one on every pad of every committed board and
  footprint fixture.
- **Acceptance.** `grep -rn "extract_pad_definitions\|fn validate_pad("`
  over `crates` returns nothing (without the `(`, it also matches the
  unrelated `validate_pad_layers` of `create_footprint`). The #14 chamfer readback tests in `pcb_footprint_update.rs`
  pass unchanged.

### P2. Oval drills and drill offsets, authoring and live (L, about 650 lines)

- **Scope.** Move `create_footprint` onto `from_args` and `clauses()`, and
  `edit_footprint_pad` onto `from_sexp` and `PadPatch`. Then
  `create_footprint.pads[].drill` and `edit_footprint_pad.drill` accept a
  number (round hole, unchanged) or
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
- **Partial success.** Live placement is one IPC commit. A refusal before the
  commit changes nothing. After the commit, a readback that disagrees with the
  plan returns `ipc_outcome_unknown`, `retry_safe: false`, with the placed
  footprint's KIID and reference and the expected and observed offset per pad,
  so the caller can inspect or delete it. There is no automatic undo, because
  an undo would be a second unverified mutation, and a retry would place a
  second copy.
- **Acceptance.** The USB-C footprint passes the upgrade round trip
  (defined below), including the offset negative control, and `pcb drc` on a
  one-footprint board matches a frozen kicad-cli report with no
  `hole_clearance` or `annular_width` finding caused by the generator.
  Live: the offset survives `place_component` on a real KiCad (local, recorded
  in the PR, since hosted CI has no live IPC).
- **Risk.** `PadStackLayer.offset` is documented as the shape offset from the
  hole center. The live run below confirms it matches the file's
  `(drill … (offset))`.

- **Measured and decided in P2.**
  - The USB-C footprint written by `create_footprint` keeps every clause
    through headless `fp upgrade --force`, and `pcb drc` on its board reports
    0 violations. The same board with offsets grown to 0.28 mm reports four
    `annular_width` errors, so the report does see the offset.
  - The stock KiCad 10.0.8 library has pads with an offset and no hole.
    The pad model reads and places them; `create_footprint` does not author
    them.
  - A zero offset is accepted and not written.
  - The shared writer's coordinate check refused any document with
    `(drill (offset …))` or `(drill oval D)`. It now checks the numbers that
    are there.
  - Live, on a real KiCad 10.0.8 with a disposable board:
    `a_drill_offset_survives_live_placement_and_a_kicad_save`
    (`live_kicad_tools.rs`, ignored by default) places an oval slot with its
    copper offset (0.1, -0.2) at 30 degrees. KiCad's readback and its saved
    board both hold that offset, so `PadStackLayer.offset` is the file's
    `(drill … (offset X Y))`. The back side was not placed live.

### P3. Chamfers, fab properties and mask/paste margins, authoring (M, about 500 lines)

- **Scope.** Measurement step for every P3 token in the table above. Then
  `shape: "chamfered_rect"` with `chamfer: {ratio, corners[]}` and optional
  `roundrect_rratio` (only if the measurement shows KiCad writes it);
  `fab_property`; `solder_mask_margin`, `solder_paste_margin`,
  `solder_paste_ratio`. Both tools. The chamfer ratio range and the
  `np_thru_hole` rule follow what the measurement shows.
- **Out of scope.** Live margins, fab property and pad `zone_connect`.
  `IpcPadDefinition` has no field for any of them (`types.rs:362-378`), and
  that is deliberate: they stay off the live allowlist
  (`library_footprint.rs:434-446`) and stay named refusals that point to
  closed-board placement. KiCad 10's API has no fab-property field at all;
  for margins a follow-up issue is filed when this PR opens ([#312](https://github.com/takurot/Konnect-xai/issues/312)).
- **Red first.** A castellated module footprint (`fab_property: "castellated"`
  on edge pads, heatsink on the paddle); `chamfer.corners` with an unknown or
  repeated corner is refused; a chamfer on a non-rect shape is refused;
  `fab_property` on an `np_thru_hole` pad follows the measured rule; repeating
  the call is `changed: false` with no write. A live test asserts placement of
  a pad with each of `property`, `solder_mask_margin`, `solder_paste_margin`,
  `solder_paste_margin_ratio` and `zone_connect` is refused before any IPC
  mutation, naming the pad and the clause.
- **Acceptance.** Castellated module and chamfered pads pass the upgrade round
  trip. Live placement of the castellated footprint is refused before any
  mutation, naming the pad and `property`, and closed-board placement keeps it.
- **Decided in P3.**
  - Any fabrication property is accepted on any pad type, because KiCad keeps
    it and its DRC only warns. The schema says which pairs DRC expects.
  - A zero margin is refused when the footprint's format would drop it, which
    is every file `create_footprint` writes today (format 20240108).
  - The paste ratio is limited to -1 to 1, so a percentage is refused.
  - `chamfer` is given whole. It is refused on a pad that is not chamfered
    unless `shape: "chamfered_rect"` comes with it.
  - `get_footprint_info include_pads` reports the new clauses.
    `get_component_pads` does not: its live and file answers have one shape,
    and the live API cannot fill them.

### P3b. Pad margins on an open board ([#312](https://github.com/takurot/Konnect-xai/issues/312))

- **Scope.** `place_component`, `place_component_array`, `duplicate_component`,
  `add_mounting_hole`, `update_pcb_from_schematic`, `update_footprints_from_library` and
  `repair_corrupted_footprints` send `solder_mask_margin`,
  `solder_paste_margin` and `solder_paste_margin_ratio` of a pad, and read them
  back after the commit.
- **Out of scope.** A margin on the footprint itself, `property`,
  `zone_connect` and every other refused clause: they keep their named refusal.
  Repair never checked clauses on the footprint itself, and still does not.
  `get_component_pads` keeps its answer.
- **Measured on a live KiCad 10.0.8** (a probe pad per case through
  `CreateItems`, `UpdateItems`, a save, a reload and KiCad's own flip).

  | Sent | KiCad |
  |---|---|
  | Each of the three alone, and all together | Kept in the readback, the save and after a reload |
  | Zero, each of the three | Kept as zero, and saved as `(… 0)` |
  | No message, or a message with no value | No message in the readback, and no clause in the save |
  | The mask and paste modes | Always read back as unknown |
  | Only one of two fields of the paste message | The other stays absent |
  | Negative margins, ratio -1/3 and 1000 | Kept. The save writes 10 digits of the ratio |
  | `front_outer_layers` only, or different values for front and back | The live pad keeps them as sent. The save writes the front value, and a reload gives it to both sides |
  | `back_outer_layers` only | The save loses it |
  | The same ratio with more than 10 digits | Kept until a reload, then the 10 saved digits |
  | `UpdateItems` with a pad that no longer has a margin | The margin is removed |
  | KiCad's flip | Values stay, on both sides |

- **Design.**
  - `IpcPadDefinition.margins: IpcPadMargins` holds three `Option`s, so absent
    is not zero. The builder sends the same values for front and back, as KiCad
    holds a pad it loaded from a file. A pad without a margin has no outer
    layer message. Otherwise a later refresh would always plan a change.
  - A zero margin in a footprint older than format 20240202 is sent as absent,
    because KiCad reads it so. A footprint without a `version` counts as older.
    `ipc_pad_definitions` decides this, since it has the footprint. The
    constant is the one authoring uses.
  - The paste ratio is sent with the 10 digits KiCad saves, so that a reload
    does not make a refresh plan a change.
  - The readback of pad offsets becomes one readback of pad offsets and
    margins, `FootprintPads`. It matches pads by number and position, per
    footprint KIID or reference. It is skipped only for a created footprint with
    neither. One that has a KIID replaces a part on the board and may have to
    remove a margin, so it is always checked. Front and back are both compared,
    and a pad without a margin in a checked footprint must read back without
    one. A difference is `ipc_outcome_unknown`, `retry_safe: false`, naming the
    pad and the clause.
  - Repair takes the library's margins, as it takes the pad's size and shape. A
    board placed by the version that caused #244 may lack them, and repair
    cannot tell that from a margin removed by hand. It rebuilds a part on the
    back with the refresh's mirroring. The review found that it put such a part
    on the front layers, and a live KiCad confirmed it.
- **Red first.** The payload of each clause alone, of zero and of absent, on
  both sides; the old-format zero; placement, array, sync, refresh (front and
  back, and a second refresh that is a no-op) and repair succeed; a readback
  that drops a margin, turns absent into zero or changes only the back side is
  uncertain and is not repeated.
- **Acceptance.** An ignored live test places, saves and refreshes pads with
  each clause, zero and absent. `property`, `zone_connect` and a footprint-level
  margin (repair aside) are still refused before any write.
- **Live result.** `pad_margins_survive_live_placement_a_save_and_a_refresh`
  passes on KiCad 10.0.8. Driven by hand on the same KiCad: schematic sync (then
  `noop`, and a value change that updates a part at 37 degrees),
  `duplicate_component`, a refresh of a footprint flipped to the back, and a
  repair on each side, which gives the pads and drawings of KiCad's own flip.
  After a reload a refresh plans `pads` for
  any SMD footprint, with or without margins
  ([#333](https://github.com/takurot/Konnect-xai/issues/333)). Closed-board
  placement keeps the zero of an old-format footprint
  ([#334](https://github.com/takurot/Konnect-xai/issues/334)).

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
  under a front-only one, diffed against a frozen kicad-cli report. Before
  P4 both pairs were reported, since every courtyard sat on `F.CrtYd`
  (measured in Red).
- **Decided in P4.**
  - `silkscreen: "none"` moves the reference text to `F.Fab`, since it was the
    third `F.SilkS` item.
  - Unplated holes and pads without copper do not choose a side, so locating
    holes keep a back-only part's courtyard on the back. A footprint with no
    pad that chooses keeps `F.CrtYd`.
  - Two courtyards are the same rectangle, round all pads.
  - Silk, fab and texts of a back-only footprint stay on the front layers.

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
- **Decided in P5.**
  - No `hide`, because KiCad does not keep hidden user text (token table).
  - Text on a `B.*` layer is written mirrored.
  - `replace` swaps only the kinds the call lists, so calls with shapes keep
    the layer's text as they do today. `delete` still removes shapes only, so
    no call removes a layer's last text.
  - Live placement refuses knockout, mirrored and non-square text by name.
  - `get_footprint_info` lists user text among the graphics.

### P6. Footprint keepouts (M, about 450 lines)

- **Scope.** `create_footprint.keepouts[]`: `layers`, polygon `points`, and
  which of the five KiCad restrictions (`tracks`, `vias`, `pads`, `copperpour`,
  `footprints`) apply.
- **Token layout.** Taken from the KiCad 10.0.8 stock
  `placement_fidelity/ESP32-WROOM-32.kicad_mod` (`version 20260206`), the
  only KiCad-written footprint keepout in the repository. The zone is a
  direct footprint child after the pads and before `embedded_fonts` and
  `model`, with no `net` or `name`:

  ```
  (zone
    (layers "F.Cu" "B.Cu" …)
    (uuid "…")
    (hatch full 0.508)
    (connect_pads (clearance 0))
    (min_thickness 0.254)
    (keepout (tracks not_allowed) (vias not_allowed) (pads not_allowed)
             (copperpour not_allowed) (footprints not_allowed))
    (placement (enabled no) (sheetname ""))
    (fill (thermal_gap 0.508) (thermal_bridge_width 0.508) (island_removal_mode 0))
    (polygon (pts (xy -24 -9.8) (xy 24 -9.8) …)))
  ```

  That fixture lists every copper layer. The token table has the single-layer
  form and `*.Cu`, measured in P6.
- **Out of scope.** Editing keepouts after creation (re-run with
  `overwrite: true`). Live placement: a footprint `zone` stays refused by
  name, as today.
- **Red first.** A self-intersecting or under-three-point polygon is refused;
  a keepout on a non-copper layer is refused; the upgrade round trip keeps all
  restrictions.
- **Acceptance.** A board with the footprint and a track through the keepout
  gets KiCad's own keepout DRC finding (`pcb drc`), diffed against a frozen
  report, proving KiCad applies it.
- **Decided in P6.**
  - The argument lists what is forbidden, `disallow: ["tracks", …]`, instead of
    five `allowed`/`not_allowed` flags. It uses the words of the board rule area
    tool of #37, and an empty list is refused, since it would forbid nothing.
  - `layers` takes `*.Cu` and writes the 32 names KiCad writes for it.
  - `footprints` on inner layers alone is refused, because KiCad never checks it.
  - KiCad reads a footprint zone's corners as board positions. Closed-board
    placement, moves and rotations now carry them; before, acceptance could not
    pass. A closed-board flip of such a footprint stays refused by name.
  - `get_footprint_info` does not list keepouts.

### S1. `create_symbol` properties and hidden pins (M, about 600 lines)

- **Scope.** Extract the `FieldName` rules from `sch_field_edit.rs` into the
  shared module and move #37's callers to it. Add `footprint`, `description`,
  `keywords`, `fp_filters`, `fields: {name: value}` and per-pin `hide`.
  Replace the whole-file header rewrite with a tree edit of the root's direct
  `version` and `generator_version` children. Refuse malformed present values
  that are defaulted today. Measurement step for pin `(hide yes)` in a
  `.kicad_sym`.
- **Red first.** A symbol with `LCSC`, `MPN`, `Footprint` and `ki_fp_filters`
  reads back through `get_symbol_info`; `fields` naming `Footprint`, `ki_x`,
  `DNP` or a case variant of another field is refused; a library containing
  `(version 20240108)` inside a property value keeps that value (fails today);
  a pin with `hide: true` writes `(hide yes)`. #37's field tests pass
  unchanged after the extraction.
- **Acceptance.** `sym upgrade` round trip keeps every property and hidden
  pin. Placing the symbol with `add_schematic_component` copies the library
  `Footprint` (existing behavior, now non-empty), and `sch erc` raises no
  `lib_symbol_mismatch`, diffed against a frozen report.

- **Decided in S1.**
  - `FieldName` applies #37's rules only. A colon or quote in a field name is
    accepted, since KiCad keeps both; `valid_library_identifier` stays for
    symbol names.
  - Control characters are refused in every text argument, including those
    `create_symbol` already had.
  - There is no `PinSpec`. Pins stay JSON objects validated in
    `parse_symbol_items`, which gained `hide` and the checks for the values
    that were defaulted.
  - A hidden pin may share a point with a pin of the same name in
    `power_pins`, which refused every shared point before. The automatic
    layouts (power unit, glyph supplies, the triangle's power split) keep the
    pair together, or the hidden pin would be left unconnected or sit on
    another supply.
  - `sch erc` does not compare a pin's visibility, so the `sym upgrade`
    comparison covers `hide`.

### S2. Edit an existing library symbol's properties (L, about 700 lines)

- **Scope.** New tool (name in Q2). Set, remove and rename user fields and set
  `footprint`, `datasheet`, `description`, `keywords`, `fp_filters` on one
  symbol in a `.kicad_sym`, with #37's field rules and idempotency
  (`unchanged_fields`, `already_absent`).
- **Derived symbols (`extends`).** An edit touches only the named symbol's own
  `property` children; it never writes the parent or a derived symbol.
  - On a derived symbol, `set` writes or replaces its own copy. `remove` and
    `rename` act only on its own copy; naming a field the symbol has only
    through its parent is refused with `not_own_field`, naming the parent.
  - On a parent, the response lists `derived_symbols` that have their own copy
    of a changed field and therefore did not change, found with the
    cycle-guarded `extends` walk (`library.rs:5130-5160`).
  - Whether KiCad shows a parent's user field on a derived symbol that has no
    copy of it is unverified. S2's measurement step settles it: place parent
    and derived symbols in a schematic, run `kicad-cli sch export bom`, and
    freeze the field values. Until then the response does not claim
    inheritance either way.
  - Renaming a symbol itself is out of scope, because it would orphan
    `extends` references.
  This matches S3, which refuses pin edits on a derived symbol because its
  pins belong to the parent.
- **Partial success.** All operations in one call are validated against the
  current document first. Any refusal refuses the whole call with no write and
  lists every reason (`plan_blocked`, `sch_field_edit.rs:429`). Otherwise one
  `write_atomic_if_unchanged` applies all of them, and readback verifies each
  (`verify_field_plan`, `sch_field_edit.rs:664`). A readback mismatch after the
  write is `mutation_outcome_uncertain`, listing each operation whose readback
  disagreed. No operation is ever applied alone.
- **Out of scope.** Placed schematic instances. The response states that
  placed copies change only through `update_symbols_from_library`.
- **Red first.** Edit with a concurrent external write is refused by the
  revision check and the external edit survives; repeating the call writes
  nothing; a second symbol in the same library stays byte-identical; one bad
  operation among three refuses all three with the file byte-identical;
  removing a parent-only field on a derived symbol is refused.

- **Decided in S2.**
  - The measurement used `sch erc`, since `sch export bom` reads the placed
    part's fields and not the library's. KiCad 10.0.8 shows a parent's user
    field on a derived symbol that has no copy of it, and a parent's built-in
    property where the derived one is empty
    (`symbol_edit_kicad10.README.md`). The response reports this as
    `inherited_fields`.
  - `derived_symbols` counts an empty built-in property as no copy, because it
    follows the parent.
  - `not_own_field` starts a reason of `plan_blocked`, so a call with several
    refusals still lists them all.
  - A new name that differs only in case from one on a parent or derived symbol
    is refused, because both would show on one part. To change the case of a
    field both hold, remove the derived copy, rename, and set it again.
  - `Reference` and `Value` are not editable, and unknown names in `properties`
    are refused.
  - Conflict, readback and the library's other symbols are handled on the whole
    file by `write_atomic_if_unchanged`. The header version is left alone.

### S3. Edit an existing library symbol's pins (L, about 650 lines)

- **Scope.** Select a pin by `unit` (optional when the number is unique) and
  `number`; set `name`, `number`, `type`, `style`, `length`, `hide`, and
  position. A derived symbol is refused, naming the parent that owns its pins.
  A renumber onto an existing number in the same unit is refused unless the
  symbol already allows duplicate numbers as jumpers. Pin operations join S2's
  property operations in the same all-or-nothing plan and single write.
- **Red first.** Hiding duplicate power pins on a multi-unit symbol; a moved
  pin is reported so that `update_symbols_from_library` will later refuse it
  without `allow_pin_moves` (existing guard, `tool-directory.md:112`); a call
  with a valid property edit and an invalid pin edit writes nothing.
- **Acceptance.** `sym upgrade` round trip; `sch erc` on a sheet that places
  the edited symbol after `update_symbols_from_library`, diffed against a
  frozen report.

- **Decided in S3.**
  - `pins` is a list of `{number, unit?, body_style?, name?, set}`. The body style
    and the name are needed because stock libraries have symbols with two body
    styles, and eight pins whose number repeats within a unit by mistake.
  - Renumbering checks the pins KiCad draws together: unit 0 and body style 0
    count with every other.
  - The plan is replayed on its own result, and a call that would change it again
    is refused. That covers swapping two numbers, also across units.
  - A repeated renumber finds its old number gone. It changes nothing when one
    pin already has every value the call sets, and is refused otherwise.
  - KiCad 10.0.8 reads a space in a pin name or number as `_`, rounds lengths to
    0.0001 mm, and cannot load a library with a pin angle other than 0, 90, 180
    or 270. The tool writes the values KiCad would store.
  - A library older than format 20241209 gets the bare `hide` its KiCad writes.
  - The body does not follow a moved pin. Moving a pin onto another is not
    refused, because stacked pins are normal; `same_point_as` reports it.

## Upgrade round trip, CI and local runs

The round trip is the issue's "passes `kicad-cli fp upgrade` / `sym upgrade`
unchanged" criterion, under default Q1. Q1 keeps semantic equality, but
`konnect-kicad-evidence` forbids using Konnect's own reader as the oracle, so
the comparison does not go through `PadSpec` or `SymbolProperties` on either
side:

1. Write with the served tool.
2. `kicad-cli fp upgrade --force --output <dir> <lib.pretty>` or
   `kicad-cli sym upgrade --force --output <file> <lib.kicad_sym>`; exit 0 is
   necessary but not sufficient.
3. **Per-clause raw-token comparison.** For each modelled clause (each pad's
   `at`, `size`, `drill` with its `offset`, `property`, `chamfer_ratio`,
   `chamfer`, margins; each text item; each keepout's `layers`, `keepout` and
   `pts`; each symbol `property`; each pin's `hide`), take the clause's raw
   token list from both files and compare it, numbers compared after rounding
   to nm. Clauses are matched by owner (pad number and position, text content,
   property name, pin unit and number), not by position, because the
   `20240108` to `20260206` upgrade adds default clauses, reorders children
   and turns `fp_text reference/value` into `property`. Defaults KiCad adds
   are an explicit per-slice allowlist; any other added, dropped or changed
   modelled clause fails. Whole-model equality is not used.
4. **Frozen kicad-cli fixture.** Each slice commits the tool's output and the
   file `kicad-cli … upgrade` produced from it, with a `.README.md` recording
   the KiCad version and commands. A normal unit test (every CI lane, no
   KiCad) compares fresh tool output per clause against the frozen
   kicad-cli file. The ignored e2e test re-runs `upgrade` and compares per
   clause against the same frozen file, which also catches a KiCad version
   that changes its output.
5. **DRC and ERC.** Where the slice says so, run `pcb drc` or `sch erc` with
   JSON output and diff rule ids and counts against a frozen kicad-cli report
   stored next to its input, not the exit code.
6. **Negative control.** A test deletes one modelled clause from the written
   file before step 3 (the `offset` in P2, `property` in P3, a pin's `hide` in
   S1) and asserts the comparison fails.

In CI, the KiCad-dependent steps are `#[ignore]` tests in
`crates/konnect/tests/e2e_kicad.rs`, next to the existing upgrade test at
lines 281-366. The `e2e-kicad-unix.yml` lane runs them with `--ignored` on
hosted Linux and macOS (lines 139-141). The PR must grep the job log for each
new test name's `ok` line, because an early-return skip passes silently.

Locally, run the same tests on a machine with KiCad 10 with
`KICAD_CLI` set and `CARGO_TARGET_DIR` under `~/.cache`, through the serialized
verification lane this 8 GiB host requires. Drive the served tool once with the
project `verify` skill and keep the transcript. Live IPC checks (P2 offset
readback, P3 and P6 refusals) run only locally against a real PCB editor and
are recorded in the PR as such.

Fixtures for this issue are authored for it and saved through headless
`kicad-cli fp upgrade --force` / `sym upgrade --force`, with a `.README.md`
recording the KiCad version and commands. No new stock KiCad footprints are
committed (CC BY-SA, same choice as `library_footprint.rs:530-532`); the two
already under `tests/fixtures/placement_fidelity/` keep their own licence file
and are read, not extended.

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
- **Span edits only.** Edits replace, insert or delete whole direct children
  through `set_pad_child` (P1a) or its symbol counterpart. New clauses go
  where KiCad writes them, before the first later sibling in the child-order
  table (`PAD_CHILD_ORDER` for pads), copying that sibling's leading
  whitespace. Unmodelled children, other pads and other
  symbols stay byte-identical, including tabs and CRLF.
- **Revision-checked writes.** Edits read with `read_consistent`, build the
  candidate in memory, re-parse it, compare the parsed model with the plan,
  then `write_atomic_if_unchanged`. New files use `write_new_library_document`
  and refuse an existing destination unless `overwrite: true` was passed after
  inspection. Each slice unit-tests the plan-mismatch path so the check is
  shown able to fail.
- **All or nothing.** A call with several operations either applies all of
  them in one write or none (S2, S3, `edit_footprint_pad` with `match_all`).
- **Readback.** Responses report the values parsed from the written file,
  never the request. A failed reload after publication is
  `mutation_outcome_uncertain`.
- **Idempotency.** The same call twice writes nothing the second time and says
  so.
- **Live honesty.** A clause the typed IPC path cannot carry is refused before
  mutation by name, pointing to closed-board placement. A live readback
  mismatch after commit is `ipc_outcome_unknown`, `retry_safe: false`, with
  the placed item's KIID.
- **Shared definitions.** Library edits never touch schematics or boards. The
  response points to `update_symbols_from_library` /
  `update_footprints_from_library`, which keep their existing pin-move and
  `include_shared` guards.

## Compatibility

All new arguments are optional and additive; today's calls produce the same
files except for the changes below, each recorded in `docs/API_MIGRATIONS.md`
in its slice:

- P1a: `edit_footprint_pad` refuses a numeric `drill` on an oval hole on the
  `drill` field instead of converting it to round, and keeps an existing
  offset.
- P1a: a `drill` added to a pad that had none is written before `property` and
  `layers`, where KiCad writes it, instead of at the end of the pad.
- P1a: invalid pad layer and ratio errors become structured `invalid_argument`.
- P1a: an added `roundrect_rratio` goes before `net`, `zone_connect` and
  `uuid`; removed shape children take their leading whitespace; non-number
  `x`/`y` and edits of a pad with no `at` or `size` are refused.
- P2: live placement of a footprint with a drill offset succeeds instead of
  being refused.
- P2: `create_footprint` refuses `drill` on an `smd` pad, `roundrect_rratio`
  on a pad that is not `roundrect` and a non-number `rotation`; both tools
  refuse an oval hole larger than its pad and lengths beyond the board range.
- P2: `edit_footprint_pad` refuses a pad the model cannot read, reports
  `changed`, and counts only changed pads in `updated_count`.
- P3: live refusals over a pad name the pad, `get_footprint_info` pads have
  four more keys, and `shape: "roundrect"` on a chamfered pad with square
  corners sets the default ratio.
- P4: the courtyard of a footprint with SMD pads on the back moves to, or is
  repeated on, `B.CrtYd`, and the response has one more key.
- P5: `get_footprint_info` lists user text among the graphics, and the
  `create_footprint` response has one more key.
- S1: non-string `value` or `datasheet` and non-boolean pin-visibility flags
  sent directly to the handler are refused instead of defaulted, as are
  malformed `glyph` values and pin positions, lengths and styles. Control
  characters are refused in every text argument.
- P6: closed-board placement, moves and rotations carry a footprint's zones, and
  the `create_footprint` response has one more key.
- S2: one new tool, `edit_library_symbol`, in the `library` toolset (18 of 20).
  S3 adds `pins` to it.

## Throughput checkpoint

- Blocking first step: P1a, then P1b and P1c, because P2, P3 and the #14 live
  path all read pads through `PadSpec`. S1 blocks S2 and S3 through
  `SymbolProperties` and the shared field rules.
- Independent workstreams: the footprint track and the symbol track share no
  files except `library.rs`'s tool list; each slice gets its own worktree and
  branch from the latest main.
- Shared mutable state: Rust gates run one at a time on this host.
- Smallest safe decomposition: one PR per slice, each ending in its own
  check (P1b in its differential test, P1c in the unchanged #14 suite, the
  rest in their upgrade round trip).

## Open questions

- **Q1. What does "passes upgrade unchanged" mean?** Default: semantic
  equality, judged by the per-clause raw-token comparison, the frozen
  kicad-cli fixture, the frozen DRC/ERC report and the negative control in the
  round trip section; not by Konnect's own reader on both sides. The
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
