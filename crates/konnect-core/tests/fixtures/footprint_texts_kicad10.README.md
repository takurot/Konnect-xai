# Footprint with every kind of user text

Used to check that the texts `create_footprint` writes are the ones KiCad reads
(#30, slice P5). The layout was made up for this test: quotes, backslashes, a
line break, parentheses and Japanese; `${REFERENCE}`; rotated and narrow text;
knockout copper text; and text on the back.

| File | What it is |
|---|---|
| `footprint_texts.args.json` | The `create_footprint` arguments, without `output` |
| `footprint_texts_kicad10.kicad_mod` | KiCad's rewrite of the tool's output |

## Provenance

The served `konnect` binary wrote the footprint from the arguments. Headless
KiCad 10.0.8 on macOS 27.2 then rewrote it, exit code 0:

```sh
kicad-cli fp upgrade --force --output up.pretty Conn.pretty
```

The output is unedited. SHA-256 (first 16): `fb3fca787ae2dc14`.

## What it shows

KiCad keeps every text clause. A unit test compares each one in fresh tool
output with this file, and fails when one is removed. The ignored e2e test
`footprint_texts_survive_kicad_upgrade_and_read_right_on_the_back` runs the
upgrade again, places the footprint on a closed board, and has KiCad's DRC
check that the back text is mirrored.
