# `routing_kicad10.kicad_pcb`

Board for `list_tracks_and_vias` and `edit_tracks_and_vias` (#37,
`docs/plans/issue-37-bulk-tracks-vias.md`).

Drafted by script, then written by `kicad-cli pcb upgrade --force` (KiCad 10.0.8), so every byte
is KiCad's own layout. Four copper layers; one pad on each of GND, SIG, VCC and the net
`A"(net \é`. UUIDs are `37000000-0000-4000-8000-0000000000NN`:

| NN | Item |
|---|---|
| 01, 02 | GND segments; 01 starts on the pad of P1 |
| 03, 04, 05, 06 | SIG: a segment on the pad of P2, a segment, an arc, a through via |
| 07 | GND via with `(free yes)` |
| 08 | VCC blind via F.Cu to In1.Cu |
| 09 | VCC segment, locked |
| 10 | segment on In1.Cu on the net `A"(net \é` |
| 11 | SIG segment in group `mixed` with a text |
| 12 | SIG segment, the only member of group `solo` |
| 13 | SIG segment in the locked group `fixed`; KiCad wrote `(locked yes)` on it too |
| 14 | SIG segment that touches nothing |
| 15 | SIG segment of a tuning pattern |
| 20 | GND zone on B.Cu with a fill |
| none | teardrop |
