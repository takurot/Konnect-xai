# Saved board for the closed-board PCB readers (issue #134)

`saved_reads_kicad10.kicad_pcb` is the saved board that `get_component_list`,
`find_component`, `query_traces`, `get_nets_list` and the file path of
`edit_component` are tested against when KiCad does not hold the board.

## Provenance

Built from `board_source_divergence_kicad10.kicad_pcb` (two
`Resistor_SMD:R_0402` footprints, `R1` = `10k` at (100, 50) and `R2` = `4.7k`
at (110, 50), nets `SAVED_ONLY_A` and `SAVED_ONLY_B`) by appending three
`(segment …)` items and one `(via …)`:

| UUID suffix | Item | From → to | Width | Layer | Net |
|---|---|---|---|---|---|
| `…441` | segment | (99.49, 50) → (99.49, 60) | 0.25 | `F.Cu` | `SAVED_ONLY_A` |
| `…442` | segment | (99.49, 60) → (110.51, 60) | 0.4 | `B.Cu` | `SAVED_ONLY_A` |
| `…443` | segment | (100.51, 50) → (109.49, 50) | 0.3 | `F.Cu` | `SAVED_ONLY_B` |
| `…444` | via | at (99.49, 60), 0.6 / 0.3 | — | `F.Cu`–`B.Cu` | `SAVED_ONLY_A` |

It was then re-serialized by the installed KiCad with

```text
kicad-cli pcb upgrade --force saved_reads_kicad10.kicad_pcb
```

so the committed bytes are pcbnew's own output (KiCad **10.0.8**, macOS
arm64). Nothing was edited after the resave.

## Oracles

Produced by `kicad-cli` 10.0.8 from the committed file; none reads Konnect code.

### Footprints — `pcb export pos --format csv --units mm --side both`

```text
Ref,Val,Package,PosX,PosY,Rot,Side
"R1","10k","R_0402",100.000000,-50.000000,0.000000,top
"R2","4.7k","R_0402",110.000000,-50.000000,0.000000,top
```

The position file flips the Y axis; in board coordinates both parts sit at
Y = 50.

### Nets — `pcb export ipcd356`

```text
317SAVED_ONLY_A     VIA        MD0118PA00X+039169Y-023622X0236Y0000R000 S3
327SAVED_ONLY_A     R1    -1          A01X+039173Y-019685X0236Y0197R000 S2
327SAVED_ONLY_A     R2    -2          A01X+043504Y-019685X0236Y0197R000 S2
327SAVED_ONLY_B     R1    -2          A01X+039567Y-019685X0236Y0197R000 S2
327SAVED_ONLY_B     R2    -1          A01X+043110Y-019685X0236Y0197R000 S2
```

Exactly two nets, `SAVED_ONLY_A` and `SAVED_ONLY_B`, and the via is on
`SAVED_ONLY_A`.
