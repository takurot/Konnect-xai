# USB-C receptacle with offset oval slots

Used to check that the oval holes and drill offsets `create_footprint` writes
are the ones KiCad reads (#30, slice P2). The layout was made up for this test:
twelve SMD signal pads, and four plated oval slots whose copper sits 0.1 mm
outward of the hole.

| File | What it is |
|---|---|
| `usb_c_oval_drills.args.json` | The `create_footprint` arguments, without `output` |
| `usb_c_oval_drills_kicad10.kicad_mod` | KiCad's rewrite of the tool's output |
| `usb_c_oval_drills_drc_kicad10.json` | KiCad's DRC report for a board holding only that footprint |

## Provenance

The served `konnect` binary wrote the footprint from the arguments and, with
no KiCad running, `place_component` put it on the board
`usb_c_slots_survive_kicad_upgrade_and_drc` builds
(`crates/konnect/tests/e2e_kicad.rs`). Headless KiCad 10.0.8 on macOS 27.2
then ran, with exit code 0 each:

```sh
kicad-cli fp upgrade --force --output up.pretty Conn.pretty
kicad-cli pcb drc --format json --severity-all -o drc.json usb_c.kicad_pcb
```

Both outputs are unedited. SHA-256 (first 16) of the footprint:
`174b402d6bb959f6`.

## What it shows

- KiCad keeps each `(drill oval W H (offset X Y))`. A unit test compares every
  pad clause of fresh tool output with this file, and fails when one offset is
  removed.
- The DRC report has no violations. With the offsets raised to 0.28 mm the
  same board has four `annular_width` errors, one per slot, so KiCad does apply
  the offset to the copper. The ignored e2e test runs both.

## Measured with no fixture kept

The same `fp upgrade` command on hand-written pads, KiCad 10.0.8:

| Written | KiCad wrote |
|---|---|
| `smd` pad, `(drill (offset -0.8 0))` | the same |
| `smd` pad, `(drill 0.5 (offset 0.1 0.3))` | `(drill (offset 0.1 0.3))` |
| `(drill oval 0.6 0.6)` | `(drill oval 0.6)` |
| `(drill oval 0.6 1.2 (offset 0 0))` | `(drill oval 0.6 1.2)` |
| `smd rect` pad, `(roundrect_rratio 0.3)` | the pad without it |
