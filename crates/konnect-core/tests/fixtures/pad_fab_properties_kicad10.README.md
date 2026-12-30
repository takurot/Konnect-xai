# Pad fabrication properties

`pad_fab_properties_kicad10.kicad_mod` is a footprint written by KiCad's own
footprint writer, used to check that `PadSpec::from_sexp` reads every pad
fabrication property KiCad 10 keeps (#30, slice P1c).

## Provenance

A minimal footprint was written by hand in the `(version 20260206)` layout,
with eight `thru_hole circle` pads, `(drill 1)` and
`(layers "*.Cu" "*.Mask")`, each carrying one property:

| Pad | Hand-written clause |
|---|---|
| `1` | `(property pad_prop_bga)` |
| `2` | `(property pad_prop_fiducial_glob)` |
| `3` | `(property pad_prop_fiducial_loc)` |
| `4` | `(property pad_prop_testpoint)` |
| `5` | `(property pad_prop_heatsink)` |
| `6` | `(property pad_prop_castellated)` |
| `7` | `(property pad_prop_mechanical)` |
| `8` | `(property pad_prop_pressfit)` |

It was then saved by headless KiCad 10.0.8 on macOS 27.2.1, with no GUI and
an isolated `KICAD_CONFIG_HOME` under `~/.cache`:

```sh
kicad-cli fp upgrade --force --output out2.pretty in2.pretty
```

Exit code 0. The fixture is `out2.pretty/PadFabProperties.kicad_mod`,
unedited. SHA-256 (first 16): `cedd6543a0bc37ea`.

## What it shows

- KiCad keeps all eight tokens, `pad_prop_pressfit` included.
- In a separate one-pad footprint run through the same command,
  `(property pad_prop_bogus)` was dropped: KiCad wrote the pad without a
  `property` clause. No fixture was kept for it.
- Only `thru_hole circle` pads were tried. Whether KiCad keeps each property
  on `smd` or `np_thru_hole` pads is not measured here.

## Absent ratios

Measured in the same session, no fixture kept. A hand-written
`(pad "1" smd roundrect …)` with no `roundrect_rratio` was written back with
`(roundrect_rratio 0.25)`, and a `roundrect` pad with `(chamfer top_left)` and
no `chamfer_ratio` was written back with `(roundrect_rratio 0.25)
(chamfer_ratio 0.2) (chamfer top_left)`. An absent ratio is therefore not 0,
and the saved pad readers report it as `null`.
