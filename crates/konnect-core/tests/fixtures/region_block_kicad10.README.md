# Region block fixture

`region_block_kicad10.kicad_sch` and its child sheet hold the targets of
`move_region` with `include: "all"` (#37, `docs/plans/issue-37-move-region.md`).

Composed by `region_block_kicad10.build.py` from KiCad 10.0.8's stock
`Device:R`, `power:VCC` and `power:GND`, then force-resaved by kicad-cli 10.0.8
next to a `region_block_kicad10.kicad_pro` holding `{}`:

```text
python3 -I region_block_kicad10.build.py \
  /Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols OUT
kicad-cli sch upgrade --force OUT/region_block_child_kicad10.kicad_sch
kicad-cli sch upgrade --force OUT/region_block_kicad10.kicad_sch
```

A rebuild differs only in the symbol pin uuids that kicad-cli generates.

| Where | Items |
|---|---|
| Block, box (90, 60) to (152, 108) | `R1` to `R4`, three power symbols, wires, two junctions, a no-connect, labels `SIG` (with a `Netclass` field), `D0`, `D1`, `D[0..1]`, global `OUT`, hierarchical `HB`, a directive label, a bus with two entries, the child sheet with two pins, a rule area with `dnp yes` over `R4`, and one of each drawing kind |
| Outside | `R9` (joined to the block by the names `SIG` and `VCC`), `R10` on `OTHER`, a bus `E[0..1]`, a rectangle around everything |
| Group `mixed` | `R1` and `R9` |

kicad-cli 10.0.8 netlist: `OUT` holds R1.2, R2.1, R3.2 and R9.2; `VCC` R1.1 and
R9.1; `GND` R2.2, R4.2 and R10.1; `/HB` R4.1; `/OTHER` R10.2; `/D0` and `/D1`
the child's R20. R3.1 is unconnected. Only R4 is DNP.
