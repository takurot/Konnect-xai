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

- `distinct.bom.csv`: sheet `b` saved as `R1` (2k) and sheet `a` as `R2`
  (1k), the state after `b` wins the race and `a` is rerun. Two rows, each
  quantity 1. Produced by the ignored test
  `kicad_lists_both_parts_after_concurrent_annotation_and_rerun`.
- `duplicate_r1.bom.csv`: both sheets saved as `R1`, the state two concurrent
  `annotate_schematic` calls left before #165 was fixed. One row, `R1`, values
  `1k,2k`, quantity 1: KiCad merges the duplicate and one part disappears.

`duplicate_r1.bom.csv` comes from the pre-fix concurrent drive of two stdio servers on the
same project (the Konnect-saved copy of these files, before the eeschema
re-save; the re-save changes formatting only).
