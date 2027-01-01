# Issue #37: add a rule area (keepout)

Tracker: https://github.com/takurot/Konnect-xai/issues/37, "PCB" item "Rule area
(keepout) tool for boards". Upstream mixelpixx/Konnect#715 is a design reference only.

## Premise as found on this fork (8b71c122)

- `list_zones` and `delete_zone` (#321) already read and delete rule areas. No tool
  creates one.
- `add_zone` makes copper only: one net, one layer.
- KiCad stores a rule area as a `(zone …)` with a `(keepout …)` child: five flags
  (`tracks`, `vias`, `pads`, `copperpour`, `footprints`), each `allowed` or
  `not_allowed`. The IPC message is `Zone` with `RuleAreaSettings`.
- Measured with `kicad-cli pcb drc` 10.0.8 on a probe board, one flag and one layer
  set at a time:
  - tracks, vias, pads and footprints give `items_not_allowed`.
  - A footprint is reported only when the area is on the footprint's own outer layer.
    An area on inner layers alone never stops a footprint.
  - A through via is reported for any copper layer.
  - Pours give no finding. The flag acts when the pours are filled again.
- KiCad writes the layers as full names, `(layers "F.Cu" "In1.Cu")`. Older files may
  hold `*.Cu` and `F&B.Cu`.

## Decision: one tool, `add_rule_area`, in `pcb_board` (16 → 17)

Live first, guarded closed-file fallback, as `add_zone` and `delete_zone` do.

| Argument | Rule |
|---|---|
| `board` | a `.kicad_pcb` with a `kicad_pcb` root |
| `layers` | required, 1 or more different copper layers that the board has |
| `points` | required, 3 or more `{x, y}` in mm; one simple polygon |
| `disallow` | required, 1 or more different values of `tracks`, `vias`, `pads`, `copper_pour`, `footprints` |
| `name` | optional string without control characters |

Code: a new module `tools/pcb_rule_areas.rs`. It uses the board reader of
`pcb_zones.rs` (`BoardText`, `ZoneRecord`, the live read and the busy wait), whose
items become `pub(super)`. Data shape: one `RuleArea` value (`name`, layer set, flag
set, outline in whole nanometres). The request becomes one, and so does each rule area
read from a board, if it can: one with an arc, a hole or several outlines cannot, so it
never equals a request and never blocks one. `*.Cu` and `F&B.Cu` are expanded with the
board's own layers. The duplicate check and both readbacks compare these values. The
comparison ignores the order of layers, the start vertex and the direction of the
outline. Flags are an enum with one table that gives the argument name and the file
token; the schema's `enum` comes from it.

`list_zones` gets one new field, `disallowed`: the forbidden kinds of a rule area,
null for other zones. Without it a caller cannot tell two keepouts apart.

### Before any write

`invalid_argument` naming the field: a missing, empty, duplicated or wrongly typed
value; a layer that is not copper or that the board does not have; `footprints`
without `F.Cu` or `B.Cu`; a coordinate outside KiCad's range; an outline that crosses
itself or has no area. The outline is checked on the rounded nanometre values, since
those are written. A board format older than KiCad 6 (20211014) is refused, because it
has no `pads` and `footprints` flags. The layers are checked against the board that will be changed:
the live text, or the file.

If the board already has an equal rule area, nothing is written and the result says
`already_present: true` with its UUID. A retry after an unclear outcome therefore
makes no second area, if the first one reads back as requested. An equal area that is locked or grouped counts too.

### Live path

Inside one call bound to the document `find_open_board` returns: read the board text,
check, `CreateItems` with a typed `Zone`, read the text again (waiting while KiCad is
busy). KiCad gives the UUID. The new area is found as a rule area whose UUID was not
there before, so nothing depends on the optional item in the response.

| After `CreateItems` | Result |
|---|---|
| exactly one new rule area, equal to the request | success, described from the readback |
| KiCad refused the whole request with an API status | error: not applied |
| any other error in the answer, and the readback shows no new rule area | error: not applied |
| anything else (accepted but missing, different, several new ones, no readback) | `mutation_outcome_uncertain`, with the UUID of every new rule area and the advice to list before a retry |

The readback, not the wording of KiCad's error, proves that nothing was created. A
request that never reached KiCad, and one that KiCad got but did not answer, keep their
existing error classes. Every other result, a lost connection during the readback
included, leaves the live call as a value. An error there could otherwise start a file
edit after KiCad had already made the area.

### Closed-file path

Read, check, insert one `(zone …)` block after the last item in
KiCad's own layout, with the file's line ending. `(placement …)` is left out, since
older versions do not know it and it is off. Formats before KiCad 8 (20240108) get
`tstamp` instead of `uuid`. Parse the planned text: the old items
must be unchanged and the one new item must equal the request. Then
`write_atomic_if_unchanged`. All other bytes stay.

### Response

`uuid`, `rule_area` (the `list_zones` record), `already_present`, `refill_needed`,
`note`, `source`, and for a file edit `fallback_reason` and `warning`.

## Undecided points and the choice made

- **Refill: no.** `refill_needed` is true when the area forbids pours and a copper
  zone uses one of its layers. The old fill then still covers the area, and DRC does not report it,
  so the note says to call `refill_zones`. A refill inside this tool would be a second
  undo step and a second way to fail, and the file path cannot do it. `delete_zone`
  made the same choice.
- **No default for `disallow` or `layers`.** A guess would forbid too little or too
  much without the caller seeing it. All five `allowed` is refused: such an area only
  serves custom rules and is not a keepout.
- **`footprints` on inner layers only: refused,** since KiCad never enforces it. With
  one outer layer it is accepted; only footprints on that side are stopped.
- **Items already inside the area: not refused.** KiCad accepts them and DRC reports
  them. The note says to run DRC.
- **Technical layers: refused.** The tool is for copper keepouts.
- **Locked, priority, hatch: not arguments.** The area is unlocked, with KiCad's
  default hatch.
- **Outline with arcs or holes: no.** Not needed for a keepout; `add_zone` has neither.

## Out of scope

Editing a rule area, placement rule areas (`(placement …)`), rule areas inside
footprints, custom rules, routing around a rule area (Konnect's
Freerouting export already refuses a board with any zone; the tool description says so), and the writer defect #320.

## Tests (Red first), `pcb_rule_areas_tests.rs`

1. Closed file: the KiCad-authored fixture, every old byte kept (LF and CRLF), name
   `a"(zone b\c`, older format, then `list_zones` and `delete_zone` on the new area
   give back the first bytes.
2. Each refusal, with the file bytes unchanged and no `CreateItems` sent.
3. The same call twice, and with the outline started elsewhere or reversed; an area
   that differs in one field is not a duplicate.
4. Live mock: success, busy readback, refusal, item rejection, missing or different
   readback, failed readback (one code path for every kind of
   error, a lost connection included), lock file.
5. Schema and parser accept the same `disallow` values.
6. Builder test in `konnect-ipc`; an ignored live test in `live_kicad_tools.rs`.

Outside unit tests: the built server over stdio, then kicad-cli 10.0.8. The board loads
(`pcb upgrade --force`), each flag gives `items_not_allowed` for the item it forbids and
none when the item is outside, and a refill keeps copper out of the area.

## Documents

`tool-directory.md`, generated counts (`cargo xtask fix-doc-counts`),
`docs/API_MIGRATIONS.md`, the `kicad-pcb` skill.

Live KiCad: the ignored test is run once against the PCB Editor if it can be started.
If not, the PR says that the live path is proven only against a mock.

## Plan review

One round by a separate architect agent, seven findings. Six are in the text above:
results as values after `CreateItems`, areas that cannot be compared, UUIDs in the
uncertain result, older formats, live evidence, and `refill_needed` by layer. One is
solved another way: it asked for a typed "nothing created" error in `konnect-ipc`. The
readback already proves that, for every error text.
