# Konnect MCP API migrations

Konnect's tool schemas are public API. This file records intentional argument
removals and the supported replacement workflow.

## Unreleased: pad solder margins on an open board (#312)

`place_component`, `place_component_array`, `duplicate_component`,
`add_mounting_hole`, `update_pcb_from_schematic`,
`update_footprints_from_library` and `repair_corrupted_footprints` carry a
library pad's `solder_mask_margin`, `solder_paste_margin` and
`solder_paste_margin_ratio` to the board open in KiCad. Before, they refused
the footprint. Measured on KiCad 10.0.8.

- A zero margin stays an override, and a pad without one follows the footprint
  and the board. In a library file older than format 20240202 zero means no
  override, as in KiCad.
- The margins and drill offsets are read back after the commit. A difference is
  `ipc_outcome_unknown` with `retry_safe: false`, naming the pad and the clause.
- A refresh or a repair gives the pad the library's margins, as it does its size
  and shape. A margin set by hand on that pad is replaced, or removed when the
  library has none.
- `repair_corrupted_footprints` mirrors the library for a part on the back of the
  board. Before, it put that part's pads and drawings on the front layers, and
  refused a pad with a drill offset. A corrupted part whose reference another
  part on the board has is now refused as `ambiguous_reference`.
- `property`, `zone_connect` and the other pad clauses the live path cannot carry
  are still refused by name. So is a margin on the footprint itself, except in
  `repair_corrupted_footprints`, which as before keeps what the board part has
  and does not report the library's.

## Unreleased: `add_layer` adds inner copper to a board with a stackup (#178)

`add_layer` takes an optional `stackup` object. Before, inner copper on a board that defines a
stackup was always refused. Calls for other layers and boards do not change.

- `dielectrics` has the three dielectrics from the last copper layer above `B.Cu` down to `B.Cu`,
  each with `type` (`core` or `prepreg`), `thickness_mm`, `material`, `epsilon_r` and
  `loss_tangent`. `copper_thickness_mm` has the two new copper layers. All values are required:
  they come from the fabricator. A missing one is `invalid_argument`, naming it.
- The dielectric in the gap that the pair splits is replaced. `replaced_dielectric` returns its
  text. The other entries stay, so from 4 to 6 layers the board gets thicker unless you also
  change them in Board Setup.
- `(general (thickness))` becomes the total of the new stackup. `board_thickness_mm` has `old`
  and `new`.
- A board whose stackup does not match its layer table, or has an entry without a thickness, is
  refused. So is a split dielectric with a locked thickness.
- `stackup` is refused where it would be ignored.
- Mask, paste and silkscreen layers are still refused on a board with a stackup.

## Unreleased: edit many tracks and vias in one transaction (#37)

Two new tools in `pcb_routing`. No existing tool changes.

- `list_tracks_and_vias` lists segments, arcs and vias with their UUIDs, and the
  `routing_revision` of the board.
- `edit_tracks_and_vias` takes that revision as `expected_routing_revision`, and `add_tracks`,
  `add_vias`, `delete` and `set_net` in any combination, at most 2000 items. All of it is done
  or the call is an error. Use it to delete a via or an arc.

Behaviour to know:

- Any change of a track or via makes the revision stale, a repeated call too. A success returns
  the next revision.
- A locked item, a member of a locked group or tuning pattern, and a net that the board does
  not have refuse the whole call.
- On an open board it needs KiCad 10.0.8. KiCad puts copper that is connected to a pad, also
  through other copper, on the net of that pad. The edit is then reversed and refused as
  `plan_blocked`, which leaves two undo steps. If the result cannot be proved or reversed, it
  is `mutation_outcome_uncertain`.
- In the saved file the result is not seen by KiCad, so it warns about pads and teardrops.
- Clearance is not checked. Refill the zones and run DRC.

## Unreleased: board outlines of any shape (#37)

New tool `add_board_outline_path` in `pcb_board`. It takes `points`, 2 to 1000 corners
`{x, y}` in order, and joins the last one to the first. `arc_through: {x, y}` in a corner
makes the edge to the next corner an arc through that point. It works on the board open in
KiCad, and edits the saved file only when no live KiCad holds the board.

- Refused as `invalid_argument` on `points`, naming the edge: a contour that crosses itself
  or comes closer than 0.01 mm to itself, a shorter edge, two edges less than 1 degree
  apart at their corner, and an arc whose centre or radius is beyond KiCad's range of
  2147.48 mm. KiCad's DRC accepts such an arc, but its Gerber is wrong.
- Any shape on `Edge.Cuts` other than exactly this outline is refused as `plan_blocked`.
  Delete the old shapes with `delete_graphics` first. `add_board_outline` still appends.
- A repeated call writes nothing and returns `already_present: true`.
- The stored middle point of an arc is its true middle, not the point given.
- `footprints_with_edge_cuts` names the footprints that draw on `Edge.Cuts` themselves. They
  are not checked against the outline: run DRC.
- A board saved by KiCad 7 or older is refused. Save it in a current KiCad first.

## Unreleased: edit a library symbol's pins (#30)

`edit_library_symbol` takes `pins`, alone or with the property arguments below. Each
entry selects one pin as it is now by `number`, and by `unit`, `body_style` or `name`
where the number repeats. Its `set` holds any of `number`, `name`, `type`, `style`,
`x`, `y`, `angle`, `length` and `hide`, with the words of `create_symbol`.

- The whole call is checked first, together with its property edits, and written once
  or refused with every reason. A repeated call writes nothing.
- A selector that names no pin or several is refused, listing the candidates.
- A symbol that extends another is refused with a reason that starts with
  `not_own_pins`, which names the symbol to edit.
- A number that another pin drawn with this one has is refused, unless the symbol
  allows duplicate numbers as jumpers.
- A call that would change the pins again when repeated is refused, such as one that
  swaps the numbers of two pins. Swap their names and types instead.
- KiCad reads a space in a pin name or number as `_`, and stores lengths to 0.0001 mm.
  The tool writes and reports those values. `~` or an empty name leaves a pin unnamed.
- `x` and `y` are written as given, and the body does not follow.

The response has four more keys. `changed_pins` has each pin as the file now holds it,
with its old values in `was`, and `same_point_as` when it was moved onto other pins.
`unchanged_pins` has the pins that already were as asked. `moved_pins` has the numbers
of pins with a new position or number, for which `update_symbols_from_library` needs
`allow_pin_moves: true`. `pins_shared_with` names the symbols that extend this one and
so changed with it. All four are empty without pin edits.

## Unreleased: set a pad's net (#37)

`edit_component` takes `pad` and `net` together, and an optional boolean `create_net`. Every
copper pad of the footprint with that number gets the net; an empty `net` disconnects them.
It works on the board open in KiCad 10.0.8 or newer, and edits the saved file only when no
live KiCad holds the board.

- A net that no item of the board has is refused as `invalid_argument` unless `create_net` is
  true, because a misspelled name would make a new net. A board of KiCad 9 or older must
  declare the net first: use `add_net`.
- `pad` and `net` with `value` or `locked` are refused as `invalid_argument`. Make separate
  calls.
- A locked footprint is refused as `plan_blocked`. So is, on an open board, a footprint with a
  part that KiCad's API would delete.
- `previous_nets` names the nets that the pads had, with an empty name for no net and
  null for a clause that Konnect cannot read.
- The tracks, vias and zone fills on the pad keep their net. Check them, refill the zones and
  run DRC.
- "Update PCB from Schematic" puts the schematic's net back.

To rename a placed footprint, use `edit_footprint_fields` with `field: "Reference"` and
`text`.

## Unreleased: edit a library symbol's properties (#30)

New tool `edit_library_symbol` in `library`. It takes `library_path` and
`symbol_name`, and at least one of:

- `properties`, an object with any of `footprint`, `datasheet`, `description`,
  `keywords`, `fp_filters` and `fields`, as in `create_symbol`. Omitted ones stay
  as they are, and an empty value clears one.
- `remove_fields`, a list of user fields to delete.
- `rename_fields`, user fields to rename as `{old: new}`.

Field names follow the rules of `edit_schematic_component`. Every operation is
checked before anything is written, and `plan_blocked` lists every reason. A
repeated call writes nothing and returns `changed: false`.

On a symbol that extends another:

- Only the named symbol changes. Removing or renaming a field it only inherits is
  refused, with a reason that starts with `not_own_field`. That includes repeating
  a call that removed the symbol's own copy of a field its parent also has.
- KiCad shows the parent's value where a derived symbol has no user field of that
  name, or an empty footprint, datasheet, description, keywords or filters.
  `inherited_fields` lists the edited properties that now show a parent's value.
- `derived_symbols` lists the symbols that extend the edited one and keep their own
  copy of an edited property.

Parts already on a schematic do not change. `update_symbols_from_library` refreshes
their definition, and `edit_schematic_component` sets their fields.

## Unreleased: set or clear a footprint lock (#37)

`edit_component` takes an optional boolean `locked`: `true` locks the footprint, `false`
unlocks it. It works on the board open in KiCad, and edits the saved file only when no
live KiCad holds the board.

- `locked` and `value` in one call are refused as `invalid_argument`. Make two calls.
- On an open board, `plan_blocked` means that KiCad's API would delete a part of the
  footprint: a component class, a point, a variant, or the units before KiCad 10.0.8.
  Close the board and call again, or set the lock in KiCad. `stale_target` means that the
  footprint changed during the call. Neither writes anything.
- `ipc_outcome_unknown` means KiCad may have changed the lock. Read the footprint before
  you retry.
- The move, rotate, flip, placement and delete tools still do not check the lock.

Changed results:

- `find_component`, `get_component_list` and `edit_component` report `locked`. It is null
  when KiCad sends no lock state.
- `(locked)` and `(locked true)` in a board file now count as locked, as in KiCad. KiCad
  reads these forms but never writes them. The placement planners hold such a footprint,
  and `edit_footprint_fields` refuses it.

## Unreleased: footprint keepouts (#30)

`create_footprint` takes `keepouts`, a list of rule areas. Each has `layers`
(copper layer names, or `*.Cu` for all of them), `points` (a polygon that does
not cross or touch itself) and `disallow` (one or more of `tracks`, `vias`,
`pads`, `copper_pour` and `footprints`). The response adds `keepout_count`.

- `footprints` needs `F.Cu` or `B.Cu` in `layers`, since KiCad never checks it
  on inner layers alone.
- Live placement still refuses a footprint with a keepout by name.

Changed results, for every footprint with a zone, such as KiCad's own
`ESP32-WROOM-32`:

- Closed-board placement writes the zone's corners as board positions, which is
  how KiCad reads them. Before, it copied the library's, so the keepout was near
  the board's origin instead of at the part.
- Closed-board moves and rotations carry the zone with the footprint. Before, it
  stayed behind.
- Both refuse a zone corner that would leave KiCad's board range.
- A part placed by an earlier version keeps its misplaced keepout, and a move
  does not repair it. Update it from its library in KiCad, or delete and place it
  again.

## Unreleased: add a rule area (#37)

New tool `add_rule_area` in `pcb_board`. It takes `board`, `layers`, `points` and
`disallow`, all required, and an optional `name`. `disallow` lists one or more of
`tracks`, `vias`, `pads`, `copper_pour` and `footprints`. There is no default.

- It works on the board open in KiCad, and edits the saved file only when no live
  KiCad holds the board.
- `footprints` needs `F.Cu` or `B.Cu` in `layers`, because KiCad checks a footprint
  only against an area on the footprint's own side.
- A call that repeats an existing area writes nothing and returns its UUID with
  `already_present: true`.
- Pours are not refilled. `refill_needed: true` means that old copper may still cover
  the area. Refill before DRC or export.
- `mutation_outcome_uncertain` means KiCad may have added an area. List the live zones
  before you retry.

Changed results:

- `list_zones` and `delete_zone` add `disallowed` to each zone: what a rule area
  forbids, or null.
- `add_zone` and `add_copper_pour` now refuse a missing `points` or an outline with
  fewer than 3 vertices as `invalid_argument`, with new wording. Before, the error had
  no kind.

## Unreleased: symbol properties and hidden pins (#30)

`create_symbol` takes these new arguments:

- `footprint` as `Nickname:Footprint`, `description`, `keywords`, and
  `fp_filters`, an array of footprint name patterns without whitespace.
- `fields`, user fields as `{name: value}`, written hidden. Names follow the
  rules of `rename_fields`: no mandatory field, `DNP`, `ki_*` name or control
  character, and no two names that differ only in case.
- `hide` on each pin. KiCad joins a hidden `power_in` pin to the global net
  named after the pin, without a wire.

The response adds `properties`, as stored, and `hidden_pins`, a list of pin
numbers. `get_symbol_info` adds `hide` to each pin.

Changed results:

- These are refused with `invalid_argument` instead of falling back to a
  default. The MCP input schema already refused the wrong types, so only direct
  handler calls change for them: a `value`, `datasheet` or `glyph` that is not
  a string, a `show_pin_names` or `show_pin_numbers` that is not a boolean, and
  a pin `x`, `y`, `angle`, `length` or `style` of the wrong type or value.
- A control character, such as a line break, is refused in `name`,
  `reference_prefix`, `value`, `datasheet` and a pin's `name` or `number`.
- `power_pins` may place a hidden pin on a visible pin of the same name, and
  the automatic layouts keep the two together. Two visible pins at one point
  are still refused.
- A gate glyph with supplies of more than two names is drawn as a rectangle,
  with a warning. Before, the third supply landed on the first, which connected
  them.
- Adding a symbol to an older library updates only the header's own `version`
  and `generator_version`. Before, the same text inside a property was
  rewritten too.

## Unreleased: list and delete board zones (#37)

Two new tools in `pcb_board`. No existing tool changes.

- `list_zones` lists the board's own zones and rule areas with UUID, kind, name,
  net, layers, priority, lock, outline extent and `revision`. `delete_blocked` is
  the reason a zone cannot be deleted as it is, or null. Teardrops are only
  counted, in `teardrop_count`.
- `delete_zone` takes `board`, `uuid` and `expected_zone_revision`, all required.
  It works on the board open in KiCad, and edits the saved file only when no live
  KiCad holds the board.

Nothing changes, and the call returns:

- `stale_target` when the zone is gone or was edited after the list, or when the
  revision came from the other source (saved file against live board). Call
  `list_zones` again with the `board_source` the message names;
- `ambiguous_target` when another item shares the UUID;
- `plan_blocked` when the zone, or a group that holds it, is locked, or when it is
  a teardrop. Unlock it in KiCad, or change the teardrop settings.

On a live board the check and the deletion are two requests a moment apart. An
edit made in KiCad between them is not noticed; undo in KiCad brings the zone back.

`mutation_outcome_uncertain` means KiCad may have deleted the zone. List the live
zones before you retry.

Other zones are not refilled. Refill them and run DRC after a deletion.

## Unreleased: footprint user text (#30)

`create_footprint` takes `texts`, and `set_footprint_graphics` takes a `text`
kind in `graphics`. Both have `text`, `at`, `rotation`, `height_mm` (default 1),
`width_mm`, `thickness_mm` and `knockout`. `texts` items also have `layer`;
`set_footprint_graphics` uses its selector's layer.

- Text may hold line breaks and variables such as `${REFERENCE}`. Blank text
  and other control characters are refused.
- Text on a `B.*` layer is written mirrored, since KiCad's DRC reports it
  otherwise.
- There is no `hide`: KiCad 10 turns hidden footprint text into a custom field.
- `mode: "replace"` swaps only the kinds the call lists, so a call with shapes
  keeps the layer's text, as before, and a call with text keeps its shapes.
  `delete` still removes shapes only. The reference and value are never changed.
- Live placement refuses knockout, back-layer and non-square text by name.
  Closed-board placement keeps them.

Changed results:

- `create_footprint` adds `text_count`.
- `get_footprint_info` with `include_graphics` or `graphics_layer` also lists
  user text, as `type: "text"` items after the shapes, and counts it in
  `graphic_count`. These items have no `stroke_width_mm`.
- Text on a courtyard layer does not count as a courtyard in `has_courtyard`,
  `courtyard` or `courtyard_layers`.
- Layer names such as `User.+1` and `In+1.Cu` are refused.
- Live placement keeps a text whose content is the word `hide`. Before, it took
  the word for KiCad's hidden flag and left the text out.

## Unreleased: `move_region` moves a whole block (#37)

`move_region` takes a new optional argument, `include`:

- `"symbols"`, the default, is the behaviour of before. Calls without the
  argument are unchanged.
- `"all"` moves everything in the box by exactly `dx`, `dy`: symbols, wires,
  buses, bus entries, junctions, no-connects, all label kinds, sheets, rule
  areas and drawings, with their field text. Nothing is snapped to the grid.

`"all"` never changes a connection. It returns `plan_blocked` with one reason
per problem, and leaves the file as it was, when:

- a wire, bus, bus entry, sheet or rule area crosses the edge of the box;
- a block item touches an item that stays, where it is or where it would land;
- a rule area may gain or lose an item;
- the sheet has an item whose position, pins or kind cannot be read, or that is
  already outside KiCad's coordinate range.

To recover, change the box or the offset. There is no override.

`dx` and `dy` must be multiples of 0.0001 mm and not both 0. Otherwise, or when
an item would leave KiCad's coordinate range, the call is `invalid_argument`.

The response adds `include`, `dx`, `dy`, `items_moved` (a count per item kind)
and `drawings_left` (drawings only partly in the box, which stay). Text and
images go by their anchor, because the file does not hold their size.

## Unreleased: silkscreen choice and back-side courtyards (#30)

`create_footprint` takes `silkscreen`: `"outline"` (the default, drawn as
before) or `"none"`. With `"none"` nothing is on `F.SilkS`. The reference text
goes on `F.Fab`, whose outline has a cut corner at pin 1.

Changed results:

- The courtyard follows the side of the pad copper instead of always being on
  `F.CrtYd`. SMD pads on `B.Cu` only give `B.CrtYd`; SMD pads on both sides
  give both, each round all pads. A plated through-hole pad counts as front.
  Unplated holes and pads without copper do not count, and a footprint with
  nothing else keeps `F.CrtYd`.
- The response adds `courtyard_layers`, such as `["B.CrtYd"]`.

The silkscreen, fabrication outline and texts stay on the front layers for a
back-only footprint.

## Unreleased: chamfered pads, fabrication properties and solder margins (#30)

`create_footprint` pads and `edit_footprint_pad` take these new arguments:

- `shape: "chamfered_rect"` with `chamfer: {ratio, corners}`. `ratio` is the
  cut over the pad's shorter side, above 0 and up to 0.5. `corners` lists
  `top_left`, `top_right`, `bottom_left`, `bottom_right`, each once.
  `roundrect_rratio` also rounds the other corners; without it they are square.
  KiCad stores the pad as `roundrect`; the tools report it as
  `chamfered_rect`.
- `fab_property`: `bga`, `fiducial_global`, `fiducial_local`, `testpoint`,
  `heatsink`, `castellated`, `mechanical` or `press_fit`. Any pad type takes
  any of them, as in KiCad, whose DRC warns about an unusual pairing.
- `solder_mask_margin` and `solder_paste_margin` in mm, and
  `solder_paste_ratio`, a fraction of the pad size from -1 to 1. `-10` is
  refused, since KiCad's dialogs show this value in percent.

The silk outline `create_footprint` draws clears a mask opening that a positive
`solder_mask_margin` widens.

`edit_footprint_pad` also takes `roundrect_rratio`, on a rounded pad. `null`
removes `fab_property` or a margin; an absent argument leaves the pad alone.

KiCad reads a zero margin in a footprint older than file format 20240202 as no
override, and drops it. `create_footprint` writes an older format, so it
refuses a zero margin. `edit_footprint_pad` refuses it on such a file and takes
it on a newer one.

Changed results:

- `edit_footprint_pad` with `shape: "roundrect"` on a chamfered pad whose
  corner ratio is 0 now sets the default ratio of 0.25. Before, it kept 0, a
  rectangle.
- `get_footprint_info include_pads` adds `fab_property`, `solder_mask_margin`,
  `solder_paste_margin` and `solder_paste_ratio` to each pad, `null` where the
  pad has none. `get_component_pads` does not report them.
- A live placement, sync or repair refused over a pad now names the pad:
  `pad '39': pad clause 'property' is not supported …`. Fabrication properties
  and `zone_connect` are still refused live. Close the PCB editor and
  place from the file to keep them.

## Unreleased: oval drills and drill offsets, written and placed live (#30)

`create_footprint` pads and `edit_footprint_pad` take `drill` as a number (a
round hole, as before) or as an object, in mm:
`{shape: "circle", diameter}` or `{shape: "oval", width, height}`, each with an
optional `offset: {x, y}`. The offset is the copper centre relative to the
hole, in the pad's own frame, and the pad's `x` and `y` stay the hole centre.

`edit_footprint_pad`:

- The object form replaces the hole whatever its shape. A number is still
  refused on an oval hole. Both keep the pad's offset unless the object gives
  one; `offset: null` removes it.
- An edited pad is read back before the file is written. A pad Konnect cannot
  read, such as one with an unknown pad type, is refused on `footprint_path`.
  Before, it was edited unread.
- The response adds `changed`. `updated_count` now counts the pads whose text
  changed, and a call that changes nothing does not write the file. `shape`,
  `drill` and `zone_connect` are read from the edited pads; `drill` comes back
  in the object form, whichever form the call used.

`create_footprint` refuses these on the pad's field:

- `drill` on an `smd` pad, and `roundrect_rratio` on a pad that is not
  `roundrect`. Before, both were written and KiCad dropped them on load.
- a `rotation` that is not a number. Before, it was written as 0. `null` still
  means the default.

It also writes `drill` before `layers`, the order KiCad uses.

Both tools refuse an oval hole larger than its pad, also when an edit shrinks
the pad below the hole, and any length beyond KiCad's board range of
2147.48 mm.

The silk and courtyard `create_footprint` derives from its pads now follow each
pad's rotation and offset, and enclose its hole. Before, a 4 x 1 mm pad turned 90 degrees was
enclosed as if it lay flat.

Live placement (`place_component`, `duplicate_component`, `place_array`,
`update_footprints_from_library`, `update_pcb_from_schematic`) and
`repair_corrupted_footprints` carry a drill offset. Before, they refused the
pad.

Placement, refresh, sync and repair read the offsets back; one that differs is
`ipc_outcome_unknown` with `retry_safe: false`, naming the footprint, its KIID
and each pad's sent and read offset. Inspect the board before retrying, since
the footprint may already be there.

A hole on an `smd` or `connect` pad is no longer reported by the saved pad
readers or sent live, as KiCad drops it when it loads the file.

A pad with an offset and no hole, `(drill (offset X Y))`, which KiCad's own
libraries contain, is now read and placed. Writing any document that held one,
or a `(drill oval D)` with one number, was refused as a non-finite coordinate
and now works.

## Unreleased: `batch_connect_to_net` refuses a second net name per item (#293)

`batch_connect_to_net` wrote its label on a pin whose net already had another
name, and reported the item as applied. `connect_to_net` refuses the same
request. The batch tool now applies the same check to each pin.

- A pin whose net has names, none of them a label of the requested type and
  name, is listed in `outcome.failures` and `errors` with kind
  `would_join_nets`. The message gives the existing names. The other pins are
  still written. When every pin is refused, the call is `batch_failed` and
  writes nothing.
- The label type counts. A `global_label` `SDA` on a net with only a local
  label `SDA` is refused, and so is a local label on a net named by a power
  symbol of the same name.
- `allow_join: true` writes the second name, as before. A global label is now
  also written where a local label of the same name sits, and a local label
  where a global one sits. Before, the item was reported as `deduplicated` and
  nothing was written.
- A route that touches an unselected net still refuses the complete batch,
  also when the pin itself has another name. A net with the same name but
  another label type or a power symbol now counts as unselected.

`connect_to_net`'s refusal message now also gives the existing names.

## Unreleased: one pad model for live placement and saved pad reads (#30)

Live footprint placement and the saved pad readers now read each pad through
one model (`PadSpec`). Every pad in the committed KiCad 10 board and footprint
fixtures (246 pads) reads as before, and the live payload is unchanged for
every fixture pad it placed before. These results change, each only for pad
text KiCad does not write, except where noted:

- `place_component` (live), `duplicate_component`, `place_array`,
  `update_footprints_from_library` and `update_pcb_from_schematic` (live
  placement) refuse a library pad with any of the following, naming its
  clause, and change nothing. Before, each was read with a default or a guess:
  a non-number rotation, `roundrect_rratio` or drill (read as 0 or no hole);
  a round drill with two unequal numbers such as `(drill 1 2)` (sent as a
  1 x 2 round hole); a repeated pad clause (the first was used); an unknown
  pad type (sent as SMD); `roundrect_rratio` on a shape that is not rounded; a
  size or drill that rounds to 0 nm; an unknown fabrication property or zone
  connection; a layer list with a nested or blank entry, or no entries; a
  clause with more arguments than KiCad writes, such as `(size 1 2 3)` or
  `(at 0 0 90 1)`; and a chamfer that names a corner twice.
- `repair_corrupted_footprints` reports `library_pad_parse_failed` naming the
  clause, and leaves that footprint alone, when a library pad carries a clause
  the typed rebuild cannot carry: `property` (fabrication property),
  `zone_connect`, `clearance`, or another unsupported clause. KiCad writes these. Before, the repair rebuilt
  the pad without the clause, so the repaired pad lost it.
- `get_component_pads` (saved-board fallback) and `get_footprint_info` with
  `include_pads` refuse a pad that the model refuses, with
  `Could not read pad '<number>' …` naming the problem. Before, an unknown pad
  type reported `pad_type: null`, a missing `size` reported `size: null`, a
  missing layer list reported no layers, and the cases in the first item were
  reported with the same defaults.
- A KiCad 10 press-fit pad, `(property pad_prop_pressfit)`, is read. KiCad
  10.0.8 keeps that token; the model did not know it. Live placement still
  refuses every fabrication property by clause name.

## Unreleased: `add_power_symbol` refuses joins, writes once, and takes a pin (#37)

`add_power_symbol` takes a pin anchor: `reference` (or a placement uuid) and
`pin_number`, with an optional `direction` (`auto`, the default, or `right`,
`left`, `up`, `down`). `x` and `y` are no longer required; a call gives
exactly one anchor. Both anchors, neither, half of one, `rotation` with a pin
or `direction` with a point is `invalid_argument` naming the field, and
nothing is read or written. Point calls behave as below.

- On a pin, the symbol's one pin lands on the pin's endpoint, unsnapped, so
  an off-grid pin is still reached. The symbol is turned so its body extends
  the way `direction` names, `auto` being away from the part. The rotation
  comes from the definition's pin angle, not the net name, so `VSS` and
  `-12V` turn like `VCC`, and a ground on an up-facing pin is drawn upside
  down, clear of the part. A definition with more than one pin is
  `invalid_argument` on `power_net` for a pin anchor.
- The pin is read from the unit and body style the part is placed with. Its
  endpoint adds the placement origin and the pin offset as KiCad loads each,
  in whole 0.0001 mm units. Every tool that computes a pin endpoint now adds
  them the same way, which changes a result only for a file holding digits
  below 0.0001 mm. A symbol whose pin is off its origin and whose
  origin would fall outside KiCad's coordinate range is `invalid_argument` on
  `reference`.
- A missing part is `invalid_argument` on `reference`, a missing pin, or one
  only in another body style, on `pin_number`, and a reference that names two
  placements of one unit is `ambiguous_reference`. Nothing is written.
- A `(power)` symbol whose placed Value names the rail, with the new pin's
  electrical type and scope and a pin on the target pin's net (through a
  wire or a same-named label), makes a pin call a no-op:
  `already_connected: true`, `written: false`, and that symbol's
  `reference`, `uuid`, `x`, `y`.
- The join check of a pin call allows only the pin's own net and nets named
  only `power_net`. A point call still lets one net of any name through as
  the net at the point.
- Responses gain `anchor` (`{reference, pin_number, direction}`, the
  resolved direction name, or `null` for a point) and `already_connected`.
  A hidden target pin is written with a warning.

`add_power_symbol` also takes a new optional `allow_join` (boolean, default
`false`). Calls that place a symbol on a free point, or on a net that is
unnamed or already carries the same rail, write the same file as before.
These results change:

- A symbol that would give its net a second name is refused with
  `would_join_nets` (`nets`, `at`), and nothing is written: a local, global or
  hierarchical label of another name, another power symbol's name, a hidden
  power pin of another name, or a sheet pin of another name on the net.
  Before, the symbol was written and the net silently carried two names.
- A symbol whose junction would join two nets, as on a crossing of two
  unconnected wires or on a pin endpoint that lies mid-wire with no junction,
  is refused the same way. A merge with groups already named only
  `power_net`, such as a GND symbol placed while another GND sits elsewhere
  on the sheet, is the point of the call and is allowed. A `PWR_FLAG` names
  no net, so every join it would make is refused, whatever the joined nets
  are called.
- With `allow_join: true` those calls write, and the response lists each join
  in `joins` (`kind` `second_name`, `sheet_pin` or `merge`).
- A sheet holding a placement whose library definition does not resolve is
  refused with `plan_blocked` naming its reference, because its pins are
  invisible to the check. So is a placement that the call's own definition
  would resolve, since its pin would then name a net. With
  `allow_join: true` the call writes and `warnings` names it.
- A `(power)` symbol whose placed Value names the same rail, with a pin of
  the same electrical type exactly where the new pin would land (KiCad's
  internal units, active unit and body style), makes the call a no-op:
  `already_present: true`,
  `written: false`, that symbol's `reference`, `uuid` and position (`x`,
  `y`), and the file untouched. Before, a duplicate was stacked on top.
  The existing symbol must have the same power scope: a `(power local)`
  symbol does not satisfy a request for a global one such as stock
  `power:GND`, and a legacy `(power)` counts as global.
- The check reads a power symbol's pin as KiCad connects it: on a wire end,
  or mid-wire only through a junction dot, and a `PWR_FLAG` pin is a
  terminal of its net. So a junction that joins a mid-span GND symbol to the
  wire it sits on, or a flag's wire to another net, is a join. A power
  symbol with an empty Value names nothing, but its pin is still a terminal.
- `would_join_nets` reports in `at`, and in its message, where the new
  symbol's pin lands, which differs from the requested point when the
  definition's pin sits off its origin.
- The electrical graph the analysis tools and this guard share reads a saved
  point beyond KiCad's coordinate range where KiCad loads it, clamped to
  +-151848.5687 mm. Before, a point past about 9.2e14 mm could overflow the
  wire test.
- `power_net` that is blank, holds a control character, or has leading or
  trailing whitespace is `invalid_argument` on `power_net`. Before, it was a
  `lib_symbol_not_found` error.
- A `power:<name>` definition without KiCad's `(power)` marker is
  `invalid_argument` on `power_net`, because the symbol would name no net.
  So is a `(power)` definition with no pin in the unit and body style it is
  placed with, because the symbol would connect to nothing.
- A `schematic` path that is not a `.kicad_sch` file (in any letter case)
  is `invalid_argument`.
- `x` and `y` beyond KiCad's schematic coordinate range are
  `invalid_argument`, checked after snapping to the grid, and so is a call
  whose pin would land beyond it.
- The symbol and the junction for a power pin that lands mid-wire are
  written in one revision-checked write. A pin counts as mid-wire when it is
  not exactly on a wire end in KiCad's internal units; within 0.01 mm of an
  end, or of an existing dot, no longer counts as there. This also applies
  to `add_schematic_component`, which shares the junction finder, and both
  ignore pins of an inactive body style. A pin in the middle of a diagonal
  wire now gets its dot too. Before, a second write added the
  junction, so a failure between the two could leave the symbol without it.
  A concurrent edit of the file is a `conflict`, and nothing is written.
- Successful responses add `already_present: false`, `written: true`,
  `joins` and `warnings` (a symbol that touches nothing; unresolved
  placements written past with `allow_join`).
- Every tool that reads the electrical net graph or index (netlist export,
  the schematic analysis tools, `find_orphan_items`,
  `rename_schematic_net_label`, `batch_add_hierarchical_labels`, mirroring)
  now puts a label or a junction dot in the middle of a diagonal wire on
  that wire's net, as kicad-cli 10.0.8 does. `get_net_connectivity` lists a
  wire end on the middle of a diagonal wire in `t_junctions`. Before, only
  horizontal and vertical wires held a point between their ends.

## Unreleased: `edit_footprint_pad` span edits, `create_footprint` pad errors (#30)

`edit_footprint_pad` now edits a pad's own tokens and direct children instead
of the first matching text in the pad, so a pad number such as `"(at 9)"` is
no longer rewritten in place of the pad's position. Calls that worked before
write the same values. These results change:

- `drill` on a pad whose hole is oval (`(drill oval W H)`) is refused with
  `invalid_argument` on `drill`, naming the hole, and nothing is written.
  Before, the hole was silently made round, or, with a drill offset, the call
  was refused as a malformed `footprint_path`. The object form
  of `drill`, above, replaces an oval hole.
- `drill` on a round hole with an offset, `(drill 1 (offset 0.5 0))`, now
  changes only the diameter and keeps the offset. Before, it was refused as a
  malformed `footprint_path`.
- `drill` on a round hole written with two equal numbers, `(drill 0.8 0.8)`,
  replaces both. Before, only the first changed, so the pad read back with a
  hole of 1.2 by 0.8. Two unequal numbers, `(drill 0.8 1)`, a quoted
  `(drill "oval" 1 2)` and a first atom that is not a number are refused on
  `drill` and nothing is written.
- A `drill` added to a pad that had none is written after `size` and before
  `property` and `layers`, where KiCad writes it, not at the end of the pad.
- `drill` on an `smd` or `connect` pad is refused on `drill` and nothing is
  written. Before, `(drill D)` was added, and headless KiCad 10.0.8
  (`kicad-cli fp upgrade`) drops it from such a pad when it loads the
  footprint, so the edit reported success and had no effect in KiCad.
- A pad with two children of a head the edit replaces or deletes, such as
  `(drill 0.8) (drill oval 1 2)`, or with a quoted child head such as
  `("drill" oval 1 2)`, is refused on the edited field and nothing is
  written, also under `match_all`. Before, the later duplicates were deleted
  (losing an oval slot or an offset), and a quoted head was missed, so a
  second child was added or the old one was kept while success was reported.
- A drill diameter in the file that is not a finite number (`nan`, `inf`) is
  refused on `drill` instead of being replaced.
- A number replacing a quoted token that touches the next token, as in
  `(at "1"2 90)`, is written with a space, `(at 3 2 90)`. Before, the tokens
  merged into `(at 32 90)`, losing `y`.
- The `(roundrect_rratio 0.25)` added by `shape: "roundrect"` is written after
  `layers` and before `net`, `zone_connect` and `uuid`, with the pad's own
  indentation and line endings, not after the pad's last child.
- An added child is placed by the pad child order KiCad 10.0.8 was observed
  to write (listed in `docs/plans/issue-30-library-authoring.md`). The places
  of `zone_layer_connections` and `padstack` are unverified.
- Children removed by a shape change take their leading whitespace with them,
  so no blank line is left behind.
- A present `x` or `y` that is not a number, sent directly to the handler, is
  refused on that field instead of ignored; the served schema already refused
  it. An `x`, `y`, `width` or `height` edit of a pad with no `(at …)` or
  `(size …)`, or one missing the edited value (such as `y` on `(at 0)`), is
  refused on that field instead of reporting success or appending the value.
  `drill` on a drill clause with no diameter is refused on `drill` instead of
  on `footprint_path`.

`get_footprint_info include_pads` and the saved-file `get_component_pads`
report a pad's drill offset in `copper_layers[].offset`. KiCad stores it
inside the drill clause, `(drill 1 (offset 0.5 0))`, and the reader used to
look for it as a direct pad child, so it reported none.

`create_footprint` refuses an invalid pad `layers` entry or `roundrect_rratio`
with a structured `invalid_argument` naming the field
(`pads[0].layers[1]`, `pads[0].roundrect_rratio`) instead of an untyped tool
error, and nothing is written, as before. A present `layers` that is not an
array, or a present `roundrect_rratio` that is not a number, is refused
instead of ignored.

## Unreleased: `batch_add_power_symbol` (#37)

New tool in `sch_batch`, which grows from 14 to 15 tools. It puts many pins on
one power rail in one write, where `add_power_symbol` takes one call per pin.

- `power_net` names the rail and `pins` lists `{reference, pin_number}` items.
  `allow_join` (default `false`) works as in `add_power_symbol`.
- A row of pins shares one symbol on a bar. Pins are a row when they face the
  same way, end at the same depth (within 0.01 mm) and are at most `max_gap`
  (default 10.16 mm, inclusive) from their neighbour, on one part or several.
  A stub of `stub_length` (default 2.54 mm, a multiple of 1.27) runs out from
  each pin, one wire joins the stub ends, and the symbol sits on the end of
  the middle stub. `max_gap: 0` gives every pin its own symbol.
- Each entry of `groups` has `kind` `"bar"` or `"single"`, and lists the new
  `wires` and `junctions`.
- A bar that would touch a connection of another net, or run along any wire,
  is not drawn. Each pin of the row then gets its own symbol, and
  `not_joined_reason` names what is in the way. Symbol bodies are not checked.
  A `PWR_FLAG` names no net, so it never gets a bar.
- Pins stacked on one point share one symbol, and so do pins that existing
  wiring already joins. That symbol goes on the middle pin of the row, and no
  new wire is drawn.
- The call is all-or-nothing, like `batch_add_hierarchical_labels` and unlike
  the per-item batch tools. One refused pin refuses the call and nothing is
  written. `outcome.failures` lists every refused pin with its own kind.
- A pin whose net already has a symbol of the rail is skipped and listed in
  `already_connected`, so the same call twice writes once.
- A rail without a `power:<name>` library symbol is refused as `batch_failed`,
  and the message names the symbol.
- A sheet with positions of more than four decimals can be refused as
  `plan_blocked`, when writing it would leave a named pin off the rail or
  split any other net. `allow_join` does not allow either. Save the sheet in
  KiCad first.
- A failed read after the write is `mutation_outcome_uncertain`; inspect the
  file before retrying.

## Unreleased: `batch_add_hierarchical_labels` (#37)

New tool in `sch_batch`, which grows from 13 to 14 tools. It writes a sheet
interface, many hierarchical labels with their own names and shapes, in one
write, where `add_schematic_net_label` takes one call per label.

- Each item of `labels` has a `name`, an optional `shape` (default `input`),
  and one anchor: `x` and `y` with an optional `rotation`, or `reference` and
  `pin_number` with an optional `direction`. A pin anchor puts the label on
  the pin endpoint with the rotation `batch_connect_to_net` gives that pin.
- The batch contract differs from the other batch tools: it is
  all-or-nothing. One refused item refuses the call and nothing is written;
  `outcome.failures` lists every refused item with its own kind.
- A name with leading or trailing whitespace is refused, not trimmed: KiCad
  keeps the space as part of the name.
- The same call twice writes nothing and reports `already_present`. An
  existing hierarchical label of the same name elsewhere on the sheet, or at
  the point with another shape, refuses the item, including after the label
  was moved by hand.
- A label that joins nets is refused with `would_join_nets` unless
  `allow_join: true`: a name another net on the sheet already carries (a
  local or global label or a power symbol), or a net that would carry two
  names. With `allow_join` the response lists each join in `joins`.
- Only the sheet file changes. Run `import_sheet_pins` on the parent sheet
  block to create the matching sheet pins.
- A failed read after the write is `mutation_outcome_uncertain`; inspect the
  file before retrying.

## Unreleased: `place_component` takes the schematic Value (#134)

When `value` is omitted, `place_component` now gives the footprint the Value
of the schematic symbol with the same reference, on the live and the
closed-board path alike. The schematic is the board's sibling `.kicad_sch`,
and the Value comes from KiCad's own netlist export, so a reference that
exists only in a child sheet instance resolves too, and so does a symbol
with no Footprint assigned yet.

This changes the default Value for schematic-backed references. Before, an
omitted `value` always gave the footprint's library name, such as
`R_0805_2012Metric`. A caller that relied on that name now sees the
schematic's Value, such as `10k`. Pass `value` explicitly to keep a
specific text; an explicit `value` always wins and the schematic is then not
read.

The response gains `value_source`: `argument`, `schematic` or `library`.
`library` means the library name was kept, and comes with `value_warning`
saying why: no sibling schematic, a schematic path that is not valid UTF-8,
no symbol with that reference, a schematic Value that is empty or contains a
control character, or a netlist export or parse that failed (kicad-cli
missing, the export taking longer than 60 seconds, or a duplicate reference
in the schematic). Placement
itself still succeeds in each of these cases.

Each placement without `value` now runs one `kicad-cli sch export netlist`
when the board has a sibling schematic.

## Unreleased: set footprint field text (#134)

`edit_footprint_fields` accepts a new per-edit key, `text`: the new text of
the named field (Reference, Value, Datasheet, Description or an existing user
field). It works live and on a closed board, alone or together with the
geometry keys, and the response already reported each field's `text` in
`before` and `after`. Existing calls are unchanged.

`text` is refused, and nothing is written, when it is not a string, when it
contains a control character (TAB and LF included), when it would leave a
Reference empty, `REF**` or with leading or trailing whitespace, or when
another footprint would carry the same Reference once the whole batch is
applied (`reference_conflict`, exact and case-sensitive; swapping two
references in one batch is allowed). Each edit names its footprint by the
Reference it has before the batch, so in a chain A to B, B to C the second
entry names B. An empty
Value, Datasheet, Description or user field is allowed and keeps the
property. On a closed board a field still saved in the legacy `fp_text` form
is refused as before. Repeating the current text writes nothing.

Live, the uniqueness check runs on the board as read before the commit. A
Reference that another editor changes between that read and the commit is
not checked again, and the readback after the commit verifies only the
edited footprints.

A response that changes a Reference or Value carries `board_only_warning`:
the edit is on the board only, and KiCad's Update PCB from Schematic is
expected to restore the schematic's text; not verified. Use it for a Reference rename only when that is what
you want, or re-annotate the schematic instead.

`edit_component` keeps its Value-only contract; its description now points
to `edit_footprint_fields` for the other fields.

## Unreleased: live-only tools say so first (#134)

No argument or response changes. Every tool registered as live-only now serves
a description that starts with "Requires KiCad running with the board open;
there is no saved-file fallback." The hand-written variants ("via KiCAD IPC",
"Requires KiCAD running with the board open") are gone from those
descriptions, through both `tools/list` and `load_toolset`.

Three tools that could only answer live were not marked, and now are:

- `save_project` saves the board over IPC and has no file path.
- `refill_zones` binds the requested open board and refills it over IPC.
- `export_specctra_dsn` snapshots the exact open PCB Editor revision and
  refuses when that board is not open.

Their behavior is unchanged. The installer's live-only Claude hook selects tools
by this marker, so after `konnect install` those three tools also receive the
live-only hook guidance.

## Unreleased: title block on sheets and the board (#37)

Three new tools, so a caller no longer asks the user to open Page Settings in
eeschema or pcbnew. `sch_hierarchy` grows from 15 to 17 tools and `pcb_board`
from 13 to 14.

- `get_schematic_title_block` and `set_schematic_title_block` read and set one
  sheet file's title block; `set_board_title_block` sets the board's. Fields:
  `title`, `date`, `revision`, `company`, `comment1` … `comment9`.
- A string sets a field, `""` clears it, `null` or absent leaves it unchanged;
  at least one field is required, and any other key is `invalid_argument`.
  Control characters other than a newline are refused. `date` is free text; a
  non-`YYYY-MM-DD` date adds a warning.
- The schematic title block belongs to the sheet file: every instance of a
  reused sheet shows it, and other sheet files are not changed.
- `set_board_title_block` edits the file only and is refused, nothing written,
  while KiCad holds the board open.
- Only the `(title_block …)` section changes, written in KiCad's layout after
  `(paper …)`; an all-empty block is removed. The same call twice writes
  nothing (`changed: false`). A block holding anything KiCad's title block
  does not is refused with `plan_blocked`.
- A failed read after the write is `mutation_outcome_uncertain`; inspect the
  file before retrying.

Changed response: `get_board_info` adds `comment1` … `comment9` (`""` when
absent) on both its live and file paths. No existing argument changes.

## Unreleased: remove and rename symbol fields; honest `Value` (#37)

`edit_schematic_component` gains two optional arguments, so a caller no longer
asks the user to delete or rename a field in KiCad's Symbol Properties dialog.
No tool is added.

- `remove_fields` (array of names) deletes user fields from every placed
  unit; `rename_fields` (`{old: new}`) renames them, changing only the name,
  so value, position, effects and visibility are kept byte-for-byte.
- Refused with `invalid_argument`: mandatory fields (`Reference`, `Value`,
  `Footprint`, `Datasheet`, `Description`, any case), `ki_*` names, new names
  that are empty, contain control characters or are `DNP`, a rename onto its
  own name, chains and swaps, and a name also set in `fields` or moved in
  `field_placements` in the same call; a rename where neither name is
  present. Refused with `plan_blocked`: a rename onto a field the symbol
  already has (case-insensitive), and removing or renaming a field that a
  KiCad 10 variant override names.
- The same remove twice reports `already_absent`; the same rename twice
  reports `already_renamed` with the field's value. Neither writes.
- When a call carries `remove_fields` or `rename_fields`, any other refused
  part of it (for example a `value` refused on one unit) makes the whole call
  write nothing; without them, the per-field `errors` behavior is unchanged.
- The response adds `removed_fields`, `renamed_fields`, `already_absent`,
  `already_renamed` and `text_variable_references` (strings on this sheet that
  name a removed or renamed field as `${F}` or `${REF:F}`; warning only).
- Behavior changes for existing calls:
  - A `value`, `footprint`, `datasheet` or `fields` entry equal to what every
    unit already holds is reported in `unchanged_fields` and is no longer
    listed in `changes`; a call that changes nothing writes nothing and
    succeeds. Previously it rewrote the same bytes and listed the change, and
    an all-equal `fields` call could fail with "No fields were updated".
    A `new_reference` equal to the current one is likewise listed in
    `unchanged_fields` (its instance-path entry still appears in `changes`).
    A unit holding a property with no name is now refused as malformed by any
    `value`/`fields` edit instead of being skipped.
  - A `value` given now also returns `library_value`, the embedded
    `lib_symbols` default (`null` when none is embedded), which the call never
    changes.
  - Changing the `value` of a power symbol (embedded library symbol with
    `(power)`, or a `#` reference) is refused with `plan_blocked`: its Value
    is the net it drives. `batch_edit_schematic_components` refuses that item
    (`value` or `fields.Value`, any case) in `outcome.failures`. A `PWR_FLAG`
    (`#FLG`) is refused too, conservatively. An equal value is
    still accepted.
- `batch_edit_schematic_components` refuses an edit item carrying
  `remove_fields` or `rename_fields` with `invalid_argument` (the compiled
  schema already rejects the unknown key at dispatch; the handler repeats it
  for direct calls).

## Unreleased: field removal and rename in `batch_edit_schematic_components` (#210)

`batch_edit_schematic_components` accepts `remove_fields` and `rename_fields`
on each edit item, with `edit_schematic_component`'s rules and readback. It no
longer refuses those keys.

- Same refusals as the single tool: `invalid_argument` for mandatory or
  `ki_*` names, bad new names, chains and swaps, a name also set in the item's
  `fields` (compared case-insensitively), malformed shapes, and a rename where neither name is present;
  `plan_blocked` for a rename onto an existing field and for a field a KiCad 10
  variant overrides. The `plan_blocked` error names
  `batch_edit_schematic_components` as its `operation`. A parse error names
  `edits[i].remove_fields` or `edits[i].rename_fields`, and a structural item
  without a reference names `edits[i].reference`.
- **Contract: a batch with any item carrying `remove_fields` or
  `rename_fields` is all-or-nothing**, as a batch with a native attribute
  already is. Any refused item writes nothing. Malformed structural keys
  (refused before the file is read) and items refused while planning (not
  found, a refused field, a structural refusal) are listed by index in
  `outcome.failures`. Malformed native
  attribute arguments keep their existing plain `invalid_argument`, and a
  refusal from the readback before the write names no item. Batches without
  either key keep the per-item contract.
- A component edited this way must be named by exactly one item; another item
  naming the same reference is `invalid_argument` naming `edits`.
- Those components are bound by uuid (two unannotated symbols sharing a unit
  number are `ambiguous_target`) and read back before and after the write:
  removed and old names absent on every unit, each renamed field with the
  original's value and placement, every other original field unchanged.
- Repeating the batch is a no-op (`already_absent`, `already_renamed`,
  `outcome.written: false`).
- New response key `field_edits`, one entry per structural item:
  `index`, `reference`, `removed_fields`, `renamed_fields`, `already_absent`,
  `already_renamed`, `text_variable_references`, `units` (readback).
- Behavior change for `edit_schematic_component`: a removed or renamed name
  that `fields` or `field_placements` names in another case (`fields.part`
  next to a rename to `Part`), two rename targets that differ only in case
  (`{MPN: Part, LCSC: part}`), and a target matching another rename's source
  in another case are now `invalid_argument` too. The last was already
  refused as `plan_blocked`; only its kind changes. Before, the first two
  let one call leave two fields that differ only in case, which the rename
  collision rule refuses. A plain `fields` entry creating a case variant of
  an existing field is refused since #231 (below).
- Behavior change for native-attribute batches: a verified-commit failure now
  carries the batch `outcome`. A refusal before the write is
  `status: failed`, `written: false`; a failed readback after the write keeps
  `mutation_outcome_uncertain` and adds `status: uncertain`, `written: null`
  and an unsafe retry. Before, these errors had no `outcome`.

## Unreleased: `fields` refuses a case variant of an existing field (#231)

Behavior change, no argument change. Exports and BOM presets compare field
names loosely, so two fields that differ only in case (`MPN` and `mpn`) are
ambiguous. The rename collision rule (#37) already refused that state.

- `edit_schematic_component`: a `fields` entry that would create a field
  whose name differs only in case from a field the component already has is
  refused with `plan_blocked` (`operation: edit_schematic_component`), and the
  reason names the existing field. The whole call writes nothing, including
  its other fields and arguments. Before, the call succeeded and left both
  fields.
- `batch_edit_schematic_components` with `create_missing: true`: the same
  entry refuses the whole batch with `plan_blocked`
  (`operation: batch_edit_schematic_components`), the item listed by index in
  `outcome.failures`, `applied: []`, `written: false`. Without
  `create_missing` such an entry was, and stays, a per-item "not found"
  failure.
- An entry naming an existing field exactly still updates it in place.
- `add_component_annotation` refuses a `key` that differs only in case from an
  existing field, with its existing error shape, and writes nothing.
- `group_components` refuses a component that holds `group` or another case
  variant of `Group`. It writes per item: that component is listed in
  `outcome.failures` and left unwritten, and the other references still land.
- The comparison is ASCII case only (`eq_ignore_ascii_case`), the same as the
  rename rule. Non-ASCII pairs such as `Änderung` and `änderung` are not
  treated as variants.
- `fields: {"value": "x"}` on a component holding `Value` is now refused as a
  case variant. Before, it created a stray `value` field.

## Unreleased: `rename_schematic_net_label` (#37)

New tool in `sch_batch`, which grows from 12 to 13 tools (`sch_wiring`, where
the other label tools live, is at the 20-tool cap; its toolset description
now names this tool). It renames a placed local label in place, so a caller no
longer deletes the label and adds a new one, which lost its uuid, effects and
fields.

- Select the label by `uuid`, or by its current text `net` with exact `x` and
  `y`; `new_name` is required. `scope: "net"` renames every local label on the
  sheet with the same name in one write; the default `"label"` renames one.
- Only the label's text token changes; every other byte of the file is kept.
- The same call twice writes nothing and returns `already_named: true`.
- A rename that would join two nets or split one is refused with
  `plan_blocked` and nothing is written, unless
  `allow_connectivity_change: true`; the response then lists the changes in
  `connectivity_changes`. A rename that would leave the old name on the net is
  refused regardless.
- Global and hierarchical labels, bus labels, bus members and text variables
  are refused.
- A failed read after the write is `mutation_outcome_uncertain`; inspect the
  file before retrying.

No existing tool's arguments or responses change.

## Unreleased: `mirror_schematic_component` (#37)

New tool in `sch_components`, which grows from 18 to 19 tools (the slot the
#450 note reserved). It sets the mirror of an already-placed symbol, so a
caller no longer deletes and re-places a symbol with `add_schematic_component`'s
`mirror` to reflect it.

- `mirror` (required) is the absolute saved state: `"x"`, `"y"` or `"none"`,
  the same vocabulary as `add_schematic_component`. Rotation and position are
  kept. `unit` restricts the change to one placed unit; omitted, every unit is
  set.
- The same call twice writes nothing and returns `already_mirrored: true`.
- Wires are not moved. A mirror that changes what any pin on the sheet
  connects to is refused with `plan_blocked` and nothing is written, unless
  `allow_connectivity_change: true`; the response then lists the changes in
  `connectivity_changes`. A sheet whose library pin geometry cannot be resolved
  is refused regardless.
- A failed read after the write is `mutation_outcome_uncertain`; inspect the
  file before retrying.

No existing tool's arguments or responses change. `add_schematic_component`
now takes its `mirror` enum from the same constant; the accepted values are
unchanged.

## Unreleased: zero-length stubs and mirrored pin locations (#37)

`connect_to_net` accepts `stub_length: 0` and places the label on the pin
endpoint with no wire and no junction, as `batch_connect_to_net` does. The
response then omits `wire`. The net-join check still runs at the pin: a label
of the same net already there returns `already_connected`, and another name on
the pin's net is `would_join_nets` unless `allow_join`. This supersedes the
#132 refusal of a zero `connect_to_net.stub_length` and the #701 note that `0`
differed between the two tools.

Both tools read `stub_length` through one parser. A non-number, a negative
value, or a positive value that rounds to zero at KiCad's 1 nm resolution is
refused with `invalid_argument` on `stub_length` and no write. Before, a
sub-nanometre length wrote a zero-length wire in both tools, and
`batch_connect_to_net` treated a non-number as `0` and drew a negative length
backwards. The batch refuses the whole call, not per pin, and its response
reports the rounded length.

`get_schematic_pin_locations` and `batch_get_schematic_pin_locations` add
`mirror_x` and `mirror_y` at the top level (the anchor unit) and in each
`units` entry, with the meaning `get_schematic_component` gives them. Existing
fields are unchanged; pin coordinates and `orientation_degrees` already
included the mirror.

## Unreleased: reference rename refuses unreadable sheets with `plan_blocked` (#203)

`edit_schematic_component` with `uuid` and `new_reference` already refused,
and wrote nothing, when a sheet of the project could not be read. The
refusal was a plain error with no kind, "Could not verify the selected
project files. Inspect them before retrying.", which named no sheet.

It is now structured the way `annotate_schematic`'s refusal is (#189):

- `isError: true`, `error.kind: "plan_blocked"`,
  `error.operation: "edit_schematic_component"`, and `error.reasons` with one
  `"<sheet path>: <why>"` entry per sheet, from the same set as #189
  (`not found`, `cannot be read`, `is not a KiCad schematic`,
  `its symbols cannot be read`, `referenced recursively from <parent sheet>`,
  `nested deeper than 20 sheets below <parent sheet>`). The list can name
  the target sheet itself, for example when it is referenced recursively.
- The message lists the sheets, says the target is unchanged, says how to
  fix each kind, and says to repeat the call afterwards. No `outcome` is
  attached to this refusal.
- A rename to the reference the instance already holds is refused the same
  way while a sheet is unreadable, because the instance path cannot be
  confirmed.

Unchanged: when the sheet makes the project's ownership of the schematic
unprovable (typically a missing or unparseable sheet), the call still returns
the #189 ownership refusal, `invalid_argument` on `project`, which lists the
files. A target whose content changes between two reads during the call, but
still parses, still returns the plain "Could not verify the selected project
files" error; a target that becomes unreadable in that window is listed in
`error.reasons` instead.

## Unreleased: annotation refuses while another sheet is unreadable (#189)

`annotate_schematic` reserves the numbers used on the project's other sheets.
When one of those sheets could not be read, its numbers were not reserved, yet
the call still wrote and returned `isError: false`, `outcome.status: "partial"`
and `written: true`, so the target could receive a designator the unreadable
sheet already holds. KiCad merges such duplicates in its BOM and netlist.

A real run that would assign at least one number now refuses instead, before
anything is written:

- `isError: true`, `error.kind: "plan_blocked"`,
  `error.operation: "annotate_schematic"`, and `error.reasons` with one
  `"<sheet path>: <why>"` entry per sheet. The reasons are `not found`,
  `cannot be read`, `is not a KiCad schematic`, `its symbols cannot be read`,
  `referenced recursively from <parent sheet>` and
  `nested deeper than 20 sheets below <parent sheet>`.
- `outcome.status: "failed"`, `completed: 0`, and `retry.safe: true` with
  `scope: "whole_request"`. The instruction says not to repeat the call until
  each listed sheet is fixed; repeating it unchanged refuses again.

There is no override: Konnect cannot prove a number is free on a sheet it
cannot read. Restore or repair the sheet, or remove its reference from the
parent sheet in KiCad, then run the call again.

Every successful response gains `plan_status` (`"ready"` or `"blocked"`) and
`blocking_reasons`. They are `"blocked"` and the refusal's `reasons` exactly
when a real run would be refused, so a `dry_run` shows the verdict without
an error. A run with nothing to assign is not blocked and keeps its previous
shape (`partial`, the sheets listed in `other_sheets_unreadable`). When sheets
are unreadable, a non-error response's `outcome.retry` gives the same fix-first
instruction instead of, for example, suggesting `resolve_duplicates: true`.

Two related paths change as well:

- A named `project` whose ownership of the schematic cannot be proven (for
  example because a sheet is missing or unparseable) used to reserve only the
  target file's own numbers. When exactly one `<project>.kicad_pro` sits
  beside or above the schematic, that project's sheets are now surveyed, so
  an unreadable one blocks the write as above.
- Without `project`, unproven ownership is still `invalid_argument` with
  field `project`. When sheets (or the `.kicad_pro` itself, as
  `is not a readable KiCad project`) could not be read, its reason now lists
  them and why, and its message says to fix them instead of suggesting
  `project`. With a named `project`, an unreadable `<project>.kicad_pro`
  returns the same refusal instead of writing. `edit_schematic_component`'s
  reference rename shares this ownership refusal, so its message changes the
  same way.

Known gap: with a named `project`, unproven ownership and no (or several)
`<project>.kicad_pro` files beside or above the schematic, only the target's
own numbers are still reserved, as before.

## Unreleased: closed-board PCB reads and Value edits (#134)

`get_component_list`, `find_component`, `query_traces` and `get_nets_list`
now answer from the saved `.kicad_pcb` when no live KiCad holds the board,
instead of failing with "KiCAD must be running". They take the same optional
`board_source` (`auto`, `live`, `saved`) as `get_board_extents`, and every
answer carries `source` (`ipc` or `file`) plus `sources` and
`source_evidence`. The live path now addresses the requested board rather
than KiCad's first open one. Differences on the file path:

- `get_component_list` / `find_component`: `value` is `null` when a
  footprint has no Value field. A footprint whose position cannot be read
  refuses the whole read instead of reporting zeros.
- `find_component`: a reference that is not on the board is now
  `invalid_argument` with field `reference` on both paths, and a reference
  that appears on more than one footprint is refused on both paths.
- `query_traces`: straight segments only, as on the live path; `uuid` is
  `null` for a segment without one, and `skipped_count` counts malformed
  segments left out.
- `get_nets_list`: `netcode` is `null` on KiCad 10 files, which store no net
  numbers. The unconnected pseudo-net (empty name) is no longer listed on
  either path.

`edit_component` now edits the Value of a closed board file with a revision
check when no live KiCad holds the board, returning `source: "file"`,
`changed`, `fallback_reason` and `warning`. A `value` that is not a string, or
that contains control characters, is now `invalid_argument` (a non-string was
silently ignored before). Only the Value is editable in file mode. On both
paths: an unknown or duplicated reference is `invalid_argument` without a
write, an unchanged Value writes nothing and reports `changed: false`, and a
call without `value` is a read that follows the `get_component_list` source
rule. On the live path, a read-back that does not show the requested Value is
now `ipc_outcome_unknown` with `retry_safe: false` instead of success.
`query_traces` refuses a non-string `net_name` or `layer` as
`invalid_argument`, and its live `width` is rounded to six decimals like the
file path.

`place_component` accepts an optional `value`; without it the Value is still
the footprint name.

## Unreleased: SES track widths are checked against the board minimum (#84)

`plan_specctra_ses_import` and `apply_specctra_ses` now read
`board.design_settings.rules.min_track_width` from the saved `.kicad_pro`
beside the board, the minimum that KiCad DRC's `track_width` rule enforces.
The supported SES profile has no custom rules. KiCad 10's IPC API exposes no
board design rules, so Board Setup edits that are not saved yet are not seen.
When the project file is missing or the value is missing, non-numeric or
negative, both tools return `isError: true` with `kind: plan_blocked` before
contacting KiCad. Save the project in KiCad, then retry.

The dry run now returns `importable`, `plan_status` (`ready` or `blocked`),
`blocking_reasons` and `track_width_check` (`status`, `basis`,
`checked_tracks`, `checked_arcs`, `violations`). Each violation names the
`primitive` (`track` or `arc`), its `index` in `tracks` or `arcs`,
`net_name`, `layer`, `width_mm` and `min_track_width_mm`. Widths are compared
in whole nanometres, and a width equal to the minimum passes, as in KiCad DRC.
A blocked dry run is not an error, but its `success` is now `false`. Callers
that read `success` as "safe to apply" need no change.

`apply_specctra_ses` refuses the same session with `kind: plan_blocked`
after binding the plan to the live board. No IPC commit, created item,
candidate `.kicad_pcb` or DRC report is made. On success the response adds
`track_width_check` and `drc.violations_by_rule`, the count of KiCad DRC
violations for each rule (for example `via_dangling`). The width check runs
before any change. The final DRC still judges everything else.

## Unreleased: schematic tool reloads after a write are uncertain (#196)

These tools reload or re-read the schematic after their write has landed. A
failure there now returns error kind `mutation_outcome_uncertain` with an
`outcome` whose `status` is `uncertain` and whose `retry.safe` is `false`:

- `add_power_symbol`: the junction pass, the reload, or a placement readback
  that disagrees with the request. Before, these were plain errors or the
  readback's own kind, such as `stale_target`.
- `move_schematic_component` and `rotate_schematic_component`: the reload,
  or a readback that disagrees with the request. Before, a failed reload was
  a plain error and a disagreeing readback kept its own kind, such as
  `stale_target`.
- `add_hierarchical_sheet`, `edit_sheet` and `duplicate_sheet`: the reload,
  or a written schematic that no longer holds the sheet. Before, these were
  plain errors.
- Reading back carried no-connect markers (`move_schematic_component`,
  `rotate_schematic_component`, `move_region`, `replace_component`,
  `bulk_move_schematic_components`): a failed read is now uncertain instead
  of a plain error. A marker that did not land was already uncertain; it now
  also carries the `outcome` block.
- `move_region` and `replace_component` already returned the kind for a
  failed or disagreeing readback; they now also carry the `outcome` block.

An `edit_schematic_component` call that changes nothing writes nothing, so
its readback failure stays a plain error.

## Unreleased: concurrent annotation conflicts (#165)

`annotate_schematic` now writes only while every sheet and the `.kicad_pro`
it read to plan its numbers still hold the same text. Two sessions that
annotate different sheets of one project at the same time no longer both save
the same reference. When another write changed one of those files after the
call planned, the call returns `isError: true` with `error_kind: "conflict"`,
the changed file in `paths`, `outcome.status: "failed"`, and
`outcome.retry = {safe: true, scope: "whole_request", ...}`. That annotation
was not written; run `annotate_schematic` again with the same arguments, and repeat while it returns this conflict (a pending interrupted transaction takes one extra run).

Successful responses are unchanged. Other persistence failures still return
`mutation_outcome_uncertain` with `inspect_before_retry`. Annotation now also
completes or refuses on an interrupted Konnect transaction journal before it
writes. The journal lives in the project directory, or in the schematic's own
directory for a loose schematic or a sheet stored outside the project
directory.

## Unreleased: failures after a committed write are uncertain (#182)

A failure that happens after a design file was already replaced or created
now returns error kind `mutation_outcome_uncertain`. Before, these paths
returned a plain I/O error or `stale_target`, which read as "nothing was
written". When the error reaches the server unchanged, and at the tool sites
listed below, the response also carries an `outcome` whose `status` is
`uncertain` and whose `retry.safe` is `false`. Tools that already built the
kind themselves, such as `annotate_schematic` and `apply_template`, still
return it without that block. The affected paths:

- Atomic writes: syncing the directory after the rename (replace) or after
  the no-clobber publish (create). A tool that passes the writer's error to
  the server gets the new kind directly. The closed-board fallbacks of the
  PCB move, rotate, set-placement and flip tools used to turn it into a plain
  error; they now return the new kind too.
- Multi-file transactions (`create_project`, page renumbering, reference and
  annotation commits): any failure once the write-ahead journal exists. The
  reason names the journal and says that the next transaction in the
  directory, or `konnect transaction recover <project-dir>`, rolls it forward.
  When only the journal's removal failed, the reason says every target was
  written and verified.
- Recovery at the start of a transaction may finish an earlier interrupted
  transaction. A recovery that fails after writing makes the new request
  uncertain, although its own targets were not written; the reason says it
  was an earlier transaction. A failure that leaves every file as the call
  found it stays plain: a journal refused before its first write, or one
  that only retires an already-applied journal. A recovery that completes is
  verified, so a later failure, whether another journal's refusal or the
  new request's own, stays plain too.
- A transaction now checks each replacement's coordinates before it persists
  the journal. Before, an invalid replacement was refused only while being
  applied, which left a journal that could never be completed.
- `delete_schematic_component` and the batch delete tools: a failed or
  disagreeing readback after the deletion was written. Before, a disagreeing
  readback was `stale_target`; the batch tools already reported it with
  `outcome.status: uncertain`. An ambiguous readback used to be
  `ambiguous_target` with a `candidates` list. It is now part of the uncertain
  result, and the candidates appear only in the `reason` text.
- `enrich_datasheets`: a failed or disagreeing readback after the
  enrichment was written. Before, a failed readback was an I/O error and a
  disagreeing one was `stale_target`.
- `create_schematic`: a failed load or normalizing save after the file was
  created. Before, this was an I/O or editor error, and a retry then failed
  with "already exists".
- `place_decoupling_caps` and `refine_placement_force_directed`: a failed
  readback or score of the board after the placements were written. Before,
  this was an I/O error.

Refusals before any write keep their kinds, such as `stale_target` and
`conflict`.

## Unreleased: ODB++ ZIP archives are read back before publishing (#153)

`export_odb` with `compression: "zip"` (the default) now opens the archive
kicad-cli wrote and requires a non-empty `matrix/matrix` and at least one
non-empty `steps/<step>/profile` at the archive root, the layout KiCad 10
writes. An archive without them, one whose `matrix/matrix` fails its CRC, or
one that is not a readable ZIP, returns
`isError: true` even when kicad-cli exited 0, and the archive is not
published, so an earlier file at `output` stays as it was. Callers that
treated a successful response as proof of an archive need no change; callers
that received empty archives before now get an error instead.

`compression: "tgz"` and `compression: "none"` are not read back yet. The
`tgz` archive is still checked only for being a non-empty file, and `none`
writes its tree straight into the output directory.

Every kicad-cli export or check that Konnect's CLI runner starts now gets its
own temporary directory, passed as `TMPDIR`, `TMP` and `TEMP` and removed
after the process is reaped. If no async runtime is left to reap a cancelled
process, the directory is kept and a warning is logged; while the runtime is
shutting down it can instead be removed before the killed process is reaped,
which on Windows may leave a partly deleted directory without a warning. The schematic viewer's
own SVG renders and the kicad-cli version probe still inherit the server's
temp directory. Because the runner creates that directory inside the server's
own temp directory before starting kicad-cli, every runner-backed tool (exports,
ERC, DRC) now fails with "failed to create a private temp dir for kicad-cli"
when the server's temp directory is missing, read-only or full. Concurrent runs that shared one temp dir overwrote each other's native
ODB++ tree and produced truncated or empty archives with exit code 0. A
kicad-cli launched inside a sandbox with a private `/tmp` (Flatpak, or the
Snap wrapper) may not see that directory; this setup has not been tested.

## Unreleased: one outcome for schematic batch tools (#133)

These tools now return the shared `outcome` block that `batch_place_components`
already used: `connect_pins_to_bus`, `batch_connect_to_net`,
`batch_connect_pins`, `batch_edit_schematic_components`,
`bulk_move_schematic_components`, `batch_place_components`,
`batch_delete_schematic_components`, `batch_delete`, `group_components`,
`batch_rotate_labels`, `batch_add_wire`, `batch_delete_schematic_wire` and
`batch_delete_no_connect`. Existing response fields stay.

`outcome` keeps `status`, `target`, `source`, `requested`, `completed`,
`failed` and `retry`, and adds three fields:

- `applied` lists the input indexes whose effect is in the file, including
  items that were already satisfied.
- `failures` lists the items at fault as `{index, kind, message}`. Kinds are
  `invalid_item`, `not_found`, or the structured kind that refused the item.
  A whole-batch refusal lists every item failure found before it, plus the
  item that raised it.
- `written` says whether the call changed the file.

The issue proposed `status: none` and a `failed` list. `none` is spelled
`failed`, the status the other adopted tools already use. `failed` stays a
count of items not applied, so the list is `failures`. For an all-or-nothing
tool, `failed` counts every item while `failures` names only the items at
fault.

A batch that applies no item is `isError: true`, writes nothing, and has
`status: failed`. A batch where some items fail is `isError: false` with
`status: partial`. Each tool description states its write contract:

- Per item: `connect_pins_to_bus`, `batch_connect_to_net`,
  `batch_connect_pins`, `batch_edit_schematic_components`,
  `bulk_move_schematic_components`, `batch_place_components`,
  `batch_delete_schematic_components`, `batch_delete`, `group_components`,
  `batch_delete_schematic_wire`, `batch_delete_no_connect`.
- All-or-nothing: `batch_add_wire`, `batch_rotate_labels`.

Behaviour changes:

- `batch_rotate_labels` is all-or-nothing and writes once. Before, it wrote
  each label separately and stopped at the first missing label, leaving the
  earlier labels rotated. Its error text "N earlier label(s) were already
  rotated and written" is gone. A label named twice ends at its last
  rotation.
- An all-failed batch now has error kind `batch_failed`, with the message
  `no batch item was applied: [index] reason; ...`. Before:
  - `batch_delete`, `batch_delete_schematic_components` and
    `group_components` returned `stale_target`.
  - `batch_place_components` and `batch_connect_pins` returned a body without
    a kind.
  - `batch_delete_schematic_wire` and `batch_delete_no_connect` returned the
    plain text `No wires deleted: ...` / `No no-connects deleted: ...`.
  - `batch_rotate_labels` returned the plain text `labels[i] was not rotated:
    ...`; a label with a non-numeric `x` or `y` was `invalid_argument` and is
    now an `invalid_item` failure.
  - `batch_edit_schematic_components` with a native attribute returned the
    plain text `No fields or native attributes were updated: ...`; that text
    is now the message of a `batch_failed` body.
  - `connect_pins_to_bus`, `batch_connect_to_net`,
    `batch_edit_schematic_components` and `bulk_move_schematic_components`
    returned `isError: false`.
- A whole-batch refusal that has its own kind (`would_join_nets`,
  `ambiguous_reference`, `ambiguous_target`, `stale_target`,
  `invalid_argument`) keeps it and gains the `outcome` block. This includes
  `batch_add_wire`'s coordinate refusal, still `invalid_argument` naming
  `wires[i].x1` (or the first missing coordinate), and
  `batch_rotate_labels`'s `labels[i].rotation` refusal.
- `connect_pins_to_bus`, `bulk_move_schematic_components`,
  `batch_delete_schematic_wire` and `batch_delete_no_connect` no longer
  rewrite the file when nothing changes.
- `batch_edit_schematic_components` reports a missing component as
  `Component 'R99' not found` (`not_found`), once per edit. Before, it
  reported every requested field as `Field 'Value' not found on 'R99'`.
  Field assignments within one edit still land one by one, so an edit with a
  refused field can be in both `applied` and `failures`.
- `bulk_move_schematic_components` and `batch_delete_schematic_wire` report a
  non-string item as `invalid_item`. Before, they skipped it silently.
- `batch_delete` counts indexes through `references`, then through `uuids`.

A persistence failure after the plan still returns the server-level
`mutation_outcome_uncertain` or `conflict` result, not a per-item outcome.
When the readback after a `batch_delete` or
`batch_delete_schematic_components` write fails, the refusal keeps its kind
and carries `status: uncertain`, `written: null` and an unsafe retry; reload
the sheet before retrying any item, including those listed in `failures`. A
refusal raised before the write, such as a change found while planning or a
KiCad editor lock, stays `status: failed` with `written: false`.

Every saved-schematic command commit (`SchematicCommand`) now reports a
readback that differs, or cannot be read, right after the atomic replace as
`mutation_outcome_uncertain`, as `write_atomic_if_unchanged` already did.
Before, a differing readback was `conflict`, or a `stale_target` refusal in
`batch_delete`, `batch_delete_schematic_components`,
`delete_schematic_component` and datasheet enrichment, and an unreadable one
was a plain I/O error. Each read as a refusal that wrote nothing. The
verified-commit errors of `group_components` and of
`batch_edit_schematic_components` with native attributes keep their previous
shape without `outcome`.

`bulk_move_schematic_components` refuses the whole batch when a moved
symbol has a unit without `(at …)`. Before, it reported that unit in
`errors` and moved the others.

## Unreleased: schematic write validation (#132)

Schematic write tools refuse values KiCad would clamp, move or flag, with
`invalid_argument` and no file change:

- Coordinates outside KiCad's +-151848.5687 mm range, for a symbol's origin
  or any of its pins (`add_schematic_component`, `move_schematic_component`,
  `apply_template`, net labels, `connect_passthrough`, markers, buses).
- Blank net names, or names containing control characters
  (`add_schematic_net_label`, `connect_passthrough`).
- `connect_to_net.stub_length` and `add_schematic_text.size` of zero or less,
  and zero-length bus segments. (#37 later made `stub_length: 0` place the
  label on the pin; see that section.)
- `edit_sheet` resizes that leave a sheet pin off its edge.

`add_no_connect` and `add_junction` are idempotent. A repeat returns
`already_present: true` and writes nothing. A no-connect goes only on an
unconnected component or sheet pin, and a junction only where a wire or bus
passes. `batch_add_junction` refuses the whole batch on a bad point, and
reports `added` (junctions written), `already_present` and `positions`.
`batch_add_no_connect` keeps per-position `errors` and adds
`already_present_count`.

`fix_connectivity.snap_tolerance` must be in (0, 1.27] mm. More than one snap
destination is reported as `ambiguous_target` with `candidates`, no longer
`stale_target` with `reason`. Snaps that would join two label or power names
are refused with `would_join_nets`.

`bulk_move_schematic_components` lists references whose snapped position did
not change under `unchanged` instead of `moved`. `apply_template` reports the
grid-snapped coordinates it placed and adds `warnings` for placements off the
page.

## Unreleased: vertical-first fallback for schematic L routes (#136)

`connect_pins`, `batch_connect_pins` and `add_schematic_connection` still try
the horizontal-first L route first. When it would join an unselected net, they
now write the vertical-first route if that one is clear, instead of refusing.
When both routes would join nets, the `would_join_nets` refusal keeps its
shape: `nets` is the union of both routes' nets, and `at` lists the
horizontal-first hits followed by the vertical-first hits, without repeating
a hit both routes share. `allow_join: true` keeps the horizontal-first route.

## Unreleased: toolset changes and observed tool errors

`load_toolset` reports only newly added tools in `tools_added` and `tools`.
Its `loaded` field still uses a name for a single request and an array for a
batch. An active toolset is a successful no-op, and a mixed batch retains its
per-name `errors` entries. An unknown or empty request returns
`invalid_argument`. Unloading a known inactive toolset reports that it is
already unloaded. Konnect sends `notifications/tools/list_changed` only when
the advertised catalogue changes.

`server_stats` counts every served `isError: true` result, including unknown
or unloaded tools. Recent calls and the JSONL log record their structured
error kind, with `handler_error` when a legacy reply contains only text.
`get_recent_calls.limit` accepts integers from 1 to 100 and defaults to 20.
Use 100 to request the full bounded buffer.

## Unreleased – Server configuration and terminal startup

Automatic server configuration discovery now uses the recognized PCM plugin
layout and the user's platform configuration directory. If you previously
kept `konnect.toml` or `settings.json` in the working directory or beside a
standalone executable, add `--config <path>` to your MCP client command or
move the file to the platform location listed in [KiCad integration](KICAD_INTEGRATION.md#configuration).

Starting the default stdio transport from a terminal prints usage. To serve HTTP from a terminal, pass a config
with `transport = "http"` or `transport = "both"`. Run `konnect init` to
install guidance explicitly.

## Unreleased – Per-user state paths

See the [Konnect state directory](KICAD_INTEGRATION.md#konnect-state-directory)
for the defaults, legacy lookup and override precedence. On Linux and Windows,
new call logs and run records use the shared local-data root. Historical logs
and records stay at their original paths. Document lock defaults are unchanged.

An absolute `KONNECT_STATE_DIR` now applies to the full set of state files.
Move or copy durable files into the selected root before enabling the override
if you want that process to use them. `KONNECT_BRIDGE_DIR` must also be an
absolute path when set. Server configuration can disable disk call logging
with `call_log = false`.

## Unreleased – Project names and PDF snapshots

`create_project` rejects invalid filename stems before creating its directory.
`get_project_info` accepts paths to `.kicad_pro` files. Pass the project
settings path when you need metadata for a schematic or PCB.

`snapshot_project` requires a bare label when supplied. Each invocation
publishes distinct PDFs directly below its resolved output directory. Callers
should use the returned paths. If the schematic PDF was published and the
PCB PDF failed, the tool returns an error with the verified schematic path in
`snapshot` and `artifacts_written`.

## Unreleased – Numbered schematic component references

Component placement, editing, replacement and template application check
numbered references against the saved schematic hierarchy. A collision
returns `reference_conflict` with the designator, conflicting schematic paths,
instance paths, symbol UUIDs, units and a suggested reference when available.
Batch placement includes the conflict under the failed item's index while
reporting any successful placements.

Distinct units of a proven package may share one reference, including on
different sheets. To place a new component in a reused sheet, omit its number
or pass a placeholder such as `R?`, then run `annotate_schematic` to assign
distinct references to the logical instances. Templates skip numbers already
in use and treat `ref_start` as the first number to consider.

## Unreleased: schematic arguments require a KiCad schematic

Pass a `.kicad_sch` file to a tool's `schematic` argument. A board, project
settings file, or other document returns `invalid_argument` with
`reason: "not_a_schematic"` before a tool edits or analyzes it. Renaming a
different kind of file to `.kicad_sch` does not make it a schematic.
`create_schematic` also requires a `.kicad_sch` output path.

## Unreleased: library writes validate document types and identifiers

`create_symbol` and `delete_symbol` use `.kicad_sym` symbol libraries.
`create_footprint` and `edit_footprint_pad` use `.kicad_mod` footprints.
Existing files must also contain the corresponding KiCad document type.
Convert a pre-6.0 footprint with `kicad-cli fp upgrade` before editing it.

Symbol names and new library nicknames must be nonempty and cannot contain
a colon or double quote. `delete_symbol` refuses to remove a symbol that
another symbol extends and reports the direct dependents. Footprint creation
accepts the documented pad types and shapes. New pad sizes and supplied
drill diameters must remain positive at KiCad's nanometre precision.

## v0.14.0: conditional-write failures distinguish committed uncertainty

A stale source revision returns `conflict`. If the replacement has committed
but its immediate readback differs or cannot be read, the shared conditional
writer instead returns `mutation_outcome_uncertain`. This distinction survives
the schematic-editor and MCP boundaries, with an `uncertain` outcome and
`retry.safe: false`. Reload and inspect the target before deciding whether to
retry; an absent success response never proves that no mutation occurred.

## v0.14.0: schematic routes require explicit net-join intent

`connect_pins`, `batch_connect_pins`, `connect_to_net`, `batch_connect_to_net`,
`add_wire`, `batch_add_wire`, `connect_pins_to_bus`, `connect_passthrough`, and
`add_schematic_connection` preflight their
proposed geometry before committing. Touching a pin, label, sheet pin or wire
outside the selected endpoint nets returns `would_join_nets` with `nets` and
`at` coordinates. Wire crossings are conservatively refused as well. Inspect
and change the route, or explicitly pass `allow_join: true` to authorize the
additional connections. A refused batch leaves the entire file unchanged.

A coordinate-selected endpoint may intentionally land on an existing wire;
a pin lying midspan on an undotted foreign wire does not already belong to
that wire's net and cannot authorize joining it. Only junctions introduced
by the new wire are inserted; unrelated undotted tees remain untouched.

Duplicate references return `ambiguous_reference` with candidate `uuids`.
Legitimate multi-unit instances remain supported. Reference selectors also
accept an instance UUID; `connect_pins` additionally accepts `uuid1`/`uuid2`
instead of `ref1`/`ref2`, and `connect_to_net` accepts `uuid` instead of
`reference`. Parse failures refuse instead of bypassing junction analysis.

## Unreleased: placement scores actual courtyard intersections

`score_placement` uses bounding boxes to select possible overlap pairs, then
measures the area of the authored courtyard contours after the footprint
rotation. A boundary touch has zero overlap area. Circles and arcs use
inscribed chords with at most 0.001 mm deviation. A potentially overlapping
pair whose courtyard cannot be assembled or whose clearance falls within the
curve approximation tolerance is reported in `unproven_courtyards`
and can produce a `courtyard_unproven` verdict, which blocks automatic placement.
The existing same-side policy and pad-only fallback still apply.

## Unreleased: omitted rectangular symbol pin coordinates are distributed (patch release)

`create_symbol` no longer places every coordinate-less rectangular-unit pin at
one point. On each angle-selected edge (left by default), omitted `y` values
for left/right pins or omitted `x` values for top/bottom pins are spaced at
2.54 mm pitch in input order. Supplied edge-axis coordinates are preserved and
automatic slots avoid them. Repeated physical pin numbers share an automatic
slot on the same edge, preserving intentional graphical stacks.

This shared rectangle behavior applies to `pins`, `units[].pins`, and a glyph
that falls back to a rectangle. Existing body sizing can still move the other
coordinate outward to meet the body; use the returned resolved pin coordinates
for wiring. Custom `graphics` still require explicit coordinates and glyphs
that fit retain their established layout. Tool schemas and response shapes are
unchanged; this does not infer electrical pin roles or redesign a supplied layout.

## Unreleased: project-file writers refuse while KiCad holds the board (patch release)

`set_design_rules`, `create_netclass` and `assign_net_to_class` edit the
board's sibling `.kicad_pro`. When KiCad saves a board it holds, it rewrites
that file from its own copy. So an edit made while KiCad held the board was
reported as a success and then reverted on KiCad's next save, with no warning.
On KiCad 10.0.5, all three values went back as soon as `run_drc` with
`sync_live_board` saved the board.

All three tools now run the check `set_predefined_sizes` already runs. While
KiCad holds the board, they refuse and leave the project file untouched. The
check comes before the file is read as well as before it is written, so a call
that would change nothing is refused too: while KiCad holds the board, the file
can be older than what KiCad holds. Close the board in KiCad, or make the
change there, and retry. A KiCad that holds a different board, or none, does
not affect these tools. Response shapes are unchanged (#791).

## Unreleased: `get_board_extents` names what KiCad will not list, and measures text boxes (minor release)

KiCad 10.0.5 refuses table and generator listings through `GetItems` with
`AS_BAD_REQUEST`. On a table-free board, KiCad 10.0.8 can return a successful
empty table listing while still refusing generators. The live read asks for both
on every read and adds `unavailable_item_classes`, one entry per class it could not measure:

- `{"class": "tables", "reason": "refused", "kiapi_status": "AS_BAD_REQUEST",
  "message": "…"}` carries KiCad's own answer;
- `{"class": …, "reason": "undecodable", "listed_count": n}` is for a KiCad that
  does list a class the bundled protocol has no message for, so the items
  cannot be measured.

A successful empty listing has no unavailable entry.

A class that Konnect does measure, if KiCad refuses it the same way, is now
named there too, and the rest of the read still answers. It used to fail the
whole read. Any other failure still fails the read. A saved-file answer
carries `unavailable_item_classes: []`, since it lists every item and names
what it cannot measure in `unmeasured_item_counts`.

The saved file now measures text boxes, as KiCad does: their corners, or the
four `pts` KiCad writes for a turned box, plus half the stroke width whether or
not the border is drawn. Text overflowing the box does not count. Board text
boxes move from `unmeasured_item_counts` to `measured_item_counts`
(`text_boxes`). Footprint text boxes count toward their footprint's box, except
on `Cmts.User`, `Dwgs.User`, `Eco1.User`, `Eco2.User` or a private layer, and
`footprint_text_boxes` is gone from `unmeasured_item_counts`. A saved-file
extent can therefore grow where a board has text boxes.

A footprint point or a via layer whose `size` is present but unreadable is now
skipped and counted in `skipped_item_count`. The point used to take the 1 mm
default, and the via used to keep its base diameter (#688).

## Unreleased: `update_pcb_from_schematic` places footprints with their library data (patch release)

Footprints that `update_pcb_from_schematic` added used to reach the board with
only their pads, drawings and Reference/Value fields. Everything else the library
footprint carries was left at its default:

- the mounting style (`smd`, `through_hole`) and exclusion flags from `(attr …)`;
- the description and keywords;
- every 3D model.

As a result, KiCad treated each synced part as unspecified. `export_3d` with its
default arguments left all of them out of the STEP, and KiCad's DRC flagged each
one as `lib_footprint_mismatch`.

A footprint the sync adds now carries all of these from its library. DNP still
comes from the schematic, overriding a library `dnp`, as in KiCad's own Update
PCB from Schematic.

The post-apply readback also checks each footprint's instance attributes and 3D
model files against what was sent. The attributes are the mounting style,
`board_only`, `exclude_from_pos_files`, `exclude_from_bom`,
`allow_missing_courtyard`, `allow_soldermask_bridges` and `dnp` (DNP as finally
sent, after the schematic's override). A difference is reported in `diagnostics`
as `board_readback_differs`, the same way a changed drawing count is reported.

`update_footprints_from_library` uses the same readers, so it now accepts a 3D
model hidden with KiCad 10's `(hide yes)`. 16 models in KiCad 10.0.5's own
library are written that way, and the refresh used to refuse those footprints.
Both tools now refuse a model whose `(opacity …)` is present but not a number,
where it used to be read as fully opaque. An absent opacity still defaults to
fully opaque.

Library properties (Datasheet, Description and custom fields) and each field's
layer and visibility are not part of this change (#789).

## Unreleased: grid-snapped coordinates are written as KiCad writes them (patch release)

A point snapped to the 1.27 mm grid is now rounded to the six decimals KiCad
writes. `bulk_move_schematic_components` used to write a symbol at
132 × 1.27 as `(at … 167.64000000000001 …)` and report the same value as
`placements[].new_y`. It now writes and reports `167.64`, and `add_wire`'s
`added_wire` echo is rounded the same way. The values differ by less than
1e-12 mm; nothing else in the request or response changes (#744).

## Unreleased: `open_schematic_viewer` reports a viewer that exits during startup (patch release)

`open_schematic_viewer` used to return `launched: true` as soon as the viewer
process spawned, even when it crashed straight away, for example on Linux with
no `DISPLAY` or `WAYLAND_DISPLAY`. It now watches the viewer for one second. If
the viewer exits in that time, the call is an error whose message gives the exit
status and the last 20 lines of the viewer's stderr, each cut to 500
characters. A viewer that is still running after that second gets the same
successful response as before. Every successful call now takes about one second
longer, and on the stdio transport no other request is answered during it.

The viewer no longer inherits the server's stdin and stdout, which carry the
stdio transport's JSON-RPC stream. Its stderr is read by the server and written
to the server log as `schematic_viewer` warnings, so that output now stops when
the server exits (#702).

## Unreleased: `get_board_extents` reads the live board and measures every item (minor release)

`get_board_extents` used to ask KiCad for the box of an empty item list.
KiCad 10.0.5 answers that with no boxes on every board, so the IPC branch never
answered. The tool then discarded the failure and answered from the saved file,
using only top-level `gr_line` endpoints and footprint anchor points (#688).

It now lists each class of board item and has KiCad measure every one in
`BBM_ITEM_ONLY` mode, which leaves footprint text out. It reads through the same
board-source contract as `get_layer_list`:

- **New argument:** an optional `board_source` (`auto`, `live`, `saved`). The
  default, `auto`, answers from KiCad when it holds the board.
- **When KiCad holds the board but cannot complete the read,** the call is
  refused rather than answered from a file that may be older than the editor.
- **The saved file is measured the way KiCad measures a live board:** pads,
  graphics with stroke width, tracks and arcs with width, vias and zone outlines.
  It agrees with KiCad item by item on its demo boards.
- **What the file cannot be measured for, it names:** board text, dimensions,
  text boxes, targets and the like are counted in `unmeasured_item_counts`.

Response changes:

- **New fields:**
  - `item_count`;
  - `measured_item_counts` and `unmeasured_item_counts`, objects keyed by item class;
  - `skipped_item_count` (unreadable items in the saved file);
  - `shared_kiid_count` (items KiCad listed under a KIID it had already listed);
  - `sources` (`{"bounds": "ipc"}` or `{"bounds": "saved_board"}`);
  - `source_evidence`.
- **`source`** still reads `ipc` or `file`.
- **A board with no items** now returns `null` for `x_min`, `y_min`, `x_max`,
  `y_max`, `width` and `height`, with `item_count: 0`. It used to return a zero
  box with `source: "empty"`.
- **Values change:** a saved-file answer now includes pads, tracks, vias, zones
  and stroke widths, so it is usually larger than before; a live answer is
  KiCad's own measurement.

`update_pcb_from_schematic` measures the live board the same way, and stages new
footprints 5 mm to the right of it. It used to stage them beside the page origin
(0, 0), because it read KiCad's empty answer as an empty board. Staged positions,
and therefore `plan_revision`, differ from plans computed before this change.
Apply already requires a fresh dry run.

`update_pcb_from_schematic` stages the footprints it adds beside the same live
measurement, and now says what that measurement covered. Its dry-run and apply
responses gain `staging`:

- `basis` is one of:
  - `complete_geometry`: every class was listed and measured;
  - `partial_geometry`: staged beside what KiCad measured, without the classes
    listed below (on KiCad 10.0.5, every board's tables and generators);
  - `empty_board`: every class was listed and none held an item;
  - `no_measured_geometry`: nothing was measured, but some classes could not
    be listed, so the board is not known to be empty. Staging starts at the
    origin.
- `unavailable_item_classes` uses the same shape as `get_board_extents`.

`staging` is `null` when the sync was refused before it read the board. It
never refuses a sync: staging is a starting position.

## Unreleased: `check_freerouting` reports where it searched (minor release)

The optional `jar_path` argument of `check_freerouting` and `route_specctra_dsn`
points to a local JAR. When omitted, both tools search the directories named by
`KICAD<major>_3RD_PARTY` in descending major version order. They then search
existing `<major>.<minor>` directories under `$KICAD_DOCUMENTS_HOME`,
`$HOME/Documents/KiCad`, `$HOME/.local/share/kicad`, and on Windows
`$USERPROFILE/Documents/KiCad`, newest version first. Each
version contributes its `3rdparty/plugins` path. The final locations are
`freerouting.jar` in the server's working directory, `/usr/local/lib/freerouting`,
`/opt/freerouting`, and every directory on `PATH`.

When nothing is found, `check_freerouting` adds `searched_locations`: one
entry per location visited, with `kind`, `location_path`, `max_depth` and
`exists`, read from the server's own environment. `location_path` is always
absolute: a relative value from the environment is reported against the
server's working directory, where the search reads it. A location reached twice, such as the
`Documents` plugin folders when `HOME` and `USERPROFILE` are the same
directory, is searched once. When `jar_path` is passed and is not a file, it
reports `checked_path` and says so instead of giving download advice.
`route_specctra_dsn` now refuses such a `jar_path` with `file_not_found` naming
the path, where it used to answer "install Freerouting or pass jar_path"
(#787).

## Unreleased: `suggest_jlcpcb_alternatives` matches KiCad footprints and ranks by library type (minor release)

`suggest_jlcpcb_alternatives` used the last `_` segment of the footprint ID as
the package, so every standard KiCad footprint (`C_0402_1005Metric` becomes
`1005Metric`) matched nothing and returned `[]`. It now maps the footprint to
the package names LCSC uses: two-terminal chip parts to their imperial size
(`0402`), named discrete packages through a measured alias table (`SOT-23`,
`SOT-223`, `SOD-123`, `SMA` and others), and SOIC, SOP, TSSOP, MSOP, SSOP,
quad flat and leadless ICs by pin count and body size. Packages are compared
exactly, so `0402` no longer also matches `0402x4` arrays. A value without a
library prefix is still taken as LCSC's own package name, so `footprint: "0402"`
keeps working. A library footprint with no known LCSC package is refused with
`invalid_argument` on `footprint`, where it used to return an empty list.

The value now matches as a whole value in the description or the
manufacturer part number: no digit or `.` may come directly before or after
it. `10k` used to match `110kΩ` and `510kΩ`, and `20pF` matched `220pF`. Unit
spellings are not converted; `100nF` does not find `0.1uF`. An empty value is
refused.

Results used to be ordered by price alone. Parts with fewer than `min_stock_count`
units in stock (new, default 100) are now excluded. The rest are ranked Basic,
then Preferred, then Extended when `prefer_basic` (new, default true) is on,
then known price before unknown, price ascending, stock descending and LCSC
number. A stored price of 0 is treated as unknown (#582): it sorts after every
known price, and `max_price_usd` excludes it. The response adds
`package_match` (the rule and the LCSC names searched), `value_match`,
`ranking` (the criteria and the effective settings), `count`, `matched_count`
and `exclusions`, which counts the parts the stock floor and the price limit
removed (#785).

## Unreleased: LCSC datasheet lookups report their outcome

`get_datasheet_url` still prefers the local catalog. Online lookups read LCSC's
`pdfUrl` and fall back to the older `dataManualUrl` when the primary value is
absent. Its `lookup` object records the source and status (`found`, `not_found`,
or `error`), with a diagnostic for failures. `enrich_datasheets` exposes the same
information in `lookups`, keyed by part number. A failed lookup does not write a
Datasheet field for that part. Existing fields still follow `overwrite_existing`.

## Unreleased: `konnect init` refreshes stale Claude hook matchers (patch release)

A hook's `matcher` is built from the tool registry, so it changes when a board
tool is added, renamed or reclassified. `konnect init` used to skip any hook
whose command was already in `~/.claude/settings.json`, leaving an older
install matching the old tool set. It now rewrites the matcher of an entry that
holds only Konnect's handler. When a user handler shares that entry, Konnect's
handler moves to a new entry with the current matcher, and the user's handler
keeps its own. An install whose matcher is already current is not rewritten.
Extra copies of Konnect's handler, such as a hand edit can leave, are removed
so that each hook runs once.
The `Hooks: N entries patched` count now includes refreshed entries and a
removed legacy handler, so it is non-zero whenever the hook settings changed
(#739).

## Unreleased: hierarchy instance maintenance

Schematic writes recognize the top-level files and effective root UUIDs in
`schematic.top_level_sheets` in KiCad 10 projects. Add, duplicate, repoint, and
delete reconcile saved instance paths for affected sheets and symbols in a
single file transaction. In a repoint, surviving placement metadata carries
forward when the old and new paths can be matched uniquely.

New pages use the larger of the current live pages and the recorded allocation
history across the project's roots. Konnect saves that history in
`.konnect-sheet-pages.json` in the project directory. Keep that file with
copies that need to preserve the allocation history. Explicit
`renumber_sheet_pages` can reassign existing pages and leaves the saved
allocation history in place. Pages deleted before Konnect could record them
are outside that history.

On a stale sheet, call `repair_sheet_instances` in the `sch_hierarchy` toolset
with `schematic` set to the file path. The default dry run reports the symbol
guard's diagnosis and proposed changes for the selected file. Pass
`"apply": true` to commit and verify the repair. Projects whose ownership
cannot be proved, including conflicting project owners, require manual
inspection.

## Unreleased: `create_schematic` and `set_schematic_page` move to `sch_hierarchy` (minor release)

`create_schematic` and `set_schematic_page` move from the `sch_components`
toolset to `sch_hierarchy`. Both act on a whole sheet file rather than on a
symbol: one creates the file, the other sets its paper size and orientation.
Their names, arguments and responses are unchanged.

A client that loads only `sch_components` and then calls either tool now gets
`toolset_not_loaded` naming `sch_hierarchy`; load that toolset as well. With
`auto_load_toolsets` enabled the call loads it automatically, as before.

`sch_components` drops to 18 tools and `sch_hierarchy` rises to 14. The two
freed slots leave room under the 20-tool toolset cap for a symbol-mirroring
tool (#450).

## Unreleased: autonomous placement apply retired and decoupling evidence narrowed (#754)

`auto_place_from_schematic` is now a deprecated diagnostic planner only. Its
default dry-run still returns the deterministic proposed layout and placement
scores, with `applied: false`, `plan_status: "blocked"`, and a reason explaining
that autonomous whole-board mutation is retired. Passing `dry_run: false`
returns structured `plan_blocked` before any board write. Callers should make
small, explicit `move_component` operations, read the requested board back
after each batch, and run placement scoring and DRC before continuing.

`score_placement` no longer treats a shared ground rail as proof that a
capacitor decouples the nearest IC. A decoupling-distance deduction now requires
the capacitor and IC to share a non-ground net used by no more than eight
distinct references. The response adds `decoupling_associations`, which names
the qualifying net and its fanout, and `unproven_decoupling_caps`, which explains
why no conservative association was made. The existing `uncoupled_caps` field
is retained for compatibility. Scores can therefore increase on boards whose
previous apparent cap-to-IC pairing was supported only by a board-wide rail.

The deprecated `refine_placement_force_directed` planner continues to block
non-improving plans, including score ties. Use explicit moves when a
score-neutral change is justified by design intent rather than weakening this
safety gate.

## Unreleased: bounded schematic-transfer create groups (#658, terminal increment)

`update_pcb_from_schematic` now sends creates in ordered groups of at most 32
footprints. All groups and updates remain inside one recovery-enabled KiCad
commit: successful publication produces one Undo entry. Applied counts are
reported only after the whole transaction publishes. The first rejected,
malformed or late response stops the apply; there is no automatic group retry
or partial publication. Known failures drop the transaction; bounded late-reply
recovery and unknown-outcome reporting remain as described below.

This is an item-count bound, not a request-byte bound or a guarantee against
KiCad listener limits/timeouts. There is no new input, general timeout setting,
automatic publish-on-readback, or change to other creation tools.

Live acceptance on KiCad 10.0.6 / Windows created 70 real-footprint instances
in 32/32/6 groups, observed all references, and verified one native Undo restored
the entire pre-apply serialized board. Redo restored the entire published state;
a final Undo left the disposable board unchanged. The ignored regression is
`sync_chunk_live_one_undo_restores_entire_board`; run it only with a disposable
sole open board identified by `KONNECT_LIVE_CHUNK_BOARD`. Its native action names
are version-specific test probes, not a new production API.

## Unreleased: unknown IPC outcomes (#658, first increment)

A delivered IPC request whose receive fails, whose envelope cannot be decoded,
or whose status is missing is no longer reported as a KiCad rejection. A failed
transaction rollback also makes the outcome unknown and preserves the original
error. Shared live-board reads/writes return an error with
`error.kind: ipc_outcome_unknown`, `error.board_state: unknown`,
`error.retry_safe: false`, and `error.reason`. `update_pcb_from_schematic`
preserves this error instead of converting it to a preflight `conflict`.

Do not retry a mutation or edit the saved file on this result. Inspect and
reconcile the requested live board first: some or all of the mutation may have
been applied. Konnect does not send a blind transaction drop after an uncertain
operation or publish. The diagnostic includes the known commit identifier, but
does not claim a successful rollback. Known API refusals retain their existing
classification and ordinary failed batches still attempt a drop.

The second increment opts only `update_pcb_from_schematic` into bounded
late-reply recovery. It captures the serialized live target before beginning
the transaction. One receive remains alive for the ordinary 30-second window
plus a 30-second recovery allowance; NNG cancels the request if the receive
itself times out, so Konnect does not cancel at the ordinary boundary or resend
the request. A reply arriving after the ordinary window aborts the apply.
The remaining recovery allowance is shared by exact-target checks, dropping
the known commit, and observing a fresh serialized snapshot. Confirmed drop
plus a byte-identical snapshot of the same document returns an **error**, not
success: `error.kind: ipc_batch_recovered`, `board_state: unchanged`,
`drop_confirmed: true`, `retry_safe: false`, and `reason`.

No reply, malformed envelope, failed drop, changed target, unequal snapshot,
or exhausted recovery budget remains `ipc_outcome_unknown`. A late publish
reply never triggers an automatic drop. Request-timer resends are disabled
on this scoped client; NNG peer-disconnect retransmission is not an exactly-once
guarantee. Neither outcome authorizes automatic retry or saved-file fallback.
Other tools keep their existing timeout. No new tool or timeout setting is
introduced. Chunking and its live one-step-undo evidence remain tracked in
#658, which this partial increment does not close.

## Unreleased: sheet-pin geometry findings

`validate_sheet_pins` keeps its read-only `issue_count` / `issues` response,
and now counts stored sheet pins whose position disagrees with their
rotation-selected edge or lies past its corner. New geometry entries have
`kind: pin_position_mismatch` (or `invalid_pin_rotation` when no edge is
identified), `schematic`, `sheet`, `file`, `pin`, `stored_position`,
`expected_edge`, `error`, and `recovery`. An expected edge names its side,
fixed axis/coordinate and the other axis's finite span. An invalid rotation
has no expected edge. Existing label-name and missing-child findings remain.

Inspect these findings before loading/resaving in KiCad: KiCad may relocate
an inconsistent pin onto another pin and join their nets without an ERC
warning. Correct the intended side/position explicitly with `edit_sheet_pin`
and verify the netlist. The validator does not modify either schematic, and
the existing add/edit behavior when `side` is omitted is unchanged (#687).
## Unreleased: reading the board's physical stackup (minor release)

The `pcb_board` toolset adds `get_board_stackup`. It reads the physical
stackup of the board KiCad holds open through `GetBoardStackup`: each layer's
type, thickness and material, dielectric εr and loss tangent, the copper
finish, impedance control, edge settings, and the board thickness KiCad
computes from the stack.

`findings` lists fabrication values the board leaves unspecified and, when the
optional `expected` stackup is given, every value that differs from it. The
tool is read-only and requires the requested board to be open in KiCad; it
never reads the board file in its place. KiCad 10 declares
`UpdateBoardStackup` but does not implement it, so changes are made in Board
Setup (#716). This is an additive tool and response surface planned for the
next minor release.

## Unreleased: installed guidance drift is reported (minor release)

`get_installation_info` adds a `guidance` object (#728). From the standalone
binary it holds `probe_status: "ok"`, `bundle_version`, and one entry each for
`claude` and `codex`: a `state` (`not_installed`, `current`, `out_of_sync`),
the install `marker` (`path`, `version`, `legacy`) or `null`, and per-item
`files` and `hooks` whose `status` is `current`, `different`, `missing`, or
`unreadable`. A `different` hook adds a `reason`: `legacy_handler` or
`other_executable`. `marker.version` is `null` when the marker is not a plain
version string. A client with no marker and no installed file is
`not_installed` even if hooks remain, since `uninstall` removes only the hooks
of the binary that runs it. An embedded or library server reports
`probe_status: "not_available"`.

The server checks each client once per installed guidance version, identified
by the install marker alone. A new binary over the same marker does not
rescan. The first start for a marker scans and records the
state in `~/.konnect/.guidance-checked-claude` or `.guidance-checked-codex`.
`konnect init` and `konnect uninstall` delete that client's record, so a
re-init with the same version is checked again.
Each client entry carries `checked`: `now` when this process scanned, or
`earlier` when it reuses the record. An `earlier` entry has `state` and
`marker` but no `files` or `hooks`.

The `initialize` result gains `instructions`, present only on the first
`initialize` after a scan that found a client `out_of_sync`. It holds one line
per such client, naming the marker version and the `konnect init` command to
run. Later starts with the same install marker omit it.

`konnect status` prints `[current]`, `[different]`, `[missing]`, or
`[unreadable]` for each skill file, agent, and hook in place of `[+]`/`[-]`,
and a closing `Guidance:` state line.

Nothing is installed or rewritten; the only files written are the two
records. A differing file is not classified as stale
or user-modified, because the version-only marker cannot tell them apart.

## Unreleased: opt-in custom fields in `batch_edit_schematic_components` (minor release)

`batch_edit_schematic_components` adds an optional `create_missing` boolean,
defaulting to `false`. Existing calls remain update-only. When it is `true`, a
missing custom field from an edit's `fields` object is created on every placed
unit of that component; a field already present on some units is updated there
and created on the remaining units in the same atomic file write.

Built-in properties remain update-only, and `Reference` cannot be routed
through `fields`. Custom field values must be strings. Duplicate assignments to
the same component and field are skipped after the first and reported in
`errors`, preserving the tool's existing partial-batch response contract.

Each successful field result adds `updated_units` and `created_units`; each
component result adds `updated_fields` and `created_fields`; the top-level
response adds `updated_unit_copies` and `created_unit_copies`. The existing
`updated_count`, `updated`, and `errors` fields keep their meanings.

## Unreleased: placed-footprint 3D-model editing (minor release)

The `pcb_components` toolset adds `set_placed_footprint_models`. It can inspect
the ordered 3D-model entries on one exact placed footprint, then append,
replace, or remove one zero-based entry. Every mutation requires the exact
`models_revision` returned by a current inspection and updates the complete
parent footprint through live KiCad IPC in one undo step.

Each model carries its path, offset, rotation, scale, visibility, and opacity.
Success is derived from a fresh readback; a changed precondition is refused as
`stale_target`, and an unconfirmed post-mutation state is reported as
`mutation_outcome_uncertain`. The tool requires the requested board to be open
in KiCad and never rewrites the board file behind the editor. This is an
additive tool and response surface planned for the next minor release.

## Unreleased: `route_pad_to_pad` reads its pads from the live board (patch release)

`route_pad_to_pad` wrote its tracks to the board open in KiCad but read the two
pad positions from the saved `.kicad_pcb`. After any unsaved move, including
one made by `move_component`, the track ended where the pad had been and the
call still reported `routed: true` (#700).

Both pads are now read from the board open in KiCad, the same lookup
`get_component_pads` makes first. The response adds `source: "ipc"`, and
`from` / `to` carry the live coordinates the tracks were drawn between. The two
segments of an L-bend are sent in one `CreateItems` rather than two. Arguments
are unchanged.

A footprint that is in the saved file but not on the live board is refused
with `Footprint 'X' not found on the board open in KiCad`, and a missing pad
with `Pad 'N' not found on 'X'`. Both are tool errors, and no track is written.
Before, the first case routed to the saved position, and a pad missing from
the file failed as an unclassified error rather than a tool result.

## Unreleased: `side` on the sheet-pin tools (minor release)

`add_sheet_pin`, `edit_sheet_pin`, and `import_sheet_pins` take one optional
`side`: `right`, `left`, `top`, or `bottom`, written as the KiCad rotations
`0`, `180`, `90`, and `270`. KiCad reads a sheet pin's edge from that rotation,
so `top` and `bottom` were unreachable: `add_sheet_pin` and `edit_sheet_pin`
had no rotation input at all and always wrote `0`, and `import_sheet_pins.side`
accepted only `right` and `left`.

Omitting `side` keeps the existing behavior exactly — the pin is written at
rotation `0`, on the right edge, and its position is not checked. **No existing
call changes meaning**, and nothing a caller could do before is refused now.

Supplying `side` also selects validation. The position is checked against the
named edge on both axes — the coordinate the edge pins the pin to, and the span
it runs along, corners inclusive — and a point that is not on it is refused with
`invalid_argument` naming the offending axis, before anything is written. Such a
point was previously written and then relocated by KiCad on load, so a caller
that starts passing `side` can see a refusal where it used to see a success
whose file did not describe the pin the editor showed. Surfacing that is what
the argument is for; omit `side` to keep the old behavior.

`import_sheet_pins` stacks a `top` or `bottom` import along the edge in x, as a
`right` or `left` import stacks down it in y, and continues after the pin that
reaches furthest along the edge it was given rather than after every pin on the
sheet or after a count of them — an edge holding pins in slots 1 and 3 is filled
through slot 3, so the import takes slot 4 and the gap at slot 2 is left alone.

**This can refuse an import that previously succeeded.** A single pin sitting on
an edge's last slot fills it through that slot while every slot before it stays
empty; the import continues after the furthest pin rather than filling the gap,
so it now returns an error where it used to place pins into the free space. The
refusal says how many slots below the outlying pin are empty and names moving or
deleting that pin as the remedy, rather than sending the caller to `edit_sheet`.
An imported pin is never written onto a coordinate something already stands on.
The stack still continues after the furthest pin genuinely on the edge rather
than filling gaps below it, but any slot already occupied is stepped over — by a
pin the rotation cannot attribute to an edge, by one `edit_sheet` stranded past
the end when it shrank the sheet, and by the corner KiCad would clamp such a pin
back onto. A count of those pins is not enough: it says how many to step past,
not where they are, so an import of several labels used to walk onto them.

Edge capacity is measured with the same slack the slot arithmetic uses. A span
that is an exact number of slots long does not divide to an exact integer once
it has been through a subtraction, so an edge could be judged one slot shorter
than it is — which decided whether a pin counted as being on the edge at all,
and so whether an import could overwrite it. It
derives every position itself, so it validates every one of them against that
edge before it writes any: an import that would run past a corner is refused
entire, with nothing written, rather than letting KiCad clamp the overflow onto
the corner. A sheet whose labels no longer fit on one edge therefore returns an
error where it previously returned success over a silently relocated pin.

Response `x`, `y`, and `side` are derived from the sheet pin read back out of
the committed file rather than echoed from the request; `import_sheet_pins`
reads `side` off a pin it actually saved and reports `null` when it saved none.

`edit_sheet_pin` gains `changed` and `requested_fields` next to the existing
`changed_fields`, matching `edit_sheet`. `changed_fields` now carries `side`
only when the rotation actually differs, so restating the edge a pin is already
on is reported as the no-op it is and commits nothing. The other fields keep the
behavior they had. Existing response fields keep their names and their meanings.

No tool, argument, or existing response field was renamed or removed. This
additive schema and response change is planned for the next minor release.

## Unreleased: `batch_connect_to_net` takes `connect_to_net`'s placement options (minor release)

`batch_connect_to_net` could only put a local label on each pin endpoint.
`connect_to_net` draws a wire stub, lets the caller choose its direction and
can place a global label, so a sheet built with the batch tool looked
different from one built pin by pin (#701).

The batch tool now takes `stub_length`, `direction` and `label_type`. Each one
applies to every pin in the call, and an explicit value places exactly what
`connect_to_net` places with the same value. The defaults keep the old output:
`stub_length: 0` (label on the endpoint, no wire), `direction: "auto"` and
`label_type: "net_label"`. `stub_length` must be `0` or more. Unlike
`connect_to_net`, `0` draws no wire at all rather than a zero-length one.
(Since #37 `connect_to_net` does the same.)

Each pin gets its own stub wire. Where a label of the net already sits at a
stub's end, from the file or from an earlier pin in the call, the batch reuses
that label instead of stacking a second one. An entry is `deduplicated` only
when the pin's wire and label both already exist.

`net` is accepted as an alias of `net_name`. Giving both with different values
is refused with `invalid_argument` on `net`, and nothing is written. Giving
neither is `invalid_argument` on `net_name`, as before.

A call that uses the defaults gets the same response as before. When any
option differs from its default, each `added` entry also reports `direction`,
`label` (`x`, `y`, `rotation`) and, for a drawn stub, `wire`. The top level
then also reports `stub_length` and `label_type`.

## Unreleased: `reload_server` and `get_installation_info` follow a replaced binary on Linux (patch release)

On Linux, once an update replaced the file at the serving binary's path,
`/proc/self/exe` gained a ` (deleted)` suffix. Both tools used that path
literally: `reload_server` failed with "could not open the Konnect binary at
… (deleted)", and `get_installation_info` reported
`binary_on_disk.probe_status: "launch_failed"` (#699).

When that suffixed path does not exist, both now use it without the suffix,
which is the installed path holding the update. `reload_server` probes and
loads that file under its existing version checks. `get_installation_info`
reports it as `runtime.executable_path` and probes it for `binary_on_disk`, so
`newer_than_running` reflects the pending update. Other platforms, and a
Linux binary that was not replaced, are unaffected.

## Unreleased: an omitted reference keeps the library prefix (patch release)

`add_schematic_component` and `batch_place_components` wrote a bare `?` when
the caller passed no `reference`, dropping the library symbol's prefix.
`annotate_schematic` then numbered the symbol `1`, and a `#`-prefixed symbol
such as `power:PWR_FLAG` lost the `#` that keeps it off the board (#669).

The default is now the library `Reference` property plus `?` (`R?`, `#FLG?`),
as eeschema places a symbol, so annotation yields `R1` and `#FLG01`. It
appears in the written symbol, its `(instances …)` records and the response's
`fields.Reference`. A library symbol with no `Reference` property still gets
`?`. An explicit `reference` is unchanged, and so is `batch_place_components`'
failure entry, which still reports `"reference": "?"` for an entry that named
none.

## Unreleased: `run_erc` reports coordinates that can be found on the sheet (minor release)

KiCad's ERC **JSON** writer divided every violation coordinate by 100, from
the release that introduced it (8.0) through 10.0.6: it formatted schematic
internal units through `pcbIUScale` (1e6 IU/mm) where the text report used
`schIUScale` (1e4 IU/mm). `run_erc` reads that JSON, so a pin
`get_schematic_pin_locations` puts at `(100.33, 104.14)` came back from
`run_erc` at `(1.0033, 1.0414)` — a location that cannot be found on the sheet
(#541). Upstream fixed it in `6d8e1fe` for KiCad 10.0.7
([kicad#25582](https://gitlab.com/kicad/code/kicad/-/issues/25582)).

`run_erc` now checks the `kicad_version` the report states — the binary that
wrote those numbers — and says what it did in a new `coordinates` object:

- `status: "corrected"` — an affected version wrote the report; every `x`/`y`
  was multiplied by 100, and `scale_applied` says so. This is the change a
  caller sees: coordinates from KiCad 10.0.6 and earlier are now 100× larger,
  and match `get_schematic_pin_locations` for the same pin.
- `status: "verbatim"` — KiCad 10.0.7 or newer wrote it; coordinates are
  KiCad's own, untouched.
- `status: "withheld"` — the version could not be placed on either side of the
  fix (no `kicad_version`, an unrecognized one, or a development build, whose
  version cannot date it against the fix). No `x`/`y` is reported at all;
  KiCad's raw numbers ride along as `kicad_reported_x`/`kicad_reported_y` on
  the violation and on each item, deliberately under a name that is not a
  location. `coordinates.reason` says why.

`run_erc`'s optional `output` file changes with it: it used to hold the
filtered violation array alone, and now holds the whole response — the same
JSON the tool returns, with `violations` under that key beside `coordinates`.
That file is the copy handed to another tool or another person, so it must not
carry a coordinate without the block saying what the coordinate is worth. A
consumer of that file reads `<file>.violations` where it used to read the
top-level array.

One case the boundary cannot see: a KiCad built from the 10.0 branch between
the 10.0.6 release and the 10.0.7 one carries the fix but still stamps its
reports `10.0.6`, because `kicad_version` comes from `KICAD_SEMANTIC_VERSION`,
which upstream leaves at the last released version until the release commit
bumps it. Such a build reports correct coordinates and `run_erc` will multiply
them by 100. Nothing in the report distinguishes it from the affected release.
Released KiCad builds are unaffected, and only released builds are the
supported contract: an in-between branch build is outside it (maintainer
decision on #541). If you run a self-built 10.0-branch KiCad, check `coordinates.kicad_version` against your own build and treat a
`"corrected"` status from it as the one case where the correction is wrong.

`pcb drc` has its own report writer and never carried the defect, so
`run_drc`, `get_drc_violations` and every DRC coordinate are unchanged.

A caller that compensated for the scaling itself must stop: read
`coordinates.status` instead, and multiply only when something else says to. A
caller that reads `x`/`y` unconditionally must handle their absence when
`status` is `withheld` — where it previously received a number that could be
off by 100× with nothing saying so. KiCad scales the lengths quoted inside its
own violation *text* the same way ("Horizontal Wire, length 0.1270 mm" for a
12.70 mm wire); Konnect does not rewrite KiCad's prose, and
`coordinates.reason` states that.

## Unreleased: `run_erc` refuses a report it does not recognise (patch release)

`run_erc` decoded kicad-cli's JSON report leniently: a missing or wrong-typed
`sheets` array produced an empty violation list, and a sheet without a
`violations` array was skipped. Zero violations is what a clean schematic looks
like, so a report Konnect did not recognise — the configured `kicad_cli` not
being KiCad's, a wrapper script, a truncated file, a future schema — was served
as `total: 0, errors: 0, warnings: 0` (#581). `run_drc` already refused the
equivalent DRC case.

`run_erc` now returns an error that says what was wrong: no `sheets` array
(naming the top-level keys it found), an empty `sheets` array, or a sheet with
no `violations` array (naming the sheet). kicad-cli writes all three for every
schematic; a blank sheet still reports its root with `"violations": []`
(measured on 10.0.5), so a real ERC run is unaffected. Fields the schema leaves
optional (`items`, `pos`, `uuid`) stay optional. No argument or success-path
response field changed.

## Unreleased: placement stops trusting the outline's bounding box (minor release)

`score_placement`, `auto_place_from_schematic` and
`refine_placement_force_directed` treated every Edge.Cuts outline as its
bounding box (#594). On a concave, notched, rounded, rotated or
multi-boundary board, a part could sit inside the bounding box but off the
board and still score as inside it, or be placed there.

Konnect now classifies the outline. It is `rectangular` only when it is
provably an axis-aligned rectangle: a single `gr_rect`, a four-vertex
`gr_poly` whose edges are the rectangle's four sides in order, or four
`gr_line` segments that are its four sides, each once. Any other outline
that parses is `unproven`, and there is no containment engine for those
shapes: the bounding box is reported as advice, never as proof.

- **`score_placement`** adds `outline_shape` (`"rectangular"`, `"unproven"`
  or `"missing"`) and `outline_unproven: bool`. On an unproven outline the
  `outside_outline` hard failure and the connector-edge check are skipped,
  and the verdict is the new `outline_unproven` instead of `pass`. Verdict
  precedence is `hard_fail`, then `outline_missing`, then
  `outline_unproven`, then `pass`. A rectangular outline scores exactly as
  before.
- **`auto_place_from_schematic`** and **`refine_placement_force_directed`**
  refuse an unproven outline with `error.kind: "plan_blocked"`, naming the
  operation and the advisory bounding box, whether `dry_run` or apply was
  asked for. Nothing is planned or written. A rectangular or missing
  outline behaves as before.
- **`place_decoupling_caps`** reports `outline_unproven` in its planned
  verdict and blocks application on an unproven outline. A dry-run can
  expose the blocked plan, but its advisory bounding box cannot authorize
  a write.

No argument changed. A caller that treated `score_placement`'s `pass` as the
only non-failing verdict must also handle `outline_unproven`. On such a
board, place parts with small explicit moves and check the saved board with
KiCad DRC.

## Unreleased: configuration tools refuse a file they cannot use (minor release)

`load_user_config`, `save_user_config`, `load_project_config`,
`save_project_config`, `get_effective_config`, `add_design_rule` and
`list_design_rules` treated a preferences file that failed to parse, or failed
to read for any reason, as if it did not exist. The load answered with
Konnect's defaults and said "User preferences loaded."; the next save then
wrote those defaults, plus the one key being set, over the user's file (#580).

A configuration file now has four states that are never merged:

- **absent** — the defaults, and the response says so: `source: "defaults"`
  (`"file"` otherwise). `load_user_config` still leaves the defaults on disk
  for the user to edit, and reports `persisted: true|false` with
  `persist_error` instead of discarding a failed write. `load_project_config`
  writes nothing, as before.
- **loaded** — unchanged.
- **malformed** (invalid JSON, or a root that is not an object) and
  **unreadable** (permissions, a directory at the path, invalid UTF-8) — a
  structured refusal, `error.kind: "invalid_configuration"`, carrying `path`
  and a `reason` starting `malformed_json:` or `unreadable:`. Nothing is
  written. Repair or move the file and retry.

The saves (`save_*_config`, `add_design_rule`) refuse in the same two states,
keep every other key, persist with an atomic conditional write against the
text that was read (an atomic no-clobber create when there was no file), and
answer from the file as read back. They add `path` and `created`. A
persistence error, including the conditional writer's `conflict`, is
`mutation_outcome_uncertain` under this configuration tool's conservative
recovery contract, so read the file before retrying. The shared writer now
distinguishes a pre-commit `conflict` from post-commit
`mutation_outcome_uncertain`; configuration tools still require inspection
before retrying persistence failures. The one no-write
statement is a file that appears while Konnect is creating one, which is a
`conflict`. `get_effective_config` and `list_design_rules` add `sources:
{user, project}` (`"file"`, `"defaults"`, or `"not_configured"` when there is
no project directory) and refuse, naming which file, rather than merge
defaults in place of one that cannot be used.

No argument changed. A caller that relied on a broken preferences file being
silently reset must now repair or remove it.

## Unreleased: configuration writes validate settings and the effective view combines design rules

`get_effective_config` returns user rules followed by project rules as strings
in `effective_config.design_rules`. The top-level `design_rule_sources` list
provides the same order with entries `{rule, source}`, where `source` is
`"user"` or `"project"`. Other preferences retain project override semantics,
including replacement of arrays such as `sourcing.avl`. An absent project
configuration adds no overrides.

`save_user_config` and `save_project_config` validate key paths and incoming
values against known settings. They reject unknown keys, malformed paths,
incorrect types, and values outside supported ranges with `invalid_argument`.
Pass `value: null` to remove an existing known key from the selected file.
Removing a project override exposes the corresponding user setting when it
exists. Project-scoped writes require an existing directory.

`add_design_rule` accepts `scope: "user"` or `scope: "project"` and defaults to
project scope. It trims the requested rule and rejects a blank rule or a
duplicate in that scope. Existing rules and unrelated settings are preserved.

## Unreleased: `get_schematic_component` and `list_schematic_components` return every property (minor release)

Both tools answered from a fixed list of keys, so neither reported a custom
property such as `LCSC` or `MPN` (#679).

Each now carries one `properties` object: every property on the placed symbol
by name, standard and custom alike. `get_schematic_component` reads it from the
lowest-numbered unit, the unit that already supplies `x`, `y` and `uuid`; each
`list_schematic_components` row reads its own unit. A name repeated on one
symbol reports its first value, the one `value` and `footprint` are read from.

No tool, argument, or existing response field was renamed or removed.

## Unreleased: `add_power_symbol` snaps to the schematic grid (patch release)

`add_schematic_component` and `batch_place_components` snap the requested
position to KiCad's 1.27 mm schematic grid; `add_power_symbol` wrote it as
given (#662). Wires and labels are snapped too, so a power symbol left off the
grid could not be reached by them: ERC reported the endpoint off grid and the
power pin unconnected.

`add_power_symbol` now snaps like the other two placers. No argument or
response field changed. `x` and `y` in the response were already read back
from the committed file, so they now report the snapped position. A request
that was on the grid, which includes any pin endpoint of a placed component,
lands exactly where it did before; only an off-grid request moves, by at most
0.635 mm on each axis.

## Unreleased: `update_pcb_from_schematic` names every footprint it cannot place (minor release)

One library footprint the typed placement path cannot carry (custom-shape pads
today) turned the whole dry run into a `conflict` with a single diagnostic that
named neither the footprint nor a part: `reference: null`, no footprint id, and
preparation stopped at the first failure, so a second unusable footprint stayed
hidden until the first was replaced. Separately, a connected pad the footprint
does not have was checked only during apply, so a dry run could say `ready` for a
plan whose apply then failed with `footprint J601 has no pad 3`.

Both are now found while planning, and named. Status is still `conflict` and
nothing is planned or applied.

- Every diagnostic gains `references`, the list of every part it concerns, and
  `footprint_id`, the library footprint it is about or `null`. `reference` keeps
  its meaning: the one part concerned, or `null` when there are several or none.
  For the existing single-part diagnostics `references` holds that one part.
  This includes the single `preflight_conflict` diagnostic of a refusal before
  any plan exists (saved hierarchy, netlist export, IPC preflight), which used
  to carry only `code` and `message` and now carries `reference: null`,
  `references: []` and `footprint_id: null` as well.
- There is one diagnostic per footprint that cannot be prepared, listing every
  part that needs it. Its `code` says which stage failed, in the vocabulary
  `update_footprints_from_library` already uses:
  `footprint_library_resolution_failed` (the library id does not resolve),
  `footprint_library_read_failed` (the file cannot be read) and
  `unsupported_library_footprint` (it holds something Konnect cannot place).
  **Changed value:** the custom-pad case was reported as
  `footprint_library_resolution_failed`, although the library resolved; it is
  now `unsupported_library_footprint`.
- New code `footprint_pad_missing`: the schematic connects a pad the library
  footprint (for an addition) or the live footprint (for an update) does not
  have. It carries `reference` and `footprint_id`, and the message names the pads.

Callers do not change their requests. A caller that matched
`footprint_library_resolution_failed` to detect custom-shape pads should match
`unsupported_library_footprint` instead. Custom-shape pads are still not
supported; the fix is that the refusal now says which footprint to substitute
and for which parts.

## Unreleased: `get_layer_list` and `get_netclasses` answer about the live board (minor release)

Both tools previously parsed the saved `.kicad_pcb` unconditionally. A board
open in KiCad with unsaved changes was therefore answered from the file on
disk, and nothing in `get_layer_list`'s response said so.

Both now take an optional `board_source` selector:

- `auto` (the default, and what an existing caller gets) uses the exact board
  KiCad holds open, and reads the saved file only when the response can state
  why no live observation was used;
- `live` returns a structured error unless the exact board is open in a
  reachable KiCad;
- `saved` inspects the last saved file and reports that unsaved editor changes
  are excluded.

Under `auto` and `live`, a query that fails after KiCad has positively
identified the board — a rejection, or an editor this session had reached that
is no longer reachable — is returned as an error rather than answered from the
saved file.

Under `live`, a reachable KiCad that holds some other board returns the
established `wrong_document` error naming the boards it does hold, rather than
a generic unavailability.

A KiCad running with no PCB editor open — the project manager alone, which
refuses `GetOpenDocuments` itself — is not a live board and never identified
one, so `auto` answers from the saved file and reports
`no_pcb_editor_at_endpoint` (or its `…_with_editor_lock` /
`…_with_uninspectable_lock` forms). `live` refuses. A board this server
observed live before that editor closed is the exception and still refuses, as
`unsafe_file_fallback`. Mutating tools treat this state exactly as they did
before it had a name.

An endpoint whose build does not implement `GetOpenDocuments` at all falls back
the same way, under its own reason `open_documents_unimplemented_at_endpoint`
(with the same two lock forms). It is reported separately because it is not
evidence about KiCad's editors: nothing was identified, and a board may still
be open with unsaved changes behind a command that was never answered.

Both responses gain a `sources` object naming the origin of each domain
(`ipc`, `saved_board`, `project_file`, `derived`, `unavailable`) and a
`source_evidence` object carrying `board_state`,
`excludes_unsaved_editor_state`, a machine-readable `reason` and its prose
`detail`. `get_layer_list` additionally reports `copper_layer_count` and a
per-layer `display_name`; its `id`, `type` and `user_name` remain file-backed
and are `null` for a layer the live editor has enabled that the saved file does
not carry. `get_netclasses` keeps its existing `nets_source` string, whose
wording now also covers the live case.

`get_layer_list` also refuses, rather than answering, when KiCad returns an
`AS_OK` with no enabled-layer set: no board has zero enabled layers, and
reporting that non-answer as a live stackup of nothing would be a confident
lie about a board whose real stackup is in the file. A layer whose *name*
KiCad declines is different — the enabled set it did give still stands, and
that layer reports its canonical name.

The `display_name` lookups are one IPC round trip per layer, and together they
get ten seconds of KiCad's time. That is a bound on the waiting, not only on
when the last lookup may start: the lookups stop once it is spent, and each one
that starts waits at most what is left of it rather than the client's usual
30-second reply timeout. A live read of a KiCad that slows to a crawl therefore
returns inside the bound, with `display_name: null` on the layers it did not
get to and the canonical `name` on every layer as always.

`error.kind: "unsafe_file_fallback"` can now be returned by a read. It carries
the same `reason` as the write path — the fact is the same one — but nothing
was going to be written: reporting the saved file as current is the unsafe act
it refuses. `board_source: "saved"` inspects that snapshot deliberately.

Callers that want the previous behaviour exactly should pass
`board_source: "saved"`.

## Unreleased: `add_power_symbol` spells designators as eeschema does (patch release)

`add_power_symbol` numbered its hidden designators `#PWR001`, `#PWR002`, and
past ninety-nine `#PWR100`. eeschema writes the prefix, a `0`, then the number:
`#PWR01`, `#PWR010`, `#PWR0100`. `annotate_schematic` already follows eeschema,
so one sheet could carry both spellings of the same series.

`add_power_symbol` now uses the same rule. The `reference` it reports, and
writes to the `Reference` property and to each instance record, changes for
numbers 1 to 9 (`#PWR001` becomes `#PWR01`) and from 100 upward (`#PWR100`
becomes `#PWR0100`). For 10 to 99 the two spellings are the same text. No field
is added, removed or renamed.

Designators already in a file are not rewritten. The older spellings still
count toward the free-number search, so a sheet holding `#PWR001` and `#PWR002`
is handed `#PWR03`, never a duplicate. A caller that matched the literal text
`#PWR001` should read `reference` from the response instead.

## Unreleased: force-directed refinement refuses unsafe plans

`refine_placement_force_directed` is deprecated as a recommended bulk-cleanup
workflow. Its global-net spring model can pull one footprint toward every
other footprint sharing a board-wide rail, and a non-converged plan previously
applied without proving that it improved placement.

Dry-run responses now include `plan_status`, `blocking_reasons`, and
`displacement_mm` for each planned move. A plan is blocked when it does not
converge, does not improve the shared placement score, retains a hard-fail
verdict, places a courtyard outside the board outline, exceeds the optional
positive `max_displacement_mm`, or omits that limit. Dry-run still returns a
blocked plan for diagnosis. Apply mode returns structured `plan_blocked` before
the first mutation, and therefore requires `max_displacement_mm` even though
the argument remains optional for diagnostic dry-runs.

Use bounded explicit `move_component` / `rotate_component` operations derived
from schematic function, with `score_placement` and KiCad DRC after each small
batch, instead of treating the deprecated heuristic as an automatic placer.

## Unreleased: hierarchical sheets open without KiCad repair (patch release)

`add_hierarchical_sheet` and `duplicate_sheet` previously omitted canonical
KiCad 10 sheet defaults and the root schematic's page-one instance/footer
records. CLI ERC and PDF export still succeeded, but opening the generated root
in Eeschema displayed an automatic-repair warning and changed the file on save.

New and duplicated sheets now carry the defaults observed in a real KiCad
10.0.6 repaired-save, and a hierarchy root gains `sheet_instances` and
`embedded_fonts` only when those records are absent. Existing footer records
are preserved. Callers do not need to change their requests.

## Unreleased: `place_decoupling_caps` requires exact references

`place_decoupling_caps` no longer discovers capacitors by looking for any net
shared with the target IC. A board-wide net such as GND made that inference
select unrelated parts and could generate a row far outside the board.

Callers must now supply a non-empty `capacitor_references` array containing the
exact existing footprints to move. Those references are trusted as the
caller's design intent; Konnect does not apply a reference-prefix or value
heuristic to second-guess them. Missing, duplicate, unknown, or geometrically
unplaceable references return structured invalid input before planning.

Dry runs now report `plan_status` (`applicable` or `blocked`) and
`blocking_reasons`. A target outside the board outline, a non-improving score,
or a newly introduced hard failure blocks the plan. Apply mode evaluates the
same plan and returns a structured `plan_blocked` error with the same reasons
before writing. Existing net-inference callers must choose the exact references
from schematic evidence and pass them explicitly.

## Unreleased: component replacement preserves pin junction and no-connect intent

`replace_component` previously changed a placed symbol's library identity and
reported success without re-evaluating the junction dots at its old and new
pin endpoints. A replacement whose new pin landed on a wire could therefore
look connected while remaining absent from KiCad's netlist; a pin that left a
wire could strand an unjustified dot.

Replacement now reconciles the whole old/new pin-endpoint difference and
commits the symbol, carried no-connect markers, and junction changes in one
conditional atomic write. A no-connect marker follows a protected pin only
when the old pin maps to exactly one new pin with the same placed-symbol UUID,
unit, and pin number. Local geometry is intentionally allowed to change;
removed, renumbered, or duplicated protected pins return a structured refusal
before writing instead of guessing correspondence.

The response gains `junctions_added_count`, `junctions_pruned_count`,
`no_connects_moved_count`, and `no_connects_moved`. Existing component fields
are now bound to the selected UUIDs and read back from the committed file. An
unprovable committed result returns `mutation_outcome_uncertain` rather than
echoing the requested library identifier as proof.

## Unreleased: region moves preserve pin junction and no-connect intent

`move_region` previously translated every selected symbol unit and reported a
successful placement without re-evaluating the junction dots at any moved pin.
A pin moved onto the interior of a wire therefore looked connected in
eeschema but remained unconnected in KiCad's netlist; a pin moved away left an
unjustified dot behind. No-connect markers were also left at their old
coordinates.

Region movement now treats the selected units as one placement change. It
carries no-connect markers by stable pin identity, reconciles the whole-sheet
symmetric pin-endpoint difference once, and commits symbols, markers, and
junctions in one conditional atomic write. Whole-region reconciliation is
important when selected pins swap coordinates: processing the symbols one at
a time could briefly invent or remove a dot that remains justified by the
complete move.

The response gains `junctions_added_count`, `junctions_pruned_count`,
`no_connects_moved_count`, and `no_connects_moved`. Returned placements are
read back from the committed file. If a marker cannot be followed one-to-one,
the tool returns a structured `ambiguous_target` or `stale_target` error and
leaves the schematic byte-identical. If committed readback cannot prove the
selected UUIDs landed at their requested positions, the tool reports
`mutation_outcome_uncertain` rather than echoing its plan as success.

The tool still moves symbols only; it does not stretch or reroute connected
wires. Re-route the affected nets after a successful region move.

## Unreleased: batch placement preserves pin-on-wire connectivity

`batch_place_components` previously placed a pin directly on the interior of
an existing wire without adding the junction KiCad requires at that point. The
sheet looked connected, the tool reported a complete placement, but KiCad's
netlister left the pin unconnected. Single-component placement already handled
the same geometry correctly.

Batch placement now reconciles every new pin endpoint once after planning the
whole batch and commits the symbols and required junctions in one conditional
atomic write. Its response gains `junctions_added_count` and
`junctions_pruned_count`; existing fields keep their meanings. A batch that
does not change junction state reports zero for both fields.

## Unreleased: `set_active_layer` refuses instead of corrupting KiCad 10 boards

`set_active_layer` previously inserted an `(active_layer "...")` entry into the
board's `(setup ...)` block. KiCad 10.0.6 does not support that document token:
active layer is editor-session state, and a board containing the inserted entry
cannot be loaded.

The tool now returns a structured `unsupported_capability` error and leaves the
board byte-identical. There is no supported replacement call in the bundled
stable KiCad IPC protocol. If v0.12.0 already changed a board, close it, make a
backup, remove only the injected `(active_layer "...")` line, and reopen it.
See [Troubleshooting](TROUBLESHOOTING.md#a-board-no-longer-opens-after-set_active_layer).

## Unreleased: a stale-target refusal is bounded, not one line per symbol (patch release)

Every mutating schematic tool preflights placed-symbol instance metadata. When
that check refused, `error.reason` carried one `"{reference}: observed [...],
expected [...]"` line per stale symbol. A sheet goes stale as a whole — copy a
`.kicad_sch` to a new filename stem and every symbol records the old project
name — so the answer repeated one fact once per symbol: 18 535 B of `reason` and
a 37 301 B response for a 46-symbol sheet, growing linearly with the sheet (#592).

`reason` now names the expected instance identity once, states how many of the
sheet's placed symbols are stale, and groups the symbols by their diagnosis,
naming at most three symbols and five distinct diagnoses before counting the
rest. Instance lists themselves are never sampled — an elided path is one the
caller cannot write back:

```text
placed-symbol instance metadata disagrees with project 'demo': 46 of 46 placed
symbols are stale; every symbol must record exactly [demo:/<root>/<sheet>];
RV201, C201, R203 and 43 more (46 symbols): observed [old:/<root>/<sheet>]
```

The same sheet now answers in 1 373 B. Symbols that disagree with each other
keep separate entries, so a mixed sheet still names each distinct failure.

The guard itself is unchanged: the same documents are refused, `error.kind`
stays `stale_target`, `error.target` is unchanged, and nothing is written. Only
the `reason` text — and the `message` that interpolates it — is shorter. Callers
matching on `error.kind` need no change; a caller parsing individual symbols out
of `reason` should read the sampled identities and counts instead, or inspect
the file. `reason` remains prose for a human or a model, not a parsed field.
## Unreleased: a placement change carries the no-connect on the pin it moves (minor release)

A no-connect marker is a sheet item at a coordinate, so
`move_schematic_component`, `rotate_schematic_component` and
`bulk_move_schematic_components` used to leave it where it was while the pin it
protected moved away. The junction pass then saw
an unprotected pin, and where that pin had landed mid-span on a wire it wrote a
dot — putting the pin the caller had explicitly declared unconnected onto that
net (#626). ERC reported the stranded marker; nothing reported the new
connection.

All three now treat the marker as intent attached to a pin. The marker is
followed by symbol instance UUID, unit, pin number and library pin geometry —
never by coordinate coincidence alone — and moves in the same write as the
symbol, so the junction pass sees it at the arrival point and adds no dot.

All three responses gain `no_connects_moved_count` and `no_connects_moved`, an array
of `{ uuid, from: { x, y }, to: { x, y } }` read back from the written file.
A placement change that carries nothing reports `0` and `[]`. No existing field
changes meaning, and `junctions_added_count` on a move or bulk shift can now be
`0` where it was `1`, which is the fix.

`move_region` and `replace_component` now inherit this contract together with
their whole-mutation junction reconciliation as documented above (#623,
#625). `batch_place_components` reconciles its newly placed pins as documented
above (#622).

A placement change that cannot follow a marker one-to-one now **refuses before
writing** instead of orphaning it:

- `ambiguous_target` when the pins under one marker land on different points —
  two pins stacked on it with only one of them moving — or when carrying it
  would stack two markers on one point. `target` names the marker and its
  position; `candidates` name the competing pins or markers.
- `stale_target` when the sheet cannot answer for the marker at all: a
  `lib_symbols` lookup that failed, a placed symbol with no UUID, or a marker
  with no UUID to follow.

A refusal leaves the file byte-identical. The remedy depends on which one it is:

- For `ambiguous_target`, delete or replace the competing marker with
  `delete_no_connect` / `add_no_connect`, then repeat the placement change.
- For `stale_target` naming unresolved pin geometry, repair the sheet rather
  than the marker: the refusal is sheet-wide, so **one** placed symbol whose
  `lib_symbols` entry is missing blocks every placement change on a sheet that
  has any no-connect, including changes nowhere near a marker. An unresolvable
  symbol means Konnect cannot tell which pins sit under a marker at all, and
  `delete_schematic_component` already refuses the same way for the same
  reason. Re-embed the definition (re-place the symbol, or restore the
  `lib_symbols` entry) and retry.
- For `stale_target` naming a marker with no UUID, delete and re-add that
  marker so KiCad's writer gives it one.

## Unreleased – KiCad design paths are reserved export destinations

Choose a separate destination for manufacturing exports, plots, netlists, BOMs,
renders, and ERC or DRC reports. Export tools refuse a destination whose name
or existing symlink target identifies a KiCad design or library before invoking
KiCad or writing the result. Directory-valued exports also reserve terminal
names such as `.pretty`, which can name a KiCad footprint library.

## Unreleased: explicit live-board synchronization for CLI DRC

`run_drc` and `get_drc_violations` accept `sync_live_board: false` and
`refill_zones: false` by default. Existing calls continue to check the saved
file without requiring IPC. To check recent editor changes, finish other
mutations first and call either tool with `sync_live_board: true`. Konnect binds
the exact requested open board, optionally refills and waits for KiCad to stop
returning `AS_BUSY`, saves that same document, verifies its native snapshot
against the saved file, and only then runs CLI DRC. A changed source during DRC
invalidates the result rather than being reported as synchronized evidence.

Both summaries add `source: "saved_file"`, `live_board_synced`,
`zones_refilled`, and `zone_refill_source` (`"ipc"`, `"kicad_cli"`, or null).
These do not turn CLI DRC into an unsaved in-memory check. Without synchronization,
CLI zone refill is analysis-only and does not save the open editor's board.
Standalone `refill_zones` now binds its requested board, waits for completion,
returns a structured refusal on failure, and reports `saved: false` on success.

Wrong targets and unavailable IPC stop before mutation/CLI. Once refill/save
has been attempted, failed or unproven work returns `mutation_outcome_uncertain`
with the requested path and operation. Inspect/reconcile the editor and saved
file before retrying; Konnect does not replay a possibly applied mutation or
fall back to a different board. See [DRC synchronization](DRC_SYNCHRONIZATION.md).

## Unreleased: `rotate_schematic_component` reconciles junctions (minor release)

A turn relocates a symbol's pin endpoints exactly as a move does, but only
`move_schematic_component` re-judged the junction dots at the points its pins
left and arrived at. A pin turned off a wire left its dot behind with nothing
to justify it, and — the half that changes the design rather than the picture —
a pin turned *onto* a wire mid-span got no dot, so KiCad left it off the net it
visibly touches (#615).

`rotate_schematic_component` now makes the same reconciliation call, with the
same rules: a dot is pruned when nothing is left to justify it, and one is
added only where a pin has landed mid-span on exactly one wire with no
no-connect flag at the point.

The response gains the two keys the move has always carried, always present:

- `junctions_added_count`
- `junctions_pruned_count`

Both are derived from the reconciliation that actually ran, not predicted. No
argument changed and no existing response key changed in name, shape or
content. A caller that reads only the old keys is unaffected; one that assumed
a turn never touches junction dots will now see the dots it used to have to
repair by hand.

Sheets a previous version left behind are not migrated by this change. A
stranded dot costs no connectivity and can be deleted at leisure; a *missing*
dot does cost connectivity, and the repair is `add_junction` at the pin's
coordinate, or re-running the turn.

## Unreleased: fixed tool arguments reject unknown keys (patch release)

Following #551's validator, #546 closes fixed tool argument records before
advertising and compiling their schemas. Unknown top-level arguments and unknown
fields in fixed nested records now return `invalid_argument` before a handler
runs. For example, use `query` rather than `part_name` in `search_symbols`, and
`rotation` rather than `rotaton` in `create_footprint.pads`. A missing required
field still takes precedence over other validation errors. Correct the named
field using the current `tools/list` schema, then retry; a refusal writes nothing.

Intentional caller-keyed maps remain extensible: schematic custom `fields`,
field-name keys in `field_placements`, routing `net_map`, and template
`net_mappings`. Fixed placement records inside `field_placements` are closed.
Arbitrary configuration `value` data remains unrestricted. The optional footprint
model `offset`, `scale`, and `rotate` records now declare numeric `x`, `y`, `z`
fields; omission keeps the existing coordinate defaults.

Previously ignored extension keys on fixed records are no longer accepted.
Tool authors must explicitly declare `additionalProperties: true` or a value
schema for intentional caller-keyed maps. Catalogue tests inventory those
exceptions. This changes refusals, not success-response shapes or tool counts.

## Unreleased: `annotate_schematic` reports what it did, and numbers the way eeschema does (minor release)

`annotate_schematic` returned the string "Annotation complete." whatever it
had done, including nothing: two symbols that already shared a designator were
never candidates, the file was left byte-identical, and KiCad's netlister then
merged them into one component (#454). It also rewrote only the
`(instances …)` reference of a `?` symbol and left its `(property "Reference"
…)` behind, so KiCad and Konnect's own readers disagreed about the designator.

The response is now JSON, with the shared `outcome` envelope:

- `assigned` — one entry per `(uuid, unit, project, path, from, to)` that was
  written;
- `project` — the project whose instance records were annotated; `paths` —
  its sheet instances in the file; `duplicates_before` and
  `unannotated_before` — what the file looked like; `outside_project` —
  symbols whose instance records name only other projects, left untouched;
- `unresolved` — designator groups the tool will not decide for you, each with
  its `project`, `paths`, `uuids` and a `reason`;
- `written`, `dry_run`, `resolve_duplicates`, `remaining_unannotated`;
- `outcome.status` is `complete` when the requested file has no unresolved
  annotation and any consulted project files were readable. It is `partial`
  when a group is unresolved or a consulted file is unreadable, `failed` when
  the tool refuses before writing, and `uncertain` when the write or readback
  cannot be verified.

A caller matching "Annotation complete." must update. No argument was renamed
or removed. Persistence conflicts return `mutation_outcome_uncertain` with an
`uncertain` outcome and `inspect_target` retry scope, not a no-write refusal:
the conditional writer can detect a conflict either before replacement or
after replacement during readback, without distinguishing that timing in its
error. Reload and inspect the schematic before retrying; applied work is not
known on this path and the response does not claim that nothing was written.
Three optional arguments are added: `resolve_duplicates` (default
false) renumbers all but the first of each group of separate parts sharing a
designator, in saved page, hierarchy, and X/Y order. `dry_run` (default
false) returns the plan without writing. `project` names the project whose
instance records to annotate.

References are unique across a project (KiCad's flat list), so numbers are
reserved per project across every sheet instance the file carries: a reused
sheet's instances each get their own number, and a designator shared across
instances is a duplicate unless it is the units of one package. Exactly one
project's instance records are annotated — the schematic's owning project (its
`.kicad_pro`, resolved the way #189 resolves ownership), else the only project
the file names, else `project` — and anything ambiguous is refused with the
candidates (`invalid_argument`, field `project`). Other projects' records are
never edited. Multi-unit parts are recognised from the embedded library
definition: units with the same definition and value, distinct within the
declared unit count, are one package. Unannotated units of one package get one
shared number; a shared designator that could be a package (a unit repeats, is
out of range, the values differ, or the definition is missing) is never
renumbered, even with `resolve_duplicates`, and is reported with a reason.
When the owning project is proven, the numbers used on its other sheets are
reserved by walking the sheet tree from the root (`other_sheets_consulted`
lists them; `other_sheets_unreadable` names any that could not be read), so a
child sheet annotated on its own never hands out a number the root owns.
The response's `scope: "saved_schematic"` identifies the only file eligible
for writes. `other_sheets_unannotated` lists each consulted file that still
has unnumbered instance records, with the count for the selected project.
This also works when the requested root file has no placed symbols.
Project-wide writes are tracked in #463.

Saved page numbers control allocation in reused sheets. Equal or missing
page numbers use saved hierarchy order, and placements on the same sheet
instance use ascending X then Y. Positions without a provable placement use
the instance order in the saved file. The tool assigns the first free number
for the prefix, including gaps, and uses KiCad's spelling for designators
such as `#PWR01`, `#PWR010`, and `#PWR0100`.

When repeated units make a group of unnumbered symbols ambiguous, its
`unresolved[].recovery` can include a tool call for each candidate unit to
separate. Choose a unit that belongs to its own package, pass the returned
arguments to `edit_schematic_component`, then run `annotate_schematic`
again. The new selector accepts `uuid` with `new_reference` and optional
`project` and `instance_path`. Pass an explicit path when a UUID has several
instances in the selected project. If another instance still uses the
displayed Reference property value, the edit preserves that shared property.
The existing `reference` selector continues to edit shared fields across
a component's placed units.


## Unreleased schematic symbol and label rotations

Component placement and rotation, power symbol placement, and label placement
and rotation accept angles in degrees that are multiples of 90. Konnect writes
0, 90, 180, or 270 after normalizing modulo 360, so `-90` and `270` have
the same effect. Other values return `invalid_argument` before anything is
written. Batch placement and batch label rotation check every requested angle
before making any changes.

## Unreleased: `rotate_schematic_component` carries field text round (patch release)

`rotate_schematic_component` wrote the symbol's new angle and nothing else.
A field's `(at …)` is an absolute sheet coordinate, not an offset from the
body, so Reference and Value stayed where the old orientation had put them:
a `Device:LED` placed horizontally and then turned to 90° kept its designator
2.54mm above the origin, which is the middle of the vertical body and the wire
into its anode (#612).

The turn now rotates each field's position about the symbol origin, so a
symbol placed unrotated and turned afterwards ends up field-for-field
identical to the same symbol placed at that angle outright — the placement
path has transformed its anchors since #101. A reflected body turns its fields
the opposite way, matching the rotate-then-mirror order a placement uses —
counting axes, not the token's presence, so `(mirror xy)` (two reflections, a
proper 180° turn) and `(mirror none)` turn the unreflected way.

A field's stored *angle* is unchanged, and deliberately so: KiCad adds the
symbol's rotation to it when drawing, so turning the angle here would draw the
text at twice the angle.

No argument and no response key changed. A caller that positioned a field by
hand keeps that offset, carried round with the body rather than reset — the
offset rotates, so its absolute coordinates change.
`reset_schematic_field_positions` remains the only tool that discards a manual
offset and puts fields back on their library anchors; it is also the repair
for sheets a previous version left behind, and it already accounted for
rotation.

## Unreleased: `trace_from_point` reports pins and junctions (minor release)

`trace_from_point`'s answer to "what is at this point" listed wires and labels
only. A component pin and a junction dot at the same coordinate were omitted,
and no `pins_here` or `junctions_here` key was present to be empty, so a caller
could not tell the two had been skipped (#539).

The response gains two arrays, always present:

- `pins_here` — every placed pin at the point, each carrying `reference`,
  `pin`, `pin_name`, `electrical_type`, `x` and `y`, spelled as
  `find_orphan_items` already spells them. Pins stacked on one point are all
  reported. Only the unit actually placed contributes, so a multi-unit symbol
  never answers with another unit's pins.
- `junctions_here` — every junction dot at the point, as `x`/`y`.

`x`, `y`, `net`, `wires_here` and `labels_here` are unchanged in name, shape
and content, and the `tolerance` argument governs the two new arrays exactly as
it governs the existing ones. A caller that reads only the old keys is
unaffected; one that treated the absence of `pins_here` as "no pin here" was
reading a key that never existed.

`tolerance` is now declared `exclusiveMinimum: 0` and refused with a structured
`invalid_argument` when it is zero, negative or not a number — previously any
value was accepted. `tolerance: -1` used to answer successfully with `net`
named and all four `*_here` arrays empty: the net comes from the shared net
graph, which resolves at its own fixed tolerance and never saw the argument, so
the response asserted a net at a point it also reported as bare. The argument
still does not reach `net`; what changes is that a value which can only produce
empty evidence is no longer answered. `find_orphan_items` already refused the
same input.

Hierarchical sheet pins and no-connect flags can also sit on a point and are
still not reported. The tool description now names the four kinds it does
report, and says so, rather than promising "what is at that point" in the
abstract.

## Unreleased: tool input schemas are enforced at dispatch (patch release)

Konnect now compiles and caches every advertised Draft 2020-12 tool-input
schema and validates calls before invoking either a domain handler or a
meta-tool. A malformed present option no longer looks like omission and cannot
silently select the option's default.

Calls newly return a structured `invalid_argument` naming the failing field
when they contain a wrong JSON type, a fractional value for an integer field,
a declared out-of-range value, or an unknown property inside an object that
explicitly declares `additionalProperties: false`. Nested fields use paths such
as `components[0].unit` and `graphics[0].colour`. Objects without a closed
schema remain open; this change does not invent new restrictions that the
served schema does not declare.

JSON numbers `2` and `2.0` both satisfy an integer schema; `2.7` does not.
Omitted optional arguments and their existing defaults remain compatible.
`add_schematic_component`, `batch_place_components`, and `replace_component`
now declare `unit >= 1`. `add_hierarchical_sheet` and `edit_sheet` now declare
and directly enforce `width > 0` and `height > 0`; refusals occur before a
schematic write or child-file creation. Correct the named field and retry.

Tool authors now get an immediate failure while constructing the catalogue if
an advertised schema cannot compile. Catalogue conformance tests cover schema
compilation, cached reuse, closed nested objects and unions, declared bounds,
wrong-typed options, integer-number compatibility, and no-write-on-refusal.

## Unreleased: placement preserves library Value and Footprint (minor release)

`add_schematic_component`, every entry of `batch_place_components`, and
`add_power_symbol` now copy the resolved library symbol's `Value` and
`Footprint` onto the placed instance (#506). Previously, placement derived
`Value` from the name after `:` in `lib_id` and always wrote an empty
`Footprint`, even when the embedded library definition already carried both.
KiCad's netlister reads the instance fields and does not fall back to that
embedded definition, so the old result could have the wrong value and no
`(footprint …)` node downstream.

The single and batch placement schemas gain optional `footprint` arguments.
Explicit `value` and `footprint` values win over the library defaults. An
explicit empty `footprint` therefore clears a library assignment. A library
whose Footprint is genuinely empty, such as the generic `Device:R`, remains
empty. If a malformed library omits Value, the historical symbol-name fallback
is retained.

The placed-file readback now binds and verifies both effective fields. The new
optional arguments are backward compatible. Existing response field names are
unchanged, but their `Value` and `Footprint` contents now match the library
rather than Konnect's discarded defaults.

## Unreleased: Windows discovers KiCad's IPC endpoint (patch release)

No tool, argument, or response field changed shape. What changes on **Windows**
is which path a hybrid tool takes, and therefore the value it reports in
`source`.

NNG maps `ipc://` to a named pipe there, which has no filesystem presence, and
discovery probed the candidate path as a file — so it never found anything.
A Konnect launched by an MCP client with no `ipc_address` and no
`KICAD_API_SOCKET` reported the transport unreachable even with KiCad running,
and every hybrid tool took its direct-file fallback while KiCad held the board
open (#529). Discovery now looks the same path up in the pipe namespace.

For a Windows caller this means:

- Tools that reported `source: "file"` with a `fallback_reason` of
  `transport_unreachable` now report `source: "ipc"` when KiCad is running with
  the API server enabled, and their edits go through KiCad rather than to the
  saved file.
- Live-only tools (`update_pcb_from_schematic`, `refill_zones`, the routing
  tools) stop refusing and start working.
- `get_installation_info` reports the discovered endpoint instead of a null one.

Nothing changes on Linux or macOS, where discovery already worked, and nothing
changes for any caller that set the address explicitly. Discovery still only
ever runs at startup, so a server launched before KiCad stays unresolved for its
lifetime — see `docs/TROUBLESHOOTING.md`.

## Unreleased: `check_clearance` adds explicit courtyard spacing (minor release)

`check_clearance` returned the straight-line distance between two footprints'
placement anchors under a description that said "physical clearance". Read as
copper-to-copper spacing, a `21.125` answer stood in for a courtyard gap of
about 3 mm (#410). Footprint size and shape were never considered.

Stage 1 changed nothing about the number and everything about what the response
says it is:

- `measurement: "anchor_to_anchor"` and `anchor_distance_mm` are added; the
  latter is the value `distance_mm` carried.
- `distance_mm` is kept, identical, as a **deprecated** alias, listed in a new
  `deprecated_fields` array so a consumer can see it without reading prose.
- `note` states in words that this is not pad, trace or courtyard clearance.
- The tool description and the directory row no longer claim clearance, and
  point to `run_drc` for the question the old description implied.

Stage 2 adds an optional `mode` argument. The compatibility default remains
`"anchor"`, so existing calls keep the same fields and number. The new
`"courtyard"` mode returns:

- `measurement: "courtyard_bbox_edge_to_edge"` and
  `courtyard_clearance_mm`, measured between the axis-aligned board-space hulls
  of the two transformed, authored courtyards;
- `geometry1` / `geometry2`, including each measured bbox and footprint
  rotation, plus `side1`, `side2`, and the actual `source` (`ipc` or
  `saved_file`);
- `overlaps: true` with a zero distance when the two same-side hulls overlap;
  touching hulls have zero distance and `overlaps: false`;
- a structured unavailable result when either authored courtyard is absent or
  unreadable. Pad and anchor fallbacks are deliberately not substituted;
- `reason_code: "opposite_board_sides"` and `applicable: false` for footprints
  on opposite sides, rather than presenting their projected bboxes as a
  placement collision.

Both modes read a read-only IPC serialization when the requested board is open
in KiCad and otherwise read the saved file. This remains a placement-spacing
tool, not an electrical-clearance oracle: run `run_drc` for copper clearance.
For non-cardinal footprint rotations, the reported bbox is the conservative
axis-aligned hull of the rotated courtyard artwork.

`distance_mm` remains available only in `anchor` mode as a deprecated alias;
this additive release does not remove it. This terminal stage closes #410.

## Unreleased: `update_pcb_from_schematic` reports an unassigned footprint (minor release)

`kicad-cli sch export netlist` writes no `(footprint …)` node for a symbol whose
`Footprint` property is empty, and the sync required one for every component.
One footprint-less symbol — a legitimate state for a generic `Device:R` whose
package has not been chosen yet, and until #506 every symbol Konnect itself
placed — failed the whole sync with *KiCad netlist node is missing footprint*,
naming no component and blocking every other one (#507).

Such a component is now **reported, not fatal**, the way eeschema's own Update
PCB dialog says "footprint not assigned" and continues:

- `coverage.unassigned_footprint` — a `{planned, applied}` count pair beside
  `skipped_by_flag`.
- top-level `unassigned_footprints` — one entry per component: `reference`,
  `value`, `lib_id` (from the export's `libsource`, when present), `symbol_path`,
  and `board_state`: `absent` (nothing is added; the part is not counted under
  `footprints_added`) or `kept` (a footprint with that identity or reference
  already exists on the board and is left exactly as it is — it is counted as
  matched, so it does not appear under `board_only_preserved`).
- A wired pin of such a component is dropped from the plan's net assignments,
  since there is no pad to carry it. Its saved `on_board` / `in_bom` flags
  still apply.

A schematic whose every component is unassigned is a `noop` that still names
them, and a genuine conflict still clears `changes` while keeping the list.

Both additions are additive; `status`, `changes`, `diagnostics` and every
existing count keep their names and meanings. No argument was renamed or
removed.

## Unreleased: IPC health responses say why KiCad did not answer (minor release)

`check_kicad_ui` and `open_project` gain an `ipc_failure` field (#532). It is
`{ "kind", "message" }` when a failure kind was established, where `kind` is
one of `not_configured`, `no_listener`, `access_denied`, `handshake_failed`,
`transport_error`, or `request_failed`. `request_failed` means the request
did not complete and may have reached the endpoint: an explicit KiCad error
status in `message` proves receipt, a receive timeout or malformed reply does
not. `access_denied` means the operating system refused this account; it does
not prove who owns the endpoint. Before this, every one of those
surfaced only as `ipc_responsive: false` or `ipc_available: false`, so a KiCad
that was listening but refused this account looked exactly like one that was
closed.

`ipc_failure: null` means **no failure kind was established**. That happens in
two cases: the Ping succeeded with `AS_OK`, or `check_kicad_ui`'s own
`timeout_seconds` deadline expired before the Ping finished. The second case
still reports `timed_out: true`. A listener that accepts but never negotiates
takes NNG's 10-second limit to report `handshake_failed`, longer than the
default `timeout_seconds` of 5.

No existing field was removed or renamed. Two existing values change wording:

- `open_project`'s `message` for a KiCad that did not answer now depends on the
  kind. Before, every unanswered call returned "KiCad IPC is not reachable.
  Start KiCad and enable the IPC API, or work in file-only mode." That message
  is kept for `not_configured`, `no_listener`, and `transport_error`. The other
  three kinds return:
  - `access_denied`: "The KiCad IPC endpoint refused this account, likely a
    different account or a restrictive ACL; run Konnect as the same
    operating-system user as KiCad. See ipc_failure."
  - `handshake_failed`: "A listener at the KiCad IPC address did not complete
    NNG's handshake, so it is probably not KiCad; see ipc_failure."
  - `request_failed`: "The KiCad IPC request did not complete and may have
    reached the endpoint; a KiCad status in ipc_failure proves receipt, and
    KiCad may still be starting."
- An IPC tool whose dial fails now says in its error text why the dial failed
  ("Nothing is listening there…", "…it refused this account…", "…did not
  complete NNG's handshake…"), instead of one sentence listing every possible
  cause. Callers classifying these errors by type are unaffected. Callers
  matching the old text must update.

## Unreleased: atomic validation for schematic edits (minor release)

`edit_schematic_component`, `add_component_annotation`, and
`group_components` now parse and semantically validate the exact prospective
command result before committing it. A missing UUID, wrong reference, unit,
library, hierarchy path, position, rotation, mirror, requested property, or
field-text placement returns `stale_target` while leaving the schematic
byte-for-byte unchanged. `edit_sheet`, `move_sheet`, `import_sheet_pins`,
`add_sheet_pin`, `edit_sheet_pin`, and `delete_sheet_pin` use the same contract:
their prospective document must contain exactly one sheet with the bound UUID
and its complete serialized state must match the edited intent. `delete_sheet`
must instead prove that the bound sheet UUID is absent. A mismatch refuses the
operation before writing.

Committed-file readback remains an independent backstop. If that second
observation cannot load the schematic or cannot prove the requested component
or hierarchy state, every tool listed above now returns the new structured
error kind `mutation_outcome_uncertain`, carrying `operation`, `path`, and
`reason`. The message explicitly says the file may have changed and must be
reloaded and inspected before retrying. It does not return `stale_target`,
because that kind is used for a pre-commit refusal whose no-write result has
been established.

No tool or argument was renamed or removed. The new error shape is an additive
public response change and is planned for the next minor release.

## Unreleased: `get_netclasses` names the patterns that fit no net (minor release)

`get_netclasses` reported `orphan_patterns` — patterns naming a class that
does not exist — but a pattern whose class exists and which fits no net on
the board was invisible: the class simply governed nothing, and the caller
had to subtract `matched_nets` from `patterns` by hand, which on a class with
several patterns does not even say which one is idle. That is the usual trace
of a renamed net, a pattern carried over from another board, or a glob that
never fitted the net's real name.

One additive response field, `unmatched_patterns`, lists those patterns in
the shape of the project file (`{ "pattern", "netclass" }`), the same shape
as `orphan_patterns`. A pattern is listed in one of the two, never both.
The nets are the ones the tool already reads, so `board_source` applies.
When they are unavailable the field is `null` rather than `[]`, because an empty list
would claim every pattern matched; `nets_source` carries the reason, as
before. The `sources` map gains a matching `unmatched_patterns` key:
`"derived"` when the field was computed from `patterns` and `board_nets`,
`"unavailable"` when it is `null`. Nothing is renamed or removed.

## Unreleased: mirrored schematic placement (minor release)

`add_schematic_component` and every entry of `batch_place_components` accept a
new optional `mirror`, and the schematic component responses gain two boolean
fields. Nothing is renamed or removed, and omitting `mirror` reproduces the
previous behaviour exactly: no `(mirror …)` token is written and the symbol is
placed upright.

`mirror` uses the file format's own vocabulary — `"x"`, `"y"` or `"none"`.
`"x"` negates screen-Y and `"y"` negates screen-X, which is eeschema's meaning
for the tokens it writes, and `"none"` is the explicit spelling of unmirrored,
which KiCad records by omitting the token rather than writing one. There is
deliberately no way to ask for both axes: KiCad stores at most one mirror flag
per symbol and reflecting both is rotation 180, so a pair of booleans would let
a caller request a state the format cannot hold. Mirroring is applied after
rotation, and it does not substitute for rotation 180 on a symbol whose pins
are not symmetric — 180 keeps every pin's coordinates correct but reverses
their visual order along the body.

Any other value is refused rather than dropped. `add_schematic_component`
returns `invalid_argument` naming `mirror` and writes nothing;
`batch_place_components` refuses only the offending entry, reporting it in
`errors` and placing the rest, as it already does for every other per-entry
problem. A caller who misspells the axis is asking for a reflection, so placing
the symbol upright and reporting success is the failure this argument exists to
end.

A placement's field anchors follow the mirror. `Reference` and `Value` are
positioned through the same transform as the symbol body, which previously
hardcoded an unmirrored frame, so a mirrored symbol's field text sat on its
unmirrored side (#101).

Responses add `mirror_x` and `mirror_y`, at the top level and in each `units[]`
entry, for every tool that shares the committed-file component readback:
`add_schematic_component`, `batch_place_components`, `add_power_symbol`,
`edit_schematic_component`, `move_schematic_component`,
`rotate_schematic_component` and `add_component_annotation`. Both are read from
the reparsed committed schematic beside `x`, `y`, `rotation`, `lib_id` and
`units[].field_placements` — never echoed from the request — and the requested
axis is bound as placement intent, so a reflection that did not reach the file
refuses with `stale_target` rather than reporting success. The mutations that
do not change a reflection bind the axis the file already carries, which makes
them assert they left an existing one alone; `add_power_symbol` binds none,
because a power symbol is placed upright.

No tool mirrors an already-placed symbol: changing a placement's reflection
still means deleting it and placing it again. This additive change is planned
for the next minor release; no tool or argument was renamed or removed.

## Unreleased – Export and rules-check options use closed choices

Pass `mm` or `in` for IPC-2581 and ODB++ units. ODB++ compression accepts
`zip`, `none`, or `tgz`. The `severity` filter on `run_drc`,
`get_drc_violations`, and `run_erc` accepts `error`, `warning`, or `info`.
Defaults remain `mm`, `zip`, and `warning`, respectively. The names are
case-sensitive. An unsupported value returns `invalid_argument` naming the
field before starting the export or rules check.

## Unreleased: DRC checks schematic parity on every run (minor release)

`run_drc`, `get_drc_violations`, `run_design_review`, `validate_for_manufacturing`
and `export_manufacturing_package` all run `kicad-cli pcb drc` through one
path, and that path never passed `--schematic-parity`. KiCad gates the parity
test behind that flag; without it, KiCad 10 still writes the `schematic_parity`
key as an *empty* array, so the parser from #245 read "never asked" as
"checked, none found" and every board reported parity `0` (#516). The flag is
now always sent.

Two visible consequences:

- **`schematic_parity` becomes non-zero on boards that reported `0`**, and the
  review and readiness verdicts that fold DRC in change on them. A board whose
  footprints disagree with its schematic — KiCad's own `ecc83` demo included —
  now reports `footprint_symbol_mismatch` / `missing_footprint` /
  `extra_footprint` items under `schematic_parity` and is no longer `READY` /
  `LOOKS GOOD` on that evidence.
- **`null` keeps meaning "not checked", and gains a reason.** With the flag on
  and no root schematic for the board's project, kicad-cli exits 0, prints
  *Failed to fetch schematic netlist for parity tests* to stderr, and writes an
  empty array — the same silent zero, one layer down. Konnect reads that
  statement and reports `schematic_parity: null`, lists it under
  `categories_not_reported`, and adds `schematic_parity_diagnostic` quoting
  KiCad's statement and naming the root schematic the test reads: the one
  sharing the board's file stem, i.e. the board's own project's root. A
  project of a different name beside the board is not consulted, because KiCad
  does not consult it either. A non-empty parity array is always kept as
  KiCad's evidence, whatever that lookup says. Review and manufacturing
  diagnostics carry the same reason.

`schematic_parity_diagnostic` is additive and absent when parity was checked
or when the kicad-cli never reported the category at all. No tool, argument, or
existing field was renamed or removed.

## Unreleased: design review and manufacturing evidence

`run_design_review` runs native KiCad ERC on the supplied schematic root and
includes the report counts and coordinate status in `design_review.erc`.
ERC findings contribute to the verdict regardless of the presentation
`severity_filter`. An unavailable or unreadable ERC report leaves `erc` null
and yields an `INCOMPLETE` verdict with an `erc_unavailable` diagnostic.

Standalone schematic audits describe their implemented and unchecked tests
in `coverage.checked` and `coverage.not_checked`. The connection
audit checks pull-ups on named I2C and reset nets. Use ERC for undriven
inputs and outputs connected together.

`audit_manufacturing` checks actual Edge.Cuts geometry and uses
`board.design_settings.rules.min_track_width` from the same-stem saved
`.kicad_pro`. Missing rules yield a partial audit with a named diagnostic.
Its `coverage.not_checked` also lists outline closure, component clearance,
silkscreen overlap, via-in-pad and acid traps. The proximity finding compares
footprint origins within 1 mm. Both manufacturing checks accept only
`jlcpcb`, `pcbway` and `oshpark` for `fab_house`.

`validate_for_manufacturing` uses KiCad's DRC categories directly. An
unconnected item makes the board `NOT READY` regardless of the native
finding's severity. Schematic parity findings require at least
`NEEDS REVIEW`. The raw DRC category counts and the reported board net and
track counts retain their existing meaning.

## Unreleased: `add_mounting_hole` uses KiCad's shipped footprint names (minor release)

`add_mounting_hole` wrote `MountingHole:MountingHole_{drill:.1}mm`. KiCad 10
ships no plain `MountingHole_3.2mm` — 3.2 mm exists only as the M3 family — and
spells round sizes without a decimal (`MountingHole_3mm`), so the default call
and every integer size produced a name no stock KiCad resolves (#462).

The lib_id now comes from a table of the footprints KiCad 10 ships (`3.2` →
`MountingHole_3.2mm_M3`, `3` → `MountingHole_3mm`, `4.3` →
`MountingHole_4.3mm_M4`, …), and a drill with no shipped footprint is refused
with `invalid_argument` on `drill_diameter` listing the shipped sizes, before
anything is written. When `MountingHole.pretty` resolves from the machine
(project or global `fp-lib-table`, or a discovered install), the hole placed is
KiCad's own library footprint, as `place_component` would place it; otherwise
Konnect's unplated-hole geometry is written under the shipped name. That
geometry's pad now equals the drill (no `+0.5` annulus), matching KiCad's plain
`MountingHole_*` footprints.

Results add `geometry` (`"library"` or `"inline"`) and, for inline geometry,
`geometry_note`. The `footprint` field is now read back from the saved board
rather than repeated from the request. No tool or argument was renamed or
removed; `drill_diameter` keeps its default of 3.2.

## Unreleased: DRC item ownership (minor release)

`run_drc` and `get_drc_violations` now say what owns each item of each
violation. Every item in `violations`, `unconnected_items`, and
`schematic_parity` gains up to four additive fields:

- `ownership_status`: `resolved`, `uuid_missing`, `not_found`, `ambiguous`, or
  `unavailable`.
- `owner`: `{"kind":"board"}` or a footprint owner with its reference and UUID
  when resolved; `null` for every unresolved state.
- `item_kind`: the board node head when uniquely resolved.
- `layer`: the item's single layer when uniquely resolved.

Ownership is derived only from exact UUIDs in the saved `.kicad_pcb`; it is
never inferred from KiCad's prose. Duplicate UUIDs are `ambiguous` rather than
resolved according to file order. If the saved board cannot be reread or
parsed, every item is marked `unavailable` and the report adds
`ownership_diagnostic` with the reason, while retaining all original DRC
findings.

Footprint ownership does not make a finding false. Footprint-owned `Edge.Cuts`
is fabrication geometry; ownership identifies whether the board or footprint
definition is the likely repair location. KiCad's existing `description`,
`pos`, `uuid`, `severity`, and `rule` fields remain unchanged.

## Unreleased: `create_symbol` draws a symbol body (minor release)

`create_symbol` accepts `graphics`, an array of drawing primitives, at the top
level beside `pins` and per unit inside `units[]`. The vocabulary is
`set_footprint_graphics`'s — `line`, `arc`, `rect`, `circle`, `poly`, with points
as `{x, y}` and `stroke_width_mm` — generated for both tools by one function, so
the two domains cannot drift. Only `fill` differs: a symbol adds KiCad's pale
`background`, which is what the stock libraries use for a body box.
`set_footprint_graphics`'s own schema is unchanged.

**Whether the key is present is itself the contract, and `[]` is present.**
Omitting `graphics` keeps the existing behaviour exactly: the automatic body
rectangle is sized to the pin names, and pins are slid out to the edge it
computes. Supplying `graphics` suppresses that body for that unit — including
`graphics: []`, which asks for a symbol with no body at all and cannot be
expressed any other way. Supplying it also means pin `x`/`y` are written exactly
as given rather than moved, which is the reason the feature exists.

Two consequences follow for callers who combine `graphics` with older arguments:

- A `glyph` on a unit that also supplies `graphics` is not drawn; the response
  carries a warning saying so, rather than discarding the request silently.
- A triangular `glyph` (op-amp, buffer, inverter, schmitt) carrying power pins
  normally moves them to a generated rectangular power unit, because the
  triangle's apex has no room for their names. **With `graphics` supplied that
  split no longer happens**, since a body the caller drew has whatever room they
  gave it, and moving the pins would overwrite the coordinates they supplied. A
  caller relying on the split must omit `graphics` for that unit.

`units[].body` reports `"graphics"` when geometry was supplied, alongside the
existing `"rectangle"` and glyph names. No tool, argument, or existing response
field was renamed or removed.

**Four request shapes that previously returned success now fail**, because each
wrote something other than what was asked for:

| request | before | now |
|---|---|---|
| `rect`, `circle` or `poly` with no `fill` (schema-required) | `(fill (type none))` written | `invalid_argument` naming `graphics[i]` |
| any primitive carrying a key outside its schema | key ignored, the rest drawn | `invalid_argument` naming `graphics[i].<key>` |
| a pin with no numeric `x`/`y` in a unit supplying `graphics` | pin written at `(0 0)` | `invalid_argument` naming `units[i].pins[j].x` |
| `graphics` present but not an array | read as absent; automatic body and success | `invalid_argument` |

Nothing is written to the library file in any of those cases. Callers that
depended on the defaults must now send `fill`, drop the extra key, or supply the
pin coordinates. This additive argument and these refusals are planned for the
next minor release.

## Unreleased: `estimate_cost` and `validate_for_manufacturing` count copper structurally (minor release)

Both tools counted copper layers by finding the substring `signal)` in the
board text, which misses every `power`, `mixed` and `jumper` copper layer and
quoted a six-layer board as two-layer (#461). Both now read the `(layers …)`
table through the same function `get_board_info` uses, so the three tools
report one number for one file.

`estimate_cost` keeps its optional `layers` argument as the count to quote at.
Two additive response fields make an override visible instead of silent:
`board.board_copper_layers` (what the file declares) beside the existing
`board.copper_layers` (what was priced), and a top-level `warnings` array that
names the discrepancy when they differ, or states that the file declares no
copper layers at all. Omitting `layers` now prices at the board's declared
count rather than a substring count clamped to a minimum of two; a board with
no `(layers …)` table reports `0` and a warning rather than an invented `2`.
`validate_for_manufacturing`'s `board_info.copper_layers` changes value on any
board with non-`signal` copper; its shape is unchanged.
## Unreleased: schematic overlap geometry and item identities

`check_schematic_overlaps` checks the graphics envelope and individual pin
segments of each selected symbol unit. Pin tips touching other pins are valid
connections. Component body collisions keep the `symbol_geometry` detection
and their overlap dimensions. Pin segment collisions use `pin_geometry`; the
origin fallback still identifies unresolved embedded geometry.

The same tool now estimates visible label, symbol field, sheet field, and free
text rectangles from the saved schematic. It reports `label_overlap`,
`text_overlap`, `text_body_overlap`, or `text_wire_overlap`. Text dimensions are
an estimate based on the saved font size, line length, alignment and rotation.
Custom fonts, variable expansion, graphic label outlines and individual glyphs
can differ from the estimated rectangles. Conflicting label names at near-coincident
anchors are still reported using the requested tolerance.

Every finding includes `uuid_a` and `uuid_b`. An unnumbered field uses its
owning symbol or sheet UUID. A missing identifier is explicitly `null`.

## Unreleased: schematic nets resolve by identity (minor release)

One electrical net can carry several names — a rail named by a `+3V3` power
symbol that also has a `VCC` label, a local label on a net that also carries a
global one — and KiCad nets a sheet by name as well as by wire, so two segments
each carrying a `SIG` label are one net. The shared net graph now joins
same-named points, and every audit compares net *identity* rather than a net
name. Where a name is reported it is the one KiCad's netlister would choose:
global label, then power symbol, then local label, then hierarchical label,
ties broken on the name ascending.

Two response shapes change meaning:

- `audit_power_rails.power_nets` lists one entry per **net**, named the way
  KiCad names it. It previously listed one entry per name, so a rail named by
  both a power symbol and a label appeared twice, as did a rail named by two
  power symbols on separate stubs. `summary`'s rail count follows. A consumer
  counting rails gets a smaller, truer number; one matching a specific string
  should match the KiCad name, since an alias may no longer appear.
- `get_connected_items.nets` is sorted and deduplicated, where it was in
  `HashSet` order. Its `labels` array now carries every label on the queried
  component's nets rather than only those spelling a net its winning way, and
  its `wires`/`connected_components` now include items on a net that carries no
  label at all, which were omitted entirely.

Two more tools change what they report, through the shared graph rather than
through any code of their own:

- `find_shorted_nets` keys off the same label-to-root relation, so a net
  carrying more than one name is now reported as a short. On a sheet where a
  rail is named by a power symbol and labelled for readability, that is a new
  finding per such net — five on this change's own fixture (`+3V3`/`ALT`/`VCC`,
  `RETURN`/`GND`, `SYS`/`+5V`/`PULLUP`, `AAA`/`ZZZ`, `MIX`/`MIX_H`), reported as
  one group per net rather than one per pair. It is the same condition KiCad's
  own ERC reports as `multiple_net_names`, and the tool description now says so.
- `points_on_net(name)` resolves the whole merged net, so `get_net_components`,
  `get_net_connections` and `count_net_connections` return the complete net for
  any name on it. Querying an alias — `VCC` on a rail KiCad calls `+3V3` —
  returns everything on that rail rather than the segment the alias sits on.

Findings change with them, in the direction of fewer false positives:
`audit_decoupling`, `audit_power_rails` and `audit_connections` no longer report
a decoupled rail as undecoupled, a rail twice, or a fitted pull-up as missing
when the capacitor or resistor sits on another segment of the same net. The
ground skips read every name on a rail, so a `GND` net that a global label
renames is skipped rather than reported as an undecoupled power rail.

`net_at`-backed reporting — `get_pin_net`, `get_component_nets`,
`trace_from_point`, `export_netlist_summary` — returns a stable name across
processes. For a net with one name the answer is unchanged; for a net with
several, callers that happened to see an alias now always see the KiCad name.

No tool, argument, or response field was renamed or removed. These changes are
planned for the next minor release.

## Unreleased: `find_single_pin_nets` counts pins, not labels (minor release)

`find_single_pin_nets` counted label instances per net name, so an ordinary net
— one label on a wire reaching two or more pins — was reported, and a genuine
single-pin net disappeared as soon as it carried a second label. Membership now
comes from the shared net graph: a net is reported when it reaches **at most one
pin**, zero included, since a label whose net reaches nothing is the orphan label
and the deleted-component stub the tool is sent looking for. Hierarchical sheet
pins count as pins; a power symbol's own pin does not, or the rail reaching
exactly one component pin would be hidden.

Every existing field remains with its existing meaning: `single_pin_net_count`,
and per net `net`, `x`, `y`, and `type`. `type` is still the kind of the *first*
label found, so a consumer matching on it is unaffected.

Results add five fields:

- `pin_count` — pins the net reaches, `0` or `1` for a reported net.
- `label_count` — label instances naming it, the value the old membership rule
  used. A net with no label at all is a different smell, so the count is kept.
- `pins` — the reached pin, as a one-or-zero-element array of the same
  `component_pin` / `sheet_pin` objects the other connectivity tools return.
- `label_types` — every distinct label kind naming the net, sorted. Local labels
  are extracted first, so a net carrying both a local and a global label reports
  `type: "NetLabel"` and says nothing about the global one; this field does.
- `cross_sheet_unverified` — true when any label naming the net can carry it off
  this sheet (global, hierarchical, or a power symbol). The answer is per sheet,
  and a flagged net is a lead rather than a finding. Such nets are still
  reported: a rail reaching one pin on this sheet is worth showing.

**`single_pin_net_count` changes meaning**: it now counts nets reaching at most
one actual pin, not nets named by exactly one label instance. A consumer reading
it as a defect count gets a smaller, truer number and needs no migration; one
that had learned to ignore this tool's noise can stop. No consumer can keep the
old set, since it was wrong in both directions.

No tool, argument, or existing response field was renamed or removed.

## Unreleased: guarded PCB file fallback reports its observed reason

Hybrid PCB mutation tools may use their existing direct-file fallback when
KiCad IPC is unreachable or when a reachable KiCad positively reports that the
requested board is not open. A successful file-path result now includes
`fallback_reason.kind` (`transport_unreachable` or `board_not_open`) and
`fallback_reason.message`; its warning is derived from that same observation.
Existing `source: "file"` and operation-specific fields remain unchanged.

If KiCad answers but any relevant open PCB document identity is empty, bare,
malformed, unresolved, duplicated, or otherwise prevents a complete comparison,
the tool fails closed with structured error kind `ambiguous_open_board` and the
requested `path`. No IPC mutation or file mutation is attempted. Callers should
make KiCad's open documents identifiable, then retry; they must not treat this
error as permission to edit the saved file directly.

## Unreleased: `score_placement` reports interface filter caps (minor release)

`score_placement`'s decoupling deduction no longer fires on a capacitor placed on
a connector's own pins for cable/EMI filtering (#411). A cap beyond its value
family's limit from the nearest shared-net IC is exempted only when a `J*`
connector carries **every** net that cap carries and its courtyard edge is within
that same limit of the cap's center. The cap must be on the connector's face,
unless the connector's pads carrying those nets reach both copper faces — a
plated through-hole pin, not an SMD one.

Results add `interface_filter_caps`: one entry per exempted cap, with
`reference`, `value`, `connector`, `connector_distance_mm`, and `limit_mm`. It is
evidence rather than a score — an exempted cap deducts nothing, and a waiver that
vanished silently would be indistinguishable from a check that never ran. The
array is empty on boards without such caps.

No tool, argument, or existing response field was renamed or removed. This
additive response field is planned for the next minor release.

## Unreleased: type-safe trace deletion (minor release)

`delete_trace` now accepts only a UUID observed in the requested live board's
trace-segment inventory. Via, zone, graphic, footprint, missing, and stale UUIDs
return `stale_target` before `DeleteItems` is sent. A successful call reads the
same board again and refuses success if the segment remains.

The existing `deleted_uuid` field remains, but it is now derived from the
observed segment rather than echoed from the request. Results add
`deleted_type: "trace_segment"`, the observed net/layer/width/endpoints under
`preimage`, and `postcondition: "absent_from_trace_readback"`. No argument or
tool was renamed or removed.

## Unreleased: schematic field text placement (minor release)

`edit_schematic_component` accepts two new optional arguments and returns one
new response field. Nothing is renamed or removed, and omitting both arguments
reproduces the previous behaviour exactly.

`field_placements` is an object keyed by field name — `Reference`, `Value`,
`Footprint`, or any custom property — whose entries each set any of `x`, `y`,
`rotation` and `hide`. An omitted member leaves that aspect as the committed
file holds it, so moving a field cannot change its visibility and hiding one
cannot move it. Coordinates are absolute schematic millimetres as KiCad stores
them, not offsets from the symbol body, and they are not snapped to the 1.27 mm
grid that component placement applies.

Because a field position is absolute it belongs to one placement, so `unit`
names which placed unit `field_placements` applies to. It is required when `x`
or `y` is given and the component has more than one placed unit; that request
is refused rather than writing one coordinate to every unit, which would stack
a multi-unit part's field text on a single point. `hide` and `rotation` without
a coordinate apply to every placed unit when `unit` is omitted.

Visibility is read in both forms KiCad writes: `(hide yes)` as a direct child
of the property, which is what `lib_symbols` definitions carry, and nested
inside the property's `(effects …)`, which is what KiCad writes on a placement.
Writes use the direct-child form; KiCad 10.0.6 treats the two identically.

`units[].field_placements` reports each field's `x`, `y`, `rotation` and `hide`
**as observed in the committed file**, not as requested, and is present for
every property carrying an `(at …)`. Every requested placement is first
compared against the prospective command result; a mismatch returns
`stale_target` without writing. The committed file is checked again before
success is reported. Failure of that second observation returns
`mutation_outcome_uncertain`, explicitly naming the file that may have changed.

A malformed existing placement is refused before anything is written.
`(at …)` is parsed positionally and must carry finite numeric x and y, and a
finite rotation when a third value is present; a placement with more values
than that is refused too. Previously an unparseable token was dropped and the
remaining values shifted left, so a rotation-only edit could commit a position
the file never held.

This additive change is planned for the next minor release; no tool or argument
was renamed or removed.

## Unreleased: committed schematic component mutation readback (minor release)

Schematic component placement, batch placement, field edits and renames, moves,
rotations, annotations, and grouping now bind the selected symbol UUIDs before
writing and build their success responses from one reload of the committed
schematic. Existing response fields remain. Results add observed identity and
placement evidence including `schematic`, `reference`, `uuid`, `lib_id`,
`unit_count`, `units`, `fields`, coordinates, rotation, and instance paths or
references where applicable. Grouping returns the same evidence per component.

Success additionally requires every bound unit's observed unit number, library
ID, project/hierarchy paths, x/y, rotation, and property values to match the
preselected target plus the intended mutation. Placement compares requested
Reference/Value, library and unit, and its tool's coordinate rules (component
placement snaps to 1.27 mm; power placement retains requested coordinates).
Edits preserve the other bound values; moves preserve relative unit positions,
and rotations preserve relative unit angles. Coordinate/angle comparisons allow
only serialization rounding below 0.000001 mm/degrees.

Missing, malformed, stale-revision, or wrong-document identities refuse with
`stale_target`, including mismatched intended values, before edits,
annotations, or grouping are committed. Component-target
resolution and committed readback reject duplicate UUID, reference/unit,
property, or instance identities and conflicting project, instance-unit,
or cross-unit hierarchy records
with the new `ambiguous_target` kind and include their candidates whenever
Konnect cannot prove one top-level symbol per bound UUID and one logical
reference across its units. A post-commit verification failure from edits,
annotations, or grouping returns `mutation_outcome_uncertain`, so inspect and
reload the named schematic before retrying. A move commits the symbol placement
before a separate junction-reconciliation write; if that second write or final
readback refuses, the move can already be durable. This additive response
change is planned for the next minor release; no tool or argument was renamed
or removed.

## Unreleased: connectivity-safe component deletion (minor release)

`delete_schematic_component`, `batch_delete`, and
`batch_delete_schematic_components` now resolve a complete logical component
before writing, remove only no-connect markers owned exclusively by deleted
pins, and reconcile junctions only at affected pin endpoints. Wires and labels
remain, matching KiCad's plain-delete behavior. Selecting one placed-unit UUID
through `batch_delete` deletes every placed unit of that reference.

The existing single-delete fields (`deleted`, `deleted_units`) and batch fields
(`deleted_count`, `deleted`, `errors`) remain. Single-delete results add
`deleted_unit_uuids`, plus count-and-UUID evidence for removed no-connects and
added or pruned junctions. Batch results add `deleted_components` (including
each reference's observed unit count and UUIDs), `deleted_item_uuids`, and the
same connectivity evidence fields. These values come from reloading the
committed schematic rather than echoing requested selectors.

Missing, protected, malformed, stale, wrong-document, or editor-locked targets
refuse with `stale_target` before a write. Duplicate UUID or reference/unit
identities refuse with `ambiguous_target` when Konnect cannot prove a unique
safe deletion. A post-write readback
that still observes a selected reference or UUID also returns `stale_target`;
inspect and reload the saved schematic before retrying because that refusal can
follow a committed write. This additive response change is planned for the next
minor release; no tool or argument was renamed or removed.

## Unreleased: complete schematic placement instances (minor release)

`add_schematic_component`, `batch_place_components`, and `add_power_symbol`
preserve every instance path when the saved root reuses a child schematic.
Existing inputs and response fields remain. Placement results now include
`schematic`, `project`, `instance_paths`, and observed symbol fields (`uuid`,
`added`, `reference`, `value`, `x`, `y`, `rotation`, `unit`). Batch results put
these fields in each `placed` entry; power placement retains `added_power` and
`junctions_added`. Values come from reloading the committed file.

Missing, foreign, duplicate, malformed, or obsolete saved instance paths,
references, or units return `stale_target` with `target` and `reason` before
placement writes. Repair the saved hierarchy and its complete symbol instance
metadata before retrying. Ambiguous
project ownership continues to use the existing `conflict` kind from #189.
If post-write readback cannot verify the target or symbol, `stale_target` may
follow a committed write: inspect/reload the file before retrying to avoid a
duplicate placement. This observes saved files only and does not claim an
atomic snapshot of the complete hierarchy or unsaved editor state.

See [Schematic project ownership](PROJECT_OWNERSHIP.md#placement-instance-validation)
for the acceptance matrix and limits. This additive response change is planned
for the next minor release; no tool or argument was renamed or removed.

## Unreleased: schematic ownership conflicts (minor release)

Symbol-loading operations and ERC root detection now refuse unproven or ambiguous
ancestor project ownership with the existing `conflict` kind. Previously, some
of these cases silently inherited unrelated libraries or treated the schematic
as projectless. `error.paths` names the schematic directory and every candidate
root. Restore the saved hierarchy or separate the independent document from the
unrelated project before retrying. Loose schematics with no candidate project
and adjacent library-table authority remain supported. See
[Schematic project ownership](PROJECT_OWNERSHIP.md) for the behavior and limits.

## Unreleased: Rust Specctra export is the default

`export_specctra_dsn.native_bridge_mode` now defaults to `disable`, so an
omitted value always selects the Rust/IPC exporter. This keeps the default path
free of Python and SWIG and makes its KiCad 11 direction explicit.

KiCad 10 users who deliberately want the authenticated ActionPlugin bridge can
pass `prefer` (use the native export when available, otherwise Rust) or
`require` (refuse when the native bridge is unavailable). No tool or argument
was removed.

## Unreleased: JLCPCB CPL uses native pad-box midpoints

JLCPCB assembly packages now require the requested board open in KiCad with IPC
enabled. `Mid X`/`Mid Y` use the union of KiCad's native board-space pad boxes,
then apply the existing correction policy. Board exports share one stable live
snapshot without saving the editor. Missing pad geometry or concurrent edits
refuse export before creating output. Other manufacturers and no-assembly
exports are unchanged. Review legacy anchor-compensation offsets to avoid double
correction; see [coordinates and evidence](JLCPCB_CPL_CORRECTIONS.md#matching-and-coordinates).

## Unreleased: JLCPCB manufacturing files use vendor-ready names and schema

`export_manufacturing_package(fab_house="jlcpcb", include_assembly=true)` now
publishes `BOM-<project>.csv` and `CPL-<project>.csv` instead of `bom.csv` and
`positions.csv`. The CPL contains JLCPCB's documented `Designator`, `Mid X`,
`Mid Y`, `Layer`, and `Rotation` columns rather than KiCad's native position
headers. The existing `files_generated.type="pick_and_place"` discriminator is
unchanged.

JLCPCB assembly exports require `position_units="mm"`. Grouped BOM references
are individually enumerated and DNP parts are excluded from both the BOM and
CPL. A malformed CPL, compressed BOM range, or BOM/CPL designator mismatch
returns an incomplete/error result instead of an upload instruction. Generic
and other-fabricator exports retain the existing `bom.csv`/`positions.csv`
names, inclusion policy, and KiCad-native position schema.

JLCPCB CPL rotation and position corrections are now applied after KiCad's
native geometry export. The optional `jlcpcb_cpl_corrections_path` input points
to a versioned project JSON policy; exact designator overrides take precedence
over the first matching project footprint prefix, which takes precedence over
Konnect's independently verified built-in rules. See
[JLCPCB CPL corrections](JLCPCB_CPL_CORRECTIONS.md) for the policy schema.

The response adds `placement_orientation` at the top level and on the
`pick_and_place` artifact. It records policy provenance, each applied rule with
before/after values, and every unmatched footprint. Its status is always
`PREVIEW_REQUIRED` and `physical_validation` is always `false`: a structurally
complete package is not evidence that JLCPCB's selected component models are
physically aligned. Inspect every part in Component Placements before ordering.

## Unreleased: remove inputs that never affected an operation

The following optional inputs were advertised but never read by their handlers.
Keeping them would let a client believe a request was honoured when the result was
identical without it.

| Removed input | Migration |
|---|---|
| `import_sheet_pins.project_name` | Omit it. Importing hierarchical labels as sheet pins does not modify project-instance paths. |
| `refill_zones.zones` | Omit it. KiCad IPC refills every zone on the active board and exposes no per-net selector. |
| `run_drc.tests` | Omit it. `kicad-cli pcb drc` runs the complete configured ruleset. Configure rules/waivers in KiCad; `severity` and `limit` only filter Konnect's returned report. |
| `audit_decoupling.board` and `audit_decoupling.max_distance_mm` | Run `audit_decoupling(schematic)` for net-connectivity coverage, then use PCB placement/clearance inspection for physical capacitor distance. The audit never measured PCB distance. |
| `export_manufacturing_package.quantity` | Omit it from export. Manufacturing files are quantity-independent; pass `quantity` to `estimate_cost` for pricing context. |
| `validate_for_manufacturing.schematic` | Run the board validator without it. Use `check_bom_health(schematic)` for the separate schematic/BOM review. |
| `move_connected.*` (all parameters) | The tool now refuses unconditionally: it never implemented the connected move and silently delegated to a plain symbol move while reporting connections preserved (#315). Use `move_schematic_component`, then re-route the affected nets. The parameters return when the wire-carrying move is actually built. |

These removals narrow the schema to behavior Konnect can verify. They do not change
the generated files or analysis because the removed values had no implementation.

## v0.16.0: JLCPCB cost estimates can use a root schematic

`estimate_cost.schematic` is optional and supplies LCSC fields for saved board
footprints with matching symbol identity, footprint and value. When omitted,
the estimator tries the same-stem root schematic. The saved PCB determines the
assembly population.


## Unreleased: fabrication packages omit DNP assembly rows

`export_manufacturing_package` excludes DNP symbols from the BOM for every fab
house. Non-JLCPCB position CSVs exclude DNP footprints and honor DNP annotations
from the explicitly selected schematic. For a same-stem schematic next to the
board, a unique reference and matching footprint can identify a DNP position
when the footprint has no schematic link yet. An ambiguous or conflicting link
leaves the package incomplete.

`estimate_cost` lists the identified LCSC references using fallback average
pricing when the local JLCPCB catalog file is absent.

## Unreleased: `flip_component` on an open board uses KiCad 10.0.6's native `FlipItems`

`flip_component` previously refused unconditionally whenever KiCad was
reachable, because the vendored IPC protocol had no footprint-flip command
(#604). KiCad 10.0.6 added a native `FlipItems` command, so a board that is
open live in KiCad **10.0.6 or newer** now flips through that command inside
one KiCad undo transaction — the same transform the GUI's **F** key performs,
including the footprint's 3D-model offset/rotation — and reports
`"source": "ipc"`. Konnect never saves the board on this path.

A reachable KiCad older than 10.0.6 (or any endpoint without the handler)
answers `AS_UNHANDLED`; Konnect reports this as a structured
`unsupported_capability` error naming the observed KiCad version and the
10.0.6 requirement, rather than falling back to editing the file. A mutation
that appears to succeed but whose fresh post-flip readback cannot confirm the
result returns a distinct `mutation_outcome_uncertain` error instead of either
success or a plain failure — inspect the board in KiCad and reconcile before
retrying.

The **closed-board** file fallback is unchanged and only reachable when no
live KiCad holds the named board at all: it keeps refusing any footprint whose
3D model carries a non-zero `offset.y`, `rotate.x`, or `rotate.y`, since
reproducing KiCad's own 3D-model flip transform for that path remains out of
scope. `flip_component`'s tool description and `BoardAccess` classification
changed from "requires a closed board" to live-preferred-with-fallback to
reflect this; existing closed-board callers are unaffected.

## Unreleased: `add_net` is idempotent on legacy boards

`add_net` now returns an existing legacy net's observed numeric ID without
writing when the requested name is already declared. Its JSON response adds a
`created` boolean so callers can distinguish a new insertion from an idempotent
no-op. New declarations use the board's newline convention, canonical tab
indentation, escaped S-expression text, and an ID one greater than the highest
observed top-level declaration.

KiCad 10 boards still refuse the operation before writing because they have no
top-level numeric net table. That refusal is now the structured
`unsupported_capability` kind. Create a KiCad 10 net by naming it on a pad or
copper item instead.

## Unreleased: `score_placement` discloses whether it scored a live or saved board (patch release)

`score_placement` always read the saved `.kicad_pcb` file, even when KiCad held
that exact board open live with unsaved moves or edits. A hard courtyard-overlap
introduced by a live `move_component` could be entirely absent from the response
with no error and no indication the answer was stale (#595).

The tool now prefers the exact board's live IPC snapshot (via `SaveDocumentToString`,
the same read-only mechanism `run_drc`'s `sync_live_board` uses) when KiCad has it
open, falling back to the saved file otherwise. Scoring policy and every existing
field are unchanged; the response adds `source`, either `"ipc"` or `"saved_file"`
(matching `run_drc`'s own source-disclosure convention), so a caller can tell
which board state was judged.

## v0.14: file writes and footprint attributes require explicit destructive intent

`create_footprint` refuses an existing output by default. Pass `overwrite: true`
only after inspecting it; replacement still refuses if that inspected revision
changes while the tool prepares the new footprint. `create_symbol` refuses a
name already present in the library. Design mutations now report a write conflict
when their source changed instead of silently overwriting the newer revision.
Reload the document and re-plan before retrying.

`set_footprint_metadata.attributes` now merges flags with the existing list.
It preserves solder-mask bridge permission and future KiCad flags. To replace or
clear the complete list, explicitly pass `replace: true`. Its response adds
`attributes: {before: [...], after: [...]}`.

Project-settings tools also refuse `~<project>.kicad_pro.lck`, including a lock
left by Eeschema with no PCB Editor open. A lock cannot safely be assumed stale
from KiCad 10's username/hostname metadata. Close editors and verify ownership
before manually removing a leftover lock.

## Unreleased: schematic net queries expose pins, UUIDs, and missing names

`get_net_connections` adds `pins` with `reference`, `unit`, `pin_number`,
`pin_name`, `electrical_type`, and endpoint coordinates `x` and `y` in mm.
The query uses the saved schematic sheet. Pin membership follows the connected
net, including aliases and disconnected segments joined by a shared net name.
Power symbols and power flags are omitted from the component pin list.

Both net queries return `uuid` on each label, including the symbol UUID for a
power label. `get_net_connectivity` also returns each wire's `uuid`. The field
is `null` if the file has no identifier for that item. Labels are filtered by the queried alias after decoding KiCad's
`{slash}` net-name escape.

Both tools now report a missing name as an MCP tool error with
`error: {kind: "not_found", net, suggestions}`. Suggestions are the sorted
known names that match case-insensitively, or an empty array. A named net
without component pins still returns a successful result.

## Unreleased saved-sheet net analysis

Saved-sheet net queries and `export_netlist_summary` now include generated
names for unlabeled connections that join distinct annotated component pins,
such as `Net-(R1-Pad2)`. If an existing alias uses the same text, the
generated query name receives a numbered suffix. For named pins on multi-unit
symbols, saved-file analysis uses KiCad's default alphabetic unit suffix. An
isolated unnamed pin still returns `null` in the pin query or `"~"` in the summary. The inventory continues to expose named
aliases. Both `A/B` and `A{slash}B` look up the same alias; the label inventory
continues to show the literal saved text. Invisible power-input pins on legacy
symbols contribute their saved pin name as a global alias. Pin analysis uses
the active saved unit and body style.

The analysis compares coordinates in KiCad's schematic internal units
(0.0001 mm). `find_orphan_items` includes dangling wire ends, floating labels,
and unconnected pins in `orphans`. The optional `tolerance` controls which of
them also appear in `near_misses`. The default analysis scope is the requested schematic file. Set
`export_netlist_summary.scope` to `project` on a top-level schematic to include
saved child instances, sheet-pin links and global aliases. This mode reports
`sheet_instance_path` on component placements. The native exporter remains the
source for bus expansion and other KiCad-specific netlist features.

## Unreleased KiCad platform integration

A KiCad launcher that exits during startup now returns **launched: false** with
its observed **exit_status** and a bounded **stderr_tail**. The optional **board**
argument separates endpoint responsiveness (**ipc_ready**) from exact PCB
readiness (**requested_open**). An unsupported or incomplete board observation
has **requested_open: null**. A proven absence is **false**.

KiCad's legacy filename-only schematic response marks schematic document
identity unsupported in **get_editor_state**, while the PCB observation remains
available. Selection and target tools report **unsupported_capability** for that
specific schematic response. Malformed typed identifiers still report a stale
target.

Diagnostics present ordinary Windows canonical drive and UNC paths in their
usual spelling. The transaction journal keeps its existing relative-path format.

## Unreleased: saved references and package counts in schematic audits

Standalone schematic audits with `schematic_scope: "hierarchy"` use saved
reference designators for the selected project and each logical sheet
instance. `sheet_instance_path` still identifies the finding's location.
When reference records for a reused sheet are missing or ambiguous, the
audit marks coverage partial and identifies the affected instance.

`check_bom_health` counts each numbered package once per sheet instance.
Units that have distinct numbers and share the same library definition and
value form one package. Conflicting assignments are reported, and unnumbered
placements are counted individually. The inventory includes saved
`in_bom` components and keeps DNP parts, matching the KiCad BOM export
default. The audit checks missing value, footprint, and MPN or LCSC fields.
Set `check_passive_mpn: false` to exempt the standard `Device` resistor,
capacitor, inductor, and diode families from the MPN check.

## Unreleased - symbol keywords, split libraries and footprint tags

`search_symbols` matches top-level symbol names and their `ki_keywords`
properties in both combined `.kicad_sym` files and registered split
libraries. In a split directory only the symbol matching each file's
name is returned, so its ID works with `get_symbol_info`.

`search_footprints` matches filenames and footprint `tags`. A filename
match still works if the file contents cannot be read. Both tools match
case-insensitive substrings and return no hits for `limit: 0`.

Footprint search considers regular `.kicad_mod` files with UTF-8 names.
When a filename does not match, the search reads the file to check its
tags, even for short queries. It stops at `limit` hits. A search with no
matches can therefore read every footprint in the registered libraries.

## Unreleased - library search and listing on a fresh KiCad installation

`search_symbols`, `search_footprints`, `list_symbol_libraries`, and
`list_footprint_libraries` read the selected KiCad user table when it exists.
When it is absent, these tools can read the matching installation's shipped
template and include `table_source: "template"` in the response. They do not
install or modify the user table.

When neither a requested project table, a user table nor a shipped template is
available, a search or global listing returns `library_table_unavailable`.
An existing empty table or a search with no matches still returns an empty
result. Unreadable and malformed tables return a diagnostic.

`search_footprints` accepts an optional `project` path to a `.kicad_pro` file
or a project directory. It defaults to the server's configured
`project_dir`. Project footprint libraries are searched first. When a project
and global table use the same nickname, the project entry is used for search.

## Unreleased `connect_to_net` checks the endpoint's saved net

When an attached label proves the requested name and scope on the saved sheet,
`connect_to_net` returns `connected` and `already_connected: true` without
writing another wire or label. The existing label type and geometry stay in
place. If the endpoint belongs to a different named net or label scope, the tool returns
`would_join_nets` with the existing names, the requested name, and the endpoint
position. Pass `allow_join: true` to authorize an intentional join.
