# Pad drill shapes

`pad_drill_shapes_kicad10.kicad_mod` is a footprint written by KiCad's own
footprint writer, used to check that `edit_footprint_pad` and the saved pad
readers handle oval holes and drill offsets the way KiCad stores them (#30,
slice P1a).

## Provenance

A minimal footprint was written by hand in KiCad's older `(version 20240108)`
one-line layout, with four pads:

| Pad | Hand-written clause |
|---|---|
| `1` | `(drill 1 (offset 0.5 0))` |
| `2` | `(drill oval 1 2)` |
| `3` | `(drill oval 1 2 (offset 0 1))` |
| `4` | `(drill 1) (property pad_prop_heatsink)` |

It was then saved by headless KiCad 10.0.8 on macOS 27.2.1, with no GUI:

```sh
kicad-cli fp upgrade --force --output out.pretty in.pretty
```

Exit code 0. The fixture is `out.pretty/PadDrills.kicad_mod`, unedited.
SHA-256 (first 16): `091c171c34e5790e`.

## What it shows

- KiCad keeps all three drill forms and writes the offset nested inside the
  drill clause, on its own line: `(drill 1\n\t\t\t(offset 0.5 0)\n\t\t)`.
- The pad child order is `at size drill property layers remove_unused_layers
  uuid`.
- A pad-level `(offset 0.5 0)` written as a direct pad child, outside
  `drill`, is not KiCad syntax: the same command refused that footprint with
  exit code 2 ("cannot load library"). Readers therefore look for the offset
  only inside `drill`.

## Edited round trip

`pad_drill_shapes_edited_kicad10.kicad_mod` is the P1a upgrade round trip.
The served `konnect` binary (stdio, the project `verify` skill's `drive.py`)
applied three `edit_footprint_pad` calls to a copy of
`pad_drill_shapes_kicad10.kicad_mod`:

| Pad | Call |
|---|---|
| `1` | `drill: 1.2` (round hole with an offset) |
| `3` | `x: 9` (oval hole with an offset) |
| `4` | `shape: "roundrect"` (adds `roundrect_rratio`) |

The written file then went through the same headless command, KiCad 10.0.8 on
macOS 27.2.1:

```sh
kicad-cli fp upgrade --force --output up.pretty Lib.pretty
```

Exit code 0, and the upgraded file is byte-identical to Konnect's output, so
KiCad keeps every edited clause where Konnect wrote it. The fixture is that
upgraded file. SHA-256 (first 16): `af18d1617c9e8d03`.

## Drill on a pad without a hole

Measured for the second P1a review, with the same headless KiCad 10.0.8
command and no fixture kept. A hand-written footprint with
`(pad "1" smd rect … (drill 0.6) (layers …))`, and another with a `connect`
pad carrying the same drill, both upgraded with exit code 0, and KiCad wrote
both pads without `(drill …)`. A `thru_hole` pad in the same file kept its
`(drill 0.6)`. `edit_footprint_pad` therefore refuses `drill` on `smd` and
`connect` pads instead of adding a drill KiCad discards.
