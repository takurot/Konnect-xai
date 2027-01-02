# Issue #178: add inner copper to a board that has a stackup

Tracker: https://github.com/takurot/Konnect-xai/issues/178. Upstream mixelpixx/Konnect#716 is the
decision this work departs from.

## Decision

Upstream #716 chose no closed-file stackup writer: it would duplicate KiCad's own parser and
writer, a stackup that disagrees with the layer table corrupts silently, and the code has to be
retired when KiCad implements `UpdateBoardStackup` (kicad/code/kicad#25384). This fork goes ahead
with one narrow exception, approved by the operator on 2027-01-02, on these conditions:

1. `add_layer` only. No general stackup editing.
2. The layer table and the stackup are written in one atomic revision-checked edit, and the edit is
   refused unless the two agree when re-read.
3. The caller supplies the dielectric values and the copper thickness of both new layers. Nothing
   has a default. A missing value is refused.
4. `(general (thickness))` becomes the total of the new stackup. The answer gives the old and new.

What we accept: a small reader and writer of KiCad's `(stackup …)` format to maintain until KiCad
has the setter. Condition 2 is what covers the silent-corruption risk.

## Measured with kicad-cli 10.0.8

On copies of the `ecc83-pp` demo (2 copper layers, stackup, `F.Cu` renamed `top_cu`), with
`pcb upgrade --force` and then `pcb export gerbers`:

| File | After the re-save | Gerber job file |
|---|---|---|
| 4 copper, 4-layer stackup | 4 copper, every stackup value as written | every thickness |
| 2 copper, 4-layer stackup | `In1.Cu`/`In2.Cu` become `dielectric 2`/`4`, exit 0 | no thickness at all |
| stackup lists `F.SilkS`, layer table does not | `F.SilkS` becomes `dielectric 1`, exit 0 | no thickness at all |
| mask entry without `(thickness)` | KiCad fills in its default, 0.01 | 0.01 |

- A board of 2147.4 mm still keeps every value.
- A user name on a layer does not change the name in the stackup.
- KiCad rounds a thickness to 1 nm. It keeps εr 4.123456789, tan δ 0.0000001 and a material with
  quotes and non-ASCII text. The job file rounds a thickness to 0.1 µm.
- In all 15 demo boards with a stackup (2 to 12 or more copper layers) the stackup lists exactly
  the copper, mask, paste and silkscreen layers of the layer table, in one fixed order, with one
  `dielectric N` between each two copper layers, numbered from the top.

## Behaviour

New optional argument of `add_layer`:

```
stackup: {
  dielectrics: [ {type: core|prepreg, thickness_mm, material, epsilon_r, loss_tangent} × 3 ],
  copper_thickness_mm: [upper new layer, lower new layer]
}
```

The new pair goes in front of `B.Cu`. The gap between the last copper layer and `B.Cu` therefore
becomes three gaps, and the caller describes all three, from the top. The old dielectric there is
replaced and its text is returned as `replaced_dielectric`. Keeping it would be a hidden
default: a 1.51 mm core would sit between `F.Cu` and `In1.Cu`, and the board would grow to about
twice its thickness, with no tool to correct it. No other stackup entry changes.

Limits, stated in the tool's documentation:

- On 4 → 6 layers the dielectrics above the split gap stay. If the board must keep its thickness,
  they usually have to change too, in Board Setup. The answer gives the new total.
- Each new gap is one ply, without a color. A replaced gap with sub-layers (`addsublayer`) or a
  color is not copied. `replaced_dielectric` holds its text.

The answer adds `board_thickness_mm: {old, new}`, `inserted_stackup` and `replaced_dielectric`.

Refusals, all before any write:

| Case | Result |
|---|---|
| board has a stackup, inner copper, no `stackup` argument | `invalid_argument` on `stackup`, naming the values needed |
| a value missing, malformed or unknown | `invalid_argument` naming it, as `stackup.dielectrics[1].material` |
| a thickness ≤ 0 after rounding to 1 nm or above 2147.48 mm, KiCad's limit; εr < 1; tan δ < 0; material empty or "Not specified" | `invalid_argument` |
| `stackup` given for a board without one, or for a layer that is not inner copper | `invalid_argument`: it would be ignored |
| the new total is above 2147.48 mm | refused |
| stackup and layer table disagree before the edit | refused, both lists named |
| another copper, mask or dielectric entry, or one of its plies, has no thickness above 0; no `(general (thickness))` | refused: the total would be a guess |
| a ply of the old dielectric has a locked thickness | refused: unlock it in Board Setup |
| mask, paste or silkscreen on a board with a stackup | refused as before |
| the edited text does not read back as planned | refused |

Board total: every copper, mask and dielectric entry, a dielectric with all its sub-layers, which
is how KiCad sums it.

## Implementation

- `tools/add_layer_stackup.rs`: argument parsing, the agreement check, the edit plan and its
  read-back. `handle_add_layer` merges these edits with the layer-table edit and makes one
  `write_atomic_if_unchanged` call.
- Agreement is one comparison: the list of names that the layer table implies against the list
  the stackup has. It runs on the old text and on the new.
- The description of `add_layer`, `board_stackup.rs` header and hint, ROADMAP, `tool-directory.md`, `API_MIGRATIONS.md`.

## Tests

- Unit: the written file for 2 → 4 and 4 → 6 layers; each refusal leaves the file byte-identical;
  a read-back that differs is refused.
- E2E with real kicad-cli (`e2e_kicad`): a demo 2-layer board with a stackup, `add_layer`,
  `pcb upgrade --force`, then layer count, stackup and thickness as written, and every thickness in
  the Gerber job file. Then 4 → 6 on the same board with a two-ply dielectric kept. Control: the layer table alone loses them.

Not covered: the PCB Editor itself. A board open in KiCad is refused as before.

## Spec review

A separate reviewer found no wrong reading of the format and agreed with the three gaps. Taken:
the 4 → 6 limit, the thickness and lock rules for plies, the 4 → 6 tests, the tool description.
Not taken: a list of plies per gap and a color field. Both go towards general stackup editing,
which condition 1 excludes. The limits are documented and the replaced text is returned.
