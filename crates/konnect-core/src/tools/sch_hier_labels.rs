//! `batch_add_hierarchical_labels`: write a sheet interface, many
//! hierarchical labels with their own names and shapes, in one write (#37,
//! `docs/plans/issue-37-batch-hierarchical-labels.md`).

use super::sch_connectivity::{analysis_net_name, COINCIDENT_TOLERANCE};
use super::sch_label_rename_guard::{merges_from_additions, SheetNets};
use super::sch_wiring::{ambiguous_reference_result, insert_before_close, resolve_placed_pin};
use super::{
    committed_read_fault, get_path, invalid_arg, mutation_outcome_uncertain, stub_direction,
    CommittedRead, ToolContext, ToolDef,
};
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::outcome::{self, BatchOutcome, ItemFailure};
use crate::tool;
use konnect_schematic_editor as cse;
use konnect_sexp::geometry::{point_on_segment, points_coincident, round6};
use konnect_sexp::schematic::{
    extract_sheet_pins, extract_symbol_instances, extract_wires, label_justify, pin_endpoint,
    pin_outward_direction, write_schematic_if_unchanged,
};
use konnect_sexp::writer::{new_uuid, read_consistent};
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::sch_hier_labels_args::{Anchor, Item};
pub(crate) use super::sch_hier_labels_args::{HierLabelRequest, DIRECTIONS, SHAPES};

const OPERATION: &str = "batch_add_hierarchical_labels";

const NEXT_STEP: &str = "This tool edits only the sheet file. On the parent sheet, run \
     import_sheet_pins on this sheet's block to create the matching sheet pins, then \
     validate_sheet_pins to check them.";

pub(super) fn tool() -> ToolDef {
    tool!(
        "batch_add_hierarchical_labels",
        "Add many hierarchical labels to one sheet in a single write: a sheet interface, \
         each label with its own name and shape. Anchor each label at x/y (with rotation) \
         or on a pin (reference, pin_number, direction; the label sits on the pin endpoint \
         pointing away from the body, as batch_connect_to_net places it). All-or-nothing, \
         unlike the per-item batch tools: any refused item refuses the call, every refused \
         item is listed in outcome.failures, and nothing is written. Repeating the call is a \
         no-op (status already_present). Refused: two items with one name or on one point, \
         and a name that an existing hierarchical label already has elsewhere on the sheet or \
         with another shape or rotation (also after that label was moved by hand: drop the \
         item or move the label back). A label that joins nets is refused with would_join_nets unless \
         allow_join is true, then listed in joins: a name that a local or global label or a \
         power symbol already gives another net on this sheet (labelling an unnamed pin net \
         SIG while a local SIG sits elsewhere joins the two), or a net that would carry two \
         names. Only the sheet file changes: run import_sheet_pins on the parent sheet \
         block to create the matching sheet pins, and validate_sheet_pins to check them. \
         warnings report what KiCad ERC flags: dangling labels, case variants of other \
         names, global or power names, and a project's root sheet.",
        json!({
            "type": "object",
            "properties": {
                "schematic": { "type": "string", "description": "Path to the .kicad_sch sheet that gets the labels" },
                "labels": {
                    "type": "array",
                    "minItems": 1,
                    "description": "One entry per label: name, optional shape, and either x/y (optional rotation) or reference/pin_number (optional direction)",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "name": { "type": "string", "description": "The label text, which is the parent sheet pin's name" },
                            "shape": { "type": "string", "enum": SHAPES, "default": "input" },
                            "x": { "type": "number", "description": "Point anchor X in mm (with y)" },
                            "y": { "type": "number", "description": "Point anchor Y in mm (with x)" },
                            "rotation": { "type": "number", "description": "Point anchor rotation: 0, 90, 180 or 270 (default 0)" },
                            "reference": { "type": "string", "description": "Pin anchor: the symbol reference (with pin_number)" },
                            "pin_number": { "type": "string", "description": "Pin anchor: the pin number" },
                            "direction": { "type": "string", "enum": DIRECTIONS, "default": "auto",
                                "description": "Pin anchor: which way the label points; auto points away from the symbol body" }
                        },
                        "required": ["name"]
                    }
                },
                "allow_join": { "type": "boolean", "default": false,
                    "description": "Write labels that join nets, and list each join in joins. Default false: refuse." }
            },
            "required": ["schematic", "labels"]
        }),
        |args, ctx| async move { handle_add_hierarchical_labels(args, ctx).await }
    )
}

async fn handle_add_hierarchical_labels(
    args: &Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let path = get_path(args, "schematic")?;
    if path.extension().and_then(|ext| ext.to_str()) != Some("kicad_sch") {
        return Ok(invalid_arg("schematic", "must be a .kicad_sch file"));
    }
    let request = match HierLabelRequest::parse(args) {
        Ok(request) => request,
        Err(refusal) => return Ok(refusal.into_result(&path)),
    };
    let before = read_consistent(&path)?;
    add_hierarchical_labels(&path, &before, &request)
}

// ─── Planning ─────────────────────────────────────────────────────────────────

/// One item as planned: where it goes and whether it is already there.
#[derive(Debug, Clone)]
pub(crate) struct PlannedLabel {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) shape: &'static str,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) rotation: f64,
    pub(crate) uuid: String,
    pub(crate) existing: bool,
    /// (reference, pin_number, direction) for a pin anchor.
    pub(crate) pin: Option<(String, String, &'static str)>,
}

impl PlannedLabel {
    fn at(&self) -> String {
        format!("({}, {})", round6(self.x), round6(self.y))
    }

    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "name": self.name,
            "shape": self.shape,
            "uuid": self.uuid,
            "x": round6(self.x),
            "y": round6(self.y),
            "rotation": self.rotation,
            "anchor": self.pin.as_ref().map(|(reference, pin_number, direction)| json!({
                "reference": reference,
                "pin_number": pin_number,
                "direction": direction,
            })),
            "status": if self.existing { "already_present" } else { "added" },
        })
    }
}

/// A hierarchical label already on the sheet.
struct Existing {
    name: String,
    shape: String,
    x: f64,
    y: f64,
    rotation: f64,
    uuid: String,
}

fn existing_labels(tree: &SexpNode) -> Vec<Existing> {
    tree.find_all("hierarchical_label")
        .into_iter()
        .filter_map(|node| {
            let (x, y, rotation) = konnect_sexp::schematic::parse_at(node)?;
            Some(Existing {
                name: node.get(1)?.as_str()?.to_owned(),
                shape: node
                    .find("shape")
                    .and_then(|shape| shape.get(1))
                    .and_then(SexpNode::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                x,
                y,
                rotation: rotation.rem_euclid(360.0),
                uuid: node.find_str("uuid").unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

/// Item failures keyed by index: the first kind and every reason.
#[derive(Default)]
pub(super) struct Failures(BTreeMap<usize, (String, Vec<String>)>);

impl Failures {
    pub(super) fn add(&mut self, index: usize, kind: &str, reason: String) {
        let entry = self
            .0
            .entry(index)
            .or_insert_with(|| (kind.to_owned(), Vec::new()));
        if !entry.1.contains(&reason) {
            entry.1.push(reason);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn contains(&self, index: usize) -> bool {
        self.0.contains_key(&index)
    }

    fn merge(&mut self, other: Failures) {
        for (index, (kind, reasons)) in other.0 {
            for reason in reasons {
                self.add(index, &kind, reason);
            }
        }
    }

    /// Every reason, each naming its item of the argument `list`.
    pub(super) fn reasons(&self, list: &str) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|(index, (_, reasons))| {
                reasons
                    .iter()
                    .map(move |reason| format!("{list}[{index}]: {reason}"))
            })
            .collect()
    }

    pub(super) fn into_items(self) -> Vec<ItemFailure> {
        self.0
            .into_iter()
            .map(|(index, (kind, reasons))| ItemFailure::new(index, kind, reasons.join("; ")))
            .collect()
    }
}

/// Resolve each anchor to a stored position and rotation.
fn place(items: &[Item], tree: &SexpNode, failures: &mut Failures) -> Vec<PlannedLabel> {
    let instances = extract_symbol_instances(tree);
    let lib_syms = tree
        .find("lib_symbols")
        .map(|node| node.find_all("symbol"))
        .unwrap_or_default();
    let mut planned = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let (x, y, rotation, pin) = match &item.anchor {
            Anchor::Point { x, y, rotation } => (round6(*x), round6(*y), *rotation, None),
            Anchor::Pin {
                reference,
                pin_number,
                direction,
            } => match resolve_placed_pin(&instances, &lib_syms, reference, pin_number) {
                Ok((pin, transform)) => {
                    let (x, y) = pin_endpoint(&pin, transform);
                    let outward = pin_outward_direction(&pin, transform);
                    let rotation = stub_direction(direction, Some(outward)).label_rotation;
                    let anchor = (reference.clone(), pin_number.clone(), *direction);
                    (round6(x), round6(y), rotation, Some(anchor))
                }
                Err(error) => {
                    let failure = match ambiguous_reference_result(&error) {
                        Some(result) => ItemFailure::from_result(index, &result),
                        None => ItemFailure::new(index, outcome::NOT_FOUND, error.to_string()),
                    };
                    failures.add(index, &failure.kind, failure.message);
                    continue;
                }
            },
        };
        planned.push(PlannedLabel {
            index,
            name: item.name.clone(),
            shape: item.shape,
            x,
            y,
            rotation,
            uuid: new_uuid(),
            existing: false,
            pin,
        });
    }
    planned
}

fn coincident(a: (f64, f64), b: (f64, f64)) -> bool {
    points_coincident(a.0, a.1, b.0, b.1, COINCIDENT_TOLERANCE)
}

/// Duplicate names, shared points and existing labels of the same name.
fn check_duplicates(planned: &mut [PlannedLabel], existing: &[Existing], failures: &mut Failures) {
    for i in 0..planned.len() {
        for j in i + 1..planned.len() {
            let (a, b) = (&planned[i], &planned[j]);
            if analysis_net_name(&a.name) == analysis_net_name(&b.name) {
                let reason = format!(
                    "labels[{}] and labels[{}] are both named '{}'; one hierarchical label per \
                     name is one sheet pin (use local labels for a fan-out inside the sheet)",
                    a.index, b.index, a.name
                );
                failures.add(a.index, "plan_blocked", reason.clone());
                failures.add(b.index, "plan_blocked", reason);
            }
            if coincident((a.x, a.y), (b.x, b.y)) {
                let reason = format!(
                    "labels[{}] and labels[{}] are both at {}, which would give that point two names",
                    a.index,
                    b.index,
                    a.at()
                );
                failures.add(a.index, "plan_blocked", reason.clone());
                failures.add(b.index, "plan_blocked", reason);
            }
        }
    }
    for label in planned.iter_mut() {
        let key = analysis_net_name(&label.name);
        let same_name: Vec<&Existing> = existing
            .iter()
            .filter(|e| analysis_net_name(&e.name) == key)
            .collect();
        if let Some(present) = same_name.iter().find(|e| {
            coincident((e.x, e.y), (label.x, label.y))
                && e.shape == label.shape
                && e.rotation == label.rotation
        }) {
            label.existing = true;
            label.uuid = present.uuid.clone();
            continue;
        }
        for e in same_name {
            failures.add(
                label.index,
                "plan_blocked",
                format!(
                    "hierarchical label '{}' (uuid {}) already exists at ({}, {}) with shape {} \
                     and rotation {}; this tool does not move, reshape or turn it, so drop the \
                     item or edit the label",
                    e.name,
                    e.uuid,
                    round6(e.x),
                    round6(e.y),
                    e.shape,
                    e.rotation
                ),
            );
        }
    }
}

// ─── Plan, guard, write, read back ────────────────────────────────────────────

/// Plan, guard, write and read back the call against `before`, the bytes the
/// caller read. The write is refused as a conflict when the file no longer
/// holds exactly those bytes.
pub(crate) fn add_hierarchical_labels(
    path: &Path,
    before: &str,
    request: &HierLabelRequest,
) -> anyhow::Result<CallToolResult> {
    let requested = request.items.len();
    let tree = parse_sexp(before)?;
    if !matches!(tree.get(0), Some(SexpNode::Atom(root)) if root == "kicad_sch") {
        let refusal = invalid_arg("schematic", "the file is not a kicad_sch document");
        return Ok(outcome::refuse_batch(&refusal, Vec::new(), requested, path));
    }
    let mut failures = Failures::default();
    let mut planned = place(&request.items, &tree, &mut failures);
    check_duplicates(&mut planned, &existing_labels(&tree), &mut failures);
    // The join guard reads the items that passed the plan checks, so a call
    // refused for both reasons lists both.
    let new: Vec<PlannedLabel> = planned
        .iter()
        .filter(|label| !label.existing && !failures.contains(label.index))
        .cloned()
        .collect();
    let mut staged = None;
    if !new.is_empty() {
        let candidate = insert_before_close(before, &blocks(before, &new))?;
        match join_guard(before, &candidate, &new) {
            Ok((guard, after)) => staged = Some((candidate, guard, after)),
            Err(reason) => {
                let mut reasons = failures.reasons("labels");
                reasons.push(reason);
                let refusal = plan_blocked(reasons);
                let items = failures.into_items();
                return Ok(outcome::refuse_batch(&refusal, items, requested, path));
            }
        }
    }
    if !failures.is_empty() {
        if let Some((_, guard, _)) = staged.filter(|_| !request.allow_join) {
            failures.merge(guard.failures);
        }
        let refusal = plan_blocked(failures.reasons("labels"));
        let items = failures.into_items();
        return Ok(outcome::refuse_batch(&refusal, items, requested, path));
    }
    let mut result = BatchOutcome::new(requested);
    result.applied = (0..requested).collect();
    let Some((candidate, guard, after)) = staged else {
        return Ok(respond(path, &planned, Vec::new(), Vec::new(), &result));
    };
    if !guard.failures.is_empty() && !request.allow_join {
        return Ok(refuse_joins(guard, requested, path));
    }
    check_plan(before, &candidate, &new)?;
    let warnings = warnings(path, &tree, &after, &new);

    write_schematic_if_unchanged(path, before, &candidate)?;
    result.written = true;
    if let Err(reason) = read_back(path, &candidate, &new) {
        let uncertain = mutation_outcome_uncertain(path, OPERATION, reason);
        return Ok(BatchOutcome::new(requested).uncertain(uncertain, path));
    }
    Ok(respond(path, &planned, warnings, guard.joins, &result))
}

fn refuse_joins(guard: Guard, requested: usize, path: &Path) -> CallToolResult {
    let reasons = guard.failures.reasons("labels");
    let message = format!(
        "{OPERATION} wrote nothing: {}; set allow_join: true to join the nets explicitly",
        reasons.join("; ")
    );
    let refusal = CallToolResult::error_kind(
        ToolErrorKind::WouldJoinNets {
            nets: guard.nets.into_iter().collect(),
            at: guard.at,
        },
        message,
    );
    outcome::refuse_batch(&refusal, guard.failures.into_items(), requested, path)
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

fn respond(
    path: &Path,
    planned: &[PlannedLabel],
    warnings: Vec<String>,
    joins: Vec<Value>,
    result: &BatchOutcome,
) -> CallToolResult {
    let added = planned.iter().filter(|label| !label.existing).count();
    let body = json!({
        "schematic": konnect_sexp::paths::display_path(path),
        "source": "file",
        "labels": planned.iter().map(PlannedLabel::to_json).collect::<Vec<_>>(),
        "added_count": added,
        "already_present_count": planned.len() - added,
        "warnings": warnings,
        "joins": joins,
        "next_step": NEXT_STEP,
    });
    outcome::batch_result(body, result, path, outcome::SAVED_FILE)
}

/// The new labels as file text, in the file's own indentation and line ending.
fn blocks(before: &str, new: &[PlannedLabel]) -> String {
    let indent = cse::sexp::writer::detect_indent(before);
    let eol = match before.find('\n') {
        Some(at) if before[..at].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    new.iter()
        .map(|planned| {
            let mut label = cse::HierarchicalLabel {
                text: planned.name.clone(),
                shape: Some(planned.shape.to_owned()),
                at: cse::At::new(planned.x, planned.y),
                uuid: planned.uuid.clone(),
                effects: None,
                fields_autoplaced: None,
                raw_sub_nodes: Vec::new(),
            };
            label.set_rotation(planned.rotation);
            let written = cse::sexp::writer::write_with_indent(&label.to_sexp(), &indent);
            let mut lines = written.lines();
            // The model writer puts the name on a line of its own; KiCad keeps
            // it on the opening line.
            let head = lines.next().unwrap_or_default();
            let name = lines.next().unwrap_or_default().trim_start();
            let mut block = format!("{indent}{head} {name}{eol}");
            for line in lines {
                block.push_str(&format!("{indent}{line}{eol}"));
            }
            block
        })
        .collect()
}

/// What the join guard found on the candidate.
struct Guard {
    failures: Failures,
    nets: BTreeSet<String>,
    at: Vec<[f64; 2]>,
    joins: Vec<Value>,
}

/// Merges on this sheet, and nets that would carry a second name. The
/// second-name rule reads the candidate, so two new names on one unnamed net
/// are caught as well as a new name on a named one.
fn join_guard(
    before: &str,
    candidate: &str,
    new: &[PlannedLabel],
) -> Result<(Guard, SheetNets), String> {
    let before_nets = SheetNets::of(before)?;
    let mut after = SheetNets::of(candidate)?;
    let merges = merges_from_additions(&before_nets, &after)?;
    let mut guard = Guard {
        failures: Failures::default(),
        nets: BTreeSet::new(),
        at: Vec::new(),
        joins: Vec::new(),
    };
    let action = "adding these hierarchical labels";
    for merge in &merges {
        let summary = merge.change.to_json();
        let names = summary["nets_before"].as_array().into_iter().flatten();
        guard.nets.extend(
            names
                .flat_map(|names| names.as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        // A merge that names no new label still came from this edit, so it
        // refuses every new label rather than none.
        let involved: Vec<&PlannedLabel> = new
            .iter()
            .filter(|label| merge.added.is_empty() || merge.added.contains(&label.uuid))
            .collect();
        for label in &involved {
            guard.nets.insert(analysis_net_name(&label.name));
            guard.at.push([label.x, label.y]);
            guard.failures.add(
                label.index,
                "would_join_nets",
                merge.change.reason_for(action),
            );
        }
        let mut entry = summary;
        entry["labels"] = json!(involved.iter().map(|label| label.index).collect::<Vec<_>>());
        guard.joins.push(entry);
    }
    for label in new {
        let own = analysis_net_name(&label.name);
        let others: Vec<String> = after
            .names_on_label_net(&label.uuid)
            .into_iter()
            .filter(|name| *name != own)
            .collect();
        if others.is_empty() {
            continue;
        }
        guard.nets.insert(own.clone());
        guard.nets.extend(others.iter().cloned());
        guard.at.push([label.x, label.y]);
        guard.failures.add(
            label.index,
            "would_join_nets",
            format!(
                "the net at {} would carry '{own}' and {}: two names on one net, which the \
                 parent sheet pin of '{own}' joins to the nets of the others",
                label.at(),
                others
                    .iter()
                    .map(|name| format!("'{name}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        let nets: Vec<String> = others.into_iter().chain([own]).collect();
        guard.joins.push(json!({
            "kind": "second_name",
            "labels": [label.index],
            "nets": nets,
        }));
    }
    guard.at.dedup();
    Ok((guard, after))
}

/// The candidate holds the original tree plus exactly the planned labels, each
/// as planned. A failure is a bug in the plan, refused before writing.
pub(crate) fn check_plan(
    before: &str,
    candidate: &str,
    planned: &[PlannedLabel],
) -> anyhow::Result<()> {
    let original = parse_sexp(before)?;
    let SexpNode::List(children) = parse_sexp(candidate)? else {
        anyhow::bail!("the candidate is not a list");
    };
    let is_new = |node: &SexpNode| {
        node.get(0).and_then(SexpNode::as_str) == Some("hierarchical_label")
            && planned
                .iter()
                .any(|label| node.find_str("uuid") == Some(label.uuid.as_str()))
    };
    let (added, rest): (Vec<SexpNode>, Vec<SexpNode>) =
        children.into_iter().partition(|node| is_new(node));
    anyhow::ensure!(
        SexpNode::List(rest) == original,
        "the plan changed the sheet outside the new labels"
    );
    check_labels(&added, planned)
}

fn check_labels(nodes: &[SexpNode], planned: &[PlannedLabel]) -> anyhow::Result<()> {
    anyhow::ensure!(
        nodes.len() == planned.len(),
        "{} new labels planned, {} found",
        planned.len(),
        nodes.len()
    );
    for label in planned {
        let node = nodes
            .iter()
            .find(|node| node.find_str("uuid") == Some(label.uuid.as_str()))
            .ok_or_else(|| anyhow::anyhow!("label '{}' is missing", label.name))?;
        let text = node.get(1).and_then(SexpNode::as_str);
        let shape = node
            .find("shape")
            .and_then(|shape| shape.get(1))
            .and_then(SexpNode::as_str);
        let at = konnect_sexp::schematic::parse_at(node);
        let justify = node
            .find("effects")
            .and_then(|effects| effects.find("justify"))
            .and_then(|justify| justify.get(1))
            .and_then(SexpNode::as_str);
        anyhow::ensure!(
            text == Some(label.name.as_str())
                && shape == Some(label.shape)
                && at.is_some_and(|(x, y, rotation)| {
                    round6(x) == round6(label.x)
                        && round6(y) == round6(label.y)
                        && rotation == label.rotation
                })
                && justify == Some(label_justify(label.rotation)),
            "label '{}' does not hold the planned text, shape, position or justify",
            label.name
        );
    }
    Ok(())
}

/// Re-read the written file and confirm it holds the candidate and every new
/// label as planned. `Err` is a reason for an uncertain outcome.
fn read_back(path: &Path, candidate: &str, new: &[PlannedLabel]) -> Result<(), String> {
    committed_read_fault(CommittedRead::Reload).map_err(|error| error.to_string())?;
    let committed = read_consistent(path).map_err(|error| error.to_string())?;
    if committed != candidate {
        return Err("the file does not hold the planned bytes".to_owned());
    }
    let tree = parse_sexp(&committed).map_err(|error| error.to_string())?;
    let nodes: Vec<SexpNode> = tree
        .find_all("hierarchical_label")
        .into_iter()
        .filter(|node| {
            new.iter()
                .any(|label| node.find_str("uuid") == Some(label.uuid.as_str()))
        })
        .cloned()
        .collect();
    check_labels(&nodes, new).map_err(|error| error.to_string())
}

/// What KiCad ERC will flag about the new labels that the guard does not refuse.
fn warnings(path: &Path, tree: &SexpNode, after: &SheetNets, new: &[PlannedLabel]) -> Vec<String> {
    let wires = extract_wires(tree);
    let pins = super::all_pin_endpoints(tree);
    let sheet_pins = extract_sheet_pins(tree);
    let touches = |x: f64, y: f64| {
        wires
            .iter()
            .any(|w| point_on_segment(x, y, w.x1, w.y1, w.x2, w.y2, COINCIDENT_TOLERANCE))
            || pins
                .iter()
                .chain(&sheet_pins)
                .any(|p| coincident(*p, (x, y)))
    };
    let names = after.names();
    let mut warnings = Vec::new();
    for label in new {
        if label.pin.is_none() && !touches(label.x, label.y) {
            warnings.push(format!(
                "labels[{}] '{}' at {} is dangling: it touches no wire or pin, and KiCad ERC \
                 reports label_dangling (an error) until something is wired to it",
                label.index,
                label.name,
                label.at()
            ));
        }
        for kind in after.global_names(&label.name) {
            warnings.push(format!(
                "a {kind} named '{}' is on this sheet; the parent sheet pin of labels[{}] would \
                 carry that net",
                label.name, label.index
            ));
        }
        let own = analysis_net_name(&label.name);
        for name in names
            .iter()
            .filter(|name| **name != own && name.to_lowercase() == own.to_lowercase())
        {
            warnings.push(format!(
                "'{name}' differs from '{}' only in case; KiCad ERC flags similar labels",
                label.name
            ));
        }
    }
    let project = path.with_extension("kicad_pro");
    if project.is_file() {
        warnings.push(format!(
            "this file is the root sheet of {}: it has no parent sheet pin, and KiCad ERC \
             reports pin_not_connected for each hierarchical label on it",
            konnect_sexp::paths::display_path(&project)
        ));
    }
    warnings.sort();
    warnings.dedup();
    warnings
}
