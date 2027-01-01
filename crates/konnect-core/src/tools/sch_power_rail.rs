//! `batch_add_power_symbol`: put many pins on one rail in one write, with one
//! power symbol per point or per net that existing wiring already joins (#37
//! slice B1, `docs/plans/issue-37-power-symbols.md`).

use super::anchor::{already_on_rail, only_pin, PinTarget, PlacedParts, Placing};
use super::guard::{
    join_guard, plan_blocked, refuse_joins, unlisted_reason, Guard, Join, NewSymbol,
};
use super::{
    pin_outside_range, placed_power_symbols, points_json, rail_name, read_back, PlacedPin,
    PowerSymbolPlan, Stage,
};
use crate::mcp::protocol::CallToolResult;
use crate::outcome::{self, BatchOutcome, ItemFailure};
use crate::tool;
use crate::tools::sch_components::ComponentTargetUnit;
use crate::tools::sch_connectivity::{schematic_point, NetRoot};
use crate::tools::sch_hier_labels::Failures;
use crate::tools::sch_hier_labels_args::{required_text, ItemError, Refusal};
use crate::tools::sch_label_rename_guard::{splits_between, SheetNets};
use crate::tools::sch_route_safety::allow_join;
use crate::tools::{
    get_path, invalid_arg, mutation_outcome_uncertain, needs_junction, ToolContext, ToolDef,
};
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{
    extract_junctions, extract_wires, has_schematic_extension, write_schematic_if_unchanged,
};
use konnect_sexp::writer::read_consistent;
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const OPERATION: &str = "batch_add_power_symbol";
const SAVE_FIRST: &str = "a position on the sheet has more decimals than KiCad keeps, and \
                          rounding it moves it; save the sheet in KiCad first";
const ITEM_KEYS: [&str; 2] = ["reference", "pin_number"];

pub(in crate::tools) fn tool() -> ToolDef {
    tool!(
        "batch_add_power_symbol",
        "Put many pins on one power rail in a single write. Each pin gets its own power symbol \
         on its endpoint, unsnapped and turned away from the part, as add_power_symbol places it \
         on a pin; pins stacked on one point, and pins that existing wiring already joins, share \
         one symbol, which goes on the middle pin of the row. No wire is drawn. All-or-nothing, \
         unlike the per-item batch tools: any refused pin refuses the call, every refused pin is \
         listed in outcome.failures with its own kind, and nothing is written. A pin whose net \
         already has a symbol of this rail is skipped and listed in already_connected, so \
         repeating the call is a no-op. Refused: a missing pin, an ambiguous reference, one pin \
         named twice, and stacked pins that face different ways. A symbol that joins nets is \
         refused with would_join_nets unless allow_join is true, then listed in joins: a net \
         that already carries another name (a label, another power symbol, a hidden power pin, \
         or a sheet pin of another name), and a junction that reaches a net no listed pin is on. \
         A placement whose symbol definition does not resolve hides its pins from this check, so \
         the call is then refused with plan_blocked unless allow_join is true. The check reads \
         this sheet only. power_net must name a power:<name> library symbol marked (power) with \
         exactly one pin.",
        json!({
            "type": "object",
            "properties": {
                "schematic": { "type": "string", "description": "Path to the .kicad_sch sheet" },
                "power_net": { "type": "string", "description": "Net name (e.g. 'VCC', 'GND'); the library symbol is power:<power_net>" },
                "pins": {
                    "type": "array",
                    "minItems": 1,
                    "description": "The pins to put on the rail",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "reference": { "type": "string", "description": "The part's reference or placement uuid" },
                            "pin_number": { "type": "string" }
                        },
                        "required": ITEM_KEYS
                    }
                },
                "allow_join": { "type": "boolean", "default": false,
                    "description": "Place symbols that join nets, and list each join in joins. Default false: refuse." }
            },
            "required": ["schematic", "power_net", "pins"]
        }),
        |args, ctx| async move { handle_batch_add_power_symbol(args, ctx).await }
    )
    .with_kicad_config()
}

async fn handle_batch_add_power_symbol(
    args: &Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let path = get_path(args, "schematic")?;
    if !has_schematic_extension(&path) {
        return Ok(invalid_arg("schematic", "must be a .kicad_sch file"));
    }
    let request = match RailRequest::parse(args) {
        Ok(request) => request,
        Err(refusal) => return Ok(refusal.into_result(&path)),
    };
    let before = read_consistent(&path)?;
    add_rail(&path, &before, &request)
}

// ─── The request ──────────────────────────────────────────────────────────────

struct RailPin {
    index: usize,
    reference: String,
    pin_number: String,
}

impl RailPin {
    fn parse(index: usize, value: &Value) -> Result<Self, ItemError> {
        let at = format!("pins[{index}]");
        let Value::Object(item) = value else {
            return Err((at, "must be an object".to_owned()));
        };
        if let Some(key) = item.keys().find(|key| !ITEM_KEYS.contains(&key.as_str())) {
            return Err((
                format!("{at}.{key}"),
                format!("unknown key '{key}'; accepted: {}", ITEM_KEYS.join(", ")),
            ));
        }
        let text = |key: &str| required_text(item.get(key), &format!("{at}.{key}"));
        Ok(Self {
            index,
            reference: text("reference")?,
            pin_number: text("pin_number")?,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "reference": self.reference,
            "pin_number": self.pin_number,
        })
    }
}

pub(crate) struct RailRequest {
    power_net: String,
    pins: Vec<RailPin>,
    allow_join: bool,
}

impl RailRequest {
    pub(crate) fn parse(args: &Value) -> Result<Self, Refusal> {
        let power_net = rail_name(args)?;
        let allow_join = allow_join(args)?;
        let items = match args.get("pins") {
            Some(Value::Array(items)) if !items.is_empty() => items,
            _ => {
                return Err(invalid_arg(
                    "pins",
                    "required: a non-empty array of {reference, pin_number} items",
                )
                .into())
            }
        };
        let mut pins = Vec::new();
        let mut errors = Vec::new();
        for (index, item) in items.iter().enumerate() {
            match RailPin::parse(index, item) {
                Ok(pin) => pins.push(pin),
                Err(error) => errors.push((index, error)),
            }
        }
        match Refusal::malformed(&errors, items.len()) {
            Some(refusal) => Err(refusal),
            None => Ok(Self {
                power_net,
                pins,
                allow_join,
            }),
        }
    }
}

// ─── Planning ─────────────────────────────────────────────────────────────────

/// A requested pin as the sheet places it.
struct Target<'a> {
    pin: &'a RailPin,
    placed: PinTarget,
}

/// The requested pins that end on one point. KiCad connects stacked pins, so
/// one symbol serves them.
struct RailPoint<'a> {
    targets: Vec<Target<'a>>,
}

impl RailPoint<'_> {
    fn at(&self) -> (f64, f64) {
        self.targets[0].placed.at
    }

    fn outward(&self) -> f64 {
        self.targets[0].placed.body
    }
}

fn resolve<'a>(pins: &'a [RailPin], tree: &SexpNode, failures: &mut Failures) -> Vec<Target<'a>> {
    let parts = PlacedParts::of(tree);
    let mut targets = Vec::new();
    for pin in pins {
        match PinTarget::resolve(&parts, &pin.reference, &pin.pin_number, None) {
            Ok(placed) => targets.push(Target { pin, placed }),
            Err(refusal) => {
                // The single tool blames the argument; in a batch the item
                // names something the sheet does not hold.
                let failure = ItemFailure::from_result(pin.index, &refusal);
                let kind = match failure.kind.as_str() {
                    "invalid_argument" => outcome::NOT_FOUND,
                    kind => kind,
                };
                failures.add(pin.index, kind, failure.message);
            }
        }
    }
    targets
}

/// Fold targets that end on one point in KiCad's internal units. Pins closer
/// than any tolerance but not on one unit are not connected in KiCad.
fn fold_stacked<'a>(targets: Vec<Target<'a>>, failures: &mut Failures) -> Vec<RailPoint<'a>> {
    let mut points: Vec<RailPoint> = Vec::new();
    for target in targets {
        let (x, y) = target.placed.at;
        match points.iter_mut().find(|point| {
            let (px, py) = point.at();
            schematic_point(px, py) == schematic_point(x, y)
        }) {
            Some(point) => point.targets.push(target),
            None => points.push(RailPoint {
                targets: vec![target],
            }),
        }
    }
    for point in &points {
        check_stack(point, failures);
    }
    points
}

/// One pin named twice, and stacked pins that face different ways.
fn check_stack(point: &RailPoint, failures: &mut Failures) {
    let mut named: BTreeMap<_, Vec<&Target>> = BTreeMap::new();
    for target in &point.targets {
        named
            .entry((&target.placed.placement, &target.pin.pin_number))
            .or_default()
            .push(target);
    }
    for targets in named.values().filter(|targets| targets.len() > 1) {
        let (first, second) = (targets[0].pin.index, targets[1].pin.index);
        for target in targets {
            let index = target.pin.index;
            let other = if index == first { second } else { first };
            let name = &target.placed.name;
            failures.add(
                index,
                "plan_blocked",
                format!("names {name}, which pins[{other}] names too"),
            );
        }
    }
    let outward = point.outward();
    if point.targets.iter().any(|t| t.placed.body != outward) {
        let (x, y) = point.at();
        for target in &point.targets {
            failures.add(
                target.pin.index,
                "plan_blocked",
                format!(
                    "the pins stacked at ({}, {}) face different ways, so one symbol has no \
                     direction; place it with add_power_symbol and a direction",
                    round6(x),
                    round6(y)
                ),
            );
        }
    }
}

fn names(point: &RailPoint) -> String {
    let names: Vec<&str> = point
        .targets
        .iter()
        .map(|target| target.placed.name.as_str())
        .collect();
    names.join(", ")
}

fn indexes<'a>(points: &'a [RailPoint]) -> impl Iterator<Item = usize> + 'a {
    points
        .iter()
        .flat_map(|point| &point.targets)
        .map(|target| target.pin.index)
}

/// What puts a pin on a rail: a symbol with the rail's name and scope, on a
/// pin of this electrical type.
struct Rail<'a> {
    name: &'a str,
    global: bool,
    kind: &'a str,
}

/// A requested pin that is already on the rail.
struct Connected<'a> {
    target: Target<'a>,
    reference: String,
    uuid: Option<String>,
}

impl Connected<'_> {
    fn to_json(&self) -> Value {
        let mut entry = self.target.pin.to_json();
        entry["existing_reference"] = json!(self.reference);
        entry["existing_uuid"] = json!(self.uuid);
        entry
    }
}

/// The requested points by what they need.
struct Sorted<'a> {
    /// The before group of every requested point.
    requested: BTreeSet<NetRoot>,
    /// Pins already on the rail, with the symbol that puts them there.
    connected: Vec<Connected<'a>>,
    /// Points to connect, one list per net that existing wiring joins.
    open: Vec<(NetRoot, Vec<RailPoint<'a>>)>,
}

/// Sort the points that passed the plan checks. Refused ones still count as
/// requested, so a call refused for them does not also blame a neighbour for
/// joining them.
fn sort_points<'a>(
    points: Vec<RailPoint<'a>>,
    tree: &SexpNode,
    nets: &mut SheetNets,
    rail: &Rail,
    failures: &Failures,
) -> Sorted<'a> {
    let placed = placed_power_symbols(tree);
    let mut sorted = Sorted {
        requested: BTreeSet::new(),
        connected: Vec::new(),
        open: Vec::new(),
    };
    for point in points {
        let (x, y) = point.at();
        let root = nets.root_at(x, y);
        sorted.requested.insert(root);
        if indexes(std::slice::from_ref(&point)).any(|index| failures.contains(index)) {
            continue;
        }
        if let Some(existing) =
            already_on_rail(nets, &placed, rail.name, rail.global, rail.kind, root)
        {
            sorted
                .connected
                .extend(point.targets.into_iter().map(|target| Connected {
                    target,
                    reference: existing.instance.reference.clone(),
                    uuid: existing.instance.uuid.clone(),
                }));
            continue;
        }
        match sorted.open.iter_mut().find(|(open, _)| *open == root) {
            Some((_, points)) => points.push(point),
            None => sorted.open.push((root, vec![point])),
        }
    }
    sorted
        .connected
        .sort_by_key(|connected| connected.target.pin.index);
    sorted
}

/// The point of the middle pin across the row the first one faces out of,
/// the first of two middles.
fn middle<'b, 'a>(points: &'b [RailPoint<'a>]) -> &'b RailPoint<'a> {
    let upright = matches!(points[0].outward() as i64, 90 | 270);
    let across = |point: &RailPoint| {
        let (x, y) = point.at();
        if upright {
            (x, y)
        } else {
            (y, x)
        }
    };
    let mut row: Vec<&RailPoint> = points.iter().collect();
    row.sort_by(|a, b| {
        let (a, b) = (across(a), across(b));
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    });
    row[(row.len() - 1) / 2]
}

/// One new symbol and the points it connects.
struct Single<'a> {
    points: Vec<RailPoint<'a>>,
    symbol: PowerSymbolPlan,
    placement: ComponentTargetUnit,
    pins: Vec<PlacedPin>,
    junctions: Vec<(f64, f64)>,
}

impl Single<'_> {
    fn to_json(&self, observed: &Value) -> Value {
        let pins: Vec<Value> = self
            .points
            .iter()
            .flat_map(|point| &point.targets)
            .map(|target| target.pin.to_json())
            .collect();
        json!({
            "pins": pins,
            "kind": "single",
            "reference": observed["reference"],
            "uuid": observed["uuid"],
            "x": observed["x"],
            "y": observed["y"],
            "rotation": observed["rotation"],
            "wires": [],
            "junctions": points_json(&self.junctions),
            "not_joined_reason": null,
        })
    }
}

/// Add one symbol per open net to `stage`, with the junction a pin that ends
/// mid-wire needs.
fn lay_out<'a>(
    open: Vec<(NetRoot, Vec<RailPoint<'a>>)>,
    stage: &mut Stage,
    power_net: &str,
    failures: &mut Failures,
) -> anyhow::Result<Vec<Single<'a>>> {
    let mut singles = Vec::new();
    for (_, points) in open {
        let target = middle(&points).targets[0].placed.clone();
        let placing = only_pin(&stage.lib_id, &stage.pins)
            .and_then(|pin| Placing::on_pin(&stage.lib_id, pin, target));
        match placing {
            Ok(placing) => {
                let (symbol, placement) = stage.place(power_net, &placing);
                singles.push(Single {
                    points,
                    symbol,
                    placement,
                    pins: Vec::new(),
                    junctions: Vec::new(),
                });
            }
            Err(refusal) => blame(&points, &refusal, failures),
        }
    }
    let placed_tree = parse_sexp(&stage.sch.to_source())?;
    let mut placed = placed_power_symbols(&placed_tree);
    let wires = extract_wires(&placed_tree);
    let mut junctions = extract_junctions(&placed_tree);
    for single in &mut singles {
        let position = placed
            .iter()
            .position(|symbol| symbol.instance.uuid.as_deref() == Some(&single.symbol.uuid))
            .ok_or_else(|| anyhow::anyhow!("{} is not on the sheet", single.symbol.reference))?;
        single.pins = placed.swap_remove(position).pins;
        if let Some(refusal) = pin_outside_range(&stage.lib_id, &single.pins) {
            blame(&single.points, &refusal, failures);
        }
        for pin in &single.pins {
            if needs_junction(pin.at, &wires, &junctions) {
                junctions.push(pin.at);
                single.junctions.push(pin.at);
                stage.sch.add_junction(pin.at.0, pin.at.1);
            }
        }
    }
    Ok(singles)
}

fn blame(points: &[RailPoint], refusal: &CallToolResult, failures: &mut Failures) {
    for index in indexes(points) {
        let failure = ItemFailure::from_result(index, refusal);
        failures.add(index, &failure.kind, failure.message);
    }
}

/// Refuse a requested pin that the rewritten file would leave off the rail.
/// The model writer rounds every position to six decimals, and KiCad loads
/// some of the rounded values one internal unit away, which takes a pin off
/// its symbol or a wire off a pin.
fn check_on_rail<'a>(
    targets: impl Iterator<Item = &'a Target<'a>>,
    candidate: &SexpNode,
    after: &mut SheetNets,
    rail: &Rail,
    failures: &mut Failures,
) {
    let parts = PlacedParts::of(candidate);
    let placed = placed_power_symbols(candidate);
    for Target { pin, placed: named } in targets {
        let connected = PinTarget::resolve(&parts, &pin.reference, &pin.pin_number, None)
            .is_ok_and(|now| {
                let root = after.root_at(now.at.0, now.at.1);
                already_on_rail(after, &placed, rail.name, rail.global, rail.kind, root).is_some()
            });
        if !connected {
            failures.add(
                pin.index,
                "plan_blocked",
                format!(
                    "writing the file would leave {} off {}; {SAVE_FIRST}",
                    named.name, rail.name
                ),
            );
        }
    }
}

// ─── Plan, guard, write, read back ────────────────────────────────────────────

/// Plan, guard, write and read back the call against `before`, the bytes the
/// caller read. The write is refused as a conflict when the file no longer
/// holds exactly those bytes.
pub(crate) fn add_rail(
    path: &Path,
    before: &str,
    request: &RailRequest,
) -> anyhow::Result<CallToolResult> {
    let requested = request.pins.len();
    let refuse = |refusal: CallToolResult, failures: Failures| {
        outcome::refuse_batch(&refusal, failures.into_items(), requested, path)
    };
    let mut failures = Failures::default();
    let tree = parse_sexp(before)?;
    if !matches!(tree.get(0), Some(SexpNode::Atom(root)) if root == "kicad_sch") {
        let refusal = invalid_arg("schematic", "the file is not a kicad_sch document");
        return Ok(refuse(refusal, failures));
    }
    let points = fold_stacked(resolve(&request.pins, &tree, &mut failures), &mut failures);
    let mut stage = match Stage::load(path, before, &request.power_net)? {
        Ok(stage) => stage,
        Err(refusal) => return Ok(refuse(refusal, failures)),
    };
    let kind = match only_pin(&stage.lib_id, &stage.pins) {
        Ok(pin) => pin.electrical_type.clone(),
        Err(refusal) => return Ok(refuse(refusal, failures)),
    };
    let mut nets = match SheetNets::with_power_pins(before) {
        Ok(nets) => nets,
        Err(reason) => return Ok(refuse(plan_blocked(OPERATION, vec![reason]), failures)),
    };
    let rail = Rail {
        name: &request.power_net,
        global: stage.global,
        kind: &kind,
    };
    let sorted = sort_points(points, &tree, &mut nets, &rail, &failures);
    let singles = lay_out(sorted.open, &mut stage, &request.power_net, &mut failures)?;
    if singles.is_empty() {
        return Ok(if failures.is_empty() {
            respond(path, request, Vec::new(), sorted.connected, None)
        } else {
            refuse(plan_blocked(OPERATION, failures.reasons("pins")), failures)
        });
    }

    let candidate = stage.sch.to_source();
    let candidate_tree = parse_sexp(&candidate)?;
    let symbols: Vec<NewSymbol> = singles
        .iter()
        .map(|single| NewSymbol {
            uuid: &single.symbol.uuid,
            pins: &single.pins,
        })
        .collect();
    let mut guard = match join_guard(
        &mut nets,
        &tree,
        &candidate,
        &request.power_net,
        &symbols,
        Some(&sorted.requested),
    ) {
        Ok(guard) => guard,
        Err(reason) => return Ok(refuse(plan_blocked(OPERATION, vec![reason]), failures)),
    };
    let targets = singles
        .iter()
        .flat_map(|single| &single.points)
        .flat_map(|point| &point.targets)
        .chain(sorted.connected.iter().map(|connected| &connected.target));
    check_on_rail(
        targets,
        &candidate_tree,
        &mut guard.after,
        &rail,
        &mut failures,
    );
    // Adding cannot split a net, but the rewrite rounds every position. No
    // pin of the call need be involved, and allow_join does not cover it.
    let splits = splits_between(&nets, &guard.after)
        .iter()
        .map(|split| format!("{}; {SAVE_FIRST}", split.reason_for("writing the file")))
        .collect();
    if let Some(refusal) = refusal(&guard, splits, request, &symbols, &singles, &mut failures) {
        return Ok(refuse(refusal, failures));
    }
    check_plan(&stage.embedded, candidate_tree, &singles)?;

    write_schematic_if_unchanged(path, before, &candidate)?;
    let (placements, singles): (Vec<_>, Vec<_>) = singles
        .into_iter()
        .map(|single| (single.placement.clone(), single))
        .unzip();
    match read_back(path, &candidate, &placements, &stage.context) {
        Ok(observed) => {
            let groups = singles.iter().zip(&observed).collect();
            Ok(respond(
                path,
                request,
                groups,
                sorted.connected,
                Some(&guard),
            ))
        }
        Err(reason) => {
            let uncertain = mutation_outcome_uncertain(path, OPERATION, reason);
            Ok(BatchOutcome::new(requested).uncertain(uncertain, path))
        }
    }
}

/// The refusal for the failures found, for nets the rewrite would split and,
/// unless the caller allowed joins, for the joins and the placements the
/// guard could not see.
fn refusal(
    guard: &Guard,
    splits: Vec<String>,
    request: &RailRequest,
    symbols: &[NewSymbol],
    singles: &[Single],
    failures: &mut Failures,
) -> Option<CallToolResult> {
    let only_joins = failures.is_empty() && splits.is_empty();
    let mut reasons = splits;
    if !request.allow_join {
        for join in &guard.joins {
            let pins = join_indexes(join, singles);
            // One join can take in every pin of the call, so its reason goes
            // in the message once rather than in each failure.
            let reason = if pins.len() > 1 {
                reasons.push(join.reason.clone());
                format!(
                    "one of {} pins of this call whose {} symbols would join nets; the message \
                     describes the join",
                    pins.len(),
                    request.power_net
                )
            } else {
                join.reason.clone()
            };
            for index in pins {
                failures.add(index, "would_join_nets", reason.clone());
            }
        }
        if only_joins && !guard.joins.is_empty() {
            return Some(refuse_joins(OPERATION, &guard.joins, symbols));
        }
        if !guard.unlisted.is_empty() {
            reasons.push(unlisted_reason(&guard.unlisted));
        }
    }
    let mut all = failures.reasons("pins");
    all.append(&mut reasons);
    (!all.is_empty()).then(|| plan_blocked(OPERATION, all))
}

fn join_indexes(join: &Join, singles: &[Single]) -> Vec<usize> {
    join.symbols
        .iter()
        .flat_map(|&symbol| indexes(&singles[symbol].points))
        .collect()
}

/// The candidate holds the sheet as read plus exactly the planned symbols and
/// junctions. A failure is a bug in the plan, refused before writing.
fn check_plan(embedded: &SexpNode, candidate: SexpNode, singles: &[Single]) -> anyhow::Result<()> {
    let SexpNode::List(children) = candidate else {
        anyhow::bail!("the candidate is not a list");
    };
    let junctions: Vec<(i64, i64)> = singles
        .iter()
        .flat_map(|single| &single.junctions)
        .map(|&(x, y)| schematic_point(x, y))
        .collect();
    let is_new = |node: &SexpNode| match node.get(0).and_then(SexpNode::as_str) {
        Some("symbol") => singles
            .iter()
            .any(|single| node.find_str("uuid") == Some(single.symbol.uuid.as_str())),
        Some("junction") => konnect_sexp::schematic::parse_at(node)
            .is_some_and(|(x, y, _)| junctions.contains(&schematic_point(x, y))),
        _ => false,
    };
    let (added, rest): (Vec<SexpNode>, Vec<SexpNode>) =
        children.into_iter().partition(|node| is_new(node));
    anyhow::ensure!(
        SexpNode::List(rest) == *embedded,
        "the plan changed the sheet outside the new symbols and junctions"
    );
    let added = SexpNode::List(added);
    anyhow::ensure!(
        added.find_all("symbol").len() == singles.len()
            && extract_junctions(&added).len() == junctions.len(),
        "the candidate does not hold every planned symbol and junction once"
    );
    Ok(())
}

fn respond(
    path: &Path,
    request: &RailRequest,
    groups: Vec<(&Single, &Value)>,
    connected: Vec<Connected>,
    guard: Option<&Guard>,
) -> CallToolResult {
    let mut outcome = BatchOutcome::new(request.pins.len());
    outcome.applied = (0..request.pins.len()).collect();
    outcome.written = !groups.is_empty();
    let singles: Vec<&Single> = groups.iter().map(|(single, _)| *single).collect();
    let joins: Vec<Value> = guard
        .iter()
        .flat_map(|guard| &guard.joins)
        .map(|join| {
            let mut entry = join.summary.clone();
            entry["pins"] = join
                .symbols
                .iter()
                .flat_map(|&symbol| indexes(&singles[symbol].points))
                .collect();
            entry
        })
        .collect();
    let body = json!({
        "schematic": konnect_sexp::paths::display_path(path),
        "source": "file",
        "power_net": request.power_net,
        "groups": groups
            .iter()
            .map(|(single, observed)| single.to_json(observed))
            .collect::<Vec<_>>(),
        "already_connected": connected.iter().map(Connected::to_json).collect::<Vec<_>>(),
        "joins": joins,
        "warnings": warnings(&singles, guard, &request.power_net),
    });
    outcome::batch_result(body, &outcome, path, outcome::SAVED_FILE)
}

fn warnings(singles: &[&Single], guard: Option<&Guard>, power_net: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    for point in singles.iter().flat_map(|single| &single.points) {
        if point.targets.len() > 1 {
            let (x, y) = point.at();
            warnings.push(format!(
                "{} end on one point, ({}, {}), and share one {power_net} symbol",
                names(point),
                round6(x),
                round6(y)
            ));
        }
        for target in point.targets.iter().filter(|t| t.placed.hidden) {
            warnings.push(format!(
                "{} is hidden: the sheet does not show that it is on {power_net}",
                target.placed.name
            ));
        }
    }
    if let Some(guard) = guard.filter(|guard| !guard.unlisted.is_empty()) {
        warnings.push(unlisted_reason(&guard.unlisted));
    }
    warnings
}
