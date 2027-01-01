# Power rows fixture

`power_rows_kicad10.kicad_sch` holds the targets of `batch_add_power_symbol`
(#37 slices B1 and B2, `docs/plans/issue-37-power-symbols.md`): an MCU with
three stacked VSS pins and VSSA beside them, a row of eight capacitors, and a
labelled wire end between two of them. No pin is wired.

## Provenance

Composed by `power_rows_kicad10.build.py` from KiCad 10.0.8's stock
`Device:C`, `MCU_ST_STM32F1:STM32F103C_8-B_Tx` (the definition
`STM32F103C8Tx` extends, with the same pins), `power:GND` and `power:VCC`,
then force-resaved by kicad-cli 10.0.8 next to a `power_rows_kicad10.kicad_pro`
holding `{}`, so each instance path records the project:

```text
python3 -I power_rows_kicad10.build.py \
  /Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols \
  power_rows_kicad10.kicad_sch
kicad-cli sch upgrade --force power_rows_kicad10.kicad_sch
```

What is committed is that Eeschema serialization: `(generator "eeschema")`,
`(version 20260306)`, `(generator_version "10.0")`. A second
`sch upgrade --force` with the same project file changes nothing.

| Item | Placement |
|---|---|
| `U1` `STM32F103C_8-B_Tx` | (101.6, 101.6) |
| `C1` to `C8` `Device:C` | x = 165.1 to 218.44 in steps of 7.62, y = 101.6 |
| wire, label `SIG` | (199.39, 107.95) to (199.39, 115.57), between C5 and C6 |

The wire's upper end is 2.54 mm below the capacitors' lower pins, on the line
a 2.54 mm stub and bar (slice B2) would take.

## The oracle: kicad-cli ERC pin positions

`kicad-cli sch erc --severity-all --format json` (10.0.8, isolated
`KICAD_CONFIG_HOME`) reports each unconnected pin at its endpoint. For the
stacked pins 23, 35 and 47 it reports only pin 23.

| Pin | ERC position | Faces | Rail | Rotation |
|---|---|---|---|---|
| U1.23 (VSS, with 35 and 47) | (101.6, 142.24) | down | GND | 0 |
| U1.8 (VSSA) | (104.14, 142.24) | down | GND | 0 |
| C1.1 | (165.1, 97.79) | up | VCC | 0 |
| C1.2 | (165.1, 105.41) | down | GND | 0 |
| C2.2 | (172.72, 105.41) | down | GND | 0 |
| C3.2 | (180.34, 105.41) | down | GND | 0 |

ERC on the file as committed reports `pin_not_connected` 62 times,
`power_pin_not_driven` 7 times, `pin_not_driven` twice, and `label_dangling`
and `unconnected_wire_endpoint` once each for the `SIG` wire.
