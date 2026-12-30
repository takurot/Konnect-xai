# Power symbol on a pin fixture

`power_on_pin_kicad10.kicad_sch` holds the targets of `add_power_symbol`'s pin
anchor (#37 slice A2, `docs/plans/issue-37-power-symbols.md`): pins facing
each way, a mirrored resistor, a dual op-amp whose power unit is placed apart
from its first unit, and an off-grid pin. Nothing is wired.

## Provenance

Composed by `power_on_pin_kicad10.build.py` from KiCad 10.0.8's stock
`Device:R`, `Amplifier_Operational:LM2904` (the definition `LM358` extends,
with the same pins), `power:GND`, `power:VCC` and `power:-12V`, then
force-resaved by kicad-cli 10.0.8 next to a `power_on_pin_kicad10.kicad_pro`
holding `{}`, so each instance path records the project:

```text
python3 -I power_on_pin_kicad10.build.py \
  /Applications/KiCad/KiCad.app/Contents/SharedSupport/symbols \
  power_on_pin_kicad10.kicad_sch
kicad-cli sch upgrade --force power_on_pin_kicad10.kicad_sch
```

What is committed is that Eeschema serialization: `(generator "eeschema")`,
`(version 20260306)`, `(generator_version "10.0")`. A second
`sch upgrade --force` with the same project file changes nothing.

| Item | Placement |
|---|---|
| `R1` `Device:R` | (101.6, 76.2) |
| `R2` `Device:R` | (127, 76.2), rotated 90 |
| `R3` `Device:R` | (152.4, 76.2), rotated 90, mirrored about Y |
| `U1` unit 1 `LM2904` | (101.6, 114.3) |
| `U1` unit 3 `LM2904` (power) | (127, 114.3) |
| `R4` `Device:R` | (149.352, 88.138), off grid |

## The oracle: kicad-cli ERC pin positions

`kicad-cli sch erc --severity-all --format json` (10.0.8, isolated
`KICAD_CONFIG_HOME`) reports each unconnected pin at its endpoint. The
facing is the pin's outward direction. The rotation is what the orientation
rule gives a symbol whose stock pin angle is 270 (GND) or 90 (VCC, -12V);
the SVG check in the PR confirms that each rendered body points away from
its part.

| Pin | ERC position | Faces | Rail | Rotation |
|---|---|---|---|---|
| R1.1 | (101.6, 72.39) | up | VCC | 0 |
| R1.2 | (101.6, 80.01) | down | GND | 0 |
| R2.1 | (123.19, 76.2) | left | GND | 270 |
| R2.2 | (130.81, 76.2) | right | VCC | 270 |
| R3.1 | (156.21, 76.2) | right | -12V | 270 |
| R3.2 | (148.59, 76.2) | left | -12V | 90 |
| U1.8 | (124.46, 106.68) | up | VCC | 0 (GND: 180) |
| U1.4 | (124.46, 121.92) | down | GND | 0 |
| R4.1 | (149.352, 84.328) | up | VCC | 0 |

ERC on the file as committed also reports `pin_not_connected` on every pin,
`pin_not_driven` on U1 pins 2 and 3, `power_pin_not_driven` on U1 pins 4 and
8, `missing_input_pin` and `missing_unit` for U1 (unit 2 is not placed), and
`endpoint_off_grid` for R4.
