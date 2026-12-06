//! `mirror_schematic_component`: set the `(mirror …)` of a placed symbol, all
//! units or one, refusing a mirror that would change what any pin on the sheet
//! connects to (#37, `docs/plans/issue-37-mirror-symbol.md`).
//!
//! Mirroring moves pins and never moves wires. The guard here compares the
//! sheet's connectivity before and after the candidate write rather than pin
//! geometry, so an unwired symbol, or one whose pins land back where they
//! were, mirrors freely, while a pin pulled off its wire, onto another net, or
//! away from a wire end it leaves dangling is refused unless the caller opts
//! in with `allow_connectivity_change`.

use super::sch_components::{
    component_target_from_source, copy_component_observation, mirror_arg,
    read_back_committed_component, verified_component_readback, ComponentTarget, MIRROR_AXES,
};
use super::sch_connectivity::{
    analysis_net_graph, analysis_net_labels, schematic_point, ConnectivityIndex,
};
use super::sch_wiring::{
    carry_no_connects, observed_no_connect_moves, reconcile_junctions_for_placement,
};
use super::{get_path, invalid_arg, opt_u32, require_str, ToolContext, ToolDef};
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tool;
use konnect_schematic_editor as cse;
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{
    extract_buses, extract_symbol_instances, extract_wires, find_lib_symbol, pin_endpoint,
    write_schematic_if_unchanged,
};
use konnect_sexp::{parse_sexp, writer::read_consistent};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

const OPERATION: &str = "mirror_schematic_component";

pub(super) fn tool() -> ToolDef {
    tool!(
        "mirror_schematic_component",
        "Set the mirror of an already-placed symbol, every unit or one, without \
         deleting and re-placing it. 'mirror' is the absolute saved state in \
         eeschema's vocabulary: 'x' writes (mirror x) and negates screen-Y, 'y' \
         writes (mirror y) and negates screen-X, 'none' removes it; rotation and \
         position are kept, and the mirror applies after the rotation. Field text \
         reflects with the body. The same call twice is a no-op \
         (already_mirrored: true, nothing written). Wires are NOT moved: when the \
         mirror would change what any pin on the sheet connects to (a pin leaving \
         its wire or label, landing on another net or wire, nets swapping between \
         pins, or a wire end left dangling) the call is refused with plan_blocked, \
         one reason per change, and nothing is written, unless \
         allow_connectivity_change is true, which writes and lists the same \
         changes in connectivity_changes. A sheet whose library pin geometry \
         cannot be resolved is refused either way. No-connect flags travel with \
         their pins and junction dots are re-judged, as for \
         rotate_schematic_component.",
        json!({
            "type": "object",
            "properties": {
                "schematic": { "type": "string" },
                "reference": { "type": "string" },
                "mirror": {
                    "type": "string",
                    "enum": MIRROR_AXES,
                    "description": "Absolute mirror state: 'x' (mirror x), 'y' (mirror y) or 'none'."
                },
                "unit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Mirror only this placed unit of a multi-unit symbol. Omit to set every placed unit."
                },
                "allow_connectivity_change": {
                    "type": "boolean",
                    "default": false,
                    "description": "Write even when the mirror changes pin connectivity, and report each change in connectivity_changes. Default false: refuse."
                }
            },
            "required": ["schematic", "reference", "mirror"]
        }),
        |args, ctx| async move { handle_mirror_schematic_component(args, ctx).await }
    )
}

/// A parsed, validated mirror call.
#[derive(Debug, Clone)]
pub(super) struct MirrorRequest {
    pub(super) reference: String,
    /// `None` is unmirrored, as [`cse::Symbol::set_mirror`] takes it.
    pub(super) mirror: Option<&'static str>,
    pub(super) unit: Option<u32>,
    pub(super) allow_connectivity_change: bool,
}

impl MirrorRequest {
    fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let reference = require_str(args, "reference")?.to_owned();
        if args.get("mirror").is_none_or(Value::is_null) {
            return Err(invalid_arg(
                "mirror",
                "required: one of \"x\", \"y\" or \"none\"",
            ));
        }
        let mirror = mirror_arg(args, "mirror")?.map(|axis| if axis == "x" { "x" } else { "y" });
        let unit = match opt_u32(args, "unit")? {
            Some(0) => {
                return Err(invalid_arg(
                    "unit",
                    "expected a positive integer unit number",
                ))
            }
            unit => unit,
        };
        let allow_connectivity_change = match args.get("allow_connectivity_change") {
            None | Some(Value::Null) => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid_arg("allow_connectivity_change", "must be a boolean"))?,
        };
        Ok(Self {
            reference,
            mirror,
            unit,
            allow_connectivity_change,
        })
    }

    fn mirror_name(&self) -> &'static str {
        self.mirror.unwrap_or("none")
    }
}

async fn handle_mirror_schematic_component(
    args: &Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let request = match MirrorRequest::parse(args) {
        Ok(request) => request,
        Err(error) => return Ok(error),
    };
    let before_source = read_consistent(&sch_path)?;
    mirror_component(&sch_path, &before_source, &request)
}

/// Whether two mirror tokens reflect about the same axes. Counted, not
/// compared as text: `(mirror none)` is no reflection, `xy` is both.
fn same_axes(saved: Option<&str>, wanted: Option<&str>) -> bool {
    let axes = |token: Option<&str>| {
        let token = token.unwrap_or_default();
        (token.contains('x'), token.contains('y'))
    };
    axes(saved) == axes(wanted)
}

/// Plan, guard, write and read back one mirror against `before_source`, the
/// bytes the caller read. The write is refused as a conflict when the file no
/// longer holds exactly those bytes.
pub(super) fn mirror_component(
    path: &Path,
    before_source: &str,
    request: &MirrorRequest,
) -> anyhow::Result<CallToolResult> {
    let mut sch = cse::Schematic::from_source(path, before_source.to_owned())?;
    let mut target = match component_target_from_source(path, before_source, &request.reference) {
        Ok(target) => target,
        Err(error) => return Ok(error.into_result()),
    };
    if let Some(wanted) = request.unit {
        if !target.units.iter().any(|unit| unit.unit == wanted) {
            let placed: Vec<u32> = target.units.iter().map(|unit| unit.unit).collect();
            return Ok(invalid_arg(
                "unit",
                &format!(
                    "{} has no placed unit {wanted}; placed units: {placed:?}",
                    request.reference
                ),
            ));
        }
    }
    let changed: Vec<(String, u32)> = target
        .units
        .iter()
        .filter(|unit| request.unit.is_none_or(|wanted| unit.unit == wanted))
        .filter(|unit| !same_axes(unit.mirror.as_deref(), request.mirror))
        .map(|unit| (unit.uuid.clone(), unit.unit))
        .collect();
    if changed.is_empty() {
        return Ok(unchanged_response(path, &sch, &target, request));
    }

    let changed_uuids: BTreeSet<&str> = changed.iter().map(|(uuid, _)| uuid.as_str()).collect();
    for unit in &mut target.units {
        if changed_uuids.contains(unit.uuid.as_str()) {
            unit.mirror = request.mirror.map(str::to_owned);
        }
    }
    let mut planned_fields = BTreeMap::new();
    for symbol in sch
        .symbols
        .iter_mut()
        .filter(|symbol| changed_uuids.contains(symbol.uuid.as_str()))
    {
        symbol.set_mirror(request.mirror);
        planned_fields.insert(symbol.uuid.clone(), field_positions(symbol));
    }
    // A mirror relocates pin endpoints as a turn does, so the no-connect
    // markers on those pins travel in this same write (#626).
    let carried = match carry_no_connects(path, before_source, &mut sch) {
        Ok(carried) => carried,
        Err(error) => return Ok(error),
    };
    let candidate = sch.to_source();
    if let Err(error) = super::sch_values::check_pins_within_limit(&candidate, &request.reference) {
        return Ok(error);
    }
    let (candidate, added, pruned) = reconcile_junctions_for_placement(before_source, candidate);

    let changes = match guard(before_source, &candidate) {
        Ok(changes) => changes,
        Err(reasons) => return Ok(plan_blocked(reasons)),
    };
    if !changes.is_empty() && !request.allow_connectivity_change {
        return Ok(plan_blocked(
            changes.iter().map(ConnectivityChange::reason).collect(),
        ));
    }

    write_schematic_if_unchanged(path, before_source, &candidate)?;
    let moved_markers = match observed_no_connect_moves(path, OPERATION, &carried) {
        Ok(moved) => moved,
        Err(error) => return Ok(error),
    };
    let observed = match read_back_committed_component(path, OPERATION, &target) {
        Ok(observed) => observed,
        Err(error) => return Ok(error),
    };
    if let Err(reason) = fields_landed(&observed, &planned_fields) {
        return Ok(super::saved_file_uncertain(path, OPERATION, reason));
    }
    let mut changed_units: Vec<u32> = changed.iter().map(|(_, unit)| *unit).collect();
    changed_units.sort_unstable();
    let mut result = json!({
        "mirrored": observed["reference"],
        "mirror": request.mirror_name(),
        "already_mirrored": false,
        "changed_units": changed_units,
        "placements": observed["units"],
        "junctions_added_count": added,
        "junctions_pruned_count": pruned,
        "no_connects_moved_count": moved_markers.len(),
        "no_connects_moved": moved_markers,
        "connectivity_changes": changes.iter().map(ConnectivityChange::to_json).collect::<Vec<_>>()
    });
    copy_component_observation(&mut result, &observed);
    Ok(CallToolResult::json(&result))
}

/// Every unit already carries the requested mirror: report the saved state
/// read from the same bytes, write nothing.
fn unchanged_response(
    path: &Path,
    sch: &cse::Schematic,
    target: &ComponentTarget,
    request: &MirrorRequest,
) -> CallToolResult {
    let observed = match verified_component_readback(path, sch, target) {
        Ok(observed) => observed,
        Err(error) => return error,
    };
    let mut result = json!({
        "mirrored": observed["reference"],
        "mirror": request.mirror_name(),
        "already_mirrored": true,
        "changed_units": [],
        "placements": observed["units"],
        "junctions_added_count": 0,
        "junctions_pruned_count": 0,
        "no_connects_moved_count": 0,
        "no_connects_moved": [],
        "connectivity_changes": []
    });
    copy_component_observation(&mut result, &observed);
    CallToolResult::json(&result)
}

fn plan_blocked(reasons: Vec<String>) -> CallToolResult {
    let message = format!(
        "{OPERATION} wrote nothing: {}. Move or delete the affected wires and labels first, \
         or pass allow_connectivity_change: true to mirror anyway and reconnect afterwards.",
        reasons.join("; ")
    );
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_owned(),
            reasons,
        },
        message,
    )
}

/// Each field's planned `(at x y)`, rounded as the readback reports it.
fn field_positions(symbol: &cse::Symbol) -> BTreeMap<String, (f64, f64)> {
    symbol
        .properties
        .iter()
        .filter_map(|property| {
            property
                .sub_nodes
                .iter()
                .filter(|node| node.tag() == Some("at"))
                .find_map(cse::At::from_sexp)
                .map(|at| (property.name.clone(), (round6(at.x), round6(at.y))))
        })
        .collect()
}

/// The reflected field text is in the file where the plan put it.
pub(super) fn fields_landed(
    observed: &Value,
    planned: &BTreeMap<String, BTreeMap<String, (f64, f64)>>,
) -> Result<(), String> {
    for (uuid, fields) in planned {
        let unit = observed["units"]
            .as_array()
            .and_then(|units| units.iter().find(|unit| unit["uuid"] == uuid.as_str()))
            .ok_or_else(|| format!("unit {uuid} is missing from the readback"))?;
        for (name, &(x, y)) in fields {
            let seen = &unit["field_placements"][name];
            let landed = seen["x"].as_f64().is_some_and(|v| (v - x).abs() < 1e-6)
                && seen["y"].as_f64().is_some_and(|v| (v - y).abs() < 1e-6);
            if !landed {
                return Err(format!(
                    "field '{name}' of unit {uuid} is not at the reflected position ({x}, {y})"
                ));
            }
        }
    }
    Ok(())
}

/// Connectivity changes between two sheet states, or the reasons the guard
/// cannot answer.
fn guard(before: &str, after: &str) -> Result<Vec<ConnectivityChange>, Vec<String>> {
    let before = ConnectivitySnapshot::of(before)?;
    let after = ConnectivitySnapshot::of(after)?;
    Ok(connectivity_changes(&before, &after))
}

// ─── The connectivity snapshot ────────────────────────────────────────────────

/// One placed pin, stable across a mirror: occurrence counts repeats of a pin
/// number within one unit in library order, never by position. The placement
/// UUID keeps two symbols that share a reference (`#PWR?`, `R?`, a duplicate)
/// apart.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PinKey {
    reference: String,
    unit: u32,
    placement: String,
    number: String,
    occurrence: usize,
}

impl std::fmt::Display for PinKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} unit {} pin {}",
            self.reference, self.unit, self.number
        )?;
        if self.occurrence > 0 {
            write!(f, " #{}", self.occurrence + 1)?;
        }
        Ok(())
    }
}

/// What one pin connects to.
#[derive(Debug, Clone)]
pub(super) struct PinState {
    at: (f64, f64),
    /// Other pins on the same net.
    peers: BTreeSet<PinKey>,
    /// Every name the net carries.
    nets: BTreeSet<String>,
    /// Anything electrical sits on the pin point.
    attached: bool,
}

impl PinState {
    fn connects_like(&self, other: &Self) -> bool {
        self.peers == other.peers && self.nets == other.nets && self.attached == other.attached
    }
}

/// A dangling wire end's position and the wire it belongs to.
type DanglingEnd = ((f64, f64), Option<String>);

/// Every pin's connections on one sheet state, plus its dangling wire ends.
pub(super) struct ConnectivitySnapshot {
    pins: BTreeMap<PinKey, PinState>,
    /// Dangling wire ends, keyed by KiCad's internal point, with the wire.
    dangling: BTreeMap<(i64, i64), DanglingEnd>,
}

impl ConnectivitySnapshot {
    /// Build from saved sheet text. `Err` carries the reasons the sheet
    /// cannot answer: unparseable, or a placed symbol whose library pin
    /// geometry does not resolve (that is unknown, never "no pins").
    pub(super) fn of(source: &str) -> Result<Self, Vec<String>> {
        let tree = parse_sexp(source)
            .map_err(|error| vec![format!("the sheet cannot be parsed: {error}")])?;
        let lib_syms = tree
            .find("lib_symbols")
            .map(|node| node.find_all("symbol"))
            .unwrap_or_default();
        let instances = extract_symbol_instances(&tree);
        let unresolved: Vec<String> = instances
            .iter()
            .filter(|instance| find_lib_symbol(&lib_syms, instance).is_none())
            .map(|instance| {
                format!(
                    "{}: {} ({})",
                    super::UNRESOLVED_PIN_GEOMETRY,
                    instance.reference,
                    instance.lib_id
                )
            })
            .collect();
        if !unresolved.is_empty() {
            return Err(unresolved);
        }
        let grouped = super::analysis_placed_pins_by_reference(&tree);
        if grouped.len() != instances.len() {
            return Err(vec![super::UNRESOLVED_PIN_GEOMETRY.to_owned()]);
        }

        let wires = extract_wires(&tree);
        let buses = extract_buses(&tree);
        let labels = analysis_net_labels(&tree);
        let index = ConnectivityIndex::for_electrical_analysis(&tree, &wires, &buses, &labels);
        let mut graph = analysis_net_graph(&tree, &wires, &labels);

        let mut placed = Vec::new();
        for (instance, pins) in grouped {
            let mut seen: HashMap<String, usize> = HashMap::new();
            for (pin, transform) in pins {
                let occurrence = seen.entry(pin.number.clone()).or_default();
                let key = PinKey {
                    reference: instance.reference.clone(),
                    unit: instance.unit,
                    placement: instance.uuid.clone().unwrap_or_default(),
                    number: pin.number.clone(),
                    occurrence: *occurrence,
                };
                *occurrence += 1;
                let at = pin_endpoint(&pin, transform);
                placed.push((key, at, graph.root_at(at.0, at.1)));
            }
        }
        let mut by_root: HashMap<_, BTreeSet<PinKey>> = HashMap::new();
        let mut identities = BTreeSet::new();
        for (key, _, root) in &placed {
            by_root.entry(*root).or_default().insert(key.clone());
            if !identities.insert(key) {
                return Err(vec![format!(
                    "two placed pins share one identity ({key}, placement uuid {:?}); \
                     give every placed symbol a unique uuid",
                    key.placement
                )]);
            }
        }
        let pins = placed
            .into_iter()
            .map(|(key, (x, y), root)| {
                let mut peers = by_root[&root].clone();
                peers.remove(&key);
                let attached = index.has_wire_end(x, y)
                    || index.on_wire(x, y)
                    || index.on_bus(x, y)
                    || index.has_bus_entry_wire_end(x, y)
                    || index.has_label(x, y)
                    || index.has_junction(x, y)
                    || index.has_sheet_pin(x, y)
                    || index.pins_at(x, y) > 1
                    || index.has_no_connect(x, y);
                let state = PinState {
                    at: (x, y),
                    peers,
                    nets: graph.aliases_of_root(root),
                    attached,
                };
                (key, state)
            })
            .collect();
        let dangling = index
            .floating_wire_ends()
            .into_iter()
            .map(|(x, y, uuid)| (schematic_point(x, y), ((x, y), uuid.map(str::to_owned))))
            .collect();
        Ok(Self { pins, dangling })
    }
}

/// One way a mirror changes the sheet's connectivity.
#[derive(Debug, Clone)]
pub(super) enum ConnectivityChange {
    Pin {
        key: PinKey,
        before: Option<PinState>,
        after: Option<PinState>,
    },
    DanglingWireEnd {
        at: (f64, f64),
        wire: Option<String>,
    },
}

fn point_json(state: Option<&PinState>) -> Value {
    state.map_or(
        Value::Null,
        |state| json!({ "x": round6(state.at.0), "y": round6(state.at.1) }),
    )
}

fn names<T: ToString>(items: impl IntoIterator<Item = T>) -> Vec<String> {
    items.into_iter().map(|item| item.to_string()).collect()
}

/// Pins that joined and left this pin's net: the difference, not both full
/// sets, so a pin moving off a large net is reported in one line.
fn peer_diff(before: &Option<PinState>, after: &Option<PinState>) -> (Vec<String>, Vec<String>) {
    let empty = BTreeSet::new();
    let old = before.as_ref().map_or(&empty, |state| &state.peers);
    let new = after.as_ref().map_or(&empty, |state| &state.peers);
    (names(new.difference(old)), names(old.difference(new)))
}

impl ConnectivityChange {
    fn to_json(&self) -> Value {
        match self {
            Self::Pin { key, before, after } => {
                let nets = |state: &Option<PinState>| {
                    state.as_ref().map(|s| names(&s.nets)).unwrap_or_default()
                };
                let (added, removed) = peer_diff(before, after);
                let attached = |state: &Option<PinState>| state.as_ref().map(|s| s.attached);
                json!({
                    "kind": "pin",
                    "reference": key.reference,
                    "unit": key.unit,
                    "pin": key.number,
                    "from": point_json(before.as_ref()),
                    "to": point_json(after.as_ref()),
                    "nets_before": nets(before),
                    "nets_after": nets(after),
                    "connected_pins_added": added,
                    "connected_pins_removed": removed,
                    "attached_before": attached(before),
                    "attached_after": attached(after)
                })
            }
            Self::DanglingWireEnd { at, wire } => json!({
                "kind": "dangling_wire_end",
                "x": round6(at.0),
                "y": round6(at.1),
                "wire_uuid": wire
            }),
        }
    }

    fn reason(&self) -> String {
        match self {
            Self::Pin { key, before, after } => {
                let describe = |state: &Option<PinState>| match state {
                    Some(state) => format!(
                        "at ({}, {}) nets {:?}, {}",
                        round6(state.at.0),
                        round6(state.at.1),
                        names(&state.nets),
                        if state.attached {
                            "attached"
                        } else {
                            "unattached"
                        }
                    ),
                    None => "absent".to_owned(),
                };
                let (added, removed) = peer_diff(before, after);
                format!(
                    "{key}: {} -> {}; connected pins added {added:?}, removed {removed:?}",
                    describe(before),
                    describe(after)
                )
            }
            Self::DanglingWireEnd { at, wire } => format!(
                "wire {} end at ({}, {}) would be left dangling",
                wire.as_deref().unwrap_or("(no uuid)"),
                round6(at.0),
                round6(at.1)
            ),
        }
    }
}

/// Every pin whose connections differ, then every newly dangling wire end.
pub(super) fn connectivity_changes(
    before: &ConnectivitySnapshot,
    after: &ConnectivitySnapshot,
) -> Vec<ConnectivityChange> {
    let keys: BTreeSet<&PinKey> = before.pins.keys().chain(after.pins.keys()).collect();
    let mut changes: Vec<ConnectivityChange> = keys
        .into_iter()
        .filter_map(|key| {
            let (old, new) = (before.pins.get(key), after.pins.get(key));
            let same = matches!((old, new), (Some(old), Some(new)) if old.connects_like(new));
            (!same).then(|| ConnectivityChange::Pin {
                key: key.clone(),
                before: old.cloned(),
                after: new.cloned(),
            })
        })
        .collect();
    changes.extend(
        after
            .dangling
            .iter()
            .filter(|(point, _)| !before.dangling.contains_key(point))
            .map(|(_, (at, wire))| ConnectivityChange::DanglingWireEnd {
                at: *at,
                wire: wire.clone(),
            }),
    );
    changes
}
