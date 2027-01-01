//! `list_zones` and `delete_zone` (#37). Design and the choices behind it:
//! `docs/plans/issue-37-delete-zone.md`.
//!
//! Both sources are read as board text: the saved file, or the text KiCad gives
//! for the board it holds. KiCad's `Zone` message leaves the lock out, so it
//! cannot say which zones must stay. [`obstacle`] alone decides whether a zone
//! may go, so the list never offers a zone that the deletion refuses for its own
//! state.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

use konnect_ipc::client::{IpcOutcomeUnknown, KiCadIpcClient};
use konnect_ipc::gen::kiapi::common::types::DocumentSpecifier;
use konnect_ipc::gen::kiapi::common::ApiStatusCode;
use konnect_ipc::{is_transport_unreachable, ApiStatusError};
use konnect_sexp::board::{uuid_index, UuidIndexEntry};
use konnect_sexp::geometry::round6;
use konnect_sexp::writer::{
    apply_edits, find_balanced_block, find_block_with_leading_whitespace,
    find_direct_child_blocks_at, read_consistent, write_atomic_if_unchanged,
};
use konnect_sexp::{SexpEdit, SexpNode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::board_source::{self, BoardRead, BoardSource, FROM_IPC, FROM_SAVED_BOARD};
use super::live_board;
use super::pcb_board::{board_write_route, BoardWrite};
use super::pcb_rule_areas::{disallowed, Forbidden};
use super::pcb_saved_reads::{leading_tokens, parse_board};
use super::{get_path, invalid_arg, require_str, BoardAccess, ToolContext, ToolDef};
use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;

const LIVE_REVISION: &str = "live:";
pub(super) const SAVED_REVISION: &str = "saved:";

/// How long the readback waits while KiCad answers that it is busy, as it does
/// during a refill. The deletion itself is never sent twice.
const READBACK_BUSY_LIMIT: Duration = Duration::from_secs(30);
const READBACK_BUSY_PAUSE: Duration = Duration::from_millis(100);

const FILL_NOTE: &str =
    "Other zones keep the fill they had; nothing was refilled. Copper that was connected only \
     through this zone is now disconnected, and a lower-priority zone does not grow into the gap \
     until a refill. Refill the zones, then run DRC.";

pub(super) fn list_tool() -> ToolDef {
    tool!(
        "list_zones",
        "List the board's own zones: copper pours, rule areas (keepouts) and graphical zones, \
         each with its UUID, kind, name, net, layers, what a rule area forbids, priority, lock, the extent of its outline \
         vertices in mm, and the 'revision' delete_zone needs. 'delete_blocked' gives the reason \
         a zone cannot be deleted as it is, or null; it does not cover editor state. Teardrops, \
         which KiCad generates, are only counted. Zones inside footprints are not listed. Reads \
         the board open in KiCad and falls back to the saved file when no live KiCad holds it \
         ('board_source' selects; 'source' and 'source_evidence' say which was read).",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string", "description": "Path to the .kicad_pcb file" },
                "board_source": board_source::board_source_schema()
            },
            "required": ["board"]
        }),
        |args, ctx| async move { handle_list_zones(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

pub(super) fn delete_tool() -> ToolDef {
    tool!(
        "delete_zone",
        "Delete one zone or rule area by the UUID and revision list_zones reported. Refuses \
         without changing anything when the zone changed since, or when it is locked (itself \
         or through its group), a teardrop, or shares its UUID. With KiCad live on this board the zone is deleted there as one undo \
         step and its absence is read back; only when no live KiCad holds the board is the saved \
         file edited, with a warning, and the zone also leaves its group. Other zones are not \
         refilled: refill and run DRC afterwards.",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string", "description": "Path to the .kicad_pcb file" },
                "uuid": { "type": "string", "minLength": 1, "description": "UUID of the zone, from list_zones" },
                "expected_zone_revision": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The zone's 'revision' from list_zones. A revision read from the saved file does not match a live board, and the reverse."
                }
            },
            "required": ["board", "uuid", "expected_zone_revision"]
        }),
        |args, ctx| async move { handle_delete_zone(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

// ─── One zone, from either source ────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ZoneKind {
    Copper,
    RuleArea,
    Graphical,
    Teardrop,
    Unknown,
}

impl ZoneKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Copper => "copper",
            Self::RuleArea => "rule_area",
            Self::Graphical => "graphical",
            Self::Teardrop => "teardrop",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZoneLock {
    Unlocked,
    Locked,
    GroupLocked,
}

#[derive(Debug)]
pub(super) struct ZoneRecord {
    pub(super) uuid: Option<String>,
    /// Another item of the board has the same UUID.
    shares_uuid: bool,
    pub(super) kind: ZoneKind,
    name: String,
    net: Option<String>,
    pub(super) layers: Vec<String>,
    /// What a rule area forbids; `None` for every other zone.
    disallowed: Option<BTreeSet<Forbidden>>,
    priority: u64,
    lock: ZoneLock,
    vertices: Option<Extent>,
    revision: String,
}

impl ZoneRecord {
    pub(super) fn to_json(&self) -> Value {
        let disallowed = self
            .disallowed
            .as_ref()
            .map(|kinds| kinds.iter().map(|kind| kind.argument()).collect::<Vec<_>>());
        json!({
            "uuid": self.uuid,
            "kind": self.kind.as_str(),
            "name": self.name,
            "net": self.net,
            "layers": self.layers,
            "disallowed": disallowed,
            "priority": self.priority,
            "locked": self.lock != ZoneLock::Unlocked,
            "outline_points_bbox": self.vertices.map(Extent::to_json),
            "revision": self.revision,
        })
    }
}

/// The box around a set of points, in mm.
#[derive(Debug, Clone, Copy)]
struct Extent {
    min: (f64, f64),
    max: (f64, f64),
}

impl Extent {
    fn of(points: impl IntoIterator<Item = (f64, f64)>) -> Option<Self> {
        points
            .into_iter()
            .fold(None, |extent: Option<Self>, (x, y)| {
                let Extent { min, max } = extent.unwrap_or(Extent {
                    min: (x, y),
                    max: (x, y),
                });
                Some(Extent {
                    min: (min.0.min(x), min.1.min(y)),
                    max: (max.0.max(x), max.1.max(y)),
                })
            })
    }

    fn to_json(self) -> Value {
        json!({
            "x_min": round6(self.min.0), "y_min": round6(self.min.1),
            "x_max": round6(self.max.0), "y_max": round6(self.max.1),
        })
    }
}

/// Why `zone` cannot be deleted as it is.
fn obstacle(zone: &ZoneRecord) -> Option<&'static str> {
    if zone.uuid.is_none() {
        return Some("the zone has no UUID, so it cannot be named; delete it in KiCad");
    }
    if zone.shares_uuid {
        return Some("other items on the board share this UUID; delete the zone in KiCad");
    }
    match (zone.kind, zone.lock) {
        (ZoneKind::Teardrop, _) => Some(
            "this is a teardrop, which KiCad generates again; change the teardrop settings instead",
        ),
        (ZoneKind::Unknown, _) => Some("the zone names no layer, so its kind is unknown"),
        (_, ZoneLock::Locked) => Some("the zone is locked; unlock it in KiCad first"),
        (_, ZoneLock::GroupLocked) => {
            Some("the zone is in a locked group; unlock the group in KiCad first")
        }
        (_, ZoneLock::Unlocked) => None,
    }
}

/// The zone `uuid` names, provided it may be deleted and is unchanged since
/// `expected` was reported.
fn select(
    zones: &[ZoneRecord],
    uuid: &str,
    expected: &str,
    source: BoardSource,
) -> Result<usize, CallToolResult> {
    let (source_name, prefix) = match source {
        BoardSource::Live => ("live", LIVE_REVISION),
        _ => ("saved", SAVED_REVISION),
    };
    let stale = |reason: String| {
        CallToolResult::error_kind(
            ToolErrorKind::StaleTarget {
                target: uuid.to_string(),
                reason: reason.clone(),
            },
            format!(
                "No zone was deleted: {reason}. Call list_zones with \
                 board_source='{source_name}' and retry with what it reports."
            ),
        )
    };
    let Some(index) = zones
        .iter()
        .position(|zone| zone.uuid.as_deref() == Some(uuid))
    else {
        return Err(stale(format!(
            "the {source_name} board has no zone of its own with UUID '{uuid}'"
        )));
    };
    if let Some(reason) = obstacle(&zones[index]) {
        if zones[index].shares_uuid {
            return Err(CallToolResult::error_kind(
                ToolErrorKind::AmbiguousTarget {
                    target: format!("zone {uuid}"),
                    candidates: vec![uuid.to_string()],
                },
                format!("No zone was deleted: {reason}."),
            ));
        }
        return Err(CallToolResult::error_kind(
            ToolErrorKind::PlanBlocked {
                operation: "delete_zone".to_string(),
                reasons: vec![reason.to_string()],
            },
            format!("Zone '{uuid}' was not deleted: {reason}."),
        ));
    }
    if !expected.starts_with(prefix) {
        return Err(stale(format!(
            "the revision was not read from the {source_name} board, which is the one \
             delete_zone works on now"
        )));
    }
    if zones[index].revision != expected {
        return Err(stale("the zone changed after it was listed".to_string()));
    }
    Ok(index)
}

fn named(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

// ─── Live board ──────────────────────────────────────────────────────────────

fn live_zones(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
) -> anyhow::Result<Vec<ZoneRecord>> {
    Ok(BoardText::read_live(&client.document_text_in(document.clone())?)?.zones())
}

/// Whether the live gate words this failure of a mutation itself: KiCad refused
/// the request, or it did not arrive, or it arrived and was not answered.
pub(super) fn has_own_class(error: &anyhow::Error) -> bool {
    ApiStatusError::from_error(error).is_some()
        || error.downcast_ref::<IpcOutcomeUnknown>().is_some()
        || is_transport_unreachable(error)
}

/// What became of a live deletion. `Uncertain` has to be a value: an error out
/// of the live call is reported as "the board file was not modified".
enum LiveDeletion {
    Deleted(ZoneRecord),
    Refused(CallToolResult),
    Uncertain(String),
}

fn delete_live(
    client: &KiCadIpcClient,
    document: DocumentSpecifier,
    uuid: &str,
    expected: &str,
) -> anyhow::Result<LiveDeletion> {
    let mut zones = live_zones(client, &document)?;
    let index = match select(&zones, uuid, expected, BoardSource::Live) {
        Ok(index) => index,
        Err(refusal) => return Ok(LiveDeletion::Refused(refusal)),
    };
    if let Err(error) = client.delete_items_in(document.clone(), vec![uuid.to_string()]) {
        return if has_own_class(&error) {
            Err(error)
        } else {
            Ok(LiveDeletion::Uncertain(format!(
                "KiCad's answer to the deletion does not confirm it ({error:#})"
            )))
        };
    }
    let readback = read_when_ready(client, &document)
        .and_then(|text| Ok(BoardText::read_live(&text)?.zones()));
    Ok(match readback {
        Ok(remaining)
            if remaining
                .iter()
                .any(|zone| zone.uuid.as_deref() == Some(uuid)) =>
        {
            LiveDeletion::Uncertain("KiCad accepted the deletion but still lists the zone".into())
        }
        Ok(_) => LiveDeletion::Deleted(zones.swap_remove(index)),
        Err(error) => LiveDeletion::Uncertain(format!(
            "KiCad accepted the deletion, but the zones could not be read back ({error:#})"
        )),
    })
}

/// The live board's text after a mutation, once KiCad is no longer busy.
pub(super) fn read_when_ready(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
) -> anyhow::Result<String> {
    let deadline = Instant::now() + READBACK_BUSY_LIMIT;
    loop {
        match client.document_text_in(document.clone()) {
            Err(error)
                if Instant::now() < deadline
                    && ApiStatusError::from_error(&error)
                        .is_some_and(|status| status.code == ApiStatusCode::AsBusy as i32) =>
            {
                std::thread::sleep(READBACK_BUSY_PAUSE)
            }
            result => return result,
        }
    }
}

// ─── Board text ─────────────────────────────────────────────────────────────

/// A board's top-level lists, each with its byte range.
pub(super) struct BoardText<'a> {
    content: &'a str,
    revision_prefix: &'static str,
    tree: SexpNode,
    /// `(index among the root's children, byte range)` of every list child.
    lists: Vec<(usize, (usize, usize))>,
}

impl<'a> BoardText<'a> {
    pub(super) fn read(content: &'a str, revision_prefix: &'static str) -> Result<Self, String> {
        let tree = parse_board(content)?;
        let root = content.find('(').unwrap_or(0);
        let ranges = find_direct_child_blocks_at(content, root);
        let indexes: Vec<usize> = children(&tree)
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(node, SexpNode::List(_)))
            .map(|(index, _)| index)
            .collect();
        if indexes.len() != ranges.len() {
            return Err("the board's top-level items could not be located".to_string());
        }
        Ok(Self {
            content,
            revision_prefix,
            tree,
            lists: indexes.into_iter().zip(ranges).collect(),
        })
    }

    pub(super) fn read_live(content: &'a str) -> anyhow::Result<Self> {
        Self::read(content, LIVE_REVISION)
            .map_err(|reason| anyhow::anyhow!("KiCad's board text cannot be used: {reason}"))
    }

    pub(super) fn tree(&self) -> &SexpNode {
        &self.tree
    }

    /// The zones' nodes, in the order of [`Self::zones`].
    pub(super) fn zone_nodes(&self) -> impl Iterator<Item = &SexpNode> {
        self.with_head(&["zone"]).map(|(_, _, node)| node)
    }

    /// The text with `block` after the board's last item, in the board's own
    /// line endings, and the block's index among the root's children.
    pub(super) fn with_last_item(&self, block: &str) -> Result<(String, usize), String> {
        let (index, (_, end)) = self.lists.last().ok_or("the board is empty")?;
        let block = if self.content.contains("\r\n") {
            block.replace('\n', "\r\n")
        } else {
            block.to_string()
        };
        let edit = SexpEdit::insert(*end, block);
        Ok((apply_edits(self.content.to_string(), vec![edit]), index + 1))
    }

    pub(super) fn with_head<'s>(
        &'s self,
        heads: &'s [&str],
    ) -> impl Iterator<Item = (usize, (usize, usize), &'s SexpNode)> {
        self.lists
            .iter()
            .map(|(index, range)| (*index, *range, &children(&self.tree)[*index]))
            .filter(|(_, _, node)| node.head().is_some_and(|head| heads.contains(&head)))
    }

    pub(super) fn content(&self) -> &'a str {
        self.content
    }

    pub(super) fn revision_prefix(&self) -> &'static str {
        self.revision_prefix
    }

    /// Groups, and the generated items that hold members the same way.
    pub(super) fn groups(&self) -> impl Iterator<Item = (usize, (usize, usize), &SexpNode)> {
        self.with_head(&["group", "generated"])
    }

    pub(super) fn zones(&self) -> Vec<ZoneRecord> {
        let identities = uuid_index(&self.tree);
        let mut zones: Vec<ZoneRecord> = self
            .with_head(&["zone"])
            .map(|(_, (start, _), node)| {
                let uuid = identity(node).and_then(named);
                // KiCad also writes `(locked yes)` on the members of a locked group.
                let lock = if uuid.as_deref().is_some_and(|uuid| self.group_locks(uuid)) {
                    ZoneLock::GroupLocked
                } else if is_locked(node) {
                    ZoneLock::Locked
                } else {
                    ZoneLock::Unlocked
                };
                zone_record(node, uuid, lock, self.revision(start))
            })
            .collect();
        // The index covers `uuid` at any depth; older formats need the count.
        let mut seen: HashMap<String, usize> = HashMap::new();
        for uuid in zones.iter().filter_map(|zone| zone.uuid.clone()) {
            *seen.entry(uuid).or_default() += 1;
        }
        for zone in &mut zones {
            zone.shares_uuid = zone.uuid.as_ref().is_some_and(|uuid| {
                seen[uuid] > 1 || matches!(identities.get(uuid), Some(UuidIndexEntry::Ambiguous))
            });
        }
        zones
    }

    /// The hash of the zone at `start` without its fill, which KiCad computes
    /// again in the background: that is not an edit of the zone.
    fn revision(&self, start: usize) -> String {
        let mut hasher = Sha256::new();
        let mut from = start;
        for (child, end) in find_direct_child_blocks_at(self.content, start) {
            let text = &self.content[child..end];
            if text.starts_with("(filled_polygon") {
                hasher.update(self.content[from..child].trim_end());
                from = end;
            } else if text.starts_with("(fill yes") {
                hasher.update(&self.content[from..child + "(fill".len()]);
                from = child + "(fill yes".len();
            }
        }
        let end = find_balanced_block(self.content, start).map_or(from, |(_, end)| end);
        hasher.update(&self.content[from..end]);
        format!("{}{:x}", self.revision_prefix, hasher.finalize())
    }

    /// Whether a group holding `uuid`, directly or through other groups, is locked.
    fn group_locks(&self, uuid: &str) -> bool {
        let mut pending = vec![uuid];
        let mut seen = Vec::new();
        while let Some(member) = pending.pop() {
            if seen.contains(&member) {
                continue;
            }
            seen.push(member);
            for (_, _, group) in self.groups().filter(|(_, _, group)| holds(group, member)) {
                if is_locked(group) {
                    return true;
                }
                pending.extend(identity(group));
            }
        }
        false
    }

    /// What happens to the groups when the items that `gone` accepts leave.
    pub(super) fn groups_without(&self, gone: &dyn Fn(&str) -> bool) -> GroupsLeft {
        let mut result = GroupsLeft::default();
        for (index, (start, _), group) in self.groups() {
            if !members(group).iter().filter_map(SexpNode::as_str).any(gone) {
                continue;
            }
            let remaining = without_members(group, gone);
            result.left.push(json!({
                "name": group.get(1).and_then(SexpNode::as_str),
                "uuid": identity(group),
                "now_empty": members(&remaining).is_empty(),
            }));
            result.edits.extend(member_edits(self.content, start, gone));
            result.replaced.insert(index, remaining);
        }
        result
    }

    /// The board text without the `position`-th zone, and the groups it left.
    fn without_zone(&self, position: usize, uuid: &str) -> Result<(String, Vec<Value>), String> {
        let (zone_index, (start, _), _) = self
            .with_head(&["zone"])
            .nth(position)
            .ok_or("the zone is not in the file")?;
        let (start, end) = find_block_with_leading_whitespace(self.content, start)
            .ok_or("the zone's end could not be found")?;
        let GroupsLeft {
            mut edits,
            replaced,
            left,
        } = self.groups_without(&|member| member == uuid);
        edits.push(SexpEdit::delete(start, end));

        let updated = apply_edits(self.content.to_string(), edits);
        let expected = children(&self.tree)
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != zone_index)
            .map(|(index, node)| replaced.get(&index).unwrap_or(node));
        if !children(&parse_board(&updated)?).iter().eq(expected) {
            return Err("the planned text would change more than the zone".to_string());
        }
        Ok((updated, left))
    }
}

/// The groups that lose a member: the edits of the text, each group as it will
/// be by its index among the root's children, and what the response says.
#[derive(Default)]
pub(super) struct GroupsLeft {
    pub(super) edits: Vec<SexpEdit>,
    pub(super) replaced: HashMap<usize, SexpNode>,
    pub(super) left: Vec<Value>,
}

pub(super) fn children(node: &SexpNode) -> &[SexpNode] {
    node.children().unwrap_or(&[])
}

/// `uuid`, or the names older formats gave it.
pub(super) fn identity(node: &SexpNode) -> Option<&str> {
    ["uuid", "tstamp", "id"]
        .iter()
        .find_map(|tag| node.find_str(tag))
}

/// Only an absent lock or `(locked no)` is unlocked. Older formats write a bare
/// `locked`.
pub(super) fn is_locked(node: &SexpNode) -> bool {
    children(node).iter().any(|child| match child {
        SexpNode::Atom(word) => word == "locked",
        SexpNode::List(_) => {
            child.head() == Some("locked") && child.get(1).and_then(SexpNode::as_str) != Some("no")
        }
        SexpNode::Str(_) => false,
    })
}

pub(super) fn members(group: &SexpNode) -> &[SexpNode] {
    group
        .find("members")
        .and_then(|members| children(members).get(1..))
        .unwrap_or(&[])
}

fn holds(group: &SexpNode, uuid: &str) -> bool {
    members(group)
        .iter()
        .any(|member| member.as_str() == Some(uuid))
}

fn without_members(group: &SexpNode, gone: &dyn Fn(&str) -> bool) -> SexpNode {
    SexpNode::List(
        children(group)
            .iter()
            .map(|child| match child {
                SexpNode::List(items) if child.head() == Some("members") => SexpNode::List(
                    items
                        .iter()
                        .filter(|item| !item.as_str().is_some_and(gone))
                        .cloned()
                        .collect(),
                ),
                other => other.clone(),
            })
            .collect(),
    )
}

/// Deletions of the members that `gone` accepts, each with the whitespace before
/// it, from the `(members …)` of the group that starts at `group`.
fn member_edits(content: &str, group: usize, gone: &dyn Fn(&str) -> bool) -> Vec<SexpEdit> {
    find_direct_child_blocks_at(content, group)
        .into_iter()
        .map(|(start, end)| (start, leading_tokens(&content[start..end], usize::MAX)))
        .filter(|(start, tokens)| {
            tokens
                .first()
                .is_some_and(|(from, to)| &content[start + from..start + to] == "members")
        })
        .flat_map(|(start, tokens)| {
            tokens
                .windows(2)
                .filter(|pair| {
                    gone(content[start + pair[1].0..start + pair[1].1].trim_matches('"'))
                })
                .map(|pair| SexpEdit::delete(start + pair[0].1, start + pair[1].1))
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(super) fn zone_layers(zone: &SexpNode) -> Vec<String> {
    ["layers", "layer"]
        .iter()
        .find_map(|tag| zone.find(tag))
        .map(|layers| {
            children(layers)
                .iter()
                .skip(1)
                .filter_map(SexpNode::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn zone_record(
    node: &SexpNode,
    uuid: Option<String>,
    lock: ZoneLock,
    revision: String,
) -> ZoneRecord {
    let layers = zone_layers(node);
    let kind = if layers.is_empty() {
        ZoneKind::Unknown
    } else if node.find("keepout").is_some() {
        ZoneKind::RuleArea
    } else if node
        .find("attr")
        .is_some_and(|attr| attr.find("teardrop").is_some())
    {
        ZoneKind::Teardrop
    } else if layers.iter().any(|layer| layer.ends_with(".Cu")) {
        ZoneKind::Copper
    } else {
        ZoneKind::Graphical
    };
    let net = node
        .find_str("net_name")
        .or_else(|| node.find("net").and_then(konnect_sexp::net::net_name));
    ZoneRecord {
        uuid,
        shares_uuid: false,
        kind,
        name: node.find_str("name").unwrap_or_default().to_string(),
        net: net.filter(|_| kind == ZoneKind::Copper).and_then(named),
        layers,
        disallowed: disallowed(node),
        priority: node
            .find_str("priority")
            .and_then(|priority| priority.parse().ok())
            .unwrap_or(0),
        lock,
        vertices: outline_vertices(node),
        revision,
    }
}

/// `None` unless every vertex can be read.
fn outline_vertices(zone: &SexpNode) -> Option<Extent> {
    let point = |node: &SexpNode| Some((node.get_f64(1)?, node.get_f64(2)?));
    let mut points = Vec::new();
    for polygon in zone.find_all("polygon") {
        for node in children(polygon.find("pts")?).iter().skip(1) {
            match node.head()? {
                "xy" => points.push(point(node)?),
                "arc" => {
                    for tag in ["start", "mid", "end"] {
                        points.push(point(node.find(tag)?)?);
                    }
                }
                _ => return None,
            }
        }
    }
    Extent::of(points)
}

// ─── Handlers ────────────────────────────────────────────────────────────────

async fn handle_list_zones(args: &Value, ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };
    let read = board_source::read_board(ctx, &board, source, "zone list", |client, document| {
        live_zones(client, &document)
    })
    .await?;
    let (zones, legacy, origin, evidence) = match read {
        BoardRead::Refused(refusal) => return Ok(refusal),
        BoardRead::Live(zones) => (zones, "ipc", FROM_IPC, board_source::live_evidence()),
        BoardRead::Saved(why) => {
            let content = read_consistent(&board)?;
            match BoardText::read(&content, SAVED_REVISION) {
                Ok(items) => (items.zones(), "file", FROM_SAVED_BOARD, why.evidence()),
                Err(reason) => return Ok(unusable_board(&board, &reason)),
            }
        }
    };
    let listed: Vec<Value> = zones
        .iter()
        .filter(|zone| zone.kind != ZoneKind::Teardrop)
        .map(|zone| {
            let mut entry = zone.to_json();
            entry["delete_blocked"] = json!(obstacle(zone));
            entry
        })
        .collect();
    let mut body = json!({
        "count": listed.len(),
        "teardrop_count": zones.len() - listed.len(),
        "zones": listed,
        "source": legacy,
    });
    board_source::provenance(&mut body, json!({ "zones": origin }), evidence);
    Ok(CallToolResult::json(&body))
}

async fn handle_delete_zone(args: &Value, ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    if board.extension().and_then(|extension| extension.to_str()) != Some("kicad_pcb") {
        return Ok(invalid_arg("board", "must name a .kicad_pcb file"));
    }
    let (uuid, expected) = match (
        required_text(args, "uuid"),
        required_text(args, "expected_zone_revision"),
    ) {
        (Ok(uuid), Ok(expected)) => (uuid, expected),
        (Err(refusal), _) | (_, Err(refusal)) => return Ok(refusal),
    };

    let (live_uuid, live_expected) = (uuid.clone(), expected.clone());
    let observed = live_board::observe(ctx, &board, move |client, document| {
        delete_live(client, document, &live_uuid, &live_expected)
    })
    .await?;
    let reason = match board_write_route(&board, "zone deletion", observed) {
        BoardWrite::Refused(refusal) => return Ok(refusal),
        BoardWrite::Ipc(LiveDeletion::Refused(refusal)) => return Ok(refusal),
        BoardWrite::Ipc(LiveDeletion::Uncertain(reason)) => {
            return Ok(uncertain_deletion(&board, &uuid, &reason))
        }
        BoardWrite::Ipc(LiveDeletion::Deleted(zone)) => {
            let mut body = deletion_body(&zone);
            body["source"] = json!("ipc");
            return Ok(CallToolResult::json(&body));
        }
        BoardWrite::File(reason) => reason,
    };

    let content = read_consistent(&board)?;
    let items = match BoardText::read(&content, SAVED_REVISION) {
        Ok(items) => items,
        Err(reason) => return Ok(unusable_board(&board, &reason)),
    };
    let zones = items.zones();
    let index = match select(&zones, &uuid, &expected, BoardSource::Saved) {
        Ok(index) => index,
        Err(refusal) => return Ok(refusal),
    };
    let (updated, groups) = match items.without_zone(index, &uuid) {
        Ok(plan) => plan,
        Err(reason) => return Ok(unusable_board(&board, &reason)),
    };
    write_atomic_if_unchanged(&board, &content, &updated)?;

    let mut body = deletion_body(&zones[index]);
    body["removed_from_groups"] = json!(groups);
    body["source"] = json!("file");
    body["fallback_reason"] = reason.evidence();
    body["warning"] = json!(reason.warning());
    Ok(CallToolResult::json(&body))
}

fn required_text(args: &Value, key: &str) -> Result<String, CallToolResult> {
    match require_str(args, key)? {
        "" => Err(invalid_arg(key, "must not be empty; list_zones reports it")),
        text => Ok(text.to_string()),
    }
}

fn deletion_body(zone: &ZoneRecord) -> Value {
    json!({
        "deleted_uuid": zone.uuid,
        "deleted_type": "zone",
        "zone": zone.to_json(),
        "postcondition": "absent_from_zone_readback",
        "fill_note": FILL_NOTE,
    })
}

pub(super) fn unusable_board(board: &Path, reason: &str) -> CallToolResult {
    invalid_arg(
        "board",
        &format!(
            "'{}' cannot be used: {reason}. Nothing was written",
            board.display()
        ),
    )
}

fn uncertain_deletion(board: &Path, uuid: &str, reason: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::MutationOutcomeUncertain {
            operation: "delete_zone".to_string(),
            path: board.display().to_string(),
            reason: reason.to_string(),
        },
        format!(
            "Zone '{uuid}' may have been deleted in KiCad: {reason}. Call list_zones with \
             board_source='live' before retrying."
        ),
    )
}
