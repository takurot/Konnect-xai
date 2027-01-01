//! `edit_tracks_and_vias` (#37): add, delete and re-net many tracks and vias in
//! one transaction. Design: `docs/plans/issue-37-bulk-tracks-vias.md`.
//!
//! [`Request::plan`] checks a request against the text of a board, and
//! [`differences`] checks the board afterwards. The closed file and the live
//! board (`routing_edit_live.rs`) share both.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use konnect_sexp::geometry::fmt_mm;
use konnect_sexp::writer::{
    apply_edits, find_block_with_leading_whitespace, find_direct_child_blocks_at, read_consistent,
    write_atomic_if_unchanged,
};
use konnect_sexp::{SexpEdit, SexpNode};
use serde_json::{json, Map, Value};

use super::board_source::BoardSource;
use super::pcb_board::{board_write_route, BoardWrite};
use super::pcb_rule_areas::{copper_layers, to_mm, to_nm, FIRST_UUID_FORMAT, OLDEST_FORMAT};
use super::pcb_zones::{
    children, identity, is_locked, members, unusable_board, BoardText, GroupsLeft, SAVED_REVISION,
};
use super::routing_edit_live::{edit_live, LiveOutcome};
use super::routing_items::{
    is_routing, item_layers, routing_items, routing_revision, via_type, Nets, Obstacle, RoutingItem,
};
use super::{
    checked_board_mm, get_path, invalid_arg, live_board, require_str, BoardAccess, ToolContext,
    ToolDef,
};
use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;

pub(super) const OPERATION: &str = "edit_tracks_and_vias";
const MAX_ITEMS: usize = 2000;
/// How many items a message names before it only counts them.
const NAMED_IN_MESSAGE: usize = 10;

const TOP_KEYS: [&str; 6] = [
    "board",
    "expected_routing_revision",
    "add_tracks",
    "add_vias",
    "delete",
    "set_net",
];
const TRACK_KEYS: [&str; 7] = ["net_name", "layer", "width", "x1", "y1", "x2", "y2"];
const VIA_KEYS: [&str; 5] = ["net_name", "x", "y", "pad_size", "drill"];
const SET_NET_KEYS: [&str; 2] = ["net_name", "uuids"];

const NOTE: &str =
    "Nothing was checked for clearance, and no zone was refilled: refill the zones, \
     then run DRC.";
const PAD_NET_WARNING: &str =
    "KiCad has not checked the new nets: it can put copper that is connected to a pad, also through \
     other copper, back on the net of that pad at its next edit. To move a pad as well, use edit_component with pad and net.";
const TEARDROP_WARNING: &str =
    "The teardrops in the file were not rebuilt; rebuild them in KiCad if they belong to an edited \
     item.";

pub(super) fn edit_tool() -> ToolDef {
    let number = || json!({ "type": "number" });
    let text = || json!({ "type": "string" });
    tool!(
        "edit_tracks_and_vias",
        "Add, delete and re-net up to 2000 tracks and vias in one transaction: either all of it \
         is done or the call is an error. This is also how to delete a via or an arc. 'delete' \
         and 'set_net' take UUIDs from list_tracks_and_vias; locked items and tuning patterns \
         are refused. Added vias are through vias, and nets must exist on the board. An added \
         item that is already there is reported, not repeated. With KiCad (10.0.8 or newer) live \
         on this board the edit is one undo step there, and the board is read back: if KiCad \
         moves copper back to the net of a connected pad, the edit is reversed and refused, \
         or reported as uncertain if it deleted a member of a group. \
         Only when no live KiCad holds the board is the saved file edited, with a warning. \
         Clearance is not checked: refill the zones and run DRC afterwards.",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string", "description": "Path to the .kicad_pcb file" },
                "expected_routing_revision": {
                    "type": "string",
                    "minLength": 1,
                    "description": "'routing_revision' from list_tracks_and_vias or from the last edit. One read from the saved file does not match a live board, and the reverse."
                },
                "add_tracks": {
                    "type": "array",
                    "description": "Straight segments, in mm",
                    "items": {
                        "type": "object",
                        "properties": {
                            "net_name": text(), "layer": { "type": "string", "description": "Copper layer (e.g. 'F.Cu')" },
                            "width": number(), "x1": number(), "y1": number(), "x2": number(), "y2": number()
                        },
                        "required": TRACK_KEYS,
                        "additionalProperties": false
                    }
                },
                "add_vias": {
                    "type": "array",
                    "description": "Through vias, in mm",
                    "items": {
                        "type": "object",
                        "properties": {
                            "net_name": text(), "x": number(), "y": number(),
                            "pad_size": { "type": "number", "description": "Via pad diameter" },
                            "drill": { "type": "number", "description": "Drill diameter" }
                        },
                        "required": VIA_KEYS,
                        "additionalProperties": false
                    }
                },
                "delete": {
                    "type": "array",
                    "description": "UUIDs of segments, arcs and vias to delete",
                    "items": text()
                },
                "set_net": {
                    "type": "array",
                    "description": "Items to move to another net",
                    "items": {
                        "type": "object",
                        "properties": {
                            "net_name": text(),
                            "uuids": { "type": "array", "minItems": 1, "items": text() }
                        },
                        "required": SET_NET_KEYS,
                        "additionalProperties": false
                    }
                }
            },
            "required": ["board", "expected_routing_revision"],
            "additionalProperties": false
        }),
        |args, ctx| async move { handle_edit(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

// ─── New items ───────────────────────────────────────────────────────────────

/// A point in whole nanometres, KiCad's own unit.
type Point = (i64, i64);

/// What can be added: a straight segment or a through via.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Shape {
    Track {
        layer: String,
        width: i64,
        from: Point,
        to: Point,
    },
    Via {
        at: Point,
        size: i64,
        drill: i64,
    },
}

impl Shape {
    /// `None` for an item that no request describes.
    fn from_node(node: &SexpNode) -> Option<Self> {
        let point = |tag: &str| {
            let point = node.find(tag)?;
            Some((to_nm(point.get_f64(1)?), to_nm(point.get_f64(2)?)))
        };
        match node.head()? {
            "segment" => Some(Self::Track {
                layer: item_layers(node).first()?.to_string(),
                width: to_nm(node.find_f64("width")?),
                from: point("start")?,
                to: point("end")?,
            }),
            "via" if via_type(node) == "through" => Some(Self::Via {
                at: point("at")?,
                size: to_nm(node.find_f64("size")?),
                drill: to_nm(node.find_f64("drill")?),
            }),
            _ => None,
        }
    }

    /// The same shape for a track drawn in either direction.
    fn undirected(self) -> Self {
        match self {
            Self::Track {
                layer,
                width,
                from,
                to,
            } => Self::Track {
                layer,
                width,
                from: from.min(to),
                to: from.max(to),
            },
            via => via,
        }
    }

    /// The block in KiCad's layout.
    fn to_sexp(&self, net_clause: &str, identity: &str, uuid: &str) -> String {
        let mm = |nm: i64| fmt_mm(to_mm(nm));
        let at = |tag: &str, (x, y): Point| format!("\n\t\t({tag} {} {})", mm(x), mm(y));
        let (head, body) = match self {
            Self::Track {
                layer,
                width,
                from,
                to,
            } => (
                "segment",
                format!(
                    "{}{}\n\t\t(width {})\n\t\t(layer {})",
                    at("start", *from),
                    at("end", *to),
                    mm(*width),
                    konnect_sexp::quoted(layer)
                ),
            ),
            Self::Via {
                at: position,
                size,
                drill,
            } => (
                "via",
                format!(
                    "{}\n\t\t(size {})\n\t\t(drill {})\n\t\t(layers \"F.Cu\" \"B.Cu\")",
                    at("at", *position),
                    mm(*size),
                    mm(*drill)
                ),
            ),
        };
        format!("\n\t({head}{body}\n\t\t{net_clause}\n\t\t({identity} \"{uuid}\")\n\t)")
    }
}

#[derive(Debug, Clone)]
pub(super) struct NewItem {
    pub(super) net: String,
    pub(super) shape: Shape,
}

// ─── Request ─────────────────────────────────────────────────────────────────

/// A value with the argument it came from, as in `add_tracks[3]`.
#[derive(Debug, Clone)]
struct Given<T> {
    field: String,
    value: T,
}

#[derive(Debug, Clone)]
struct NetChange {
    net: String,
    uuids: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct Request {
    expected_revision: String,
    /// Tracks first, then vias.
    adds: Vec<Given<NewItem>>,
    deletes: Vec<String>,
    nets: Vec<Given<NetChange>>,
}

/// One object of a list, whose keys are all known.
struct Entry<'a> {
    field: String,
    values: &'a Map<String, Value>,
}

impl<'a> Entry<'a> {
    fn read(field: String, value: &'a Value, keys: &[&str]) -> Result<Self, CallToolResult> {
        let values = value
            .as_object()
            .ok_or_else(|| invalid_arg(&field, "must be an object"))?;
        known_keys(values, keys, &format!("{field}."))?;
        Ok(Self { field, values })
    }

    fn at(&self, key: &str) -> String {
        format!("{}.{key}", self.field)
    }

    fn text(&self, key: &str) -> Result<String, CallToolResult> {
        match self.values.get(key) {
            Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
            _ => Err(invalid_arg(
                &self.at(key),
                "must be a string that is not empty",
            )),
        }
    }

    /// A length or coordinate as it will be stored.
    fn nm(&self, key: &str) -> Result<i64, CallToolResult> {
        let value = self.values.get(key).and_then(Value::as_f64);
        let value = value.ok_or_else(|| invalid_arg(&self.at(key), "must be a number, in mm"))?;
        checked_board_mm(value, &self.at(key)).map(to_nm)
    }

    fn positive_nm(&self, key: &str) -> Result<i64, CallToolResult> {
        match self.nm(key)? {
            nm if nm > 0 => Ok(nm),
            _ => Err(invalid_arg(
                &self.at(key),
                "must be greater than zero after rounding to a nanometre",
            )),
        }
    }

    fn track(&self) -> Result<NewItem, CallToolResult> {
        let (from, to) = (
            (self.nm("x1")?, self.nm("y1")?),
            (self.nm("x2")?, self.nm("y2")?),
        );
        if from == to {
            return Err(invalid_arg(&self.field, "the track has no length"));
        }
        Ok(NewItem {
            net: self.text("net_name")?,
            shape: Shape::Track {
                layer: self.text("layer")?,
                width: self.positive_nm("width")?,
                from,
                to,
            },
        })
    }

    fn via(&self) -> Result<NewItem, CallToolResult> {
        let (size, drill) = (self.positive_nm("pad_size")?, self.positive_nm("drill")?);
        if drill >= size {
            return Err(invalid_arg(
                &self.at("drill"),
                "must be less than 'pad_size'",
            ));
        }
        Ok(NewItem {
            net: self.text("net_name")?,
            shape: Shape::Via {
                at: (self.nm("x")?, self.nm("y")?),
                size,
                drill,
            },
        })
    }
}

fn known_keys(
    values: &Map<String, Value>,
    known: &[&str],
    prefix: &str,
) -> Result<(), CallToolResult> {
    match values.keys().find(|key| !known.contains(&key.as_str())) {
        None => Ok(()),
        Some(key) => Err(invalid_arg(
            &format!("{prefix}{key}"),
            &format!("is not known here; the arguments are {}", known.join(", ")),
        )),
    }
}

/// An optional list of `args`.
fn entries<'a>(args: &'a Value, key: &str) -> Result<&'a [Value], CallToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(values)) => Ok(values),
        Some(_) => Err(invalid_arg(key, "must be a list")),
    }
}

/// The UUIDs in `values`, none of them named before in the request.
fn uuids(
    values: &[Value],
    field: &str,
    named: &mut BTreeSet<String>,
) -> Result<Vec<String>, CallToolResult> {
    let uuid = |(index, value): (usize, &Value)| {
        let field = format!("{field}[{index}]");
        let uuid = value
            .as_str()
            .ok_or_else(|| invalid_arg(&field, "must be a UUID from list_tracks_and_vias"))?;
        if !named.insert(uuid.to_string()) {
            return Err(invalid_arg(&field, "names an item for the second time"));
        }
        Ok(uuid.to_string())
    };
    values.iter().enumerate().map(uuid).collect()
}

impl Request {
    fn from_args(args: &Value) -> Result<Self, CallToolResult> {
        if let Some(values) = args.as_object() {
            known_keys(values, &TOP_KEYS, "")?;
        }
        let expected_revision = match require_str(args, "expected_routing_revision")? {
            "" => {
                return Err(invalid_arg(
                    "expected_routing_revision",
                    "must not be empty; list_tracks_and_vias reports it",
                ))
            }
            revision => revision.to_string(),
        };

        let mut total = 0;
        let mut within_limit = |field: &str, more: usize| {
            total += more;
            if total > MAX_ITEMS {
                let reason = format!("a call takes at most {MAX_ITEMS} items; split the request");
                return Err(invalid_arg(field, &reason));
            }
            Ok(())
        };
        let mut adds = Vec::new();
        type Parse = fn(&Entry) -> Result<NewItem, CallToolResult>;
        let kinds: [(&str, &[&str], Parse); 2] = [
            ("add_tracks", &TRACK_KEYS, |entry| entry.track()),
            ("add_vias", &VIA_KEYS, |entry| entry.via()),
        ];
        for (list, keys, parse) in kinds {
            let values = entries(args, list)?;
            within_limit(list, values.len())?;
            for (index, value) in values.iter().enumerate() {
                let field = format!("{list}[{index}]");
                let value = parse(&Entry::read(field.clone(), value, keys)?)?;
                adds.push(Given { field, value });
            }
        }

        let mut named = BTreeSet::new();
        let deletes = entries(args, "delete")?;
        within_limit("delete", deletes.len())?;
        let deletes = uuids(deletes, "delete", &mut named)?;

        let mut nets = Vec::new();
        for (index, value) in entries(args, "set_net")?.iter().enumerate() {
            let entry = Entry::read(format!("set_net[{index}]"), value, &SET_NET_KEYS)?;
            let field = entry.at("uuids");
            let values = match entry.values.get("uuids") {
                Some(Value::Array(values)) if !values.is_empty() => values,
                _ => return Err(invalid_arg(&field, "must be a list of one or more UUIDs")),
            };
            within_limit(&field, values.len())?;
            let value = NetChange {
                net: entry.text("net_name")?,
                uuids: uuids(values, &field, &mut named)?,
            };
            nets.push(Given {
                field: entry.field,
                value,
            });
        }
        if adds.is_empty() && deletes.is_empty() && nets.is_empty() {
            return Err(invalid_arg(
                "add_tracks",
                "give at least one item in add_tracks, add_vias, delete or set_net",
            ));
        }
        Ok(Self {
            expected_revision,
            adds,
            deletes,
            nets,
        })
    }

    /// What the request changes on `board`, or why none of it may be done.
    pub(super) fn plan(
        &self,
        board: &BoardText,
        source: BoardSource,
    ) -> Result<Plan, CallToolResult> {
        self.check_revision(board, source)?;
        let nets = Nets::of(board.tree());
        let items = routing_items(board, &nets);
        let by_uuid: HashMap<&str, &RoutingItem> = items
            .iter()
            .filter_map(|item| Some((item.uuid?, item)))
            .collect();
        self.check_targets(&by_uuid, source)?;
        self.check_nets_and_layers(board, &nets)?;

        let mut plan = Plan {
            deletes: self.deletes.iter().cloned().collect(),
            ..Plan::default()
        };
        for change in self.nets.iter().map(|change| &change.value) {
            for uuid in &change.uuids {
                if by_uuid[uuid.as_str()].net.as_ref() == Some(&change.net) {
                    plan.net_unchanged += 1;
                } else {
                    plan.nets.insert(uuid.clone(), change.net.clone());
                }
            }
        }
        self.plan_additions(&items, &mut plan)?;
        Ok(plan)
    }

    fn check_revision(&self, board: &BoardText, source: BoardSource) -> Result<(), CallToolResult> {
        let reason = if !self.expected_revision.starts_with(board.revision_prefix()) {
            format!(
                "the revision was not read from the {} board, which is the one \
                 edit_tracks_and_vias works on now",
                source_name(source)
            )
        } else if self.expected_revision != routing_revision(board) {
            "the tracks or vias changed after they were listed".to_string()
        } else {
            return Ok(());
        };
        Err(stale("routing".to_string(), &reason, source))
    }

    fn check_targets(
        &self,
        by_uuid: &HashMap<&str, &RoutingItem>,
        source: BoardSource,
    ) -> Result<(), CallToolResult> {
        let changed = self.nets.iter().flat_map(|change| &change.value.uuids);
        let targets: Vec<&String> = self.deletes.iter().chain(changed).collect();
        let missing: Vec<&str> = targets
            .iter()
            .map(|uuid| uuid.as_str())
            .filter(|uuid| !by_uuid.contains_key(uuid))
            .collect();
        if !missing.is_empty() {
            let reason = format!(
                "the {} board has no segment, arc or via of its own with UUID {}",
                source_name(source),
                some_of(&missing)
            );
            return Err(stale(missing.join(", "), &reason, source));
        }
        let mut reasons = Vec::new();
        for uuid in targets {
            match by_uuid[uuid.as_str()].obstacle {
                None => {}
                Some(Obstacle::SharedUuid) => {
                    return Err(CallToolResult::error_kind(
                        ToolErrorKind::AmbiguousTarget {
                            target: uuid.clone(),
                            candidates: vec![uuid.clone()],
                        },
                        format!("Nothing was changed: {}.", Obstacle::SharedUuid.reason()),
                    ))
                }
                Some(obstacle) => reasons.push(format!("{uuid}: {}", obstacle.reason())),
            }
        }
        if reasons.is_empty() {
            Ok(())
        } else {
            Err(blocked(reasons))
        }
    }

    fn check_nets_and_layers(&self, board: &BoardText, nets: &Nets) -> Result<(), CallToolResult> {
        let added = self.adds.iter().map(|add| (&add.field, &add.value.net));
        let moved = self
            .nets
            .iter()
            .map(|change| (&change.field, &change.value.net));
        for (field, net) in added.chain(moved) {
            if nets.clause(net).is_none() {
                return Err(invalid_arg(
                    &format!("{field}.net_name"),
                    &format!(
                        "the board has no net '{net}'. get_nets_list names its nets; \
                         edit_component with pad, net and create_net makes a new one"
                    ),
                ));
            }
        }
        let copper = copper_layers(board);
        for add in &self.adds {
            if let Shape::Track { layer, .. } = &add.value.shape {
                if !copper.contains(layer) {
                    return Err(invalid_arg(
                        &format!("{}.layer", add.field),
                        &format!(
                            "the board has no copper layer '{layer}'; it has {}",
                            copper.join(", ")
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Additions that the board will not already have after the rest of `plan`.
    fn plan_additions(&self, items: &[RoutingItem], plan: &mut Plan) -> Result<(), CallToolResult> {
        if self.adds.is_empty() {
            return Ok(());
        }
        let mut present = HashMap::new();
        for item in items {
            let uuid = item.uuid.unwrap_or_default();
            if plan.deletes.contains(uuid) {
                continue;
            }
            let net = plan.nets.get(uuid).or(item.net.as_ref());
            if let (Some(net), Some(shape)) = (net, Shape::from_node(item.node)) {
                present.insert((net.clone(), shape.undirected()), item.uuid);
            }
        }
        let mut requested = HashMap::new();
        for add in &self.adds {
            let item = &add.value;
            let key = (item.net.clone(), item.shape.clone().undirected());
            if let Some(first) = requested.insert(key.clone(), &add.field) {
                return Err(invalid_arg(&add.field, &format!("is the same as {first}")));
            }
            let placed = match present.get(&key) {
                Some(uuid) => Placed {
                    uuid: uuid.map(str::to_string),
                    already_present: true,
                },
                None => {
                    let uuid = uuid::Uuid::new_v4().to_string();
                    plan.adds.push((uuid.clone(), item.clone()));
                    Placed {
                        uuid: Some(uuid),
                        already_present: false,
                    }
                }
            };
            match item.shape {
                Shape::Track { .. } => plan.tracks.push(placed),
                Shape::Via { .. } => plan.vias.push(placed),
            }
        }
        Ok(())
    }
}

fn source_name(source: BoardSource) -> &'static str {
    match source {
        BoardSource::Live => "live",
        _ => "saved",
    }
}

pub(super) fn stale(target: String, reason: &str, source: BoardSource) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target,
            reason: reason.to_string(),
        },
        format!(
            "Nothing was changed: {reason}. Call list_tracks_and_vias with board_source='{}' and \
             retry with what it reports.",
            source_name(source)
        ),
    )
}

pub(super) fn blocked(reasons: Vec<String>) -> CallToolResult {
    let message = format!("Nothing was changed. {}.", some_of(&reasons));
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_string(),
            reasons,
        },
        message,
    )
}

/// `texts` in one line, cut when there are many.
pub(super) fn some_of<T: AsRef<str>>(texts: &[T]) -> String {
    let named: Vec<&str> = texts
        .iter()
        .take(NAMED_IN_MESSAGE)
        .map(AsRef::as_ref)
        .collect();
    let more = texts.len() - named.len();
    let tail = if more > 0 {
        format!("; and {more} more")
    } else {
        String::new()
    };
    format!("{}{tail}", named.join("; "))
}

// ─── Plan ────────────────────────────────────────────────────────────────────

struct Placed {
    uuid: Option<String>,
    already_present: bool,
}

impl Placed {
    fn to_json(&self) -> Value {
        json!({ "uuid": self.uuid, "already_present": self.already_present })
    }
}

/// The changes to one board, without what it already has.
#[derive(Default)]
pub(super) struct Plan {
    pub(super) deletes: BTreeSet<String>,
    /// UUID to the new net.
    pub(super) nets: BTreeMap<String, String>,
    /// UUID and item.
    pub(super) adds: Vec<(String, NewItem)>,
    net_unchanged: usize,
    tracks: Vec<Placed>,
    vias: Vec<Placed>,
}

impl Plan {
    pub(super) fn is_empty(&self) -> bool {
        self.deletes.is_empty() && self.nets.is_empty() && self.adds.is_empty()
    }

    fn groups_left(&self, board: &BoardText) -> GroupsLeft {
        board.groups_without(&|member| self.deletes.contains(member))
    }

    /// The text of `board` with the plan applied, checked against it.
    fn apply_to_text(&self, board: &BoardText) -> Result<String, String> {
        let nets = Nets::of(board.tree());
        let clause = |net: &str| nets.clause(net).ok_or("a net is not on the board");
        let mut edits = self.groups_left(board).edits;
        for item in routing_items(board, &nets) {
            let Some(uuid) = item.uuid else { continue };
            if self.deletes.contains(uuid) {
                let (start, end) = find_block_with_leading_whitespace(board.content(), item.start)
                    .ok_or("the end of an item could not be found")?;
                edits.push(SexpEdit::delete(start, end));
            } else if let Some(net) = self.nets.get(uuid) {
                edits.push(net_edit(board.content(), item.start, &clause(net)?)?);
            }
        }
        // New items go after everything else, so the other offsets stay right.
        let extended = if self.adds.is_empty() {
            board.content().to_string()
        } else {
            let identity = identity_clause(board)?;
            let blocks = self
                .adds
                .iter()
                .map(|(uuid, item)| Ok(item.shape.to_sexp(&clause(&item.net)?, identity, uuid)))
                .collect::<Result<String, &str>>()?;
            board.with_last_item(&blocks)?.0
        };
        let updated = apply_edits(extended, edits);
        let after = BoardText::read(&updated, SAVED_REVISION)?;
        let found = differences(board, &after, self).all();
        if !found.is_empty() {
            return Err(format!(
                "the planned text would not be as requested: {}",
                some_of(&found)
            ));
        }
        let added: HashSet<&str> = self.adds.iter().map(|(uuid, _)| uuid.as_str()).collect();
        let touches = |uuid: &str| {
            self.deletes.contains(uuid) || self.nets.contains_key(uuid) || added.contains(uuid)
        };
        let is_kept = |node: &&SexpNode| {
            let touched = is_routing(node) && identity(node).is_some_and(touches);
            !touched && !is_group(node)
        };
        let kept_before = children(board.tree()).iter().filter(is_kept);
        if !kept_before.eq(children(after.tree()).iter().filter(is_kept)) {
            return Err("the planned text would change other items".to_string());
        }
        Ok(updated)
    }

    fn response(&self, board_before: &BoardText, revision: &str) -> Value {
        let placed = |items: &[Placed]| items.iter().map(Placed::to_json).collect::<Vec<_>>();
        json!({
            "changed": !self.is_empty(),
            "deleted_count": self.deletes.len(),
            "net_changed_count": self.nets.len(),
            "net_unchanged_count": self.net_unchanged,
            "added_tracks": placed(&self.tracks),
            "added_vias": placed(&self.vias),
            "removed_from_groups": self.groups_left(board_before).left,
            "routing_revision": revision,
            "note": NOTE,
        })
    }
}

/// How the board's format names an item.
fn identity_clause(board: &BoardText) -> Result<&'static str, String> {
    let version = board
        .tree()
        .find("version")
        .and_then(|version| version.get_f64(1));
    match version.map(|version| version as i64) {
        Some(version) if version >= FIRST_UUID_FORMAT => Ok("uuid"),
        Some(version) if version >= OLDEST_FORMAT => Ok("tstamp"),
        _ => Err("its format is older than KiCad 6; save it in a current KiCad first".to_string()),
    }
}

/// The edit that leaves `clause` as the net of the item that starts at `start`.
fn net_edit(content: &str, start: usize, clause: &str) -> Result<SexpEdit, String> {
    let blocks = find_direct_child_blocks_at(content, start);
    let with_head = |wanted: &[&str]| {
        blocks.iter().copied().find(|(start, end)| {
            konnect_sexp::parse_sexp(&content[*start..*end])
                .is_ok_and(|node| node.head().is_some_and(|head| wanted.contains(&head)))
        })
    };
    if let Some((start, end)) = with_head(&["net"]) {
        return Ok(SexpEdit::replace(start, end, clause));
    }
    let (at, _) = with_head(&["uuid", "tstamp"]).ok_or("an item has no UUID clause")?;
    let gap = &content[content[..at].trim_end().len()..at];
    Ok(SexpEdit::insert(at, format!("{clause}{gap}")))
}

// ─── Comparison ──────────────────────────────────────────────────────────────

/// How a board is not as its plan says.
#[derive(Debug, Default)]
pub(super) struct Differences {
    /// Items of the plan with another net, and nothing else wrong.
    pub(super) nets: Vec<String>,
    pub(super) other: Vec<String>,
}

impl Differences {
    pub(super) fn all(self) -> Vec<String> {
        self.other.into_iter().chain(self.nets).collect()
    }
}

/// Compare `after` with `before` changed by `plan`. KiCad computes zone fills
/// and teardrops itself and orders the items, so those do not count.
pub(super) fn differences(before: &BoardText, after: &BoardText, plan: &Plan) -> Differences {
    let mut result = Differences::default();
    let groups = plan.groups_left(before);
    let nets = Nets::of(after.tree());
    let mut found: HashMap<String, Vec<&SexpNode>> = HashMap::new();
    for node in children(after.tree())
        .iter()
        .filter(|node| !is_teardrop(node))
    {
        found.entry(item_key(node)).or_default().push(node);
    }
    let mut take = |key: &str| {
        found
            .get_mut(key)
            .filter(|nodes| !nodes.is_empty())
            .map(|nodes| nodes.remove(0))
    };
    let mut check_net = |name: String, now: &SexpNode, wanted: &str| {
        let net = nets.of_item(now);
        if net.as_deref() != Some(wanted) {
            let net = net.unwrap_or_else(|| "unreadable".to_string());
            result
                .nets
                .push(format!("{name} is on net '{net}' instead of '{wanted}'"));
        }
    };

    for (index, was) in children(before.tree()).iter().enumerate() {
        if is_teardrop(was) {
            continue;
        }
        let key = item_key(was);
        let uuid = identity(was)
            .filter(|_| is_routing(was))
            .unwrap_or_default();
        if plan.deletes.contains(uuid) {
            if take(&key).is_some() {
                result
                    .other
                    .push(format!("{} is still there", item_name(was)));
            }
            continue;
        }
        let expected = groups.replaced.get(&index).unwrap_or(was);
        let Some(now) = take(&key) else {
            let emptied = groups.replaced.contains_key(&index) && members(expected).is_empty();
            if !emptied {
                result.other.push(format!("{} is missing", item_name(was)));
            }
            continue;
        };
        let wanted = plan.nets.get(uuid);
        let same = match wanted {
            Some(_) => without_net(expected).eq(without_net(now)),
            None => comparable(expected) == comparable(now),
        };
        if !same {
            result.other.push(format!("{} changed", item_name(was)));
        } else if let Some(net) = wanted {
            check_net(item_name(was), now, net);
        }
    }
    for (uuid, item) in &plan.adds {
        let head = match item.shape {
            Shape::Track { .. } => "segment",
            Shape::Via { .. } => "via",
        };
        match take(&format!("{head} {uuid}")) {
            None => result
                .other
                .push(format!("the new {head} {uuid} is missing")),
            Some(now) => {
                let shape = Shape::from_node(now).map(Shape::undirected);
                if shape != Some(item.shape.clone().undirected()) || is_locked(now) {
                    result
                        .other
                        .push(format!("the new {head} {uuid} is different"));
                } else {
                    check_net(format!("the new {head} {uuid}"), now, &item.net);
                }
            }
        }
    }
    let unexpected = found.into_values().flatten();
    result
        .other
        .extend(unexpected.map(|node| format!("{} is new", item_name(node))));
    result
}

fn is_group(node: &SexpNode) -> bool {
    matches!(node.head(), Some("group" | "generated"))
}

fn is_teardrop(node: &SexpNode) -> bool {
    node.head() == Some("zone")
        && node
            .find("attr")
            .is_some_and(|attr| attr.find("teardrop").is_some())
}

fn item_name(node: &SexpNode) -> String {
    let head = node.head().unwrap_or("item");
    match identity(node) {
        Some(uuid) => format!("{head} {uuid}"),
        None => format!("the board's '{head}'"),
    }
}

/// What makes an item the same one on both boards.
fn item_key(node: &SexpNode) -> String {
    match (node.head(), identity(node)) {
        (Some(head), Some(uuid)) => format!("{head} {uuid}"),
        _ => format!("{node:?}"),
    }
}

fn without_net(item: &SexpNode) -> impl Iterator<Item = &SexpNode> {
    children(item)
        .iter()
        .filter(|child| child.head() != Some("net"))
}

/// A zone without its fill, and any other item as it is.
fn comparable(node: &SexpNode) -> Cow<'_, SexpNode> {
    if node.head() != Some("zone") {
        return Cow::Borrowed(node);
    }
    let unfilled = children(node)
        .iter()
        .filter(|child| child.head() != Some("filled_polygon"))
        .map(|child| match child {
            SexpNode::List(words) if child.head() == Some("fill") => SexpNode::List(
                words
                    .iter()
                    .filter(|word| **word != SexpNode::Atom("yes".to_string()))
                    .cloned()
                    .collect(),
            ),
            other => other.clone(),
        });
    Cow::Owned(SexpNode::List(unfilled.collect()))
}

// ─── Handler ─────────────────────────────────────────────────────────────────

async fn handle_edit(args: &Value, ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    if board.extension().and_then(|extension| extension.to_str()) != Some("kicad_pcb") {
        return Ok(invalid_arg("board", "must name a .kicad_pcb file"));
    }
    let request = match Request::from_args(args) {
        Ok(request) => request,
        Err(refusal) => return Ok(refusal),
    };

    let live_request = request.clone();
    let observed = live_board::observe(ctx, &board, move |client, document| {
        edit_live(client, document, &live_request)
    })
    .await?;
    let reason = match board_write_route(&board, "track and via edit", observed) {
        BoardWrite::Refused(refusal) | BoardWrite::Ipc(LiveOutcome::Refused(refusal)) => {
            return Ok(refusal)
        }
        BoardWrite::Ipc(LiveOutcome::Uncertain { reason, new }) => {
            return Ok(uncertain(&board, &reason, &new))
        }
        BoardWrite::Ipc(LiveOutcome::Done(mut body)) => {
            body["source"] = json!("ipc");
            return Ok(CallToolResult::json(&body));
        }
        BoardWrite::File(reason) => reason,
    };

    let content = read_consistent(&board)?;
    let text = match BoardText::read(&content, SAVED_REVISION) {
        Ok(text) => text,
        Err(reason) => return Ok(unusable_board(&board, &reason)),
    };
    let plan = match request.plan(&text, BoardSource::Saved) {
        Ok(plan) => plan,
        Err(refusal) => return Ok(refusal),
    };
    let mut body = if plan.is_empty() {
        done(&plan, &text, &text)
    } else {
        let updated = match plan.apply_to_text(&text) {
            Ok(updated) => updated,
            Err(reason) => return Ok(unusable_board(&board, &reason)),
        };
        write_atomic_if_unchanged(&board, &content, &updated)?;
        let after = BoardText::read(&updated, SAVED_REVISION).map_err(anyhow::Error::msg)?;
        let mut body = done(&plan, &text, &after);
        let mut warnings = vec![reason.warning()];
        if !plan.nets.is_empty() || !plan.adds.is_empty() {
            warnings.push(PAD_NET_WARNING.to_string());
        }
        if children(text.tree()).iter().any(is_teardrop) {
            warnings.push(TEARDROP_WARNING.to_string());
        }
        body["warning"] = json!(warnings.join(" "));
        body
    };
    body["source"] = json!("file");
    body["fallback_reason"] = reason.evidence();
    Ok(CallToolResult::json(&body))
}

/// The response for a board that is now as `plan` says.
pub(super) fn done(plan: &Plan, before: &BoardText, after: &BoardText) -> Value {
    plan.response(before, &routing_revision(after))
}

fn uncertain(board: &Path, reason: &str, new: &[String]) -> CallToolResult {
    let new = if new.is_empty() {
        String::new()
    } else {
        format!(" New items have these UUIDs: {}.", new.join(", "))
    };
    CallToolResult::error_kind(
        ToolErrorKind::MutationOutcomeUncertain {
            operation: OPERATION.to_string(),
            path: board.display().to_string(),
            reason: reason.to_string(),
        },
        format!(
            "The board in KiCad may have changed: {reason}. Call list_tracks_and_vias with \
             board_source='live' and look at the undo history in KiCad before retrying.{new}"
        ),
    )
}
