# Castellated module with a chamfered paddle

Used to check that the chamfers, fabrication properties and solder margins
`create_footprint` writes are the ones KiCad reads (#30, slice P3). The layout
was made up for this test: six castellated edge pads, a chamfered heatsink
paddle with all three margins, and a chamfered and rounded test pad.

| File | What it is |
|---|---|
| `castellated_module.args.json` | The `create_footprint` arguments, without `output` |
| `castellated_module_kicad10.kicad_mod` | KiCad's rewrite of the tool's output |

## Provenance

The served `konnect` binary wrote the footprint from the arguments. Headless
KiCad 10.0.8 on macOS 27.2 then rewrote it, exit code 0:

```sh
kicad-cli fp upgrade --force --output up.pretty Conn.pretty
```

The output is unedited. SHA-256 (first 16): `5eb482f760c1333e`.

## What it shows

KiCad keeps every pad clause. A unit test compares each one in fresh tool
output with this file, and fails when one is removed. The ignored e2e test
`a_castellated_module_survives_kicad_upgrade_and_closed_board_placement` runs
the upgrade again, places the footprint on a closed board, and has KiCad's DRC
check the board.
