# Issue #37: mirror an already-placed schematic symbol

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "Schematic" item 1:
mirror an already-placed symbol, optionally one unit only. Today the only
route is to delete the symbol and place it again with
`add_schematic_component`'s `mirror`. The upstream issue and PR
(mixelpixx/Konnect#450, #808) are design references only.

## Premise as found on this fork (69dfc3e)

- No tool changes the `(mirror …)` of a placed symbol. `git grep
  '"mirror_schematic_component"'` finds nothing.
- `cse::Symbol::set_mirror` exists. It writes `(mirror x)` / `(mirror y)` or
  removes the token, and reflects field text about the symbol origin on each
  axis whose reflection changed (#613, checked against KiCad renders in
  `tests/fixtures/mirror_fields_kicad10.README.md`).
- `rotate_schematic_component` is the nearest sibling. It resolves the
  reference to every placed unit (`component_target_from_source`), carries
  no-connect flags with their pins, re-judges junction dots, writes with
  `write_schematic_if_unchanged`, and reads the result back with
  `read_back_committed_component`, which already binds each unit's mirror and
  maps a failed post-write read to `mutation_outcome_uncertain` (#182, #196).
  It does not check connectivity: a turn that pulls a pin off its wire is
  written silently.
- `sch_components` has 18 tools under the 20-tool cap. The #450 note in
  `docs/API_MIGRATIONS.md` reserved the freed slots for a symbol-mirroring
  tool.
- Pin-location tools report `mirror_x` / `mirror_y` per unit (#204).

## Decision: a new tool, `mirror_schematic_component`

Not an argument on an existing tool:

- `rotate_schematic_component` takes a required absolute `rotation`. Making it
  optional to allow a mirror-only call changes a public schema and makes the
  tool name lie.
- `edit_schematic_component` edits fields and attributes on every unit; it has
  no placement transform and no junction or no-connect handling.
- The slot was reserved for this tool. There is no batch rotate, so no batch
  mirror is added; `batch_*` variants are out of scope.

## Behavior

### Arguments

| Argument | Rule |
|---|---|
| `schematic` | required path, `.kicad_sch` with a `kicad_sch` root (existing loader) |
| `reference` | required string; resolves every placed unit as `rotate_schematic_component` does (`stale_target` when absent, `ambiguous_target` on duplicate units) |
| `mirror` | required, one of `"x"`, `"y"`, `"none"` (one constant for schema and parser). Absent, `null`, another string or a non-string is `invalid_argument` on `mirror` |
| `unit` | optional positive integer. Absent or `null`: every placed unit. Present: only that unit; `0`, a fraction, a negative or a non-number is `invalid_argument`; a unit number not placed under this reference is `invalid_argument` naming the placed units |
| `allow_connectivity_change` | optional boolean, default `false`; a non-boolean is `invalid_argument` |

The three axis words are one constant (`MIRROR_AXES`) used by this schema, by
`add_schematic_component`'s schema and by the shared parser. The parser keeps
its optional form (`null` means unmirrored) for placement; this tool reads the
argument through a required wrapper that refuses absent and `null` first. An
unplaced `unit` is `invalid_argument` (the request is wrong), while an absent
reference stays `stale_target` as in the sibling tools.

The schema refuses non-enum `mirror`, non-boolean
`allow_connectivity_change` and `unit < 1` at dispatch; the handler repeats
each check for direct calls, and tests reach the handler guards directly.

`mirror` is the absolute saved state, in eeschema's file vocabulary, the same
vocabulary as `add_schematic_component`'s `mirror`: `"x"` writes `(mirror x)`
(negates screen-Y, a reflection about the horizontal axis through the symbol
origin), `"y"` writes `(mirror y)` (negates screen-X), `"none"` removes the
token. There is no toggle: the same call twice gives the same file. Rotation
and position (`at`) are unchanged; KiCad applies rotation first and the mirror
second, which is the transform pin-location tools already use. A unit saved
with `(mirror xy)` (KiCad does not write it, but files can hold it) is
replaced by the requested single axis.

### Plan, guard, write

1. Read the file (`read_consistent`), resolve the target units, and select the
   units to change: those (all, or the one `unit`) whose saved mirror differs
   from the request.
2. Nothing to change: return success with `already_mirrored: true` and
   `changed_units: []`, no write (byte-identical file). The response still
   carries the component observation read from the file.
3. Apply `set_mirror` to the selected units (field text reflects with the
   body), carry no-connect flags with their pins (`carry_no_connects`; refused
   before writing when a pin cannot be followed one-to-one), check every
   placed pin is within the schematic coordinate limit, and re-judge junction
   dots (`reconcile_junctions_for_placement`).
4. Connectivity guard (net-join safety, #22). It runs on the final candidate
   bytes, after the no-connect carry and the junction re-judging (a junction
   added there can join a pin to a wire). Pins come from
   `analysis_placed_pins_by_reference` (the placement's own unit and body
   style). When any placed symbol on the sheet, before or after, has no
   resolvable library pin geometry, the guard cannot answer and the call is
   refused with `plan_blocked` (`UNRESOLVED_PIN_GEOMETRY`), never passed, and
   `allow_connectivity_change` does not override it: the guard cannot report
   a change it cannot compute. This fails closed on purpose for the whole
   sheet, because an unresolved symbol's pins may be what a moved pin lands
   on; the refusal names each unresolved symbol (reference, `lib_id`) so the
   caller can fix it (for example with `update_symbols_from_library`).
   For the sheet before and the candidate after, compute a signature for every
   placed pin of every symbol, keyed by (reference, unit, placement uuid,
   pin number, occurrence); two placements sharing one uuid cannot be told
   apart and are refused with `plan_blocked`, occurrence counted in library pin order so a mirror never
   changes a key:
   - the other pins on the same net (KiCad electrical precision, the analysis
     net graph that the `find_*` tools use: wires, junctions, labels, power
     symbols, sheet pins, same-name merging),
   - every net name on that net,
   - whether anything is attached at the pin point: a wire end, a wire or bus
     span passing through it, a bus-entry end, a label, a junction, a sheet
     pin, another pin, or a no-connect flag.
   In addition compare the sheet's dangling wire ends
   (`ConnectivityIndex::floating_wire_ends`): a wire end that a moved pin
   vacates and nothing else terminates is a change even when every pin keeps
   its net.
   If any pin's signature differs, or a new dangling wire end appears, the
   mirror would disconnect a pin, move it onto another net, swap pin nets, or
   leave a dangling wire. Unless
   `allow_connectivity_change` is `true`, refuse with `plan_blocked`
   (`operation: "mirror_schematic_component"`, one reason per changed pin,
   naming reference, pin, position before and after, and the nets before and
   after) and write nothing. A mirror whose moved pins are all unattached
   before and after (an unwired symbol) or whose pins land back on the same
   nets (e.g. `(mirror y)` on a vertical resistor) passes.
   With `allow_connectivity_change: true` the write proceeds and the response
   lists the same per-pin changes in `connectivity_changes`. Each change
   reports the pin's positions, nets and attachment before and after, and the
   pins that joined or left its net as `connected_pins_added` /
   `connected_pins_removed` (a difference, not both full sets).
5. `write_schematic_if_unchanged` against the bytes read in step 1 (revision
   check: a concurrent edit is a conflict, nothing written).
6. Read back: confirm carried no-connects (`observed_no_connect_moves`) and the
   component (`read_back_committed_component`) with the bound intent: every
   changed unit's mirror is the requested one, every other unit and every
   position, rotation, field value, attribute and instance path is unchanged.
   A failed reload or a mismatch after the write is `mutation_outcome_uncertain`
   with the uncertain `outcome` block, never success and never a plain error.
   The readback also binds each changed unit's field text positions to the
   planned reflected positions, so a reflection that did not reach the file
   is uncertain rather than success.

Mirroring never moves wires. The guard is the only connectivity protection,
and it compares connectivity rather than geometry, so it does not refuse a
mirror that moves pins nothing is attached to.

### Response

Read back from the written file, never echoed from the request:

- `mirrored`: reference; `mirror`: the requested state as stored
  (`"x"`, `"y"`, `"none"`).
- `already_mirrored`: `true` when nothing was written.
- `changed_units`: unit numbers whose mirror changed, ascending.
- `placements`: every unit as read back (`uuid`, `unit`, `x`, `y`,
  `rotation`, `mirror_x`, `mirror_y`, field placements, …).
- `junctions_added_count`, `junctions_pruned_count`,
  `no_connects_moved_count`, `no_connects_moved`.
- `connectivity_changes`: `[]` unless `allow_connectivity_change` let a change
  through.
- The shared component observation (`reference`, `x`, `y`, `rotation`,
  `mirror_x`, `mirror_y`, `units`, `fields`, …) as the sibling tools return.

## Out of scope

- A wire-carrying mirror (stretching wires to follow pins); refused by the
  guard instead, as `move_connected` is refused today.
- Batch mirroring.
- The same guard on `rotate_schematic_component` and the move tools, which
  still relocate pins silently: filed as
  https://github.com/takurot/Konnect-xai/issues/205.
- Symbols on a sheet file instantiated more than once: `reference` resolves
  against the symbol's saved `Reference` property in this file, as rotate and
  move do. The mirror is a property of the file, so it applies to every
  instance; one per-sheet guard is enough because every instance shares the
  geometry.

## Registry and docs

- `sch_components` `tool_count` 18 to 19; its description names mirroring.
- `tool-directory.md`: a row for the tool.
- `docs/API_MIGRATIONS.md`: a new section for the added tool.

## Acceptance

- M1: `mirror: "x"` on an unwired vertical `Device:R` writes `(mirror x)`,
  swaps its pin Y positions (as `get_schematic_pin_locations` then reports,
  with `mirror_x: true`), reflects its field text, keeps `at`, and reports
  `changed_units: [1]`.
- M2: repeating M1 returns `already_mirrored: true`; file byte-identical.
- M3: `mirror: "none"` on a mirrored symbol removes the token.
- M4: `unit: 2` on a two-unit symbol changes only unit 2; unit 1 keeps its
  mirror and field text. A unit number not placed is refused, no write.
- M5: a mirror that pulls a wired pin off its wire is `plan_blocked`, file
  byte-identical; the same call with `allow_connectivity_change: true` writes
  and reports the pin in `connectivity_changes`.
- M6: a mirror of a wired symbol whose pins land back on the same points
  (`mirror y` on a vertical resistor) is written; kicad-cli netlist is
  unchanged.
- M7: malformed `mirror`, `unit`, `allow_connectivity_change` are refused
  naming the field, at the handler (direct call) and at the served schema;
  no write.
- M8: a failed reload after the write is `mutation_outcome_uncertain` and the
  file holds the mirror.
- M9: a write raced by an external edit between read and write is refused by
  the revision check; the external edit survives.
- M11: a no-connect flag on a mirrored pin travels with it
  (`no_connects_moved`), and the guard passes.
- M12: a pin landing mid-span on another net's wire is refused (the
  junction the re-judging would add is caught); a mirror that vacates a wire
  end leaving it dangling is refused.
- M13: on a two-unit symbol where only unit 2 is wired, `unit: 2` returns
  `plan_blocked` with the file byte-identical; a second call with `unit: 1`
  writes and reports `changed_units: [1]`.
- M14: `mirror: "none"` on a `(mirror xy)` unit (a 180-degree change for
  pins) on a wired symbol is refused.
- M15: a sheet with an unresolvable library symbol refuses with
  `plan_blocked` naming that symbol's reference and `lib_id`, even with
  `allow_connectivity_change: true`; no write.
- M10 (real KiCad): kicad-cli netlist before and after M6 is identical;
  `kicad-cli sch upgrade` of the M1 output keeps `(mirror y)` and the field
  positions; ERC loads the file.

## Tests

- Unit and handler tests in `crates/konnect-core/src/tools/sch_mirror_tests.rs`
  (M1–M9, M11–M15), the guard tested both directly and through the tool.
  M5/M12/M14 refusals are file-level tests (the refusal writes nothing, so
  there is no KiCad output to check); the kicad-cli netlist oracle covers the
  written cases (M6, and M5 with `allow_connectivity_change`).
- Schema: advertised `mirror` enum equals the parser's accepted set; the
  served schema refuses a non-enum `mirror` and `unit: 0`.
- Ignored real-kicad-cli test for M10 next to the existing
  `kicad_netlist_*` tests, plus a `verify` stdio drive recorded in the PR.
- Negative control: disable the guard and confirm M5 fails.
