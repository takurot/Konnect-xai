# Title block fixtures

Inputs for `set_schematic_title_block`, `get_schematic_title_block` and
`set_board_title_block` (#37, `docs/plans/issue-37-title-block.md`).

| File | Holds |
|---|---|
| `title_block_kicad10.kicad_sch` | a root sheet with a title block (title, date, rev, company, comments 1 and 4) and a text item using `${TITLE}` / `${REVISION}` |
| `title_block_none_kicad10.kicad_sch` | a root sheet with no title block |
| `title_block_none_kicad10.kicad_pcb` | `saved_reads_kicad10.kicad_pcb` with its title block removed |

## Provenance

Written by hand (the board: `saved_reads_kicad10.kicad_pcb` with the
`(title_block …)` section deleted), then parsed and force-resaved by KiCad
10.0.8 so what is committed is KiCad's own serialization:

```text
kicad-cli sch upgrade --force title_block_kicad10.kicad_sch
kicad-cli sch upgrade --force title_block_none_kicad10.kicad_sch
kicad-cli pcb upgrade --force title_block_none_kicad10.kicad_pcb
```

KiCad writes the block directly after `(paper …)`, in the order title, date,
rev, company, comments ascending, omits empty fields, and drops an empty
`(title_block)` entirely; the tools reproduce that layout, so a written file
survives another `upgrade --force` byte-for-byte.
