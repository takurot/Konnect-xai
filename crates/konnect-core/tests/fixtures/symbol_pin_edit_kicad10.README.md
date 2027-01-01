# Library symbol pins edited in place

Used to check that the pins `edit_library_symbol` writes are the ones KiCad
reads (#30, slice S3). The parts were made up for this test: `Dual` has two
units that both show the supply pins, `Solo` has one unit, and `DualX` and
`SoloX` extend them.

| File | What it is |
|---|---|
| `symbol_pin_edit_source.kicad_sym` | The library before the edits, saved by KiCad |
| `symbol_pin_edit.args.json` | The two `edit_library_symbol` calls, without `library_path` |
| `symbol_pin_edit_kicad10.kicad_sym` | KiCad's rewrite of the edited library |
| `symbol_pin_edit_erc_kicad10.json` | KiCad's ERC report after the placed parts were refreshed |

## Provenance

A script wrote the source library, and headless KiCad 10.0.8 on macOS 27.2.1
saved it. In an empty project whose `sym-lib-table` names the library `Parts`,
the served `konnect` binary placed both units of `Dual` as U1 at x 50.8 and 88.9,
`DualX` as U2 at 127, `Solo` as U3 at 165.1 and `SoloX` as U4 at 203.2, all at
y 50.8. It then made the two calls and ran `update_symbols_from_library` with
`allow_pin_moves`. KiCad then ran, exit code 0 both times:

```sh
kicad-cli sym upgrade --force -o up.kicad_sym Parts.kicad_sym
kicad-cli sch erc --format json --severity-all -o erc.json p.kicad_sch
```

Its output is unedited; the report's item descriptions are in the machine's
language (Japanese). SHA-256 (first 16): `f2cd4b4a88d99894` (source), `a650c66760adf876` (library),
`ad8a46aa2c203f70` (report).

## What it shows

KiCad keeps every edited pin clause, and sorts the pins of a unit by number. The
report has no `lib_symbol_mismatch`. Measured on 10.0.8:

| Case | KiCad |
|---|---|
| Space in a pin name or number | Reads it as `_` |
| `~` as a pin name | Unnamed in format 20241209 and older, the text `~` in 20251024 |
| Bare `hide` in a pin | Hidden, in formats 20231120, 20241209 and 20251024 |
| Pin angle 45, 360 or -90, or none | Cannot load the library |
| Position or length finer than 0.0001 mm | Rounds it |
| Placed copy differs in a pin's position or number, one-unit symbol | `lib_symbol_mismatch` |
| Placed copy differs in a pin's name or type only | No finding |
| Placed copy of a symbol with two units differs | No finding |

So the mismatch count covers `Solo` and `SoloX`, and the `sym upgrade`
comparison covers the rest. The ignored e2e test
`edited_symbol_pins_survive_kicad_upgrade_and_erc` runs both commands again.
