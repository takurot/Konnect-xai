# Konnect — Tool Directory

Canonical reference for every MCP tool exposed by Konnect. Generated from the Rust source (not from hand-maintained prose), so it reflects what the binary actually serves.

**Source of truth**
- Toolset metadata + declared counts: `crates/konnect-core/src/router/registry.rs` (`ALL_TOOLSETS`)
- Meta-tool definitions: `crates/konnect-core/src/router/meta_tools.rs` (`meta_tool_descriptions()`)
- Per-tool names + descriptions: `crates/konnect-core/src/tools/<toolset>.rs` (each `tool!(…)` in the `tools()` vec)

Compatibility notes for removed or narrowed arguments are recorded in
[`docs/API_MIGRATIONS.md`](docs/API_MIGRATIONS.md).

## Overview

- **21 toolsets** organized into 10 categories
- **245 registered tools** + **7 always-visible meta-tools** = **252 total**
- **Discovery pattern**: the server pre-loads only the **starter kit** (`project`, `config`) so baseline `tools/list` costs ~2K tokens instead of ~23K. The LLM reads `list_toolboxes` → calls `load_toolset(name)` to expose additional tools on demand; `unload_toolset(name)` prunes them. `tools/list_changed` is notified on every mutation. If the LLM calls a tool whose toolset isn't loaded, the error names the owning toolset so recovery is a single `load_toolset` hop. `load_toolset` also accepts an array of names to load several toolsets with a single `tools/list` refresh.
- **Live-only tools**: every tool registered with `BoardAccess::LiveOnly` serves a description that starts with "Requires KiCad running with the board open; there is no saved-file fallback." The server adds the sentence from `board_access` (`ToolDef::served_description`), so the tool sources do not repeat it.
- **Observability**: every `tools/call` is recorded — ring buffer of the last 100 calls + per-tool counters + JSONL at `<konnect dir>/logs/calls.jsonl`. The LLM self-diagnoses via `get_recent_calls` and `server_stats`.

## Meta-tools (always visible)

Seven cross-platform tools, grouped into *discovery/routing*, *observability*,
and *runtime diagnostics*. The standalone Unix executable running exclusively
over stdio also advertises `reload_server`; embedded, HTTP, mixed-transport,
and Windows servers do not.

### Discovery / routing

| Tool | Purpose |
|------|---------|
| `list_toolboxes` | List all 21 toolsets with category, tool count, and whether each is currently loaded. The LLM's starting point. |
| `load_toolset` | Load a toolset by name to expose its tools in `tools/list`. Returns the list of tools added. |
| `unload_toolset` | Unload a toolset to prune its tools from `tools/list`. Use when switching tasks to keep context small. |
| `get_active_toolsets` | Return the currently loaded toolsets and how many tools each provides. |

### Observability

| Tool | Purpose |
|------|---------|
| `get_recent_calls` | Last N tool calls (newest first) — `call_id`, tool, toolset, duration, status (ok/error/not_found), `error_kind`. The LLM's debug log. Default limit 20, max 100. |
| `server_stats` | Uptime, total/error call counts, per-tool totals + errors, and the JSONL log path. |

### Runtime diagnostics

| Tool | Purpose |
|------|---------|
| `get_installation_info` | Report the serving build version and commit, executable path, verified install source, on-disk binary version, KiCad CLI version, redacted IPC endpoint, proven stale-process evidence, platform-specific restart guidance, and whether installed skills, agents, and hooks match this build's bundle. |

### Unix stdio maintenance

| Tool | Purpose |
|------|---------|
| `reload_server` | After explicit confirmation, open and validate the on-disk Konnect binary, preserve the original argv (including `--config`), flush the reply, stop accepting requests, release process bookkeeping, recheck the candidate identity at the final handoff, and replace the current standalone Unix stdio process image. Linux executes the open file directly. Same-version development rebuilds require `allow_same_version=true`; downgrades are refused. |

---

## Project

### `project` · 7 tools
**Purpose:** Create, open, save, rename, snapshot KiCAD projects, and launch the live schematic viewer.
**Source:** [`crates/konnect-core/src/tools/project.rs`](crates/konnect-core/src/tools/project.rs)

| Tool | Description |
|------|-------------|
| `create_project` | Create a new KiCAD project at the given path. Creates the directory, a blank `.kicad_pro`, empty `.kicad_sch`, and blank `.kicad_pcb`; refuses to replace any existing project file. |
| `open_project` | List PCB documents open in the running KiCad UI and optionally check a specific `.kicad_pro` or `.kicad_pcb` path over IPC; when KiCad does not answer, `ipc_failure` names why. |
| `save_project` | Requires KiCad running with the board open; there is no saved-file fallback. Save the PCB board currently open in KiCad. |
| `get_project_info` | Read project metadata from a `.kicad_pro` file. Returns name, schematic/PCB paths, last-modified time, project-file format version, and the generator versions recorded by the sibling design files. |
| `rename_project` | Rename the `.kicad_pro`/`.kicad_sch`/`.kicad_pcb`/`.kicad_prl` files and update schematic annotations, project metadata, and PCB footprint references to the renamed root schematic. Supports `dry_run`. |
| `snapshot_project` | Export the schematic and PCB to PDF as a timestamped snapshot/checkpoint. Useful before major edits. |
| `open_schematic_viewer` | Launch the live schematic viewer (SVG with auto-refresh on file change). Use after placing components so the user can see changes in real time. |

### `editor_navigation` · 5 tools
**Purpose:** Observe and semantically navigate exact KiCad editor, document, sheet, selection, and cross-probe context.
**Source:** [`crates/konnect-core/src/tools/editor_navigation.rs`](crates/konnect-core/src/tools/editor_navigation.rs)

| Tool | Description |
|------|-------------|
| `get_editor_state` | Observe the configured KiCad IPC endpoint's running version, addressable schematic/PCB editors, exact open document identities, capability availability, and explicit active-context limitations. |
| `get_editor_selection` | Read the selection from one exact editor, project, document, and hierarchical sheet instance with stable KIID/UUID identities and document-readback freshness checks. |
| `resolve_navigation_target` | Resolve an exact open project/document/sheet object by stable KIID, or by a human reference only when saved KiCad structure yields one unambiguous candidate. |
| `mutate_editor_selection` | Clear, add to, or remove from one exact editor selection after saved-object validation; report success only when a fresh typed selection readback proves the complete requested set transition. |
| `resolve_cross_probe_target` | Resolve an exact schematic-symbol/PCB-footprint destination in either direction from saved KiCad symbol-path linkage, while proving both explicit live document contexts and performing no activation or selection. |

---

## Schematic

### `sch_components` · 19 tools
**Purpose:** Add, edit, move, rotate, mirror, and delete schematic symbols.
**Source:** [`crates/konnect-core/src/tools/sch_components.rs`](crates/konnect-core/src/tools/sch_components.rs)

| Tool | Description |
|------|-------------|
| `add_schematic_component` | Add a symbol from a KiCAD library to the schematic. Snaps to the 1.27mm grid, copies the library Value and Footprint unless explicitly overridden, preserves every saved hierarchy instance, and reports committed-file readback. Refuses stale instance metadata before writing. |
| `delete_schematic_component` | Remove a component and all of its placed units by reference designator. |
| `edit_schematic_component` | Update shared fields and native `dnp`, `in_bom`, `on_board`, `exclude_from_sim`, and `in_pos_files` attributes on every placed unit. Omitted attributes stay unchanged. Use the native `dnp` boolean instead of a custom `DNP` property. Move or hide any field's text. `remove_fields` deletes and `rename_fields` (`{old: new}`) renames user fields on every placed unit, keeping value, position and visibility; mandatory fields (Reference, Value, Footprint, Datasheet, Description) are refused, and a rename onto an existing field or a field a KiCad 10 variant overrides is `plan_blocked`. Repeats are no-ops (`already_absent`, `already_renamed`); a value the file already holds writes nothing (`unchanged_fields`). A power symbol's `value` cannot change (it is the net name). `library_value` reports the embedded library default. Use `uuid` and `new_reference` to reassign one saved instance, with `instance_path` if the sheet is reused; that is `plan_blocked`, naming each sheet, while a project sheet cannot be read. |
| `get_schematic_component` | Get shared properties and every placed unit's position for a component. |
| `list_schematic_components` | List all symbol instances with positions, values, footprints, and properties. |
| `move_schematic_component` | Move the lowest-numbered unit to a new position and translate every other unit by the same delta. Does NOT adjust connected wires. Junction dots are re-judged, and a no-connect flag travels with the pin it protects. |
| `rotate_schematic_component` | Set the lowest-numbered unit's absolute rotation and rotate every other unit by the same delta. Does NOT adjust connected wires; junction dots are re-judged where the pins turned, and a no-connect flag travels with the pin it protects. |
| `mirror_schematic_component` | Set a placed symbol's absolute mirror (`x`, `y` or `none`, eeschema's vocabulary) on every unit or one `unit`, keeping rotation and position; field text reflects with the body. Repeating the call is a no-op (`already_mirrored`). Wires are NOT moved: a mirror that would change any pin's connections (pin off its wire or label, onto another net, nets swapped, wire end left dangling) is refused with `plan_blocked` unless `allow_connectivity_change`, which writes and lists the changes in `connectivity_changes`. Unresolvable library pin geometry is refused either way. No-connect flags travel with their pins; junction dots are re-judged. |
| `move_connected` | Move a symbol and stretch/shrink connected wire stubs to preserve connections. |
| `move_region` | Move what is in a bounding box by a given offset. `include: "symbols"` (default) moves only symbol units, power symbols too, and leaves wires. `include: "all"` moves everything in the box as one rigid block (wires, buses, labels, junctions, no-connects, sheets, rule areas, drawings) without snapping. It is refused with `plan_blocked`, nothing written, when a wire, bus, sheet or rule area crosses the edge, when a block item touches an item that stays, or when a rule area may gain or lose an item. |
| `annotate_schematic` | Number `?` designators the way eeschema's Tools → Annotate does (first free number in the project, saved page and hierarchy order, then X/Y). The units of one multi-unit part share one designator. Separate parts sharing a designator are reported as `unresolved` with a `partial` outcome, or renumbered with `resolve_duplicates`; a shared designator that could be a package is never renumbered. Annotates one saved file for the selected project and lists other files with unnumbered instances. When another sheet of the project cannot be read, a run that would assign a number is refused with `plan_blocked` naming each sheet; a dry run shows the same verdict in `plan_status` and `blocking_reasons`. Ambiguous unnumbered unit groups can include an exact recovery call. Konnect's own implementation; kicad-cli has no annotate command. |
| `get_schematic_pin_locations` | Get exact (X,Y) coordinates of every pin on every placed unit, accounting for rotation/mirroring, plus each pin's `orientation_degrees` and `length_mm`, and each unit's `mirror_x`/`mirror_y`. |
| `batch_get_schematic_pin_locations` | Get pin locations for multiple components in a single file read, with the same fields. |
| `add_component_annotation` | Add or update a custom property across every placed unit of a component. |
| `group_components` | Add or update a group property across every placed unit of multiple components. |
| `replace_component` | Replace every placed unit's `lib_id` while preserving and validating its unit number. |
| `update_symbols_from_library` | Re-embed placed symbols' definitions from their libraries, like KiCad's "Update Symbols from Library". Refuses a symbol whose pins moved or disappeared (wires attach at pin coordinates) unless `allow_pin_moves` is set. With `references`, refuses (naming them) when the shared definition would also change instances not listed, unless `include_shared` is set; `affected` lists every changed instance. |
| `reset_schematic_field_positions` | Move each symbol's Reference and Value text back to its library anchor, through the symbol's rotation — KiCad's "Reset field text positions". Repairs sheets whose fields sit at a uniform offset. |
| `get_schematic_view` | Render a sheet with kicad-cli and return the path to the SVG it wrote. There is no PNG — KiCad has no schematic rasteriser. The file lands in a temp directory; use `export_schematic_svg` to choose the location. |

### `sch_wiring` · 20 tools
**Purpose:** Wires, net labels, power symbols, junctions, no-connects, pin-to-pin connections (rename a placed label with `sch_batch`'s `rename_schematic_net_label`).
**Source:** [`crates/konnect-core/src/tools/sch_wiring.rs`](crates/konnect-core/src/tools/sch_wiring.rs)

| Tool | Description |
|------|-------------|
| `add_wire` | Add a wire segment (H or V) between two points. T-junctions are auto-detected and junction dots inserted. |
| `batch_add_wire` | Add multiple wire segments in a single file read/write cycle. |
| `delete_schematic_wire` | Delete a wire segment by UUID or by matching start/end coordinates, pruning the junction dots it leaves unjustified. |
| `batch_delete_schematic_wire` | Delete multiple wire segments in a single file read/write cycle, pruning the junction dots they leave unjustified. |
| `split_wire_at_point` | Split a wire at a given point, creating two segments and a junction. |
| `add_schematic_net_label` | Add a net label (`net_label`, `global_label`, or `hierarchical_label`). Global and hierarchical labels support `input` (default), `output`, `bidirectional`, `tri_state`, and `passive`. |
| `delete_schematic_net_label` | Delete a net label by net name and position. |
| `rotate_schematic_label` | Rotate a net label to a new angle and update its justify direction. |
| `move_labels_by_offset` | Move all labels matching a net name by a given X/Y offset. |
| `batch_rotate_labels` | Rotate multiple labels by net name in a single file read/write cycle. |
| `add_power_symbol` | Add a power symbol (VCC, GND, etc.) at a point (`x`, `y`, `rotation`) or on a named pin (`reference` + `pin_number`, `direction`). A point snaps to the 1.27mm grid like the other placers; on a pin the symbol's pin lands on the pin's endpoint, unsnapped, turned so the body extends away from the part (`direction` `auto`) or the named way (`right`, `left`, `up`, `down`), so a ground on an up-facing pin is drawn upside down. Reports the placed coordinates. Auto-numbers the internal `#PWR` reference to the lowest number free on the sheet. `power_net` must name a `power:<name>` symbol marked `(power)`, with a pin in its placed unit and body style. A symbol that would give a net a second name (label, power symbol, hidden power pin, sheet pin) or whose junction joins two nets is refused with `would_join_nets` unless `allow_join` is true, then listed in `joins`; a sheet with an unresolved symbol, or one the new definition would resolve, is `plan_blocked` unless `allow_join`. A `PWR_FLAG` names no net, so any join it makes is refused. The check reads this sheet only. The same rail of the same scope (local or global) already at the point, with a pin of the same type where the new pin lands, is a no-op (`already_present`); on a pin, the same rail already on the pin's net is a no-op (`already_connected`), and a join is any net but the pin's own. A point, pin, or pin-anchored origin outside KiCad's coordinate range after snapping is `invalid_argument`; a pin anchor reads the pin of the placed body style. Symbol and mid-wire junction land in one revision-checked write. Preserves every saved hierarchy instance and reports committed-file readback; refuses stale instance metadata before writing. |
| `add_no_connect` | Add a no-connect flag (X marker) to an unconnected pin endpoint. |
| `delete_no_connect` | Remove a no-connect flag at a given position. |
| `batch_delete_no_connect` | Delete multiple no-connect flags in a single file read/write cycle. |
| `batch_add_no_connect` | Add multiple no-connect flags in one write. Marking one MCU's unused pins is routinely 15–20 flags. |
| `add_junction` | Add a junction dot at a point where wires cross or T-intersect. |
| `batch_add_junction` | Add multiple junction dots in a single file read/write cycle. |
| `connect_to_net` | Connect a pin to a named net by adding a short wire stub + net label. Name the pin (reference + pin_number) or give its coordinates; the stub direction defaults to `auto`, pointing away from the symbol body. `stub_length: 0` places the label on the pin with no wire. |
| `connect_pins` | Connect two component pins by reference+pin number. Looks up pin coordinates and routes a wire. |
| `add_schematic_connection` | Connect two schematic points directly with a wire (auto H+V routing). Use `connect_pins` if you have references instead of coordinates. |

### `sch_bus` · 4 tools
**Purpose:** Buses, bus entries, and fanning a group of pins out onto a bus.
**Source:** [`crates/konnect-core/src/tools/sch_bus.rs`](crates/konnect-core/src/tools/sch_bus.rs)

| Tool | Description |
|---|---|
| `add_bus` | Add a bus segment. Geometrically a wire; KiCad treats it as a bus, carrying the members named by the bus label (`NAME[1..6]` or `{A B C}`). Wires join it only through a bus entry. |
| `batch_add_bus` | Add multiple bus segments in one file read/write cycle. |
| `add_bus_entry` | Add the 45° tick that connects a wire to a bus. Required — a wire and bus that merely touch are *not* connected. `x`/`y` are the wire-side end; `direction` picks which corner the tick runs to (`down_right` default, `down_left`, `up_right`, `up_left`). |
| `connect_pins_to_bus` | Fan a set of pins onto a bus: wire stub + bus entry + member label per pin. Bus membership is by name, so the label is part of the connection, not decoration. |

### `sch_analysis` · 15 tools
**Purpose:** Net connectivity, pin queries, trace paths, overlap/orphan detection.
**Source:** [`crates/konnect-core/src/tools/sch_analysis.rs`](crates/konnect-core/src/tools/sch_analysis.rs)

| Tool | Description |
|------|-------------|
| `list_schematic_wires` | List all wire segments with start/end coordinates and UUIDs. |
| `list_schematic_nets` | List distinct saved-sheet net aliases and generated names for unlabeled connections. |
| `list_schematic_labels` | List all label instances (net/global/hierarchical) with positions, names, and types. |
| `get_net_connections` | Get the component pins and labels for an exact net name on the requested schematic sheet. |
| `get_net_connectivity` | Get the wires, labels, and T-junction locations for an exact net name on the requested schematic sheet. |
| `get_pin_connections` | Get the net connected to a specific pin by tracing wires from the pin endpoint. |
| `get_pin_net_name` | Return just the net name for a specific pin on a component. |
| `get_component_nets` | Get all nets connected to every pin of a component. |
| `get_net_components` | Get all components (and their pins) connected to a named net. |
| `trace_from_point` | Trace connectivity from any (X,Y) point — returns the wires, labels, component pins and junction dots at that point, and the net it belongs to. Hierarchical sheet pins and no-connect flags are not reported, so an empty pins_here does not prove a wire dangles. |
| `find_orphan_items` | Find dangling wire ends, floating labels, and unconnected pins at KiCad schematic precision. Reports nearby orphan candidates in `near_misses`. |
| `find_shorted_nets` | Detect accidentally merged nets — distinct net names that KiCad nets together, through a wire path they share or through a name that joins their segments. |
| `find_single_pin_nets` | Find nets that reach at most one pin — often a missing counterpart, an orphan label, or a stub left by a deleted component. Component pins and hierarchical sheet pins count; a power symbol's own pin names the rail rather than consuming it and does not. Reports the pin and label counts, and every label kind that named the net. Read per sheet: a net a global, hierarchical or power label can carry off this one is flagged cross_sheet_unverified. |
| `get_connected_items` | Get all wires, labels, and components connected to a given component by tracing each of its pins. |
| `check_schematic_overlaps` | Find collisions among placed symbol bodies, pins, visible schematic text, and text over wires. |

### `sch_batch` · 15 tools
**Purpose:** Bulk add, edit, delete, move, and rename schematic elements in one call, including renaming a placed net label in place, adding a sheet's hierarchical labels, and putting many pins on one power rail.
**Source:** [`crates/konnect-core/src/tools/sch_batch.rs`](crates/konnect-core/src/tools/sch_batch.rs)

| Tool | Description |
|------|-------------|
| `batch_connect_to_net` | Connect many pins to a named net by adding labels at each endpoint, oriented away from the symbol body. `stub_length`, `direction` and `label_type` give `connect_to_net`'s stub and label for every pin in the call. A pin whose net already has another name or label scope is refused per item with `would_join_nets` unless `allow_join: true`. Single read → all edits → single write. |
| `batch_delete` | Delete multiple schematic items (wires, labels, junctions, components) by UUID or reference — single file write. |
| `bulk_move_schematic_components` | Move multiple components by a uniform dx/dy offset in a single atomic write. Junction dots are re-judged, and a no-connect flag travels with the pin it protects. |
| `batch_edit_schematic_components` | Update fields and native symbol attributes on multiple schematic components in one atomic write. Native attribute validation refuses malformed booleans before any write. Set `create_missing: true` to create missing custom fields on every placed unit; built-in fields remain update-only. Per-field `updated_units` and `created_units` report what happened. Per-item `remove_fields` and `rename_fields` follow `edit_schematic_component`'s rules and readback, and make the whole batch all-or-nothing (`field_edits` reports each). Changing a power symbol's Value is refused. |
| `batch_delete_schematic_components` | Delete multiple components by reference designator in a single atomic write. |
| `connect_passthrough` | Add a wire stub and matching net label at a point to route a signal through a region without drawing a full path. Direction defaults to `auto`. |
| `add_schematic_text` | Add a text annotation (non-net label) to the schematic at a given position. Aligns the text against that position with `justify`, per axis and defaulting to `left bottom` as KiCad does; an omitted axis is centred, and `center` centres both. Takes `bold`, `italic`, `thickness` and `color` for the font. |
| `get_schematic_layout` | Return component positions and transformed drawing/pin bounds (excluding free text), reporting unresolved geometry; optionally include wires and labels. |
| `validate_wire_connections` | Check all wire endpoints for floating ends not connected to a pin, label, or another wire. |
| `validate_component_connections` | Check that every non-passive pin has at least one wire or label connected. Reports unconnected pins. |
| `batch_place_components` | Place multiple symbols from KiCAD libraries in one write with committed-file readback. Copies each library Value and Footprint unless that entry explicitly overrides it, preserves every saved hierarchy instance, and preflights stale metadata before any placement. Pass explicit references -- there is no auto-numbering; an omitted reference becomes '?' like an eeschema-unannotated symbol, same as `add_schematic_component`. |
| `batch_connect_pins` | Connect multiple component pin pairs by reference and pin number, in a single file read/write cycle. |
| `rename_schematic_net_label` | Rename a placed local net label in place: only its text token changes, so uuid, position, rotation, effects and fields are kept byte-for-byte. Select by `uuid` or by current text `net` plus exact `x`/`y`; `scope: "net"` renames every local label of that name on the sheet in one write. Repeating the call is a no-op (`already_named`). A rename that would join two nets or split one (same-name labels of every kind and power symbols join on one sheet) is refused with `plan_blocked` naming the nets and pins, unless `allow_connectivity_change`, which writes and lists them in `connectivity_changes`; a rename that leaves the old name on the net is refused either way. Global and hierarchical labels, bus labels, bus members and text variables are refused. Reports `net_name_after`, `unlisted_symbols` (pins it cannot list) and ERC-style `warnings`. |
| `batch_add_hierarchical_labels` | Add a sheet interface in one write: many hierarchical labels, each with its own `name`, `shape` (`input` default, `output`, `bidirectional`, `tri_state`, `passive`) and anchor, either `x`/`y` (with `rotation`) or a pin (`reference`, `pin_number`, `direction`; the label sits on the pin endpoint pointing away from the body). All-or-nothing, unlike the per-item batch tools: one refused item refuses the call, every refused item is listed in `outcome.failures` (joins next to other refusals), and nothing is written. Repeating the call is a no-op (`already_present`). Two items with one name or on one point are refused, and so is a name that an existing hierarchical label already has elsewhere or with another shape or rotation, including after a hand move (a re-run with another `rotation` or `direction` is refused, not reported `already_present`). A label that joins nets is refused with `would_join_nets` unless `allow_join`, then listed in `joins`: a name a local or global label or power symbol gives another net (labelling an unnamed pin net `SIG` while a local `SIG` sits elsewhere joins them), or a net that would carry two names. Only the sheet file changes; run `import_sheet_pins` on the parent's sheet block next. `warnings` report dangling labels, case variants, global or power names, and a project's root sheet (KiCad ERC flags each). |
| `batch_add_power_symbol` | Put many pins (`pins`: `reference` + `pin_number` each) on one rail (`power_net`) in one write. Pins that face one way, end at one depth and are at most `max_gap` (default 10.16 mm) apart share one symbol on a bar: a stub of `stub_length` (default 2.54 mm) from each pin, and one wire across the stub ends. A bar that would touch another net, or run along any wire, is not drawn: each pin then gets its own symbol and `not_joined_reason` says what is in the way. Symbol bodies are not checked. A lone pin gets its symbol on its endpoint, unsnapped and turned away from the part, as `add_power_symbol` places it on a pin. Pins stacked on one point share a symbol, and so do pins that existing wiring already joins (on the middle pin of the row, with no new wire). All-or-nothing, unlike the per-item batch tools: one refused pin refuses the call, every refused pin is listed in `outcome.failures` with its own kind, and nothing is written. Pins already on the rail are skipped and listed in `already_connected`, so repeating the call is a no-op. Refused with `would_join_nets` unless `allow_join`, then listed in `joins`: a net with another name, and a junction that reaches a net no listed pin is on. Reads one sheet. |

### `sch_export` · 10 tools
**Purpose:** Export schematic to SVG/PDF/PNG/netlist, run ERC, and synchronize a live PCB.
**Source:** [`crates/konnect-core/src/tools/sch_export.rs`](crates/konnect-core/src/tools/sch_export.rs)

| Tool | Description |
|------|-------------|
| `export_schematic_svg` | Export a schematic as SVG at the requested root `.svg` path. Return all sheet paths in `files`. Implicit child file paths must be available. Supports monochrome rendering and colour themes. |
| `render_schematic_png` | Render a sheet to PNG: kicad-cli SVG rasterized in-process with deterministic stroke-font rendering. Returns the path and actual pixel dimensions; `inline` adds base64 content so the caller can inspect its own output. |
| `set_visual_baseline` | Capture the current render of a sheet as its visual baseline under the project's `.konnect/baselines/`, recording the source hash and renderer identity. |
| `compare_visual_baseline` | Re-render at the baseline's width and report pixel drift vs a 2% threshold, with the changed region's bounding box; "no baseline stored" is an explicit result, and a stale-renderer baseline is flagged, never silently trusted. |
| `export_schematic_pdf` | Export a schematic to PDF using kicad-cli, optionally monochrome or limited to the root sheet. |
| `generate_netlist` | Generate a KiCAD netlist file from the schematic using kicad-cli. |
| `export_netlist_summary` | Return an offline JSON netlist summary. The optional `scope: project` includes saved logical child sheets from a top-level schematic. |
| `run_erc` | Run the Electrical Rules Check via kicad-cli and return violations filtered by severity. A report that is not in kicad-cli's ERC shape is an error, never zero violations. |
| `fix_connectivity` | Scan for near-miss wire endpoints within `snap_tolerance` of a pin/label and snap them into place. Supports `dry_run`. |
| `update_pcb_from_schematic` | Requires KiCad running with the board open; there is no saved-file fallback. Plan or atomically apply saved schematic hierarchy changes to the live KiCad PCB. Defaults to a non-mutating dry run; apply requires its exact plan revision. Preserves placement, routing, board-only footprints, and footprint artwork. A symbol with no footprint assigned is reported under `unassigned_footprints` and the sync proceeds for every other component. A library footprint that cannot be placed, or a connected pad its footprint does not have, makes the dry run a conflict whose diagnostics name the footprint and every part that needs it. |

### `sch_hierarchy` · 17 tools
**Purpose:** Sheet files and hierarchical sheets: create a schematic file and set its page size and title block, add/edit/move/delete/duplicate a sheet, hierarchy and page-numbering queries, import/add/edit/delete sheet pins, pin/label sync validation.
**Source:** [`crates/konnect-core/src/tools/sch_hierarchy.rs`](crates/konnect-core/src/tools/sch_hierarchy.rs)

| Tool | Description |
|------|-------------|
| `create_schematic` | Create a new blank `.kicad_sch` schematic file, on A4 unless another paper size is given. Use `set_schematic_page` to change it later. |
| `set_schematic_page` | Set the sheet's paper size (A0–A5, A–E, US Letter/Legal/Ledger) and orientation. Returns the size in mm — content outside the frame still exports and still nets up, so a too-small page is a silent defect. |
| `add_hierarchical_sheet` | Insert a hierarchical sheet into a parent schematic, linking it to a child `.kicad_sch` file. Creates the child file if it doesn't exist, or links to an existing one (multi-instance reuse). Updates symbol and nested sheet instances and allocates pages above the highest recorded number across the project roots. |
| `edit_sheet` | Rename, resize, reposition, or repoint (`Sheetfile`) an existing sheet. Repointing reconciles paths in the old and new subtrees in one transaction. |
| `move_sheet` | Reposition a sheet on the parent canvas without touching any other field. |
| `delete_sheet` | Remove a sheet reference from the parent schematic. Prunes removed instance paths while preserving the child schematic file. |
| `duplicate_sheet` | Copy an existing sheet and its child file under a new name/file, offset from the source, with an independent internal UUID. |
| `get_sheet_hierarchy` | Recursively walk the sheet tree, returning nested JSON with each sheet's name/file/uuid/position/size/page/pins and its own children. |
| `renumber_sheet_pages` | Renumber child pages in depth-first order across all roots of the owning project, preserving top-level pages and the automatic allocation history. |
| `repair_sheet_instances` | Compare the selected schematic to its saved hierarchy and report proposed symbol and sheet instance fixes. Apply them with `apply=true`. |
| `import_sheet_pins` | Scan the child sheet's hierarchical_labels and auto-generate matching pins on the parent sheet block, skipping names that already have a pin — the primary way pins get created. Optional `side` (`right`, `left`, `top`, `bottom`, default `right`) picks the edge and sets each pin's rotation, which is what KiCad reads the edge from; a `right`/`left` stack runs down the edge, a `top`/`bottom` one across it. Pins stack after the pin that reaches furthest along that edge, so an existing gap is left alone rather than filled — one pin on the last slot therefore fills the edge, and the refusal says so rather than suggesting a resize. An occupied slot is never written over, including one held by a pin whose rotation names no edge or one the sheet shrank away from. The whole import is planned and validated before anything is written, and refused entire — nothing written — if it would run past a corner, because KiCad clamps such a pin back onto the box. |
| `add_sheet_pin` | Manually add a single pin to an existing sheet block. Optional `side` (`right`, `left`, `top`, `bottom`) selects the edge by writing the rotation KiCad reads it from, and makes the call validate `x`/`y` against that edge on both axes, corners included — an off-edge position is refused rather than written and then relocated by KiCad on load. Omitting `side` keeps the previous behavior: rotation `0` and no position check. `x`, `y`, and `side` in the response are read back off the saved pin. |
| `edit_sheet_pin` | Rename a pin, change its electrical type, reposition it along the sheet border, or move it to another edge with the optional `side` (`right`, `left`, `top`, `bottom`). `side` is judged against the position the pin ends up with, so `side` and `x`+`y` in one call are checked together. `changed_fields` names only what actually differs — restating the side a pin already has is an honest no-op that writes nothing — alongside `requested_fields` and the `pin` read back off the file. |
| `delete_sheet_pin` | Remove a single pin without touching the rest of the sheet. |
| `validate_sheet_pins` | Read-only. Walk the sheet tree and report unmatched hierarchical labels/pins and stored pin positions inconsistent with their rotation-selected edge or its span. Geometry findings identify the pin, stored position, expected edge and recovery action; no pins are repaired. |
| `get_schematic_title_block` | Read one sheet file's title block: `title`, `date`, `revision`, `company`, `comment1`…`comment9` (`""` when absent) and `title_block_present`, from the saved file. Each sheet file has its own block; a sub-sheet does not inherit the root's. A block holding anything KiCad's title block does not is refused with `plan_blocked`. |
| `set_schematic_title_block` | Set fields of one sheet file's title block. A string sets a field, `""` clears it, `null` or absent leaves it; unknown keys are refused. The block belongs to the file, so every instance of a reused sheet shows it and other files are untouched. Written in KiCad's own layout after `(paper …)` (an empty block is removed); every other byte is kept, and `kicad-cli sch upgrade --force` leaves the result unchanged. `date` is free text (non-`YYYY-MM-DD` adds a warning); newlines are allowed, other control characters refused. Repeating the call writes nothing (`changed: false`). Revision-checked write with readback. |

---

## PCB

### `pcb_board` · 18 tools
**Purpose:** Board outline, layers, physical stackup, zones and rule areas (add, list, delete), mounting holes, board text, SVG logo import, title block.
**Source:** [`crates/konnect-core/src/tools/pcb_board.rs`](crates/konnect-core/src/tools/pcb_board.rs)

| Tool | Description |
|------|-------------|
| `set_board_size` | Replace the outer Edge.Cuts outline with a rectangle of positive width and height. Closed line cutouts inside the old outline are kept; refuses untouched if a cutout would not fit or the outline has arcs or other non-line shapes. |
| `get_board_info` | Return metadata about the PCB: title, date, revision, company, `comment1`…`comment9`, paper size (with `paper_size_mm` dimensions on a custom User size), `layer_count`, `copper_layer_count`, and `net_count` (IPC, falls back to a file parse that counts from the tree, so KiCad 10 boards report real numbers instead of 0). |
| `get_board_extents` | Return the box enclosing the board's items, footprint text excluded. Reads the live board where it can (`board_source`); a saved-file answer names what it could not measure, and a live answer reports each refused class or the count of items returned without a bundled decoder. A successful empty listing needs no unavailable entry. |
| `get_layer_list` | Return the board's enabled layers: `name`, `display_name` and a `copper` flag, plus the file-backed `id`, `type` and optional `user_name`. IPC-first, so an unsaved stackup change in a live KiCad is visible; `board_source` (`auto`/`live`/`saved`) selects the board state and `sources` names where each part of the answer came from. |
| `get_board_stackup` | Requires KiCad running with the board open; there is no saved-file fallback. Read the physical stackup of the board KiCad holds open: each layer's type, thickness and material, dielectric εr and loss tangent, the copper finish, impedance control, edge settings, and the board thickness KiCad computes from the stack. `findings` lists unspecified fabrication values and, given `expected`, every value that differs from it. Read-only; values are changed in Board Setup. |
| `add_layer` | Add a new inner copper or technical layer to the board stack, numbered with KiCad's own ordinal for that name in the file's numbering scheme. Inner copper is added as the next pair (`In1.Cu` or `In2.Cu` on a 2-layer board adds both) in front of `B.Cu`, so the copper count stays even; `layer_type` applies to the named layer and its partner is `signal`; the answer lists every entry in `added_layers` with the new `copper_layer_count`. Refuses a layer already on the board, a non-canonical layer name (KiCad refuses to open a board containing one), a `layer_type` that does not fit the layer, and a mask, paste or silkscreen layer on a board that defines a stackup (change it in KiCad's Board Setup). On a board that defines a stackup, inner copper needs `stackup`: `dielectrics`, the three dielectrics from the last copper layer above `B.Cu` down to `B.Cu` (`type`, `thickness_mm`, `material`, `epsilon_r`, `loss_tangent`, one ply each), and `copper_thickness_mm` for the two new layers. Nothing has a default. The layer table, the stackup and the board thickness are written in one edit, and `board_thickness_mm` gives the `old` and `new` value. The old dielectric in that gap is replaced, and `replaced_dielectric` holds its text with any color or sub-layers; the other dielectrics stay, so going from 4 to 6 layers at the same thickness also needs Board Setup. |
| `set_active_layer` | Return `unsupported_capability` without writing: active layer is editor-session state and the bundled stable KiCad IPC protocol exposes no supported mutation/readback. |
| `add_board_outline` | Add a rectangular Edge.Cuts outline with sharp or circular rounded corners, identically over IPC and file fallback. Appends — clear the old edges with `delete_graphics` first. |
| `add_board_outline_path` | Add an outline of any shape on a board that has none: one closed contour of straight edges and arcs on Edge.Cuts, given as `points` (`{x, y, arc_through?}`; `arc_through` makes the edge to the next corner an arc through that point). Refuses a contour that crosses or comes within 0.01 mm of itself, an arc KiCad cannot plot, and a board whose Edge.Cuts already holds any shape. Live KiCad first, as one undo step with a readback; edits the saved file only when no live KiCad holds the board. Repeating a call adds nothing (`already_present`). Returns the `uuids`. Draws no cutouts. |
| `delete_graphics` | Delete board graphics (lines, rects, arcs, circles, polys, curves, text, textboxes, dimensions) matching a UUID/layer/type filter; `dry_run` lists them instead. |
| `add_mounting_hole` | Add an NPTH mounting hole footprint at the specified position, under the MountingHole library name stock KiCad 10 ships for that drill; a drill with no shipped footprint is refused. |
| `add_board_text` | Add a silkscreen or fabrication text string to the board. |
| `add_zone` | Add a copper fill zone polygon on a specified layer and net, with optional `name`, `priority` and `pad_connection` (`solid`/`thermal`/`none`). Tries KiCad IPC first — a live board gets the zone through the API and a refill, so it appears immediately and is undoable — and falls back to an S-expression file insert only when no live KiCad answers, reporting `source` and a `warning` when it does. Refuses a net the board does not declare rather than binding copper to net 0, and refuses outright if KiCad answers but rejects the request. |
| `add_rule_area` | Add a rule area (keepout): a polygon on one or more copper layers in which KiCad's DRC forbids the kinds in `disallow` (`tracks`, `vias`, `pads`, `copper_pour`, `footprints`). Live KiCad first, as one undo step with a readback; edits the saved file only when no live KiCad holds the board. Repeating a call adds nothing (`already_present`). Pours are not refilled: `refill_needed` says when `refill_zones` must follow. Konnect's Freerouting export refuses a board with any zone or rule area. |
| `list_zones` | List the board's own zones and rule areas: UUID, `kind` (`copper`/`rule_area`/`graphical`), name, net, layers, `disallowed` (what a rule area forbids), priority, lock, `outline_points_bbox` and the `revision` that `delete_zone` needs. `delete_blocked` is the reason a zone cannot be deleted as it is, or null. Teardrops are only counted (`teardrop_count`). `board_source` (`auto`/`live`/`saved`) selects the board state. |
| `delete_zone` | Delete one zone or rule area by `uuid` and `expected_zone_revision` from `list_zones`. Refuses without changing anything when the zone changed since, is locked (itself or through its group), is a teardrop, or shares its UUID. Live KiCad first, as one undo step with a readback; edits the saved file, including group membership, only when no live KiCad holds the board. Other zones are not refilled: refill and run DRC afterwards. |
| `import_svg_logo` | Import an SVG file as filled silkscreen/copper artwork (curves flattened to polygons). |
| `set_board_title_block` | Set fields of the board's title block in the `.kicad_pcb` file (`title`, `date`, `revision`, `company`, `comment1`…`comment9`): a string sets, `""` clears, `null` or absent leaves. File mode only: refused without writing while KiCad holds the board open, a KiCad lock is present, or the board was seen live this session and is now unreachable. Written in KiCad's own layout after `(paper …)`; every other byte is kept and `kicad-cli pcb upgrade --force` leaves it unchanged. Repeating the call writes nothing (`changed: false`). Read back with `get_board_info`. |

### `pcb_components` · 20 tools
**Purpose:** Place, refresh, move, rotate, flip, align, duplicate and repair PCB footprints; inspect pads; inspect and edit a placed footprint's graphics and 3D models.
**Source:** [`crates/konnect-core/src/tools/pcb_components.rs`](crates/konnect-core/src/tools/pcb_components.rs)

| Tool | Description |
|------|-------------|
| `place_component` | Place a footprint through live KiCAD IPC when reachable, or use a revision-aware file fallback when no KiCAD process can hold the board open. The fallback preserves complete footprint content and rejects duplicate references. An optional `value` sets the Value. Without it the Value of the schematic symbol with the same reference is used (read from the board's sibling `.kicad_sch` through a `kicad-cli` netlist export, child sheets and symbols with no Footprint included), and the footprint's library name only when there is none; `value_source` (`argument`, `schematic` or `library`) says which, and `value_warning` says why the library name was kept. |
| `move_component` | Move a placed footprint through live KiCAD IPC when reachable, or use a revision-aware closed-board file fallback. |
| `rotate_component` | Set a placed footprint's absolute rotation through live KiCAD IPC when reachable, or use a revision-aware closed-board file fallback that updates child angles. |
| `set_component_placements` | Set X/Y positions and absolute rotations for multiple existing footprints atomically, using one live KiCAD update and one undo step or one revision-aware closed-board write. |
| `flip_component` | Set a placed footprint to F.Cu or B.Cu. On a board open in KiCad 10.0.6+, uses KiCad's native FlipItems IPC command, including the 3D-model transform. Falls back to a revision-aware file edit only when no live KiCad holds the board; an older reachable KiCad returns `unsupported_capability`. The file path refuses unsupported 3D-model geometry. |
| `delete_component` | Requires KiCad running with the board open; there is no saved-file fallback. Remove a footprint from the board. |
| `edit_component` | Set the Value of a placed footprint, lock or unlock it with `locked`, or set the net of a pad with `pad` and `net` (one of the three per call), through live KiCAD IPC when the board is open, or edit only that part of the closed board file with revision checks. A repeated call reports `changed: false` without writing. The placement planners hold a locked footprint and `edit_footprint_fields` refuses it; the move, rotate, flip, placement and delete tools do not check the lock. A net edit covers every copper pad with that number, refuses a locked footprint, and refuses a net that the board does not have unless `create_net` is true; it does not edit the copper on the pad. Value and net edits are board-only: Update PCB from Schematic restores them from the schematic. For Reference, Datasheet, Description or a user field, use `edit_footprint_fields` with `text`. |
| `repair_corrupted_footprints` | Requires KiCad running with the board open; there is no saved-file fallback. Dry-run and atomically repair the exact legacy corruption from issue #244: anonymous layerless pads that replaced footprint drawing shapes. Restores the affected shapes from the registered library while preserving live placement, identity, pad nets and non-shape children; apply requires the dry-run revision and is one KiCAD undo commit. A library pad clause the typed rebuild cannot carry (fabrication property, zone connection) skips that footprint with `library_pad_parse_failed` naming the clause. The pad gets the library's solder margins, so a margin set by hand on it is replaced. A reference that two parts share is skipped as `ambiguous_reference`. A margin on the library footprint itself is neither restored nor reported. |
| `find_component` | Find a footprint by reference designator and return its value, footprint, position, rotation, layer and lock. Reads the live board, or the saved file when no live KiCad holds it (`board_source`; `source` says which). |
| `update_footprints_from_library` | Requires KiCad running with the board open; there is no saved-file fallback. Plan or atomically apply KiCad's Update Footprints from Library operation to placed footprints on the live board. Defaults to a non-mutating dry run; apply requires its exact plan revision. Preserves placed-instance state and pad nets while refreshing supported library-owned content. Optional `reset_text: true` restores library Reference/Value presentation. |
| `list_board_footprint_graphics` | Requires KiCad running with the board open; there is no saved-file fallback. List the graphic items inside a footprint placed on the board — silkscreen, fabrication, and courtyard artwork — with the UUID needed to edit one. Reports `editable`, plus `outlines` and `holes` for polygons. |
| `edit_board_footprint_graphic` | Requires KiCad running with the board open; there is no saved-file fallback. Replace the vertices of a single-outline polygon inside a placed footprint, selected by UUID, without re-placing the part. Anything with multiple outlines or holes is refused by name rather than flattened. |
| `set_placed_footprint_models` | Requires KiCad running with the board open; there is no saved-file fallback. Inspect, append, replace, or remove one exact indexed 3D-model entry on a placed footprint through live KiCad IPC. Mutations require the latest inspection revision, update the complete parent footprint in one undo step, preserve unrelated entries, and return fresh readback. |
| `get_component_pads` | Return live board-space pad positions, layers, and net assignments when KiCAD IPC is reachable; fall back to the saved board only when IPC is unreachable. A pad whose saved net node is present but unreadable reports `null` rather than an empty string; a saved pad with an unknown type or shape, a missing size or layer set, or a malformed pad clause is refused naming it. |
| `get_pad_position` | Return the live board-space position, layers, and net assignment of a specific pad number. |
| `get_component_list` | List all footprints on the board with values, footprints, positions, rotations, layers and locks. Reads the live board, or the saved file when no live KiCad holds it (`board_source`; `source` says which). |
| `place_component_array` | Requires KiCad running with the board open; there is no saved-file fallback. Place multiple copies of a footprint in a grid or line array. |
| `align_components` | Requires KiCad running with the board open; there is no saved-file fallback. Align multiple footprints along a common X or Y axis. |
| `duplicate_component` | Requires KiCad running with the board open; there is no saved-file fallback. Duplicate an existing footprint at a new position. |
| `get_board_2d_view` | Render the board with kicad-cli and return a base64 PNG. This is the 3-D render viewed from the top, not a layer plot, and takes no layer selection — use `export_svg` for layer-aware output. |

### `pcb_routing` · 18 tools
**Purpose:** Traces, vias, copper pours, net classes, differential pairs, and strict Specctra SES import.
**Source:** [`crates/konnect-core/src/tools/pcb_routing.rs`](crates/konnect-core/src/tools/pcb_routing.rs)

| Tool | Description |
|------|-------------|
| `add_net` | Idempotently add a net to a pre-KiCad-10 board's top-level net table (S-expression insert, no IPC required). Existing names return their observed ID without writing. KiCad 10 has no top-level net table, so this fails closed there and points at `route_trace` / `add_via` / `add_copper_pour`, which create a net by naming it on copper. |
| `route_trace` | Requires KiCad running with the board open; there is no saved-file fallback. Route a trace segment between two points on a copper layer. |
| `route_pad_to_pad` | Requires KiCad running with the board open; there is no saved-file fallback. Route a direct trace between two pads of named components (L-bend routing). |
| `add_via` | Requires KiCad running with the board open; there is no saved-file fallback. Add a through-hole via at a position and assign it to a net. |
| `plan_specctra_ses_import` | Requires KiCad running with the board open; there is no saved-file fallback. Strictly validate a Freerouting SES against its revision-bound manifest and the exact live board, returning every planned route item and the preserved locked-track/via inventory without mutation. |
| `apply_specctra_ses` | Requires KiCad running with the board open; there is no saved-file fallback. Preserve the manifest-bound locked straight tracks and through vias, apply a validated SES through KiCad IPC as one undo transaction, verify post-commit IPC read-back, create a separate candidate board, and report direct KiCad DRC evidence (including whether it is clean). |
| `add_copper_pour` | Alias of `add_zone`, kept for compatibility: same arguments, same defaults, same IPC-first behaviour. (Its `min_width` default was 0.25 and is now 0.2, matching `add_zone` and KiCad.) |
| `delete_trace` | Requires KiCad running with the board open; there is no saved-file fallback. Delete one observed trace segment by UUID. Refuses non-trace or stale UUIDs before deletion, targets the requested board, and reports the observed preimage only after readback proves the segment is absent. |
| `query_traces` | List straight trace segments on the board, optionally filtered by net and/or layer. Reads the live board, or the saved file when no live KiCad holds it (`board_source`; `source` says which). |
| `get_nets_list` | Return every net on the PCB, excluding the unconnected pseudo-net. Reads the live board, or the saved file when no live KiCad holds it (`board_source`; `source` says which); a KiCad 10 file has no net numbers, so `netcode` is null there. |
| `modify_trace` | Requires KiCad running with the board open; there is no saved-file fallback. Modify a trace segment by deleting and re-adding it with new parameters. |
| `list_tracks_and_vias` | List the board's segments, arcs and vias with UUID, net, geometry and lock, filtered by net, layer or type. `edit_blocked` says why an item cannot be edited, and `routing_revision` is what `edit_tracks_and_vias` needs. Reads the live board, or the saved file when no live KiCad holds it (`board_source`; `source` says which). |
| `edit_tracks_and_vias` | Add straight tracks and through vias, delete tracks, arcs and vias, and move them to another net: up to 2000 items in one transaction, all of it or none. Needs `expected_routing_revision`. Refuses locked items, members of a tuning pattern, and nets that the board does not have. On a board open in KiCad 10.0.8 or newer it is one undo step and is read back; if KiCad moves copper back to the net of a connected pad, the edit is reversed and refused. Edits the saved file only when no live KiCad holds the board. Does not check clearance. |
| `create_netclass` | Create or update a netclass in the sibling `.kicad_pro`, including differential pair width and gaps. Updates change only the settings named. |
| `delete_netclass` | Delete a non-Default class and remove its saved memberships from the sibling `.kicad_pro`. Surviving memberships and priorities are preserved. Nets with no surviving match fall back to Default. |
| `get_netclasses` | Read every netclass with its settings, its `netclass_patterns` and the board nets those patterns match. Mixed-source: definitions and patterns come from the `.kicad_pro`, the board nets from a live KiCad where one holds the board and from the saved board file otherwise (`board_source` selects that), and `sources` names each. KiCad need not be running. Reports `Default` (marked) and any pattern naming a class that does not exist. |
| `assign_net_to_class` | Assign a net to an existing netclass via a `netclass_patterns` entry in the `.kicad_pro`; reassigning moves the entry. |
| `route_differential_pair` | Requires KiCad running with the board open; there is no saved-file fallback. Route a differential pair (two parallel traces with a specified gap). |

### `placement` · 6 tools
**Purpose:** Placement quality and automation — score, plan decoupling rows, plan BGA fanouts (every plan reports its own before/after score); move, rotate, resize or hide a placed footprint's Reference/Value text.
**Source:** [`crates/konnect-core/src/tools/placement.rs`](crates/konnect-core/src/tools/placement.rs), [`crates/konnect-core/src/tools/footprint_fields.rs`](crates/konnect-core/src/tools/footprint_fields.rs)

| Tool | Description |
|------|-------------|
| `score_placement` | Score the placement 0-100 with named deductions (courtyard overlaps, off-board parts, connector edge distance, decoupling distance). Hard failures decide the verdict regardless of the numeric score; a missing outline blocks a pass rather than passing silently. Off-board and connector-edge checks only count against a provably axis-aligned rectangular outline; any other Edge.Cuts shape (concave, notched, rounded, rotated, multi-boundary) skips them and gets the `outline_unproven` verdict instead of a pass, reported in `outline_shape` (`rectangular` / `unproven` / `missing`) and `outline_unproven`. A decoupling deduction requires the capacitor and IC to share a non-ground net with bounded fanout; `decoupling_associations` reports the qualifying evidence and `unproven_decoupling_caps` explains capacitors that cannot be associated conservatively. A cap sitting on a connector's own pins for cable filtering is judged against that connector instead of the nearest IC, and every such waiver is listed in `interface_filter_caps` — evidence that the check ran and was answered, not a separate score. |
| `place_decoupling_caps` | Plan (dry-run default) or apply a row of decoupling caps beside an IC, from `capacitor_references` the caller supplies — never discovered by shared nets, since GND alone pairs a cap with nearly every IC on the board. Reports a blocked plan status naming why it can't apply (a target outside the board outline, or no score improvement) before anything is written. |
| `plan_bga_fanout` | Plan a BGA fanout with the pitch detected from the pad grid: dogbone or inline vias for inner pads, stub traces, conservative via sizes. Apply executes the whole plan as one KiCad undo commit over live IPC. |
| `auto_place_from_schematic` | **Deprecated:** diagnostic planning only. It can return a deterministic net-clustered starting plan and before/after scores, but autonomous whole-board mutation is retired. `dry_run: false` returns structured `plan_blocked` without writing; apply bounded, explicit `move_component` operations instead. |
| `refine_placement_force_directed` | **Deprecated:** diagnostic deterministic spring embedder, not a recommended bulk-placement workflow. Dry-run reports applicability and displacement; non-converged, non-improving (including score ties), hard-fail, off-board, unbounded, or over-limit plans cannot apply. A board outline that is not provably rectangular is refused with `plan_blocked` before any plan is made. Use explicit moves for justified score-neutral changes. |
| `edit_footprint_fields` | Set the text of placed footprints' fields (Reference, Value, Datasheet, Description, or an existing user field by name) with `text`, or move, rotate, resize, hide or re-layer that text without moving the footprints, e.g. to clear `silk_overlap` / `silk_over_copper` / `silk_edge_clearance` DRC warnings. Batch. A `text` with control characters, a Reference that is empty, `REF**` or padded with whitespace, or a Reference that another footprint would also carry once the whole batch is applied (`reference_conflict`; a swap is fine) is refused. Each edit names its footprint by its Reference before the batch, so in a chain A to B, B to C the second entry names B. Reference and Value text edits are board-only (`board_only_warning`): Update PCB from Schematic is expected to restore the schematic's text; not verified. Live in KiCad: one undo step, results from a fresh read after the commit (`source: ipc`), and a readback that differs is `ipc_outcome_unknown` with `board_state: committed`; user fields need KiCad 10.0.8+. Board not held by KiCad and no editor lock: one atomic, verified rewrite of the saved file (`source: file`, `fallback_reason`, no KiCad undo); a lock or a board seen live earlier is `unsafe_file_fallback`. Absolute board coordinates or `dx`/`dy`; `layer` is limited to the silk or fab layer of the footprint's side. Locked footprints, a missing or duplicated field and, live, footprints with a component class or units block (which KiCad's API would drop) are refused as `plan_blocked` without any change. `dry_run` previews. |

---

### `pcb_export` · 14 tools
**Purpose:** Gerber, PDF, SVG, 3D model, BOM, revision-bound Specctra DSN, pick-and-place, DRC, DXF/GenCAD/IPC-2581/ODB++.
**Source:** [`crates/konnect-core/src/tools/pcb_export.rs`](crates/konnect-core/src/tools/pcb_export.rs)

| Tool | Description |
|------|-------------|
| `export_gerber` | Export Gerber production files for all copper/mask layers using kicad-cli. |
| `export_pdf` | Export PCB layers to one PDF, optionally in black and white. Accepts canonical layer names and saved-board aliases. Omitted or empty `layers` selects F.Cu, F.Paste, F.SilkS, F.Mask, and Edge.Cuts. The response includes `layers_used`. |
| `export_svg` | Export PCB layers to one SVG, optionally in black and white. Uses the same front-view defaults as `export_pdf` and returns `layers_used`. |
| `export_3d` | Export the PCB as a 3D model using kicad-cli, with explicit control over unspecified footprint models. |
| `export_bom` | Generate KiCad 10's CSV Bill of Materials from schematic fields. |
| `export_netlist` | Export IPC-D-356 (`ipc` or `ipcd356`) from a saved PCB, or a KiCad netlist (`kicad`, default) from the explicit schematic or same-stem schematic sibling. The response identifies the file read in `source`. |
| `export_specctra_dsn` | Requires KiCad running with the board open; there is no saved-file fallback. Export a deterministic, revision-bound Specctra DSN plus reverse manifest from a supported live KiCad board. The Rust exporter is the default. On KiCad 10, explicitly set `native_bridge_mode` to `prefer` or `require` for the optional authenticated ActionPlugin native exporter. Preserves locked straight tracks and through vias as fixed wiring; refuses unlocked routing, arcs, unsupported geometry, or incomplete rules. |
| `export_position_file` | Generate a component placement (pick-and-place) position file for SMT assembly. |
| `export_dxf` | Export the PCB to DXF, one file per requested layer, using kicad-cli. `layers` is required — there is no all-layers default. For mechanical CAD interchange. |
| `export_gencad` | Export the PCB in GenCAD format using kicad-cli. |
| `export_ipc2581` | Export the PCB in IPC-2581 format using kicad-cli — a unified fab/assembly/test data format. |
| `export_odb` | Export the PCB in ODB++ format using kicad-cli — a unified fabrication data format. |
| `refill_zones` | Requires KiCad running with the board open; there is no saved-file fallback. Refill every copper pour zone; KiCad refills the complete board. Per-zone selection is not available. |
| `get_drc_violations` | Run the Design Rule Check and return a list of violations. Each violation item names what owns it — `owner.kind` `board` or `footprint` (with the reference), plus `item_kind`, `layer`, and `ownership_status` — resolved by exact UUID against the board that was checked. |

---

## Library

### `library` · 18 tools
**Purpose:** Search, register, and author symbol and footprint libraries — create symbols and footprints, edit symbol properties and pins, pads, graphics, metadata and 3D models.
**Source:** [`crates/konnect-core/src/tools/library.rs`](crates/konnect-core/src/tools/library.rs)

| Tool | Description |
|------|-------------|
| `create_footprint` | Create a new footprint (`.kicad_mod`) file from a pad layout description. Holes may be round or oval, with an optional copper offset. The courtyard goes on the side of the pad copper (`courtyard_layers` in the response); `silkscreen: "none"` leaves `F.SilkS` empty. `texts` adds user text, `keepouts` adds rule areas that KiCad's DRC enforces wherever the part is placed. |
| `edit_footprint_pad` | Atomically edit or renumber matching pads, including valid circle/rect/oval/roundrect shape transitions, independent dimensions, the hole (round or oval, with an optional copper offset; a bare number sets a round hole's diameter and is refused on an oval one), and the pad's zone connection override. Edits only the pad's own tokens, so other bytes stay as KiCad wrote them. |
| `set_footprint_graphics` | Atomically append, replace, or delete line, arc, rectangle, circle, and polygon primitives on one footprint layer, and append or replace its user text. A replacement swaps only the kinds it lists. Replacement/deletion preserves unrelated source and rejects graphics referenced by a group. |
| `set_footprint_metadata` | Atomically replace a footprint description, tags, or supported attributes while preserving unrelated source. Empty tags or attributes remove their block. |
| `set_footprint_models` | Atomically append, replace, or delete one or more top-level 3D model blocks with optional offset, scale, and rotation transforms. |
| `register_footprint_library` | Register an existing `.pretty` directory (absolute path) in the KiCAD global or project library table; `project` is the `.kicad_pro` or its directory. Reports `inserted`/`unchanged`/`updated`; a nickname bound to another URI fails with `state: "conflict"` and the table's `uri`. Set `replace_existing` to update a stale URI in place while preserving entry metadata. |
| `list_footprint_libraries` | List all registered footprint libraries (global and/or project). |
| `create_symbol` | Create a new KiCAD schematic symbol and append it to a `.kicad_sym` library, with its footprint, description, keywords, footprint filters, user fields and hidden pins. |
| `edit_library_symbol` | Set, remove or rename the footprint, datasheet, description, keywords, footprint filters and user fields of one symbol in a `.kicad_sym` library, and edit its pins (`pins`: number, name, type, style, position, length, `hide`). One call is written whole or refused whole, and a repeat writes nothing. On a symbol that `extends` another, removing or renaming a field it only inherits is refused (`not_own_field`); `inherited_fields` lists what now shows the parent's value, and `derived_symbols` who kept their own copy of an edited parent's property. Pins of such a symbol are edited on its parent (`not_own_pins`). A pin number already drawn with the pin is refused unless the symbol allows duplicates as jumpers. `moved_pins` lists pins for which `update_symbols_from_library` will need `allow_pin_moves`. Placed parts do not change. |
| `delete_symbol` | Delete a symbol definition from a `.kicad_sym` library. |
| `list_symbols_in_library` | List all symbol names defined in a `.kicad_sym` library file. |
| `register_symbol_library` | Register an existing `.kicad_sym` file (absolute path) in the KiCAD global or project symbol table; `project` is the `.kicad_pro` or its directory. Reports `inserted`/`unchanged`/`updated`; a nickname bound to another URI fails with `state: "conflict"` and the table's `uri`. Set `replace_existing` to update a stale URI in place while preserving entry metadata. |
| `list_symbol_libraries` | List all registered symbol libraries (global and/or project). |
| `search_symbols` | Search combined and split symbol libraries by name or `ki_keywords`. |
| `list_library_footprints` | List all footprints in a specific registered library (`.pretty` directory). |
| `get_footprint_info` | Return detailed information about a footprint. Set `include_graphics` (and optionally `graphics_layer`) to inspect supported top-level primitives and user text, geometry, stroke, fill, and item IDs. With `include_pads`, a pad with an unknown type or shape, a missing size or layer set, or a malformed pad clause is refused naming it; an absent `roundrect_rratio` or `chamfer_ratio` reports `null`. |
| `search_footprints` | Search registered footprint libraries by name or `tags`. |
| `get_symbol_info` | Return detailed information about a schematic symbol: pins, properties, description. |

---

## Integration

### `integration` · 9 tools
**Purpose:** JLCPCB parts database, local Freerouting MCP routing, datasheet URLs.
**Source:** [`crates/konnect-core/src/tools/integration.rs`](crates/konnect-core/src/tools/integration.rs)

| Tool | Description |
|------|-------------|
| `download_jlcpcb_database` | Download or update the local JLCPCB parts database cache (SQLite). |
| `search_jlcpcb_parts` | Search every query word across the catalog. Electrical values match whole normalized tokens (for example, `4k7` matches `4.7kΩ`), while other words and the category filter use literal substring matching. The response lists categories for the returned page. Price, stock and text fields can be `null` when unavailable. |
| `get_jlcpcb_part` | Retrieve part details by LCSC number. Price, stock and text fields can be `null` when unavailable. Catalogs built before the nullable stock schema report ambiguous zero stock as `null`. Refresh the catalog to recover known zero stock counts. |
| `suggest_jlcpcb_alternatives` | Suggest JLCPCB-stocked parts with the same value in the package a KiCad footprint maps to. Excludes parts below a stock floor and ranks Basic, then Preferred, then Extended parts, then known price and stock; the response states the LCSC package names matched, the ranking and what was excluded. |
| `get_jlcpcb_database_stats` | Statistics about the local JLCPCB cache: part count, last updated, file size. |
| `enrich_datasheets` | Fetch and cache datasheet URLs for all components in a schematic (LCSC API). |
| `get_datasheet_url` | Retrieve the datasheet URL for a component by MPN or LCSC ID — from the local JLCPCB catalog first, falling back to the LCSC API. |
| `check_freerouting` | Locate a Freerouting installation, including KiCad PCM plugin directories, then report `engine_found`, `native_mcp_available`, and `bridge_available` as separate observed facts. |
| `route_specctra_dsn` | Route a DSN through the discovered local Freerouting JAR's native headless MCP server and create a new SES without cloud upload or replacement. The owned unauthenticated service is loopback-only; its child is reaped on every exit path. |

Migration from the former `autoroute` tool: use `export_specctra_dsn`,
`route_specctra_dsn`, then `plan_specctra_ses_import` / `apply_specctra_ses`.
Konnect delegates routing to Freerouting's native MCP server instead of duplicating
the router or relying on the KiCad ActionPlugin workflow.

---

## Verification

### `verification` · 10 tools
**Purpose:** DRC, design rules, layer constraints, clearance checks, KiCAD UI control. ERC lives in `sch_export` (`run_erc`), not here.
**Source:** [`crates/konnect-core/src/tools/verification.rs`](crates/konnect-core/src/tools/verification.rs)

| Tool | Description |
|------|-------------|
| `run_drc` | Run KiCad's complete configured DRC ruleset — schematic parity included when the board's project has a root schematic to compare against, reported as unchecked (`null`, with a diagnostic quoting KiCad) when KiCad says it could not fetch one — and return structured violation results. Each violation item names what owns it — `owner.kind` `board` or `footprint` (with the reference), plus `item_kind`, `layer`, and `ownership_status` — so an `Edge.Cuts` hit on a footprint's own cutout is distinguishable from one on the board outline. |
| `set_design_rules` | Validate and set board-wide fabrication minima in the sibling `.kicad_pro`, including edge, annular, hole and silkscreen constraints. See [KiCad design rules](docs/KICAD_DESIGN_RULES.md). |
| `get_design_rules` | Return the current design rule constraints from the sibling `.kicad_pro` project file. |
| `set_predefined_sizes` | Write the PCB editor Pre-defined Sizes list (track widths and via pad/drill pairs) into the sibling `.kicad_pro`. These fill the Track/Via dropdowns; they are not DRC limits. |
| `get_predefined_sizes` | Return the Pre-defined Sizes list from the sibling `.kicad_pro`, including the 0 / 0,0 netclass sentinel. |
| `check_kicad_ui` | Check whether the KiCad GUI is running and whether IPC responds within the requested bounded timeout; when it does not, `ipc_failure` names why. |
| `launch_kicad_ui` | Launch the KiCAD GUI application and optionally open a project file. |
| `copy_routing_pattern` | Copy a routing pattern (traces and vias) from one region of the board to another. |
| `set_layer_constraints` | Set per-layer design constraints (min trace width, clearance) as named rules in the sibling `.kicad_dru` custom-rules file. |
| `check_clearance` | Measure footprint spacing from the live KiCad board when open, otherwise the saved file. `mode: "anchor"` (default) preserves placement-origin distance and its deprecated `distance_mm` alias. `mode: "courtyard"` measures transformed authored-courtyard bbox edge distance, reports overlap, and refuses absent/unreadable courtyards or opposite-side comparisons. Neither mode measures copper clearance; use `run_drc` for that. |

---

## Configuration

### `config` · 7 tools
**Purpose:** User preferences, project rules, design rules, fab constraints. **Call `load_user_config` at session start.**
**Source:** [`crates/konnect-core/src/tools/config.rs`](crates/konnect-core/src/tools/config.rs)

| Tool | Description |
|------|-------------|
| `load_user_config` | Load the user's global Konnect preferences (manufacturers, fab constraints, default passives, design rules). Call at session start. `source` says file or defaults; a file that exists but cannot be parsed or read is refused (`invalid_configuration`), never replaced by defaults. |
| `save_user_config` | Update a user preference using dot-notation, e.g. `fab_constraints.fab_house`. Keeps every other key, reports the file as read back, and refuses to write over a file it could not read. |
| `load_project_config` | Load project-specific config from `<project_dir>/.konnect/project.json`. Project overrides user. `source` says file or defaults; an unusable file is refused. |
| `save_project_config` | Save a project-specific rule or override (same dot-notation and the same refusals as `save_user_config`). |
| `get_effective_config` | Return the merged config (user defaults + project overrides) with `sources` for each half. The config Claude should use for design decisions; refuses rather than merge defaults in place of a file that cannot be used. |
| `add_design_rule` | Add a natural-language design rule Claude should follow. Examples: "Always use 100nF X7R for MCU decoupling within 3mm of power pin". |
| `list_design_rules` | List all active design rules (user-level + project-level). |

---

## Design Review

### `design_review` · 6 tools
**Purpose:** AI-powered design audits: decoupling, connections, power rails, DFM, BOM health.
**Source:** [`crates/konnect-core/src/tools/design_review.rs`](crates/konnect-core/src/tools/design_review.rs)

| Tool | Description |
|------|-------------|
| `audit_decoupling` | Audit schematic connectivity between IC power nets and decoupling capacitors; does not measure PCB placement distance. Defaults to one file; `schematic_scope: hierarchy` covers every reachable sheet instance. |
| `audit_connections` | Check pull-up resistors on named I2C and reset nets. Defaults to one file; `schematic_scope: hierarchy` covers every reachable sheet instance. |
| `audit_power_rails` | Check named power rails for decoupling, bulk capacitance, and test points. Defaults to one file; `schematic_scope: hierarchy` covers every reachable sheet instance. |
| `audit_manufacturing` | Check saved outline geometry, footprint sides and origin proximity, and the saved project minimum track width for the selected fab house. |
| `run_design_review` | Review every reachable schematic sheet and run KiCad ERC. With a saved board, also run DFM and KiCad DRC. Missing required evidence yields `INCOMPLETE`. |
| `check_bom_health` | Check saved BOM packages for missing values, footprints, and MPN or LCSC fields. Defaults to one file. Use `schematic_scope: hierarchy` for saved sheet-instance references, and `check_passive_mpn: false` to exempt standard Device passives from the MPN check. |

---

## Templates

### `templates` · 4 tools
**Purpose:** Reference circuit library — USB-C, LDO, buck converter, STM32, I2C, LED — verified component values.
**Source:** [`crates/konnect-core/src/tools/templates.rs`](crates/konnect-core/src/tools/templates.rs)

| Tool | Description |
|------|-------------|
| `search_templates` | Search the reference circuit template library. Returns matches for common subcircuits; templates have verified component values. |
| `get_template` | Get full details for a template: components, connections, design notes. Use the template ID from `search_templates`. |
| `apply_template` | Place template components in the schematic and return a connection guide. No wires or labels are added. `net_mappings` renames nets in the guide. |
| `list_template_categories` | List all available template categories and the number of templates in each. |

**Built-in templates** (loaded by `load_all_templates` in `templates.rs`):
`usb_c_5v_sink`, `ldo_3v3`, `stm32_minimal`, `i2c_pullups`, `led_indicator`, `buck_converter`.

---

## Manufacturing

### `manufacturing` · 3 tools
**Purpose:** Design-to-fab pipeline: export Gerber+BOM+positions package, validate for fab house, estimate cost.
**Source:** [`crates/konnect-core/src/tools/manufacturing.rs`](crates/konnect-core/src/tools/manufacturing.rs)

| Tool | Description |
|------|-------------|
| `export_manufacturing_package` | Generate Gerbers, drill, fab-house BOM, and pick-and-place. JLCPCB assembly requires the exact board open with IPC enabled: native pad-box midpoints and board exports share a stable live snapshot, then versioned CPL corrections apply. Geometry and correction evidence remain separate; Component Placements preview is required. |
| `validate_for_manufacturing` | Check the saved board outline, project minimum track width, footprints, and native DRC before ordering. Unconnected items block readiness and schematic parity requires review. |
| `estimate_cost` | Estimate fabrication and assembly. JLCPCB pricing uses local catalog unit prices for LCSC IDs from saved PCB fields or UUID-linked root schematic components, reports fallback references and counts known Extended feeder fees once per part number. The model compares the saved Edge.Cuts bounding box with 100 × 100 mm, reports unknown dimensions when it cannot read the outline bounds, and excludes quantity discounts, attrition and shipping. |

---

## Appendix: Structural observations

### Is the structure intelligent?

**Yes — the split holds up.** A few observations worth tracking as the tool surface grows:

1. **Categories mirror the KiCAD editor boundaries** — Schematic (`sch_*`), PCB (`pcb_*`), plus library/integration/verification/review/templates/manufacturing as cross-cutting concerns. A new tool's home is usually obvious.

2. **Batch tools are split across two places**:
   - `sch_batch` holds top-level batch primitives (`batch_connect_to_net`, `batch_delete`, `bulk_move_schematic_components`, etc.) plus validation
   - `sch_wiring` / `sch_components` also contain `batch_*` tools (`batch_add_wire`, `batch_delete_no_connect`, `batch_rotate_labels`, `batch_get_schematic_pin_locations`, `batch_delete_schematic_components`, `batch_edit_schematic_components`)
   The split is defensible (tight-scope batches live with their domain; cross-domain batches live in `sch_batch`) but worth a one-paragraph convention note in DEV.md so future additions land consistently.

3. **Cross-toolset cleanups** (historical notes):
   - `search_footprints` and `get_symbol_info` were originally in `verification`; moved to `library` where they belong semantically. Users who were loading `verification` for these will be auto-redirected by the smart "tool not loaded" error.
   - `get_drc_violations` (`pcb_export`) and `run_drc` (`verification`) run the same kicad-cli check. Their tool descriptions now cross-reference each other and steer the LLM toward `run_drc` for interactive use (cleaner summary with error/warning counts) and `get_drc_violations` for bundling into a build package.
     Both go through `tools::drc` for explicit `sync_live_board` / `refill_zones` ordering and source evidence, then `cli::run_drc` for parsing and item ownership. See [DRC synchronization](docs/DRC_SYNCHRONIZATION.md). Default calls remain saved-file checks; standalone refill waits for completion but does not save.

### Implementation notes

- The `tool!(name, description, input_schema, handler)` macro lives in `crates/konnect-core/src/tools/mod.rs` and produces a `ToolDef` inserted into each toolset's `tools()` vec.
- Dispatch: `router::registry::tools_for(name)` maps each toolset string to its `tools::<mod>::tools()` vec; `handler.rs` looks up `tools/call` in the currently-loaded toolsets. If the tool exists but its toolset isn't loaded, the error names the owning toolset for single-hop recovery (`router::ToolRouter::find_toolset_for_tool`).
- Some schematic handlers are mid-migration from raw `konnect-sexp` to the typed `konnect-schematic-editor` model (Phase 2 Waves 1–4). Tool names and semantics are unchanged; only the internal implementation is in flux.

### Regenerating this doc

The tool list is extracted mechanically from the `tool!(...)` invocations in `crates/konnect-core/src/tools/*.rs`. To regenerate after adding tools, re-run the same extraction and re-verify counts against `registry.rs::ALL_TOOLSETS` — the row count in each table here must equal each toolset's `tool_count`.
