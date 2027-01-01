# Symbol with every property and hidden pins

Used to check that the properties and hidden pins `create_symbol` writes are
the ones KiCad reads (#30, slice S1). The part was made up for this test: three
user fields, two footprint filters, a hidden ground stacked on the visible one,
a hidden `power_in` pin and a hidden `no_connect` pin.

| File | What it is |
|---|---|
| `symbol_properties.args.json` | The `create_symbol` arguments, without `library_path` |
| `symbol_properties_kicad10.kicad_sym` | KiCad's rewrite of the tool's output |
| `symbol_properties_erc_kicad10.json` | KiCad's ERC report for two placed copies |

## Provenance

The served `konnect` binary wrote the library from the arguments and placed the
symbol as U1 at (50.8, 50.8) and U2 at (101.6, 50.8) in an empty project, whose
`sym-lib-table` names the library `Parts`. Headless KiCad 10.0.8 on macOS 27.2
then ran, exit code 0 both times:

```sh
kicad-cli sym upgrade --force -o up.kicad_sym Parts.kicad_sym
kicad-cli sch erc --format json --severity-all -o erc.json p.kicad_sch
```

Both outputs are unedited; the report's item descriptions are in the machine's
language (Japanese). SHA-256 (first 16): `75358ffdde261145` (library),
`6acf5d24a0898be6` (report).

## What it shows

KiCad keeps every property and pin clause. The report has the findings of
unwired pins and no `lib_symbol_mismatch`. Changing a field, the keywords, the
filters or the footprint in the library adds that finding for both copies.
Showing a hidden pin does not, so the upgrade comparison is what covers `hide`.

The ignored e2e test
`symbol_properties_and_hidden_pins_survive_kicad_upgrade_and_erc` runs both
commands again, with a control for each.
