//! `add_rule_area` (#37). Design and the choices behind it:
//! `docs/plans/issue-37-rule-area.md`.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use konnect_ipc::builders;
use konnect_ipc::client::KiCadIpcClient;
use konnect_ipc::gen::kiapi::board::types::{PlacementRuleSourceType, RuleAreaSettings};
use konnect_ipc::gen::kiapi::common::types::DocumentSpecifier;
use konnect_sexp::geometry::fmt_mm;
use konnect_sexp::layers;
use konnect_sexp::writer::{read_consistent, write_atomic_if_unchanged};
use konnect_sexp::SexpNode;
use serde_json::{json, Value};

use super::pcb_board::{board_write_route, outline_vertices, simple_outline, BoardWrite};
use super::pcb_zones::{
    children, has_own_class, read_when_ready, unusable_board, BoardText, ZoneKind, ZoneRecord,
    SAVED_REVISION,
};
use super::{
    checked_board_mm, get_path, invalid_arg, live_board, BoardAccess, ToolContext, ToolDef,
};
use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;

const NM_PER_MM: f64 = 1_000_000.0;

/// KiCad 6, the first format whose rule areas can forbid pads and footprints.
const OLDEST_FORMAT: i64 = 20_211_014;
/// KiCad 8, the first release that names a zone by `uuid`.
const FIRST_UUID_FORMAT: i64 = 20_240_108;

const DRC_NOTE: &str = "Items already inside the area were not changed; run DRC to find them.";
const REFILL_NOTE: &str =
    "Existing pours may still cover the area until a refill: call refill_zones, or refill in KiCad, \
     before DRC or export.";

/// Something a rule area can forbid: what the tool calls it, and KiCad's token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Forbidden {
    Tracks,
    Vias,
    Pads,
    CopperPour,
    Footprints,
}

impl Forbidden {
    pub(super) const ALL: [Self; 5] = [
        Self::Tracks,
        Self::Vias,
        Self::Pads,
        Self::CopperPour,
        Self::Footprints,
    ];

    pub(super) fn argument(self) -> &'static str {
        match self {
            Self::Tracks => "tracks",
            Self::Vias => "vias",
            Self::Pads => "pads",
            Self::CopperPour => "copper_pour",
            Self::Footprints => "footprints",
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::CopperPour => "copperpour",
            other => other.argument(),
        }
    }
}

/// What the zone `node` forbids, or `None` when it is not a rule area.
pub(super) fn disallowed(node: &SexpNode) -> Option<BTreeSet<Forbidden>> {
    let keepout = node.find("keepout")?;
    Some(
        Forbidden::ALL
            .into_iter()
            .filter(|kind| keepout.find_str(kind.token()) == Some("not_allowed"))
            .collect(),
    )
}

pub(super) fn add_tool() -> ToolDef {
    tool!(
        "add_rule_area",
        "Add a rule area (keepout): a polygon on one or more copper layers in which KiCad's DRC \
         forbids the kinds of item listed in 'disallow'. With KiCad live on this board the area \
         is created there as one undo step and read back; only when no live KiCad holds the \
         board is the saved file edited, with a warning. Repeating a call adds nothing and \
         reports already_present. Items already inside are not moved or refused: run DRC. \
         Pours are not refilled: when 'refill_needed' is true, existing copper may still cover \
         the area until refill_zones. list_zones lists rule areas and \
         delete_zone removes them. Konnect's Freerouting export refuses a board with any zone \
         or rule area.",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string", "description": "Path to the .kicad_pcb file" },
                "layers": {
                    "type": "array",
                    "description": "Copper layers the board has (e.g. ['F.Cu', 'In1.Cu', 'B.Cu']). List every layer that must stay clear.",
                    "minItems": 1,
                    "uniqueItems": true,
                    "items": { "type": "string", "minLength": 1 }
                },
                "points": {
                    "type": "array",
                    "description": "Vertices of a simple (non-self-intersecting) polygon as [{x, y}], in mm",
                    "minItems": 3,
                    "items": { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" } }, "required": ["x", "y"] }
                },
                "disallow": {
                    "type": "array",
                    "description": "What the area forbids. 'footprints' needs F.Cu or B.Cu in 'layers': KiCad checks a footprint only against an area on its own side.",
                    "minItems": 1,
                    "uniqueItems": true,
                    "items": { "type": "string", "enum": Forbidden::ALL.map(Forbidden::argument) }
                },
                "name": { "type": "string", "description": "Optional name, as shown in KiCad and used by custom rules" }
            },
            "required": ["board", "layers", "points", "disallow"]
        }),
        |args, ctx| async move { handle_add_rule_area(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

// ─── One rule area, requested or read ────────────────────────────────────────

/// A vertex in whole nanometres, KiCad's own unit.
type Vertex = (i64, i64);

#[derive(Debug, Clone)]
struct RuleArea {
    name: String,
    layers: BTreeSet<String>,
    disallow: BTreeSet<Forbidden>,
    outline: Vec<Vertex>,
}

impl RuleArea {
    fn from_args(args: &Value) -> Result<Self, CallToolResult> {
        let layers = distinct_strings(args, "layers")?;
        if let Some(layer) = layers.iter().find(|layer| !layers::is_copper_name(layer)) {
            return Err(invalid_arg(
                "layers",
                &format!("'{layer}' is not a copper layer; name layers such as F.Cu"),
            ));
        }
        let disallow = distinct_strings(args, "disallow")?
            .iter()
            .map(|word| {
                Forbidden::ALL
                    .into_iter()
                    .find(|kind| kind.argument() == word)
                    .ok_or_else(|| {
                        let known = Forbidden::ALL.map(Forbidden::argument).join(", ");
                        invalid_arg("disallow", &format!("'{word}' is not one of {known}"))
                    })
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        if disallow.contains(&Forbidden::Footprints)
            && !layers
                .iter()
                .any(|layer| ["F.Cu", "B.Cu"].contains(&layer.as_str()))
        {
            return Err(invalid_arg(
                "disallow",
                "'footprints' needs F.Cu or B.Cu in 'layers'; KiCad never applies it on inner \
                 layers alone",
            ));
        }
        Ok(Self {
            name: area_name(args)?,
            layers,
            disallow,
            outline: requested_outline(args)?,
        })
    }

    /// `None` for an area that no request describes: one with an arc, a hole or
    /// several outlines.
    fn from_node(node: &SexpNode, copper: &[String]) -> Option<Self> {
        let disallow = disallowed(node)?;
        let polygons = node.find_all("polygon");
        let [polygon] = polygons.as_slice() else {
            return None;
        };
        let outline = children(polygon.find("pts")?)
            .iter()
            .skip(1)
            .map(|point| {
                (point.head() == Some("xy"))
                    .then(|| Some((to_nm(point.get_f64(1)?), to_nm(point.get_f64(2)?))))
                    .flatten()
            })
            .collect::<Option<_>>()?;
        Some(Self {
            name: node.find_str("name").unwrap_or_default().to_string(),
            layers: expand_layers(&super::pcb_zones::zone_layers(node), copper),
            disallow,
            outline,
        })
    }

    /// Whether both describe one area: neither the first vertex nor the
    /// direction of the outline matters.
    fn same_as(&self, other: &Self) -> bool {
        self.name == other.name
            && self.layers == other.layers
            && self.disallow == other.disallow
            && canonical_outline(&self.outline) == canonical_outline(&other.outline)
    }

    /// The `(zone …)` block in KiCad's layout.
    fn to_sexp(&self, stack: &[String], identity: &str) -> String {
        let layers: Vec<String> = stack
            .iter()
            .filter(|layer| self.layers.contains(*layer))
            .map(|layer| konnect_sexp::quoted(layer))
            .collect();
        let layer_token = if layers.len() == 1 { "layer" } else { "layers" };
        let name = if self.name.is_empty() {
            String::new()
        } else {
            format!("\n\t\t(name {})", konnect_sexp::quoted(&self.name))
        };
        let flags: String = Forbidden::ALL
            .into_iter()
            .map(|kind| {
                let word = if self.disallow.contains(&kind) {
                    "not_allowed"
                } else {
                    "allowed"
                };
                format!("\n\t\t\t({} {word})", kind.token())
            })
            .collect();
        let points: String = self
            .outline
            .iter()
            .map(|&(x, y)| format!("\n\t\t\t\t(xy {} {})", fmt_mm(to_mm(x)), fmt_mm(to_mm(y))))
            .collect();
        format!(
            "\n\t(zone\n\t\t({layer_token} {})\n\t\t({identity} \"{}\"){name}\n\t\t\
             (hatch edge {})\n\t\t(connect_pads\n\t\t\t(clearance 0)\n\t\t)\n\t\t\
             (min_thickness 0.25)\n\t\t(keepout{flags}\n\t\t)\n\t\t\
             (fill\n\t\t\t(thermal_gap {thermal})\n\t\t\t(thermal_bridge_width {thermal})\n\t\t)\n\t\t\
             (polygon\n\t\t\t(pts{points}\n\t\t\t)\n\t\t)\n\t)",
            layers.join(" "),
            uuid::Uuid::new_v4(),
            builders::ZONE_BORDER_PITCH_MM,
            thermal = builders::ZONE_THERMAL_RELIEF_MM,
        )
    }

    fn to_message(&self) -> anyhow::Result<prost_types::Any> {
        let forbids = |kind| self.disallow.contains(&kind);
        let layers: Vec<String> = self.layers.iter().cloned().collect();
        let points: Vec<(f64, f64)> = self
            .outline
            .iter()
            .map(|&(x, y)| (to_mm(x), to_mm(y)))
            .collect();
        let zone = builders::build_rule_area(
            &layers,
            &points,
            &self.name,
            RuleAreaSettings {
                keepout_copper: forbids(Forbidden::CopperPour),
                keepout_vias: forbids(Forbidden::Vias),
                keepout_tracks: forbids(Forbidden::Tracks),
                keepout_pads: forbids(Forbidden::Pads),
                keepout_footprints: forbids(Forbidden::Footprints),
                placement_enabled: false,
                placement_source_type: PlacementRuleSourceType::PrstSheetName as i32,
                placement_source: String::new(),
            },
        )?;
        Ok(builders::pack_any(&zone, "kiapi.board.types.Zone"))
    }
}

fn to_nm(mm: f64) -> i64 {
    (mm * NM_PER_MM).round() as i64
}

fn to_mm(nm: i64) -> f64 {
    nm as f64 / NM_PER_MM
}

fn distinct_strings(args: &Value, key: &str) -> Result<BTreeSet<String>, CallToolResult> {
    let refused = || invalid_arg(key, "must be a list of one or more different names");
    let values = args[key].as_array().ok_or_else(refused)?;
    let words = values
        .iter()
        .map(|value| value.as_str().map(str::to_string))
        .collect::<Option<BTreeSet<_>>>()
        .ok_or_else(refused)?;
    if words.is_empty() || words.len() != values.len() {
        return Err(refused());
    }
    Ok(words)
}

fn area_name(args: &Value) -> Result<String, CallToolResult> {
    match args.get("name") {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(name)) if !name.contains(char::is_control) => Ok(name.clone()),
        Some(_) => Err(invalid_arg(
            "name",
            "must be a string without control characters",
        )),
    }
}

/// The outline as it will be stored: checked after rounding to nanometres.
fn requested_outline(args: &Value) -> Result<Vec<Vertex>, CallToolResult> {
    let stored = outline_vertices(args)?
        .into_iter()
        .map(|(x, y)| {
            let whole = |mm| checked_board_mm(mm, "points").map(|mm| (mm * NM_PER_MM).round());
            Ok((whole(x)?, whole(y)?))
        })
        .collect::<Result<Vec<_>, CallToolResult>>()?;
    Ok(simple_outline(stored)?
        .into_iter()
        .map(|(x, y)| (x as i64, y as i64))
        .collect())
}

fn canonical_outline(outline: &[Vertex]) -> Vec<Vertex> {
    let mut outline = outline.to_vec();
    outline.dedup();
    if outline.len() > 1 && outline.first() == outline.last() {
        outline.pop();
    }
    let from_lowest = |points: Vec<Vertex>| {
        let lowest = (0..points.len()).min_by_key(|&index| points[index]);
        let mut points = points;
        points.rotate_left(lowest.unwrap_or(0));
        points
    };
    let forward = from_lowest(outline.clone());
    let backward = from_lowest(outline.into_iter().rev().collect());
    forward.min(backward)
}

/// Older files write `*.Cu` and `F&B.Cu` for several layers.
fn expand_layers(names: &[String], copper: &[String]) -> BTreeSet<String> {
    names
        .iter()
        .flat_map(|name| match name.as_str() {
            "*.Cu" => copper.to_vec(),
            "F&B.Cu" => vec!["F.Cu".to_string(), "B.Cu".to_string()],
            _ => vec![name.clone()],
        })
        .collect()
}

// ─── The area on a board ─────────────────────────────────────────────────────

fn copper_layers(board: &BoardText) -> Vec<String> {
    layers::copper(&layers::layers(board.tree()))
        .into_iter()
        .map(|layer| layer.name.clone())
        .collect()
}

/// Every rule area of the board, with its value when a request can describe it.
fn rule_areas(board: &BoardText) -> Vec<(ZoneRecord, Option<RuleArea>)> {
    let copper = copper_layers(board);
    board
        .zones()
        .into_iter()
        .zip(board.zone_nodes())
        .filter(|(_, node)| node.find("keepout").is_some())
        .map(|(record, node)| (record, RuleArea::from_node(node, &copper)))
        .collect()
}

/// What the response says about an area that is on the board.
#[derive(Debug)]
struct Present {
    record: ZoneRecord,
    already: bool,
    refill_needed: bool,
}

/// The area if the board already has it, or `None` when it can be added.
fn check(board: &BoardText, area: &RuleArea) -> Result<Option<Present>, CallToolResult> {
    let copper = copper_layers(board);
    if let Some(layer) = area.layers.iter().find(|layer| !copper.contains(layer)) {
        return Err(invalid_arg(
            "layers",
            &format!(
                "the board has no copper layer '{layer}'; it has {}",
                copper.join(", ")
            ),
        ));
    }
    Ok(rule_areas(board)
        .into_iter()
        .find(|(_, found)| found.as_ref().is_some_and(|found| found.same_as(area)))
        .map(|(record, _)| Present {
            record,
            already: true,
            refill_needed: refill_needed(board, area),
        }))
}

fn refill_needed(board: &BoardText, area: &RuleArea) -> bool {
    let copper = copper_layers(board);
    area.disallow.contains(&Forbidden::CopperPour)
        && board.zones().iter().any(|zone| {
            zone.kind == ZoneKind::Copper
                && !expand_layers(&zone.layers, &copper).is_disjoint(&area.layers)
        })
}

/// The board text with the area added, and the area as read back from it.
fn with_area(board: &BoardText, area: &RuleArea) -> Result<(String, Present), String> {
    let version = board
        .tree()
        .find("version")
        .and_then(|version| version.get_f64(1))
        .map(|version| version as i64)
        .filter(|version| *version >= OLDEST_FORMAT)
        .ok_or(
            "its format is older than KiCad 6, whose rule areas cannot forbid pads or \
             footprints; save it in a current KiCad first",
        )?;
    let identity = if version < FIRST_UUID_FORMAT {
        "tstamp"
    } else {
        "uuid"
    };
    let block = area.to_sexp(&copper_layers(board), identity);
    let (updated, position) = board.with_last_item(&block)?;
    let after = BoardText::read(&updated, SAVED_REVISION)?;
    let added = &children(after.tree())[position];
    let unchanged = children(after.tree())
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != position)
        .map(|(_, node)| node)
        .eq(children(board.tree()));
    let as_requested = RuleArea::from_node(added, &copper_layers(&after))
        .is_some_and(|written| written.same_as(area));
    let record = after.zones().pop();
    match record {
        Some(record) if unchanged && as_requested => Ok((
            updated,
            Present {
                record,
                already: false,
                refill_needed: refill_needed(board, area),
            },
        )),
        _ => Err("the planned text would not add exactly this rule area".to_string()),
    }
}

// ─── Live board ──────────────────────────────────────────────────────────────

/// What became of a live request. `Uncertain` has to be a value: an error out of
/// the live call is reported as "the board file was not modified", or may even
/// lead to a file edit.
enum LiveAddition {
    Present(Present),
    Refused(CallToolResult),
    Uncertain(String),
}

fn add_live(
    client: &KiCadIpcClient,
    document: DocumentSpecifier,
    area: &RuleArea,
) -> anyhow::Result<LiveAddition> {
    let text = client.document_text_in(document.clone())?;
    let before = BoardText::read_live(&text)?;
    match check(&before, area) {
        Err(refusal) => return Ok(LiveAddition::Refused(refusal)),
        Ok(Some(present)) => return Ok(LiveAddition::Present(present)),
        Ok(None) => {}
    }
    let known: HashSet<Option<String>> = rule_areas(&before)
        .into_iter()
        .map(|(record, _)| record.uuid)
        .collect();

    let answer = client.create_items_in(document.clone(), vec![area.to_message()?]);
    let answer = match answer {
        Err(error) if has_own_class(&error) => return Err(error),
        answer => answer,
    };
    let unread = |error: anyhow::Error| {
        Ok(LiveAddition::Uncertain(format!(
            "the board could not be read back ({error:#})"
        )))
    };
    let text = match read_when_ready(client, &document) {
        Ok(text) => text,
        Err(error) => return unread(error),
    };
    let after = match BoardText::read_live(&text) {
        Ok(after) => after,
        Err(error) => return unread(error),
    };
    let refill_needed = refill_needed(&after, area);
    let mut new: Vec<_> = rule_areas(&after)
        .into_iter()
        .filter(|(record, _)| !known.contains(&record.uuid))
        .collect();
    if new.is_empty() {
        // The readback proves that an answer with an error created nothing.
        answer?;
        return Ok(LiveAddition::Uncertain(
            "KiCad accepted the request, but the board has no new rule area".to_string(),
        ));
    }
    let as_requested = |found: &Option<RuleArea>| found.as_ref().is_some_and(|f| f.same_as(area));
    if new.len() == 1 && as_requested(&new[0].1) {
        let (record, _) = new.remove(0);
        return Ok(LiveAddition::Present(Present {
            record,
            already: false,
            refill_needed,
        }));
    }
    let uuids: Vec<String> = new
        .into_iter()
        .map(|(record, _)| record.uuid.unwrap_or_else(|| "without a UUID".to_string()))
        .collect();
    Ok(LiveAddition::Uncertain(format!(
        "the new rule areas on the board are not the one requested: {}",
        uuids.join(", ")
    )))
}

// ─── Handler ─────────────────────────────────────────────────────────────────

async fn handle_add_rule_area(args: &Value, ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    if board.extension().and_then(|extension| extension.to_str()) != Some("kicad_pcb") {
        return Ok(invalid_arg("board", "must name a .kicad_pcb file"));
    }
    let area = match RuleArea::from_args(args) {
        Ok(area) => area,
        Err(refusal) => return Ok(refusal),
    };

    let live_area = area.clone();
    let observed = live_board::observe(ctx, &board, move |client, document| {
        add_live(client, document, &live_area)
    })
    .await?;
    let reason = match board_write_route(&board, "rule area", observed) {
        BoardWrite::Refused(refusal) | BoardWrite::Ipc(LiveAddition::Refused(refusal)) => {
            return Ok(refusal)
        }
        BoardWrite::Ipc(LiveAddition::Uncertain(reason)) => {
            return Ok(uncertain_addition(&board, &reason))
        }
        BoardWrite::Ipc(LiveAddition::Present(present)) => {
            let mut body = response(&present);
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
    let present = match check(&text, &area) {
        Ok(Some(present)) => present,
        Ok(None) => match with_area(&text, &area) {
            Ok((updated, present)) => {
                write_atomic_if_unchanged(&board, &content, &updated)?;
                present
            }
            Err(reason) => return Ok(unusable_board(&board, &reason)),
        },
        Err(refusal) => return Ok(refusal),
    };
    let mut body = response(&present);
    body["source"] = json!("file");
    body["fallback_reason"] = reason.evidence();
    body["warning"] = json!(reason.warning());
    Ok(CallToolResult::json(&body))
}

fn response(present: &Present) -> Value {
    let note = if present.refill_needed {
        format!("{DRC_NOTE} {REFILL_NOTE}")
    } else {
        DRC_NOTE.to_string()
    };
    json!({
        "uuid": present.record.uuid,
        "rule_area": present.record.to_json(),
        "already_present": present.already,
        "refill_needed": present.refill_needed,
        "note": note,
    })
}

fn uncertain_addition(board: &Path, reason: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::MutationOutcomeUncertain {
            operation: "add_rule_area".to_string(),
            path: board.display().to_string(),
            reason: reason.to_string(),
        },
        format!(
            "KiCad may have added a rule area: {reason}. Call list_zones with \
             board_source='live' before retrying, and remove an unwanted one with delete_zone."
        ),
    )
}
