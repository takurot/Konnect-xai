# Library symbol edited in place

Used to check that the properties `edit_library_symbol` writes are the ones
KiCad reads (#30, slice S2). The parts were made up for this test: `Base`, and
`Derived`, which extends it.

| File | What it is |
|---|---|
| `symbol_edit_source.kicad_sym` | The library before the edits, saved by KiCad |
| `symbol_edit.args.json` | The two `edit_library_symbol` calls, without `library_path` |
| `symbol_edit_kicad10.kicad_sym` | KiCad's rewrite of the edited library |
| `symbol_edit_erc_kicad10.json` | KiCad's ERC report for one placed copy of each symbol |

## Provenance

A script wrote the source library, and headless KiCad 10.0.8 on macOS 27.2 saved
it. The served `konnect` binary made the two calls, then placed `Base` as U1 at
(50.8, 50.8) and `Derived` as U2 at (101.6, 50.8) in an empty project whose
`sym-lib-table` names the library `Parts`. KiCad then ran, exit code 0 both
times:

```sh
kicad-cli sym upgrade --force -o up.kicad_sym Parts.kicad_sym
kicad-cli sch erc --format json --severity-all -o erc.json p.kicad_sch
```

Its output is unedited; the report's item descriptions are in the machine's
language (Japanese). SHA-256 (first 16): `4c2cbec3d391ae34` (source),
`703a7c1e555c25cf` (library), `b939b0a4bb6a5e0c` (report).

## What it shows

KiCad keeps every property clause and its order. The report has no
`lib_symbol_mismatch`.

KiCad compares a placed copy with the library symbol after resolving `extends`,
so that finding also shows what a derived symbol takes from its parent. Measured
this way on 10.0.8:

| On the derived symbol | KiCad uses |
|---|---|
| User field absent | The parent's field |
| User field present but empty | The empty field |
| `Footprint`, `Datasheet`, `Description` absent or empty | The parent's value |
| `Datasheet` is `~`, library format 20241209 or older | The parent's value |
| `Datasheet` is `~`, library format 20251024 | `~` |
| `ki_keywords`, `ki_fp_filters` absent | The parent's value |

`kicad-cli sch export bom` cannot show this, because it reads the fields of the
placed part. The ignored e2e test
`edited_symbol_properties_survive_kicad_upgrade_and_erc` runs both commands again
and checks the user field and `Footprint` rows.
