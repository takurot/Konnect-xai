//! `pcb_board` toolset — board setup, layers, outlines, zones, and board-level items.
//!
//! Most operations use S-expression file manipulation so they work without a running
//! KiCad instance. `get_board_info` tries the IPC API first, falling back to parsing
//! the file; `get_layer_list` and `get_board_extents` read through the board-source
//! seam (`board_source`). Each reports which source it used —
//! the file is the last save, so it disagrees with the IPC-backed writers here
//! whenever KiCad holds unsaved edits.

use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;
use crate::tools::board_source::{self, BoardSource};
use crate::tools::live_board::{self, LiveBoard};
use crate::tools::{
    get_path, opt_str_list, require_f64, require_str, with_board_ipc_classified, ToolContext,
    ToolDef,
};
use konnect_ipc::builders;
use konnect_sexp::{
    geometry::{fmt_mm, round6},
    parser::{parse_sexp, SexpNode},
    writer::{
        apply_edits, find_block_with_leading_whitespace, find_direct_child_blocks, new_uuid,
        write_atomic_if_unchanged, SexpEdit,
    },
};
use serde_json::json;
use std::path::Path;

use super::edge_cuts_outline::{mm_to_nm, split_outline, NmBox, NmPoint};

// Build the 4 Edge.Cuts segments forming a rectangle, packed as Any for create_items.
fn rect_outline_items(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    w: f64,
) -> anyhow::Result<Vec<prost_types::Any>> {
    let sides = [
        (x1, y1, x2, y1),
        (x2, y1, x2, y2),
        (x2, y2, x1, y2),
        (x1, y2, x1, y1),
    ];
    sides
        .iter()
        .map(|&(a, b, c, d)| {
            Ok(builders::pack_any(
                &builders::board_segment("Edge.Cuts", w, a, b, c, d)?,
                "kiapi.board.types.BoardGraphicShape",
            ))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
enum OutlinePrimitive {
    Line {
        start: (f64, f64),
        end: (f64, f64),
    },
    Arc {
        start: (f64, f64),
        mid: (f64, f64),
        end: (f64, f64),
    },
}

fn push_outline_line(primitives: &mut Vec<OutlinePrimitive>, start: (f64, f64), end: (f64, f64)) {
    if (start.0 - end.0).abs() > f64::EPSILON || (start.1 - end.1).abs() > f64::EPSILON {
        primitives.push(OutlinePrimitive::Line { start, end });
    }
}

fn rounded_rectangle_outline(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    radius: f64,
) -> Result<Vec<OutlinePrimitive>, (&'static str, String)> {
    if ![x1, y1, x2, y2, radius].into_iter().all(f64::is_finite) {
        return Err((
            "corner_radius",
            "coordinates and corner_radius must be finite".to_string(),
        ));
    }
    let (left, right) = (x1.min(x2), x1.max(x2));
    let (top, bottom) = (y1.min(y2), y1.max(y2));
    let width = right - left;
    let height = bottom - top;
    if width <= 0.0 {
        return Err(("x2", "must differ from x1".to_string()));
    }
    if height <= 0.0 {
        return Err(("y2", "must differ from y1".to_string()));
    }
    if radius < 0.0 {
        return Err(("corner_radius", "must be zero or greater".to_string()));
    }
    let maximum = width.min(height) / 2.0;
    if radius > maximum {
        return Err((
            "corner_radius",
            format!("{radius} mm exceeds half the shorter side ({maximum} mm)"),
        ));
    }

    if radius == 0.0 {
        return Ok(vec![
            OutlinePrimitive::Line {
                start: (left, top),
                end: (right, top),
            },
            OutlinePrimitive::Line {
                start: (right, top),
                end: (right, bottom),
            },
            OutlinePrimitive::Line {
                start: (right, bottom),
                end: (left, bottom),
            },
            OutlinePrimitive::Line {
                start: (left, bottom),
                end: (left, top),
            },
        ]);
    }

    let diagonal_offset = radius * (1.0 - std::f64::consts::FRAC_1_SQRT_2);
    let mut primitives = Vec::with_capacity(8);

    push_outline_line(&mut primitives, (left + radius, top), (right - radius, top));
    primitives.push(OutlinePrimitive::Arc {
        start: (right - radius, top),
        mid: (right - diagonal_offset, top + diagonal_offset),
        end: (right, top + radius),
    });
    push_outline_line(
        &mut primitives,
        (right, top + radius),
        (right, bottom - radius),
    );
    primitives.push(OutlinePrimitive::Arc {
        start: (right, bottom - radius),
        mid: (right - diagonal_offset, bottom - diagonal_offset),
        end: (right - radius, bottom),
    });
    push_outline_line(
        &mut primitives,
        (right - radius, bottom),
        (left + radius, bottom),
    );
    primitives.push(OutlinePrimitive::Arc {
        start: (left + radius, bottom),
        mid: (left + diagonal_offset, bottom - diagonal_offset),
        end: (left, bottom - radius),
    });
    push_outline_line(
        &mut primitives,
        (left, bottom - radius),
        (left, top + radius),
    );
    primitives.push(OutlinePrimitive::Arc {
        start: (left, top + radius),
        mid: (left + diagonal_offset, top + diagonal_offset),
        end: (left + radius, top),
    });
    Ok(primitives)
}

fn outline_items(
    primitives: &[OutlinePrimitive],
    width: f64,
) -> anyhow::Result<Vec<prost_types::Any>> {
    primitives
        .iter()
        .map(|primitive| {
            let shape = match primitive {
                OutlinePrimitive::Line { start, end } => {
                    builders::board_segment("Edge.Cuts", width, start.0, start.1, end.0, end.1)?
                }
                OutlinePrimitive::Arc { start, mid, end } => builders::board_arc(
                    "Edge.Cuts",
                    width,
                    start.0,
                    start.1,
                    mid.0,
                    mid.1,
                    end.0,
                    end.1,
                )?,
            };
            Ok(builders::pack_any(
                &shape,
                "kiapi.board.types.BoardGraphicShape",
            ))
        })
        .collect()
}

/// What a board-mutating tool should do after its IPC attempt.
pub(crate) enum BoardWrite<T = ()> {
    /// KiCAD applied the change; report `"source": "ipc"`. Carries whatever the
    /// IPC call returned, for tools that echo it back — the placed footprint,
    /// for instance.
    Ipc(T),
    /// No live KiCad is holding this board and it was not observed live
    /// during the current server session; proceed with the S-expression path.
    /// Carries *why*, because the caller's user has a different next move for
    /// each — start KiCad, or open this board in the one already running.
    File(NoLiveBoard),
    /// KiCAD answered and refused. The caller must return this result and must
    /// NOT touch the file.
    Refused(CallToolResult),
}

/// Why no live KiCad took the write, for the callers that say so.
#[derive(Debug)]
pub(crate) enum NoLiveBoard {
    /// The request never reached KiCad.
    Unreachable,
    /// KiCad answered and holds another project, or none. Carries that
    /// answer, which names the boards it does hold.
    NotOpen(String),
}

impl NoLiveBoard {
    /// The premise sentence an IPC-only tool leads its refusal with.
    pub(crate) fn premise(&self) -> String {
        match self {
            Self::Unreachable => "KiCad IPC is unreachable.".to_string(),
            Self::NotOpen(answer) => format!("KiCad is reachable but {answer}."),
        }
    }

    /// Stable machine-readable evidence for why a direct file edit was allowed.
    pub(crate) fn evidence(&self) -> serde_json::Value {
        match self {
            Self::Unreachable => json!({
                "kind": "transport_unreachable",
                "message": "KiCad IPC is unreachable and no exact-board sibling lock was present."
            }),
            Self::NotOpen(answer) => json!({
                "kind": "board_not_open",
                "message": answer
            }),
        }
    }

    /// User-facing warning derived from the same classification that unlocked
    /// the file path. Do not collapse these cases: their recovery steps differ.
    pub(crate) fn warning(&self) -> String {
        let observed = match self {
            Self::Unreachable => {
                "KiCad IPC was unreachable, so Konnect could not contact a live editor; no exact-board sibling lock was present.".to_string()
            }
            Self::NotOpen(answer) => format!("KiCad was reachable, and {answer}"),
        };
        format!(
            "{observed} This board has not been observed live during the current Konnect server \
             session, so Konnect edited the saved board file directly. If KiCad crashed or was \
             force-quit before this server started, reconcile any unsaved work before relying on \
             this change. Reload the file in KiCad before editing it there."
        )
    }
}

/// Run `f` over IPC against the board named by `board_path`, deciding what the
/// caller may do next.
///
/// Two failure modes that used to look alike are kept apart here, both of which
/// silently corrupted work before:
///
/// * The board reached over IPC is whichever one KiCAD has open, so a request
///   naming a *different* board would edit the wrong one — `ensure_board_is_active`
///   rejects that up front (issue: `add_board_outline` writing into the open board).
/// * A file-only edit is invisible to a KiCAD holding this board open and is
///   discarded by its next save. So the fallback gate is the typed transport
///   classification, never a text match. A KiCad that answers — even with an
///   error — fails closed unless it proves this board is not open. An unreachable
///   transport permits the file path when this server has never observed the
///   board live, or when a previously observed exact-board lock has vanished
///   after a clean editor close.
/// * A reachable KiCAD that does not hold this board is a third answer, not a
///   refusal: it has no unsaved state for a board it never opened, so the file
///   is authoritative and the edit proceeds there.
pub(crate) async fn attempt_ipc_write<T, F>(
    ctx: &ToolContext,
    board_path: &std::path::Path,
    what: &str,
    f: F,
) -> anyhow::Result<BoardWrite<T>>
where
    T: Send + 'static,
    F: FnOnce(&konnect_ipc::client::KiCadIpcClient) -> anyhow::Result<T> + Send + 'static,
{
    let observed = live_board::observe(ctx, board_path, move |client, _| f(client)).await?;
    Ok(board_write_route(board_path, what, observed))
}

/// What a write may do after [`live_board::observe`]: the one owner of that
/// decision, shared by [`attempt_ipc_write`] and by tools that need the bound
/// document inside the live call and therefore observe the board themselves.
pub(crate) fn board_write_route<T>(
    board_path: &std::path::Path,
    what: &str,
    observed: LiveBoard<T>,
) -> BoardWrite<T> {
    match observed {
        LiveBoard::Answered(value) => BoardWrite::Ipc(value),
        LiveBoard::Recovered(message) => {
            BoardWrite::Refused(crate::tools::ipc_recovered_result(&message))
        }
        LiveBoard::Uncertain(message) => {
            BoardWrite::Refused(crate::tools::ipc_uncertain_result(&message))
        }
        // An endpoint that served no board is mapped exactly as a
        // rejection, which is what it was before those cases had names —
        // `observed_live` and `absence` deliberately unread here. Whether
        // a write should instead treat a proven-absent editor as
        // permission is #577's question, not this one's.
        LiveBoard::Rejected(message) | LiveBoard::Unserved { message, .. } => {
            BoardWrite::Refused(CallToolResult::error(format!(
                "KiCAD rejected the {what} over IPC: {message}. \
             The board file was not modified — KiCAD is reachable and may hold this \
             board open, so editing the file directly could be silently overwritten."
            )))
        }
        LiveBoard::NotOpen { message, .. } => BoardWrite::File(NoLiveBoard::NotOpen(message)),
        LiveBoard::Unresolved(error) => {
            BoardWrite::Refused(crate::tools::ipc_target_error_result(&error))
        }
        // A lock outranks the never-reached verdict: it is persistent evidence
        // that an editor may hold newer state even where no IPC session ever did.
        LiveBoard::NeverReached(_) => match board_lock_refusal(board_path) {
            Some(refusal) => BoardWrite::Refused(refusal),
            None => BoardWrite::File(NoLiveBoard::Unreachable),
        },
        // A lock outranks this verdict too, but only when the transport is
        // what went away: it is then the more specific evidence, and
        // `reason` is machine-readable, so which one a client sees must not
        // depend on how the arms were folded.
        LiveBoard::LostAfterObservation {
            situation,
            ipc_unreachable,
        } => BoardWrite::Refused(lost_board_refusal(board_path, situation, ipc_unreachable)),
    }
}

/// A board observed live and now out of reach. When the transport is what
/// went away, a sibling lock is the more specific evidence and names itself in
/// `reason` — which is machine-readable, so which one a client sees must not
/// depend on how the gate folded its arms.
fn lost_board_refusal(
    board_path: &std::path::Path,
    situation: &str,
    ipc_unreachable: bool,
) -> CallToolResult {
    ipc_unreachable
        .then(|| board_lock_refusal(board_path))
        .flatten()
        .unwrap_or_else(|| {
            unsafe_file_fallback(board_path, live_board::PREVIOUSLY_OBSERVED_LIVE, situation)
        })
}

/// The refusal both write gates share. `reason` is stable machine-readable
/// evidence; `situation` explains that evidence and the recovery boundary to
/// a person.
fn unsafe_file_fallback(
    board_path: &std::path::Path,
    reason: &str,
    situation: &str,
) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::UnsafeFileFallback {
            path: board_path.display().to_string(),
            reason: reason.to_string(),
        },
        format!(
            "{situation} The saved board file may be older than unsaved editor state, so \
             Konnect did not modify it. Reopen or recover the board in KiCad, reconcile it, \
             and save the authoritative state. If KiCad was deliberately closed cleanly, \
             restart Konnect only after confirming that the saved file is authoritative."
        ),
    )
}

/// A KiCad sibling lock is persistent evidence that the saved board may not be
/// authoritative even when this server has never reached the editor. Lock
/// contents do not prove process ownership or freshness, so both an observed
/// lock and an inspection failure veto the unreachable-IPC file fallback.
fn board_lock_refusal(board_path: &std::path::Path) -> Option<CallToolResult> {
    board_lock_refusal_from(board_path, live_board::editor_lock(board_path))
}

fn board_lock_refusal_from(
    board_path: &std::path::Path,
    observed: live_board::EditorLock,
) -> Option<CallToolResult> {
    match observed {
        live_board::EditorLock::Absent => None,
        live_board::EditorLock::Present(lock_path) => Some(unsafe_file_fallback(
            board_path,
            "kicad_lock_present",
            &format!(
                "KiCad sibling lock '{}' is present; its contents cannot prove whether an editor \
                 still owns newer in-memory state.",
                lock_path.display()
            ),
        )),
        live_board::EditorLock::Unreadable(lock_path, error) => Some(unsafe_file_fallback(
            board_path,
            "kicad_lock_unreadable",
            &format!(
                "KiCad sibling lock '{}' could not be inspected ({error}); its absence cannot be \
                 established.",
                lock_path.display()
            ),
        )),
    }
}

/// Refuse a direct file edit when KiCAD is reachable AND holds this very
/// board open: pcbnew saves from its in-memory state, so the file edit would
/// be silently discarded on its next save — success reported, nothing kept
/// (#192). For tools with no IPC implementation this guard is the honest
/// alternative to [`attempt_ipc_write`]'s fallback. A reachable KiCAD holding
/// a *different* board (or none) does not interfere with this file. An
/// unreachable transport also proceeds after shared board-session evidence
/// proves a clean close of this previously observed board.
pub(crate) async fn refuse_if_board_open_in_kicad(
    ctx: &ToolContext,
    board_path: &std::path::Path,
    what: &str,
) -> anyhow::Result<Option<CallToolResult>> {
    Ok(
        match live_board::observe(ctx, board_path, |_, _| Ok(())).await? {
            LiveBoard::Answered(()) => Some(CallToolResult::error(format!(
                "KiCAD currently holds this board open, and a {what} written to the file would \
                 be discarded by KiCAD's next save. Close the board in KiCAD (or make the edit \
                 there) and retry — this tool has no IPC path for a live board yet."
            ))),
            // KiCad answered at all, so it may hold this board; a rejection is
            // not the proof of absence this guard needs, and it is not proof of
            // presence either. It refuses nothing.
            //
            // An endpoint that served no board lands here for the same reason
            // it does in `attempt_ipc_write`: preserved as it was before those
            // cases had names, not decided. These two gates disagree about what
            // it permits, and that disagreement is #577's to settle.
            LiveBoard::Rejected(_) | LiveBoard::Unserved { .. } | LiveBoard::NotOpen { .. } => None,
            LiveBoard::Uncertain(message) => Some(crate::tools::ipc_uncertain_result(&message)),
            LiveBoard::Recovered(message) => Some(crate::tools::ipc_recovered_result(&message)),
            LiveBoard::Unresolved(error) => Some(crate::tools::ipc_target_error_result(&error)),
            LiveBoard::NeverReached(_) => board_lock_refusal(board_path),
            LiveBoard::LostAfterObservation {
                situation,
                ipc_unreachable,
            } => Some(lost_board_refusal(board_path, situation, ipc_unreachable)),
        },
    )
}

// ─── Zone construction, shared by `add_zone` and its `add_copper_pour` alias ──

/// KiCad's own defaults for a freshly drawn zone. Shared by both tools so the
/// two cannot hand out different copper for the same request — they used to
/// disagree on `min_width` (0.2 vs 0.25).
pub(crate) const DEFAULT_ZONE_CLEARANCE_MM: f64 = 0.2;
pub(crate) const DEFAULT_ZONE_MIN_WIDTH_MM: f64 = 0.2;

/// Warning for a board operation that has no live IPC implementation. Its
/// preflight established only that no live KiCad is holding this board.
pub(crate) const FILE_ONLY_EDIT_WARNING: &str =
    "No live KiCad is holding this board, and it has not been observed live during the current \
     Konnect server session, and no KiCad sibling lock was present, so Konnect edited the saved \
     board file directly. If KiCad crashed or was force-quit before this server started without \
     leaving a lock, reconcile any unsaved work before relying on this change. Reload the file in \
     KiCad before editing it there.";

/// The `pad_connection` argument in both the representations it needs: the IPC
/// enum and the token KiCad's `(connect_pads …)` takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PadConnection {
    Solid,
    Thermal,
    None,
}

impl PadConnection {
    /// `thermal` is KiCad's default for a new zone, so it is ours.
    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("thermal") {
            "solid" => Ok(Self::Solid),
            "thermal" => Ok(Self::Thermal),
            "none" => Ok(Self::None),
            other => Err(format!(
                "Unknown pad_connection '{other}'. Expected 'solid', 'thermal' or 'none'."
            )),
        }
    }

    fn as_ipc(self) -> konnect_ipc::gen::kiapi::board::types::ZoneConnectionStyle {
        use konnect_ipc::gen::kiapi::board::types::ZoneConnectionStyle;
        match self {
            Self::Solid => ZoneConnectionStyle::ZcsFull,
            Self::Thermal => ZoneConnectionStyle::ZcsThermal,
            Self::None => ZoneConnectionStyle::ZcsNone,
        }
    }

    /// The token between `connect_pads` and its `(clearance …)`. Thermal is
    /// spelled by writing nothing at all — that is how the file format says
    /// "the default".
    fn sexp_token(self) -> &'static str {
        match self {
            Self::Solid => " yes",
            Self::Thermal => "",
            Self::None => " no",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Thermal => "thermal",
            Self::None => "none",
        }
    }
}

/// The JSON schema both zone tools advertise. One definition so `add_zone` and
/// `add_copper_pour` cannot drift apart again.
pub(crate) fn zone_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "board":      { "type": "string", "description": "Path to the .kicad_pcb file" },
            "net_name":   { "type": "string", "description": "Net name (e.g. 'GND')" },
            "layer":      { "type": "string", "description": "Copper layer (e.g. 'F.Cu')" },
            "points": {
                "type": "array",
                "description": "Vertices of a simple (non-self-intersecting) polygon as [{x, y}], in mm",
                "minItems": 3,
                "items": { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" } }, "required": ["x", "y"] }
            },
            "clearance":  { "type": "number", "description": "Zone clearance in mm", "default": DEFAULT_ZONE_CLEARANCE_MM, "exclusiveMinimum": 0 },
            "min_width":  { "type": "number", "description": "Minimum fill width in mm", "default": DEFAULT_ZONE_MIN_WIDTH_MM, "exclusiveMinimum": 0 },
            "name":       { "type": "string", "description": "Optional zone name, as shown in pcbnew's zone properties" },
            "priority":   { "type": "integer", "description": "Higher priority wins where zones overlap", "default": 0, "minimum": 0 },
            "pad_connection": {
                "type": "string",
                "description": "How the pour attaches to pads on its net",
                "enum": ["solid", "thermal", "none"],
                "default": "thermal"
            }
        },
        "required": ["board", "net_name", "layer", "points"]
    })
}

/// A zone written to the file has no `filled_polygon`, so nothing plotted
/// from the saved board shows the pour until something fills it (#128).
const ZONE_FILL_INSTRUCTIONS: &str =
    "The zone was written unfilled: Gerbers and other plots from the saved file contain no \
     copper for it yet. Fill it by opening the board in KiCad and refilling zones (B), by \
     calling refill_zones while KiCad holds the board, or with \
     `kicad-cli pcb drc --refill-zones --save-board <board>`.";

/// An optional length in mm that must be a finite number above zero.
fn positive_mm(args: &serde_json::Value, key: &str, default: f64) -> Result<f64, CallToolResult> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(default),
        Some(value) => match value.as_f64() {
            Some(mm) if mm.is_finite() && mm > 0.0 => Ok(mm),
            _ => Err(crate::tools::invalid_arg(
                key,
                "must be a number greater than 0 (mm)",
            )),
        },
    }
}

/// The zone outline, refused unless every vertex is numeric and the closed
/// polygon is simple. KiCad fills a bow-tie outline unpredictably.
fn zone_outline(args: &serde_json::Value) -> Result<Vec<(f64, f64)>, CallToolResult> {
    simple_outline(outline_vertices(args)?)
}

/// The `points` argument as numbers.
pub(super) fn outline_vertices(
    args: &serde_json::Value,
) -> Result<Vec<(f64, f64)>, CallToolResult> {
    let Some(raw) = args["points"].as_array() else {
        return Err(crate::tools::invalid_arg(
            "points",
            "must be a list of {x, y} vertices",
        ));
    };
    raw.iter()
        .map(|p| Some((p["x"].as_f64()?, p["y"].as_f64()?)))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            crate::tools::invalid_arg("points", "every vertex needs numeric 'x' and 'y'")
        })
}

/// `points` without repeated vertices, provided they form a simple polygon.
pub(super) fn simple_outline(
    mut points: Vec<(f64, f64)>,
) -> Result<Vec<(f64, f64)>, CallToolResult> {
    // Repeated vertices, including one that closes the outline by repeating
    // the first, describe the same polygon.
    points.dedup();
    if points.len() > 3 && points.first() == points.last() {
        points.pop();
    }
    if points.len() < 3 {
        return Err(crate::tools::invalid_arg(
            "points",
            "an outline requires at least 3 points",
        ));
    }
    if !is_simple_polygon(&points) {
        return Err(crate::tools::invalid_arg(
            "points",
            "the outline must not self-intersect or collapse to zero area",
        ));
    }
    Ok(points)
}

/// Whether the closed polygon has nonzero area and no two edges meet except
/// adjacent edges at their shared vertex.
pub(super) fn is_simple_polygon(points: &[(f64, f64)]) -> bool {
    type P = (f64, f64);
    let cross = |o: P, a: P, b: P| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let on_segment = |p: P, a: P, b: P| {
        p.0 >= a.0.min(b.0) && p.0 <= a.0.max(b.0) && p.1 >= a.1.min(b.1) && p.1 <= a.1.max(b.1)
    };
    let touches = |a: P, b: P, c: P, d: P| {
        let (d1, d2) = (cross(c, d, a), cross(c, d, b));
        let (d3, d4) = (cross(a, b, c), cross(a, b, d));
        if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
            return true;
        }
        (d1 == 0.0 && on_segment(a, c, d))
            || (d2 == 0.0 && on_segment(b, c, d))
            || (d3 == 0.0 && on_segment(c, a, b))
            || (d4 == 0.0 && on_segment(d, a, b))
    };
    let n = points.len();
    let edge = |i: usize| (points[i], points[(i + 1) % n]);
    let doubled_area: f64 = (0..n)
        .map(|i| {
            let (a, b) = edge(i);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    if doubled_area == 0.0 {
        return false;
    }
    for i in 0..n {
        let (a, b) = edge(i);
        if a == b {
            return false;
        }
        for j in i + 1..n {
            let (c, d) = edge(j);
            let adjacent = j == i + 1 || (i == 0 && j == n - 1);
            if adjacent {
                let (shared, far, other) = if j == i + 1 { (b, a, d) } else { (a, b, c) };
                // Adjacent edges share one vertex; they may not fold back
                // over each other.
                if cross(shared, far, other) == 0.0
                    && (on_segment(other, shared, far) || on_segment(far, shared, other))
                {
                    return false;
                }
            } else if touches(a, b, c, d) {
                return false;
            }
        }
    }
    true
}

/// Nets some item other than a zone carries on a KiCad 10 board: pads,
/// tracks, vias. A zone's own net proves nothing, it may be the same typo.
fn nets_carried_by_board_items(tree: &SexpNode) -> std::collections::HashSet<String> {
    tree.children()
        .unwrap_or(&[])
        .iter()
        .filter(|child| child.head() != Some("zone"))
        .flat_map(konnect_sexp::net::collect_net_keys)
        .collect()
}

// ─── Board graphics ───────────────────────────────────────────────────────────

/// The graphic kinds `delete_graphics` names, in the vocabulary both the live
/// and the file reader answer in.
///
/// `shape` is the live path's fallback for a shape KiCad sends with no
/// geometry (`konnect_ipc::client::shape_kind_and_origin`); it is in the list
/// so that everything the tool can *report* is also something a `types` filter
/// can *select* — otherwise such an item would be undeletable by kind.
const GRAPHIC_KINDS: [&str; 10] = [
    "line",
    "rect",
    "arc",
    "circle",
    "poly",
    "curve",
    "shape",
    "text",
    "textbox",
    "dimension",
];

/// The kind name for a board file's top-level graphic block, or `None` for
/// anything that is not a graphic — footprints, zones, tracks, the setup
/// block. `(image …)` is deliberately absent: KiCad 10's `ReferenceImage`
/// message is an empty placeholder, so the live path cannot see one and
/// deleting it from the file only would make the two paths disagree.
fn graphic_kind(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "gr_line" => "line",
        "gr_rect" => "rect",
        "gr_arc" => "arc",
        "gr_circle" => "circle",
        "gr_poly" => "poly",
        "gr_curve" => "curve",
        "gr_text" => "text",
        "gr_text_box" => "textbox",
        "dimension" => "dimension",
        _ => return None,
    })
}

/// The head tag of a `(tag …)` block, without parsing it.
fn block_tag(block: &str) -> Option<&str> {
    let after_paren = block.strip_prefix('(')?;
    let end = after_paren
        .find(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .unwrap_or(after_paren.len());
    Some(&after_paren[..end])
}

/// A graphic read out of a board file, with the byte range to cut to delete it.
struct FileGraphic {
    uuid: String,
    kind: &'static str,
    layer: String,
    origin: Option<(f64, f64)>,
    /// Byte range of the block including its leading whitespace, so deleting
    /// it leaves no blank line behind.
    span: (usize, usize),
}

/// The first defining point of a graphic block: a segment's `start`, a
/// circle's `center`, a text's `at`, or a polygon's first vertex.
fn block_origin(node: &SexpNode) -> Option<(f64, f64)> {
    for tag in ["start", "center", "at"] {
        if let Some(point) = node.find(tag) {
            if let (Some(x), Some(y)) = (point.get_f64(1), point.get_f64(2)) {
                return Some((x, y));
            }
        }
    }
    let xy = node.find("pts")?.find("xy")?;
    Some((xy.get_f64(1)?, xy.get_f64(2)?))
}

/// Every top-level graphic in a board file, in file order.
///
/// Only direct children of `(kicad_pcb …)` count: a `gr_line` inside a
/// footprint belongs to that footprint, and this tool must never cut one out.
fn read_file_graphics(content: &str) -> Vec<FileGraphic> {
    find_direct_child_blocks(content, "kicad_pcb")
        .into_iter()
        .filter_map(|(start, end)| {
            // Read the head tag out of the slice before parsing: a board's
            // top-level blocks are overwhelmingly footprints, segments, vias,
            // and zones, and building an AST for each of those just to throw
            // it away parses most of the file for nothing.
            let kind = graphic_kind(block_tag(&content[start..end])?)?;
            let node = parse_sexp(&content[start..end]).ok()?;
            Some(FileGraphic {
                uuid: node.find_str("uuid").unwrap_or_default().to_string(),
                kind,
                layer: node.find_str("layer").unwrap_or_default().to_string(),
                origin: block_origin(&node),
                span: find_block_with_leading_whitespace(content, start).unwrap_or((start, end)),
            })
        })
        .collect()
}

/// The `delete_graphics` filter: a graphic matches when it satisfies every
/// filter given (unset filters match everything).
#[derive(Clone)]
struct GraphicFilter {
    uuids: Option<Vec<String>>,
    kinds: Option<Vec<String>>,
    layer: Option<String>,
}

impl GraphicFilter {
    fn matches(&self, uuid: &str, kind: &str, layer: &str) -> bool {
        self.uuids
            .as_ref()
            .is_none_or(|wanted| wanted.iter().any(|w| w == uuid))
            && self
                .kinds
                .as_ref()
                .is_none_or(|wanted| wanted.iter().any(|w| w == kind))
            && self.layer.as_ref().is_none_or(|wanted| wanted == layer)
    }

    fn is_empty(&self) -> bool {
        self.uuids.is_none() && self.kinds.is_none() && self.layer.is_none()
    }
}

// ─── S-expression format helpers ──────────────────────────────────────────────

fn canonical_board_layer(layer: &str) -> Result<String, CallToolResult> {
    let resolved = builders::try_layer_from_name(layer)
        .map_err(|error| crate::tools::invalid_arg("layer", &error.to_string()))?;
    builders::layer_name(resolved)
        .map(str::to_owned)
        .ok_or_else(|| crate::tools::invalid_arg("layer", "Layer has no canonical KiCad name"))
}

fn graphic_layer_argument(args: &serde_json::Value) -> Result<String, CallToolResult> {
    let name = match args.get("layer") {
        Some(serde_json::Value::String(name)) => name.as_str(),
        None => "F.SilkS",
        Some(_) => return Err(crate::tools::invalid_arg("layer", "must be a string")),
    };
    canonical_board_layer(name)
}

fn format_gr_line(x1: f64, y1: f64, x2: f64, y2: f64, layer: &str, width: f64) -> String {
    let uuid = new_uuid();
    let layer = konnect_sexp::quoted(layer);
    let x1 = fmt_mm(x1);
    let y1 = fmt_mm(y1);
    let x2 = fmt_mm(x2);
    let y2 = fmt_mm(y2);
    let width = fmt_mm(width);
    format!(
        "\n  (gr_line\n    (start {x1} {y1})\n    (end {x2} {y2})\n    \
         (stroke (width {width}) (type solid))\n    (layer {layer})\n    (uuid \"{uuid}\")\n  )"
    )
}

fn format_gr_arc(
    start: (f64, f64),
    mid: (f64, f64),
    end: (f64, f64),
    layer: &str,
    width: f64,
) -> String {
    let uuid = new_uuid();
    let layer = konnect_sexp::quoted(layer);
    let width = fmt_mm(width);
    format!(
        "\n  (gr_arc\n    (start {} {})\n    (mid {} {})\n    (end {} {})\n    \
         (stroke (width {width}) (type solid))\n    (layer {layer})\n    (uuid \"{uuid}\")\n  )",
        fmt_mm(start.0),
        fmt_mm(start.1),
        fmt_mm(mid.0),
        fmt_mm(mid.1),
        fmt_mm(end.0),
        fmt_mm(end.1)
    )
}

fn format_outline(primitives: &[OutlinePrimitive], layer: &str, width: f64) -> String {
    primitives
        .iter()
        .map(|primitive| match primitive {
            OutlinePrimitive::Line { start, end } => {
                format_gr_line(start.0, start.1, end.0, end.1, layer, width)
            }
            OutlinePrimitive::Arc { start, mid, end } => {
                format_gr_arc(*start, *mid, *end, layer, width)
            }
        })
        .collect::<Vec<_>>()
        .join("")
}

fn format_gr_text(
    text: &str,
    x: f64,
    y: f64,
    rot: f64,
    layer: &str,
    size: f64,
    mirrored: bool,
) -> String {
    let uuid = new_uuid();
    let layer = konnect_sexp::quoted(layer);
    let text = konnect_sexp::quoted(text);
    let x = fmt_mm(x);
    let y = fmt_mm(y);
    let rot = fmt_mm(rot);
    let size = fmt_mm(size);
    let justify = if mirrored { " (justify mirror)" } else { "" };
    format!(
        "\n  (gr_text {text}\n    (at {x} {y} {rot})\n    (layer {layer})\n    \
         (effects (font (size {size} {size}) (thickness 0.15)){justify})\n    \
         (uuid \"{uuid}\")\n  )"
    )
}

/// Every unplated mounting-hole footprint KiCad 10 ships in `MountingHole.pretty`
/// without a pad, keyed by drill diameter, spelled exactly as the library
/// spells it (#462).
///
/// Two conventions coexist in that library and neither is derivable from the
/// number: round sizes are `MountingHole_3mm` (no `.0`), metric-clearance
/// sizes carry the screw (`MountingHole_3.2mm_M3`), and a plain
/// `MountingHole_3.2mm` does not exist at all. Formatting the drill as
/// `{:.1}mm` wrote a name for the default call and for every integer size
/// that no stock KiCad resolves. Where a drill has both a plain and a screw
/// variant (2.7 mm), the plain one is used: the caller named a hole, not a
/// screw.
///
/// `every_shipped_name_exists_in_the_installed_library` checks this table
/// against the installed KiCad when one is present.
const MOUNTING_HOLE_NAMES: &[(f64, &str)] = &[
    (2.0, "MountingHole_2mm"),
    (2.1, "MountingHole_2.1mm"),
    (2.2, "MountingHole_2.2mm_M2"),
    (2.5, "MountingHole_2.5mm"),
    (2.7, "MountingHole_2.7mm"),
    (3.0, "MountingHole_3mm"),
    (3.2, "MountingHole_3.2mm_M3"),
    (3.5, "MountingHole_3.5mm"),
    (3.7, "MountingHole_3.7mm"),
    (4.0, "MountingHole_4mm"),
    (4.3, "MountingHole_4.3mm_M4"),
    (4.5, "MountingHole_4.5mm"),
    (5.0, "MountingHole_5mm"),
    (5.3, "MountingHole_5.3mm_M5"),
    (5.5, "MountingHole_5.5mm"),
    (6.0, "MountingHole_6mm"),
    (6.4, "MountingHole_6.4mm_M6"),
    (6.5, "MountingHole_6.5mm"),
    (8.4, "MountingHole_8.4mm_M8"),
];

#[derive(Clone)]
struct MountingHoleSpec {
    drill_diameter_mm: f64,
    reference: String,
    lib_id: String,
}

impl MountingHoleSpec {
    fn new(drill_diameter_mm: f64, reference: String) -> Option<Self> {
        mounting_hole_lib_id(drill_diameter_mm).map(|lib_id| Self {
            drill_diameter_mm,
            reference,
            lib_id,
        })
    }
}

/// Library identifier a mounting hole is placed under, or `None` when KiCad 10
/// ships no footprint for that drill. Shared by the IPC and file paths so the
/// two cannot drift.
fn mounting_hole_lib_id(drill_diameter_mm: f64) -> Option<String> {
    MOUNTING_HOLE_NAMES
        .iter()
        .find(|(drill, _)| (drill - drill_diameter_mm).abs() < 1e-6)
        .map(|(_, name)| format!("MountingHole:{name}"))
}

/// Structured refusal for a drill KiCad ships no mounting hole for. Writing a
/// name that does not resolve was the defect; the alternative is to say so
/// before touching the board.
fn mounting_hole_refusal(drill_diameter_mm: f64) -> CallToolResult {
    let shipped = MOUNTING_HOLE_NAMES
        .iter()
        .map(|(drill, _)| format!("{drill}"))
        .collect::<Vec<_>>()
        .join(", ");
    CallToolResult::error_kind(
        crate::mcp::error::ToolErrorKind::InvalidArgument {
            field: "drill_diameter".to_string(),
            reason: format!(
                "KiCad 10 ships no MountingHole footprint for a {drill_diameter_mm} mm drill; shipped \
                 drills are {shipped} mm"
            ),
        },
        format!(
            "No stock KiCad mounting hole has a {drill_diameter_mm} mm drill, so a footprint under that \
             name would not resolve. Shipped drill sizes: {shipped} mm. Nothing was written."
        ),
    )
}

/// Pad diameter of a `drill_d` mounting hole: equal to the drill, as KiCad's
/// own plain `MountingHole_*` footprints are — an unplated hole with no
/// annulus. The old `drill + 0.5` annulus matched no library footprint, so a
/// hole placed under a library name disagreed with that library's pad.
fn mounting_hole_pad_size(drill_diameter_mm: f64) -> f64 {
    drill_diameter_mm
}

/// The `Library:Footprint` id the board file carries for `reference`, read
/// back from the saved text rather than echoed from the request.
fn written_footprint_lib_id(content: &str, reference: &str) -> anyhow::Result<Option<String>> {
    let tree = konnect_sexp::parse_sexp(content)?;
    let matches = tree
        .find_all("footprint")
        .into_iter()
        .filter_map(|fp| {
            let named = fp.find_all("property").into_iter().any(|property| {
                property.get(1).and_then(|n| n.as_str()) == Some("Reference")
                    && property.get(2).and_then(|n| n.as_str()) == Some(reference)
            });
            if named {
                fp.get(1).and_then(|n| n.as_str()).map(str::to_string)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(None),
        [lib_id] => Ok(Some(lib_id.clone())),
        _ => anyhow::bail!("footprint reference '{reference}' is ambiguous after placement"),
    }
}

fn insert_mounting_hole_file(
    board_path: &Path,
    spec: &MountingHoleSpec,
    prepared: &super::pcb_components::PreparedFootprintPlacement,
) -> Result<String, CallToolResult> {
    if let Err(error) = prepared.insert_into_board(board_path) {
        if error.to_string().contains("already exists on the board") {
            return Err(CallToolResult::error_kind(
                crate::mcp::error::ToolErrorKind::InvalidArgument {
                    field: "reference".to_string(),
                    reason: format!(
                        "footprint reference '{}' already exists on the board",
                        spec.reference
                    ),
                },
                format!(
                    "Footprint reference '{}' already exists on the board. Nothing was written.",
                    spec.reference
                ),
            ));
        }
        return Err(CallToolResult::error(format!(
            "Could not add mounting hole {} to {}: {error:#}",
            spec.reference,
            board_path.display()
        )));
    }

    let written = match std::fs::read_to_string(board_path) {
        Ok(written) => written,
        Err(error) => {
            return Err(CallToolResult::error(format!(
                "Mounting hole {} was committed but {} could not be read back: {error}",
                spec.reference,
                board_path.display()
            )))
        }
    };
    match written_footprint_lib_id(&written, &spec.reference) {
        Ok(Some(lib_id)) => Ok(lib_id),
        Ok(None) => Err(CallToolResult::error(format!(
            "Mounting hole {} was committed but is absent from readback of {}",
            spec.reference,
            board_path.display()
        ))),
        Err(error) => Err(CallToolResult::error(format!(
            "Mounting hole {} was committed but readback from {} was ambiguous: {error:#}",
            spec.reference,
            board_path.display()
        ))),
    }
}

/// Footprint-local Y offset of the Reference/Value text of a mounting hole.
fn mounting_hole_text_offset(drill_diameter_mm: f64) -> f64 {
    drill_diameter_mm + 1.5
}

/// The single NPTH pad of a mounting hole, in footprint-local coordinates —
/// the IPC-path equivalent of the `(pad "" np_thru_hole …)` node that
/// [`format_npth_footprint`] writes.
fn mounting_hole_pad(drill_diameter_mm: f64) -> konnect_ipc::IpcPadDefinition {
    let pad_size = mounting_hole_pad_size(drill_diameter_mm);
    konnect_ipc::IpcPadDefinition {
        number: String::new(),
        pad_type: "np_thru_hole".to_string(),
        shape: "circle".to_string(),
        x: 0.0,
        y: 0.0,
        rotation: 0.0,
        size_x: pad_size,
        size_y: pad_size,
        drill_x: Some(drill_diameter_mm),
        drill_y: Some(drill_diameter_mm),
        drill_oval: false,
        drill_offset: None,
        margins: Default::default(),
        layers: vec!["*.Cu".to_string(), "*.Mask".to_string()],
        roundrect_ratio: 0.0,
        chamfer_ratio: 0.0,
        chamfered_corners: None,
    }
}

fn format_npth_footprint(x: f64, y: f64, spec: &MountingHoleSpec) -> String {
    let fp_uuid = new_uuid();
    let ref_uuid = new_uuid();
    let val_uuid = new_uuid();
    let pad_uuid = new_uuid();
    let pad_size = mounting_hole_pad_size(spec.drill_diameter_mm);
    let reference = &spec.reference;
    let lib_id = &spec.lib_id;
    let drill_diameter_mm = spec.drill_diameter_mm;
    let drill_text = fmt_mm(drill_diameter_mm);
    let x = fmt_mm(x);
    let y = fmt_mm(y);
    let pad_size = fmt_mm(pad_size);
    format!(
        "\n  (footprint \"{lib_id}\"\n    \
         (layer \"F.Cu\")\n    (at {x} {y})\n    \
         (attr exclude_from_pos_files)\n    \
         (property \"Reference\" \"{reference}\"\n      (at 0 {offset} 0)\n      (layer \"F.SilkS\")\n      (uuid \"{ref_uuid}\")\n    )\n    \
         (property \"Value\" \"MountingHole\"\n      (at 0 -{offset} 0)\n      (layer \"F.Fab\")\n      (uuid \"{val_uuid}\")\n    )\n    \
         (pad \"\" np_thru_hole circle (at 0 0) (size {pad_size} {pad_size})\n      \
         (drill {drill_text})\n      (layers \"*.Cu\" \"*.Mask\")\n      (uuid \"{pad_uuid}\")\n    )\n    \
         (uuid \"{fp_uuid}\")\n  )",
        offset = fmt_mm(mounting_hole_text_offset(drill_diameter_mm))
    )
}

/// A zone S-expression in the same format the rest of the board uses: KiCad 10
/// gets `(net "GND")` and `(layers …)`, legacy boards keep the id +
/// `(net_name …)` pair and singular `(layer …)`. The net reference comes from
/// [`konnect_sexp::net::net_ref_for_write`] — resolved structurally, never by
/// string offset, which is how zones used to land on net 0 (#192).
///
/// Only the fallback path writes this; the live-KiCad path goes through
/// [`konnect_ipc::builders::build_zone`], and the two are kept in step by
/// sharing the thermal-relief and hatch-pitch constants.
#[allow(clippy::too_many_arguments)]
fn format_zone_polygon(
    net: &konnect_sexp::net::NetRef,
    layer: &str,
    clearance: f64,
    min_width: f64,
    points: &[(f64, f64)],
    name: &str,
    priority: u32,
    connection: PadConnection,
) -> String {
    let uuid = new_uuid();
    let pts: String = points
        .iter()
        .map(|(x, y)| format!("\n      (xy {} {})", fmt_mm(*x), fmt_mm(*y)))
        .collect();
    // KiCad omits both of these at their defaults, and so do we: an explicit
    // `(priority 0)` is legal but is not what pcbnew writes.
    let name_node = if name.is_empty() {
        String::new()
    } else {
        format!("\n    (name {})", konnect_sexp::quoted(name))
    };
    let priority_node = if priority == 0 {
        String::new()
    } else {
        format!("\n    (priority {priority})")
    };
    let clearance = fmt_mm(clearance);
    let min_width = fmt_mm(min_width);
    let connect = connection.sexp_token();
    let thermal = konnect_ipc::builders::ZONE_THERMAL_RELIEF_MM;
    let hatch_pitch = konnect_ipc::builders::ZONE_BORDER_PITCH_MM;
    format!(
        "\n  (zone {net_nodes} {layer_node}{name_node} (uuid \"{uuid}\"){priority_node}\n    \
         (hatch edge {hatch_pitch})\n    (connect_pads{connect} (clearance {clearance}))\n    \
         (min_thickness {min_width})\n    \
         (fill yes (thermal_gap {thermal}) (thermal_bridge_width {thermal}))\n    \
         (polygon (pts{pts}\n    ))\n  )",
        net_nodes = net.zone_net_nodes(),
        layer_node = net.zone_layer_node(layer),
    )
}

/// A standalone filled polygon graphic (`gr_poly`), not tied to a net or zone
/// fill — used for imported artwork rather than copper pours.
fn format_gr_poly(points: &[(f64, f64)], layer: &str) -> String {
    let uuid = new_uuid();
    let layer = konnect_sexp::quoted(layer);
    let pts: String = points
        .iter()
        .map(|(x, y)| format!("\n      (xy {} {})", fmt_mm(*x), fmt_mm(*y)))
        .collect();
    format!(
        "\n  (gr_poly\n    (pts{pts}\n    )\n    \
         (stroke (width 0) (type solid))\n    (fill solid)\n    \
         (layer {layer})\n    (uuid \"{uuid}\")\n  )"
    )
}

/// Byte offset of the `)` that closes the block opening at `open_pos`.
///
/// Balances parens while skipping quoted strings, so it is independent of how
/// the file is indented — KiCad 9 writes two spaces, KiCad 10 writes tabs, and
/// a probe for either is wrong on the other.
fn close_of_block(content: &str, open_pos: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in content[open_pos..].char_indices() {
        if in_str {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open_pos + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The leading whitespace of the first entry inside the block at `open_pos`,
/// so an inserted sibling matches the file it is written into.
fn entry_indent(content: &str, open_pos: usize) -> Option<String> {
    let after = &content[open_pos..];
    let nl = after.find('\n')?;
    let line = &after[nl + 1..];
    let indent: String = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    (!indent.is_empty() && line[indent.len()..].starts_with('(')).then_some(indent)
}

// ─── Tool definitions ─────────────────────────────────────────────────────────

pub fn tools() -> Vec<ToolDef> {
    vec![
        tool!(
            "set_board_size",
            "Set the board outline to a rectangle of the given positive width and height on \
             the Edge.Cuts layer. This replaces the existing outer outline: its Edge.Cuts \
             lines are deleted and the new rectangle is drawn. Closed line loops fully inside \
             the old outline are kept as cutouts, and the call refuses before writing if one \
             would not fit inside the new rectangle. An Edge.Cuts arc, circle, rectangle, or \
             polygon (including a rounded or circular cutout) makes it refuse untouched. \
             'replaced_segments' and 'preserved_cutout_segments' report what happened.",
            json!({
                "type": "object",
                "properties": {
                    "board":    { "type": "string", "description": "Path to .kicad_pcb file" },
                    "width":    { "type": "number", "description": "Board width in mm" },
                    "height":   { "type": "number", "description": "Board height in mm" },
                    "origin_x": { "type": "number", "description": "Left edge X coordinate", "default": 0 },
                    "origin_y": { "type": "number", "description": "Top edge Y coordinate", "default": 0 }
                },
                "required": ["board", "width", "height"]
            }),
            |args, ctx| async move { handle_set_board_size(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "get_board_info",
            "Return metadata about the PCB: title, date, revision, company, comment1..comment9 \
             (set them with set_board_title_block), layer count, paper size, \
             and the number of distinct nets (excluding the unconnected pseudo-net). \
             Reads the board open in KiCad when it is reachable, else the file — \
             'source' says which. Paper size always comes from the file, and is null \
             when the file cannot be read. A custom (User) size also reports its \
             dimensions in millimetres under 'paper_size_mm' on both paths.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" }
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_get_board_info(args, ctx).await }
        ),
        tool!(
            "get_board_extents",
            "Return the box enclosing the board's items: footprints (without their \
             text), graphics, tracks, vias and zones, plus board text and dimensions \
             when KiCad measures them. Reads the board KiCad holds open where it can, \
             so unsaved edits count; 'board_source' selects that. An answer from the \
             saved file names, in 'unmeasured_item_counts', what it could not measure. \
             A live answer names, in 'unavailable_item_classes', each item class KiCad \
             refused to list or returned items for that Konnect could not decode, \
             with the refusal or listed count.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "board_source": board_source::board_source_schema()
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_get_board_extents(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "get_layer_list",
            "Return the board's enabled layers with their names and types. Reads the \
             board KiCad holds open where it can, so an unsaved stackup change is \
             visible; 'board_source' selects that. A layer's id and its \
             signal/power/user type have no KiCad IPC equivalent and stay file-backed, \
             so 'sources' reports where each part of the answer came from.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "board_source": board_source::board_source_schema()
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_get_layer_list(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "add_layer",
            "Add a new inner copper or technical layer to the board layer stack, numbered with \
             KiCad's ordinal for that name. Inner copper is added as the next pair in front of \
             B.Cu so the copper count stays even. On a board that defines a stackup, inner \
             copper needs 'stackup', the fabricator's values for the gap above B.Cu that the \
             pair splits: its dielectric is replaced, the other entries stay, and the board \
             thickness becomes the new total ('board_thickness_mm' old and new). A layer \
             already present, a layer_type that does not fit the layer, and a mask, paste or \
             silkscreen layer on a board that defines a stackup are refused.",
            json!({
                "type": "object",
                "properties": {
                    "board":       { "type": "string" },
                    "layer_name":  { "type": "string", "description": "KiCAD layer name (e.g. 'In1.Cu')" },
                    "layer_type":  { "type": "string", "description": "KiCad layer type: signal, power, mixed or jumper for copper (default signal), user for every other layer (the default there)", "enum":["signal", "power", "mixed", "jumper", "user"] },
                    "stackup":     add_layer_stackup::schema()
                },
                "required": ["board", "layer_name"]
            }),
            |args, ctx| async move { handle_add_layer(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::ClosedBoardOnly),
        tool!(
            "set_active_layer",
            "Request an editor active-layer change. The bundled stable KiCad IPC protocol does not expose this editor-session operation, so this tool currently returns unsupported_capability without modifying the board file. It never writes an (active_layer ...) token because KiCad 10 board files do not support one.",
            json!({
                "type": "object",
                "properties": {
                    "board":  { "type": "string" },
                    "layer":  { "type": "string", "description": "KiCAD layer name (e.g. 'F.Cu')" }
                },
                "required": ["board", "layer"]
            }),
            |args, ctx| async move { handle_set_active_layer(args, ctx).await }
        ),
        tool!(
            "add_board_outline",
            "Add a rectangular board outline on Edge.Cuts, optionally using circular rounded \
             corners. This appends: on a board that already has an outline it leaves two \
             overlapping rectangles and a DRC failure, so replacing one means calling \
             delete_graphics(layer='Edge.Cuts') first.",
            json!({
                "type": "object",
                "properties": {
                    "board":          { "type": "string" },
                    "x1":             { "type": "number", "description": "Top-left X in mm" },
                    "y1":             { "type": "number", "description": "Top-left Y in mm" },
                    "x2":             { "type": "number", "description": "Bottom-right X in mm" },
                    "y2":             { "type": "number", "description": "Bottom-right Y in mm" },
                    "corner_radius":  { "type": "number", "minimum": 0, "description": "Circular corner radius in mm; must not exceed half the shorter side (0 = sharp)", "default": 0 }
                },
                "required": ["board", "x1", "y1", "x2", "y2"]
            }),
            |args, ctx| async move { handle_add_board_outline(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "delete_graphics",
            "Delete board graphics — lines, rectangles, arcs, circles, polygons, curves, text, \
             text boxes, and dimensions — that match every filter given. At least one of \
             'uuids', 'layer', or 'types' is required; 'dry_run' lists what would go without \
             deleting anything, and the UUIDs it reports can be passed straight back as 'uuids'. \
             Footprints, zones, tracks, vias, and graphics belonging to a footprint are never \
             touched, and neither are reference images (KiCad's API cannot identify one). \
             add_board_outline appends, so calling it twice without deleting the old \
             Edge.Cuts graphics first leaves two overlapping outlines; set_board_size \
             replaces the outer outline itself. Acts on the board open in KiCad when it is \
             reachable, else on the file — 'source' says which.",
            json!({
                "type": "object",
                "properties": {
                    "board":   { "type": "string", "description": "Path to .kicad_pcb file" },
                    "layer":   { "type": "string", "description": "Only graphics on this layer (e.g. 'Edge.Cuts')" },
                    "uuids": {
                        "type": "array",
                        "description": "Only graphics with these UUIDs",
                        "items": { "type": "string" }
                    },
                    "types": {
                        "type": "array",
                        "description": "Only graphics of these kinds",
                        "items": { "type": "string", "enum": GRAPHIC_KINDS }
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "List the matches without deleting them",
                        "default": false
                    }
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_delete_graphics(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "add_mounting_hole",
            "Add an NPTH mounting hole footprint at the specified position, under the \
             MountingHole library name stock KiCad 10 ships for that drill (3.2 → \
             MountingHole_3.2mm_M3, 3 → MountingHole_3mm). A drill KiCad ships no \
             footprint for is refused. Places KiCad's own library footprint when the \
             library resolves; otherwise an equivalent unplated hole under the same name.",
            json!({
                "type": "object",
                "properties": {
                    "board":          { "type": "string" },
                    "x":              { "type": "number", "description": "X position in mm" },
                    "y":              { "type": "number", "description": "Y position in mm" },
                    "drill_diameter": { "type": "number", "description": "Drill diameter in mm. Must be one KiCad 10 ships a MountingHole footprint for: 2, 2.1, 2.2, 2.5, 2.7, 3, 3.2, 3.5, 3.7, 4, 4.3, 4.5, 5, 5.3, 5.5, 6, 6.4, 6.5 or 8.4.", "default": 3.2 },
                    "reference":      { "type": "string", "description": "Designator for the hole (e.g. 'H1')", "default": "H1" }
                },
                "required": ["board", "x", "y"]
            }),
            |args, ctx| async move { handle_add_mounting_hole(args, ctx).await }
        )
        .with_kicad_config()
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "add_board_text",
            "Add a silkscreen or fabrication text string to the board.",
            json!({
                "type": "object",
                "properties": {
                    "board":     { "type": "string" },
                    "text":      { "type": "string" },
                    "x":         { "type": "number" },
                    "y":         { "type": "number" },
                    "layer":     { "type": "string", "description": "Layer name", "default": "F.SilkS" },
                    "size":      { "type": "number", "description": "Font size in mm", "default": 1.0 },
                    "rotation":  { "type": "number", "description": "Rotation in degrees", "default": 0 }
                },
                "required": ["board", "text", "x", "y"]
            }),
            |args, ctx| async move { handle_add_board_text(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "add_zone",
            "Add a copper fill zone polygon on a specified layer and net. Tries KiCAD IPC \
             first — with KiCAD live on this board the zone is created through the API and \
             refilled, so it shows up at once and is undoable there. Only when no live KiCAD \
             answers does it fall back to inserting the (zone …) S-expression into the file, \
             and that result carries a warning, because a file-only edit is invisible to an \
             open pcbnew and is lost on its next save. A file-mode zone is written unfilled \
             and reports filled: false with fill_instructions. Refuses a non-copper layer, \
             a non-positive clearance or min_width, a vertex without numeric x/y, a \
             self-intersecting or zero-area outline, and, in file mode, a net the board \
             does not have: on a KiCad 10 board one no pad, track or via carries, on a \
             legacy board one missing from the net table.",
            zone_schema(),
            |args, ctx| async move { handle_add_zone(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        super::pcb_outline_path::add_tool(),
        super::pcb_rule_areas::add_tool(),
        super::pcb_zones::list_tool(),
        super::pcb_zones::delete_tool(),
        tool!(
            "import_svg_logo",
            "Import an SVG file as filled silkscreen or copper artwork (a logo, icon, or other \
             graphic). Curved paths are flattened into polygon outlines since KiCAD's board \
             format doesn't support Bezier curves in filled shapes. Tries KiCAD IPC first, \
             falls back to a direct file edit if KiCAD isn't running.",
            json!({
                "type": "object",
                "properties": {
                    "board":     { "type": "string", "description": "Path to .kicad_pcb file" },
                    "svg":       { "type": "string", "description": "Path to the .svg file to import" },
                    "width_mm":  { "type": "number", "description": "Target width in mm (aspect ratio preserved)" },
                    "x":         { "type": "number", "description": "X position of the artwork's top-left corner in mm", "default": 0 },
                    "y":         { "type": "number", "description": "Y position of the artwork's top-left corner in mm", "default": 0 },
                    "layer":     { "type": "string", "description": "Target layer", "default": "F.SilkS" }
                },
                "required": ["board", "svg", "width_mm"]
            }),
            |args, ctx| async move { handle_import_svg_logo(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        super::board_stackup::tool(),
        super::title_block::board_tool(),
    ]
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

/// What replacing the board outline over IPC found and did.
enum OutlineIpcOutcome {
    /// Outline replaced; carries how many old Edge.Cuts segments were removed
    /// and how many cutout segments were kept.
    Replaced { removed: usize, preserved: usize },
    /// The existing outline holds something a rectangle cannot honestly
    /// replace (an arc, polygon, rounded rect…). Nothing was written.
    NotPlainSegments(String),
    /// A cutout would fall outside the new rectangle. Nothing was written.
    Refused(CallToolResult),
}

/// A live board's Edge.Cuts segment: its KIID and endpoints.
struct LiveEdgeSegment {
    id: String,
    ends: (NmPoint, NmPoint),
}

/// Partition a live board's `KotPcbShape` items into Edge.Cuts segment KIIDs
/// and the kinds of any non-segment Edge.Cuts shapes.
///
/// Pure so it can be tested without a live KiCAD; the decode is guarded by the
/// type URL per the #244 rule — a pad-shaped `Any` must not be mistaken for a
/// shape.
fn partition_edge_cuts_shapes(
    items: &[prost_types::Any],
) -> (Vec<LiveEdgeSegment>, Vec<&'static str>) {
    use konnect_ipc::gen::kiapi;
    use prost::Message;

    let mut segments = Vec::new();
    let mut other_kinds = Vec::new();
    for item in items {
        if !builders::any_is(item, "kiapi.board.types.BoardGraphicShape") {
            continue;
        }
        let Ok(shape) = kiapi::board::types::BoardGraphicShape::decode(item.value.as_slice())
        else {
            continue;
        };
        if shape.layer != kiapi::board::types::BoardLayer::BlEdgeCuts as i32 {
            continue;
        }
        use kiapi::common::types::graphic_shape::Geometry;
        match shape.shape.as_ref().and_then(|s| s.geometry.as_ref()) {
            Some(Geometry::Segment(seg)) => {
                let Some(id) = shape.id.as_ref().filter(|id| !id.value.is_empty()) else {
                    other_kinds.push("segment without id");
                    continue;
                };
                match (seg.start.as_ref(), seg.end.as_ref()) {
                    (Some(a), Some(b)) => segments.push(LiveEdgeSegment {
                        id: id.value.clone(),
                        ends: ((a.x_nm, a.y_nm), (b.x_nm, b.y_nm)),
                    }),
                    _ => other_kinds.push("segment without endpoints"),
                }
            }
            Some(Geometry::Rectangle(_)) => other_kinds.push("rectangle"),
            Some(Geometry::Arc(_)) => other_kinds.push("arc"),
            Some(Geometry::Circle(_)) => other_kinds.push("circle"),
            Some(Geometry::Polygon(_)) => other_kinds.push("polygon"),
            Some(Geometry::Bezier(_)) => other_kinds.push("bezier"),
            None => other_kinds.push("unknown shape"),
        }
    }
    (segments, other_kinds)
}

/// The segment indices a resize to `new_box` deletes, or the refusal when a
/// cutout that stays would not fit inside the new rectangle (#130).
fn outline_segments_to_replace(
    segments: &[(NmPoint, NmPoint)],
    new_box: NmBox,
) -> Result<Vec<usize>, CallToolResult> {
    let split = split_outline(segments);
    let Some(cutout) = split.cutouts.iter().find(|c| !c.strictly_inside(&new_box)) else {
        return Ok(split.replaced);
    };
    let mm = |v: i64| round6(v as f64 / 1e6);
    let reason = format!(
        "an Edge.Cuts cutout spans ({}, {})-({}, {}) mm, which does not fit strictly \
         inside the new outline ({}, {})-({}, {}) mm",
        mm(cutout.min.0),
        mm(cutout.min.1),
        mm(cutout.max.0),
        mm(cutout.max.1),
        mm(new_box.min.0),
        mm(new_box.min.1),
        mm(new_box.max.0),
        mm(new_box.max.1),
    );
    Err(CallToolResult::error_kind(
        crate::mcp::error::ToolErrorKind::InvalidArgument {
            field: "origin_x/origin_y/width/height".to_string(),
            reason: reason.clone(),
        },
        format!(
            "Konnect refused before writing anything: {reason}. Enlarge or move the \
             board, or delete the cutout first."
        ),
    ))
}

/// `width` or `height` as a positive, finite size in mm.
fn positive_dimension(args: &serde_json::Value, key: &str) -> Result<f64, CallToolResult> {
    let value = require_f64(args, key)?;
    if value.is_finite() && value > 0.0 {
        return Ok(value);
    }
    Err(CallToolResult::error_kind(
        crate::mcp::error::ToolErrorKind::InvalidArgument {
            field: key.to_string(),
            reason: "must be greater than 0".to_string(),
        },
        format!("Argument '{key}' must be greater than 0 mm, got {value}"),
    ))
}

/// The refusal both write paths share when the outline is not plain segments.
fn outline_not_replaceable(kinds: &str) -> CallToolResult {
    CallToolResult::error(format!(
        "The existing board outline includes {kinds} on Edge.Cuts, which a plain \
         rectangle cannot honestly replace — Konnect refused before writing \
         anything. Edit the outline in pcbnew, or delete the old outline first \
         if the rectangle is really what you want."
    ))
}

async fn handle_set_board_size(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let width = match positive_dimension(args, "width") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let height = match positive_dimension(args, "height") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let ox = args["origin_x"].as_f64().unwrap_or(0.0);
    let oy = args["origin_y"].as_f64().unwrap_or(0.0);

    let x2 = ox + width;
    let y2 = oy + height;
    let w = 0.05_f64;
    let (Some(nx1), Some(ny1), Some(nx2), Some(ny2)) =
        (mm_to_nm(ox), mm_to_nm(oy), mm_to_nm(x2), mm_to_nm(y2))
    else {
        return Ok(CallToolResult::error_kind(
            crate::mcp::error::ToolErrorKind::InvalidArgument {
                field: "origin_x/origin_y/width/height".to_string(),
                reason: "the outline must lie within KiCad's coordinate range".to_string(),
            },
            "The requested outline lies outside KiCad's coordinate range (about ±2147 mm)",
        ));
    };
    if nx2 <= nx1 || ny2 <= ny1 {
        return Ok(CallToolResult::error_kind(
            crate::mcp::error::ToolErrorKind::InvalidArgument {
                field: "width/height".to_string(),
                reason: "must be at least 1 nm".to_string(),
            },
            "Arguments 'width' and 'height' must each be at least 1 nm (0.000001 mm)",
        ));
    }
    let new_box = NmBox {
        min: (nx1, ny1),
        max: (nx2, ny2),
    };

    // Try IPC first (live board in KiCAD, undo-aware); fall through to file
    // edit. Both paths REPLACE the existing outline: since the first release
    // this tool only ever appended, so every resize added a second rectangle
    // to Edge.Cuts and the board failed DRC with a self-intersecting outline
    // while the tool reported success (#314).
    let items = rect_outline_items(ox, oy, x2, y2, w)?;
    let fallback_reason = match attempt_ipc_write(ctx, &board_path, "board size", move |c| {
        let existing =
            c.get_items(konnect_ipc::gen::kiapi::common::types::KiCadObjectType::KotPcbShape)?;
        let (segments, other_kinds) = partition_edge_cuts_shapes(&existing);
        if !other_kinds.is_empty() {
            return Ok(OutlineIpcOutcome::NotPlainSegments(other_kinds.join(", ")));
        }
        let ends: Vec<_> = segments.iter().map(|s| s.ends).collect();
        let replaced = match outline_segments_to_replace(&ends, new_box) {
            Ok(replaced) => replaced,
            Err(refusal) => return Ok(OutlineIpcOutcome::Refused(refusal)),
        };
        let segment_ids: Vec<String> = replaced.iter().map(|&i| segments[i].id.clone()).collect();
        c.run_commit("Set board size", |c| {
            c.delete_items(segment_ids.clone())?;
            c.create_items(items.clone()).map(|_| ())
        })?;
        Ok(OutlineIpcOutcome::Replaced {
            removed: replaced.len(),
            preserved: segments.len() - replaced.len(),
        })
    })
    .await?
    {
        BoardWrite::Ipc(OutlineIpcOutcome::Replaced { removed, preserved }) => {
            return Ok(CallToolResult::json(&json!({
                "width": width, "height": height,
                "x1": round6(ox), "y1": round6(oy), "x2": round6(x2), "y2": round6(y2),
                "replaced_segments": removed,
                "preserved_cutout_segments": preserved,
                "source": "ipc"
            })))
        }
        // The refusal is Konnect's, not KiCAD's — do not route it through the
        // Refused arm, whose wording attributes the rejection to KiCAD (#230).
        BoardWrite::Ipc(OutlineIpcOutcome::NotPlainSegments(kinds)) => {
            return Ok(outline_not_replaceable(&kinds))
        }
        BoardWrite::Ipc(OutlineIpcOutcome::Refused(refusal)) => return Ok(refusal),
        BoardWrite::Refused(err) => return Ok(err),
        BoardWrite::File(reason) => reason,
    };

    let content = std::fs::read_to_string(&board_path)?;

    // Locate every existing top-level Edge.Cuts graphic. The outer outline's
    // `gr_line`s are replaced and closed loops inside it (cutouts) are kept;
    // anything but a plain line refuses, because silently deleting an arc or
    // polygon outline would be guessing at design intent.
    let mut lines_found: Vec<((usize, usize), (NmPoint, NmPoint))> = Vec::new();
    let mut other_kinds: Vec<String> = Vec::new();
    for (start, end) in find_direct_child_blocks(&content, "kicad_pcb") {
        let block = &content[start..end];
        let tag = block
            .trim_start_matches('(')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if !tag.starts_with("gr_") || !block.contains("\"Edge.Cuts\"") {
            continue;
        }
        if tag == "gr_line" {
            match gr_line_ends(block) {
                Some(ends) => lines_found.push(((start, end), ends)),
                None => other_kinds.push("line with missing or out-of-range endpoints".to_string()),
            }
        } else {
            other_kinds.push(tag.trim_start_matches("gr_").to_string());
        }
    }
    if !other_kinds.is_empty() {
        return Ok(outline_not_replaceable(&other_kinds.join(", ")));
    }
    let ends: Vec<_> = lines_found.iter().map(|&(_, ends)| ends).collect();
    let replaced = match outline_segments_to_replace(&ends, new_box) {
        Ok(replaced) => replaced,
        Err(refusal) => return Ok(refusal),
    };
    let removed = replaced.len();
    let preserved = lines_found.len() - removed;
    let mut edits: Vec<SexpEdit> = replaced
        .iter()
        .map(|&i| {
            let (start, end) = lines_found[i].0;
            let (ws_start, _) =
                find_block_with_leading_whitespace(&content, start).unwrap_or((start, end));
            SexpEdit::replace(ws_start, end, String::new())
        })
        .collect();

    let lines = format!(
        "{}{}{}{}",
        format_gr_line(ox, oy, x2, oy, "Edge.Cuts", w),
        format_gr_line(x2, oy, x2, y2, "Edge.Cuts", w),
        format_gr_line(x2, y2, ox, y2, "Edge.Cuts", w),
        format_gr_line(ox, y2, ox, oy, "Edge.Cuts", w),
    );
    let close_pos = content.rfind(')').unwrap_or(content.len());
    edits.push(SexpEdit::insert(close_pos, lines));
    let new_content = apply_edits(content.clone(), edits);
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    Ok(CallToolResult::json(&json!({
        "width": width, "height": height,
        "x1": round6(ox), "y1": round6(oy), "x2": round6(x2), "y2": round6(y2),
        "replaced_segments": removed,
        "preserved_cutout_segments": preserved,
        "source": "file",
        "fallback_reason": fallback_reason.evidence(),
        "warning": fallback_reason.warning()
    })))
}

/// A `gr_line` block's endpoints in nm, or `None` when either is missing or
/// outside KiCad's coordinate range.
fn gr_line_ends(block: &str) -> Option<(NmPoint, NmPoint)> {
    let node = parse_sexp(block).ok()?;
    let point = |tag: &str| {
        let p = node.find(tag)?;
        Some((mm_to_nm(p.get_f64(1)?)?, mm_to_nm(p.get_f64(2)?)?))
    };
    Some((point("start")?, point("end")?))
}

/// The board file, read and parsed — `None` when either fails. The paper
/// helpers take an already-parsed tree so every field of one
/// `get_board_info` answer comes from a single parse of the file.
///
/// The two failure modes are not the same answer: a board that parses and
/// carries no `(paper …)` really is A4, which is KiCad's default, while a board
/// we could not read tells us nothing. Returning `"A4"` for the second is the
/// "plausible answer rather than a failure" this change refuses elsewhere, so
/// `paper` reports `null` instead — and `paper_size_mm` with it.
fn parsed_board(board_path: &std::path::Path) -> Option<SexpNode> {
    let content = std::fs::read_to_string(board_path).ok()?;
    parse_sexp(&content).ok()
}

/// The paper size named in an already-parsed board tree — `"A4"` when there is
/// no `(paper …)` at all, which is KiCad's default.
fn paper_name(tree: &SexpNode) -> String {
    tree.find("paper")
        .and_then(|n| n.get(1))
        .and_then(|n| n.as_str())
        .unwrap_or("A4")
        .to_string()
}

/// The page dimensions in millimetres from an already-parsed tree, for sizes
/// whose name does not imply them (`(paper "User" 431.8 279.4)`). `None` for
/// named sizes and for an absent `(paper …)` — a named size is its own answer,
/// and a missing node has nothing to measure. Taking the tree rather than the
/// path keeps this on the caller's parse: the file branch of
/// `handle_get_board_info` already holds one, and re-reading here could race
/// the read that produced it.
fn paper_size_mm(tree: &SexpNode) -> Option<(f64, f64)> {
    let paper = tree.find("paper")?;
    Some((paper.get_f64(2)?, paper.get_f64(3)?))
}

async fn handle_get_board_info(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;

    // The board open in KiCad first (#207). Reading only the file reported the
    // state of the last save — on a board with unsaved edits it disagreed with
    // the IPC-backed writers in this toolset, most visibly as layer_count 0 /
    // net_count 0 on a board KiCad was showing fully populated.
    if let Ok((title_block, enabled, nets)) =
        with_board_ipc_classified(ctx, &board_path, move |c, document| {
            Ok((
                c.get_title_block_in(document.clone())?,
                c.get_enabled_layers_in(document.clone())?,
                // Net 0 is KiCad's unconnected pseudo-net and GetNets returns it.
                // The tool description promises a count without it and the file
                // path already excludes it (konnect_sexp::net::count_distinct_nets),
                // so a board with nothing wired must not read as one net.
                c.get_nets_in(document)?
                    .iter()
                    .filter(|net| net.netcode != 0)
                    .count(),
            ))
        })
        .await?
    {
        // Paper always comes from the file — KiCad's API exposes no page
        // settings — through the same parsed-tree helpers the file path uses,
        // so a custom User size reports its dimensions on both paths (#219).
        let paper_tree = parsed_board(&board_path);
        let comments = title_block.comments.clone();
        return Ok(CallToolResult::json(&with_comments(
            json!({
                "file": board_path.display().to_string(),
                "title": title_block.title,
                "date": title_block.date,
                "revision": title_block.revision,
                "company": title_block.company,
                "paper": paper_tree.as_ref().map(paper_name),
                "paper_size_mm": paper_tree
                    .as_ref()
                    .and_then(paper_size_mm)
                    .map(|(w, h)| json!({"width": w, "height": h})),
                "layer_count": enabled.layers.len(),
                "copper_layer_count": enabled.copper_layer_count,
                "net_count": nets,
                "source": "ipc"
            }),
            comments,
        )));
    }

    // One read+parse feeds every field of the file answer. An unreadable or
    // unparseable file is a hard error here: unlike the paper fields, which
    // report null rather than guess A4 (see parsed_board), the rest of the
    // response has no honest answer at all.
    let tree = match parsed_board(&board_path) {
        Some(tree) => tree,
        None => anyhow::bail!("could not read or parse {}", board_path.display()),
    };

    let tb = tree.find("title_block");
    let title = tb
        .and_then(|t| t.find("title"))
        .and_then(|n| n.get(1))
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();
    let date = tb
        .and_then(|t| t.find("date"))
        .and_then(|n| n.get(1))
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();
    let rev = tb
        .and_then(|t| t.find("rev"))
        .and_then(|n| n.get(1))
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();
    let company = tb
        .and_then(|t| t.find("company"))
        .and_then(|n| n.get(1))
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();

    // A layer is `(0 "F.Cu" signal)`, keyed by its ordinal rather than by a
    // tag, so find_all("") — which matches on the head — never matched one and
    // this was always 0. See konnect_sexp::layers.
    let layer_count = konnect_sexp::layers::layers(&tree).len();
    // Shared with validate_for_manufacturing and estimate_cost (#461).
    let copper_layer_count = konnect_sexp::layers::copper_layer_count(&tree);
    let paper = paper_name(&tree);

    // Not find_all("net"): that counts only direct children of (kicad_pcb …),
    // i.e. the top-level net table — which KiCad 10 does not write at all, so
    // every KiCad 10 board reported 0. Collect from wherever the nets actually
    // are and de-duplicate; see konnect_sexp::net.
    let net_count = konnect_sexp::net::count_distinct_nets(&tree);

    let comments = file_comments(tb);
    Ok(CallToolResult::json(&with_comments(
        json!({
            "file": board_path.display().to_string(),
            "title": title, "date": date, "revision": rev, "company": company,
            "paper": paper,
            "paper_size_mm": paper_size_mm(&tree)
                .map(|(w, h)| json!({"width": w, "height": h})),
            "layer_count": layer_count,
            "copper_layer_count": copper_layer_count,
            "net_count": net_count,
            "source": "file"
        }),
        comments,
    )))
}

/// `get_board_info` with `comment1` … `comment9` added.
fn with_comments(mut body: serde_json::Value, comments: [String; 9]) -> serde_json::Value {
    for (index, comment) in comments.into_iter().enumerate() {
        body[format!("comment{}", index + 1)] = json!(comment);
    }
    body
}

/// Comment N of a saved title block: the first `(comment N "…")` child, `""`
/// when there is none. Lenient like the other title-block fields here, so one
/// odd child does not fail a whole board summary.
fn file_comments(title_block: Option<&konnect_sexp::SexpNode>) -> [String; 9] {
    std::array::from_fn(|index| {
        let number = (index + 1).to_string();
        title_block
            .into_iter()
            .flat_map(|block| block.find_all("comment"))
            .find(|comment| comment.get(1).and_then(|n| n.as_str()) == Some(number.as_str()))
            .and_then(|comment| comment.get(2))
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_owned()
    })
}

async fn handle_get_board_extents(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };

    // Addressed to the requested board, not the first open one: the seam binds
    // the exact document before the closure runs. A failure is no longer
    // swallowed into a silent file answer (#688); the seam decides whether the
    // saved file may stand in and says why.
    let observation = board_source::read_board(
        ctx,
        &board_path,
        source,
        "board extents",
        |client, document| client.get_board_bounds_in(document),
    )
    .await?;

    let live = match observation {
        board_source::BoardRead::Refused(refusal) => return Ok(refusal),
        board_source::BoardRead::Saved(why) => return Ok(saved_board_extents(&board_path, &why)),
        board_source::BoardRead::Live(bounds) => bounds,
    };
    let item_count: usize = live.measured.values().sum();
    Ok(board_extents_body(
        live.extents.map(|e| (e.min.x, e.min.y, e.max.x, e.max.y)),
        BoardExtentsCounts {
            item_count,
            measured: json!(live.measured),
            unmeasured: json!({}),
            unavailable: live
                .unavailable
                .iter()
                .map(unavailable_item_class)
                .collect(),
            skipped: 0,
            shared_kiids: live.shared_kiid_count,
        },
        "ipc",
        board_source::FROM_IPC,
        board_source::live_evidence(),
    ))
}

/// What a `get_board_extents` answer counted, on either path.
struct BoardExtentsCounts {
    item_count: usize,
    measured: serde_json::Value,
    unmeasured: serde_json::Value,
    /// Classes a live read could not list; a saved read lists every item and
    /// names what it cannot measure in `unmeasured` instead.
    unavailable: Vec<serde_json::Value>,
    skipped: usize,
    shared_kiids: usize,
}

/// One class a live read could not measure, with the evidence for it: KiCad's
/// own refusal, or how many items it listed that this protocol cannot read.
pub(crate) fn unavailable_item_class(
    class: &konnect_ipc::IpcUnavailableItemClass,
) -> serde_json::Value {
    match &class.reason {
        konnect_ipc::UnavailableReason::Refused { status, message } => json!({
            "class": class.class,
            "reason": "refused",
            "kiapi_status": status,
            "message": message,
        }),
        konnect_ipc::UnavailableReason::Undecodable { listed_count } => json!({
            "class": class.class,
            "reason": "undecodable",
            "listed_count": listed_count,
        }),
    }
}

/// One response shape for both sources. `bounds` is `None` only when nothing
/// was measured, and then every coordinate is `null` rather than a zero box
/// that reads as a board at the origin.
fn board_extents_body(
    bounds: Option<konnect_sexp::bounds::Bbox>,
    counts: BoardExtentsCounts,
    legacy_source: &str,
    bounds_source: &str,
    evidence: serde_json::Value,
) -> CallToolResult {
    let (x_min, y_min, x_max, y_max) = match bounds {
        Some((x0, y0, x1, y1)) => (
            json!(round6(x0)),
            json!(round6(y0)),
            json!(round6(x1)),
            json!(round6(y1)),
        ),
        None => (json!(null), json!(null), json!(null), json!(null)),
    };
    let mut body = json!({
        "x_min": x_min, "y_min": y_min,
        "x_max": x_max, "y_max": y_max,
        "width": bounds.map(|(x0, _, x1, _)| round6(x1 - x0)),
        "height": bounds.map(|(_, y0, _, y1)| round6(y1 - y0)),
        "item_count": counts.item_count,
        "measured_item_counts": counts.measured,
        "unmeasured_item_counts": counts.unmeasured,
        "unavailable_item_classes": counts.unavailable,
        "skipped_item_count": counts.skipped,
        "shared_kiid_count": counts.shared_kiids,
        "source": legacy_source,
    });
    board_source::provenance(&mut body, json!({ "bounds": bounds_source }), evidence);
    CallToolResult::json(&body)
}

/// The saved board, measured the way KiCad measures a live one
/// ([`konnect_sexp::bounds`]), with what the file cannot be measured for named.
fn saved_board_extents(
    board_path: &std::path::Path,
    why: &board_source::SavedBoard,
) -> CallToolResult {
    let tree = match std::fs::read_to_string(board_path)
        .map_err(|e| e.to_string())
        .and_then(|content| parse_sexp(&content).map_err(|e| e.to_string()))
    {
        Ok(tree) => tree,
        Err(reason) => {
            return CallToolResult::error(format!(
                "The board extents could not be read from '{}': {reason}.",
                board_path.display()
            ))
        }
    };
    let bounds = konnect_sexp::bounds::board_item_bounds(&tree);
    board_extents_body(
        bounds.union(),
        BoardExtentsCounts {
            item_count: bounds.items.len(),
            measured: json!(bounds.measured()),
            unmeasured: json!(bounds.not_measured),
            unavailable: Vec::new(),
            skipped: bounds.skipped,
            shared_kiids: 0,
        },
        "file",
        board_source::FROM_SAVED_BOARD,
        why.evidence(),
    )
}

/// The stackup as the saved board file declares it, or why it could not be
/// read. A live answer still wants this: KiCad's IPC API reports which layers
/// are enabled and what each is called, but not a layer's `signal`/`power`/
/// `user` type, which stays file-backed and is reported as such.
fn saved_stackup(board_path: &std::path::Path) -> Result<Vec<konnect_sexp::layers::Layer>, String> {
    let content = std::fs::read_to_string(board_path).map_err(|e| format!("{e}"))?;
    let tree = parse_sexp(&content).map_err(|e| format!("{e}"))?;
    if tree.find("layers").is_none() {
        return Err("no (layers) section in the board file".to_string());
    }
    Ok(konnect_sexp::layers::layers(&tree))
}

/// One reported layer. `on_file` is the matching `(layers …)` entry, which
/// carries the ordinal id and the type KiCad's IPC API does not expose —
/// absent for a layer the live editor has enabled that the file does not
/// carry, so those read `null` rather than being quietly invented.
fn layer_json(
    name: &str,
    display_name: &str,
    on_file: Option<&konnect_sexp::layers::Layer>,
) -> serde_json::Value {
    json!({
        "id": on_file.map(|saved| saved.id),
        "name": name,
        "display_name": display_name,
        "type": on_file.map(|saved| saved.kind.clone()),
        "user_name": on_file.and_then(|saved| saved.user_name.clone()),
        "copper": konnect_sexp::layers::is_copper_name(name),
    })
}

/// The `get_layer_list` payload. One builder, so the response shape cannot
/// depend on which board source answered.
fn layer_list_body(
    layers: Vec<serde_json::Value>,
    copper_layer_count: usize,
    sources: serde_json::Value,
    evidence: serde_json::Value,
    note: Option<String>,
) -> CallToolResult {
    let mut body = json!({
        "count": layers.len(),
        "copper_layer_count": copper_layer_count,
        "layers": layers,
    });
    board_source::provenance(&mut body, sources, evidence);
    if let Some(note) = note {
        body["file_backed_fields_note"] = json!(note);
    }
    CallToolResult::json(&body)
}

/// The saved stackup, reported as itself.
fn saved_layer_list(
    board_path: &std::path::Path,
    why: &board_source::SavedBoard,
) -> CallToolResult {
    let stack = match saved_stackup(board_path) {
        Ok(stack) => stack,
        Err(reason) => {
            return CallToolResult::error(format!(
                "The layer list could not be read from '{}': {reason}.",
                board_path.display()
            ))
        }
    };
    let layers: Vec<serde_json::Value> = stack
        .iter()
        .map(|layer| {
            let display_name = layer.user_name.as_deref().unwrap_or(&layer.name);
            layer_json(&layer.name, display_name, Some(layer))
        })
        .collect();
    layer_list_body(
        layers,
        konnect_sexp::layers::copper(&stack).len(),
        json!({
            "enabled_layers": board_source::FROM_SAVED_BOARD,
            "layer_ids": board_source::FROM_SAVED_BOARD,
            "layer_names": board_source::FROM_SAVED_BOARD,
            "layer_types": board_source::FROM_SAVED_BOARD,
            "copper_layer_count": board_source::FROM_DERIVED,
        }),
        why.evidence(),
        None,
    )
}

async fn handle_get_layer_list(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };

    let observation = board_source::read_board(
        ctx,
        &board_path,
        source,
        "layer list",
        |client, document| client.get_enabled_layers_with_names_in(document),
    )
    .await?;

    // Read the file only once an answer is going to be built from it. A
    // refusal never touches it, and parsing a board to reach the `(layers …)`
    // block near its top means reading every footprint, track and zone below.
    let enabled = match observation {
        board_source::BoardRead::Refused(refusal) => return Ok(refusal),
        board_source::BoardRead::Saved(why) => return Ok(saved_layer_list(&board_path, &why)),
        board_source::BoardRead::Live(enabled) => enabled,
    };

    // KiCad names the enabled set by its own layer enum, which is not the
    // ordinal the file writes, so the file's entry is joined by canonical name
    // rather than by id.
    let saved = saved_stackup(&board_path);
    let stack = saved.as_deref().unwrap_or(&[]);
    let layers: Vec<serde_json::Value> = enabled
        .layers
        .iter()
        .map(|layer| {
            layer_json(
                &layer.name,
                layer.display_name.as_deref().unwrap_or(&layer.name),
                stack.iter().find(|saved| saved.name == layer.name),
            )
        })
        .collect();
    let file_backed = if saved.is_ok() {
        board_source::FROM_SAVED_BOARD
    } else {
        board_source::FROM_UNAVAILABLE
    };
    Ok(layer_list_body(
        layers,
        enabled.copper_layer_count as usize,
        json!({
            "enabled_layers": board_source::FROM_IPC,
            "layer_ids": file_backed,
            "layer_names": board_source::FROM_IPC,
            "layer_types": file_backed,
            "copper_layer_count": board_source::FROM_IPC,
        }),
        board_source::live_evidence(),
        saved.err().map(|reason| {
            format!(
                "A layer's id and type have no KiCad IPC equivalent and the saved board file \
                 could not be read ({reason}), so both are null."
            )
        }),
    ))
}

async fn handle_add_layer(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let layer_name = match require_str(args, "layer_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let layer_type = match args.get("layer_type") {
        None => None,
        Some(serde_json::Value::String(kind))
            if matches!(
                kind.as_str(),
                "signal" | "power" | "mixed" | "jumper" | "user"
            ) =>
        {
            Some(kind.as_str())
        }
        Some(_) => {
            return Ok(crate::tools::invalid_arg(
                "layer_type",
                "must be signal, power, mixed, jumper, or user",
            ))
        }
    };

    // Fail closed on a name KiCad does not define. The layer set is closed, and
    // a board carrying an unknown name does not open at all — so writing one
    // returns success and hands back a file the user cannot load. Verified
    // against KiCAD 10: `(53 "User.8" user)` loads, `(53 "TestLayer" user)` is
    // refused with "Failed to load board".
    if !konnect_sexp::layers::is_canonical_name(&layer_name) {
        return Ok(CallToolResult::error(format!(
            "'{layer_name}' is not a KiCAD layer name, and a board containing one \
             cannot be opened. Names are fixed: F.Cu, B.Cu, In1.Cu..In30.Cu, \
             User.1..User.45, and the technical layers (Edge.Cuts, F.Mask, …). \
             To give a layer your own label, add the canonical layer and set its \
             user name — `(53 \"User.8\" user \"{layer_name}\")`."
        )));
    }

    let is_copper = konnect_sexp::layers::is_copper_name(&layer_name);
    let layer_type = match (layer_type, is_copper) {
        (None, true) => "signal",
        (None, false) => "user",
        (Some("user"), true) => {
            return Ok(crate::tools::invalid_arg(
                "layer_type",
                "a copper layer is signal, power, mixed, or jumper",
            ))
        }
        (Some(kind), false) if kind != "user" => {
            return Ok(crate::tools::invalid_arg(
                "layer_type",
                "a non-copper layer is user",
            ))
        }
        (Some(kind), _) => kind,
    };

    let stackup_values = match PairStackup::from_args(args) {
        Ok(values) => values,
        Err(refusal) => return Ok(refusal),
    };

    let content = std::fs::read_to_string(&board_path)?;
    let layers_pos = match add_layer_stackup::child(&content, &["layers"]) {
        Some((start, _)) => start,
        None => return Ok(CallToolResult::error("No (layers) section found")),
    };
    // Close of the layers block, by paren balance. A probe for a literal
    // "\n  )" misses every tab-indented KiCad 10 file.
    let close = match close_of_block(&content, layers_pos) {
        Some(p) => p,
        None => {
            return Ok(CallToolResult::error(
                "Unbalanced (layers) block; refusing to write",
            ))
        }
    };
    let tree = parse_sexp(&content)?;
    let plan = match plan_add_layer(&tree, &layer_name, layer_type) {
        Ok(plan) => plan,
        Err(reason) => return Ok(CallToolResult::error(reason)),
    };
    let stackup = match plan_pair_stackup(&content, &tree, &plan, stackup_values) {
        Ok(stackup) => stackup,
        Err(refusal) => return Ok(refusal),
    };

    let starts = layer_entry_starts(&content, layers_pos, close);
    // Match whatever the file already separates entries with; a one-line
    // table has no indent to copy.
    let separator = entry_indent(&content, layers_pos)
        .map(|indent| format!("\n{indent}"))
        .unwrap_or_else(|| " ".to_string());
    let entry = |l: &Layer| format!("({} \"{}\" {})", l.id, l.name, l.kind);
    let edit = match plan.back_copper_index {
        Some(index) => match starts.get(index) {
            Some(&pos) => SexpEdit::insert(
                pos,
                plan.added
                    .iter()
                    .map(|l| format!("{}{separator}", entry(l)))
                    .collect::<String>(),
            ),
            None => {
                return Ok(CallToolResult::error(
                    "Could not locate the B.Cu entry in the (layers) block; refusing to write",
                ))
            }
        },
        // After the last entry rather than immediately before the close, so
        // the newline and indent in front of `)` stay in front of it.
        None => SexpEdit::insert(
            content[..close].trim_end().len(),
            plan.added
                .iter()
                .map(|l| format!("{separator}{}", entry(l)))
                .collect::<String>(),
        ),
    };
    let edits = std::iter::once(edit)
        .chain(stackup.iter().flat_map(|stackup| stackup.edits.clone()))
        .collect();
    let new_content = apply_edits(content.clone(), edits);
    if let Err(reason) = edit_reads_back(&new_content, &plan.table, stackup.as_ref()) {
        return Ok(CallToolResult::error(format!(
            "The edited board did not read back as planned ({reason}); nothing was written."
        )));
    }
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    let requested = plan
        .added
        .iter()
        .find(|l| l.name == layer_name)
        .map(|l| l.id);
    let mut answer = json!({
        "added_layer": layer_name,
        "id": requested,
        "type": layer_type,
        "added_layers": plan.added.iter()
            .map(|l| json!({"name": l.name, "id": l.id, "type": l.kind}))
            .collect::<Vec<_>>(),
        "copper_layer_count": konnect_sexp::layers::copper(&plan.table).len(),
    });
    for (key, value) in stackup.into_iter().flat_map(|stackup| stackup.answer) {
        answer[key] = value;
    }
    Ok(CallToolResult::json(&answer))
}

use super::add_layer_stackup::{self, PairStackup, StackupPlan};
use konnect_sexp::layers::Layer;

/// The stackup edit that goes with a new inner copper pair, `None` when the
/// board has no stackup or the layer is not inner copper.
fn plan_pair_stackup(
    content: &str,
    tree: &SexpNode,
    plan: &AddLayerPlan,
    values: Option<PairStackup>,
) -> Result<Option<StackupPlan>, CallToolResult> {
    let pair = match plan.added.as_slice() {
        [upper, lower] if add_layer_stackup::of(tree).is_some() => [&*upper.name, &*lower.name],
        _ if values.is_some() => return Err(add_layer_stackup::unused()),
        _ => return Ok(None),
    };
    let values = values.ok_or_else(add_layer_stackup::missing)?;
    let before = konnect_sexp::layers::layers(tree);
    add_layer_stackup::plan(content, tree, &before, pair, &values)
        .map(Some)
        .map_err(CallToolResult::error)
}

/// What `add_layer` will write: the new entries, where they go, and the whole
/// table as it must read back afterwards.
#[derive(Debug)]
struct AddLayerPlan {
    added: Vec<Layer>,
    /// Inner copper goes in front of `B.Cu`, the entry at this index: KiCad
    /// reads copper in file order, and inner copper listed after `B.Cu` is
    /// dropped on load. `None` appends at the end of the table.
    back_copper_index: Option<usize>,
    table: Vec<Layer>,
}

/// Decide the entries `add_layer` writes, or why it must not write.
///
/// Every rule here was measured with `kicad-cli pcb upgrade` 10.0.8 (#127):
/// KiCad will not load a board with an odd copper count, silently drops a
/// repeated name or an inner layer past a gap, and keeps a written `(stackup …)`
/// as it was, so a copper, mask, paste or silkscreen layer added to such a
/// board is missing from its stackup. Konnect writes stackup entries for inner
/// copper only, in the same edit (`add_layer_stackup`, #178).
fn plan_add_layer(tree: &SexpNode, name: &str, kind: &str) -> Result<AddLayerPlan, String> {
    use konnect_sexp::layers::{
        canonical_id, copper, inner_copper_index, layers, numbering, LayerNumbering,
    };
    let stack = layers(tree);
    if stack.iter().any(|l| l.name == name) {
        return Err(format!(
            "'{name}' is already on the board; nothing was written."
        ));
    }
    let scheme = numbering(&stack).ok_or(
        "The layer table does not number F.Cu and B.Cu as KiCad does (0 and 2, or 0 and 31 \
         before KiCad 9), so a new layer's ordinal cannot be chosen; nothing was written.",
    )?;
    if let Some(odd) = stack
        .iter()
        .find(|l| canonical_id(&l.name, scheme) != Some(l.id))
    {
        return Err(format!(
            "The board numbers '{}' as {}, which is not KiCad's ordinal for it in this file's \
             scheme; re-save the board in KiCad first. Nothing was written.",
            odd.name, odd.id
        ));
    }
    if add_layer_stackup::is_technical_stackup_layer(name) && add_layer_stackup::of(tree).is_some()
    {
        return Err(format!(
            "The board defines a stackup, and Konnect cannot add '{name}' to it (#716). \
             Add the layer in KiCad's Board Setup, under Board Stackup. Nothing was written."
        ));
    }
    let layer = |n: &str, kind: &str| -> Result<Layer, String> {
        Ok(Layer {
            id: canonical_id(n, scheme).ok_or(format!(
                "'{n}' has no ordinal in this board's {} numbering; re-save the board in \
                 KiCad 10 first. Nothing was written.",
                match scheme {
                    LayerNumbering::Legacy => "KiCad 8",
                    LayerNumbering::KiCad9 => "KiCad 9",
                }
            ))?,
            name: n.to_string(),
            kind: kind.to_string(),
            user_name: None,
        })
    };

    let (added, back_copper_index) = match inner_copper_index(name) {
        None => (vec![layer(name, kind)?], None),
        Some(n) => {
            let present: Vec<&str> = copper(&stack).iter().map(|l| l.name.as_str()).collect();
            let inner = present.len().saturating_sub(2) as u32;
            let expected: Vec<String> = std::iter::once("F.Cu".to_string())
                .chain((1..=inner).map(|i| format!("In{i}.Cu")))
                .chain(std::iter::once("B.Cu".to_string()))
                .collect();
            if present != expected || inner % 2 == 1 {
                return Err(format!(
                    "The board's copper layers are listed as {present:?}; KiCad needs an even \
                     count listed F.Cu, In1.Cu.., B.Cu. Re-save the board in KiCad first. \
                     Nothing was written."
                ));
            }
            if n != inner + 1 && n != inner + 2 {
                return Err(format!(
                    "Inner copper is added in pairs, next to the existing ones: this board's \
                     next pair is In{}.Cu and In{}.Cu. Nothing was written.",
                    inner + 1,
                    inner + 2
                ));
            }
            // The caller typed only the layer it named; its partner is a
            // plain signal layer.
            let pair = [inner + 1, inner + 2]
                .iter()
                .map(|&i| {
                    let partner = format!("In{i}.Cu");
                    layer(&partner, if i == n { kind } else { "signal" })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let back = stack.iter().position(|l| l.name == "B.Cu");
            (pair, back)
        }
    };
    let insert_at = back_copper_index.unwrap_or(stack.len());
    let table = stack[..insert_at]
        .iter()
        .chain(&added)
        .chain(&stack[insert_at..])
        .cloned()
        .collect();
    Ok(AddLayerPlan {
        added,
        back_copper_index,
        table,
    })
}

/// Byte offset of each entry's `(` inside the `(layers …)` block, in file
/// order, which is the order `konnect_sexp::layers::layers` returns them in.
fn layer_entry_starts(content: &str, open_pos: usize, close: usize) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in content[open_pos..close].char_indices() {
        if in_str {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' => {
                if depth == 1 {
                    starts.push(open_pos + i);
                }
                depth += 1;
            }
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    starts
}

/// Re-read the edited file's layer table and stackup and compare them with the
/// plan, so a misplaced insert is refused instead of written.
fn edit_reads_back(
    new_content: &str,
    planned: &[Layer],
    stackup: Option<&StackupPlan>,
) -> Result<(), String> {
    let tree = parse_sexp(new_content).map_err(|e| format!("the board no longer parses: {e}"))?;
    let read = konnect_sexp::layers::layers(&tree);
    let key = |l: &Layer| (l.id, l.name.clone(), l.kind.clone());
    if !read.iter().map(key).eq(planned.iter().map(key)) {
        return Err(format!(
            "read {:?}",
            read.iter().map(|l| &l.name).collect::<Vec<_>>()
        ));
    }
    stackup.map_or(Ok(()), |stackup| stackup.reads_back(&tree, &read))
}

async fn handle_set_active_layer(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let layer = match require_str(args, "layer") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };

    Ok(CallToolResult::error_kind(
        crate::mcp::error::ToolErrorKind::UnsupportedCapability {
            capability: "set_active_layer".to_string(),
            kicad_version: None,
        },
        format!(
            "Cannot set active layer '{layer}' for '{}': active layer is editor-session state, and the bundled stable KiCad IPC protocol does not expose a supported mutation or readback. The board file was not changed.",
            board_path.display()
        ),
    ))
}

#[cfg(test)]
mod active_layer_refusal_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::{BoardAccess, ServerConfig};
    use std::sync::Arc;

    fn test_ctx() -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    fn body(result: &CallToolResult) -> serde_json::Value {
        let text = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text,
            other => panic!("expected text result, got {other:?}"),
        };
        serde_json::from_str(text).expect("structured tool result")
    }

    #[tokio::test]
    async fn set_active_layer_is_typed_unsupported_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("safe.kicad_pcb");
        let original = b"(kicad_pcb\n\t(version 20260206)\n\t(generator \"pcbnew\")\n\t(setup\n\t\t(pad_to_mask_clearance 0)\n\t)\n)\n";
        std::fs::write(&board, original).unwrap();

        let result = handle_set_active_layer(
            &json!({"board": board.to_str().unwrap(), "layer": "B.Cu"}),
            &test_ctx(),
        )
        .await
        .unwrap();

        assert!(result.is_error);
        let body = body(&result);
        assert_eq!(body["error"]["kind"], "unsupported_capability");
        assert_eq!(body["error"]["capability"], "set_active_layer");
        assert!(body["message"].as_str().unwrap().contains("not changed"));
        assert_eq!(std::fs::read(&board).unwrap(), original);
    }

    #[test]
    fn set_active_layer_catalogue_discloses_refusal_and_no_file_write_contract() {
        let tool = tools()
            .into_iter()
            .find(|tool| tool.name == "set_active_layer")
            .expect("registered tool");

        assert_eq!(tool.board_access, BoardAccess::None);
        assert!(tool.description.contains("unsupported_capability"));
        assert!(tool.description.contains("never writes"));
        assert!(!tool.description.contains("recorded in the board file"));
    }
}

async fn handle_add_board_outline(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let x1 = match super::require_board_mm(args, "x1") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let y1 = match super::require_board_mm(args, "y1") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let x2 = match super::require_board_mm(args, "x2") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let y2 = match super::require_board_mm(args, "y2") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let corner_radius = match args.get("corner_radius") {
        None | Some(serde_json::Value::Null) => 0.0,
        Some(value) => match value.as_f64() {
            Some(radius) => radius,
            None => {
                return Ok(CallToolResult::error_kind(
                    crate::mcp::error::ToolErrorKind::InvalidArgument {
                        field: "corner_radius".to_string(),
                        reason: "must be a number".to_string(),
                    },
                    "Argument 'corner_radius' must be a number",
                ));
            }
        },
    };
    let primitives = match rounded_rectangle_outline(x1, y1, x2, y2, corner_radius) {
        Ok(primitives) => primitives,
        Err((field, reason)) => {
            return Ok(CallToolResult::error_kind(
                crate::mcp::error::ToolErrorKind::InvalidArgument {
                    field: field.to_string(),
                    reason: reason.clone(),
                },
                format!("Argument '{field}' is invalid: {reason}"),
            ));
        }
    };
    let w = 0.05_f64;
    let line_count = primitives
        .iter()
        .filter(|primitive| matches!(primitive, OutlinePrimitive::Line { .. }))
        .count();
    let arc_count = primitives.len() - line_count;

    let items = outline_items(&primitives, w)?;
    let fallback_reason = match attempt_ipc_write(ctx, &board_path, "board outline", move |c| {
        c.create_items(items).map(|_| ())
    })
    .await?
    {
        BoardWrite::Ipc(()) => {
            return Ok(CallToolResult::json(&json!({
                "x1": round6(x1), "y1": round6(y1), "x2": round6(x2), "y2": round6(y2),
                "width": round6((x2-x1).abs()), "height": round6((y2-y1).abs()),
                "corner_radius": corner_radius,
                "line_count": line_count, "arc_count": arc_count,
                "source": "ipc"
            })))
        }
        BoardWrite::Refused(err) => return Ok(err),
        BoardWrite::File(reason) => reason,
    };

    let outline = format_outline(&primitives, "Edge.Cuts", w);

    let content = std::fs::read_to_string(&board_path)?;
    let close_pos = content.rfind(')').unwrap_or(content.len());
    let new_content = apply_edits(content.clone(), vec![SexpEdit::insert(close_pos, outline)]);
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    Ok(CallToolResult::json(&json!({
        "x1": round6(x1), "y1": round6(y1), "x2": round6(x2), "y2": round6(y2),
        "width": round6((x2-x1).abs()), "height": round6((y2-y1).abs()),
        "corner_radius": corner_radius,
        "line_count": line_count, "arc_count": arc_count,
        "source": "file",
        "fallback_reason": fallback_reason.evidence(),
        "warning": fallback_reason.warning()
    })))
}

fn graphic_json(
    uuid: &str,
    kind: &str,
    layer: &str,
    origin: Option<(f64, f64)>,
) -> serde_json::Value {
    json!({
        "uuid": uuid,
        "type": kind,
        "layer": layer,
        "x": origin.map(|(x, _)| x),
        "y": origin.map(|(_, y)| y),
    })
}

async fn handle_delete_graphics(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let uuids = match opt_str_list(args, "uuids") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let kinds = match opt_str_list(args, "types") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let layer = args["layer"].as_str().map(str::to_string);
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

    if let Some(unknown) = kinds
        .iter()
        .flatten()
        .find(|kind| !GRAPHIC_KINDS.contains(&kind.as_str()))
    {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: "types".to_string(),
                reason: format!("unknown graphic type '{unknown}'"),
            },
            format!(
                "Unknown graphic type '{unknown}'. Valid types: {}.",
                GRAPHIC_KINDS.join(", ")
            ),
        ));
    }

    let filter = GraphicFilter {
        uuids,
        kinds,
        layer,
    };
    // An unfiltered call would wipe every graphic on the board. That is never
    // what a caller means by omitting the arguments, so it has to be spelled
    // out — layer by layer, or by UUID.
    if filter.is_empty() {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: "filter".to_string(),
                reason: "at least one of 'uuids', 'layer', or 'types' is required".to_string(),
            },
            "delete_graphics needs a filter: pass 'layer' (e.g. 'Edge.Cuts'), 'uuids', \
             or 'types'. Run it with dry_run to see what a filter would match."
                .to_string(),
        ));
    }

    // The board KiCad holds first. The fallback gate is the typed transport
    // classification plus session memory: file mode is available only when
    // this server has never observed the requested board live.
    let ipc_board = board_path.clone();
    let ipc_filter = filter.clone();
    let attempt = attempt_ipc_write(ctx, &board_path, "graphic deletion", move |c| {
        let document = c.find_open_board(&ipc_board)?;
        let matched: Vec<konnect_ipc::IpcGraphic> = c
            .get_board_graphics_in(document.clone())?
            .into_iter()
            .filter(|g| ipc_filter.matches(&g.uuid, &g.kind, &g.layer))
            .collect();
        if !dry_run {
            if let Some(anonymous) = matched.iter().find(|g| g.uuid.is_empty()) {
                anyhow::bail!(
                    "KiCad returned a {} on {} with no identifier, so it cannot be deleted; \
                     nothing was deleted",
                    anonymous.kind,
                    anonymous.layer
                );
            }
            c.delete_items_in(document, matched.iter().map(|g| g.uuid.clone()).collect())?;
        }
        Ok(matched)
    })
    .await?;

    let (graphics, source, fallback_reason) = match attempt {
        BoardWrite::Ipc(matched) => (
            matched
                .iter()
                .map(|g| {
                    graphic_json(
                        &g.uuid,
                        &g.kind,
                        &g.layer,
                        g.origin.as_ref().map(|p| (p.x, p.y)),
                    )
                })
                .collect::<Vec<_>>(),
            "ipc",
            None,
        ),
        BoardWrite::Refused(result) => return Ok(result),
        BoardWrite::File(reason) => {
            let content = std::fs::read_to_string(&board_path)?;
            let matched: Vec<FileGraphic> = read_file_graphics(&content)
                .into_iter()
                .filter(|g| filter.matches(&g.uuid, g.kind, &g.layer))
                .collect();
            let graphics = matched
                .iter()
                .map(|g| graphic_json(&g.uuid, g.kind, &g.layer, g.origin))
                .collect::<Vec<_>>();

            if !dry_run && !matched.is_empty() {
                let edits = matched
                    .iter()
                    .map(|g| SexpEdit::delete(g.span.0, g.span.1))
                    .collect();
                write_atomic_if_unchanged(
                    &board_path,
                    &content,
                    &apply_edits(content.clone(), edits),
                )?;
            }
            (graphics, "file", Some(reason))
        }
    };

    Ok(CallToolResult::json(&json!({
        "count": graphics.len(),
        "deleted": if dry_run { 0 } else { graphics.len() },
        "dry_run": dry_run,
        "graphics": graphics,
        "source": source,
        "fallback_reason": fallback_reason.as_ref().map(NoLiveBoard::evidence),
        "warning": if source == "file" && !dry_run {
            fallback_reason.as_ref().map(NoLiveBoard::warning)
        } else {
            None
        }
    })))
}

async fn handle_add_mounting_hole(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let x = match super::require_board_mm(args, "x") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let y = match super::require_board_mm(args, "y") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let drill_diameter_mm = args["drill_diameter"].as_f64().unwrap_or(3.2);
    let reference = args["reference"].as_str().unwrap_or("H1").to_string();

    // The name must be one stock KiCad resolves (#462). A drill with no
    // shipped footprint is refused here, before any transport is dialled or
    // any byte written.
    let Some(spec) = MountingHoleSpec::new(drill_diameter_mm, reference) else {
        return Ok(mounting_hole_refusal(drill_diameter_mm));
    };

    // Prefer KiCad's own footprint. When `MountingHole.pretty` resolves from
    // this machine (project or global fp-lib-table, or a discovered install),
    // the hole placed is that library footprint — pads, courtyard, comments
    // layer circle and all — exactly as `place_component` would place it, so
    // the name and the geometry are KiCad's and `lib_footprint_mismatch` has
    // nothing to say. Without a resolvable library, Konnect's own NPTH
    // geometry is written under the same shipped name and the response says
    // so.
    let library_source =
        super::pcb_components::resolve_footprint_source(&spec.lib_id, &board_path).ok();
    let geometry = if library_source.is_some() {
        "library"
    } else {
        "inline"
    };
    let text_offset = mounting_hole_text_offset(spec.drill_diameter_mm);
    let prepared = match &library_source {
        Some(source) => {
            match super::pcb_components::PreparedFootprintPlacement::from_library(
                source,
                &spec.lib_id,
                &spec.reference,
                None,
                x,
                y,
                0.0,
                "F.Cu",
                board_path.parent(),
            ) {
                Ok(prepared) => prepared,
                Err(error) => return Ok(CallToolResult::error(error.to_string())),
            }
        }
        None => super::pcb_components::PreparedFootprintPlacement::from_inline(
            "MountingHole".to_string(),
            vec![mounting_hole_pad(spec.drill_diameter_mm)],
            Vec::new(),
            konnect_ipc::IpcFieldPlacement {
                fields: Vec::new(),
                reference_at: Some((0.0, text_offset, 0.0)),
                value_at: Some((0.0, -text_offset, 0.0)),
            },
            format_npth_footprint(x, y, &spec),
        ),
    };
    let geometry_note = (geometry == "inline").then(|| {
        format!(
            "KiCad's MountingHole library was not resolvable from this machine, so Konnect's \
             own unplated-hole geometry was placed under the shipped name {}; KiCad may \
             report lib_footprint_mismatch until the footprint is updated from the library",
            spec.lib_id
        )
    });

    // A mounting hole is a footprint, so the same rule as every other
    // board-mutating tool applies (see `attempt_ipc_write`): the request must
    // name the board KiCAD has open, and only an IPC transport that was never
    // reached may fall back to editing the file.
    let requested_board = board_path.clone();
    let lib_id_ipc = spec.lib_id.clone();
    let reference_ipc = spec.reference.clone();
    let prepared_ipc = prepared.clone();
    let attempt = attempt_ipc_write(ctx, &board_path, "mounting hole", move |c| {
        let geometry = prepared_ipc.ipc()?;
        c.place_footprint(
            &requested_board,
            &lib_id_ipc,
            &reference_ipc,
            &prepared_ipc.value,
            &geometry.pads,
            &geometry.graphics,
            &geometry.fields,
            x,
            y,
            0.0,
            "F.Cu",
        )
    })
    .await?;

    match attempt {
        BoardWrite::Ipc(fp) => Ok(CallToolResult::json(&json!({
            "reference": fp.reference, "x": round6(fp.position.x), "y": round6(fp.position.y),
            "drill_diameter": spec.drill_diameter_mm, "footprint": fp.footprint,
            "geometry": geometry,
            "geometry_note": geometry_note,
            "source": "ipc"
        }))),
        BoardWrite::Refused(err) => Ok(err),
        BoardWrite::File(reason) => {
            // No live KiCad now, and this board was not observed live during
            // the current server session: use the guarded file path.
            // Duplicate-reference rejection, atomic insertion, and identity-
            // bound readback are one operation for both library and inline
            // geometry.
            let footprint = match insert_mounting_hole_file(&board_path, &spec, &prepared) {
                Ok(footprint) => footprint,
                Err(result) => return Ok(result),
            };

            Ok(CallToolResult::json(&json!({
                "reference": spec.reference, "x": round6(x), "y": round6(y),
                "drill_diameter": spec.drill_diameter_mm,
                "footprint": footprint,
                "geometry": geometry,
                "geometry_note": geometry_note,
                "source": "file",
                "fallback_reason": reason.evidence(),
                "warning": reason.warning()
            })))
        }
    }
}

async fn handle_add_board_text(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let text = match require_str(args, "text") {
        Ok(v) if v.trim().is_empty() => {
            return Ok(super::invalid_arg(
                "text",
                "must contain visible characters",
            ))
        }
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let x = match super::require_board_mm(args, "x") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let y = match super::require_board_mm(args, "y") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let layer = match graphic_layer_argument(args) {
        Ok(layer) => layer,
        Err(error) => return Ok(error),
    };
    let size = match super::opt_positive_f64(args, "size")
        .and_then(|size| super::checked_board_mm(size.unwrap_or(1.0), "size"))
    {
        Ok(value) if value > 0.0 => value,
        Ok(_) => return Ok(super::invalid_arg("size", "must be at least 1 nm")),
        Err(error) => return Ok(error),
    };
    // pcbnew mirrors every back-layer text; KiCad's DRC flags one that is not.
    let mirrored = layer.starts_with("B.");
    let rotation = args["rotation"].as_f64().unwrap_or(0.0);
    if !round6(rotation).is_finite() {
        return Ok(super::invalid_arg(
            "rotation",
            "must remain finite when formatted",
        ));
    }

    let text_ipc = text.clone();
    let layer_ipc = layer.clone();
    let fallback_reason = match attempt_ipc_write(ctx, &board_path, "board text", move |c| {
        let bt = builders::board_text(&layer_ipc, &text_ipc, x, y, size, rotation, mirrored)?;
        let any = builders::pack_any(&bt, "kiapi.board.types.BoardText");
        c.create_items(vec![any]).map(|_| ())
    })
    .await?
    {
        BoardWrite::Ipc(()) => {
            return Ok(CallToolResult::json(&json!({
                "text": text, "x": round6(x), "y": round6(y), "layer": layer, "size": size,
                "source": "ipc"
            })))
        }
        BoardWrite::Refused(err) => return Ok(err),
        BoardWrite::File(reason) => reason,
    };

    let gr_text = format_gr_text(&text, x, y, rotation, &layer, size, mirrored);
    let content = std::fs::read_to_string(&board_path)?;
    let close_pos = content.rfind(')').unwrap_or(content.len());
    let new_content = apply_edits(content.clone(), vec![SexpEdit::insert(close_pos, gr_text)]);
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    Ok(CallToolResult::json(&json!({
        "text": text, "x": round6(x), "y": round6(y), "layer": layer, "size": size,
        "source": "file",
        "fallback_reason": fallback_reason.evidence(),
        "warning": fallback_reason.warning()
    })))
}

/// Shared implementation of `add_zone` and its `add_copper_pour` alias.
///
/// IPC first: with KiCAD live on the board, the zone is created through the
/// API and refilled, so it appears immediately and is part of the user's undo
/// stack. Only when no live KiCAD answers does this fall back to inserting the
/// `(zone …)` S-expression, which is reported with an explicit warning — a
/// file-only edit is invisible to an open pcbnew and is discarded by its next
/// save (#192), and that is exactly what `add_zone` used to do unconditionally.
pub(crate) async fn add_zone_impl(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let net_name = match require_str(args, "net_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let layer = match require_str(args, "layer") {
        Ok(v) => match canonical_board_layer(v) {
            Ok(layer) if konnect_sexp::layers::is_copper_name(&layer) => layer,
            Ok(layer) => {
                return Ok(crate::tools::invalid_arg(
                    "layer",
                    &format!("'{layer}' is not a copper layer; a zone needs one such as F.Cu"),
                ))
            }
            Err(error) => return Ok(error),
        },
        Err(e) => return Ok(e),
    };
    let clearance = match positive_mm(args, "clearance", DEFAULT_ZONE_CLEARANCE_MM) {
        Ok(v) => v,
        Err(error) => return Ok(error),
    };
    let min_width = match positive_mm(args, "min_width", DEFAULT_ZONE_MIN_WIDTH_MM) {
        Ok(v) => v,
        Err(error) => return Ok(error),
    };
    let zone_name = args["name"].as_str().unwrap_or("").to_string();
    let priority = args["priority"].as_u64().unwrap_or(0) as u32;
    let connection = match PadConnection::parse(args["pad_connection"].as_str()) {
        Ok(v) => v,
        Err(message) => return Ok(CallToolResult::error(message)),
    };
    let points = match zone_outline(args) {
        Ok(points) => points,
        Err(error) => return Ok(error),
    };

    let describe = || {
        json!({
            "net": net_name,
            "layer": layer,
            "point_count": points.len(),
            "name": zone_name,
            "priority": priority,
            "pad_connection": connection.as_str(),
        })
    };

    let net_ipc = net_name.clone();
    let layer_ipc = layer.clone();
    let name_ipc = zone_name.clone();
    let points_ipc = points.clone();
    let ipc_attempt = attempt_ipc_write(ctx, &board_path, "zone", move |c| {
        c.add_zone(&konnect_ipc::builders::ZoneSpec {
            layer: &layer_ipc,
            net_name: &net_ipc,
            points: &points_ipc,
            clearance_mm: clearance,
            min_thickness_mm: min_width,
            name: &name_ipc,
            priority,
            connection: connection.as_ipc(),
        })
    })
    .await?;

    let fallback_reason = match ipc_attempt {
        BoardWrite::Refused(err) => return Ok(err),
        BoardWrite::Ipc(zone_id) => {
            let mut body = describe();
            body["source"] = json!("ipc");
            body["zone_id"] = match zone_id {
                Some(id) => json!(id),
                None => serde_json::Value::Null,
            };
            return Ok(CallToolResult::json(&body));
        }
        BoardWrite::File(reason) => reason,
    };

    let content = std::fs::read_to_string(&board_path)?;
    let tree = konnect_sexp::parse_sexp(&content)?;
    // The empty name is KiCad's no-net pour, a legitimate isolated fill.
    if konnect_sexp::net::names_nets_in_place(&tree)
        && !net_name.is_empty()
        && !nets_carried_by_board_items(&tree).contains(&net_name)
    {
        return Ok(CallToolResult::error(format!(
            "Net '{net_name}' is not carried by any pad, track or via on {}. A zone on it \
             would fill as dead copper. Check the name (case matters) with get_nets_list, \
             or put the net on copper first (update the board from the schematic, assign \
             a pad's net, route_trace or add_via).",
            board_path.display()
        )));
    }
    let Some(net) = konnect_sexp::net::net_ref_for_write(&tree, &net_name) else {
        return Ok(CallToolResult::error(format!(
            "Net '{net_name}' is not declared in {}'s net table. On this legacy-format board \
             a zone must reference a declared net id — writing it anyway would attach the \
             copper to net 0, the unconnected pseudo-net (#192). Declare it first with \
             add_net, or check the name with get_nets_list.",
            board_path.display()
        )));
    };
    let zone_sexp = format_zone_polygon(
        &net, &layer, clearance, min_width, &points, &zone_name, priority, connection,
    );

    let close_pos = content.rfind(')').unwrap_or(content.len());
    let new_content = apply_edits(
        content.clone(),
        vec![SexpEdit::insert(close_pos, zone_sexp)],
    );
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    let mut body = describe();
    body["source"] = json!("file");
    body["fallback_reason"] = fallback_reason.evidence();
    body["warning"] = json!(fallback_reason.warning());
    body["filled"] = json!(false);
    body["fill_instructions"] = json!(ZONE_FILL_INSTRUCTIONS);
    Ok(CallToolResult::json(&body))
}

async fn handle_add_zone(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    add_zone_impl(args, ctx).await
}

async fn handle_import_svg_logo(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let svg_path = get_path(args, "svg")?;
    let width_mm = match require_f64(args, "width_mm") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let x = args["x"].as_f64().unwrap_or(0.0);
    let y = args["y"].as_f64().unwrap_or(0.0);
    let layer = match graphic_layer_argument(args) {
        Ok(layer) => layer,
        Err(error) => return Ok(error),
    };

    let svg_content = std::fs::read_to_string(&svg_path)?;
    let logo = crate::tools::svg_import::extract_polygons(&svg_content)?;
    if logo.polygons.is_empty() {
        return Ok(CallToolResult::error(
            "No fillable paths found in the SVG (only <path> elements are supported).",
        ));
    }

    let placed =
        crate::tools::svg_import::scale_and_place(&logo.polygons, logo.width, width_mm, x, y);

    let layer_ipc = layer.clone();
    let placed_ipc = placed.clone();
    let ipc_attempt = attempt_ipc_write(ctx, &board_path, "SVG logo", move |c| {
        let shape = builders::board_polygon(&layer_ipc, 0.0, true, &placed_ipc)?;
        let any = builders::pack_any(&shape, "kiapi.board.types.BoardGraphicShape");
        c.create_items(vec![any]).map(|_| ())
    })
    .await?;
    if let BoardWrite::Refused(err) = ipc_attempt {
        return Ok(err);
    }
    if matches!(ipc_attempt, BoardWrite::Ipc(())) {
        return Ok(CallToolResult::json(&json!({
            "polygon_count": placed.len(),
            "layer": layer,
            "width_mm": width_mm,
            "source": "ipc"
        })));
    }

    let mut sexp = String::new();
    for polygon in &placed {
        sexp.push_str(&format_gr_poly(polygon, &layer));
    }
    let content = std::fs::read_to_string(&board_path)?;
    let close_pos = content.rfind(')').unwrap_or(content.len());
    let new_content = apply_edits(content.clone(), vec![SexpEdit::insert(close_pos, sexp)]);
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    Ok(CallToolResult::json(&json!({
        "polygon_count": placed.len(),
        "layer": layer,
        "width_mm": width_mm,
        "source": "file",
        "warning": FILE_ONLY_EDIT_WARNING
    })))
}

#[cfg(test)]
mod layers_block_tests {
    use super::*;

    // Both indent styles, same content: KiCad 9 writes two spaces, 10 writes tabs.
    const SPACES: &str =
        "(kicad_pcb\n  (layers\n    (0 \"F.Cu\" signal)\n    (2 \"B.Cu\" signal)\n  )\n)";
    const TABS: &str =
        "(kicad_pcb\n\t(layers\n\t\t(0 \"F.Cu\" signal)\n\t\t(2 \"B.Cu\" signal)\n\t)\n)";

    fn layers_close(content: &str) -> usize {
        close_of_block(content, content.find("(layers").unwrap()).unwrap()
    }

    #[test]
    fn close_of_block_finds_the_same_close_under_either_indent() {
        for content in [SPACES, TABS] {
            let close = layers_close(content);
            // Everything up to the close balances, and the block ends after the
            // last entry rather than inside the first one.
            assert_eq!(&content[close..close + 1], ")");
            assert!(content[..close].contains("B.Cu"));
        }
    }

    #[test]
    fn close_of_block_is_not_the_first_paren_in_the_block() {
        // The old probe fell back to the first ')' — the close of entry one —
        // and wrote the new layer inside it.
        let content = TABS;
        let start = content.find("(layers").unwrap();
        let first = start + content[start..].find(')').unwrap();
        assert_ne!(layers_close(content), first);
    }

    #[test]
    fn close_of_block_ignores_parens_inside_strings() {
        let content = "(kicad_pcb\n\t(layers\n\t\t(0 \"F.Cu)(\" signal)\n\t)\n)";
        let close = layers_close(content);
        assert!(content[..close].contains("F.Cu)("));
    }

    #[test]
    fn close_of_block_refuses_an_unbalanced_block() {
        assert_eq!(close_of_block("(layers\n\t(0 \"F.Cu\" signal)", 0), None);
    }

    #[test]
    fn entry_indent_matches_the_file() {
        assert_eq!(
            entry_indent(SPACES, SPACES.find("(layers").unwrap()).as_deref(),
            Some("    ")
        );
        assert_eq!(
            entry_indent(TABS, TABS.find("(layers").unwrap()).as_deref(),
            Some("\t\t")
        );
    }

    #[test]
    fn entry_indent_declines_an_empty_block_rather_than_guessing() {
        let empty = "(kicad_pcb\n\t(layers\n\t)\n)";
        assert_eq!(entry_indent(empty, empty.find("(layers").unwrap()), None);
    }

    #[test]
    fn layers_canonical_names_match_kicads_own_enum() {
        // Guards konnect_sexp::layers::is_canonical_name against drift: the
        // authority is KiCAD's BoardLayer enum, shipped in the API protos.
        // Variant name -> file name is `BL_` off, remaining `_` to `.`.
        use konnect_ipc::gen::kiapi::board::types::BoardLayer;
        let sentinels = ["BL_UNKNOWN", "BL_UNDEFINED", "BL_UNSELECTED"];
        let mut checked = 0;
        for i in 0..=200i32 {
            let Ok(layer) = BoardLayer::try_from(i) else {
                continue;
            };
            let variant = layer.as_str_name();
            if sentinels.contains(&variant) {
                continue;
            }
            let name = variant.trim_start_matches("BL_").replacen('_', ".", 1);
            assert!(
                konnect_sexp::layers::is_canonical_name(&name),
                "{variant} maps to '{name}', which is_canonical_name rejects"
            );
            checked += 1;
        }
        // Cheap guard against the loop silently matching nothing.
        assert!(checked > 90, "only {checked} layers checked");
    }
}

/// Shared scaffolding for this module's tests: a `ToolContext` pointed at a
/// given IPC address, and a mock KiCad that answers `GetOpenDocuments` with
/// one board and delegates every other command to the test.
#[cfg(test)]
pub(crate) mod board_mock {
    use crate::router::ToolRouter;
    use crate::test_support::MockIpcServer;
    use crate::tools::{ServerConfig, ToolContext};
    use konnect_ipc::gen::kiapi;
    use std::sync::Arc;

    /// An empty `address` classifies as transport-unreachable, which is the
    /// file-editing path — no live KiCad needed.
    pub fn ctx_talking_to(address: String) -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: address,
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    /// A rep0 endpoint playing a KiCad that holds `board` open. `respond`
    /// answers the commands the test cares about and returns `None` for the
    /// rest; the socket, the envelope, and the `GetOpenDocuments` answer are
    /// handled here so each test only writes its own command arms.
    pub fn spawn_kicad_holding_board(
        board: &std::path::Path,
        respond: impl Fn(&prost_types::Any) -> Option<prost_types::Any> + Send + 'static,
    ) -> MockIpcServer {
        spawn_kicad_holding_boards(&[board], respond)
    }

    /// What KiCad 10.0.5 answers `GetItems` with for a class it will not list
    /// on a board (tables and generators among them), measured 2026-10-03.
    pub const KICAD_CLASS_REFUSAL: &str =
        "none of the requested types are valid for a Board object";

    /// As [`spawn_kicad_holding_board`], refusing `GetItems` for each class in
    /// `refused` with `AS_BAD_REQUEST` and [`KICAD_CLASS_REFUSAL`], as KiCad
    /// 10.0.5 refuses tables and generators.
    pub fn spawn_kicad_holding_board_refusing(
        board: &std::path::Path,
        refused: Vec<kiapi::common::types::KiCadObjectType>,
        respond: impl Fn(&prost_types::Any) -> Option<prost_types::Any> + Send + 'static,
    ) -> MockIpcServer {
        use prost::Message;
        let documents = vec![board_document(&board.to_string_lossy())];
        MockIpcServer::spawn("board-refusing-classes", move |request| {
            let command = request.message.expect("a command");
            let reply = |status: kiapi::common::ApiStatusCode, error: &str, message| {
                kiapi::common::ApiResponse {
                    status: Some(kiapi::common::ApiResponseStatus {
                        status: status as i32,
                        error_message: error.to_string(),
                    }),
                    header: None,
                    message,
                }
            };
            if command.type_url.ends_with("GetOpenDocuments") {
                return reply(
                    kiapi::common::ApiStatusCode::AsOk,
                    "",
                    Some(konnect_ipc::builders::pack_any(
                        &kiapi::common::commands::GetOpenDocumentsResponse {
                            documents: documents.clone(),
                        },
                        "kiapi.common.commands.GetOpenDocumentsResponse",
                    )),
                );
            }
            if command.type_url.ends_with("GetItems") {
                let asked = kiapi::common::commands::GetItems::decode(command.value.as_slice())
                    .expect("GetItems request");
                if refused
                    .iter()
                    .any(|kind| asked.types.contains(&(*kind as i32)))
                {
                    return reply(
                        kiapi::common::ApiStatusCode::AsBadRequest,
                        KICAD_CLASS_REFUSAL,
                        None,
                    );
                }
            }
            reply(kiapi::common::ApiStatusCode::AsOk, "", respond(&command))
        })
    }

    /// As [`spawn_kicad_holding_board`], for the two answers that are not
    /// "the board you asked about": some other project, and nothing at all.
    pub fn spawn_kicad_holding_boards(
        boards: &[&std::path::Path],
        respond: impl Fn(&prost_types::Any) -> Option<prost_types::Any> + Send + 'static,
    ) -> MockIpcServer {
        spawn_kicad_reporting_documents(
            boards
                .iter()
                .map(|board| board_document(&board.to_string_lossy()))
                .collect(),
            respond,
        )
    }

    /// KiCad's answer to a `GetBoundingBox` request: one box for each KIID the
    /// request names, in its order, and nothing else. An empty request gets an
    /// empty answer, which is what KiCad 10.0.5 does on every board and why an
    /// empty request can never measure one (#688). `box_of` gives each KIID's
    /// box as `(x, y, width, height)` in millimetres.
    pub fn kicad_bounding_boxes(
        command: &prost_types::Any,
        box_of: impl Fn(&str) -> (f64, f64, f64, f64),
    ) -> prost_types::Any {
        use prost::Message;
        let request = kiapi::common::commands::GetBoundingBox::decode(command.value.as_slice())
            .expect("GetBoundingBox request");
        let boxes = request
            .items
            .iter()
            .map(|id| {
                let (x, y, w, h) = box_of(&id.value);
                kiapi::common::types::Box2 {
                    position: Some(konnect_ipc::builders::vec2(x, y).unwrap()),
                    size: Some(konnect_ipc::builders::vec2(w, h).unwrap()),
                }
            })
            .collect();
        konnect_ipc::builders::pack_any(
            &kiapi::common::commands::GetBoundingBoxResponse {
                items: request.items,
                boxes,
            },
            "kiapi.common.commands.GetBoundingBoxResponse",
        )
    }

    /// One item as `GetItems` lists it: a message of the type KiCad answers `kind` with, carrying
    /// only its KIID.
    pub fn listed_item(
        kind: kiapi::common::types::KiCadObjectType,
        kiid: &str,
    ) -> prost_types::Any {
        let id = Some(kiapi::common::types::Kiid {
            value: kiid.to_string(),
        });
        use kiapi::board::types as board;
        match kind {
            kiapi::common::types::KiCadObjectType::KotPcbFootprint => {
                konnect_ipc::builders::pack_any(
                    &board::FootprintInstance {
                        id,
                        ..Default::default()
                    },
                    "kiapi.board.types.FootprintInstance",
                )
            }
            kiapi::common::types::KiCadObjectType::KotPcbShape => konnect_ipc::builders::pack_any(
                &board::BoardGraphicShape {
                    id,
                    ..Default::default()
                },
                "kiapi.board.types.BoardGraphicShape",
            ),
            kiapi::common::types::KiCadObjectType::KotPcbTrace => konnect_ipc::builders::pack_any(
                &board::Track {
                    id,
                    ..Default::default()
                },
                "kiapi.board.types.Track",
            ),
            other => panic!("the double lists no {other:?}"),
        }
    }

    /// One open PCB document in the form KiCad sends: a `board_filename` and,
    /// when the name is relative, the project directory that places it.
    pub fn board_document(filename: &str) -> kiapi::common::types::DocumentSpecifier {
        kiapi::common::types::DocumentSpecifier {
            r#type: kiapi::common::types::DocumentType::DoctypePcb as i32,
            project: None,
            identifier: Some(
                kiapi::common::types::document_specifier::Identifier::BoardFilename(
                    filename.to_string(),
                ),
            ),
        }
    }

    /// As [`spawn_kicad_holding_boards`], but the caller supplies the open
    /// documents verbatim — including the shapes Konnect cannot place on
    /// disk, which is the whole subject of the ambiguity gate.
    pub fn spawn_kicad_reporting_documents(
        documents: Vec<kiapi::common::types::DocumentSpecifier>,
        respond: impl Fn(&prost_types::Any) -> Option<prost_types::Any> + Send + 'static,
    ) -> MockIpcServer {
        MockIpcServer::spawn("board-documents", move |request| {
            let command = request.message.expect("a command");
            let body = if command.type_url.ends_with("GetOpenDocuments") {
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetOpenDocumentsResponse {
                        documents: documents.clone(),
                    },
                    "kiapi.common.commands.GetOpenDocumentsResponse",
                ))
            } else {
                respond(&command)
            };
            kiapi::common::ApiResponse {
                status: Some(kiapi::common::ApiResponseStatus {
                    status: kiapi::common::ApiStatusCode::AsOk as i32,
                    error_message: String::new(),
                }),
                header: None,
                message: body,
            }
        })
    }
}

/// The gate between "KiCad answered" and "the saved file is authoritative".
///
/// `BoardNotOpen` is what unlocks a direct file write, so it may only be
/// reached from an open-document list that was read in full. Every shape that
/// cannot be placed on disk — no identifier, an empty or bare filename, a
/// duplicate — has to stop there instead, because a record Konnect skipped is
/// not evidence that the board is closed (#426).
#[cfg(test)]
mod open_document_ambiguity_tests {
    use super::board_mock::{board_document, ctx_talking_to, spawn_kicad_reporting_documents};
    use super::*;
    use konnect_ipc::gen::kiapi;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn kind_of(result: &CallToolResult) -> Option<String> {
        crate::mcp::error::extract_error_kind(result)
    }

    /// A document KiCad reports that Konnect cannot place on disk: a bare
    /// filename with no project directory. KiCad's own contract pairs a bare
    /// `board_filename` with `ProjectSpecifier.path`; without one there is no
    /// directory, and the record names no file.
    fn unplaceable_document() -> kiapi::common::types::DocumentSpecifier {
        board_document("mystery.kicad_pcb")
    }

    fn document_without_identifier() -> kiapi::common::types::DocumentSpecifier {
        kiapi::common::types::DocumentSpecifier {
            r#type: kiapi::common::types::DocumentType::DoctypePcb as i32,
            project: None,
            identifier: None,
        }
    }

    /// Run a write against a KiCad reporting `documents`, and report both the
    /// outcome and whether the write closure was ever entered.
    async fn write_against(
        board: &std::path::Path,
        documents: Vec<kiapi::common::types::DocumentSpecifier>,
    ) -> (BoardWrite<()>, bool) {
        let server = spawn_kicad_reporting_documents(documents, |_| None);
        let ctx = ctx_talking_to(server.address().to_string());
        let entered = Arc::new(AtomicBool::new(false));
        let flag = entered.clone();
        let outcome = attempt_ipc_write(&ctx, board, "test write", move |_| {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        (outcome, entered.load(Ordering::SeqCst))
    }

    /// The defect: the unresolvable record was skipped, the requested board
    /// was then "not open", and a file write proceeded on evidence nobody had
    /// read.
    #[tokio::test]
    async fn an_unplaceable_open_document_refuses_and_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();

        let (outcome, entered) = write_against(&board, vec![unplaceable_document()]).await;

        let BoardWrite::Refused(result) = outcome else {
            panic!("an unidentifiable open document must not authorize a file write")
        };
        assert_eq!(kind_of(&result).as_deref(), Some("ambiguous_open_board"));
        assert!(!entered, "the IPC write closure must not run");
        assert_eq!(std::fs::read(&board).unwrap(), before, "board bytes");
    }

    #[tokio::test]
    async fn a_document_with_no_identifier_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());

        let (outcome, entered) = write_against(&board, vec![document_without_identifier()]).await;

        let BoardWrite::Refused(result) = outcome else {
            panic!("a document with no identifier must not authorize a file write")
        };
        assert_eq!(kind_of(&result).as_deref(), Some("ambiguous_open_board"));
        assert!(!entered);
    }

    #[tokio::test]
    async fn an_empty_board_filename_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());

        let (outcome, _) = write_against(&board, vec![board_document("")]).await;

        let BoardWrite::Refused(result) = outcome else {
            panic!("an empty board filename must not authorize a file write")
        };
        assert_eq!(kind_of(&result).as_deref(), Some("ambiguous_open_board"));
    }

    /// One unreadable record poisons the verdict even beside a readable one.
    /// "Board A is open" says nothing about board B, so a list containing a
    /// record that might be B cannot prove B closed.
    #[tokio::test]
    async fn one_unplaceable_document_beside_a_readable_one_still_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let elsewhere = dir.path().join("other.kicad_pcb");

        let (outcome, entered) = write_against(
            &board,
            vec![
                board_document(&elsewhere.to_string_lossy()),
                unplaceable_document(),
            ],
        )
        .await;

        assert!(matches!(outcome, BoardWrite::Refused(_)));
        assert!(!entered);
    }

    /// KiCad opening one board twice is not a list Konnect models, so it is
    /// not one absence can be read from either.
    #[tokio::test]
    async fn a_duplicated_open_document_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let elsewhere = dir.path().join("other.kicad_pcb");
        let twice = board_document(&elsewhere.to_string_lossy());

        let (outcome, entered) = write_against(&board, vec![twice.clone(), twice]).await;

        let BoardWrite::Refused(result) = outcome else {
            panic!("a duplicated open document must not authorize a file write")
        };
        assert_eq!(kind_of(&result).as_deref(), Some("ambiguous_open_board"));
        assert!(!entered);
    }

    /// And the requested board itself reported twice: there is no single
    /// document an edit would reach, so neither path may run.
    #[tokio::test]
    async fn the_requested_board_reported_twice_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let twice = board_document(&board.to_string_lossy());

        let (outcome, entered) = write_against(&board, vec![twice.clone(), twice]).await;

        let BoardWrite::Refused(result) = outcome else {
            panic!("the requested board open twice must not be resolved by order")
        };
        assert_eq!(kind_of(&result).as_deref(), Some("ambiguous_target"));
        assert!(!entered, "no single document to address");
    }

    /// A positive identification is the safe direction — the operation goes to
    /// KiCad, not to the file — so it is not withheld because some *other*
    /// open document is unreadable.
    #[tokio::test]
    async fn a_positive_match_is_not_blocked_by_another_unreadable_document() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());

        let (outcome, entered) = write_against(
            &board,
            vec![
                unplaceable_document(),
                board_document(&board.to_string_lossy()),
            ],
        )
        .await;

        assert!(
            matches!(outcome, BoardWrite::Ipc(())),
            "KiCad holds this board; the edit belongs there"
        );
        assert!(entered);
    }

    /// The empty list is its own answer and always was: KiCad is running with
    /// nothing open, which is what a freshly launched editor looks like.
    #[tokio::test]
    async fn an_empty_open_document_list_edits_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());

        let (outcome, entered) = write_against(&board, vec![]).await;

        assert!(matches!(outcome, BoardWrite::File(NoLiveBoard::NotOpen(_))));
        assert!(!entered, "there was no board to address over IPC");
    }

    /// The file-only guard reaches the same verdict from the same evidence.
    #[tokio::test]
    async fn the_file_only_guard_refuses_an_unplaceable_open_document() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let server = spawn_kicad_reporting_documents(vec![unplaceable_document()], |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let result = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
            .await
            .unwrap()
            .expect("an unidentifiable open document must refuse the edit");

        assert_eq!(kind_of(&result).as_deref(), Some("ambiguous_open_board"));
        assert_eq!(std::fs::read(&board).unwrap(), before);
    }

    /// Ambiguity is not a rejection either. KiCad declined nothing — it was
    /// never asked — and reporting a refusal it did not make is the same
    /// misreading in the other direction.
    #[tokio::test]
    async fn ambiguity_is_reported_as_itself_not_as_a_kicad_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());

        let (outcome, _) = write_against(&board, vec![unplaceable_document()]).await;

        let BoardWrite::Refused(result) = outcome else {
            panic!("expected a refusal")
        };
        let text = super::mounting_hole_tests::result_text(&result);
        assert!(!text.contains("rejected"), "{text}");
        assert!(text.contains("cannot be compared safely"), "{text}");
    }

    /// A board this session watched KiCad hold stays protected: an unreadable
    /// list cannot release it any more than a proven-closed one can.
    #[tokio::test]
    async fn a_previously_live_board_stays_refused_under_ambiguity() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let server = spawn_kicad_reporting_documents(vec![unplaceable_document()], |_| None);
        let ctx = ctx_talking_to(server.address().to_string());
        ctx.board_session.observe_live(&board);

        let outcome = attempt_ipc_write(&ctx, &board, "test write", |_| Ok(()))
            .await
            .unwrap();

        assert!(matches!(outcome, BoardWrite::Refused(_)));
    }
}

#[cfg(test)]
mod board_session_safety_tests {
    use super::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
    use super::*;
    use crate::test_support::MockIpcServer;
    use konnect_ipc::gen::kiapi;

    fn spawn_one_document_response(board: &std::path::Path) -> MockIpcServer {
        let board = board.display().to_string();
        MockIpcServer::spawn("one-document", move |request| {
            assert!(request
                .message
                .as_ref()
                .is_some_and(|message| message.type_url.ends_with("GetOpenDocuments")));
            let document = kiapi::common::types::DocumentSpecifier {
                r#type: kiapi::common::types::DocumentType::DoctypePcb as i32,
                project: None,
                identifier: Some(
                    kiapi::common::types::document_specifier::Identifier::BoardFilename(
                        board.clone(),
                    ),
                ),
            };
            kiapi::common::ApiResponse {
                status: Some(kiapi::common::ApiResponseStatus {
                    status: kiapi::common::ApiStatusCode::AsOk as i32,
                    error_message: String::new(),
                }),
                header: None,
                message: Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetOpenDocumentsResponse {
                        documents: vec![document],
                    },
                    "kiapi.common.commands.GetOpenDocumentsResponse",
                )),
            }
        })
    }

    #[tokio::test]
    async fn live_then_dead_blocks_a_file_fallback_and_preserves_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let server = spawn_one_document_response(&board);
        let ctx = ctx_talking_to(server.address().to_string());

        let observation = with_board_ipc_classified(&ctx, &board, |_, _| Ok(()))
            .await
            .unwrap();
        assert!(observation.is_ok());
        drop(server);

        let result = super::handle_add_mounting_hole(
            &json!({
                "board": board.to_string_lossy(),
                "x": 5.0,
                "y": 6.0,
                "reference": "H1"
            }),
            &ctx,
        )
        .await
        .unwrap();

        assert!(result.is_error);
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("unsafe_file_fallback")
        );
        let text = super::mounting_hole_tests::result_text(&result);
        assert!(text.contains("Konnect previously reached KiCad"), "{text}");
        assert!(text.contains("did not modify"), "{text}");
        assert_eq!(std::fs::read(&board).unwrap(), before);
    }

    #[tokio::test]
    async fn an_offline_board_never_observed_live_still_allows_file_mode() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let ctx = ctx_talking_to(String::new());

        let outcome = attempt_ipc_write(&ctx, &board, "test write", |_| Ok(()))
            .await
            .unwrap();

        assert!(matches!(outcome, BoardWrite::File(_)));
    }

    #[tokio::test]
    async fn file_only_guard_refuses_the_exact_open_board() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let server = spawn_kicad_holding_board(&board, |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let result = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
            .await
            .unwrap()
            .expect("the exact open board must refuse file mutation");

        assert!(result.is_error);
        let text = super::mounting_hole_tests::result_text(&result);
        assert!(text.contains("test edit"), "{text}");
        assert!(text.contains("currently holds this board open"), "{text}");
        assert_eq!(std::fs::read(&board).unwrap(), before);
    }

    #[tokio::test]
    async fn file_only_guard_allows_a_different_open_board() {
        let dir = tempfile::tempdir().unwrap();
        let requested = super::mounting_hole_tests::blank_board(dir.path());
        let other = dir.path().join("other.kicad_pcb");
        std::fs::write(&other, "").unwrap();
        let server = spawn_kicad_holding_board(&other, |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let result = refuse_if_board_open_in_kicad(&ctx, &requested, "test edit")
            .await
            .unwrap();

        assert!(
            result.is_none(),
            "an unrelated open board must not block the file"
        );
    }

    #[tokio::test]
    async fn file_only_guard_allows_an_unseen_board_when_ipc_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let ctx = ctx_talking_to(String::new());

        let result = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
            .await
            .unwrap();

        assert!(result.is_none());
    }

    #[tokio::test]
    async fn file_only_guard_matches_an_equivalent_board_path() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let equivalent = board
            .parent()
            .unwrap()
            .join(".")
            .join(board.file_name().unwrap());
        let server = spawn_kicad_holding_board(&board, |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let result = refuse_if_board_open_in_kicad(&ctx, &equivalent, "test edit")
            .await
            .unwrap();

        assert!(
            result.is_some(),
            "equivalent path spelling must identify the open board"
        );
    }

    #[tokio::test]
    async fn an_observed_board_does_not_taint_a_different_offline_board() {
        let dir = tempfile::tempdir().unwrap();
        let board_a = dir.path().join("a.kicad_pcb");
        let board_b = dir.path().join("b.kicad_pcb");
        std::fs::write(&board_a, "").unwrap();
        std::fs::write(&board_b, "").unwrap();
        let ctx = ctx_talking_to(String::new());
        ctx.board_session.observe_live(&board_a);

        let outcome = attempt_ipc_write(&ctx, &board_b, "test write", |_| Ok(()))
            .await
            .unwrap();

        assert!(matches!(outcome, BoardWrite::File(_)));
    }

    fn error_reason(result: &CallToolResult) -> String {
        let text = match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => text,
            other => panic!("expected text result, got {other:?}"),
        };
        let body: serde_json::Value = serde_json::from_str(text).unwrap();
        body["error"]["reason"]
            .as_str()
            .expect("structured refusal reason")
            .to_string()
    }

    #[tokio::test]
    async fn any_exact_board_lock_refuses_both_offline_fallback_gates_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let lock = konnect_sexp::writer::kicad_editor_lock_path(&board).unwrap();
        let ctx = ctx_talking_to(String::new());

        for body in [
            r#"{"username":"test","hostname":"host"}"#,
            r#"{"username":"former","hostname":"retired"}"#,
            "not parseable lock data",
        ] {
            std::fs::write(&lock, body).unwrap();
            let outcome = attempt_ipc_write(&ctx, &board, "test write", |_| Ok(()))
                .await
                .unwrap();
            let BoardWrite::Refused(result) = outcome else {
                panic!("an exact sibling lock must refuse file mode")
            };
            assert_eq!(
                crate::mcp::error::extract_error_kind(&result).as_deref(),
                Some("unsafe_file_fallback")
            );
            assert_eq!(error_reason(&result), "kicad_lock_present");
            assert_eq!(std::fs::read(&board).unwrap(), before);
        }

        let guarded = refuse_if_board_open_in_kicad(&ctx, &board, "file-only test write")
            .await
            .unwrap()
            .expect("the file-only gate must honor the same exact lock");
        assert_eq!(
            crate::mcp::error::extract_error_kind(&guarded).as_deref(),
            Some("unsafe_file_fallback")
        );
        assert_eq!(error_reason(&guarded), "kicad_lock_present");
        assert_eq!(std::fs::read(&board).unwrap(), before);
    }

    #[tokio::test]
    async fn a_lock_for_another_board_does_not_taint_the_requested_board() {
        let dir = tempfile::tempdir().unwrap();
        let requested = super::mounting_hole_tests::blank_board(dir.path());
        let other = dir.path().join("other.kicad_pcb");
        std::fs::write(&other, "(kicad_pcb)\n").unwrap();
        let other_lock = konnect_sexp::writer::kicad_editor_lock_path(&other).unwrap();
        std::fs::write(other_lock, "locked").unwrap();
        let ctx = ctx_talking_to(String::new());

        let outcome = attempt_ipc_write(&ctx, &requested, "test write", |_| Ok(()))
            .await
            .unwrap();

        assert!(matches!(outcome, BoardWrite::File(_)));
        assert!(
            refuse_if_board_open_in_kicad(&ctx, &requested, "file-only test write")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_uninspectable_exact_board_lock_fails_closed_with_distinct_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let observed = live_board::editor_lock_with(&board, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "mock access denied",
            ))
        });
        let result =
            board_lock_refusal_from(&board, observed).expect("inspection failure must refuse");

        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("unsafe_file_fallback")
        );
        assert_eq!(error_reason(&result), "kicad_lock_unreadable");
        assert_eq!(std::fs::read(&board).unwrap(), before);
    }

    /// Both refusals are correct, but `reason` is machine-readable and the
    /// lock is the more specific evidence, so folding the observed-live and
    /// transport-loss arms together must not change which one a client sees.
    #[tokio::test]
    async fn an_exact_board_lock_still_outranks_the_previously_live_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let lock = konnect_sexp::writer::kicad_editor_lock_path(&board).expect("a lock path");
        std::fs::write(&lock, "someone@somewhere").unwrap();
        let ctx = ctx_talking_to(String::new());
        ctx.board_session.observe_live(&board);

        let write = attempt_ipc_write(&ctx, &board, "test write", |_| Ok(()))
            .await
            .unwrap();
        let BoardWrite::Refused(refusal) = write else {
            panic!("a locked, previously live board must refuse the file")
        };
        assert_eq!(error_reason(&refusal), "kicad_lock_present");

        let guard = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
            .await
            .unwrap()
            .expect("the file-only guard refuses too");
        assert_eq!(error_reason(&guard), "kicad_lock_present");
    }

    /// KiCad answering that it no longer holds the board is not a transport
    /// loss, so a stale lock beside it is not the evidence — the observation
    /// is.
    #[tokio::test]
    async fn a_board_kicad_reports_closed_names_the_observation_not_a_lock() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let elsewhere = dir.path().join("other.kicad_pcb");
        std::fs::write(&elsewhere, "").unwrap();
        let lock = konnect_sexp::writer::kicad_editor_lock_path(&board).expect("a lock path");
        std::fs::write(&lock, "someone@somewhere").unwrap();
        let server = spawn_kicad_holding_board(&elsewhere, |_| None);
        let ctx = ctx_talking_to(server.address().to_string());
        ctx.board_session.observe_live(&board);

        let write = attempt_ipc_write(&ctx, &board, "test write", |_| Ok(()))
            .await
            .unwrap();
        let BoardWrite::Refused(refusal) = write else {
            panic!("a previously live board KiCad no longer holds must refuse")
        };
        assert_eq!(error_reason(&refusal), "board_previously_observed_live");
    }

    /// A KiCad that answers every command with `status` and so never names a
    /// board: the project manager alone (`AS_UNHANDLED`), or a build without
    /// the open-document command (`AS_UNIMPLEMENTED`).
    fn spawn_kicad_serving_no_board(status: kiapi::common::ApiStatusCode) -> MockIpcServer {
        MockIpcServer::spawn("serving-no-board", move |request| {
            assert!(request.message.is_some(), "a command");
            kiapi::common::ApiResponse {
                status: Some(kiapi::common::ApiResponseStatus {
                    status: status as i32,
                    error_message: format!("the double answers {}", status.as_str_name()),
                }),
                header: None,
                message: None,
            }
        })
    }

    /// The two answers `live_board::observe` reports as `Unserved`.
    const SERVING_NO_BOARD: [kiapi::common::ApiStatusCode; 2] = [
        kiapi::common::ApiStatusCode::AsUnhandled,
        kiapi::common::ApiStatusCode::AsUnimplemented,
    ];

    /// Pins today's mapping, not a decision. A mutating tool whose KiCad
    /// serves no board refuses and leaves the file alone, exactly as it did
    /// before #656 gave those answers a name. Whether an editor proven absent
    /// should permit the file edit is #577's question; this test exists so
    /// that answer shows up as a changed test rather than a silent one.
    #[tokio::test]
    async fn a_mutating_tool_refuses_when_kicad_serves_no_board() {
        for status in SERVING_NO_BOARD {
            let dir = tempfile::tempdir().unwrap();
            let board = super::mounting_hole_tests::blank_board(dir.path());
            let before = std::fs::read(&board).unwrap();
            let server = spawn_kicad_serving_no_board(status);
            let ctx = ctx_talking_to(server.address().to_string());

            let result = super::handle_add_mounting_hole(
                &json!({
                    "board": board.to_string_lossy(),
                    "x": 5.0,
                    "y": 6.0,
                    "reference": "H1"
                }),
                &ctx,
            )
            .await
            .unwrap();

            let text = super::mounting_hole_tests::result_text(&result);
            assert!(result.is_error, "{status:?} was written: {text}");
            assert!(
                text.contains("The board file was not modified"),
                "{status:?}: {text}"
            );
            assert_eq!(std::fs::read(&board).unwrap(), before, "{status:?}");
        }
    }

    /// The other gate's half of the same preserved mapping. The file-only
    /// guard, for tools with no IPC path, lets the edit through when KiCad
    /// serves no board, as it let any rejection through before #656. The two
    /// gates disagree about this state and that disagreement is #577's to
    /// settle; pinned here so it cannot move by accident.
    #[tokio::test]
    async fn the_file_only_guard_still_lets_an_unserved_endpoint_through() {
        for status in SERVING_NO_BOARD {
            let dir = tempfile::tempdir().unwrap();
            let board = super::mounting_hole_tests::blank_board(dir.path());
            let server = spawn_kicad_serving_no_board(status);
            let ctx = ctx_talking_to(server.address().to_string());

            let guarded = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
                .await
                .unwrap();

            assert!(
                guarded.is_none(),
                "{status:?} refused: {:?}",
                guarded.map(|result| super::mounting_hole_tests::result_text(&result))
            );
        }
    }

    #[tokio::test]
    async fn a_file_only_guard_blocks_a_previously_live_board_after_transport_loss() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let ctx = ctx_talking_to(String::new());
        ctx.board_session.observe_live(&board);

        let result = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
            .await
            .unwrap()
            .expect("the edit must be refused");

        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("unsafe_file_fallback")
        );
    }

    #[tokio::test]
    async fn an_operation_rejected_after_identification_still_protects_the_next_call() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let server = spawn_one_document_response(&board);
        let ctx = ctx_talking_to(server.address().to_string());

        let rejected = with_board_ipc_classified(&ctx, &board, |_, _| -> anyhow::Result<()> {
            anyhow::bail!("mock mutation rejected after board identification")
        })
        .await
        .unwrap();
        assert!(matches!(
            rejected,
            Err(konnect_ipc::IpcFailure::Rejected(_))
        ));
        drop(server);

        let next = attempt_ipc_write(&ctx, &board, "next write", |_| Ok(()))
            .await
            .unwrap();
        let BoardWrite::Refused(result) = next else {
            panic!("the next file fallback must be refused")
        };
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("unsafe_file_fallback")
        );
    }

    #[tokio::test]
    async fn uncertain_write_reports_unknown_without_file_fallback_or_no_mutation_claim() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let server = spawn_one_document_response(&board);
        let ctx = ctx_talking_to(server.address().to_string());
        let answer = attempt_ipc_write::<(), _>(&ctx, &board, "sync apply", |_| {
            Err(anyhow::Error::new(konnect_ipc::client::IpcOutcomeUnknown {
                command: "CreateItems".into(),
                reason: "receive timed out".into(),
            }))
        })
        .await
        .unwrap();
        let BoardWrite::Refused(result) = answer else {
            panic!("unknown must not permit file write")
        };
        assert!(result.is_error);
        let text = super::mounting_hole_tests::result_text(&result);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["error"]["kind"], "ipc_outcome_unknown");
        assert_eq!(value["error"]["board_state"], "unknown");
        assert_eq!(value["error"]["retry_safe"], false);
        assert!(!text.contains("was not modified"));
        assert!(!text.contains("rejected"));
        assert_eq!(std::fs::read(&board).unwrap(), before);
        assert!(ctx.board_session.was_observed_live(&board));
    }

    #[tokio::test]
    async fn rejection_before_board_identification_does_not_create_an_observation() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let server = super::mounting_hole_tests::spawn_rejecting_kicad();
        let ctx = ctx_talking_to(server.address().to_string());

        let result = with_board_ipc_classified(&ctx, &board, |_, _| Ok(()))
            .await
            .unwrap();

        assert!(matches!(result, Err(konnect_ipc::IpcFailure::Rejected(_))));
        assert!(!ctx.board_session.was_observed_live(&board));
    }

    #[tokio::test]
    async fn recovered_write_preserves_abort_evidence_and_never_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let before = std::fs::read(&board).unwrap();
        let server = spawn_one_document_response(&board);
        let ctx = ctx_talking_to(server.address().to_string());
        let answer = attempt_ipc_write::<(), _>(&ctx, &board, "sync apply", |_| {
            Err(anyhow::Error::new(konnect_ipc::client::IpcBatchRecovered {
                commit_id: "observed-id".into(),
            }))
        })
        .await
        .unwrap();
        let BoardWrite::Refused(result) = answer else {
            panic!("recovery must not become success or file permission")
        };
        assert!(result.is_error);
        let value: serde_json::Value =
            serde_json::from_str(&super::mounting_hole_tests::result_text(&result)).unwrap();
        assert_eq!(value["error"]["kind"], "ipc_batch_recovered");
        assert_eq!(value["error"]["board_state"], "unchanged");
        assert_eq!(value["error"]["drop_confirmed"], true);
        assert_eq!(value["error"]["retry_safe"], false);
        assert_eq!(std::fs::read(&board).unwrap(), before);
        assert!(ctx.board_session.was_observed_live(&board));
    }

    /// KiCad up on another project is the ordinary state of a machine where
    /// one board is being edited by hand and another by Konnect. It used to
    /// classify as a rejection, so every `attempt_ipc_write` caller refused
    /// and wrote nothing, quoting a KiCad that had said no such thing.
    #[tokio::test]
    async fn a_kicad_holding_another_project_edits_this_board_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let elsewhere = dir.path().join("other.kicad_pcb");
        let server =
            super::board_mock::spawn_kicad_holding_boards(&[elsewhere.as_path()], |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_add_mounting_hole(
            &json!({
                "board": board.to_str().unwrap(),
                "x": 5.0, "y": 6.0, "drill_diameter": 3.2, "reference": "H1"
            }),
            &ctx,
        )
        .await
        .unwrap();

        assert!(!result.is_error, "handler errored: {:?}", result.content);
        let body: serde_json::Value =
            serde_json::from_str(&super::mounting_hole_tests::result_text(&result)).unwrap();
        assert_eq!(body["source"], json!("file"));
        assert_eq!(body["fallback_reason"]["kind"], json!("board_not_open"));
        assert!(body["fallback_reason"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("other.kicad_pcb")));
        assert!(std::fs::read_to_string(&board).unwrap().contains("H1"));
        assert!(
            body["warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("is not open in KiCad")),
            "the warning must cover the path taken, not only an unreachable transport: {}",
            body["warning"]
        );
        assert!(
            !ctx.board_session.was_observed_live(&board),
            "KiCad never had this board, so it must not count as observed live"
        );
    }

    /// The other half: KiCad running with nothing open, which is what a user
    /// who has just launched it has.
    #[tokio::test]
    async fn a_kicad_with_no_board_open_edits_the_board_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let server = super::board_mock::spawn_kicad_holding_boards(&[], |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let write = attempt_ipc_write(&ctx, &board, "test edit", |_| Ok(()))
            .await
            .unwrap();

        assert!(
            matches!(write, BoardWrite::File(_)),
            "an empty document list is not a refusal"
        );
    }

    /// The board this session watched KiCad hold, which KiCad no longer has:
    /// a crash and restart, or a close mid-operation. The transport being
    /// reachable again says nothing about the work that board carried, so
    /// this stays the #240 refusal rather than joining the file path.
    #[tokio::test]
    async fn a_board_closed_since_konnect_saw_it_live_still_refuses_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let elsewhere = dir.path().join("other.kicad_pcb");
        let server =
            super::board_mock::spawn_kicad_holding_boards(&[elsewhere.as_path()], |_| None);
        let ctx = ctx_talking_to(server.address().to_string());
        ctx.board_session.observe_live(&board);

        let write = attempt_ipc_write(&ctx, &board, "next write", |_| Ok(()))
            .await
            .unwrap();

        let BoardWrite::Refused(result) = write else {
            panic!("a board KiCad has since closed must not take the file path")
        };
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("unsafe_file_fallback")
        );
        assert!(
            super::mounting_hole_tests::result_text(&result).contains("no longer has it open"),
            "the refusal must name what actually changed"
        );
    }

    /// The same distinction for the no-IPC-path gate beside it, whose doc
    /// comment has always claimed it — until now nothing held it to it (#241).
    #[tokio::test]
    async fn a_file_only_edit_proceeds_while_kicad_holds_another_project() {
        let dir = tempfile::tempdir().unwrap();
        let board = super::mounting_hole_tests::blank_board(dir.path());
        let elsewhere = dir.path().join("other.kicad_pcb");
        let server =
            super::board_mock::spawn_kicad_holding_boards(&[elsewhere.as_path()], |_| None);
        let ctx = ctx_talking_to(server.address().to_string());

        let refusal = refuse_if_board_open_in_kicad(&ctx, &board, "test edit")
            .await
            .unwrap();

        assert!(
            refusal.is_none(),
            "a KiCad holding a different board does not interfere with this file"
        );
    }
}

#[cfg(test)]
mod svg_logo_tests {
    use super::board_mock::ctx_talking_to;
    use super::*;

    fn test_ctx() -> ToolContext {
        ctx_talking_to(String::new())
    }

    fn blank_board() -> &'static str {
        "(kicad_pcb\n  (version 20250610)\n  (generator \"konnect\")\n  (paper \"A4\")\n  (net 0 \"\")\n)\n"
    }

    fn rect_svg() -> &'static str {
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <path d="M0 0 L100 0 L100 100 L0 100 Z" fill="black"/>
        </svg>"##
    }

    #[test]
    fn coordinate_review_zone_dimensions_use_mm_formatter_with_and_without_name() {
        let board = parse_sexp("(kicad_pcb (version 20250610) (net 1 \"GND\"))").unwrap();
        let net = konnect_sexp::net::net_ref_for_write(&board, "GND").unwrap();
        for name in ["", "pour"] {
            let source = format_zone_polygon(
                &net,
                "F.Cu",
                0.1 + 0.2,
                0.1 + 0.2,
                &[(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)],
                name,
                0,
                PadConnection::Thermal,
            );
            assert!(source.contains("(clearance 0.3)"), "{source}");
            assert!(source.contains("(min_thickness 0.3)"), "{source}");
        }
    }

    #[test]
    fn format_gr_poly_contains_layer_fill_and_points() {
        let sexp = format_gr_poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)], "F.SilkS");
        assert!(sexp.contains("(gr_poly"));
        assert!(sexp.contains("(fill solid)"));
        assert!(sexp.contains("(layer \"F.SilkS\")"));
        assert!(sexp.contains("(xy 1 0)") || sexp.contains("(xy 1.0 0)"));
    }

    #[tokio::test]
    async fn import_svg_logo_file_fallback_places_polygon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board_path = dir.path().join("board.kicad_pcb");
        let svg_path = dir.path().join("logo.svg");
        std::fs::write(&board_path, blank_board()).unwrap();
        std::fs::write(&svg_path, rect_svg()).unwrap();

        let ctx = test_ctx();
        let args = json!({
            "board": board_path.to_str().unwrap(),
            "svg": svg_path.to_str().unwrap(),
            "width_mm": 10.0
        });

        let result = handle_import_svg_logo(&args, &ctx)
            .await
            .expect("handler should succeed");
        assert!(!result.is_error);

        let body = match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => text.clone(),
            _ => panic!("expected text content"),
        };
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["polygon_count"], json!(1));
        assert_eq!(parsed["source"], json!("file"));
        assert_eq!(parsed["layer"], json!("F.SilkS"));

        let updated = std::fs::read_to_string(&board_path).unwrap();
        assert!(updated.contains("(gr_poly"));
    }

    #[tokio::test]
    async fn import_svg_logo_rejects_svg_with_no_fillable_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board_path = dir.path().join("board.kicad_pcb");
        let svg_path = dir.path().join("empty.svg");
        std::fs::write(&board_path, blank_board()).unwrap();
        std::fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"##,
        )
        .unwrap();

        let ctx = test_ctx();
        let args = json!({
            "board": board_path.to_str().unwrap(),
            "svg": svg_path.to_str().unwrap(),
            "width_mm": 10.0
        });

        let result = handle_import_svg_logo(&args, &ctx).await.unwrap();
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn import_svg_logo_missing_width_mm_returns_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board_path = dir.path().join("board.kicad_pcb");
        let svg_path = dir.path().join("logo.svg");
        std::fs::write(&board_path, blank_board()).unwrap();
        std::fs::write(&svg_path, rect_svg()).unwrap();

        let ctx = test_ctx();
        let args = json!({
            "board": board_path.to_str().unwrap(),
            "svg": svg_path.to_str().unwrap()
        });

        let result = handle_import_svg_logo(&args, &ctx).await.unwrap();
        assert!(result.is_error);
    }
}

/// `add_board_outline` and `set_board_size` only ever appended, so an outline
/// was write-once: a second call left two overlapping rectangles and a DRC
/// failure, and shrinking a board meant deleting the old edges by hand in
/// KiCad. `delete_graphics` is the missing delete verb.
#[cfg(test)]
mod delete_graphics_tests {
    use super::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
    use super::*;
    use konnect_ipc::gen::kiapi;
    use prost::Message;
    use std::sync::{Arc, Mutex};

    /// Tab-indented like KiCad 10's own writer, with a graphic *inside* a
    /// footprint that no filter may ever reach.
    const BOARD: &str = "(kicad_pcb\n\
        \t(version 20260206)\n\
        \t(paper \"A4\")\n\
        \t(gr_line\n\t\t(start 0 0)\n\t\t(end 100 0)\n\t\t(layer \"Edge.Cuts\")\n\t\t(uuid \"edge-top\")\n\t)\n\
        \t(gr_line\n\t\t(start 100 0)\n\t\t(end 100 60)\n\t\t(layer \"Edge.Cuts\")\n\t\t(uuid \"edge-right\")\n\t)\n\
        \t(gr_text \"REV A\"\n\t\t(at 10 10 0)\n\t\t(layer \"F.SilkS\")\n\t\t(uuid \"silk-text\")\n\t)\n\
        \t(gr_circle\n\t\t(center 5 5)\n\t\t(end 7 5)\n\t\t(layer \"F.SilkS\")\n\t\t(uuid \"silk-dot\")\n\t)\n\
        \t(footprint \"R_0402\"\n\t\t(at 20 20)\n\
        \t\t(gr_line\n\t\t\t(start 0 0)\n\t\t\t(end 1 0)\n\t\t\t(layer \"Edge.Cuts\")\n\t\t\t(uuid \"inside-footprint\")\n\t\t)\n\
        \t\t(uuid \"fp1\")\n\t)\n\
        \t(zone (net 1) (layer \"F.Cu\") (uuid \"zone1\"))\n\
        )\n";

    async fn delete_graphics(
        ctx: &ToolContext,
        args: serde_json::Value,
    ) -> (serde_json::Value, bool) {
        let result = handle_delete_graphics(&args, ctx)
            .await
            .expect("handler should succeed");
        let body = match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => text.clone(),
            other => panic!("expected text content, got {other:?}"),
        };
        (serde_json::from_str(&body).unwrap(), result.is_error)
    }

    fn offline() -> ToolContext {
        ctx_talking_to(String::new())
    }

    fn board_file() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, BOARD).unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn pcb_fidelity3_anonymous_live_graphics_are_never_sent_to_delete_items() {
        let (_dir, board) = board_file();
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let server = spawn_kicad_with_shapes(&board, vec![("", "Edge.Cuts")], deleted.clone());
        let result = handle_delete_graphics(
            &json!({"board":board,"layer":"Edge.Cuts","dry_run":false}),
            &ctx_talking_to(server.address().to_string()),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text: body } = &result.content[0] else {
            panic!("expected text refusal");
        };
        assert!(body.contains("no identifier"), "{body}");
        assert!(deleted.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }

    #[tokio::test]
    async fn clearing_edge_cuts_leaves_the_rest_of_the_board() {
        let (_dir, board) = board_file();

        let (body, is_error) = delete_graphics(
            &offline(),
            json!({
                "board": board.to_str().unwrap(),
                "layer": "Edge.Cuts"
            }),
        )
        .await;

        assert!(!is_error, "{body}");
        assert_eq!(body["deleted"], json!(2));
        assert_eq!(body["source"], json!("file"));

        let updated = std::fs::read_to_string(&board).unwrap();
        assert!(!updated.contains("edge-top"));
        assert!(!updated.contains("edge-right"));
        // A footprint's own graphics are the footprint's, whatever layer they
        // claim — cutting one out would corrupt the part.
        assert!(updated.contains("inside-footprint"));
        assert!(updated.contains("silk-text"));
        assert!(updated.contains("zone1"));
        parse_sexp(&updated).expect("the board still parses");
    }

    /// The whole point of the tool: place an outline, clear it, place a
    /// smaller one, and end up with exactly one rectangle.
    #[tokio::test]
    async fn an_outline_can_be_replaced_by_clearing_it_first() {
        let (_dir, board) = board_file();
        let ctx = offline();
        let args = json!({ "board": board.to_str().unwrap() });

        delete_graphics(
            &ctx,
            json!({ "board": board.to_str().unwrap(), "layer": "Edge.Cuts" }),
        )
        .await;
        let mut outline = args.clone();
        outline["x1"] = json!(0.0);
        outline["y1"] = json!(0.0);
        outline["x2"] = json!(50.0);
        outline["y2"] = json!(30.0);
        handle_add_board_outline(&outline, &ctx).await.unwrap();

        let updated = std::fs::read_to_string(&board).unwrap();
        let edges = read_file_graphics(&updated)
            .into_iter()
            .filter(|g| g.layer == "Edge.Cuts")
            .count();
        assert_eq!(edges, 4, "one rectangle, not two overlapping ones");
    }

    #[tokio::test]
    async fn a_dry_run_reports_the_matches_and_changes_nothing() {
        let (_dir, board) = board_file();

        let (body, is_error) = delete_graphics(
            &offline(),
            json!({
                "board": board.to_str().unwrap(),
                "layer": "Edge.Cuts",
                "dry_run": true
            }),
        )
        .await;

        assert!(!is_error, "{body}");
        assert_eq!(body["count"], json!(2));
        assert_eq!(body["deleted"], json!(0));
        assert_eq!(body["graphics"][0]["uuid"], json!("edge-top"));
        assert_eq!(body["graphics"][0]["type"], json!("line"));
        assert_eq!(body["graphics"][0]["x"], json!(0.0));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }

    #[tokio::test]
    async fn a_uuid_filter_deletes_exactly_that_graphic() {
        let (_dir, board) = board_file();

        let (body, _) = delete_graphics(
            &offline(),
            json!({
                "board": board.to_str().unwrap(),
                "uuids": ["silk-text"]
            }),
        )
        .await;

        assert_eq!(body["deleted"], json!(1));
        let updated = std::fs::read_to_string(&board).unwrap();
        assert!(!updated.contains("silk-text"));
        assert!(updated.contains("silk-dot"));
    }

    #[tokio::test]
    async fn filters_combine() {
        let (_dir, board) = board_file();

        let (body, _) = delete_graphics(
            &offline(),
            json!({
                "board": board.to_str().unwrap(),
                "layer": "F.SilkS",
                "types": ["circle"]
            }),
        )
        .await;

        assert_eq!(body["deleted"], json!(1));
        assert_eq!(body["graphics"][0]["uuid"], json!("silk-dot"));
        assert!(std::fs::read_to_string(&board)
            .unwrap()
            .contains("silk-text"));
    }

    /// Omitting every filter would wipe the board's artwork, which no caller
    /// means by leaving the arguments out.
    #[tokio::test]
    async fn a_call_with_no_filter_is_refused() {
        let (_dir, board) = board_file();

        let (body, is_error) =
            delete_graphics(&offline(), json!({ "board": board.to_str().unwrap() })).await;

        assert!(is_error);
        assert_eq!(body["error"]["kind"], json!("invalid_argument"));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }

    #[tokio::test]
    async fn an_unknown_type_names_the_valid_ones() {
        let (_dir, board) = board_file();

        let (body, is_error) = delete_graphics(
            &offline(),
            json!({
                "board": board.to_str().unwrap(),
                "types": ["gr_line"]
            }),
        )
        .await;

        assert!(is_error);
        assert_eq!(body["error"]["kind"], json!("invalid_argument"));
        assert!(body["message"].as_str().unwrap().contains("line, rect"));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }

    /// A KiCad holding `board` with `shapes` (uuid, layer) on it, recording
    /// every UUID a DeleteItems request asks for.
    fn spawn_kicad_with_shapes(
        board: &std::path::Path,
        shapes: Vec<(&'static str, &'static str)>,
        deleted: Arc<Mutex<Vec<String>>>,
    ) -> crate::test_support::MockIpcServer {
        spawn_kicad_holding_board(board, move |command| {
            if command.type_url.ends_with("GetItems") {
                let items = shapes
                    .iter()
                    .map(|(uuid, layer)| {
                        let mut shape =
                            konnect_ipc::builders::board_segment(layer, 0.05, 0.0, 0.0, 10.0, 0.0)
                                .unwrap();
                        shape.id = Some(kiapi::common::types::Kiid {
                            value: uuid.to_string(),
                        });
                        konnect_ipc::builders::pack_any(
                            &shape,
                            "kiapi.board.types.BoardGraphicShape",
                        )
                    })
                    .collect();
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items,
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ))
            } else if command.type_url.ends_with("DeleteItems") {
                let delete =
                    kiapi::common::commands::DeleteItems::decode(command.value.as_slice()).unwrap();
                deleted
                    .lock()
                    .unwrap()
                    .extend(delete.item_ids.iter().map(|id| id.value.clone()));
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::DeleteItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        deleted_items: vec![],
                    },
                    "kiapi.common.commands.DeleteItemsResponse",
                ))
            } else {
                None
            }
        })
    }

    /// The live board wins over the file, the same way the writers in this
    /// toolset act on the board KiCad holds.
    #[tokio::test]
    async fn a_live_board_is_edited_over_ipc_and_the_file_is_left_alone() {
        let (_dir, board) = board_file();
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let server = spawn_kicad_with_shapes(
            &board,
            vec![("live-edge", "Edge.Cuts"), ("live-silk", "F.SilkS")],
            deleted.clone(),
        );
        let ctx = ctx_talking_to(server.address().to_string());

        let (body, is_error) = delete_graphics(
            &ctx,
            json!({ "board": board.to_str().unwrap(), "layer": "Edge.Cuts" }),
        )
        .await;

        assert!(!is_error, "{body}");
        assert_eq!(body["source"], json!("ipc"));
        assert_eq!(body["deleted"], json!(1));
        assert_eq!(*deleted.lock().unwrap(), vec!["live-edge".to_string()]);
        // The file is the last save; KiCad owns the board, so it stays as-is.
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }

    #[tokio::test]
    async fn a_filter_matching_nothing_deletes_nothing() {
        let (_dir, board) = board_file();

        let (body, is_error) = delete_graphics(
            &offline(),
            json!({
                "board": board.to_str().unwrap(),
                "layer": "B.SilkS"
            }),
        )
        .await;

        assert!(!is_error, "{body}");
        assert_eq!(body["count"], json!(0));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }
}

#[cfg(test)]
mod net_count_tests {
    use super::board_mock::ctx_talking_to;
    use super::*;

    fn test_ctx() -> ToolContext {
        ctx_talking_to(String::new())
    }

    async fn net_count_of(board: &str) -> i64 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, board).unwrap();
        let result =
            handle_get_board_info(&json!({ "board": path.to_str().unwrap() }), &test_ctx())
                .await
                .expect("handler should succeed");
        let body = match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => text.clone(),
            _ => panic!("expected text content"),
        };
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        parsed["net_count"].as_i64().expect("net_count")
    }

    /// KiCad 10 has no top-level net table, so the old
    /// `find_all("net").len().saturating_sub(1)` — direct children only —
    /// reported 0 for every board saved by KiCad 10, however many nets it had.
    #[tokio::test]
    async fn a_kicad_10_board_with_no_net_table_still_counts_its_nets() {
        let board = "(kicad_pcb\n\
            \t(version 20260206)\n\
            \t(footprint \"R\"\n\t\t(pad \"1\" smd rect (at 0 0) (net \"GND\"))\n\
            \t\t(pad \"2\" smd rect (at 1 0) (net \"VCC\"))\n\t)\n\
            \t(segment (start 0 0) (end 1 0) (net \"GND\"))\n\
            )\n";
        assert_eq!(net_count_of(board).await, 2);
    }

    /// A KiCad ≤ 9 net is declared once and referenced many times; the old
    /// code happened to be right here only because it looked at the table.
    #[tokio::test]
    async fn a_kicad_9_board_counts_each_net_once() {
        let board = "(kicad_pcb\n\
            \t(version 20241229)\n\
            \t(net 0 \"\")\n\t(net 1 \"GND\")\n\t(net 2 \"VCC\")\n\
            \t(segment (start 0 0) (end 1 0) (net 1))\n\
            \t(via (at 1 0) (net 1))\n\
            )\n";
        assert_eq!(net_count_of(board).await, 2);
    }

    #[tokio::test]
    async fn a_board_with_only_the_unconnected_pseudo_net_counts_zero() {
        assert_eq!(
            net_count_of("(kicad_pcb\n  (version 20250610)\n  (net 0 \"\")\n)\n").await,
            0
        );
    }
}

#[cfg(test)]
mod mounting_hole_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    pub(super) fn ctx_with_ipc(ipc_address: String) -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address,
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    pub(super) fn blank_board(dir: &std::path::Path) -> std::path::PathBuf {
        let board = dir.join("board.kicad_pcb");
        std::fs::write(
            &board,
            "(kicad_pcb\n  (version 20250610)\n  (generator \"konnect\")\n  (paper \"A4\")\n  (net 0 \"\")\n)\n",
        )
        .unwrap();
        board
    }

    pub(super) fn result_text(res: &CallToolResult) -> String {
        match res.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    /// A rep0 endpoint that completes every round-trip with an error status —
    /// a live KiCAD saying no. Mirrors the helper of the same name in
    /// `pcb_components`, which guards `place_component`'s fallback.
    pub(super) fn spawn_rejecting_kicad() -> crate::test_support::MockIpcServer {
        crate::test_support::MockIpcServer::spawn("rejecting-board", |_| {
            konnect_ipc::gen::kiapi::common::ApiResponse {
                status: Some(konnect_ipc::gen::kiapi::common::ApiResponseStatus {
                    status: konnect_ipc::gen::kiapi::common::ApiStatusCode::AsBadRequest as i32,
                    error_message: "mock rejects everything".to_string(),
                }),
                header: None,
                message: None,
            }
        })
    }

    #[test]
    fn mounting_hole_pad_is_an_unplated_hole_with_no_annulus() {
        let pad = mounting_hole_pad(3.2);
        assert_eq!(pad.pad_type, "np_thru_hole");
        assert_eq!(pad.shape, "circle");
        assert_eq!(pad.drill_x, Some(3.2));
        assert_eq!(pad.drill_y, Some(3.2));
        assert!(!pad.drill_oval);
        // Pad equals drill, as KiCad's own plain MountingHole_* footprints are
        // (#462); and it matches the (size …) the file path writes, so a hole
        // placed over IPC and one written to the file are the same hole.
        assert_eq!(pad.size_x, 3.2);
        assert_eq!(pad.size_y, 3.2);
        assert_eq!(pad.layers, ["*.Cu", "*.Mask"]);
        assert_eq!(pad.x, 0.0);
        assert_eq!(pad.y, 0.0);
    }

    /// The bug: `add_mounting_hole` only ever edited the board file. Against a
    /// KiCAD holding the board open, the hole never appeared in the session and
    /// the next save discarded it — three calls, a success JSON each time, zero
    /// footprints on the board. A reachable KiCAD must now fail closed.
    #[tokio::test]
    async fn a_reachable_kicad_that_rejects_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let before = std::fs::read_to_string(&board).unwrap();

        let server = spawn_rejecting_kicad();
        let ctx = ctx_with_ipc(server.address().to_string());
        let args = json!({
            "board": board.to_str().unwrap(),
            "x": 5.0, "y": 6.0, "drill_diameter": 3.2, "reference": "H1"
        });
        let res = handle_add_mounting_hole(&args, &ctx).await.unwrap();

        assert!(res.is_error, "a rejection must not be reported as success");
        let text = result_text(&res);
        assert!(
            text.contains("rejected the mounting hole") && text.contains("not modified"),
            "the error must say the file was left alone: {text}"
        );
        assert_eq!(
            std::fs::read_to_string(&board).unwrap(),
            before,
            "a reachable KiCAD that says no must never trigger the file fallback"
        );
    }

    #[tokio::test]
    async fn an_unreachable_kicad_still_falls_back_to_the_board_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());

        // Empty ipc_address is classified TransportUnreachable, so no live
        // KiCAD can be holding this board.
        let ctx = ctx_with_ipc(String::new());
        let args = json!({
            "board": board.to_str().unwrap(),
            "x": 5.0, "y": 6.0, "drill_diameter": 3.2, "reference": "H1"
        });
        let res = handle_add_mounting_hole(&args, &ctx).await.unwrap();
        assert!(!res.is_error, "handler errored: {:?}", res.content);

        let parsed: serde_json::Value = serde_json::from_str(&result_text(&res)).unwrap();
        assert_eq!(parsed["source"], json!("file"));
        assert_eq!(parsed["reference"], json!("H1"));

        let updated = std::fs::read_to_string(&board).unwrap();
        assert!(
            updated.contains("(pad \"\" np_thru_hole circle"),
            "{updated}"
        );
        assert!(updated.contains("(drill 3.2)"), "{updated}");
        assert!(updated.contains("\"H1\""), "{updated}");
    }
}

#[cfg(test)]
mod mounting_hole_name_tests {
    //! Issue #462: `add_mounting_hole` wrote `MountingHole:MountingHole_{drill:.1}mm`.
    //! KiCad 10 ships no plain `MountingHole_3.2mm` (3.2 mm exists only as the
    //! M3 family) and spells round sizes without a decimal (`MountingHole_3mm`,
    //! never `3.0mm`), so the default call and every integer size wrote a name
    //! no stock KiCad resolves.

    use super::mounting_hole_tests::{blank_board, ctx_with_ipc, result_text};
    use super::*;

    #[test]
    fn shipped_drills_get_the_library_spelling() {
        for (drill, expected) in [
            (3.2, "MountingHole:MountingHole_3.2mm_M3"),
            (3.0, "MountingHole:MountingHole_3mm"),
            (4.0, "MountingHole:MountingHole_4mm"),
            (2.7, "MountingHole:MountingHole_2.7mm"),
            (4.3, "MountingHole:MountingHole_4.3mm_M4"),
            (8.4, "MountingHole:MountingHole_8.4mm_M8"),
        ] {
            assert_eq!(
                mounting_hole_lib_id(drill).as_deref(),
                Some(expected),
                "{drill}"
            );
        }
    }

    #[test]
    fn an_unshipped_drill_has_no_name() {
        for drill in [3.3, 3.45, 0.0, -1.0, 10.0, f64::NAN] {
            assert_eq!(mounting_hole_lib_id(drill), None, "{drill}");
        }
    }

    /// The table is a copy of what KiCad ships; the installed library is the
    /// truth. Skips silently on a machine without KiCad, like the other
    /// installed-library conformance checks.
    #[test]
    fn every_shipped_name_exists_in_the_installed_library() {
        let Some(pretty) = crate::kicad_install::share_roots()
            .into_iter()
            .map(|root| root.join("footprints").join("MountingHole.pretty"))
            .find(|dir| dir.is_dir())
        else {
            eprintln!("no installed KiCad footprint library found; skipping");
            return;
        };
        let mut missing = Vec::new();
        for (_, name) in MOUNTING_HOLE_NAMES {
            if !pretty.join(format!("{name}.kicad_mod")).is_file() {
                missing.push(*name);
            }
        }
        assert!(
            missing.is_empty(),
            "names not shipped by the installed KiCad at {}: {missing:?}",
            pretty.display()
        );
        // And the names the old formatter produced must NOT exist — otherwise
        // this fixture no longer proves the defect.
        for absent in [
            "MountingHole_3.2mm",
            "MountingHole_3.0mm",
            "MountingHole_4.0mm",
        ] {
            assert!(
                !pretty.join(format!("{absent}.kicad_mod")).is_file(),
                "{absent} exists in the installed library; the premise of #462 changed"
            );
        }
    }

    #[tokio::test]
    async fn an_unshipped_drill_refuses_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let before = std::fs::read_to_string(&board).unwrap();

        let ctx = ctx_with_ipc(String::new());
        let res = handle_add_mounting_hole(
            &json!({
                "board": board.to_str().unwrap(),
                "x": 5.0, "y": 6.0, "drill_diameter": 3.3, "reference": "H1"
            }),
            &ctx,
        )
        .await
        .unwrap();

        assert!(
            res.is_error,
            "3.3 mm is not a shipped hole: {:?}",
            res.content
        );
        let text = result_text(&res);
        assert!(text.contains("3.3") && text.contains("3.2"), "{text}");
        assert_eq!(
            std::fs::read_to_string(&board).unwrap(),
            before,
            "nothing written"
        );
    }

    #[test]
    fn inline_file_placement_refuses_a_duplicate_reference_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let spec = MountingHoleSpec::new(3.2, "H1".to_string()).unwrap();
        let text_offset = mounting_hole_text_offset(spec.drill_diameter_mm);
        let prepared = super::super::pcb_components::PreparedFootprintPlacement::from_inline(
            "MountingHole".to_string(),
            vec![mounting_hole_pad(spec.drill_diameter_mm)],
            Vec::new(),
            konnect_ipc::IpcFieldPlacement {
                fields: Vec::new(),
                reference_at: Some((0.0, text_offset, 0.0)),
                value_at: Some((0.0, -text_offset, 0.0)),
            },
            format_npth_footprint(5.0, 6.0, &spec),
        );

        let observed = insert_mounting_hole_file(&board, &spec, &prepared).unwrap();
        assert_eq!(observed, spec.lib_id);
        let before = std::fs::read_to_string(&board).unwrap();

        let refusal = insert_mounting_hole_file(&board, &spec, &prepared).unwrap_err();
        assert!(refusal.is_error);
        let text = result_text(&refusal);
        assert!(text.contains("reference 'H1' already exists"), "{text}");
        assert_eq!(
            std::fs::read_to_string(&board).unwrap(),
            before,
            "duplicate-reference refusal must leave the board byte-identical"
        );
    }

    /// The default call — the one Chris's E2E made — writes the name KiCad
    /// ships, and the response reports the name read back from the file.
    #[tokio::test]
    async fn the_default_drill_writes_a_name_stock_kicad_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());

        let ctx = ctx_with_ipc(String::new());
        let res = handle_add_mounting_hole(
            &json!({ "board": board.to_str().unwrap(), "x": 5.0, "y": 6.0, "reference": "H1" }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(!res.is_error, "handler errored: {:?}", res.content);
        let parsed: serde_json::Value = serde_json::from_str(&result_text(&res)).unwrap();

        let updated = std::fs::read_to_string(&board).unwrap();
        assert!(
            updated.contains("(footprint \"MountingHole:MountingHole_3.2mm_M3\""),
            "{updated}"
        );
        assert!(
            !updated.contains("MountingHole_3.2mm\""),
            "the old name must be gone"
        );
        assert_eq!(
            parsed["footprint"],
            json!("MountingHole:MountingHole_3.2mm_M3")
        );
        assert_eq!(parsed["drill_diameter"], json!(3.2));

        // Which geometry landed depends on whether this machine resolves
        // KiCad's library; either way the response must say which, and the
        // file must agree with it.
        match parsed["geometry"].as_str() {
            Some("library") => {
                assert!(
                    updated.contains("fp_circle"),
                    "library footprint carries its circles: {updated}"
                );
                assert!(parsed["geometry_note"].is_null());
            }
            Some("inline") => {
                assert!(
                    updated.contains("(size 3.2 3.2)"),
                    "no annulus, like KiCad's: {updated}"
                );
                assert!(parsed["geometry_note"]
                    .as_str()
                    .unwrap()
                    .contains("not resolvable"));
            }
            other => panic!("geometry must be library or inline, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod rounded_outline_tests {
    use super::*;

    fn endpoints(primitive: &OutlinePrimitive) -> ((f64, f64), (f64, f64)) {
        match primitive {
            OutlinePrimitive::Line { start, end } | OutlinePrimitive::Arc { start, end, .. } => {
                (*start, *end)
            }
        }
    }

    #[test]
    fn rounded_rectangle_is_a_closed_four_line_four_arc_path() {
        let outline = rounded_rectangle_outline(10.0, 20.0, 50.0, 60.0, 5.0).unwrap();
        assert_eq!(
            outline
                .iter()
                .filter(|item| matches!(item, OutlinePrimitive::Line { .. }))
                .count(),
            4
        );
        assert_eq!(
            outline
                .iter()
                .filter(|item| matches!(item, OutlinePrimitive::Arc { .. }))
                .count(),
            4
        );
        for index in 0..outline.len() {
            let (_, end) = endpoints(&outline[index]);
            let (next_start, _) = endpoints(&outline[(index + 1) % outline.len()]);
            assert_eq!(end, next_start, "outline gap after primitive {index}");
        }

        let OutlinePrimitive::Arc { start, mid, end } = &outline[1] else {
            panic!("top-right primitive should be an arc");
        };
        assert_eq!(*start, (45.0, 20.0));
        assert_eq!(*end, (50.0, 25.0));
        let center = (45.0, 25.0);
        let mid_radius = ((mid.0 - center.0).powi(2) + (mid.1 - center.1).powi(2)).sqrt();
        assert!((mid_radius - 5.0).abs() < 1e-9);
    }

    #[test]
    fn capsule_outline_omits_zero_length_sides() {
        let outline = rounded_rectangle_outline(0.0, 0.0, 30.0, 10.0, 5.0).unwrap();
        assert_eq!(
            outline
                .iter()
                .filter(|item| matches!(item, OutlinePrimitive::Line { .. }))
                .count(),
            2
        );
        assert_eq!(outline.len(), 6);
    }

    #[test]
    fn corner_radius_cannot_overlap_itself() {
        let error = rounded_rectangle_outline(0.0, 0.0, 20.0, 10.0, 5.1).unwrap_err();
        assert_eq!(error.0, "corner_radius");
        assert!(error.1.contains("half the shorter side"));
    }
}

/// The board-graphics tools (`set_board_size`, `add_board_outline`,
/// `add_board_text`, `import_svg_logo`) went to IPC on `with_ipc(..).is_ok()`,
/// which conflated "no KiCAD there" with "KiCAD said no" and ignored the
/// `board` argument entirely. Both halves are covered here: a reachable KiCAD
/// that refuses must leave the file alone, and an unreachable one must still
/// produce the file edit.
#[cfg(test)]
mod board_write_gate_tests {
    use super::mounting_hole_tests::{
        blank_board, ctx_with_ipc, result_text, spawn_rejecting_kicad,
    };
    use super::*;

    fn board_args(board: &std::path::Path) -> serde_json::Value {
        json!({
            "board": board.to_str().unwrap(),
            "x1": 10.0, "y1": 10.0, "x2": 30.0, "y2": 25.0
        })
    }

    #[tokio::test]
    async fn outline_on_a_rejecting_kicad_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let before = std::fs::read_to_string(&board).unwrap();

        let server = spawn_rejecting_kicad();
        let ctx = ctx_with_ipc(server.address().to_string());
        let res = handle_add_board_outline(&board_args(&board), &ctx)
            .await
            .unwrap();

        assert!(res.is_error, "a rejection must not be reported as success");
        assert!(
            result_text(&res).contains("board file was not modified"),
            "{}",
            result_text(&res)
        );
        assert_eq!(
            std::fs::read_to_string(&board).unwrap(),
            before,
            "a reachable KiCAD refused, so the file must be untouched"
        );
    }

    #[tokio::test]
    async fn outline_on_an_unreachable_kicad_edits_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());

        // Empty ipc_address classifies as TransportUnreachable: no live KiCAD
        // can be holding this board, so the file edit is safe.
        let ctx = ctx_with_ipc(String::new());
        let res = handle_add_board_outline(&board_args(&board), &ctx)
            .await
            .unwrap();
        assert!(!res.is_error, "handler errored: {:?}", res.content);

        let parsed: serde_json::Value = serde_json::from_str(&result_text(&res)).unwrap();
        assert_eq!(parsed["source"], json!("file"));

        let updated = std::fs::read_to_string(&board).unwrap();
        assert_eq!(
            updated.matches("Edge.Cuts").count(),
            4,
            "expected four outline segments: {updated}"
        );
    }

    #[tokio::test]
    async fn outline_responses_round_derived_millimetre_dimensions() {
        use konnect_ipc::gen::kiapi;
        use prost::Message;

        for live in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let board = blank_board(directory.path());
            let server = live.then(|| {
                super::board_mock::spawn_kicad_holding_board(&board, |command| {
                    if !konnect_ipc::builders::any_is(command, "kiapi.common.commands.CreateItems")
                    {
                        return None;
                    }
                    let request =
                        kiapi::common::commands::CreateItems::decode(command.value.as_slice())
                            .unwrap();
                    assert_eq!(request.items.len(), 4);
                    Some(konnect_ipc::builders::pack_any(
                        &kiapi::common::commands::CreateItemsResponse {
                            status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                            created_items: request
                                .items
                                .into_iter()
                                .map(|item| kiapi::common::commands::ItemCreationResult {
                                    status: Some(kiapi::common::commands::ItemStatus {
                                        code: kiapi::common::commands::ItemStatusCode::IscOk as i32,
                                        ..Default::default()
                                    }),
                                    item: Some(item),
                                })
                                .collect(),
                            ..Default::default()
                        },
                        "kiapi.common.commands.CreateItemsResponse",
                    ))
                })
            });
            let ctx = ctx_with_ipc(
                server
                    .as_ref()
                    .map_or_else(String::new, |server| server.address().to_string()),
            );
            let result = handle_add_board_outline(
                &json!({
                    "board": board.to_string_lossy(),
                    "x1": 0.1, "y1": 0.2, "x2": 0.3, "y2": 0.4,
                }),
                &ctx,
            )
            .await
            .unwrap();
            assert!(!result.is_error, "{:?}", result.content);
            let response: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
            assert_eq!(response["source"], if live { "ipc" } else { "file" });
            assert_eq!(response["width"], json!(0.2));
            assert_eq!(response["height"], json!(0.2));
        }
    }

    #[tokio::test]
    async fn rounded_outline_file_fallback_writes_real_kicad_arcs() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let ctx = ctx_with_ipc(String::new());
        let mut args = board_args(&board);
        args["corner_radius"] = json!(3.0);

        let result = handle_add_board_outline(&args, &ctx).await.unwrap();
        assert!(!result.is_error, "handler errored: {:?}", result.content);
        let response: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
        assert_eq!(response["corner_radius"], 3.0);
        assert_eq!(response["line_count"], 4);
        assert_eq!(response["arc_count"], 4);

        let updated = std::fs::read_to_string(&board).unwrap();
        assert_eq!(updated.matches("(gr_line").count(), 4, "{updated}");
        assert_eq!(updated.matches("(gr_arc").count(), 4, "{updated}");
        parse_sexp(&updated).expect("rounded outline remains valid KiCad S-expression");
    }

    #[tokio::test]
    async fn board_text_on_a_rejecting_kicad_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let before = std::fs::read_to_string(&board).unwrap();

        let server = spawn_rejecting_kicad();
        let ctx = ctx_with_ipc(server.address().to_string());
        let args = json!({
            "board": board.to_str().unwrap(),
            "text": "REV A", "x": 5.0, "y": 5.0
        });
        let res = handle_add_board_text(&args, &ctx).await.unwrap();

        assert!(res.is_error, "a rejection must not be reported as success");
        assert_eq!(std::fs::read_to_string(&board).unwrap(), before);
    }

    #[tokio::test]
    async fn set_board_size_on_a_rejecting_kicad_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = blank_board(dir.path());
        let before = std::fs::read_to_string(&board).unwrap();

        let server = spawn_rejecting_kicad();
        let ctx = ctx_with_ipc(server.address().to_string());
        let args = json!({
            "board": board.to_str().unwrap(),
            "width": 20.0, "height": 15.0
        });
        let res = handle_set_board_size(&args, &ctx).await.unwrap();

        assert!(res.is_error, "a rejection must not be reported as success");
        assert_eq!(std::fs::read_to_string(&board).unwrap(), before);
    }
}

/// `add_zone`'s twin of `pcb_routing::zone_net_format_tests` — same #192
/// defect, second copy of the broken lookup.
#[cfg(test)]
mod zone_net_format_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    fn test_ctx() -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    fn text_of(r: &CallToolResult) -> String {
        match r.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    const KICAD_10: &str = "(kicad_pcb\n\t(version 20260206)\n\t(generator \"pcbnew\")\n\t(segment\n\t\t(start 10 10)\n\t\t(end 20 10)\n\t\t(width 0.2)\n\t\t(layer \"F.Cu\")\n\t\t(net \"GND\")\n\t)\n)\n";
    const LEGACY: &str = "(kicad_pcb\n  (version 20240108)\n  (generator \"pcbnew\")\n  (net 0 \"\")\n  (net 7 \"GND\")\n)\n";

    async fn zone(board: &str, net: &str) -> (CallToolResult, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, board).unwrap();
        let result = handle_add_zone(
            &json!({
                "board": path.to_str().unwrap(), "net_name": net, "layer": "B.Cu",
                "points": [ {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 10.0} ]
            }),
            &test_ctx(),
        )
        .await
        .unwrap();
        (result, std::fs::read_to_string(&path).unwrap())
    }

    #[tokio::test]
    async fn a_kicad_10_zone_references_the_net_by_name() {
        let (result, after) = zone(KICAD_10, "GND").await;
        assert!(!result.is_error, "{}", text_of(&result));
        let zone_at = after.find("(zone").expect("zone written");
        let z = &after[zone_at..];
        assert!(z.contains("(net \"GND\")"), "{z}");
        assert!(!z.contains("(net 0)"), "{z}");
        assert!(!z.contains("net_name"), "{z}");
        assert!(z.contains("(layers \"B.Cu\")"), "{z}");
    }

    #[tokio::test]
    async fn a_legacy_zone_keeps_the_declared_id_and_net_name_pair() {
        let (result, after) = zone(LEGACY, "GND").await;
        assert!(!result.is_error, "{}", text_of(&result));
        let z = &after[after.find("(zone").unwrap()..];
        assert!(z.contains("(net 7) (net_name \"GND\")"), "{z}");
        assert!(z.contains("(layer \"B.Cu\")"), "{z}");
    }

    #[tokio::test]
    async fn an_undeclared_net_on_a_legacy_board_is_refused_not_zeroed() {
        let (result, after) = zone(LEGACY, "PWR").await;
        assert!(result.is_error, "{}", text_of(&result));
        assert_eq!(after, LEGACY);
    }

    fn body_of(r: &CallToolResult) -> serde_json::Value {
        serde_json::from_str(&text_of(r)).expect("tool results are JSON")
    }

    async fn zone_with(board: &str, extra: serde_json::Value) -> (CallToolResult, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, board).unwrap();
        let mut args = json!({
            "board": path.to_str().unwrap(), "net_name": "GND", "layer": "B.Cu",
            "points": [ {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 10.0} ]
        });
        for (key, value) in extra.as_object().expect("object").clone() {
            args[key] = value;
        }
        let result = handle_add_zone(&args, &test_ctx()).await.unwrap();
        (result, std::fs::read_to_string(&path).unwrap())
    }

    /// The defect this replaced: with no IPC attempt at all, `add_zone` wrote
    /// the file and reported plain success, so a zone added while KiCad held
    /// the board open was invisible and was dropped by KiCad's next save
    /// (#192). The file path is still there — it is the right thing to do when
    /// nothing is holding the board — but it now says so.
    #[tokio::test]
    async fn the_file_fallback_names_itself_and_warns() {
        let (result, _) = zone_with(KICAD_10, json!({})).await;
        assert!(!result.is_error, "{}", text_of(&result));
        let body = body_of(&result);
        assert_eq!(body["source"], json!("file"));
        assert_eq!(
            body["fallback_reason"],
            json!({
                "kind": "transport_unreachable",
                "message": "KiCad IPC is unreachable and no exact-board sibling lock was present."
            })
        );
        let warning = body["warning"].as_str().expect("a fallback must warn");
        assert!(warning.contains("IPC was unreachable"), "{warning}");
        assert!(warning.contains("no exact-board sibling lock"), "{warning}");
        assert!(
            warning.contains("current Konnect server session"),
            "{warning}"
        );
        assert!(warning.contains("crashed or was force-quit"), "{warning}");
    }

    #[tokio::test]
    async fn the_new_fields_reach_the_s_expression() {
        let (result, after) = zone_with(
            KICAD_10,
            json!({ "name": "ground pour", "priority": 3, "pad_connection": "solid" }),
        )
        .await;
        assert!(!result.is_error, "{}", text_of(&result));
        let z = &after[after.find("(zone").expect("zone written")..];
        assert!(z.contains("(name \"ground pour\")"), "{z}");
        assert!(z.contains("(priority 3)"), "{z}");
        assert!(z.contains("(connect_pads yes (clearance"), "{z}");
        assert!(konnect_sexp::parse_sexp(&after).is_ok(), "still parses");

        let body = body_of(&result);
        assert_eq!(body["name"], json!("ground pour"));
        assert_eq!(body["priority"], json!(3));
        assert_eq!(body["pad_connection"], json!("solid"));
    }

    /// KiCad spells "thermal" and "priority 0" by writing nothing at all, so
    /// the defaults must not start emitting nodes pcbnew never writes.
    #[tokio::test]
    async fn the_defaults_write_what_pcbnew_writes() {
        let (result, after) = zone_with(KICAD_10, json!({})).await;
        assert!(!result.is_error, "{}", text_of(&result));
        let z = &after[after.find("(zone").expect("zone written")..];
        assert!(z.contains("(connect_pads (clearance 0.2))"), "{z}");
        assert!(z.contains("(min_thickness 0.2)"), "{z}");
        assert!(!z.contains("(priority"), "priority 0 is implicit: {z}");
        assert!(
            !z.contains("(name"),
            "an unnamed zone gets no name node: {z}"
        );
    }

    #[tokio::test]
    async fn pad_connection_none_writes_the_no_token() {
        let (_, after) = zone_with(KICAD_10, json!({ "pad_connection": "none" })).await;
        let z = &after[after.find("(zone").unwrap()..];
        assert!(z.contains("(connect_pads no (clearance"), "{z}");
    }

    #[tokio::test]
    async fn an_unknown_pad_connection_is_refused_before_anything_is_written() {
        let (result, after) =
            zone_with(KICAD_10, json!({ "pad_connection": "thermal_relief" })).await;
        assert!(result.is_error, "{}", text_of(&result));
        assert!(text_of(&result).contains("'solid', 'thermal' or 'none'"));
        assert_eq!(after, KICAD_10, "file must be untouched");
    }

    async fn assert_refused(extra: serde_json::Value, needle: &str) {
        let (result, after) = zone_with(KICAD_10, extra.clone()).await;
        assert!(result.is_error, "{extra}: {}", text_of(&result));
        assert!(
            text_of(&result).contains(needle),
            "{extra}: {}",
            text_of(&result)
        );
        assert_eq!(after, KICAD_10, "{extra}: file must be untouched");
    }

    /// #128: on a KiCad 10 board any name used to become `(net "TYPO_GDN")`,
    /// a zone that fills to 0 mm² of dead copper with no DRC complaint.
    #[tokio::test]
    async fn a_net_no_board_item_carries_is_refused_on_a_kicad_10_board() {
        assert_refused(json!({ "net_name": "TYPO_GDN" }), "TYPO_GDN").await;
        assert_refused(json!({ "net_name": "gnd" }), "gnd").await;
    }

    /// Another zone on the same misspelled net is not evidence that the net
    /// exists: it is the same dead copper twice.
    #[tokio::test]
    async fn a_net_carried_only_by_another_zone_is_refused() {
        let with_zone = KICAD_10.replacen(
            ")\n)\n",
            ")\n\t(zone\n\t\t(net \"TYPO\")\n\t\t(layer \"F.Cu\")\n\t)\n)\n",
            1,
        );
        let (result, after) = zone(&with_zone, "TYPO").await;
        assert!(result.is_error, "{}", text_of(&result));
        assert_eq!(after, with_zone);
    }

    /// KiCad's no-net pour (empty name) is legitimate isolated copper.
    #[tokio::test]
    async fn an_unnetted_zone_is_still_accepted_on_a_kicad_10_board() {
        let (result, after) = zone(KICAD_10, "").await;
        assert!(!result.is_error, "{}", text_of(&result));
        let z = &after[after.find("(zone").expect("zone written")..];
        assert!(z.contains("(net \"\")"), "{z}");
    }

    #[tokio::test]
    async fn a_non_copper_layer_is_refused() {
        assert_refused(json!({ "layer": "Edge.Cuts" }), "copper").await;
        assert_refused(json!({ "layer": "F.SilkS" }), "copper").await;
    }

    #[tokio::test]
    async fn non_positive_or_non_numeric_clearance_and_min_width_are_refused() {
        assert_refused(json!({ "clearance": -1.0 }), "clearance").await;
        assert_refused(json!({ "clearance": 0.0 }), "clearance").await;
        assert_refused(json!({ "clearance": "0.3" }), "clearance").await;
        assert_refused(json!({ "min_width": 0.0 }), "min_width").await;
        assert_refused(json!({ "min_width": -0.1 }), "min_width").await;
    }

    #[tokio::test]
    async fn a_self_intersecting_outline_is_refused() {
        // Asymmetric, so its signed area is nonzero and only the crossing
        // check can catch it.
        let bow_tie = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 10.0},
            {"x": 10.0, "y": 0.0}, {"x": 0.0, "y": 20.0}
        ]);
        assert_refused(json!({ "points": bow_tie }), "self-intersect").await;
        let vertex_on_edge = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 10.0},
            {"x": 5.0, "y": 0.0}, {"x": 0.0, "y": 10.0}
        ]);
        assert_refused(json!({ "points": vertex_on_edge }), "self-intersect").await;
        let fold_back_spike = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 10.0},
            {"x": 5.0, "y": 10.0}, {"x": 5.0, "y": 15.0}, {"x": 5.0, "y": 12.0},
            {"x": 0.0, "y": 10.0}
        ]);
        assert_refused(json!({ "points": fold_back_spike }), "self-intersect").await;
        let collinear =
            json!([ {"x": 0.0, "y": 0.0}, {"x": 5.0, "y": 0.0}, {"x": 10.0, "y": 0.0} ]);
        assert_refused(json!({ "points": collinear }), "self-intersect").await;
    }

    #[tokio::test]
    async fn a_point_without_numeric_coordinates_is_refused_not_dropped() {
        let points = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0},
            {"x": 10.0, "y": 10.0}, {"x": "5", "y": 10.0}
        ]);
        assert_refused(json!({ "points": points }), "points").await;
    }

    #[tokio::test]
    async fn a_convex_and_a_concave_outline_are_accepted() {
        let square = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0},
            {"x": 10.0, "y": 10.0}, {"x": 0.0, "y": 10.0}
        ]);
        let l_shape = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 5.0},
            {"x": 5.0, "y": 5.0}, {"x": 5.0, "y": 10.0}, {"x": 0.0, "y": 10.0}
        ]);
        let closed_square = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0},
            {"x": 10.0, "y": 10.0}, {"x": 0.0, "y": 10.0}, {"x": 0.0, "y": 0.0}
        ]);
        let repeated_vertex = json!([
            {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 0.0},
            {"x": 10.0, "y": 10.0}, {"x": 0.0, "y": 10.0}
        ]);
        for points in [square, l_shape, closed_square, repeated_vertex] {
            let (result, _) = zone_with(KICAD_10, json!({ "points": points })).await;
            assert!(!result.is_error, "{}", text_of(&result));
        }
    }

    /// #128: a file-mode zone is written without `filled_polygon`, so a
    /// Gerber plotted from the saved file has no copper there. The response
    /// must say so instead of implying a pour exists.
    #[tokio::test]
    async fn a_file_mode_zone_reports_that_it_is_not_filled() {
        let (result, after) = zone_with(KICAD_10, json!({})).await;
        assert!(!result.is_error, "{}", text_of(&result));
        assert!(!after.contains("filled_polygon"));
        let body = body_of(&result);
        assert_eq!(body["filled"], json!(false));
        let how = body["fill_instructions"].as_str().expect("instructions");
        assert!(how.contains("--refill-zones --save-board"), "{how}");
        assert!(how.contains("refill_zones"), "{how}");
    }

    /// A KiCad that answers — even to say no — may be holding this board, so
    /// the file must not be edited behind it. This is `attempt_ipc_write`'s
    /// fail-closed rule; before this change `add_zone` reached the same
    /// outcome through `refuse_if_board_open_in_kicad`, which had no IPC path
    /// to offer instead.
    #[tokio::test]
    async fn a_rejecting_kicad_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, KICAD_10).unwrap();
        let server = super::mounting_hole_tests::spawn_rejecting_kicad();
        let ctx = super::mounting_hole_tests::ctx_with_ipc(server.address().to_string());
        let result = handle_add_zone(
            &json!({
                "board": path.to_str().unwrap(), "net_name": "GND", "layer": "B.Cu",
                "points": [ {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 10.0} ]
            }),
            &ctx,
        )
        .await
        .unwrap();

        assert!(result.is_error, "{}", text_of(&result));
        assert!(
            text_of(&result).contains("board file was not modified"),
            "{}",
            text_of(&result)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), KICAD_10);
    }
}

#[cfg(test)]
mod board_size_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    fn ctx() -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    /// A KiCad-10-shaped board (tab indentation) already carrying a 20x10
    /// outline at the origin, the way pcbnew saves one.
    const BOARD_WITH_OUTLINE: &str = "(kicad_pcb\n\
        \t(version 20260206)\n\
        \t(generator \"pcbnew\")\n\
        \t(layers\n\t\t(0 \"F.Cu\" signal)\n\t\t(31 \"B.Cu\" signal)\n\t)\n\
        \t(gr_line\n\t\t(start 0 0)\n\t\t(end 20 0)\n\t\t(stroke (width 0.05) (type default))\n\t\t(layer \"Edge.Cuts\")\n\t)\n\
        \t(gr_line\n\t\t(start 20 0)\n\t\t(end 20 10)\n\t\t(stroke (width 0.05) (type default))\n\t\t(layer \"Edge.Cuts\")\n\t)\n\
        \t(gr_line\n\t\t(start 20 10)\n\t\t(end 0 10)\n\t\t(stroke (width 0.05) (type default))\n\t\t(layer \"Edge.Cuts\")\n\t)\n\
        \t(gr_line\n\t\t(start 0 10)\n\t\t(end 0 0)\n\t\t(stroke (width 0.05) (type default))\n\t\t(layer \"Edge.Cuts\")\n\t)\n\
        )";

    async fn resize(board_text: &str, w: f64, h: f64) -> (CallToolResult, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, board_text).unwrap();
        let result = handle_set_board_size(
            &serde_json::json!({
                "board": path.to_str().unwrap(),
                "width": w,
                "height": h
            }),
            &ctx(),
        )
        .await
        .unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        (result, after)
    }

    fn edge_cuts_lines(content: &str) -> usize {
        find_direct_child_blocks(content, "kicad_pcb")
            .into_iter()
            .filter(|&(s, e)| {
                let b = &content[s..e];
                b.starts_with("(gr_line") && b.contains("\"Edge.Cuts\"")
            })
            .count()
    }

    fn text_of_result(result: &CallToolResult) -> String {
        match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    /// #314: since the first release this tool appended a second rectangle on
    /// every call — the board accumulated outlines and failed DRC with a
    /// self-intersecting Edge.Cuts while the tool reported success.
    #[tokio::test]
    async fn resizing_replaces_the_outline_instead_of_stacking_a_second_one() {
        let (result, after) = resize(BOARD_WITH_OUTLINE, 45.0, 30.0).await;
        assert!(!result.is_error);

        assert_eq!(
            edge_cuts_lines(&after),
            4,
            "exactly one rectangle must remain: {after}"
        );
        assert!(after.contains("(end 45"), "new width missing: {after}");
        assert!(
            !after.contains("(end 20 0)"),
            "old outline survived: {after}"
        );

        // And the response says what actually happened, not what was asked.
        let output: serde_json::Value = serde_json::from_str(&text_of_result(&result)).unwrap();
        assert_eq!(output["replaced_segments"], 4);
        assert_eq!(output["source"], "file");
    }

    /// Two resizes in a row must not accumulate either — the second replaces
    /// the first rectangle.
    #[tokio::test]
    async fn a_second_resize_still_leaves_one_rectangle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, BOARD_WITH_OUTLINE).unwrap();
        for (w, h) in [(45.0, 30.0), (60.0, 40.0)] {
            let result = handle_set_board_size(
                &serde_json::json!({
                    "board": path.to_str().unwrap(),
                    "width": w,
                    "height": h
                }),
                &ctx(),
            )
            .await
            .unwrap();
            assert!(!result.is_error);
        }
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(edge_cuts_lines(&after), 4, "{after}");
        assert!(after.contains("(end 60"), "{after}");
    }

    /// An empty board still gets its first outline (the old behavior that was
    /// actually correct).
    #[tokio::test]
    async fn a_board_without_an_outline_gains_one() {
        let bare = "(kicad_pcb\n\t(version 20260206)\n\t(generator \"pcbnew\")\n)";
        let (result, after) = resize(bare, 30.0, 20.0).await;
        assert!(!result.is_error);
        assert_eq!(edge_cuts_lines(&after), 4, "{after}");
    }

    /// An outline containing anything but plain segments refuses untouched:
    /// silently deleting an arc or polygon outline would be guessing at
    /// design intent.
    #[tokio::test]
    async fn a_curved_outline_refuses_and_the_file_is_untouched() {
        let curved = "(kicad_pcb\n\
            \t(version 20260206)\n\
            \t(gr_line\n\t\t(start 0 0)\n\t\t(end 20 0)\n\t\t(layer \"Edge.Cuts\")\n\t)\n\
            \t(gr_arc\n\t\t(start 20 0)\n\t\t(mid 25 5)\n\t\t(end 20 10)\n\t\t(layer \"Edge.Cuts\")\n\t)\n\
            )";
        let (result, after) = resize(curved, 45.0, 30.0).await;
        assert!(result.is_error);
        assert_eq!(after, curved, "a refusal must not modify the file");
        let text = text_of_result(&result);
        assert!(text.contains("arc"), "the refusal names the shape: {text}");
    }

    fn gr_line(x1: f64, y1: f64, x2: f64, y2: f64) -> String {
        format!(
            "\t(gr_line\n\t\t(start {x1} {y1})\n\t\t(end {x2} {y2})\n\t\t\
             (stroke (width 0.05) (type default))\n\t\t(layer \"Edge.Cuts\")\n\t)\n"
        )
    }

    fn rect_lines(x1: f64, y1: f64, x2: f64, y2: f64) -> String {
        [
            gr_line(x1, y1, x2, y1),
            gr_line(x2, y1, x2, y2),
            gr_line(x2, y2, x1, y2),
            gr_line(x1, y2, x1, y1),
        ]
        .concat()
    }

    /// #130: an inner slot is a cutout, not part of the perimeter being
    /// resized, so it must survive.
    #[tokio::test]
    async fn resizing_keeps_an_inner_cutout() {
        let board = format!(
            "(kicad_pcb\n\t(version 20260206)\n{}{})",
            rect_lines(100.0, 100.0, 150.0, 140.0),
            rect_lines(120.0, 115.0, 130.0, 125.0),
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, &board).unwrap();
        let result = handle_set_board_size(
            &serde_json::json!({
                "board": path.to_str().unwrap(),
                "width": 60, "height": 45, "origin_x": 100, "origin_y": 100
            }),
            &ctx(),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{}", text_of_result(&result));
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(edge_cuts_lines(&after), 8, "{after}");
        for slot_side in [
            "(start 120 115)",
            "(start 130 115)",
            "(start 130 125)",
            "(start 120 125)",
        ] {
            assert!(
                after.contains(slot_side),
                "slot side {slot_side} lost: {after}"
            );
        }
        assert!(
            !after.contains("(end 150 100)"),
            "old outline survived: {after}"
        );
        assert!(
            after.contains("(end 160 100)"),
            "new outline missing: {after}"
        );
        let output: serde_json::Value = serde_json::from_str(&text_of_result(&result)).unwrap();
        assert_eq!(output["replaced_segments"], 4);
        assert_eq!(output["preserved_cutout_segments"], 4);
    }

    #[tokio::test]
    async fn non_positive_dimensions_are_rejected_untouched() {
        for (w, h) in [
            (serde_json::json!(-5), serde_json::json!(10)),
            (serde_json::json!(10), serde_json::json!(0)),
            (serde_json::json!(0), serde_json::json!(0)),
            // Positive but beyond KiCad's coordinate range.
            (serde_json::json!(1e308), serde_json::json!(10)),
            // Positive but below 1 nm, so it would round to a zero-width outline.
            (serde_json::json!(1e-7), serde_json::json!(10)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("board.kicad_pcb");
            std::fs::write(&path, BOARD_WITH_OUTLINE).unwrap();
            let result = handle_set_board_size(
                &serde_json::json!({ "board": path.to_str().unwrap(), "width": w, "height": h }),
                &ctx(),
            )
            .await
            .unwrap();
            assert!(result.is_error, "{w}x{h} accepted");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), BOARD_WITH_OUTLINE);
        }
    }

    /// Shrinking past a cutout would leave it outside or across the new
    /// outline, an invalid board reported as success.
    #[tokio::test]
    async fn a_resize_that_would_cut_through_a_cutout_refuses_untouched() {
        let board = format!(
            "(kicad_pcb\n\t(version 20260206)\n{}{})",
            rect_lines(100.0, 100.0, 150.0, 140.0),
            rect_lines(120.0, 115.0, 130.0, 125.0),
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, &board).unwrap();
        let result = handle_set_board_size(
            &serde_json::json!({
                "board": path.to_str().unwrap(),
                "width": 25, "height": 45, "origin_x": 100, "origin_y": 100
            }),
            &ctx(),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        assert!(text_of_result(&result).contains("cutout"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), board);
    }

    #[tokio::test]
    async fn an_edge_cuts_line_without_endpoints_refuses_untouched() {
        let board = "(kicad_pcb\n\t(version 20260206)\n\t(gr_line\n\t\t(start 0 0)\n\t\t\
                     (layer \"Edge.Cuts\")\n\t)\n)";
        let (result, after) = resize(board, 45.0, 30.0).await;
        assert!(result.is_error);
        assert_eq!(after, board);
    }

    /// The live-path classifier: a pad-typed `Any` must not be counted, a
    /// non-Edge.Cuts segment must not be deleted, and non-segment Edge.Cuts
    /// geometry is reported by kind (#244's type-URL rule applied here).
    #[test]
    fn partitioning_live_shapes_is_layer_and_type_exact() {
        use konnect_ipc::gen::kiapi;

        let edge_segment = builders::pack_any(
            &builders::board_segment("Edge.Cuts", 0.05, 0.0, 0.0, 20.0, 0.0).unwrap(),
            "kiapi.board.types.BoardGraphicShape",
        );
        let silk_segment = builders::pack_any(
            &builders::board_segment("F.SilkS", 0.12, 0.0, 0.0, 5.0, 0.0).unwrap(),
            "kiapi.board.types.BoardGraphicShape",
        );
        let mut arc = builders::board_segment("Edge.Cuts", 0.05, 0.0, 0.0, 1.0, 1.0).unwrap();
        arc.shape = Some(kiapi::common::types::GraphicShape {
            geometry: Some(kiapi::common::types::graphic_shape::Geometry::Arc(
                kiapi::common::types::GraphicArcAttributes::default(),
            )),
            ..arc.shape.unwrap_or_default()
        });
        let edge_arc = builders::pack_any(&arc, "kiapi.board.types.BoardGraphicShape");
        // A pad whose bytes would happily decode as a shape (#244).
        let pad = builders::pack_any(
            &kiapi::board::types::Pad::default(),
            "kiapi.board.types.Pad",
        );

        let mut no_ends = builders::board_segment("Edge.Cuts", 0.05, 0.0, 0.0, 1.0, 0.0).unwrap();
        no_ends.id = Some(kiapi::common::types::Kiid {
            value: "no-ends".into(),
        });
        if let Some(kiapi::common::types::graphic_shape::Geometry::Segment(seg)) =
            no_ends.shape.as_mut().and_then(|s| s.geometry.as_mut())
        {
            seg.start = None;
        }
        let no_ends = builders::pack_any(&no_ends, "kiapi.board.types.BoardGraphicShape");

        let (segments, other) =
            partition_edge_cuts_shapes(&[edge_segment, silk_segment, edge_arc, pad, no_ends]);
        // The builder sets no KIID, and a segment that cannot be deleted by id
        // must refuse rather than be silently left out of the outline.
        assert!(segments.is_empty());
        assert_eq!(
            other,
            vec!["segment without id", "arc", "segment without endpoints"]
        );
    }
}

/// `get_board_info` used to read only the file — the last save — while every
/// writer in this toolset acts on the board KiCad holds. On a board with
/// unsaved edits the two disagreed completely, most visibly as layer_count 0
/// and net_count 0 for a board KiCad was showing fully populated.
#[cfg(test)]
mod board_info_source_tests {
    use super::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
    use super::*;
    use konnect_ipc::gen::kiapi;

    /// A board saved before anything was placed on it: the empty stub the
    /// file-only reader kept reporting.
    const EMPTY_STUB: &str = "(kicad_pcb\n\t(version 20260206)\n\t(paper \"A3\")\n)\n";

    /// A KiCad holding `board` open with `layers` enabled, `copper` of them
    /// copper, and `nets` real nets — none of it saved to the file.
    ///
    /// The net list carries KiCad's unconnected pseudo-net (code 0, empty
    /// name) ahead of the real ones, because `GetNets` returns it and the
    /// count must not.
    fn spawn_kicad_holding(
        board: &std::path::Path,
        layers: usize,
        copper: u32,
        nets: usize,
    ) -> crate::test_support::MockIpcServer {
        spawn_kicad_holding_board(board, move |command| {
            if command.type_url.ends_with("GetTitleBlockInfo") {
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::types::TitleBlockInfo {
                        title: "Live title".to_string(),
                        revision: "B".to_string(),
                        comment3: "Live comment".to_string(),
                        ..Default::default()
                    },
                    "kiapi.common.types.TitleBlockInfo",
                ))
            } else if command.type_url.ends_with("GetBoardEnabledLayers") {
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::board::commands::BoardEnabledLayersResponse {
                        copper_layer_count: copper,
                        layers: (0..layers as i32).collect(),
                    },
                    "kiapi.board.commands.BoardEnabledLayersResponse",
                ))
            } else if command.type_url.ends_with("GetNets") {
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::board::commands::NetsResponse {
                        nets: std::iter::once(kiapi::board::types::Net {
                            code: Some(kiapi::board::types::NetCode { value: 0 }),
                            name: String::new(),
                        })
                        .chain((1..=nets).map(|index| kiapi::board::types::Net {
                            code: Some(kiapi::board::types::NetCode {
                                value: index as i32,
                            }),
                            name: format!("N{index}"),
                        }))
                        .collect(),
                    },
                    "kiapi.board.commands.NetsResponse",
                ))
            } else {
                None
            }
        })
    }

    async fn board_info(board: &std::path::Path, ctx: &ToolContext) -> serde_json::Value {
        let result = handle_get_board_info(&json!({ "board": board.to_str().unwrap() }), ctx)
            .await
            .expect("handler should succeed");
        assert!(!result.is_error, "{:?}", result.content);
        match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => serde_json::from_str(text).unwrap(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_live_board_is_reported_instead_of_the_last_save() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, EMPTY_STUB).unwrap();
        // Six copper layers among 27 enabled. Ids 3..26 are all `*.Cu`, so a
        // tally of layer names would say 24 — the response field says 6.
        let server = spawn_kicad_holding(&board, 27, 6, 99);

        let info = board_info(&board, &ctx_talking_to(server.address().to_string())).await;

        assert_eq!(info["source"], json!("ipc"));
        assert_eq!(info["layer_count"], json!(27));
        assert_eq!(info["copper_layer_count"], json!(6));
        // 99 real nets, not 100: GetNets also returned the pseudo-net.
        assert_eq!(info["net_count"], json!(99));
        assert_eq!(info["title"], json!("Live title"));
        assert_eq!(info["revision"], json!("B"));
        assert_eq!(info["comment3"], json!("Live comment"));
        assert_eq!(info["comment1"], json!(""));
        // Page size has no IPC equivalent, so it stays a file reading.
        assert_eq!(info["paper"], json!("A3"));
    }

    #[tokio::test]
    async fn an_offline_session_still_reads_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, EMPTY_STUB).unwrap();

        let info = board_info(&board, &ctx_talking_to(String::new())).await;

        assert_eq!(info["source"], json!("file"));
        assert_eq!(info["net_count"], json!(0));
        assert_eq!(info["paper"], json!("A3"));
    }

    /// The pseudo-net is the only net a freshly-created board has, and both
    /// paths have to call that zero. The file path is covered by
    /// `a_board_with_only_the_unconnected_pseudo_net_counts_zero`; this is the
    /// live half, which used to report 1.
    #[tokio::test]
    async fn a_live_board_with_only_the_pseudo_net_counts_zero() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, EMPTY_STUB).unwrap();
        let server = spawn_kicad_holding(&board, 2, 2, 0);

        let info = board_info(&board, &ctx_talking_to(server.address().to_string())).await;

        assert_eq!(info["source"], json!("ipc"));
        assert_eq!(info["net_count"], json!(0));
    }

    /// KiCad's API has no page settings, so paper comes from the file even on
    /// the live path — and when the file cannot be read there is no honest
    /// answer. Reporting A4 would invent a page size the board never stated.
    #[tokio::test]
    async fn an_unreadable_file_reports_no_paper_rather_than_a4() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, EMPTY_STUB).unwrap();
        let server = spawn_kicad_holding(&board, 2, 2, 3);
        std::fs::remove_file(&board).unwrap();

        let info = board_info(&board, &ctx_talking_to(server.address().to_string())).await;

        assert_eq!(info["source"], json!("ipc"));
        assert_eq!(info["paper"], serde_json::Value::Null);
        // The live half of the answer is unaffected by the missing file.
        assert_eq!(info["net_count"], json!(3));
    }
}
#[cfg(test)]
mod board_info_paper_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    /// Deliberately empty ipc_address: with_ipc fails fast against it, so the
    /// handler takes the file path this PR changes.
    fn test_ctx() -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    /// A board saved before anything was placed on it: the empty stub the
    /// file-only reader kept reporting.
    const EMPTY_STUB: &str = "(kicad_pcb\n\t(version 20260206)\n\t(paper \"A3\")\n)\n";

    async fn board_info(board: &std::path::Path, ctx: &ToolContext) -> serde_json::Value {
        let result = handle_get_board_info(&json!({ "board": board.to_str().unwrap() }), ctx)
            .await
            .expect("handler should succeed");
        assert!(!result.is_error, "{:?}", result.content);
        match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => serde_json::from_str(text).unwrap(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    /// A custom size is `(paper "User" W H)`: the name alone answers nothing,
    /// so the dimensions ride along. This is the defect in #219 — the response
    /// used to carry only the token "User".
    #[tokio::test]
    async fn a_user_paper_size_reports_its_dimensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(
            &board,
            "(kicad_pcb\n\t(version 20260206)\n\t(paper \"User\" 431.8 279.4)\n)\n",
        )
        .unwrap();

        let info = board_info(&board, &test_ctx()).await;

        assert_eq!(info["paper"], json!("User"));
        assert_eq!(
            info["paper_size_mm"],
            json!({"width": 431.8, "height": 279.4})
        );
    }

    /// A named size implies its dimensions, so `paper_size_mm` is null rather
    /// than a redundant copy of what every caller already knows about A3.
    #[tokio::test]
    async fn a_named_paper_size_reports_no_dimensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, EMPTY_STUB).unwrap();

        let info = board_info(&board, &test_ctx()).await;

        assert_eq!(info["paper"], json!("A3"));
        assert_eq!(info["paper_size_mm"], serde_json::Value::Null);
    }
}

/// One board read is one board lookup (#676).
///
/// `with_board_ipc_classified` resolves the requested board before it runs
/// its closure and hands the document over. A closure that calls
/// `find_open_board` itself instead would pay a second `GetOpenDocuments`,
/// each on its own socket, for a document it had already been given. The
/// count alone does not show which document the closure then addresses, so
/// the mock also records the document each board command names.
#[cfg(test)]
mod single_board_lookup_tests {
    use super::board_mock::ctx_talking_to;
    use super::*;
    use crate::test_support::MockIpcServer;
    use kiapi::common::types::DocumentSpecifier;
    use konnect_ipc::gen::kiapi;
    use prost::Message;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// Each board command the mock served, with the document it named.
    type NamedDocuments = Arc<Mutex<Vec<(&'static str, Option<DocumentSpecifier>)>>>;

    /// A KiCad holding `board`, counting how many times it is asked which
    /// documents are open and recording the document every board command
    /// names.
    fn spawn_kicad_counting_lookups(
        board: &Path,
        lookups: Arc<AtomicUsize>,
        named: NamedDocuments,
    ) -> MockIpcServer {
        let document = super::board_mock::board_document(&board.to_string_lossy());
        MockIpcServer::spawn("counting-lookups", move |request| {
            let command = request.message.expect("a command");
            let bytes = command.value.as_slice();
            let name = |command: &'static str, document: Option<DocumentSpecifier>| {
                named.lock().unwrap().push((command, document));
            };
            let body = if command.type_url.ends_with("GetOpenDocuments") {
                lookups.fetch_add(1, Ordering::Relaxed);
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetOpenDocumentsResponse {
                        documents: vec![document.clone()],
                    },
                    "kiapi.common.commands.GetOpenDocumentsResponse",
                ))
            } else if command.type_url.ends_with("GetTitleBlockInfo") {
                let request = kiapi::common::commands::GetTitleBlockInfo::decode(bytes).unwrap();
                name("GetTitleBlockInfo", request.document);
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::types::TitleBlockInfo {
                        title: "Counted".to_string(),
                        ..Default::default()
                    },
                    "kiapi.common.types.TitleBlockInfo",
                ))
            } else if command.type_url.ends_with("GetBoardEnabledLayers") {
                let request = kiapi::board::commands::GetBoardEnabledLayers::decode(bytes).unwrap();
                name("GetBoardEnabledLayers", request.board);
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::board::commands::BoardEnabledLayersResponse {
                        layers: vec![
                            kiapi::board::types::BoardLayer::BlFCu as i32,
                            kiapi::board::types::BoardLayer::BlBCu as i32,
                        ],
                        copper_layer_count: 2,
                    },
                    "kiapi.board.commands.BoardEnabledLayersResponse",
                ))
            } else if command.type_url.ends_with("GetNets") {
                let request = kiapi::board::commands::GetNets::decode(bytes).unwrap();
                name("GetNets", request.board);
                Some(konnect_ipc::builders::pack_any(
                    &kiapi::board::commands::NetsResponse {
                        nets: vec![kiapi::board::types::Net {
                            code: Some(kiapi::board::types::NetCode { value: 1 }),
                            name: "GND".to_string(),
                        }],
                    },
                    "kiapi.board.commands.NetsResponse",
                ))
            } else {
                None
            };
            kiapi::common::ApiResponse {
                status: Some(kiapi::common::ApiResponseStatus {
                    status: kiapi::common::ApiStatusCode::AsOk as i32,
                    error_message: String::new(),
                }),
                header: None,
                message: body,
            }
        })
    }

    #[tokio::test]
    async fn get_board_info_asks_which_board_once() {
        let directory = tempfile::tempdir().unwrap();
        let board = directory.path().join("counted.kicad_pcb");
        std::fs::write(
            &board,
            "(kicad_pcb (version 20241229) (generator \"pcbnew\"))",
        )
        .unwrap();
        let lookups = Arc::new(AtomicUsize::new(0));
        let named = NamedDocuments::default();
        let server = spawn_kicad_counting_lookups(&board, lookups.clone(), named.clone());
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_get_board_info(
            &serde_json::json!({ "board": board.to_string_lossy() }),
            &ctx,
        )
        .await
        .expect("a board KiCad holds is answered over IPC");

        let body: serde_json::Value = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => {
                serde_json::from_str(text).unwrap()
            }
            other => panic!("expected text content, got {other:?}"),
        };
        assert_eq!(body["source"], "ipc", "{body}");
        assert_eq!(body["title"], "Counted", "{body}");
        assert_eq!(
            lookups.load(Ordering::Relaxed),
            1,
            "the document the binding step resolved is handed to the closure, \
             so nothing asks KiCad for it a second time"
        );
        // One lookup is only right if the closure then addresses the document
        // that lookup returned, not a blank or different one.
        let resolved = super::board_mock::board_document(&board.to_string_lossy());
        assert_eq!(
            *named.lock().unwrap(),
            [
                ("GetTitleBlockInfo", Some(resolved.clone())),
                ("GetBoardEnabledLayers", Some(resolved.clone())),
                ("GetNets", Some(resolved)),
            ],
            "every board command names the document GetOpenDocuments returned"
        );
    }
}

#[cfg(test)]
mod string_safety_tests {
    use super::*;
    #[test]
    fn graphic_strings_roundtrip() {
        let value = "a\"b\\c";
        for block in [
            format_gr_line(0., 0., 1., 1., value, 0.1),
            format_gr_arc((0., 0.), (1., 1.), (2., 0.), value, 0.1),
            format_gr_text(value, 0., 0., 0., value, 1., false),
            format_gr_poly(&[(0., 0.), (1., 0.), (0., 1.)], value),
        ] {
            let tree = parse_sexp(block.trim()).unwrap();
            assert_eq!(tree.find_str("layer"), Some(value));
            if tree.head() == Some("gr_text") {
                assert_eq!(tree.get(1).and_then(|v| v.as_str()), Some(value));
            }
        }
    }
    #[tokio::test]
    async fn board_text_canonicalizes_alias_and_preserves_quoted_text() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb (version 20260101))").unwrap();
        let ctx = super::board_mock::ctx_talking_to(String::new());
        let text = "a\"b\\c";
        let result = handle_add_board_text(
            &json!({"board":board,"text":text,"x":1.,"y":2.,"layer":"F.Silkscreen"}),
            &ctx,
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{:?}", result.content);
        let content = std::fs::read_to_string(&board).unwrap();
        let tree = parse_sexp(&content).unwrap();
        let item = tree.find("gr_text").unwrap();
        assert_eq!(item.find_str("layer"), Some("F.SilkS"));
        assert_eq!(item.get(1).and_then(SexpNode::as_str), Some(text));
    }

    #[test]
    fn malformed_optional_layer_is_not_defaulted() {
        for value in [json!(null), json!(10), json!([]), json!({})] {
            assert!(graphic_layer_argument(&json!({"layer": value})).is_err());
        }
        assert_eq!(graphic_layer_argument(&json!({})).unwrap(), "F.SilkS");
    }

    #[tokio::test]
    async fn invalid_graphic_layers_refused_before_ipc_or_file_read() {
        let ctx = super::board_mock::ctx_talking_to(String::new());
        let invalid = "a\"b\\c";
        let args = json!({"board":"/missing/board.kicad_pcb","svg":"/missing/logo.svg","text":"text","x":1.,"y":2.,"width_mm":10.,"net_name":"GND","layer":invalid,"points":[{"x":0.,"y":0.},{"x":1.,"y":0.},{"x":0.,"y":1.}]});
        for result in [
            handle_add_board_text(&args, &ctx).await,
            add_zone_impl(&args, &ctx).await,
            handle_import_svg_logo(&args, &ctx).await,
        ] {
            let result =
                result.expect("invalid layer must be a structured refusal, before file access");
            assert!(result.is_error);
        }
    }
}

#[cfg(test)]
mod layer_type_input_tests {
    use super::*;
    #[tokio::test]
    async fn invalid_layer_types_refuse_before_reading_or_writing_board() {
        let ctx = ToolContext::new(
            Default::default(),
            std::sync::Arc::new(crate::router::ToolRouter::new()),
        );
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("absent.kicad_pcb");
        for kind in [
            json!("signal) (foo bar"),
            json!("unknown"),
            json!(null),
            json!(2),
            json!([]),
        ] {
            let result = handle_add_layer(
                &json!({"board":path,"layer_name":"In1.Cu","layer_type":kind}),
                &ctx,
            )
            .await
            .expect("validation must happen before absent board read");
            assert!(result.is_error);
            let body = serde_json::to_value(&result).unwrap();
            assert!(body.to_string().contains("invalid_argument"));
            assert!(!path.exists());
        }
    }
}

#[cfg(test)]
mod coordinate_review_extents_tests {
    use super::*;

    fn response(bounds: Option<konnect_sexp::bounds::Bbox>) -> serde_json::Value {
        let result = board_extents_body(
            bounds,
            BoardExtentsCounts {
                item_count: 0,
                measured: json!({}),
                unmeasured: json!({}),
                unavailable: Vec::new(),
                skipped: 0,
                shared_kiids: 0,
            },
            "file",
            "saved_board_file",
            json!({}),
        );
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected JSON text")
        };
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn coordinate_review_mm_extents_round_before_json_and_preserve_null() {
        let body = response(Some((0.0, 0.0, 50.8 * 1.075, 167.64 - 5.08)));
        assert_eq!(body["x_max"], 54.61);
        assert_eq!(body["y_max"], 162.56);
        assert_eq!(body["width"], 54.61);
        assert_eq!(body["height"], 162.56);
        let absent = response(None);
        for field in ["x_min", "y_min", "x_max", "y_max", "width", "height"] {
            assert!(absent[field].is_null(), "{absent}");
        }
    }
}

#[cfg(test)]
mod board_boundary_contract_tests {
    use super::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
    use super::*;
    use konnect_ipc::gen::kiapi;

    fn text(result: &CallToolResult) -> &str {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("text response required");
        };
        text
    }

    #[tokio::test]
    async fn pcb_fidelity3_noncanonical_layer_names_refuse_without_changing_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (layers (0 \"F.Cu\" signal) (31 \"B.Cu\" signal)))";
        std::fs::write(&board, source).unwrap();
        let result = handle_add_layer(
            &json!({"board":board,"layer_name":"Custom.Cu","layer_type":"signal"}),
            &ctx_talking_to(String::new()),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        assert!(text(&result).contains("not a KiCAD layer name"));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), source);
    }

    #[tokio::test]
    async fn pcb_fidelity3_live_outline_replacement_refuses_a_nonsegment_outline_before_mutation() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (version 20240108))";
        std::fs::write(&board, source).unwrap();
        let writes = Arc::new(AtomicUsize::new(0));
        let observed = writes.clone();
        let server = spawn_kicad_holding_board(&board, move |command| {
            if command.type_url.ends_with("GetItems") {
                let shape =
                    builders::board_rectangle("Edge.Cuts", 0.05, 0.0, 0.0, 10.0, 10.0, false)
                        .unwrap();
                Some(builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items: vec![builders::pack_any(
                            &shape,
                            "kiapi.board.types.BoardGraphicShape",
                        )],
                        ..Default::default()
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ))
            } else {
                observed.fetch_add(1, Ordering::SeqCst);
                None
            }
        });
        let result = handle_set_board_size(
            &json!({"board":board,"width":20.0,"height":30.0}),
            &ctx_talking_to(server.address().to_string()),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        assert!(text(&result).contains("rectangle"));
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_to_string(&board).unwrap(), source);
    }

    /// #130: a live resize that would cut through a kept cutout refuses before
    /// any commit, and does not fall back to editing the file.
    #[tokio::test]
    async fn live_resize_through_a_cutout_refuses_before_mutation() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (version 20240108))";
        std::fs::write(&board, source).unwrap();
        let items: Vec<prost_types::Any> = [
            ("edge-a", (0.0, 0.0, 10.0, 0.0)),
            ("edge-b", (10.0, 0.0, 10.0, 10.0)),
            ("edge-c", (10.0, 10.0, 0.0, 10.0)),
            ("edge-d", (0.0, 10.0, 0.0, 0.0)),
            ("slot-a", (2.0, 2.0, 4.0, 2.0)),
            ("slot-b", (4.0, 2.0, 4.0, 3.0)),
            ("slot-c", (4.0, 3.0, 2.0, 3.0)),
            ("slot-d", (2.0, 3.0, 2.0, 2.0)),
        ]
        .into_iter()
        .map(|(id, (x1, y1, x2, y2))| {
            let mut shape = builders::board_segment("Edge.Cuts", 0.05, x1, y1, x2, y2).unwrap();
            shape.id = Some(kiapi::common::types::Kiid { value: id.into() });
            builders::pack_any(&shape, "kiapi.board.types.BoardGraphicShape")
        })
        .collect();
        let writes = Arc::new(AtomicUsize::new(0));
        let observed = writes.clone();
        let server = spawn_kicad_holding_board(&board, move |command| {
            if command.type_url.ends_with("GetItems") {
                Some(builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items: items.clone(),
                        ..Default::default()
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ))
            } else {
                observed.fetch_add(1, Ordering::SeqCst);
                None
            }
        });
        let result = handle_set_board_size(
            &json!({"board":board,"width":3.0,"height":10.0}),
            &ctx_talking_to(server.address().to_string()),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        assert!(text(&result).contains("cutout"), "{}", text(&result));
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_to_string(&board).unwrap(), source);
    }

    #[tokio::test]
    async fn pcb_fidelity3_project_mounting_hole_library_preserves_its_fields_and_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb (version 20240108))").unwrap();
        let pretty = dir.path().join("MountingHole.pretty");
        std::fs::create_dir(&pretty).unwrap();
        // A project library fixture, with a marker proving that exact source was used.
        let library = r#"(footprint "MountingHole_3.2mm_M3" (layer "F.Cu")
            (property "Reference" "REF**" (at 0 -3) (layer "F.SilkS"))
            (property "Value" "MountingHole" (at 0 3) (layer "F.Fab"))
            (property "ProjectMarker" "preserve me" (at 1 2) (layer "Cmts.User"))
            (fp_circle (center 0 0) (end 2 0) (stroke (width 0.1) (type solid)) (fill none) (layer "F.CrtYd"))
            (pad "" np_thru_hole circle (at 0 0) (size 3.2 3.2) (drill 3.2) (layers "*.Cu" "*.Mask")))"#;
        std::fs::write(pretty.join("MountingHole_3.2mm_M3.kicad_mod"), library).unwrap();
        std::fs::write(dir.path().join("fp-lib-table"),"(fp_lib_table\n (lib (name \"MountingHole\") (type \"KiCad\") (uri \"${KIPRJMOD}/MountingHole.pretty\") (options \"\") (descr \"\")))").unwrap();
        let result = handle_add_mounting_hole(
            &json!({"board":board,"x":5.0,"y":6.0,"reference":"H1"}),
            &ctx_talking_to(String::new()),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{}", text(&result));
        let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
        assert_eq!(body["geometry"], "library");
        let saved = std::fs::read_to_string(&board).unwrap();
        assert!(saved.contains("preserve me"));
        assert!(saved.contains("(fp_circle"));
        assert!(saved.contains("(drill 3.2)"));
    }

    #[tokio::test]
    async fn pcb_final_live_size_replaces_only_named_edge_segments_in_one_commit() {
        use prost::Message;
        use std::sync::{Arc, Mutex};
        let directory = tempfile::tempdir().unwrap();
        let board = directory.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (version 20240108))";
        std::fs::write(&board, source).unwrap();
        let mut items = Vec::new();
        // #130: a 10x10 outline with a slot inside; only the outline goes.
        for (id, layer, (x1, y1, x2, y2)) in [
            ("edge-a", "Edge.Cuts", (0.0, 0.0, 10.0, 0.0)),
            ("edge-b", "Edge.Cuts", (10.0, 0.0, 10.0, 10.0)),
            ("slot-a", "Edge.Cuts", (2.0, 2.0, 4.0, 2.0)),
            ("slot-b", "Edge.Cuts", (4.0, 2.0, 4.0, 3.0)),
            ("slot-c", "Edge.Cuts", (4.0, 3.0, 2.0, 3.0)),
            ("slot-d", "Edge.Cuts", (2.0, 3.0, 2.0, 2.0)),
            ("edge-c", "Edge.Cuts", (10.0, 10.0, 0.0, 10.0)),
            ("edge-d", "Edge.Cuts", (0.0, 10.0, 0.0, 0.0)),
            ("silk", "F.SilkS", (0.0, 0.0, 10.0, 0.0)),
        ] {
            let mut shape = builders::board_segment(layer, 0.05, x1, y1, x2, y2).unwrap();
            shape.id = Some(kiapi::common::types::Kiid { value: id.into() });
            items.push(builders::pack_any(
                &shape,
                "kiapi.board.types.BoardGraphicShape",
            ));
        }
        let capture = Arc::new(Mutex::new((
            Vec::<String>::new(),
            Vec::<String>::new(),
            Vec::<prost_types::Any>::new(),
        )));
        let captured = capture.clone();
        let server = spawn_kicad_holding_board(&board, move |command| {
            let mut capture = captured.lock().unwrap();
            if command.type_url.ends_with("GetItems") {
                Some(builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items: items.clone(),
                        ..Default::default()
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ))
            } else if command.type_url.ends_with("BeginCommit") {
                capture.0.push("begin".into());
                Some(builders::pack_any(
                    &kiapi::common::commands::BeginCommitResponse {
                        id: Some(kiapi::common::types::Kiid {
                            value: "outline-commit".into(),
                        }),
                    },
                    "kiapi.common.commands.BeginCommitResponse",
                ))
            } else if command.type_url.ends_with("DeleteItems") {
                capture.0.push("delete".into());
                let request =
                    kiapi::common::commands::DeleteItems::decode(command.value.as_slice()).unwrap();
                capture.1 = request.item_ids.iter().map(|id| id.value.clone()).collect();
                let deleted_items = request
                    .item_ids
                    .into_iter()
                    .map(|id| kiapi::common::commands::ItemDeletionResult {
                        id: Some(id),
                        status: kiapi::common::commands::ItemDeletionStatus::IdsOk as i32,
                    })
                    .collect();
                Some(builders::pack_any(
                    &kiapi::common::commands::DeleteItemsResponse {
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        deleted_items,
                        ..Default::default()
                    },
                    "kiapi.common.commands.DeleteItemsResponse",
                ))
            } else if command.type_url.ends_with("CreateItems") {
                capture.0.push("create".into());
                let request =
                    kiapi::common::commands::CreateItems::decode(command.value.as_slice()).unwrap();
                capture.2 = request.items.clone();
                let created_items = request
                    .items
                    .into_iter()
                    .map(|item| kiapi::common::commands::ItemCreationResult {
                        status: Some(kiapi::common::commands::ItemStatus {
                            code: kiapi::common::commands::ItemStatusCode::IscOk as i32,
                            error_message: String::new(),
                        }),
                        item: Some(item),
                    })
                    .collect();
                Some(builders::pack_any(
                    &kiapi::common::commands::CreateItemsResponse {
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        created_items,
                        ..Default::default()
                    },
                    "kiapi.common.commands.CreateItemsResponse",
                ))
            } else if command.type_url.ends_with("EndCommit") {
                capture.0.push("end".into());
                Some(builders::pack_any(
                    &kiapi::common::commands::EndCommitResponse {},
                    "kiapi.common.commands.EndCommitResponse",
                ))
            } else {
                None
            }
        });
        let result = handle_set_board_size(
            &json!({"board":board,"width":20.0,"height":30.0}),
            &ctx_talking_to(server.address().to_string()),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{}", text(&result));
        let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
        assert_eq!(body["source"], "ipc");
        assert_eq!(body["replaced_segments"], 4);
        assert_eq!(body["preserved_cutout_segments"], 4);
        let capture = capture.lock().unwrap();
        assert_eq!(capture.0, ["begin", "delete", "create", "end"]);
        assert_eq!(capture.1, ["edge-a", "edge-b", "edge-c", "edge-d"]);
        assert_eq!(capture.2.len(), 4);
        let shapes = capture
            .2
            .iter()
            .map(|item| {
                kiapi::board::types::BoardGraphicShape::decode(item.value.as_slice()).unwrap()
            })
            .collect::<Vec<_>>();
        assert!(shapes
            .iter()
            .all(|shape| shape.layer == kiapi::board::types::BoardLayer::BlEdgeCuts as i32));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), source);
    }

    #[test]
    fn rounded_outline_rejects_nonfinite_and_degenerate_dimensions() {
        for (coordinates, field) in [
            ([f64::NAN, 0.0, 10.0, 10.0, 1.0], "corner_radius"),
            ([0.0, 0.0, f64::INFINITY, 10.0, 1.0], "corner_radius"),
            ([0.0, 0.0, 0.0, 10.0, 1.0], "x2"),
            ([0.0, 0.0, 10.0, 0.0, 1.0], "y2"),
            ([0.0, 0.0, 10.0, 10.0, -1.0], "corner_radius"),
        ] {
            let [x1, y1, x2, y2, radius] = coordinates;
            assert_eq!(
                rounded_rectangle_outline(x1, y1, x2, y2, radius)
                    .unwrap_err()
                    .0,
                field
            );
        }
    }

    #[tokio::test]
    async fn a_zone_with_too_few_vertices_refuses_without_changing_the_board() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (version 20240108))";
        std::fs::write(&board, source).unwrap();
        let result = handle_add_zone(
            &json!({
                "board": board, "net_name": "GND", "layer": "F.Cu",
                "points": [{"x": 0.0, "y": 0.0}, {"x": 1.0, "y": 1.0}]
            }),
            &ctx_talking_to(String::new()),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        assert!(text(&result).contains("3"), "{}", text(&result));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), source);
    }

    #[tokio::test]
    async fn a_live_layer_list_reports_unavailable_saved_ids_and_types_without_inventing_them() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (version 20240108))";
        std::fs::write(&board, source).unwrap();
        let server = spawn_kicad_holding_board(&board, |command| {
            if command.type_url.ends_with("GetBoardEnabledLayers") {
                return Some(builders::pack_any(
                    &kiapi::board::commands::BoardEnabledLayersResponse {
                        copper_layer_count: 2,
                        layers: vec![
                            kiapi::board::types::BoardLayer::BlFCu as i32,
                            kiapi::board::types::BoardLayer::BlBCu as i32,
                        ],
                    },
                    "kiapi.board.commands.BoardEnabledLayersResponse",
                ));
            }
            None
        });
        let result = handle_get_layer_list(
            &json!({"board": board, "board_source": "live"}),
            &ctx_talking_to(server.address().to_string()),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{}", text(&result));
        let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
        assert_eq!(body["copper_layer_count"], 2);
        assert!(body["file_backed_fields_note"]
            .as_str()
            .unwrap()
            .contains("null"));
        for layer in body["layers"].as_array().unwrap() {
            assert!(layer["id"].is_null());
            assert!(layer["type"].is_null());
        }
        assert_eq!(std::fs::read_to_string(&board).unwrap(), source);
    }

    #[test]
    fn graphic_origin_uses_the_first_valid_defining_point() {
        for (source, expected) in [
            ("(gr_line (start invalid 1) (center 2 3))", Some((2.0, 3.0))),
            ("(gr_poly (pts (xy 4 5) (xy 8 9)))", Some((4.0, 5.0))),
            ("(gr_poly (pts (xy invalid 5)))", None),
            ("(gr_poly (pts))", None),
        ] {
            assert_eq!(block_origin(&parse_sexp(source).unwrap()), expected);
        }
    }
}

#[cfg(test)]
#[path = "add_layer_tests.rs"]
mod add_layer_tests;

#[cfg(test)]
#[path = "add_layer_stackup_tests.rs"]
mod add_layer_stackup_tests;
