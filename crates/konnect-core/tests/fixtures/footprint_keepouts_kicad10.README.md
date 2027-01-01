# Footprint with keepouts

Used to check that the keepouts `create_footprint` writes are the ones KiCad
reads and enforces (#30, slice P6). The part was made up for this test: an
antenna keepout on every copper layer, a triangle on `F.Cu` only, and an
L-shape on both outer layers.

| File | What it is |
|---|---|
| `footprint_keepouts.args.json` | The `create_footprint` arguments, without `output` |
| `footprint_keepouts_kicad10.kicad_mod` | KiCad's rewrite of the tool's output |
| `footprint_keepouts_drc_kicad10.json` | KiCad's DRC report for a board with that footprint and one track |

## Provenance

The served `konnect` binary wrote the footprint from the arguments, and placed
it at (15, 15), turned 90 degrees, on a closed two-layer board. The board has a
`B.Cu` track from (10, 5) to (20, 5), through the antenna keepout. Headless
KiCad 10.0.8 on macOS 27.2 then ran, exit code 0 both times:

```sh
kicad-cli fp upgrade --force --output up.pretty Conn.pretty
kicad-cli pcb drc --format json --severity-all -o drc.json usb_c.kicad_pcb
```

Both outputs are unedited; the report's item descriptions are in the machine's
language (Japanese). SHA-256 (first 16): `b3f6a94dafcad070` and
`ee1b33e98b15b5f3`.

## What it shows

KiCad keeps every keepout clause. The report has `items_not_allowed` for the
track and no `lib_footprint_mismatch`, so KiCad finds the placed keepouts where
the library puts them. The ignored e2e test
`footprint_keepouts_survive_kicad_upgrade_and_follow_the_footprint` runs both
commands again, and moves the part away from the track and back.
