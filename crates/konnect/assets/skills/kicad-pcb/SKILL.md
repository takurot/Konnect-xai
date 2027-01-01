---
name: kicad-pcb
description: |
  Workflow skill for KiCAD PCB layout and routing via MCP tools. Triggers on: "layout the board",
  "route traces", "PCB", "place footprints", "copper pour", "board outline", "differential pair",
  "board setup", "track width", "via", "zone", "design rules", "stackup", "silkscreen".
argument-hint: "[layout task]"
---

# KiCAD PCB Layout Workflow

This skill guides Claude to perform PCB layout using Konnect MCP tools.
ALL modifications go through MCP tools — never edit .kicad_pcb files directly.

---

## Prerequisites

Most PCB layout operations require KiCAD to be running with the board file open. The IPC
connection communicates with the running KiCAD instance in real-time.

Some board-construction and component tools have guarded closed-board paths. IPC-first
tools fall back to the file only when the transport is unreachable and the target board
has not been observed live during this server session. These paths use revision-aware
atomic writes: placement preserves pads, graphics, attributes, and models; moves
preserve the existing angle; rotations update the footprint and its child angles; the
closed-board flip fallback mirrors supported geometry and swaps front/back layers,
refusing any 3D model whose offset/rotation it cannot transform. On KiCad 10.0.6+,
`flip_component` prefers KiCad's own native FlipItems IPC command instead, which
handles that 3D-model transform correctly — the file fallback only applies when no
live KiCad holds the board. A reachable KiCad that predates 10.0.6 returns
the structured error **unsupported_capability**; every reachable rejection stays closed instead of racing
the editor with a file edit.

`unsafe_file_fallback` is a stop condition. It means Konnect reached this board live
earlier in the current server session but IPC is now unreachable, so the saved file may
be older than lost editor state. Pause mutation work, tell the user that Konnect left
the file unchanged, and ask them to reopen/recover, reconcile, and save the board in
KiCad. A read-only tool taking `board_source` can return the same kind, where nothing
was going to be written: reporting the saved file as current would be the unsafe act.
There, `board_source: "saved"` inspects that snapshot deliberately and says what it
excludes — offer it instead of retrying the default. Continue through live IPC afterward. Preserve the guard: do not retry-loop,
restart Konnect automatically, or edit `.kicad_pcb` directly. If the user confirms a
clean close and an authoritative saved file, they may restart Konnect to deliberately
begin a new closed-board session.

If connection fails:
- Tell the user to open KiCAD and load the project
- The board (.kicad_pcb) must be open in the PCB editor
- KiCAD's IPC API must be enabled (default in KiCAD 8+)

---

## Toolset Loading

Before any PCB work, load the required toolsets:

```
load_toolset('pcb_board')        # board outline, layers, setup, stackup
load_toolset('pcb_components')   # place, refresh, move, rotate, align footprints
load_toolset('pcb_routing')      # traces, vias, differential pairs
load_toolset('sch_export')       # update PCB from the saved schematic hierarchy
```

Zones (`pcb_board`: add_zone, add_rule_area, list_zones, delete_zone; `pcb_routing`: add_copper_pour), component/net queries (`pcb_components`: find_component, get_component_list; `pcb_board`: get_board_info), and bulk placement (`pcb_components`: place_component_array, align_components, duplicate_component) are already covered by the toolsets loaded above.

Load additional toolsets as needed:

```
load_toolset('config')           # design rule storage: add_design_rule, list_design_rules
load_toolset('verification')     # run_drc, rules/sizes, check_clearance (explicit anchor/courtyard mode)
```

Always call `get_active_toolsets()` first to see what is already loaded.

### References by decision

- Read [`references/layer-reference.md`](references/layer-reference.md) when
  selecting a copper, fabrication, user, or mechanical layer or deciding which
  side owns an item.
- Read [`references/trace-width-table.md`](references/trace-width-table.md) when
  sizing a current-carrying trace, via, or controlled-impedance route. It defines
  the required calculation inputs and acceptance record; it is not a lookup table.
- Read [`references/design-rules.md`](references/design-rules.md) when creating
  netclasses, configuring project constraints, or adjudicating DRC results.

---

## Layout Order

Follow this sequence for a clean PCB workflow:

1. **Board outline** — `set_board_size` or draw Edge.Cuts geometry. `set_board_size`
   replaces the outer outline and keeps closed line cutouts inside it. `add_board_outline`
   appends, so before reusing it for the outer outline, clear the old one with
   `delete_graphics(layer='Edge.Cuts')`; otherwise two overlapping outlines fail DRC.
   For any other shape use `add_board_outline_path` on a board without an outline.
2. **Update from schematic** — call `update_pcb_from_schematic` first with
   `dry_run: true`. Review `status`, `coverage`, `diagnostics`, and staged positions.
   Apply only with `dry_run: false` and the exact returned
   `expected_plan_revision` value. The saved schematic hierarchy must be closed in the
   schematic editor, and the target board must be open in KiCad. A conflict is
   non-mutating; resolve it and rerun the dry run. A diagnostic about a library
   footprint names that footprint and every part that needs it: when the footprint
   cannot be placed (custom-shape pads are not supported), assign those parts a
   footprint without them; when the schematic connects a pad the footprint does not
   have, fix the symbol or the footprint choice. A successful apply is one KiCad
   undo entry, so Ctrl-Z reverses the whole update.
3. **Refresh changed libraries** — when a linked footprint library changed, use
   `update_footprints_from_library`, the MCP equivalent of KiCad **Tools → Update
   Footprints from Library**. This is distinct from `update_pcb_from_schematic`:
   it refreshes supported library-owned pads, graphics, attributes, metadata, and
   3D models without changing references, placement, side, rotation, KIID, symbol
   metadata, instance overrides, or pad nets. Always call it first with
   `dry_run: true`; apply only with `dry_run: false` and the exact returned
   `expected_plan_revision`. The requested board must be open in live KiCad, one
   apply is one undo entry, and unsupported or stale content returns a non-mutating
   conflict instead of silently dropping it.
4. **Place components** — position all footprints
5. **Route traces** — connect all nets
6. **Copper pour** — add ground/power zones last
7. **DRC** — run design rule check
8. **Save** — `save_project`

Do NOT add copper pours before routing is complete — they interfere with interactive routing.

---

## Placement

### Strategy

- Group components by functional block (power, digital, analog, connectors)
- Place ICs first, then their associated passives
- Decoupling caps: within 2mm of their IC power pins, on same layer
- Cable/EMI filter caps: on the connector's own pins, and judged against that
  connector rather than the nearest IC
- Connectors: at board edges, accessible for cables
- High-frequency components: minimize trace lengths between them
- Thermal considerations: power components away from sensitive analog

### Placement Tools

| Tool                      | Use Case                                    |
|---------------------------|---------------------------------------------|
| `place_component`         | Position one footprint via IPC or safe file fallback |
| `update_footprints_from_library` | Refresh placed definitions from linked libraries |
| `move_component`          | Relocate a footprint via IPC or safe file fallback |
| `rotate_component`        | Rotate a footprint via IPC or safe file fallback |
| `flip_component`          | Set F.Cu/B.Cu via native IPC (KiCad 10.0.6+) or safe file fallback |
| `set_placed_footprint_models` | Inspect or edit exact indexed 3D-model entries on a live placed footprint |
| `align_components`        | Align multiple components (top/bottom/left/right/center) |
| `place_component_array`   | Grid placement for repeated elements        |

### Bounded AI-directed placement loop

Load `load_toolset('sch_analysis')`, `load_toolset('placement')`, and
`load_toolset('verification')`. Complete placement through this ordered loop; a
proposed coordinate or a successful tool call is not evidence that the requested
board now has the intended placement:

1. **Recover intent and name the scope.** Read the schematic, connectivity, and
   current board. Identify the functional reason for each move and list the exact
   footprint references that may move. Do not infer a capacitor-to-IC relationship
   from GND alone; use **score_placement.decoupling_associations** as supporting
   evidence and treat **unproven_decoupling_caps** as unresolved intent.
2. **Build the held set.** Include every caller-identified intentional
   placement. A diagnostic `auto_place_from_schematic` dry-run reports saved-board
   lock records in its **held** list; accept those only when that saved file is
   known current. `get_component_list` does not expose lock state, so if neither
   current saved evidence nor the caller establishes the KiCad-locked references,
   report `BLOCKED` and ask the caller to confirm them. Never send a held
   reference to `move_component` or `rotate_component`.
3. **Plan a small explicit batch.** Prefer one functional group and the fewest
   references needed to test the improvement. `auto_place_from_schematic` is a
   deprecated diagnostic planner only: its plan is always blocked from apply.
   `refine_placement_force_directed` is also deprecated; do not weaken its gates
   or apply a score tie. Make a justified score-neutral change with explicit
   moves instead.
4. **Apply only the named moves.** Use `move_component` and
   `rotate_component`; do not turn a diagnostic whole-board plan into an
   autonomous bulk mutation.
5. **Read back the exact requested live board.** After every batch, call
   `get_component_list` for that board and verify each requested reference's
   observed position, rotation, and layer. Call `get_board_info` and require
   `source: "ipc"` before treating this as live-board proof (`score_placement`
   names the same live authority **source: "live_ipc"**). A saved-file or CLI
   observation may support a separate check, but report it as saved/CLI evidence
   and do not present it as live IPC readback.
6. **Validate the observed result.** Re-run `score_placement` and KiCad DRC.
   Check the score's hard failures, outline status, deductions, associations,
   and evidence source—not only its numeric score. Continue with another small
   batch only when the observed result justifies it.
7. **Finish with evidence or `BLOCKED`.** Report the exact moved and held
   references, observed live positions, source for each check, score/DRC result,
   and remaining findings. Report `BLOCKED` when live source authority,
   functional intent, containment, or another required fact cannot be proved;
   never fill an evidence gap with a guessed coordinate or a request value.

Completion requires live readback of every applied move plus placement and DRC
results from the resulting board. A diagnostic plan, a saved-file snapshot, or
an unproved outline is not completion evidence.

### Placement diagnostics and planners

- `score_placement` reports a 0-100 score with named deductions. Hard failures
  (courtyard overlaps, parts outside a proven outline) decide the verdict
  regardless of the number, and a board with no outline can never pass.
  **decoupling_associations** names the non-ground, bounded-fanout evidence used
  for cap-to-IC distance checks; **unproven_decoupling_caps** identifies caps the
  scorer deliberately did not guess about. `interface_filter_caps` lists caps
  within their family limit of a connector carrying every one of their nets;
  do not drag those cable-filtering parts toward an IC.
- Outside-outline and connector-edge evidence applies only to a provably
  axis-aligned rectangular outline (`outline_shape: "rectangular"`). Treat
  `outline_unproven` like `outline_missing`, not like `pass`; validate a
  non-rectangular board's real fit with KiCad DRC and report `BLOCKED` for the
  unavailable containment proof.
- `auto_place_from_schematic` returns a deterministic net-clustered starting
  plan for diagnosis. It never writes: `dry_run: false` returns structured
  **plan_blocked**.
- `refine_placement_force_directed` is deprecated. Its global-net spring model
  can pull a part toward every footprint sharing a board-wide rail. Dry-run may
  explain its plan, but blocked, non-improving, and score-tied plans do not
  apply; use bounded explicit moves instead.
- `place_decoupling_caps` plans a row beside an IC from exact caller-given
  `capacitor_references` (never net-inferred). It refuses an out-of-bounds,
  non-improving, or containment-unproven plan.
- `plan_bga_fanout` detects pitch from the pad grid; apply executes as one
  KiCad undo commit over live IPC.

### Placement Tips

- Use mm coordinates (KiCAD default for PCB)
- Standard grid: 0.5mm for placement, 0.25mm for fine adjustment
- Check component courtyard overlaps after placement
- Reference designator text: F.SilkS layer, 1mm height default; move or resize
  it afterwards with `edit_footprint_fields`

---

## Routing

Before choosing trace approach points, call `get_component_pads` for the
participating footprints. Use its returned board-space position, effective
rotation, shape, size, drill, and per-copper-layer geometry; do not estimate
copper extent from package family or a different pad in the footprint. A null
geometry field is unavailable evidence, not a zero-size pad.

### Routing Tools

| Tool                      | Use Case                                    |
|---------------------------|---------------------------------------------|
| `route_pad_to_pad`        | Direct connection, auto L-bend routing      |
| `route_trace`             | Manual segment-by-segment routing           |
| `route_differential_pair` | Matched-length USB/LVDS/Ethernet pairs      |
| `add_via`                 | Layer transition                            |
| `edit_tracks_and_vias`    | Add, delete and re-net many items at once   |
| `create_netclass`         | Define width/clearance rules for net groups |

### route_pad_to_pad

The primary routing tool. Looks up both pad positions on the board and lays an
L-shaped trace between them.

```
route_pad_to_pad(board, net_name, ref1, pad1, ref2, pad2, layer?, width?)
```

- Emits one segment when the pads already share an X or Y, two otherwise
- Specify the width in mm from the accepted project netclass or sizing record.
- Routes entirely on `layer` (default `F.Cu`) — it does not add a via. To
  change layer mid-route, place the via yourself with `add_via` and route each
  side separately

### route_trace

One straight segment between two explicit points, for when you want to control
the path yourself.

```
route_trace(board, net_name, layer, x1, y1, x2, y2, width?)
```

- Use when auto-routing creates suboptimal paths
- There is no waypoint list: call it once per segment to build a polyline
- Coordinates are board-space mm

### list_tracks_and_vias, edit_tracks_and_vias

To replace a route, delete a via, or move copper to another net, list first and then send the
whole change in one call:

```
list_tracks_and_vias(board, net_name?, layer?, type?)
edit_tracks_and_vias(board, expected_routing_revision, add_tracks?, add_vias?, delete?, set_net?)
```

- Either all of it is done or the call is an error. An error can come after KiCad took the edit:
  `mutation_outcome_uncertain` means list again before a retry
- Each success returns the `routing_revision` for the next call
- KiCad keeps copper that is connected to a pad, also through other copper, on the net of the
  pad. Change the pad's net first
- Clearance is not checked: refill the zones and run DRC afterwards

### route_differential_pair

For differential signals (USB, HDMI, Ethernet, LVDS).

```
route_differential_pair(board, net_pos, net_neg, x1, y1, x2, y2, gap?, layer?, width?)
```

- Lays two straight traces parallel to the given line, offset `(gap + width)/2`
  either side, so spacing is constant along the segment
- Not a length-matching router: it adds no serpentine tuning, and equal length
  only follows from the two traces being parallel segments. Skew introduced
  before or after this call is yours to correct
- Common pairs: USB_D+/USB_D-, LVDS_P/LVDS_N

### Netclasses

Define routing rules for groups of nets:

```
create_netclass(board, name, trace_width?, clearance?, via_drill?, via_diameter?)
```

The class is written to the project's `.kicad_pro` file, which is where KiCad
has kept netclasses since v7 — the board file is not modified.

Before creating or updating a class, read `get_netclasses` and the applicable
design-rule/trace-sizing references. Derive width, clearance, gap, drill, and
diameter from the selected fabrication contract, stackup, and electrical
calculation. Read the classes back after the write and confirm every special net
resolves through the intended class. Missing inputs make the rule `INCOMPLETE`.

### Pre-defined sizes

Netclass width is the default. The Track/Via dropdowns are a separate palette
in the sibling `.kicad_pro`. Fill them with `set_predefined_sizes` so `W` /
`Shift+W` can step through extra widths without changing netclasses:

The values below show call syntax only; they are not engineering recommendations.
Replace every value with one from the accepted project sizing record, derived
from the current fabrication contract, stackup, and electrical requirements. If
that evidence is unavailable, report the sizing task as `INCOMPLETE` instead of
reusing these illustrative values.

```
set_predefined_sizes(board, track_widths=[0.2, 0.5, 0.8],
    via_dimensions=[{diameter:0.6, drill:0.3}, {diameter:0.8, drill:0.4}])
```

A leading 0 mm / 0,0 via is always kept as “use netclass values”. These sizes
are not DRC limits. KiCad reads the list on next project open.

---

## Copper Pour

Zone tools live in the `pcb_board` toolset.

### add_zone

Creates a copper pour area (polygon fill).

```
add_zone(board, net_name, layer, points, clearance?, min_width?,
         name?, priority?, pad_connection?)
```

- Almost always GND net on both F.Cu and B.Cu
- `points` is the outline polygon; define it slightly inside the board edge
  (0.5mm inset)
- `priority` defaults to 0; the higher priority wins where two pours overlap
- `pad_connection` is `solid` | `thermal` | `none`, defaulting to `thermal`
  as KiCad does
- With KiCad running on this board the zone is created over IPC and refilled
  for you, so it appears at once and is in KiCad's undo stack. Without a live
  KiCad it goes into the file instead, and the result says so (`source: file`)
  and carries a `warning` describing the process-local evidence and cold-start
  limitation. A board observed live earlier in this server session fails with
  `unsafe_file_fallback` instead of writing the file.
- A file-mode zone is written unfilled and the result carries `filled: false`
  with instructions for filling it. Gerbers from the saved file have no copper for it
  until it is filled, in KiCad or with
  `kicad-cli pcb drc --refill-zones --save-board <board>`.
- Refused before anything is written: a non-copper `layer` (e.g. Edge.Cuts),
  `clearance` or `min_width` that is not a number above 0, a point without
  numeric `x`/`y`, and a self-intersecting or zero-area outline. In file mode
  on a KiCad 10 board the net must already be carried by a pad, track or via;
  a name only another zone uses is refused too.

### add_board_outline_path

```
add_board_outline_path(board, points)
```

- `points` are the corners in order, `{x, y}` in mm. The last is joined to the first.
  `arc_through: {x, y}` in a corner makes the edge to the next one an arc through that
  point. A circle is two corners with an arc each.
- Get the dimensions of a card, enclosure or connector from the user or a drawing. Do not
  write a standard shape from memory.
- It refuses when `Edge.Cuts` already holds a shape. Look at it first with
  `delete_graphics(layer='Edge.Cuts', dry_run=true)`: deleting it also deletes cutouts.
- It draws no cutouts. Run DRC afterwards and refill zones.
- `auto_place_from_schematic` needs a rectangular outline.

### add_rule_area

```
add_rule_area(board, layers, points, disallow, name?)
```

- A keepout. `disallow` is one or more of `tracks`, `vias`, `pads`, `copper_pour`,
  `footprints`. List every copper layer that must stay clear.
- `footprints` works only on `F.Cu` and `B.Cu`, each for its own side.
- KiCad enforces it through DRC, so run DRC afterwards to find items already inside.
- When the result says `refill_needed`, call `refill_zones` before DRC. Until then old
  copper may still cover the area.
- To change a rule area, delete it with `delete_zone` and add a new one.

### list_zones, delete_zone

```
list_zones(board, board_source?)
delete_zone(board, uuid, expected_zone_revision)
```

- Deletes one zone or rule area (keepout). Take `uuid` and `revision` from
  `list_zones`; names are optional and not unique.
- When the call is refused as stale, list again and check that the zone is still the one you mean.
- Locked zones and zones in a locked group are refused. Ask the user to unlock
  them in KiCad.
- To rebuild a pour, delete it and then call `add_zone`. Other zones are not
  refilled by a deletion, so call `refill_zones` and run DRC.

### refill_zones

**Must call `refill_zones` after any change that affects copper pour:**
- After adding/moving components
- After routing new traces
- After modifying zone outlines
- After changing design rules

Zones do not auto-update — stale fills cause DRC errors.

### Zone Tips

- GND pour on both layers is standard practice
- Leave spoke thermal reliefs for through-hole pads (easier soldering)
- Use keepout zones to prevent copper in sensitive areas
- Zone clearance typically 0.3-0.5mm from traces

---

## Layer Reference

| Layer    | Name     | Purpose                              |
|----------|----------|--------------------------------------|
| F.Cu     | Front Copper   | Top copper traces and pads     |
| B.Cu     | Back Copper    | Bottom copper traces and pads  |
| F.SilkS  | Front Silk     | Top silkscreen (text, outlines)|
| B.SilkS  | Back Silk      | Bottom silkscreen              |
| F.Mask   | Front Mask     | Top solder mask openings       |
| B.Mask   | Back Mask      | Bottom solder mask openings    |
| Edge.Cuts| Board Outline  | Physical board boundary        |
| F.Fab    | Front Fab      | Top fabrication drawing        |
| B.Fab    | Back Fab       | Bottom fabrication drawing     |
| F.CrtYd  | Front Courtyard| Top component clearance area   |
| B.CrtYd  | Back Courtyard | Bottom component clearance area|
| In1.Cu   | Inner 1        | Internal copper layer 1        |
| In2.Cu   | Inner 2        | Internal copper layer 2        |

### Layer Usage Guidelines

- Route signals on F.Cu and B.Cu (2-layer) or add inner layers for complex boards
- Board outline MUST be on Edge.Cuts (closed polygon or rectangle)
- Silkscreen for reference designators and polarity marks
- Courtyard defines minimum spacing between components
- Use F.Fab/B.Fab for assembly drawings and component outlines

---

## Design Rule Check

After completing layout:

```
run_drc()
```

Common DRC errors and fixes:
- **Clearance violation**: move trace or component further apart
- **Unconnected net**: route missing connection
- **Track too close to edge**: move inward from board outline
- **Courtyard overlap**: increase spacing between components
- **Zone fill error**: run `refill_zones`
- **Silkscreen (`silk_overlap`, `silk_over_copper`, `silk_edge_clearance`)**:
  move the Reference/Value text, not the footprint. `move_component` would
  drag the part off its routed pads.

### Clearing silkscreen warnings

1. `run_drc` and collect the silk violations; each names the reference.
2. `get_component_pads` for the parts involved, to see where copper is.
3. `edit_footprint_fields` with one batch of edits: `dx`/`dy` (or absolute
   `x`/`y`) away from pads, a new `rotation`, or `visible: false` for text
   that cannot fit. Prefer moving: shrink text only while it stays at or above
   the board's minimum text height and thickness, otherwise DRC trades each
   silk warning for a text-height warning. Run it with `dry_run: true`
   first. The whole batch is one KiCad undo step.
4. `save_project`, then `run_drc` again: the silk count must drop, no new
   text-size warnings may appear, and `unconnected_items` must stay 0.

`edit_footprint_fields` edits `Reference`, `Value`, `Datasheet`,
`Description` or a user field by its exact name (e.g. `MPN`; live this needs
KiCad 10.0.8+). Besides geometry it sets the field's `text`. A Reference
must stay non-empty, not `REF**`, free of leading or trailing whitespace and
unique on the board once the whole batch is applied (a swap in one batch is
fine), and no text may hold control characters. Each edit names its
footprint by its Reference before the batch (chain A to B, B to C: the
second entry names B). Reference and Value text edits are board-only: Update
PCB from Schematic is expected to restore the schematic's text (not
verified), so change them in the schematic when the schematic should follow. With the board open in KiCad it works live. When KiCad does
not hold the board and no editor lock is present, it rewrites the saved file
instead (`source: "file"`, no KiCad undo; open the board afterwards to check).
A lock file or a board seen live earlier in the session is refused as
`unsafe_file_fallback`: open the board in KiCad and retry. It refuses, without
changing anything, locked footprints, a `layer` from the other side, a field
the footprint lacks or carries twice, and, live, footprints with a component
class or units block (KiCad's API would delete those when writing the
footprint back). Footprint-owned user texts such as a second `REF**` are not
fields and cannot be edited with it.

### Lock a footprint that must stay where it is

`edit_component` with `locked: true` locks a placed footprint and `locked: false` unlocks
it, on the open board or in the saved file. Lock connectors, mounting holes and other
fixed parts before you run a placement planner, which then leaves them in place.
`find_component` and `get_component_list` report `locked`. Ask the user before you unlock
a footprint that you did not lock. The lock does not stop `move_component`,
`rotate_component`, `flip_component`, `set_component_placements`, `align_components` or
`delete_component`: check it yourself first.

### Connect a pad on a board without a schematic

`edit_component` with `pad` and `net` sets the net of a placed footprint's pad, on the open
board or in the saved file. `net: ""` disconnects it. For a net that the board does not have
yet, add `create_net: true`; without it the call is refused, which catches a misspelled name.
On a board with a schematic, change the schematic and sync instead: the sync puts the
schematic's net back. The tracks, vias and zone fills on the pad are not edited, so check
them, refill the zones and run DRC afterwards.

### Read `owner` before deciding on a board-edge violation

Every violation item carries `owner` and `ownership_status`. Read them before
choosing a fix — `"Circle of J1 on Edge.Cuts"` reads identically whether that
geometry is the board outline or a cutout the footprint carries itself.

- `owner.kind: "board"` — the item is the board's own geometry. Move the
  offending copper inward, or change the outline.
- `owner.kind: "footprint"` — the geometry belongs to that footprint
  (`owner.reference` names it), typically a connector's locking-peg cutout. It
  is still real fabrication geometry and the violation is still real, but the
  pad and the cutout move together, so **repositioning the component cannot fix
  it**. Review the footprint definition or the rule instead.
- `ownership_status` other than `"resolved"` (`"uuid_missing"`,
  `"not_found"`) — ownership is unknown, and `owner` is `null`. Do not assume
  the board owns it; check with `list_board_footprint_graphics` before advising
  a move.

---

## Rules

1. **Never edit .kicad_pcb directly** — all changes go through MCP tools
2. **Always verify placement after moves** — components may snap to unexpected positions
3. **Board outline first** — define the physical boundary before placing anything
4. **Refill zones after changes** — stale zone fills cause phantom DRC errors
5. **Check DRC before finishing** — run `run_drc()` and resolve all errors
6. **Use netclasses for consistency** — define track widths per net type, not per trace
7. **KiCAD normally must be running** — use guarded closed-board paths only when a
   tool explicitly offers them. Treat `unsafe_file_fallback` as a human recovery
   boundary; other PCB edits still require the live IPC connection.
8. **Save frequently** — call `save_project` after major operations
9. **Load toolsets first** — check `get_active_toolsets()` and load what you need
10. **Copper pour last** — add zones only after routing is substantially complete
