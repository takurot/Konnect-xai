//! `list_tracks_and_vias` (#37), and the reader it shares with
//! `edit_tracks_and_vias`. Design: `docs/plans/issue-37-bulk-tracks-vias.md`.
//!
//! Like the zones, routing is read as board text from either source, so one
//! function decides what may be edited for the list and for the edit.

use std::collections::{BTreeSet, HashMap, HashSet};

use konnect_sexp::geometry::round6;
use konnect_sexp::net::{names_nets_in_place, net_id, net_name};
use konnect_sexp::writer::read_consistent;
use konnect_sexp::SexpNode;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::board_source::{self, BoardRead, BoardSource, FROM_IPC, FROM_SAVED_BOARD};
use super::pcb_saved_reads::collect_net_names;
use super::pcb_zones::{
    children, identity, is_locked, members, unusable_board, BoardText, SAVED_REVISION,
};
use super::{get_path, invalid_arg, BoardAccess, ToolContext, ToolDef};
use crate::mcp::protocol::CallToolResult;
use crate::tool;

const HEADS: [&str; 3] = ["segment", "arc", "via"];
const DEFAULT_LIMIT: u64 = 500;
const MAX_LIMIT: u64 = 5000;

pub(super) fn list_tool() -> ToolDef {
    tool!(
        "list_tracks_and_vias",
        "List the board's track segments, arcs and vias, each with its UUID, type, net, geometry \
         in mm and lock, and the 'routing_revision' that edit_tracks_and_vias needs. \
         'edit_blocked' gives the reason an item cannot be edited, or null. Filter by net, layer \
         and type; a via is on each layer that KiCad names for it, its first and last. When \
         'truncated' is true, 'matched' items fit the filter and only 'count' are listed: raise \
         'limit' or filter more. Reads the board open in KiCad and falls back to the saved file \
         when no live KiCad holds it ('board_source' selects; 'source' and 'source_evidence' say \
         which was read).",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string", "description": "Path to the .kicad_pcb file" },
                "net_name": { "type": "string", "description": "Only items of this net; '' for items without one" },
                "layer": { "type": "string", "description": "Only items on this layer (e.g. 'F.Cu')" },
                "type": { "type": "string", "enum": HEADS },
                "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "default": DEFAULT_LIMIT },
                "board_source": board_source::board_source_schema()
            },
            "required": ["board"]
        }),
        |args, ctx| async move { handle_list(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

// ─── Nets ────────────────────────────────────────────────────────────────────

/// The nets of a board, in whichever form its format names them on copper.
pub(super) struct Nets {
    names: BTreeSet<String>,
    /// Number to name, before KiCad 10.
    declared: HashMap<String, String>,
    in_place: bool,
}

impl Nets {
    pub(super) fn of(tree: &SexpNode) -> Self {
        let declared: HashMap<String, String> = tree
            .find_all("net")
            .into_iter()
            .filter_map(|node| Some((net_id(node)?.to_string(), net_name(node)?.to_string())))
            .collect();
        let mut names = BTreeSet::new();
        collect_net_names(tree, &mut names);
        Self {
            names,
            declared,
            in_place: names_nets_in_place(tree),
        }
    }

    /// The net of a routing item, empty without one. `None` when its clause
    /// gives no name or is not the only one.
    pub(super) fn of_item(&self, item: &SexpNode) -> Option<String> {
        match item.find_all("net").as_slice() {
            [] => Some(String::new()),
            [net] => match (net_name(net), net_id(net)) {
                (Some(name), _) => Some(name.to_string()),
                (None, Some("0")) => Some(String::new()),
                (None, Some(id)) => self.declared.get(id).cloned(),
                (None, None) => None,
            },
            _ => None,
        }
    }

    /// The clause that puts copper on `name`, or `None` if the board has no such net.
    pub(super) fn clause(&self, name: &str) -> Option<String> {
        if self.in_place {
            return self
                .names
                .contains(name)
                .then(|| format!("(net {})", konnect_sexp::quoted(name)));
        }
        self.declared
            .iter()
            .find(|(_, declared)| !name.is_empty() && *declared == name)
            .map(|(id, _)| format!("(net {id})"))
    }
}

// ─── Items ───────────────────────────────────────────────────────────────────

/// Why an item cannot be edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Obstacle {
    SharedUuid,
    Blocked(&'static str),
}

impl Obstacle {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::SharedUuid => "other items on the board share this UUID; edit it in KiCad",
            Self::Blocked(reason) => reason,
        }
    }
}

/// One top-level segment, arc or via.
pub(super) struct RoutingItem<'b> {
    pub(super) node: &'b SexpNode,
    /// Where its text starts.
    pub(super) start: usize,
    pub(super) uuid: Option<&'b str>,
    pub(super) net: Option<String>,
    locked: bool,
    pub(super) obstacle: Option<Obstacle>,
}

pub(super) fn is_routing(node: &SexpNode) -> bool {
    node.head().is_some_and(|head| HEADS.contains(&head))
}

pub(super) fn routing_items<'b>(board: &'b BoardText, nets: &Nets) -> Vec<RoutingItem<'b>> {
    let locked_members = members_below(board, is_locked);
    let generated_members = members_below(board, |group| group.head() == Some("generated"));
    let mut uses = HashMap::new();
    count_ids(board.tree(), &mut uses);
    board
        .with_head(&HEADS)
        .map(|(_, (start, _), node)| {
            let uuid = identity(node).filter(|uuid| !uuid.is_empty());
            let in_locked_group = uuid.is_some_and(|uuid| locked_members.contains(uuid));
            let locked = in_locked_group || is_locked(node);
            let obstacle = match uuid {
                None => Some(Obstacle::Blocked(
                    "it has no UUID, so it cannot be named; edit it in KiCad",
                )),
                Some(uuid) if uses[uuid] > 1 => Some(Obstacle::SharedUuid),
                Some(_) if in_locked_group => Some(Obstacle::Blocked(
                    "it is in a locked group; unlock the group in KiCad first",
                )),
                Some(_) if locked => {
                    Some(Obstacle::Blocked("it is locked; unlock it in KiCad first"))
                }
                Some(uuid) if generated_members.contains(uuid) => Some(Obstacle::Blocked(
                    "it belongs to a tuning pattern, which KiCad generates; edit the pattern in KiCad",
                )),
                Some(_) => None,
            };
            RoutingItem {
                node,
                start,
                uuid,
                net: nets.of_item(node),
                locked,
                obstacle,
            }
        })
        .collect()
}

/// How many items at any depth have each `uuid`, or `tstamp` in older formats.
fn count_ids<'b>(node: &'b SexpNode, uses: &mut HashMap<&'b str, usize>) {
    if let Some(id) = identity(node) {
        *uses.entry(id).or_default() += 1;
    }
    for child in node.children().unwrap_or_default() {
        count_ids(child, uses);
    }
}

/// Every item in a group that `top` accepts, directly or through other groups.
pub(super) fn members_below<'b>(
    board: &'b BoardText,
    top: impl Fn(&SexpNode) -> bool,
) -> HashSet<&'b str> {
    let groups: Vec<&SexpNode> = board.groups().map(|(_, _, group)| group).collect();
    let by_id: HashMap<&str, &SexpNode> = groups
        .iter()
        .filter_map(|group| Some((identity(group)?, *group)))
        .collect();
    let mut pending: Vec<&SexpNode> = groups.into_iter().filter(|group| top(group)).collect();
    let mut found = HashSet::new();
    while let Some(group) = pending.pop() {
        for member in members(group).iter().filter_map(SexpNode::as_str) {
            if found.insert(member) {
                pending.extend(by_id.get(member));
            }
        }
    }
    found
}

/// The hash of the text of all routing, in the order of the board, and of the
/// net table that gives the names of its nets on older boards.
pub(super) fn routing_revision(board: &BoardText) -> String {
    let mut hasher = Sha256::new();
    for (_, (start, end), _) in board.with_head(&["net"]).chain(board.with_head(&HEADS)) {
        hasher.update(&board.content()[start..end]);
        hasher.update([0]);
    }
    format!("{}{:x}", board.revision_prefix(), hasher.finalize())
}

/// The layers of an item: two for a track with a solder mask opening.
pub(super) fn item_layers(node: &SexpNode) -> Vec<&str> {
    ["layers", "layer"]
        .iter()
        .find_map(|tag| node.find(tag))
        .map(|layers| {
            children(layers)[1..]
                .iter()
                .filter_map(SexpNode::as_str)
                .collect()
        })
        .unwrap_or_default()
}

/// KiCad writes the type of a via that is not a through via as a bare word.
pub(super) fn via_type(via: &SexpNode) -> &str {
    match via.get(1) {
        Some(SexpNode::Atom(word)) if word != "locked" => word,
        _ => "through",
    }
}

fn item_json(item: &RoutingItem) -> Value {
    let node = item.node;
    let mm = |tag: &str, index: usize| node.find(tag)?.get_f64(index).map(round6);
    let mut entry = json!({
        "uuid": item.uuid,
        "type": node.head(),
        "net": item.net,
        "locked": item.locked,
        "edit_blocked": item.obstacle.map(Obstacle::reason),
    });
    if node.head() == Some("via") {
        entry["via_type"] = json!(via_type(node));
        entry["layers"] = json!(item_layers(node));
        entry["x"] = json!(mm("at", 1));
        entry["y"] = json!(mm("at", 2));
        entry["pad_size"] = json!(mm("size", 1));
        entry["drill"] = json!(mm("drill", 1));
        return entry;
    }
    entry["layer"] = json!(item_layers(node).first());
    entry["width"] = json!(mm("width", 1));
    for (key, tag, index) in [
        ("x1", "start", 1),
        ("y1", "start", 2),
        ("x2", "end", 1),
        ("y2", "end", 2),
    ] {
        entry[key] = json!(mm(tag, index));
    }
    if node.head() == Some("arc") {
        entry["mid"] = json!({ "x": mm("mid", 1), "y": mm("mid", 2) });
    }
    entry
}

// ─── List ────────────────────────────────────────────────────────────────────

struct Filter {
    net: Option<String>,
    layer: Option<String>,
    kind: Option<String>,
    limit: usize,
}

impl Filter {
    fn from_args(args: &Value) -> Result<Self, CallToolResult> {
        let (net, layer) = super::pcb_routing::trace_filters(args)?;
        let kind = match args.get("type") {
            None | Some(Value::Null) => None,
            Some(Value::String(kind)) if HEADS.contains(&kind.as_str()) => Some(kind.clone()),
            Some(_) => {
                let reason = format!("must be one of {}", HEADS.join(", "));
                return Err(invalid_arg("type", &reason));
            }
        };
        let limit = match args.get("limit") {
            None | Some(Value::Null) => DEFAULT_LIMIT,
            Some(limit) => limit
                .as_u64()
                .filter(|limit| (1..=MAX_LIMIT).contains(limit))
                .ok_or_else(|| {
                    let reason = format!("must be a whole number from 1 to {MAX_LIMIT}");
                    invalid_arg("limit", &reason)
                })?,
        };
        Ok(Self {
            net,
            layer,
            kind,
            limit: limit as usize,
        })
    }

    fn accepts(&self, item: &RoutingItem) -> bool {
        let is = |wanted: &Option<String>, value: Option<&str>| {
            wanted.is_none() || wanted.as_deref() == value
        };
        is(&self.net, item.net.as_deref())
            && is(&self.kind, item.node.head())
            && self
                .layer
                .as_deref()
                .is_none_or(|layer| item_layers(item.node).contains(&layer))
    }
}

fn listing(board: &BoardText, filter: &Filter) -> Value {
    let items = routing_items(board, &Nets::of(board.tree()));
    let matched: Vec<&RoutingItem> = items.iter().filter(|item| filter.accepts(item)).collect();
    let listed: Vec<Value> = matched
        .iter()
        .take(filter.limit)
        .map(|item| item_json(item))
        .collect();
    json!({
        "routing_revision": routing_revision(board),
        "matched": matched.len(),
        "count": listed.len(),
        "truncated": listed.len() < matched.len(),
        "items": listed,
    })
}

async fn handle_list(args: &Value, ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };
    let filter = match Filter::from_args(args) {
        Ok(filter) => std::sync::Arc::new(filter),
        Err(refusal) => return Ok(refusal),
    };
    let live_filter = filter.clone();
    let read = board_source::read_board(
        ctx,
        &board,
        source,
        "track and via list",
        move |client, document| {
            let text = client.document_text_in(document)?;
            Ok(listing(&BoardText::read_live(&text)?, &live_filter))
        },
    )
    .await?;
    let (mut body, legacy, origin, evidence) = match read {
        BoardRead::Refused(refusal) => return Ok(refusal),
        BoardRead::Live(body) => (body, "ipc", FROM_IPC, board_source::live_evidence()),
        BoardRead::Saved(why) => {
            let content = read_consistent(&board)?;
            match BoardText::read(&content, SAVED_REVISION) {
                Ok(text) => (
                    listing(&text, &filter),
                    "file",
                    FROM_SAVED_BOARD,
                    why.evidence(),
                ),
                Err(reason) => return Ok(unusable_board(&board, &reason)),
            }
        }
    };
    body["source"] = json!(legacy);
    board_source::provenance(&mut body, json!({ "items": origin }), evidence);
    Ok(CallToolResult::json(&body))
}
