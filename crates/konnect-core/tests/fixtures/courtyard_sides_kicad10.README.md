# DRC of front and back courtyards

Used to check that KiCad treats the courtyard layers `create_footprint` picks
as front and back (#30, slice P4).

`courtyard_sides_drc_kicad10.json` is KiCad's DRC report for the board the
ignored e2e test `back_side_courtyards_collide_only_on_the_back` builds
(`crates/konnect/tests/e2e_kicad.rs`) with the served `konnect` binary and no
KiCad running:

| Part | Pad copper | At (mm) |
|---|---|---|
| U1, U2 | `B.Cu` | (8, 8) and (9.3, 8) |
| U3 | `F.Cu` | (20, 20) |
| U4 | `B.Cu` | (20, 20) |

Every part has one 1 mm pad and a 1.5 mm courtyard. Headless KiCad 10.0.8 on
macOS 27.2 then ran, exit code 0:

```sh
kicad-cli pcb drc --format json --severity-all -o drc.json usb_c.kicad_pcb
```

The report is unedited; its item descriptions are in the machine's language
(Japanese). SHA-256 (first 16): `3a367a7e8058fadf`.

It has one violation, `courtyards_overlap` between U1 and U2. With every
courtyard on `F.CrtYd`, as before this slice, KiCad reported a second one
between U3 and U4.
