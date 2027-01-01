# Issue #37: set a pad's net

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "PCB" item "Set a pad's net;
rename a placed footprint in situ". Upstream mixelpixx/Konnect#456 is a design reference
only.

## Premise as found on this fork (a2d61708)

- Rename works: `edit_footprint_fields` with `field: "Reference"` and `text` renames a
  placed footprint, live and in the saved file, and refuses a reference in use (PR #290).
  Only the pad net is missing.
- No tool sets a pad's net without a schematic. `add_net` refuses a KiCad 10 board and
  says to assign a pad in KiCad.
- KiCad 10 writes `(net "GND")` in the pad, after the layer and shape clauses and before
  `pinfunction`, `pintype` and `uuid`. KiCad 9 and older write `(net 1 "GND")` and declare
  the net at the top of the board. A pad without a net has no clause.
- Measured with `kicad-cli pcb upgrade --force` 10.0.8: a net that exists nowhere else
  loads and is kept, with quotes, backslashes, `{slash}` and non-ASCII text. `(net "")` is
  removed.
- In the 17 demo boards, every pad with a net (18248) has a number and a copper layer, and
  none is `np_thru_hole`.

## Decision: `pad` and `net` on `edit_component`

The tool already edits one part of one placed footprint, live first with a checked
closed-file fallback, and has the error model that a pad needs. `edit_footprint_fields`
edits fields, and a pad is not a field.

| Argument | Rule |
|---|---|
| `pad` | pad number, not empty; only with `net` |
| `net` | net name without control characters; `""` disconnects the pad; only with `pad` |
| `create_net` | optional boolean, default false: allow a name that no item of the board has; only with a `net` name |

Neither goes with `value` or `locked`. The result adds `pad`, `net`, `previous_nets`,
`pads_changed` and `net_created` to the footprint summary.

All pads with that number get the net, because KiCad treats them as one pin. Of these, only
pads on a copper layer that are not `np_thru_hole` count. If there is none, the call is
refused.

### Closed file

`plan_pad_net_edit` finds the one footprint and its pads in the parsed text, and replaces,
inserts or deletes only the `(net …)` clause of each. Then it parses the planned text. Every
other board item and every other clause must be equal to before, and each pad must read back
with the requested net. The write is `write_atomic_if_unchanged`.

On a KiCad 9 or older board the net must be declared. If it is not, the call is refused and
names `add_net`, also with `create_net`.

### Live

The checked path of the lock (`footprint_lock.rs`) becomes a shared function: read, refuse
what the API would drop, read again in the commit, stop if the footprint changed, send
KiCad's own message back with one part changed in place, then read back the footprint and the
board text.

- The message is edited as raw protobuf fields. Only the `items` entries that are target pads
  are rewritten, and in them only the field `net`. All other bytes of the footprint, its
  definition, each `Any` and each pad are copied.
- The net is sent by name. To disconnect, the field is left out, as in the schematic sync.
- Pads are compared by net name, with no net equal to an empty one. This is for comparison
  only and holds for every pad, because KiCad may number nets again.
- The board text comparison removes only the `net` clause of the target pads. All their other
  clauses are compared. The closed-file check uses the same comparison.
- KiCad older than 10.0.8 is refused, as for user fields: older versions read nets by code,
  and nothing was measured there.
- KiCad can give the tracks and vias that touch the pad the new net when it takes the
  commit. The two board texts are compared for this, and the result reports the number as
  `copper_net_changes`.

### Results

Checked in this order in both modes: arguments, reference, pad, already done, lock, net,
dropped parts.

| Case | Result |
|---|---|
| all those pads already have the net | `changed: false`, no write, no commit |
| net on no item of the board, without `create_net` | `invalid_argument`, field `net` |
| no such pad, or no copper pad with that number | `invalid_argument`, field `pad` |
| no such reference, or several | `invalid_argument`, field `reference` |
| locked footprint | `plan_blocked` |
| KiCad sends no lock state, or is older than 10.0.8 | `unsupported_capability` |
| live footprint with a part the API would drop | `plan_blocked` |
| live footprint changed before the commit | `stale_target` |
| readback missing or different | `ipc_outcome_unknown` |

## Undecided points and the choice made

- **Unknown net names: refused unless `create_net` is true.** A misspelled name would make
  a new net with one pad and no error. A board without a schematic needs new nets, so
  there is a way in.
- **Locked footprint: refused in both modes.** KiCad reports the pads of a locked footprint
  as locked and would store that as the lock of each pad. `edit_footprint_fields` refuses
  it too. Unlock, edit, lock.
- **Konnect does not edit the copper on the pad.** In the saved file, tracks, vias and zone
  fills keep their net, so the board can have a short or an open connection until they are
  edited. Live, KiCad decides. The result says which, and asks for a zone refill and DRC.
- **The edit is board-only.** "Update PCB from Schematic" puts the schematic's net back. The
  result says so.
- **`pinfunction` and `pintype` stay.** They come from the symbol.
- **One pad number per call.** Same as the tool today.

## Out of scope

Nets of tracks and vias (a separate #37 item), #320, and #327.

## Tests (Red first)

1. Closed file through served calls: set, replace, disconnect and repeat give exact bytes
   (LF, CRLF, KiCad 9 form, adversarial names), pads with the same number, a paste-only pad
   left alone, `get_component_pads` reports the net.
2. Refusals without a write: each row of the table, wrong types at the handler, `pad`
   without `net` and the reverse, with `value` or `locked`, editor lock file present.
3. Live double: one commit that changes only the net and keeps unknown fields of pad,
   definition and footprint; repeat without a commit; new net; a disconnect answered with an
   empty net; locked; no lock state; old KiCad; class block; stale; net not stored; other pad
   changed; a clause of the target pad lost; text without the net; tracks that changed net.
4. The readback check of the planned text refuses each kind of other change.

Outside unit tests: the built server over stdio, then kicad-cli 10.0.8 loads the board,
`pcb upgrade --force` keeps the net, and DRC reports the new connection. The live path needs
a run against the PCB Editor 10.0.8.

## Documents

`tool-directory.md`, `docs/API_MIGRATIONS.md`, the `kicad-pcb` skill, and the `add_net`
refusal text.

## Plan review

One round by a separate architect agent, six findings, all in the text above: KiCad's own net
changes on copper, one meaning for an empty and a missing net, raw edits within the
definition, a version check, a pad comparison that leaves out only the net, and the missing
input rules and order.
