//! `add_power_symbol`: a power symbol at a point on the sheet or on a named
//! pin, refused when it would join nets the caller did not name, written once
//! (#37, `docs/plans/issue-37-power-symbols.md`).

use super::sch_connectivity::{
    analysis_net_labels, analysis_net_name, schematic_point, wire_covers_point,
};
use super::sch_label_rename_guard::{merges_from_additions, SheetNets};
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tool;
use crate::tools::sch_components::{ComponentTargetUnit, PlacementFields};
use crate::tools::sch_route_safety::allow_join;
use crate::tools::sch_values::{check_schematic_coord, net_name, SCHEMATIC_COORD_LIMIT_MM};
use crate::tools::{
    get_path, invalid_arg, CommittedRead, SheetInstanceContext, ToolContext, ToolDef,
};
use anchor::{Placing, PowerAnchor};
use konnect_schematic_editor as cse;
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{
    extract_lib_pins_for_placement, extract_sheet_pins, extract_symbol_instance, extract_wires,
    find_lib_symbol, has_schematic_extension, pin_endpoint, write_schematic_if_unchanged,
    SymbolInstance,
};
use konnect_sexp::writer::read_consistent;
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

#[cfg(test)]
#[path = "sch_power_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sch_power_role_tests.rs"]
mod role_tests;

#[cfg(test)]
#[path = "sch_power_pin_tests.rs"]
mod pin_tests;

#[cfg(test)]
#[path = "sch_power_edge_tests.rs"]
mod edge_tests;

#[path = "sch_power_anchor.rs"]
mod anchor;

#[cfg(test)]
#[path = "sch_power_anchor_tests.rs"]
mod anchor_tests;

#[cfg(test)]
#[path = "sch_power_rail_tests.rs"]
mod rail_tests;

const OPERATION: &str = "add_power_symbol";

pub(super) fn tool() -> ToolDef {
    tool!(
        "add_power_symbol",
        "Add a power symbol (VCC, GND, etc.) to the schematic, at a point (x, y, rotation) or \
         on a named pin (reference + pin_number, direction). A point is snapped to the 1.27mm \
         grid like the other placers. On a pin the symbol's pin lands on the pin's endpoint, \
         unsnapped, and the symbol is turned so its body extends away from the part (direction \
         auto), or the named way; a ground on an up-facing pin is therefore drawn upside down, \
         clear of the part. Reports the placed coordinates. Auto-numbers the \
         internal #PWR reference to the lowest number free on the sheet. power_net must name a \
         power:<name> library symbol marked (power), with a pin in the unit and body style it \
         is placed with, and exactly one pin for a pin anchor. Refused with would_join_nets \
         unless allow_join is true, then listed in joins: a symbol on a net that already \
         carries another name (a label, another power symbol, a hidden power pin, or a sheet \
         pin of another name), and a junction that joins two nets at the point; on a pin, \
         joining any net but the pin's own. A placement whose \
         symbol definition does not resolve hides its pins from this check, so the call is then \
         refused with plan_blocked unless allow_join is true, as is one that the new definition \
         would resolve. A PWR_FLAG names no net, so any join it makes is refused. The check \
         reads this sheet only. The same rail of the same scope (local or global) already at the \
         point, with a pin of the same type where the new pin would land, is a no-op \
         (already_present, written false). On a pin, the same rail already on the pin's net \
         (by the symbol's Value, through a wire or a same-named label) is a no-op \
         (already_connected, written false). A point or pin outside KiCad's coordinate range \
         after snapping is invalid_argument. A pin \
         landing mid-wire gets its junction in the same write. Preserves every saved hierarchy \
         instance and reports committed-file readback; refuses stale instance metadata before \
         writing.",
        json!({
            "type": "object",
            "properties": {
                "schematic": { "type": "string" },
                "power_net": { "type": "string", "description": "Net name (e.g. 'VCC', 'GND'); the library symbol is power:<power_net>" },
                "x": { "type": "number", "description": "Point anchor, with y" },
                "y": { "type": "number", "description": "Point anchor, with x" },
                "rotation": { "type": "number", "description": "Point anchor only. Multiple of 90 degrees, normalized modulo 360", "default": 0 },
                "reference": { "type": "string", "description": "Pin anchor, with pin_number: the part's reference or placement uuid" },
                "pin_number": { "type": "string", "description": "Pin anchor, with reference" },
                "direction": { "type": "string", "enum": anchor::direction_names(), "default": "auto",
                    "description": "Pin anchor only. The way the symbol's body extends from the pin endpoint; auto is away from the part" },
                "allow_join": { "type": "boolean", "default": false,
                    "description": "Place a symbol that joins nets, and list each join in joins. Default false: refuse." }
            },
            "required": ["schematic", "power_net"]
        }),
        |args, ctx| async move { handle_add_power_symbol(args, ctx).await }
    )
    .with_kicad_config()
}

/// The lowest `#PWR` number no symbol on the sheet is using.
///
/// Counting the power symbols instead re-issues a live designator after a
/// deletion: drop `#PWR028` from a sheet of 29 and the count is 28, so the
/// next symbol is handed `#PWR029` — still in use, silently duplicated.
fn next_pwr_number(sch: &cse::Schematic) -> u32 {
    let used: std::collections::HashSet<u32> = sch
        .symbols
        .iter()
        .filter_map(|s| s.reference())
        .filter_map(|r| r.strip_prefix("#PWR"))
        .filter_map(|n| n.parse::<u32>().ok())
        .collect();
    (1u32..).find(|n| !used.contains(n)).unwrap_or(1)
}

pub(super) async fn handle_add_power_symbol(
    args: &Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let path = get_path(args, "schematic")?;
    if !has_schematic_extension(&path) {
        return Ok(invalid_arg("schematic", "must be a .kicad_sch file"));
    }
    let request = match PowerRequest::parse(args) {
        Ok(request) => request,
        Err(refusal) => return Ok(refusal),
    };
    let before = read_consistent(&path)?;
    add_power_symbol(&path, &before, &request)
}

pub(crate) struct PowerRequest {
    power_net: String,
    anchor: PowerAnchor,
    allow_join: bool,
}

impl PowerRequest {
    pub(crate) fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let power_net = net_name(args, "power_net")?;
        if power_net.trim() != power_net {
            return Err(invalid_arg(
                "power_net",
                "leading or trailing whitespace is part of a KiCad name; remove it",
            ));
        }
        Ok(Self {
            power_net: power_net.to_owned(),
            anchor: PowerAnchor::parse(args)?,
            allow_join: allow_join(args)?,
        })
    }
}

/// One new power symbol: its identity and where its pin goes.
struct PowerSymbolPlan {
    uuid: String,
    reference: String,
    lib_id: String,
    at: (f64, f64),
    rotation: f64,
}

/// Plan, guard, write and read back one symbol against `before`, the bytes
/// the caller read. The write is refused as a conflict when the file no
/// longer holds exactly those bytes.
pub(crate) fn add_power_symbol(
    path: &Path,
    before: &str,
    request: &PowerRequest,
) -> anyhow::Result<CallToolResult> {
    let mut sch = cse::Schematic::from_source(path, before)?;
    let context = match crate::tools::sheet_instance_context(path, &mut sch) {
        Ok(context) => context,
        Err(error) => return Ok(error.into_tool_result()),
    };
    if let Err(error) = crate::tools::validate_sheet_instance_state(path, &sch, &context) {
        return Ok(error.into_tool_result());
    }
    let before_tree = parse_sexp(before)?;
    let lib_id = format!("power:{}", request.power_net);
    let src = match crate::tools::library::KiCadSymbolSource::for_file(path) {
        Ok(source) => source,
        Err(error) => return Ok(error.into_tool_result()),
    };
    if !cse::library::ensure_lib_symbol(&mut sch, &lib_id, &src) {
        return Ok(crate::tools::lib_symbol_not_found_error(&lib_id, &src));
    }
    let embedded = parse_sexp(&sch.to_source())?;
    let Some(pins) = power_definition(&embedded, &lib_id).map(anchor::placed_pins) else {
        return Ok(invalid_arg(
            "power_net",
            &format!(
                "{lib_id} is not a power symbol: its definition has no (power) marker, so it \
                 would name no net"
            ),
        ));
    };
    let placing = match request.anchor.place(&before_tree, &lib_id, &pins) {
        Ok(placing) => placing,
        Err(refusal) => return Ok(refusal),
    };
    // Spelled by the rule `annotate_schematic` uses, which is eeschema's:
    // `#PWR01`, `#PWR010`, `#PWR0100`. `{:03}` put a second spelling of the
    // same number beside every eeschema-numbered symbol (#583).
    let plan = PowerSymbolPlan {
        uuid: uuid::Uuid::new_v4().to_string(),
        reference: super::sch_annotate::format_designator("#PWR", next_pwr_number(&sch)),
        lib_id,
        at: placing.at,
        rotation: placing.rotation,
    };
    let placement = add_power_symbol_to(&mut sch, &context, &request.power_net, &plan);
    let placed_tree = parse_sexp(&sch.to_source())?;
    // Where the new symbol's pins land and what they are, read from the
    // placed definition: a pin need not sit at the origin.
    let Some(new) = placed_power_symbols(&placed_tree)
        .into_iter()
        .find(|symbol| symbol.instance.uuid.as_deref() == Some(plan.uuid.as_str()))
        .filter(|symbol| !symbol.pins.is_empty())
    else {
        return Ok(invalid_arg(
            "power_net",
            &format!(
                "{} has no pin in the unit and body style it is placed with, so the symbol \
                 would connect to nothing",
                plan.lib_id
            ),
        ));
    };
    let planned = &new.pins;
    if let Some(refusal) = pin_outside_range(&plan.lib_id, planned) {
        return Ok(refusal);
    }
    let anchor_json = request.anchor.to_json(&placing);
    let existing = match &placing.target {
        None => existing_symbol_at(&before_tree, request, &new).map(|found| (found, false)),
        Some(target) => {
            match anchor::already_on_rail(before, &before_tree, &request.power_net, &new, target) {
                Ok(found) => found.map(|found| (found, true)),
                Err(reason) => return Ok(plan_blocked(vec![reason])),
            }
        }
    };
    if let Some((existing, connected)) = existing {
        return Ok(unchanged(existing.instance, anchor_json, connected));
    }
    // A power pin landing mid-segment on an existing wire needs a junction
    // dot, or KiCad ERC reports it as not connected. It goes into the same
    // candidate, so the guard sees it and one write carries both.
    let junctions = crate::tools::pin_midwire_junctions(&placed_tree, &plan.reference);
    for &(x, y) in &junctions {
        sch.add_junction(x, y);
    }
    let candidate = sch.to_source();

    let target_at = placing.target.as_ref().map(|target| target.at);
    let guard = match join_guard(before, &candidate, &plan, request, planned, target_at) {
        Ok(found) => found,
        Err(reason) => return Ok(plan_blocked(vec![reason])),
    };
    if let Some(refusal) = refusal(&guard, request, planned) {
        return Ok(refusal);
    }
    let warnings = warnings(&before_tree, request, &placing, planned, &guard.unlisted);

    write_schematic_if_unchanged(path, before, &candidate)?;
    match read_back(path, &candidate, &placement, &context) {
        Ok(mut observed) => {
            observed["anchor"] = anchor_json;
            Ok(respond(observed, &junctions, guard.joins, warnings))
        }
        Err(reason) => Ok(crate::tools::saved_file_uncertain(path, OPERATION, reason)),
    }
}

/// The written symbol's readback with what the call added and found.
fn respond(
    mut observed: Value,
    junctions: &[(f64, f64)],
    joins: Vec<Value>,
    warnings: Vec<String>,
) -> CallToolResult {
    observed["added_power"] = observed["value"].clone();
    observed["junctions_added"] = json!(junctions
        .iter()
        .map(|&(x, y)| json!({"x": round6(x), "y": round6(y)}))
        .collect::<Vec<_>>());
    observed["already_present"] = json!(false);
    observed["already_connected"] = json!(false);
    observed["written"] = json!(true);
    observed["joins"] = json!(joins);
    observed["warnings"] = json!(warnings);
    CallToolResult::json(&observed)
}

/// The no-write response for a symbol already there: at the point
/// (`already_present`) or on the pin's net (`already_connected`).
fn unchanged(instance: SymbolInstance, anchor: Value, connected: bool) -> CallToolResult {
    CallToolResult::json(&json!({
        "reference": instance.reference,
        "uuid": instance.uuid,
        "lib_id": instance.lib_id,
        "value": instance.value,
        "x": round6(instance.x),
        "y": round6(instance.y),
        "anchor": anchor,
        "already_present": !connected,
        "already_connected": connected,
        "written": false,
        "joins": [],
        "warnings": [],
        "junctions_added": [],
    }))
}

/// The refusal for a call that would join nets, or that the guard could not
/// check, unless the caller allowed joins.
fn refusal(guard: &Guard, request: &PowerRequest, planned: &[PlacedPin]) -> Option<CallToolResult> {
    if request.allow_join {
        None
    } else if !guard.reasons.is_empty() {
        Some(refuse_joins(guard, planned))
    } else if !guard.unlisted.is_empty() {
        Some(plan_blocked(vec![unlisted_reason(&guard.unlisted)]))
    } else {
        None
    }
}

/// Add the planned symbol to `sch` with its library fields and one instance
/// entry per sheet instance, and return the placement the readback checks.
fn add_power_symbol_to(
    sch: &mut cse::Schematic,
    context: &SheetInstanceContext,
    power_net: &str,
    plan: &PowerSymbolPlan,
) -> ComponentTargetUnit {
    let lib_id = &plan.lib_id;
    let ((x, y), rotation) = (plan.at, plan.rotation);
    let metadata = cse::library::symbol_metadata(sch, lib_id);
    let placement_fields = PlacementFields::resolve(lib_id, &metadata, Some(power_net), None);
    let mut sym = cse::Symbol::new(lib_id.clone(), x, y);
    sym.at.rotation = Some(rotation);
    sym.unit = 1;
    sym.set_attributes(placement_fields.attributes);
    sym.uuid = plan.uuid.clone();

    // Property (at …) is absolute sheet coords — same as add_schematic_component.
    // Bare Property::new writes no (at); KiCad then defaults to (0,0) and every
    // #PWR piles up in the top-left corner. Hide Reference like eeschema does
    // (property-level `(hide yes)`, matching what KiCad 10 itself writes).
    //
    // The library anchors matter most here: GND anchors Value below the
    // graphic but VCC/+5V/+3V3 anchor it above, so one fixed offset cannot
    // suit both (#101).
    let anchors = cse::library::field_anchors(sch, lib_id);
    let t = konnect_sexp::geometry::PinTransform {
        comp_x: x,
        comp_y: y,
        rotation_deg: rotation,
        mirror_x: false,
        mirror_y: false,
    };
    let (ref_x, ref_y, ref_rot) =
        crate::tools::field_at(anchors.reference_at, crate::tools::FALLBACK_REFERENCE_AT, t);
    let (val_x, val_y, val_rot) =
        crate::tools::field_at(anchors.value_at, crate::tools::FALLBACK_VALUE_AT, t);
    let positioned = crate::tools::positioned_property;
    let centred = cse::library::FieldJustify::default();
    sym.properties.push(positioned(
        "Reference",
        &plan.reference,
        ref_x,
        ref_y,
        ref_rot,
        true,
        anchors.reference_justify,
    ));
    sym.properties.push(positioned(
        "Value",
        &placement_fields.value,
        val_x,
        val_y,
        val_rot,
        false,
        anchors.value_justify,
    ));
    sym.properties.push(positioned(
        "Footprint",
        &placement_fields.footprint,
        x,
        y,
        0.0,
        true,
        centred,
    ));
    sym.properties.push(positioned(
        "Datasheet",
        &metadata.datasheet,
        x,
        y,
        0.0,
        true,
        centred,
    ));
    sym.properties.push(positioned(
        "Description",
        &metadata.description,
        x,
        y,
        0.0,
        true,
        centred,
    ));

    // Instance entry, keyed to the root sheet UUID like eeschema writes it —
    // without a resolvable "/<root-uuid>" path KiCAD's netlister drops the
    // symbol from net formation.
    for instance_path in &context.instance_paths {
        sym.set_instance_path(&context.project_name, instance_path, &plan.reference, 1);
    }

    let placement = ComponentTargetUnit::placement(
        &plan.uuid,
        context,
        lib_id,
        x,
        y,
        rotation,
        // add_power_symbol takes no mirror; a power symbol is placed upright
        // and the readback asserts nothing put a reflection on it.
        None,
        &plan.reference,
        &placement_fields,
        1,
    );
    sch.add_symbol(sym);
    placement
}

/// The embedded definition `lib_id` when it carries KiCad's `(power)` marker,
/// without which the symbol names no net.
fn power_definition<'a>(tree: &'a SexpNode, lib_id: &str) -> Option<&'a SexpNode> {
    tree.find("lib_symbols")?
        .find_all("symbol")
        .into_iter()
        .find(|symbol| {
            symbol.get(1).and_then(SexpNode::as_str) == Some(lib_id)
                && symbol.find("power").is_some()
        })
}

/// A pin of a placed symbol: where it lands and its electrical type.
struct PlacedPin {
    at: (f64, f64),
    kind: String,
}

impl PlacedPin {
    /// The same point in KiCad's internal units, as the electrical graph
    /// compares them.
    fn at_same_point(&self, (x, y): (f64, f64)) -> bool {
        schematic_point(self.at.0, self.at.1) == schematic_point(x, y)
    }
}

/// Where the planned pins land, as `(x, y)` points for a message.
fn pins_at(planned: &[PlacedPin]) -> String {
    let points: Vec<String> = planned
        .iter()
        .map(|pin| format!("({}, {})", round6(pin.at.0), round6(pin.at.1)))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    points.join(", ")
}

/// KiCad clamps a pin as it clamps a symbol origin, so a pin off its origin
/// can leave the range while the origin stays inside it.
fn pin_outside_range(lib_id: &str, planned: &[PlacedPin]) -> Option<CallToolResult> {
    let outside = |value: f64| check_schematic_coord(value, "").is_err();
    let (x, y) = planned
        .iter()
        .map(|pin| pin.at)
        .find(|&(x, y)| outside(x) || outside(y))?;
    let key = if outside(x) { "x" } else { "y" };
    Some(invalid_arg(
        key,
        &format!(
            "a pin of {lib_id} would land at ({}, {}), outside the schematic coordinate \
             range of +-{SCHEMATIC_COORD_LIMIT_MM} mm; KiCad would clamp it",
            round6(x),
            round6(y)
        ),
    ))
}

/// A placed `(power)` symbol, its scope, and the pins of its active unit and
/// body style.
struct PlacedPower {
    instance: SymbolInstance,
    /// `(power global)`, or the legacy `(power)` KiCad reads as global; false
    /// for `(power local)`, whose name stays on its own sheet.
    global: bool,
    pins: Vec<PlacedPin>,
}

fn placed_power_symbols(tree: &SexpNode) -> Vec<PlacedPower> {
    let library = tree
        .find("lib_symbols")
        .map(|node| node.find_all("symbol"))
        .unwrap_or_default();
    tree.find_all("symbol")
        .into_iter()
        .filter_map(|placement| {
            let instance = extract_symbol_instance(placement)?;
            let definition = find_lib_symbol(&library, &instance)?;
            let power = definition.find("power")?;
            let global = power.get(1).and_then(SexpNode::as_str) != Some("local");
            let t = instance.pin_transform();
            let pins = extract_lib_pins_for_placement(definition, placement, instance.unit)
                .iter()
                .map(|pin| PlacedPin {
                    at: pin_endpoint(pin, t),
                    kind: pin.electrical_type.clone(),
                })
                .collect();
            Some(PlacedPower {
                instance,
                global,
                pins,
            })
        })
        .collect()
}

/// A `(power)` symbol already where the new one would go, as the no-write
/// response: its placed Value names the requested rail (the Value names the
/// net in KiCad, not the `lib_id`), and every planned pin has a pin of the
/// same electrical type at the same point. The type keeps a `PWR_FLAG`
/// (`power_out`, names nothing) and a rail (`power_in`) apart whatever their
/// Values read. The scope must match too: a local `GND` leaves the point off
/// the global `GND` rail.
fn existing_symbol_at(
    tree: &SexpNode,
    request: &PowerRequest,
    new: &PlacedPower,
) -> Option<PlacedPower> {
    let rail = analysis_net_name(&request.power_net);
    placed_power_symbols(tree).into_iter().find(|symbol| {
        analysis_net_name(&symbol.instance.value) == rail
            && symbol.global == new.global
            && new.pins.iter().all(|want| {
                symbol
                    .pins
                    .iter()
                    .any(|pin| pin.kind == want.kind && pin.at_same_point(want.at))
            })
    })
}

/// What the join guard found on the candidate.
struct Guard {
    reasons: Vec<String>,
    nets: BTreeSet<String>,
    joins: Vec<Value>,
    /// Placements whose pins the guard cannot see, before or after the
    /// write. A placement the new definition resolves counts: embedding it
    /// gives that placement pins, and so a net, the caller never named.
    unlisted: Vec<String>,
}

impl Guard {
    fn refuse(&mut self, reason: String, nets: impl IntoIterator<Item = String>, join: Value) {
        self.reasons.push(reason);
        self.nets.extend(nets);
        self.joins.push(join);
    }
}

/// Joins the new symbol makes on this sheet: a second name on its net (a
/// label, power symbol or hidden power pin, read on the candidate graph), a
/// sheet pin of another name, and a merge that reaches more than the
/// requested net and groups already named only `power_net`. The requested
/// net of a pin anchor is the before group of the pin at `target`; a point
/// names no group, so one group of any name passes as the net at the point.
/// A symbol that names no net (`names_rail` false, a `PWR_FLAG`) shares no
/// name with any group, so every merge it makes is foreign.
fn join_guard(
    before: &str,
    candidate: &str,
    plan: &PowerSymbolPlan,
    request: &PowerRequest,
    planned: &[PlacedPin],
    target: Option<(f64, f64)>,
) -> Result<Guard, String> {
    let names_rail = planned.iter().any(|pin| pin.kind == "power_in");
    let at = pins_at(planned);
    let mut before_nets = SheetNets::with_power_pins(before)?;
    let requested = target.map(|(x, y)| before_nets.root_at(x, y));
    let unrequested = usize::from(requested.is_none());
    let mut after = SheetNets::with_power_pins(candidate)?;
    let rail = analysis_net_name(&request.power_net);
    let unlisted: BTreeSet<String> = before_nets
        .unlisted()
        .iter()
        .chain(after.unlisted())
        .cloned()
        .collect();
    let mut guard = Guard {
        reasons: Vec::new(),
        nets: BTreeSet::new(),
        joins: Vec::new(),
        unlisted: unlisted.into_iter().collect(),
    };
    for merge in merges_from_additions(&before_nets, &after)? {
        let foreign = merge
            .before_groups()
            .filter(|&(root, _)| Some(root) != requested)
            .filter(|&(_, names)| !names_rail || *names != [rail.clone()])
            .count();
        if foreign <= unrequested {
            continue;
        }
        let nets: Vec<String> = merge
            .before_groups()
            .flat_map(|(_, names)| names.iter().cloned())
            .collect();
        let reason = merge.change.reason_for(&format!("a {rail} pin at {at}"));
        guard.refuse(reason, nets, merge.change.to_json());
    }
    let others: Vec<String> = after
        .names_on_label_net(&plan.uuid)
        .into_iter()
        .filter(|name| *name != rail)
        .collect();
    if !others.is_empty() {
        let reason = format!(
            "the net at {at} would carry '{rail}' and {}: two names on one net",
            quoted(&others)
        );
        let nets: Vec<String> = others.into_iter().chain([rail.clone()]).collect();
        let join = json!({ "kind": "second_name", "nets": nets });
        guard.refuse(reason, nets, join);
    }
    let pins: Vec<String> = after
        .sheet_pins_on_label_net(&plan.uuid)
        .into_iter()
        .filter(|name| analysis_net_name(name) != rail)
        .collect();
    if !pins.is_empty() {
        let reason = format!(
            "the net at {at} leaves this sheet through sheet pin {}, and '{rail}' would rename \
             it on both sheets",
            quoted(&pins)
        );
        let nets: Vec<String> = pins.iter().cloned().chain([rail.clone()]).collect();
        let join = json!({ "kind": "sheet_pin", "sheet_pins": pins, "nets": nets });
        guard.refuse(reason, nets, join);
    }
    Ok(guard)
}

fn quoted(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|name| format!("'{name}'")).collect();
    names.join(", ")
}

fn refuse_joins(guard: &Guard, planned: &[PlacedPin]) -> CallToolResult {
    let mut at: Vec<[f64; 2]> = planned
        .iter()
        .map(|pin| [round6(pin.at.0), round6(pin.at.1)])
        .collect();
    at.dedup();
    let message = format!(
        "{OPERATION} wrote nothing: {}; set allow_join: true to join the nets explicitly",
        guard.reasons.join("; ")
    );
    CallToolResult::error_kind(
        ToolErrorKind::WouldJoinNets {
            nets: guard.nets.iter().cloned().collect(),
            at,
        },
        message,
    )
}

fn plan_blocked(reasons: Vec<String>) -> CallToolResult {
    let message = format!("{OPERATION} wrote nothing: {}", reasons.join("; "));
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_owned(),
            reasons,
        },
        message,
    )
}

fn unlisted_reason(unlisted: &[String]) -> String {
    format!(
        "the library definition of {} does not resolve, so their pins are on no net here and \
         the join check cannot see them; fix the symbol, or set allow_join: true to place the \
         symbol unchecked against them",
        unlisted.join(", ")
    )
}

/// Re-read the written file, confirm it holds the candidate, and read the new
/// symbol back. `Err` is a reason for an uncertain outcome.
fn read_back(
    path: &Path,
    candidate: &str,
    placement: &ComponentTargetUnit,
    context: &SheetInstanceContext,
) -> Result<Value, String> {
    crate::tools::committed_read_fault(CommittedRead::Reload)
        .map_err(|error| format!("saved schematic could not be reloaded: {error}"))?;
    let committed = read_consistent(path)
        .map_err(|error| format!("saved schematic could not be reloaded: {error}"))?;
    if committed != candidate {
        return Err("the file does not hold the planned bytes".to_owned());
    }
    let committed = cse::Schematic::from_source(path, committed)
        .map_err(|error| format!("saved schematic could not be parsed: {error}"))?;
    super::sch_components::placed_component_readback(path, &committed, placement, context).map_err(
        |error| {
            format!(
                "saved placement readback failed: {}",
                super::sch_components::tool_error_summary(&error)
            )
        },
    )
}

/// What KiCad ERC will flag, or the guard could not check, that is not refused.
fn warnings(
    tree: &SexpNode,
    request: &PowerRequest,
    placing: &Placing,
    planned: &[PlacedPin],
    unlisted: &[String],
) -> Vec<String> {
    let wires = extract_wires(tree);
    let pins = super::analysis_pin_endpoints(tree);
    let sheet_pins = extract_sheet_pins(tree);
    let labels = analysis_net_labels(tree);
    let touches = planned.iter().any(|pin| {
        let (x, y) = pin.at;
        wires.iter().any(|w| wire_covers_point(x, y, w))
            || pins.iter().any(|&at| pin.at_same_point(at))
            || sheet_pins.iter().any(|&at| pin.at_same_point(at))
            || labels
                .iter()
                .any(|label| pin.at_same_point((label.x, label.y)))
    });
    let mut warnings = Vec::new();
    if !touches {
        warnings.push(format!(
            "the {} symbol at {} touches nothing: no wire, pin, label or sheet pin is there, so \
             it names no net until something is wired to it",
            request.power_net,
            pins_at(planned)
        ));
    }
    if let Some(target) = placing.target.as_ref().filter(|target| target.hidden) {
        warnings.push(format!(
            "{} is hidden: the {} symbol is on it, but the sheet does not show the pin",
            target.name, request.power_net
        ));
    }
    if !unlisted.is_empty() {
        warnings.push(unlisted_reason(unlisted));
    }
    warnings
}
