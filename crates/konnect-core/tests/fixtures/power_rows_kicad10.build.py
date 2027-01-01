"""Compose power_rows_kicad10.kicad_sch from stock KiCad 10 symbols.

Usage: python3 -I power_rows_kicad10.build.py <symbols dir> <output .kicad_sch>
The output is then resaved by `kicad-cli sch upgrade --force` next to a
`power_rows_kicad10.kicad_pro` holding `{}`, so KiCad records the project
name in each instance path.
"""
import sys
import uuid

ROOT = "5d0c6f3e-37b1-4c1b-9e0f-000000000037"
MCU = "STM32F103C_8-B_Tx"


def definition(lib_dir, lib, name):
    lines = open(f"{lib_dir}/{lib}.kicad_sym", encoding="utf-8").read().split("\n")
    start = lines.index(f'\t(symbol "{name}"')
    end = lines.index("\t)", start)
    block = lines[start : end + 1]
    block[0] = f'\t\t(symbol "{lib}:{name}"'
    return "\n".join("\t" + line if i else line for i, line in enumerate(block))


def uid(name):
    return str(uuid.uuid5(uuid.NAMESPACE_URL, f"power_rows/{name}"))


def placement(lib_id, reference, value, x, y):
    return (
        f'\t(symbol (lib_id "{lib_id}") (at {x} {y} 0) (unit 1)\n'
        f"\t\t(exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no)\n"
        f'\t\t(uuid "{uid(reference)}")\n'
        f'\t\t(property "Reference" "{reference}" (at {x + 2.54} {y} 0) (effects (font (size 1.27 1.27))))\n'
        f'\t\t(property "Value" "{value}" (at {x + 2.54} {y + 2.54} 0) (effects (font (size 1.27 1.27))))\n'
        f'\t\t(property "Footprint" "" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (hide yes)))\n'
        f'\t\t(property "Datasheet" "" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (hide yes)))\n'
        f'\t\t(instances (project "power_rows_kicad10" (path "/{ROOT}" (reference "{reference}") (unit 1))))\n'
        f"\t)\n"
    )


def main(lib_dir, out):
    defs = [
        definition(lib_dir, "Device", "C"),
        definition(lib_dir, "MCU_ST_STM32F1", MCU),
        definition(lib_dir, "power", "GND"),
        definition(lib_dir, "power", "VCC"),
    ]
    parts = [placement(f"MCU_ST_STM32F1:{MCU}", "U1", MCU, 101.6, 101.6)]
    for n in range(8):
        x = round(165.1 + 7.62 * n, 2)
        parts.append(placement("Device:C", f"C{n + 1}", "100n", x, 101.6))
    # The obstacle: a labelled wire end between C5 and C6, 2.54 mm below their
    # lower pins.
    x = 165.1 + 7.62 * 4 + 3.81
    obstacle = (
        f'\t(wire (pts (xy {x:.2f} 107.95) (xy {x:.2f} 115.57)) (stroke (width 0) (type default)) (uuid "{uid("wire")}"))\n'
        f'\t(label "SIG" (at {x:.2f} 115.57 0) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid "{uid("label")}"))\n'
    )
    text = (
        "(kicad_sch\n\t(version 20250610)\n\t(generator \"eeschema\")\n"
        f'\t(uuid "{ROOT}")\n\t(paper "A4")\n\t(lib_symbols\n'
        + "\n".join(defs)
        + "\n\t)\n"
        + obstacle
        + "".join(parts)
        + '\t(sheet_instances (path "/" (page "1")))\n)\n'
    )
    open(out, "w", encoding="utf-8").write(text)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
