//! `add_board_outline_path` (#37). Design and the choices behind it:
//! `docs/plans/issue-37-board-outline.md`.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use konnect_ipc::builders;
use konnect_ipc::client::{IpcOutcomeUnknown, KiCadIpcClient};
use konnect_ipc::gen::kiapi::board::types::{BoardGraphicShape, BoardLayer};
use konnect_ipc::gen::kiapi::common::types::{DocumentSpecifier, KiCadObjectType};
use konnect_sexp::geometry::{fmt_mm, round6};
use konnect_sexp::writer::{read_consistent, write_atomic_if_unchanged};
use konnect_sexp::SexpNode;
use prost::Message;
use serde_json::{json, Map, Value};

use super::edge_cuts_outline::mm_to_nm;
use super::outline_path::{to_mm, to_nm, Corner, Edge, Outline, Vertex};
use super::pcb_board::{board_write_route, BoardWrite};
use super::pcb_zones::{children, read_when_ready, unusable_board, BoardText, SAVED_REVISION};
use super::{
    checked_board_mm, get_path, invalid_arg, live_board, BoardAccess, ToolContext, ToolDef,
};
use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;

const OPERATION: &str = "add_board_outline_path";
const EDGE_CUTS: &str = "Edge.Cuts";
const SHAPE_TYPE: &str = "kiapi.board.types.BoardGraphicShape";
const LINE_WIDTH_MM: f64 = 0.05;
const MAX_POINTS: usize = 1000;
/// KiCad 8, the first format that names an item by `uuid`.
const OLDEST_FORMAT: i64 = 20_240_108;

const NOTE: &str = "Run DRC to find items that are now outside the board or too close to its \
                    edge, and refill zones.";
const FOOTPRINT_NOTE: &str =
    "The footprints in footprints_with_edge_cuts draw on Edge.Cuts themselves. Their edges may \
     cross this outline or already be one: run DRC before relying on it.";
const CLEAR_ADVICE: &str =
    "delete_graphics with layer 'Edge.Cuts' and types ['line', 'rect', 'arc', 'circle', 'poly', \
     'curve']";

pub(super) fn add_tool() -> ToolDef {
    let mut through = position_schema();
    through["description"] = json!(
        "Makes the edge from this corner to the next one an arc through this point, which may be \
         any point of the arc between its ends. Without it the edge is straight."
    );
    let mut corner = position_schema();
    corner["properties"]["arc_through"] = through;
    tool!(
        "add_board_outline_path",
        "Add a board outline of any shape on Edge.Cuts: one closed contour of straight edges and \
         arcs, for a board that has no outline yet. The last corner is joined to the first. \
         Refuses without changing anything when the contour crosses itself, comes closer than \
         0.01 mm to itself, has a shorter edge, or an arc KiCad cannot plot; and when Edge.Cuts \
         already holds any shape, so it never stacks a second outline. Repeating a call adds \
         nothing and reports already_present. With KiCad live on this board the outline is \
         created there as one undo step and read back; only when no live KiCad holds the board \
         is the saved file edited, with a warning. Cutouts are not drawn. Take the dimensions \
         from the user or a drawing. For rectangles use set_board_size or add_board_outline. \
         Automatic placement needs a rectangular outline, and Konnect's Freerouting export \
         refuses arcs in one.",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string", "description": "Path to the .kicad_pcb file" },
                "points": {
                    "type": "array",
                    "description": "The corners in order, in mm, clockwise or counterclockwise. Two are enough with an arc, for example for a circle of two arcs.",
                    "minItems": 2,
                    "maxItems": MAX_POINTS,
                    "items": corner
                }
            },
            "required": ["board", "points"]
        }),
        |args, ctx| async move { handle_add_board_outline_path(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

fn position_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "x": { "type": "number" }, "y": { "type": "number" } },
        "required": ["x", "y"],
        "additionalProperties": false
    })
}

// ─── The request ─────────────────────────────────────────────────────────────

fn requested_outline(args: &Value) -> Result<Outline, CallToolResult> {
    let points = args["points"]
        .as_array()
        .ok_or_else(|| invalid_arg("points", "must be a list of {x, y} corners"))?;
    if points.len() > MAX_POINTS {
        return Err(invalid_arg(
            "points",
            &format!("must have at most {MAX_POINTS} corners"),
        ));
    }
    let mut corners = points
        .iter()
        .enumerate()
        .map(|(index, value)| corner(index, value))
        .collect::<Result<Vec<_>, _>>()?;
    // A contour may also be given closed, with its first corner repeated.
    let repeats_the_first = match corners.as_slice() {
        [first, _, .., last] => {
            last.at == first.at
                && (last.arc_through.is_none() || last.arc_through == first.arc_through)
        }
        _ => false,
    };
    if repeats_the_first {
        corners.pop();
    }
    Outline::closed(&corners).map_err(|reason| invalid_arg("points", &reason))
}

fn corner(index: usize, value: &Value) -> Result<Corner, CallToolResult> {
    let name = format!("points[{index}]");
    let fields = value
        .as_object()
        .ok_or_else(|| invalid_arg("points", &format!("{name} must be an object")))?;
    let arc_through = match fields.get("arc_through") {
        None | Some(Value::Null) => None,
        Some(Value::Object(through)) => {
            Some(position(&format!("{name}.arc_through"), through, &[])?)
        }
        Some(_) => {
            return Err(invalid_arg(
                "points",
                &format!("{name}.arc_through must be an {{x, y}} object"),
            ))
        }
    };
    Ok(Corner {
        at: position(&name, fields, &["arc_through"])?,
        arc_through,
    })
}

/// `x` and `y` as stored. A key that is neither these nor in `known` is refused,
/// since a misspelled one would silently change the shape.
fn position(
    name: &str,
    fields: &Map<String, Value>,
    known: &[&str],
) -> Result<Vertex, CallToolResult> {
    if let Some(key) = fields
        .keys()
        .find(|key| !["x", "y"].contains(&key.as_str()) && !known.contains(&key.as_str()))
    {
        return Err(invalid_arg(
            "points",
            &format!("{name} has an unknown key '{key}'"),
        ));
    }
    let coordinate = |key: &str| {
        let value = fields.get(key).and_then(Value::as_f64);
        let mm = value
            .ok_or_else(|| invalid_arg("points", &format!("{name} needs a numeric '{key}'")))?;
        checked_board_mm(mm, "points").map(to_nm)
    };
    Ok((coordinate("x")?, coordinate("y")?))
}

// ─── What a board has on Edge.Cuts ───────────────────────────────────────────

/// A shape of the board itself on Edge.Cuts.
#[derive(Debug)]
struct EdgeItem {
    kind: String,
    uuid: Option<String>,
    /// `None` for a shape no request describes.
    edge: Option<Edge>,
}

fn on_edge_cuts(node: &SexpNode) -> bool {
    node.find_str("layer") == Some(EDGE_CUTS)
}

fn edge_items(board: &BoardText) -> Vec<EdgeItem> {
    children(board.tree())
        .iter()
        .filter_map(|node| {
            let kind = node.head()?.strip_prefix("gr_")?;
            let is_shape = !["text", "text_box"].contains(&kind) && on_edge_cuts(node);
            is_shape.then(|| EdgeItem {
                kind: kind.to_string(),
                uuid: node.find_str("uuid").map(str::to_string),
                edge: edge_of(kind, node),
            })
        })
        .collect()
}

fn edge_of(kind: &str, node: &SexpNode) -> Option<Edge> {
    let vertex = |tag: &str| {
        let at = node.find(tag)?;
        Some((mm_to_nm(at.get_f64(1)?)?, mm_to_nm(at.get_f64(2)?)?))
    };
    let (start, end) = (vertex("start")?, vertex("end")?);
    match kind {
        "line" => Some(Edge::Line { start, end }),
        "arc" => {
            // The middle point stays as stored: KiCad mirrors an arc whose middle
            // point is near an end, so such an arc must not match a request.
            let mid = vertex("mid")?;
            Edge::arc(start, mid, end).map(|_| Edge::Arc { start, mid, end })
        }
        _ => None,
    }
}

/// The references of the footprints that draw on Edge.Cuts.
fn footprints_with_edge_cuts(board: &BoardText) -> Vec<String> {
    children(board.tree())
        .iter()
        .filter(|node| node.head() == Some("footprint"))
        .filter(|footprint| {
            children(footprint).iter().any(|item| {
                let shape = item.head().and_then(|head| head.strip_prefix("fp_"));
                shape.is_some_and(|kind| !["text", "text_box"].contains(&kind))
                    && on_edge_cuts(item)
            })
        })
        .map(|footprint| {
            footprint
                .find_all("property")
                .into_iter()
                .find(|field| field.get(1).and_then(SexpNode::as_str) == Some("Reference"))
                .and_then(|field| field.get(2))
                .and_then(SexpNode::as_str)
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

/// The outline as read from a board.
#[derive(Debug)]
struct Present {
    uuids: Vec<Option<String>>,
    edges: Vec<Edge>,
    footprints: Vec<String>,
    already: bool,
}

/// The board's Edge.Cuts shapes, provided they are exactly `outline`.
fn present(board: &BoardText, outline: &Outline, already: bool) -> Option<Present> {
    let items = edge_items(board);
    let edges = items
        .iter()
        .map(|item| item.edge)
        .collect::<Option<Vec<_>>>()?;
    outline.has_exactly(&edges).then(|| Present {
        uuids: items.into_iter().map(|item| item.uuid).collect(),
        edges,
        footprints: footprints_with_edge_cuts(board),
        already,
    })
}

/// The outline if the board already has it, or `None` when it can be added.
fn check(board: &BoardText, outline: &Outline) -> Result<Option<Present>, CallToolResult> {
    if let Some(present) = present(board, outline, true) {
        return Ok(Some(present));
    }
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for item in edge_items(board) {
        *kinds.entry(item.kind).or_default() += 1;
    }
    if kinds.is_empty() {
        return Ok(None);
    }
    let found: Vec<String> = kinds
        .iter()
        .map(|(kind, count)| format!("{count} {kind}"))
        .collect();
    let reason = format!(
        "Edge.Cuts already holds other shapes ({})",
        found.join(", ")
    );
    Err(CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_string(),
            reasons: vec![reason.clone()],
        },
        format!(
            "No outline was added: {reason}, and a second outline would make the board invalid. \
             The requested outline itself is valid. To replace the old one, cutouts included, \
             call {CLEAR_ADVICE}, first with dry_run, then call {OPERATION} again."
        ),
    ))
}

// ─── Closed file ─────────────────────────────────────────────────────────────

/// The item in KiCad's own layout.
fn to_sexp(edge: &Edge) -> String {
    let at = |tag: &str, (x, y): Vertex| {
        format!("\n\t\t({tag} {} {})", fmt_mm(to_mm(x)), fmt_mm(to_mm(y)))
    };
    let (kind, points) = match *edge {
        Edge::Line { start, end } => ("gr_line", at("start", start) + &at("end", end)),
        Edge::Arc { start, mid, end } => (
            "gr_arc",
            at("start", start) + &at("mid", mid) + &at("end", end),
        ),
    };
    format!(
        "\n\t({kind}{points}\n\t\t(stroke\n\t\t\t(width {})\n\t\t\t(type solid)\n\t\t)\n\t\t\
         (layer \"{EDGE_CUTS}\")\n\t\t(uuid \"{}\")\n\t)",
        fmt_mm(LINE_WIDTH_MM),
        uuid::Uuid::new_v4(),
    )
}

fn current_format(board: &BoardText) -> Result<(), String> {
    board
        .tree()
        .find("version")
        .and_then(|version| version.get_f64(1))
        .filter(|version| *version as i64 >= OLDEST_FORMAT)
        .map(|_| ())
        .ok_or_else(|| {
            "its format is older than KiCad 8; save it in a current KiCad first".to_string()
        })
}

/// The board text with the outline added, and the outline as read back from it.
fn with_outline(board: &BoardText, outline: &Outline) -> Result<(String, Present), String> {
    let added = outline.edges().len();
    let block: String = outline.edges().iter().map(to_sexp).collect();
    let (updated, position) = board.with_last_item(&block)?;
    let after = BoardText::read(&updated, SAVED_REVISION)?;
    let unchanged = children(after.tree())
        .iter()
        .enumerate()
        .filter(|(index, _)| !(position..position + added).contains(index))
        .map(|(_, node)| node)
        .eq(children(board.tree()));
    let present = present(&after, outline, false)
        .filter(|_| unchanged)
        .ok_or("the planned text would not add exactly this outline")?;
    Ok((updated, present))
}

// ─── Live board ──────────────────────────────────────────────────────────────

fn to_message(edge: &Edge) -> anyhow::Result<prost_types::Any> {
    let mm = |(x, y): Vertex| (to_mm(x), to_mm(y));
    let shape = match *edge {
        Edge::Line { start, end } => {
            let ((x1, y1), (x2, y2)) = (mm(start), mm(end));
            builders::board_segment(EDGE_CUTS, LINE_WIDTH_MM, x1, y1, x2, y2)?
        }
        Edge::Arc { start, mid, end } => {
            let ((x1, y1), (xm, ym), (x2, y2)) = (mm(start), mm(mid), mm(end));
            builders::board_arc(EDGE_CUTS, LINE_WIDTH_MM, x1, y1, xm, ym, x2, y2)?
        }
    };
    Ok(builders::pack_any(&shape, SHAPE_TYPE))
}

/// What became of a live request. Everything after the commit has to be a value:
/// an error out of the live call is reported as "the board file was not
/// modified", or may even lead to a file edit.
enum LiveAddition {
    Present(Present),
    Refused(CallToolResult),
    Uncertain(String),
}

fn add_live(
    client: &KiCadIpcClient,
    document: DocumentSpecifier,
    outline: &Outline,
) -> anyhow::Result<LiveAddition> {
    let text = client.document_text_in(document.clone())?;
    let before = BoardText::read_live(&text)?;
    match check(&before, outline) {
        Err(refusal) => return Ok(LiveAddition::Refused(refusal)),
        Ok(Some(present)) => return Ok(LiveAddition::Present(present)),
        Ok(None) => {}
    }
    let messages = outline
        .edges()
        .iter()
        .map(to_message)
        .collect::<anyhow::Result<Vec<_>>>()?;
    // An error inside drops the commit, so no part of the outline stays.
    let committed =
        client.run_commit_recovering_in(document.clone(), "Add board outline", |client| {
            if has_live_edge_cuts(client, &document)? {
                return Err(EdgeCutsChanged.into());
            }
            client.create_items_in(document.clone(), messages)
        });
    if let Err(error) = committed {
        let dropped = error.downcast_ref::<IpcOutcomeUnknown>().is_none();
        return if dropped && error.downcast_ref::<EdgeCutsChanged>().is_some() {
            Ok(LiveAddition::Refused(changed_meanwhile()))
        } else {
            Err(error)
        };
    }

    let text = match read_when_ready(client, &document) {
        Ok(text) => text,
        Err(error) => return Ok(unread(&error)),
    };
    let after = match BoardText::read_live(&text) {
        Ok(after) => after,
        Err(error) => return Ok(unread(&error)),
    };
    Ok(match present(&after, outline, false) {
        Some(present) => LiveAddition::Present(present),
        None => LiveAddition::Uncertain(format!(
            "the shapes on Edge.Cuts are not the outline requested: {}",
            new_shapes(&before, &after)
        )),
    })
}

/// Stops the commit when somebody drew on Edge.Cuts after the board was read.
#[derive(Debug, thiserror::Error)]
#[error("Edge.Cuts got a shape during the call")]
struct EdgeCutsChanged;

fn has_live_edge_cuts(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
) -> anyhow::Result<bool> {
    for item in client.get_items_in(document.clone(), KiCadObjectType::KotPcbShape)? {
        if builders::any_is(&item, SHAPE_TYPE) {
            let shape = BoardGraphicShape::decode(item.value.as_slice())?;
            if shape.layer == BoardLayer::BlEdgeCuts as i32 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn changed_meanwhile() -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target: EDGE_CUTS.to_string(),
            reason: EdgeCutsChanged.to_string(),
        },
        format!("No outline was added: {EdgeCutsChanged}. Call again to see what is there."),
    )
}

fn unread(error: &anyhow::Error) -> LiveAddition {
    LiveAddition::Uncertain(format!("the board could not be read back ({error:#})"))
}

fn new_shapes(before: &BoardText, after: &BoardText) -> String {
    let known: HashSet<Option<String>> = edge_items(before)
        .into_iter()
        .map(|item| item.uuid)
        .collect();
    let new: Vec<String> = edge_items(after)
        .into_iter()
        .filter(|item| !known.contains(&item.uuid))
        .map(|item| {
            let uuid = item.uuid.as_deref().unwrap_or("without a UUID");
            format!("{} {uuid}", item.kind)
        })
        .collect();
    if new.is_empty() {
        "no new shape is there".to_string()
    } else {
        new.join(", ")
    }
}

// ─── Handler ─────────────────────────────────────────────────────────────────

async fn handle_add_board_outline_path(
    args: &Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    if board.extension().and_then(|extension| extension.to_str()) != Some("kicad_pcb") {
        return Ok(invalid_arg("board", "must name a .kicad_pcb file"));
    }
    let outline = match requested_outline(args) {
        Ok(outline) => outline,
        Err(refusal) => return Ok(refusal),
    };

    let live_outline = outline.clone();
    let observed = live_board::observe(ctx, &board, move |client, document| {
        add_live(client, document, &live_outline)
    })
    .await?;
    let reason = match board_write_route(&board, "board outline", observed) {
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
    let text = BoardText::read(&content, SAVED_REVISION)
        .and_then(|text| current_format(&text).map(|()| text));
    let text = match text {
        Ok(text) => text,
        Err(reason) => return Ok(unusable_board(&board, &reason)),
    };
    let present = match check(&text, &outline) {
        Ok(Some(present)) => present,
        Ok(None) => match with_outline(&text, &outline) {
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
    let arcs = present
        .edges
        .iter()
        .filter(|edge| matches!(edge, Edge::Arc { .. }))
        .count();
    let (x_min, y_min, x_max, y_max) = bounds(&present.edges);
    let note = if present.footprints.is_empty() {
        NOTE.to_string()
    } else {
        format!("{FOOTPRINT_NOTE} {NOTE}")
    };
    json!({
        "already_present": present.already,
        "uuids": present.uuids,
        "line_count": present.edges.len() - arcs,
        "arc_count": arcs,
        "bbox": {
            "x_min": round6(x_min), "y_min": round6(y_min),
            "x_max": round6(x_max), "y_max": round6(y_max)
        },
        "width": round6(x_max - x_min),
        "height": round6(y_max - y_min),
        "footprints_with_edge_cuts": present.footprints,
        "note": note,
    })
}

/// The box around all edges, as `(x_min, y_min, x_max, y_max)` in mm.
fn bounds(edges: &[Edge]) -> (f64, f64, f64, f64) {
    edges
        .iter()
        .map(|edge| edge.bounds())
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
        .unwrap_or_default()
}

fn uncertain_addition(board: &Path, reason: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::MutationOutcomeUncertain {
            operation: OPERATION.to_string(),
            path: board.display().to_string(),
            reason: reason.to_string(),
        },
        format!(
            "KiCad may have added the outline or a part of it: {reason}. Before retrying, list \
             the shapes with {CLEAR_ADVICE} and dry_run, and compare them with the request."
        ),
    )
}
