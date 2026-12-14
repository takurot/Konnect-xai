# Issue #37: remove or rename a custom field on a placed symbol, and set `Value`

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "Schematic" item:
remove or rename a custom field on a placed component, and set `Value`
through `set_symbol_properties`. The upstream issues (mixelpixx/Konnect#925,
#926) are design references only.

## Premise as found on this fork (ad7a8dc)

- There is no `set_symbol_properties` tool here (`git grep` finds nothing).
  The fork's equivalent is `edit_schematic_component`, which already sets
  `value`, `footprint`, `datasheet`, custom `fields` (created when missing),
  field text placement, native attributes, and (with `uuid`) one instance's
  reference. `batch_edit_schematic_components` does the same for several
  components with per-item outcomes.
- Nothing removes a property from a placed symbol, and nothing renames one.
  The only route is to hand-edit the file in KiCad's Symbol Properties dialog.
- Setting `value` works, but: setting the value the file already holds still
  counts as a change; and setting the `Value` of a power symbol (whose
  embedded library symbol carries `(power)`) silently renames the global net
  that symbol drives, which can join two rails (#22 net-join safety). The
  batch tool has the same gap through `value` and `fields.Value`.
- `sch_components` holds 19 of 20 tools. Extending `edit_schematic_component`
  costs no slot and keeps every field edit in one tool.

## Decision: extend `edit_schematic_component`

Two new optional arguments on `edit_schematic_component` (reference mode only;
the `uuid` selector already refuses every other key):

| Argument | Shape | Rule |
|---|---|---|
| `remove_fields` | array of strings | Field names to delete from every placed unit |
| `rename_fields` | object `{old: new}` | Rename each field on every placed unit, keeping its value, position, effects and visibility |

`value` stays the way to set `Value` (the fork's spelling of
"`set_symbol_properties` Value").

`batch_edit_schematic_components` does not gain remove/rename in this change
(its text-only write path has no readback; adding structural edits there needs
the readback the single tool already has). Its compiled schema already
rejects an unknown item key at dispatch; the handler now also refuses an item
carrying `remove_fields` or `rename_fields` with `invalid_argument` (direct
calls skip the schema), naming the key and pointing at
`edit_schematic_component`. Follow-up:
https://github.com/takurot/Konnect-xai/issues/210.

## Field rules

Mandatory fields are KiCad's: `Reference`, `Value`, `Footprint`, `Datasheet`,
`Description` (matched case-insensitively). Verified on KiCad 10.0.8:
removing `Description` from a placed symbol and running `sch upgrade --force`
re-creates it empty, and the netlist loses its text; a removed custom field
stays removed.

- **Remove**: a mandatory name is refused (`invalid_argument`). Any other name
  is removed from every bound unit that has it, `private` properties
  included.
- Names other than the mandatory ones match exactly (KiCad user field names
  are case-sensitive), except that a collision is judged case-insensitively
  (renaming to `mpn` while `MPN` exists is refused), because exports and BOM
  presets compare field names loosely. The field being renamed is left out of
  that check, so a case-only rename (`mpn` to `MPN`) is allowed.
  #210 extends this to names within one call: two rename targets that differ
  only in case, a target that matches another rename's source in any case,
  and a removed or renamed name that `fields` or `field_placements` names in
  any case are refused, so no remove or rename can leave two fields differing
  only in case. #231 applies the same comparison to a `fields` entry that
  would create a field: creating `mpn` while `MPN` exists is refused with
  `plan_blocked`, naming `MPN`. An entry naming an existing field exactly
  still updates it.
- `ki_*` names (KiCad's reserved library keys) are refused as remove or
  rename sources and as rename targets. `Sim.*` fields are ordinary user
  fields to this tool; removing or renaming one changes the symbol's
  simulation model, which the description states.
- A unit holding the same property name twice is already refused by the
  component binding (`ambiguous_target`), so no edit picks one copy.
- **Rename**: the old name must not be mandatory. The new name must not be
  mandatory, `DNP` (case-insensitive; the native `dnp` attribute is the only
  DNP), start with `ki_` (KiCad's reserved library keys), be empty or
  whitespace-only, or contain a control character. `old == new` is
  `invalid_argument`.
- **Collision**: a new name already present on any bound unit is refused with
  `plan_blocked` (nothing written), naming the unit(s). Two renames to one new
  name, a name that is both renamed and removed, a new name that is also an
  old name in the same call (chains or swaps), a removed/renamed name also set
  in `fields` or moved in `field_placements` are refused with
  `invalid_argument`.
- Malformed shapes (non-array `remove_fields`, non-string entries, non-object
  `rename_fields`, non-string values, duplicates) are `invalid_argument`
  naming the argument; an empty array/object is `invalid_argument` too (it
  asks for nothing).
- All remove/rename validation runs before any edit; a refusal writes nothing
  even when the same call also sets values. When a call asks for a remove or
  rename and any other part of it lands in `errors` (for example a `value`
  refused on one unit), the whole call writes nothing and returns one error
  listing everything, as native attributes already do. Without remove/rename
  the existing per-field `errors` behavior is unchanged.

## Missing fields and idempotency

- Remove a name absent from every bound unit: success no-op for that name,
  listed in `already_absent`. Rationale: the same call twice must be a no-op;
  the response names it so a typo is visible. If nothing at all changes, the
  file is not written.
- Rename where the old name is absent from every unit and the new name is
  present: no-op, listed in `already_renamed` with the new field's value (the
  retry case; a misspelled old name whose target happens to exist looks the
  same, which the value makes visible).
- Rename where neither name is present: `invalid_argument` (`not_found`
  semantics; this cannot be a retry).
- A field present on only some units (legacy multi-unit files) is removed or
  renamed on those units; the response reports per-field unit counts.
- `value` equal to the stored value on every unit: no write, reported in
  `unchanged_fields`; the call succeeds (previously it rewrote the same bytes
  and reported a change). The same rule applies to `footprint`, `datasheet`
  and `fields` entries whose stored value already matches. The guard that
  turns a call with nothing in `changes` into "No fields were updated" counts
  unchanged fields, removes, renames and no-ops as handled, so an all-equal
  call succeeds. Equal values no longer appear in `changes`
  (API_MIGRATIONS entry). The batch tool already writes nothing when the bytes
  are equal (`written: false`); its per-item reporting is unchanged.

## Multi-unit and multi-instance

- Fields live on each placed unit (`(symbol …)` block); remove/rename applies
  to every unit bound by uuid, as `value` does.
- A sheet used twice: the placed symbol is stored once in the sheet file and
  shared by every instance, so the edit applies to all instances. Only the
  instance reference and KiCad 10 variant overrides are per instance.
- KiCad 10 variant overrides (`(variant (name V) (field (name F) (value …)))`
  inside `(instances …)`): removing or renaming `F`, or renaming another field
  to `F`, while any instance path of a bound unit carries such an override is
  refused with `plan_blocked`, naming variant, instance path and field.
  Verified on 10.0.8: an override for a field the symbol no longer has is kept
  in the file and in the variant netlist but ignored by the variant BOM, so the
  two exports disagree. Konnect does not rewrite variant clauses; the manual
  step is to edit the variant in KiCad.

## Effect on BOM and netlist (verified with kicad-cli 10.0.8)

- Netlist `(comp … (fields (field (name F) …)))` and `(libparts …)`: a removed
  field disappears, a renamed field appears under its new name with the same
  value; nothing else changes.
- `sch export bom --fields …`: a column for a removed field becomes empty; a
  renamed field's value moves to the new column name. A BOM preset or
  `--group-by` naming the old field changes grouping. The tool description
  says so; Konnect does not rewrite `.kicad_pro` BOM presets.
- Value: the BOM/netlist value changes; `Reference` and the
  `(instances … (reference …))` are untouched.

## Value specifics

- The embedded `lib_symbols` copy is never changed. When `value` is given the
  response includes `library_value` (the embedded library symbol's `Value`, or
  `null` when none is embedded) so the caller sees the instance now differs
  from its library default. KiCad behaves the same.
- Power symbols (embedded library symbol has `(power)`, `(power global)` or
  `(power local)`, or the reference starts with `#`): a `value` change is
  refused with `plan_blocked` (the Value is the global net name; changing it
  moves every pin on that rail). Manual step: place the other power symbol.
  Setting the same value is the no-op above. The batch tool refuses that item
  (`value` or `fields.Value`) in `outcome.failures` when the value differs;
  the batch matches by reference across the file, so an unannotated `#PWR?`
  would otherwise rename several rails at once.

## Write mechanics

- Locate each property as a direct child of the bound unit's block (parsed,
  string-aware), never by substring of the whole file.
- Remove deletes the property block plus its leading indentation and newline;
  every other byte stays.
- Rename replaces only the quoted name token; position, effects, visibility,
  `show_name`, `private` and every other byte stay. The name is written with
  `konnect_sexp::escaped_string` (#11); names with `"` and `\` round-trip.
- The commit reuses `commit_verified_component_mutation_with_references`
  (revision-checked, prospective check, post-commit readback). The bound
  intent drops removed names, moves renamed values to the new key, and also
  asserts that removed and old names are absent and that each renamed field's
  placement (x, y, rotation, hide, private) equals the original's. A failed
  post-write check is `mutation_outcome_uncertain`.

## Response additions

`removed_fields: [{name, units}]`, `renamed_fields: [{from, to, units}]`,
`already_absent: [name]`, `already_renamed: [{from, to, value}]`,
`unchanged_fields: [name]`, `library_value` (only when `value` given),
`text_variable_references: [string]` — strings in this sheet that reference a
removed or renamed field as `${F}` (within the symbol) or `${REF:F}`; a
warning only, other sheets are not scanned.

## Acceptance

1. Remove a custom field from a single-unit and a multi-unit symbol: every
   unit loses it, all other bytes unchanged (diff = removed blocks).
2. Rename a custom field: only the name tokens change; position/visibility
   kept; value kept; readback shows it.
3. Mandatory remove/rename, reserved/invalid new names, collisions, chains,
   overlaps with `fields`/`field_placements`, malformed shapes: refused, file
   byte-identical.
4. Same remove twice / same rename twice: second is a no-op with no write.
5. Rename with neither name present: refused.
6. Variant override on the field: `plan_blocked`, no write.
7. `value` equal to stored: no write, `unchanged_fields`. `value` change keeps
   Reference/instances bytes and lib_symbols bytes; `library_value` reported.
8. Power symbol `value` change refused (single and batch); same value no-op.
9. Batch items with `remove_fields`/`rename_fields` refused.
10. Escaped names (`a"b\c`) rename and remove correctly.
11. A prospective readback mismatch writes nothing (fault injection through
    the existing `COMPONENT_PROSPECTIVE_FAULT` hook); a post-commit mismatch
    maps to `mutation_outcome_uncertain` through the shared commit path.
12. Real kicad-cli: netlist and BOM before/after match the expected change;
    `sch upgrade --force` on the edited file changes nothing beyond the
    no-edit control.
13. A call mixing a remove with a `value` that fails on one unit writes
    nothing. `uuid` mode refuses both new keys.
14. A case-only rename (`MPN` to `mpn`) succeeds.

## Tests

Unit/handler tests in a new `sch_field_edit_tests.rs` against
`component_fields_kicad10.kicad_sch` (KiCad-saved, single and 3-unit symbols)
and a variant-carrying copy; the commit-fault test uses the existing
`COMPONENT_PROSPECTIVE_FAULT` hook. Docs: `tool-directory.md`,
`docs/API_MIGRATIONS.md` (new section).
