# concurrent_annotate fixtures (#165)

One project, `ordering`, whose root sheet holds two hierarchical sheets backed
by different files, `a.kicad_sch` and `b.kicad_sch`. Each child holds one
`Device:R` (1k on `a`, 2k on `b`) whose Reference and instance reference are
`R?`. The root holds no resistor.

Built through Konnect v0.17.0's stdio server (`create_project`,
`add_hierarchical_sheet` twice, `add_schematic_component` with no
`reference` on each child), then re-saved with KiCad 10.0.8 on macOS:

```
kicad-cli sch upgrade --force ordering.kicad_sch
kicad-cli sch upgrade --force a.kicad_sch
kicad-cli sch upgrade --force b.kicad_sch
```

so the `.kicad_sch` bytes are eeschema's. `ordering.kicad_pro` is Konnect's.

## BOM oracle

`kicad-cli sch export bom --output bom.csv ordering.kicad_sch`, KiCad 10.0.8:

- `distinct.bom.csv`: the two sheets saved as `R1` and `R2`. Two rows, each
  quantity 1.
- `duplicate_r1.bom.csv`: both sheets saved as `R1`, the state two concurrent
  `annotate_schematic` calls left before #165 was fixed. One row, `R1`, values
  `1k,2k`, quantity 1: KiCad merges the duplicate and one part disappears.

Both CSVs come from the pre-fix concurrent drive of two stdio servers on the
same project (the Konnect-saved copy of these files, before the eeschema
re-save; the re-save changes formatting only).
