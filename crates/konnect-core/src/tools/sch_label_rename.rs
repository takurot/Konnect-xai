//! `rename_schematic_net_label`: change the text of a placed local label in
//! place, keeping every other byte of it (uuid, position, effects, fields),
//! and refuse a rename that would join or split nets unless the caller opts
//! in (#37, `docs/plans/issue-37-rename-net-label.md`).
//!
//! Only the label's quoted text token is replaced, so the write cannot move
//! or re-identify anything. The guard in `sch_label_rename_guard` compares
//! the sheet's net groups before and after.

use super::sch_connectivity::analysis_net_name;
use super::sch_label_rename_guard::{changes_between, NetChange, SheetNets};
use super::sch_label_rename_guard::{is_bus_member, is_bus_name};
#[cfg(test)]
pub(crate) use super::sch_label_rename_guard::{
    is_bus_member as bus_member, is_bus_name as bus_name, net_changes,
};
use super::{
    committed_read_fault, get_path, invalid_arg, require_f64, require_str, saved_file_uncertain,
    CommittedRead, ToolContext, ToolDef,
};
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tool;
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{parse_at, write_schematic_if_unchanged};
use konnect_sexp::writer::{
    apply_edits, find_balanced_block, find_block_starts, read_consistent, SexpEdit,
};
use konnect_sexp::{parse_sexp, quoted};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

const OPERATION: &str = "rename_schematic_net_label";

/// `label` renames the selected label; `net` every local label on the sheet
/// with the same name.
pub(crate) const RENAME_SCOPES: &[&str] = &["label", "net"];

/// KiCad's three label tags, in the order a sheet is scanned.
const LABEL_TAGS: [&str; 3] = ["label", "global_label", "hierarchical_label"];

pub(super) fn tool() -> ToolDef {
    tool!(
        "rename_schematic_net_label",
        "Rename a placed local net label in place: only its text changes; uuid, \
         position, rotation, effects and fields are kept byte-for-byte. Select the \
         label by 'uuid' (preferred) or by its current text 'net' and exact 'x'/'y'. \
         scope 'label' (default) renames that label; 'net' renames every local label \
         on the sheet with the same name in one write. The same call twice is a \
         no-op (already_named: true, nothing written). On one sheet KiCad joins \
         every label, global label, hierarchical label and power symbol with the \
         same name, so a rename that would join two nets or split one (renaming one \
         of several same-name labels) is refused with plan_blocked naming the nets \
         and pins on each side, unless allow_connectivity_change is true, which \
         writes and lists them in connectivity_changes. A rename that leaves the old \
         name on the net (another label still carries it) is refused either way; \
         use scope 'net'. Global and hierarchical labels, bus labels, bus members \
         and text variables are refused (project bus aliases are not resolved). \
         Reports net_name_after and ERC-style warnings.",
        json!({
            "type": "object",
            "properties": {
                "schematic": { "type": "string" },
                "uuid": { "type": "string", "description": "The label's uuid (preferred selector)" },
                "net": { "type": "string", "description": "The label's current text, with x and y, when no uuid is given" },
                "x": { "type": "number", "description": "The label's exact X in mm (with net)" },
                "y": { "type": "number", "description": "The label's exact Y in mm (with net)" },
                "new_name": { "type": "string", "description": "The new label text" },
                "scope": {
                    "type": "string",
                    "enum": RENAME_SCOPES,
                    "default": "label",
                    "description": "'label': only the selected label. 'net': every local label on this sheet with the same name."
                },
                "allow_connectivity_change": {
                    "type": "boolean",
                    "default": false,
                    "description": "Write even when the rename joins or splits nets, and report each change in connectivity_changes. Default false: refuse."
                }
            },
            "required": ["schematic", "new_name"]
        }),
        |args, ctx| async move { handle_rename(args, ctx).await }
    )
}

// ─── Arguments ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum Selector {
    Uuid(String),
    At { net: String, x: f64, y: f64 },
}

/// A parsed, validated rename call.
#[derive(Debug, Clone)]
pub(crate) struct RenameRequest {
    selector: Selector,
    new_name: String,
    whole_net: bool,
    allow_connectivity_change: bool,
}

fn present(args: &Value, key: &str) -> bool {
    args.get(key).is_some_and(|value| !value.is_null())
}

fn parse_selector(args: &Value) -> Result<Selector, CallToolResult> {
    let positional = ["net", "x", "y"].iter().any(|key| present(args, key));
    if present(args, "uuid") {
        if positional {
            return Err(invalid_arg(
                "uuid",
                "give either uuid or net with x and y, not both",
            ));
        }
        let uuid = require_str(args, "uuid")?;
        if uuid.trim().is_empty() {
            return Err(invalid_arg("uuid", "must not be empty"));
        }
        return Ok(Selector::Uuid(uuid.to_owned()));
    }
    if !positional {
        return Err(invalid_arg(
            "uuid",
            "required: the label's uuid, or its current text 'net' with 'x' and 'y'",
        ));
    }
    Ok(Selector::At {
        net: require_str(args, "net")?.to_owned(),
        x: require_f64(args, "x")?,
        y: require_f64(args, "y")?,
    })
}

impl RenameRequest {
    pub(crate) fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let new_name = super::sch_values::net_name(args, "new_name")?;
        if is_bus_name(new_name) {
            return Err(invalid_arg(
                "new_name",
                "bus syntax (NAME[0..7], {A B}, NAME{X}) would turn the net label into a bus label",
            ));
        }
        if new_name.contains("${") {
            return Err(invalid_arg(
                "new_name",
                "text variables (${...}) are resolved by KiCad and cannot be checked",
            ));
        }
        let selector = parse_selector(args)?;
        let whole_net = match args.get("scope") {
            None | Some(Value::Null) => false,
            Some(Value::String(scope)) if scope == "label" => false,
            Some(Value::String(scope)) if scope == "net" => true,
            Some(_) => {
                return Err(invalid_arg(
                    "scope",
                    &format!("must be one of: {}", RENAME_SCOPES.join(", ")),
                ))
            }
        };
        let allow_connectivity_change = match args.get("allow_connectivity_change") {
            None | Some(Value::Null) => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid_arg("allow_connectivity_change", "must be a boolean"))?,
        };
        Ok(Self {
            selector,
            new_name: new_name.to_owned(),
            whole_net,
            allow_connectivity_change,
        })
    }

    fn scope(&self) -> &'static str {
        if self.whole_net {
            "net"
        } else {
            "label"
        }
    }
}

async fn handle_rename(args: &Value, _ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let request = match RenameRequest::parse(args) {
        Ok(request) => request,
        Err(error) => return Ok(error),
    };
    let before = read_consistent(&sch_path)?;
    rename_label(&sch_path, &before, &request)
}

// ─── Labels in the file ───────────────────────────────────────────────────────

/// One label block as the file holds it.
#[derive(Debug, Clone)]
struct PlacedLabel {
    tag: &'static str,
    text: String,
    x: f64,
    y: f64,
    rotation: f64,
    uuid: Option<String>,
    /// Byte span of the quoted text token.
    text_span: (usize, usize),
}

impl PlacedLabel {
    fn describe(&self) -> String {
        format!(
            "{} '{}' at ({}, {}) uuid {}",
            self.tag,
            self.text,
            round6(self.x),
            round6(self.y),
            self.uuid.as_deref().unwrap_or("none")
        )
    }

    fn at(&self, x: f64, y: f64) -> bool {
        (self.x - x).abs() < 1e-6 && (self.y - y).abs() < 1e-6
    }

    fn to_json(&self) -> Value {
        json!({
            "uuid": self.uuid,
            "type": self.tag,
            "x": round6(self.x),
            "y": round6(self.y),
            "rotation": self.rotation,
        })
    }
}

/// The span of the first token after `(tag`: a quoted string or an atom.
fn text_token_span(content: &str, block_start: usize, tag: &str) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let mut index = block_start + 1 + tag.len();
    while bytes.get(index)?.is_ascii_whitespace() {
        index += 1;
    }
    let start = index;
    if bytes[index] == b'"' {
        index += 1;
        loop {
            match *bytes.get(index)? {
                b'\\' => index += 2,
                b'"' => return Some((start, index + 1)),
                _ => index += 1,
            }
        }
    }
    while bytes
        .get(index)
        .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'(' && *b != b')')
    {
        index += 1;
    }
    (index > start).then_some((start, index))
}

/// Every label block in file order, located through the parsed tree.
fn locate_labels(content: &str) -> anyhow::Result<Vec<PlacedLabel>> {
    parse_sexp(content)?;
    let mut labels = Vec::new();
    for tag in LABEL_TAGS {
        for start in find_block_starts(content, tag) {
            let (block_start, block_end) = find_balanced_block(content, start)
                .ok_or_else(|| anyhow::anyhow!("unbalanced {tag} block at byte {start}"))?;
            let node = parse_sexp(&content[block_start..block_end])?;
            let text = node
                .get(1)
                .and_then(|n| n.as_str())
                .ok_or_else(|| anyhow::anyhow!("{tag} at byte {start} has no text"))?;
            let (x, y, rotation) =
                parse_at(&node).ok_or_else(|| anyhow::anyhow!("{tag} '{text}' has no (at)"))?;
            let text_span = text_token_span(content, block_start, tag)
                .ok_or_else(|| anyhow::anyhow!("{tag} '{text}' text token not found"))?;
            labels.push(PlacedLabel {
                tag,
                text: text.to_owned(),
                x,
                y,
                rotation,
                uuid: node.find_str("uuid").map(str::to_owned),
                text_span,
            });
        }
    }
    labels.sort_by_key(|label| label.text_span.0);
    Ok(labels)
}

// ─── Refusals ─────────────────────────────────────────────────────────────────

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

fn stale_target(target: &str, reason: String) -> CallToolResult {
    let message = format!("{OPERATION}: {reason}");
    CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target: target.to_owned(),
            reason,
        },
        message,
    )
}

fn ambiguous_target(target: &str, matches: &[&PlacedLabel]) -> CallToolResult {
    let candidates: Vec<String> = matches.iter().map(|label| label.describe()).collect();
    let message = format!(
        "{OPERATION}: {} labels match {target}: {}; select by uuid",
        matches.len(),
        candidates.join("; ")
    );
    CallToolResult::error_kind(
        ToolErrorKind::AmbiguousTarget {
            target: target.to_owned(),
            candidates,
        },
        message,
    )
}

/// The selected label, an already-renamed label (`Ok(Err)`), or the refusal.
type Selection<'l> = Result<Result<&'l PlacedLabel, &'l PlacedLabel>, CallToolResult>;

fn select<'l>(labels: &'l [PlacedLabel], request: &RenameRequest) -> Selection<'l> {
    let (target, matches): (String, Vec<&PlacedLabel>) = match &request.selector {
        Selector::Uuid(uuid) => (
            format!("uuid {uuid}"),
            labels
                .iter()
                .filter(|label| label.uuid.as_deref() == Some(uuid.as_str()))
                .collect(),
        ),
        Selector::At { net, x, y } => (
            format!("'{net}' at ({x}, {y})"),
            labels
                .iter()
                .filter(|label| &label.text == net && label.at(*x, *y))
                .collect(),
        ),
    };
    match matches.as_slice() {
        [one] => Ok(Ok(one)),
        [] => {
            if let Selector::At { net, x, y } = &request.selector {
                // A repeat by the old text finds the label renamed. With
                // scope "net" it is done only when no label of the old name
                // is left anywhere on the sheet.
                let old = analysis_net_name(net);
                let left = labels.iter().any(|l| analysis_net_name(&l.text) == old);
                let done: Vec<&PlacedLabel> = labels
                    .iter()
                    .filter(|l| l.tag == "label" && l.text == request.new_name && l.at(*x, *y))
                    .collect();
                if let [label] = done.as_slice() {
                    if !(request.whole_net && left) {
                        return Ok(Err(label));
                    }
                }
                let named: Vec<String> = labels
                    .iter()
                    .filter(|label| &label.text == net)
                    .map(PlacedLabel::describe)
                    .collect();
                return Err(stale_target(
                    &target,
                    format!(
                        "no label matches {target}; labels with that text: [{}]",
                        named.join("; ")
                    ),
                ));
            }
            Err(stale_target(&target, format!("no label has {target}")))
        }
        many => Err(ambiguous_target(&target, many)),
    }
}

/// Why the selected label cannot be renamed by this tool, if it cannot.
/// Everything past this check is a plain local label whose name the
/// per-sheet guard can follow.
fn unsupported(label: &PlacedLabel) -> Option<String> {
    let reason = match label.tag {
        "global_label" => format!(
            "{} is a global label: its name joins nets on every sheet of the project, which \
             this tool does not check; rename it in eeschema",
            label.describe()
        ),
        "hierarchical_label" => format!(
            "{} is a hierarchical label: its name binds the parent sheet pin; rename the pin \
             with edit_sheet_pin and replace the label, or rename both in eeschema",
            label.describe()
        ),
        _ if is_bus_name(&label.text) => format!(
            "{} is a bus label; renaming it changes bus membership, which this tool does not check",
            label.describe()
        ),
        _ if label.text.contains("${") => format!(
            "{} holds a text variable that KiCad resolves; rename it in eeschema",
            label.describe()
        ),
        _ => return None,
    };
    Some(reason)
}

/// Bus labels on the sheet that carry `name` as a member.
fn bus_conflicts(labels: &[PlacedLabel], names: [&str; 2]) -> Vec<String> {
    labels
        .iter()
        .filter(|label| is_bus_name(&label.text))
        .flat_map(|bus| {
            names
                .iter()
                .map(|name| analysis_net_name(name))
                .filter(|name| is_bus_member(name, &bus.text))
                .map(move |name| {
                    format!(
                        "'{name}' is a member of bus {}; KiCad joins it to the bus member, which \
                         this tool does not check",
                        bus.describe()
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

// ─── Plan, guard, write, read back ────────────────────────────────────────────

/// Plan, guard, write and read back one rename against `before`, the bytes
/// the caller read. The write is refused as a conflict when the file no
/// longer holds exactly those bytes.
pub(crate) fn rename_label(
    path: &Path,
    before: &str,
    request: &RenameRequest,
) -> anyhow::Result<CallToolResult> {
    let labels = locate_labels(before)?;
    let selected = match select(&labels, request) {
        Ok(Ok(label)) => label,
        Ok(Err(done)) => return Ok(no_op(before, request, done, vec![done])),
        Err(refusal) => return Ok(refusal),
    };
    if let Some(reason) = unsupported(selected) {
        return Ok(plan_blocked(vec![reason]));
    }
    let old_name = selected.text.clone();
    let targets: Vec<&PlacedLabel> = if request.whole_net {
        let name = analysis_net_name(&old_name);
        labels
            .iter()
            .filter(|l| l.tag == "label" && analysis_net_name(&l.text) == name)
            .collect()
    } else {
        vec![selected]
    };
    let missing: Vec<String> = targets
        .iter()
        .filter(|label| label.uuid.is_none())
        .map(|label| {
            format!(
                "{} has no uuid; open and save the sheet in eeschema first",
                label.describe()
            )
        })
        .collect();
    if !missing.is_empty() {
        return Ok(plan_blocked(missing));
    }
    let shared: Vec<String> = targets
        .iter()
        .filter_map(|target| target.uuid.as_deref())
        .filter(|uuid| {
            labels
                .iter()
                .filter(|l| l.uuid.as_deref() == Some(*uuid))
                .count()
                > 1
        })
        .map(|uuid| {
            format!("uuid {uuid} is shared by several labels; give each label its own uuid")
        })
        .collect();
    if !shared.is_empty() {
        return Ok(plan_blocked(shared));
    }
    if targets.iter().all(|label| label.text == request.new_name) {
        return Ok(no_op(before, request, selected, targets));
    }
    let buses = bus_conflicts(&labels, [&old_name, &request.new_name]);
    if !buses.is_empty() {
        return Ok(plan_blocked(buses));
    }

    let edits = targets
        .iter()
        .map(|label| {
            SexpEdit::replace(
                label.text_span.0,
                label.text_span.1,
                quoted(&request.new_name),
            )
        })
        .collect();
    let candidate = apply_edits(before.to_owned(), edits);
    let renamed: BTreeSet<String> = targets.iter().filter_map(|l| l.uuid.clone()).collect();
    check_plan(&labels, &candidate, &renamed, &request.new_name)?;

    let selected_uuid = selected.uuid.clone().unwrap_or_default();
    let before_nets = match SheetNets::of(before) {
        Ok(nets) => nets,
        Err(reason) => return Ok(plan_blocked(vec![reason])),
    };
    let mut after_nets = match SheetNets::of(&candidate) {
        Ok(nets) => nets,
        Err(reason) => return Ok(plan_blocked(vec![reason])),
    };
    let changes = match changes_between(&before_nets, &after_nets) {
        Ok(changes) => changes,
        Err(reason) => return Ok(plan_blocked(vec![reason])),
    };
    let same_name = analysis_net_name(&old_name) == analysis_net_name(&request.new_name);
    let holders = if same_name {
        Vec::new()
    } else {
        after_nets.old_name_holders(&selected_uuid, &old_name, &renamed)
    };
    let mut reasons: Vec<String> = Vec::new();
    let (local, other): (Vec<_>, Vec<_>) = holders.iter().partition(|(local, _)| *local);
    let texts = |list: &[&(bool, String)]| {
        list.iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !local.is_empty() {
        reasons.push(format!(
            "the net would still carry the old name '{old_name}' through {}, and KiCad names \
             a net with two names by priority, so the rename may not rename it; rename them \
             too with scope: \"net\" or delete them",
            texts(&local)
        ));
    }
    if !other.is_empty() {
        reasons.push(format!(
            "the net would still carry the old name '{old_name}' through {}; scope: \"net\" \
             does not rename global labels, hierarchical labels or power symbols, so rename or \
             delete them first (eeschema, or edit_sheet_pin for a sheet interface)",
            texts(&other)
        ));
    }
    if !changes.is_empty() && (!request.allow_connectivity_change || !reasons.is_empty()) {
        reasons.extend(changes.iter().map(NetChange::reason));
        if !after_nets.unlisted().is_empty() {
            reasons.push(format!(
                "pins of symbols without library pin geometry are not listed: {}",
                after_nets.unlisted().join(", ")
            ));
        }
        if holders.is_empty() {
            reasons.push(
                "pass allow_connectivity_change: true to rename anyway, or scope: \"net\" to \
                 rename every label of the net"
                    .to_owned(),
            );
        }
    }
    if !reasons.is_empty() {
        return Ok(plan_blocked(reasons));
    }

    let mut warnings = warnings(&after_nets, &request.new_name);
    let unlisted = after_nets.unlisted().to_vec();
    if !changes.is_empty() && !unlisted.is_empty() {
        warnings.push(format!(
            "connectivity_changes does not list pins of symbols without library pin geometry: {}",
            unlisted.join(", ")
        ));
    }
    let net_name_after = after_nets.net_name_of_label(&selected_uuid);
    write_schematic_if_unchanged(path, before, &candidate)?;
    let committed = match read_back(path, &candidate, &renamed, &request.new_name) {
        Ok(committed) => committed,
        Err(reason) => return Ok(saved_file_uncertain(path, OPERATION, reason)),
    };
    Ok(CallToolResult::json(&json!({
        "old_name": old_name,
        "new_name": request.new_name,
        "scope": request.scope(),
        "already_named": false,
        "renamed_count": committed.len(),
        "renamed": committed.iter().map(PlacedLabel::to_json).collect::<Vec<_>>(),
        "net_name_after": net_name_after,
        "unlisted_symbols": unlisted,
        "warnings": warnings,
        "connectivity_changes": changes.iter().map(NetChange::to_json).collect::<Vec<_>>(),
    })))
}

/// Nothing to write: the targets already carry `new_name`.
fn no_op(
    source: &str,
    request: &RenameRequest,
    selected: &PlacedLabel,
    targets: Vec<&PlacedLabel>,
) -> CallToolResult {
    let (mut nets, warnings) = match SheetNets::of(source) {
        Ok(nets) => (Some(nets), Vec::new()),
        Err(reason) => (None, vec![format!("net state unknown: {reason}")]),
    };
    let mut warnings = warnings;
    if selected.uuid.is_none() {
        warnings.push(format!(
            "{} has no uuid, so net_name_after is unknown",
            selected.describe()
        ));
    }
    let net_name_after = nets
        .as_mut()
        .and_then(|nets| nets.net_name_of_label(selected.uuid.as_deref()?));
    let unlisted = nets.map(|nets| nets.unlisted().to_vec());
    CallToolResult::json(&json!({
        "old_name": selected.text,
        "new_name": request.new_name,
        "scope": request.scope(),
        "already_named": true,
        "renamed_count": 0,
        "renamed": [],
        "unchanged": targets.iter().map(|label| label.to_json()).collect::<Vec<_>>(),
        "net_name_after": net_name_after,
        "unlisted_symbols": unlisted,
        "warnings": warnings,
        "connectivity_changes": [],
    }))
}

/// The candidate holds the same labels, in place, with only the targets'
/// text changed. A failure is a bug in the plan, refused before writing.
fn check_plan(
    before: &[PlacedLabel],
    candidate: &str,
    renamed: &BTreeSet<String>,
    new_name: &str,
) -> anyhow::Result<()> {
    let after = locate_labels(candidate)?;
    anyhow::ensure!(
        after.len() == before.len(),
        "the plan changed the label count"
    );
    for (old, new) in before.iter().zip(&after) {
        let target = old.uuid.as_ref().is_some_and(|uuid| renamed.contains(uuid));
        let text = if target { new_name } else { old.text.as_str() };
        anyhow::ensure!(
            new.text == text
                && new.tag == old.tag
                && new.uuid == old.uuid
                && new.at(old.x, old.y)
                && new.rotation == old.rotation,
            "the plan did not rename {} as intended",
            old.describe()
        );
    }
    Ok(())
}

/// Re-read the written file and confirm every target holds the new name in
/// place. `Err` is a reason for an uncertain outcome.
fn read_back(
    path: &Path,
    candidate: &str,
    renamed: &BTreeSet<String>,
    new_name: &str,
) -> Result<Vec<PlacedLabel>, String> {
    committed_read_fault(CommittedRead::Reload).map_err(|error| error.to_string())?;
    let committed = read_consistent(path).map_err(|error| error.to_string())?;
    if committed != candidate {
        return Err("the file does not hold the planned bytes".to_owned());
    }
    let labels = locate_labels(&committed).map_err(|error| error.to_string())?;
    let targets: Vec<PlacedLabel> = labels
        .into_iter()
        .filter(|label| {
            label
                .uuid
                .as_ref()
                .is_some_and(|uuid| renamed.contains(uuid))
        })
        .collect();
    if targets.len() != renamed.len() || targets.iter().any(|label| label.text != new_name) {
        return Err(format!(
            "not every renamed label reads back as '{new_name}'"
        ));
    }
    Ok(targets)
}

/// What KiCad ERC will flag about the new name that the guard does not refuse.
fn warnings(after: &SheetNets, new_name: &str) -> Vec<String> {
    let mut warnings: Vec<String> = after
        .global_names(new_name)
        .into_iter()
        .map(|kind| {
            format!(
                "a {kind} named '{new_name}' is on this sheet; KiCad ERC flags a local label \
                 with the same name as a global label or power symbol"
            )
        })
        .collect();
    let normalized = analysis_net_name(new_name);
    let similar: BTreeSet<&str> = after
        .names()
        .into_iter()
        .filter(|name| *name != normalized && name.to_lowercase() == normalized.to_lowercase())
        .collect();
    warnings.extend(similar.into_iter().map(|name| {
        format!("'{name}' differs from '{new_name}' only in case; KiCad ERC flags similar labels")
    }));
    warnings
}
