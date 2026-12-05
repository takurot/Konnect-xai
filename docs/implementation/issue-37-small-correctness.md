# Issue #37: small correctness items

Tracker: https://github.com/takurot/Konnect-xai/issues/37 ("Small correctness
items found while checking"). This change covers only those two items.

## 1. `stub_length: 0` places the label on the pin

### Premise as found on this fork (26e20af)

The tracker says `connect_to_net` with `stub_length: 0` writes a zero-length
wire. Since #132 it does not: the schema says `exclusiveMinimum: 0` and the
handler (`opt_positive_f64`) refuses `0` with `invalid_argument`. The defect
class still exists for positive lengths below KiCad's 1 nm resolution:

- `connect_to_net` with `stub_length: 1e-7` passes both guards; both wire
  ends round to the same nanometre, so a zero-length wire is written.
- `batch_connect_to_net` (the only sibling taking `stub_length`) reads it with
  `opt_f64(..).unwrap_or(0.0)`: a sub-nanometre positive value writes a
  zero-length wire per pin; a string such as `"2.54"` is silently treated as
  `0`; a negative value reaching the handler (schema bypassed) draws a stub
  backwards.

No other schematic tool takes a stub or wire-length argument
(`grep stub_length crates/konnect-core/src`).

### Behavior

One parser, `opt_stub_length(args, default)`, is used by both tools:

| Value | Result |
|---|---|
| absent or `null` | the tool's default (`connect_to_net` 2.54, batch 0) |
| non-number, non-finite, negative | `invalid_argument` on `stub_length`, no write |
| positive but `round6` gives 0 (below 1 nm) | `invalid_argument` on `stub_length` ("rounds to zero; pass 0 for a label on the pin"), no write |
| `0` | label on the pin endpoint, no wire |
| otherwise | the rounded value is the stub length |

The parser always returns `round6(v)`, so `-0.0` becomes `0` and the batch
response's `stub_length` reports the rounded value. A bad value in the batch
is one call-level `invalid_argument`, read before the file, with no item
processed (not per-item failures). An upper bound on the stub is out of
scope (it was unbounded before too).

`connect_to_net` schema changes from `exclusiveMinimum: 0` to `minimum: 0`
and its description says 0 places the label on the pin with no wire.

`connect_to_net` with `stub_length: 0`:

- Runs the same net-join check on the degenerate segment `(pin, pin)`:
  an existing label of the same net and kind on the pin's net returns
  `already_connected` with no write; a different name on the pin's net is
  `would_join_nets` unless `allow_join`.
- Writes only the label at the pin endpoint (no wire, no junction), with the
  rotation `direction` resolves to (default `auto`, pointing away from the
  body), using the same writer as the stubbed case. With `0`, `direction`
  only sets the label rotation. In coordinate mode (`pin_x`/`pin_y`) the
  label goes at that point, as a positive stub's start does today.
- Response: `connected`, `direction`, `label`; `wire` is omitted, as
  `batch_connect_to_net` omits it when it draws none. Responses for a
  positive length are unchanged.

`batch_connect_to_net`: only the parser changes; `0` already meant no wire.

### Acceptance

- A1: `connect_to_net` `stub_length: 0` on R1 pin 1 writes exactly one label
  at the pin endpoint; wire and junction counts unchanged; kicad-cli netlist
  puts R1 pin 1 on the net.
- A2: repeating A1 returns `already_connected`, file unchanged.
- A3: A1 on a pin already carrying another label name is `would_join_nets`,
  no write.
- A3b: A1 where a wire of another net passes mid-span over the pin is
  `would_join_nets`, no write.
- A4: `1e-7`, `-1` and `"2.54"` refused naming
  `stub_length` in both tools (handler guard tested directly, not only the
  schema); file byte-identical.
- A5: schema accepts `0` for `connect_to_net`, still refuses negatives.

## 2. Pin-location tools report the placed mirror

### Behavior

`get_schematic_pin_locations` and `batch_get_schematic_pin_locations` (the
batch reuses `pin_locations_for_reference`) add, without changing any
existing field:

- top level (the anchor unit): `mirror_x`, `mirror_y` booleans;
- each `units[]` entry: `mirror_x`, `mirror_y` for that unit's placement.

Names and meaning match `get_schematic_component` (`mirror_x` is KiCad's
`(mirror x)`, `mirror_y` is `(mirror y)`). Values come from
`SymbolInstance::mirror_x/mirror_y`, the flags `pin_transform()` uses, so
they agree with the reported coordinates by construction. Units can differ
in mirror, so the per-unit value is authoritative: the description says to
join a top-level `pins[]` entry to `units[]` on `unit`. `orientation_degrees`
already applies the mirror; pins get no new fields. The top-level anchor
stays the lowest unit, first in file order (unchanged).

### Acceptance

- B1: a symbol placed with `(mirror y)` reports `mirror_y: true`,
  `mirror_x: false` at top level and in its unit; an unmirrored one reports
  both `false`; `(mirror x)` reports `mirror_x: true`.
- B2: a two-unit symbol with only unit 2 mirrored reports that per unit.
- B3: on a hand-written vertical resistor with `(mirror x)` (pins 1 and 2
  swap), labels placed by coordinate (`connect_to_net` `pin_x`/`pin_y` =
  reported `x`/`y`, `stub_length: 0`) put the expected pin on each net in
  the kicad-cli netlist. This is an E2E check through the stdio server: the
  oracle is KiCad's netlist, and Konnect's own readback would be circular.
  The unit tests cover the structural half (B1's pin swap under
  `(mirror x)`). Without kicad-cli, B3 is reported as not verified.

## Out of scope

Mirroring a placed symbol (separate tracker item), changing `direction`
parsing, and live IPC (both tools are file mode only).

## Docs

`docs/API_MIGRATIONS.md`: a new section for both changes, including that
`batch_connect_to_net` now refuses non-number and sub-nanometre values it
used to accept; the #132 and #701 passages that say `connect_to_net` refuses
or differs at `0` get a pointer to the new section.

## Review notes

Spec review adopted: amend old migration passages, omit `wire`, mid-span
foreign-wire test, batch call-level refusal, rounding, coordinate-mode B3.
Not adopted: aligning the anchor tie-break with `get_schematic_component`
(duplicate units of one reference are already an annotation error and the
anchor is unchanged behavior) and adding per-unit `uuid` (outside #37).
