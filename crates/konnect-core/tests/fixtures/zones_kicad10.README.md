# `zones_kicad10.kicad_pcb`

Board for `list_zones` and `delete_zone` (#37, `docs/plans/issue-37-delete-zone.md`).

Drafted by script, then written by `kicad-cli pcb upgrade --force` (KiCad 10.0.8),
so every byte is KiCad's own layout. It is not filled. UUIDs are
`37000000-0000-4000-8000-0000000000NN`:

| NN | Zone |
|---|---|
| 01 | `gnd pour`, GND, F.Cu |
| 02 | unnamed, GND, B.Cu, priority 2 |
| 03 | rule area `antenna`, in group `rf` with a text |
| 04 | rule area `alone`, the only member of group `solo` |
| 05 | SIG, locked |
| none | teardrop; KiCad 10 writes no UUID for it |
| 07 | F.SilkS, name `logo "(zone\` |
| 08 | rule area in the locked group `fixed`; KiCad wrote `(locked yes)` on the zone too |
