# Pad chamfers, fabrication properties and margins

`pad_fab_clauses_kicad10.kicad_mod` is a footprint written by KiCad's own
footprint writer. It shows how KiCad stores the pad clauses `create_footprint`
and `edit_footprint_pad` write (#30, slice P3).

## Provenance

Seven pads were written by hand in one-line layout, format 20260206, with their
clauses out of order. Headless KiCad 10.0.8 on macOS 27.2 then saved them, exit
code 0:

```sh
kicad-cli fp upgrade --force --output out.pretty in.pretty
```

The fixture is unedited. SHA-256 (first 16): `b132376594479868`.

| Pad written | KiCad wrote |
|---|---|
| `1`: `(chamfer bottom_right top_left) (chamfer_ratio 0.25) (roundrect_rratio 0)` | the corners as `top_left bottom_right` |
| `2`: `(chamfer_ratio 0.5) (chamfer top_right)` | `(roundrect_rratio 0.25)` added |
| `3`: the three margins, non-zero | the same |
| `4`: the three margins, zero | the same |
| `5`: `np_thru_hole`, heatsink, a mask margin | the same, with an empty pad number |
| `6`: `connect`, testpoint | the same |
| `7`: `smd`, castellated | the same |

## Measured with no fixture kept

Same command and version, except the DRC and Gerber rows.

| Input | Result |
|---|---|
| `chamfer_ratio` -0.1, 0, 0.7 | kept |
| `(chamfer top_left top_left)` | `(chamfer top_left)` |
| `(chamfer middle)` | exit code 2, library not loaded |
| `smd rect` with a chamfer | `roundrect`, with `(roundrect_rratio 0.25)` |
| each `pad_prop_*` on `smd`, `connect`, `thru_hole`, `np_thru_hole` | kept, 32 of 32 |
| zero margins, format 20240201 or older, or no version | dropped |
| zero margins, format 20240202 or newer | kept |
| `solder_paste_margin_ratio` -2, 2, 1000 | kept |
| `solder_mask_margin` 3000 | 2147.483637 |
| `pcb drc`, chamfer ratio -0.1 | `padstack_invalid`; 0, 0.5 and 0.6 pass |
| `pcb drc`, `castellated`, `mechanical` or `pressfit` on `smd` or `connect`, `bga` on `connect` or `thru_hole`, any property on `np_thru_hole` | `padstack` warning |
| `pcb export gerbers`, 1 x 2 mm pad, paste ratio -0.1, -0.4, -0.5 | paste 0.8 x 1.6, 0.2 x 0.4, none |
