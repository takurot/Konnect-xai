"""Compose power_on_pin_kicad10.kicad_sch from stock KiCad 10 symbols.

Usage: python3 -I power_on_pin_kicad10.build.py <symbols dir> <output .kicad_sch>
The output is then resaved by `kicad-cli sch upgrade --force` next to a
`power_on_pin_kicad10.kicad_pro` holding `{}`, so KiCad records the project
name in each instance path.
"""
import sys
import uuid

ROOT = "5d0c6f3e-37a2-4c1b-9e0f-000000000037"


def definition(lib_dir, lib, name):
    lines = open(f"{lib_dir}/{lib}.kicad_sym", encoding="utf-8").read().split("\n")
    start = lines.index(f'\t(symbol "{name}"')
    end = lines.index("\t)", start)
    block = lines[start : end + 1]
    block[0] = f'\t\t(symbol "{lib}:{name}"'
    return "\n".join("\t" + line if i else line for i, line in enumerate(block))


def placement(lib_id, reference, value, x, y, rot, unit=1, mirror=None):
    mirror = f" (mirror {mirror})" if mirror else ""
    u = str(uuid.uuid5(uuid.NAMESPACE_URL, f"{reference}-{unit}"))
    return (
        f'\t(symbol (lib_id "{lib_id}") (at {x} {y} {rot}){mirror} (unit {unit})\n'
        f"\t\t(exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no)\n"
        f'\t\t(uuid "{u}")\n'
        f'\t\t(property "Reference" "{reference}" (at {x + 2.54} {y} 0) (effects (font (size 1.27 1.27))))\n'
        f'\t\t(property "Value" "{value}" (at {x + 2.54} {y + 2.54} 0) (effects (font (size 1.27 1.27))))\n'
        f'\t\t(property "Footprint" "" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (hide yes)))\n'
        f'\t\t(property "Datasheet" "" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (hide yes)))\n'
        f'\t\t(instances (project "power_on_pin_kicad10" (path "/{ROOT}" (reference "{reference}") (unit {unit}))))\n'
        f"\t)\n"
    )


def main(lib_dir, out):
    defs = [
        definition(lib_dir, "Device", "R"),
        definition(lib_dir, "Amplifier_Operational", "LM2904"),
        definition(lib_dir, "power", "GND"),
        definition(lib_dir, "power", "VCC"),
        definition(lib_dir, "power", "-12V"),
    ]
    parts = [
        placement("Device:R", "R1", "10k", 101.6, 76.2, 0),
        placement("Device:R", "R2", "10k", 127.0, 76.2, 90),
        placement("Device:R", "R3", "10k", 152.4, 76.2, 90, mirror="y"),
        placement("Amplifier_Operational:LM2904", "U1", "LM2904", 101.6, 114.3, 0, unit=1),
        placement("Amplifier_Operational:LM2904", "U1", "LM2904", 127.0, 114.3, 0, unit=3),
        placement("Device:R", "R4", "10k", 149.352, 88.138, 0),
    ]
    text = (
        "(kicad_sch\n\t(version 20250610)\n\t(generator \"eeschema\")\n"
        f'\t(uuid "{ROOT}")\n\t(paper "A4")\n\t(lib_symbols\n'
        + "\n".join(defs)
        + "\n\t)\n"
        + "".join(parts)
        + '\t(sheet_instances (path "/" (page "1")))\n)\n'
    )
    open(out, "w", encoding="utf-8").write(text)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
