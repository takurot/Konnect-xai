//! `pcb_routing` toolset — traces, vias, copper pours, nets, netclasses, and diff pairs.
//!
//! Routing operations use the KiCad IPC API. Netclass tools use the saved
//! KiCad project. Some tools also support closed-board file edits.

use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;
use crate::tools::board_source::{self, BoardSource};
use crate::tools::{
    get_path, invalid_arg, require_f64, require_str, with_board_ipc_classified,
    with_bound_board_ipc_classified, BoardBinding, ToolContext, ToolDef,
};
use anyhow::Context;
use konnect_sexp::geometry::round6;
use konnect_sexp::writer::{apply_edits, write_atomic_if_unchanged, SexpEdit};
use prost::Message;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use super::cli;

macro_rules! ipc {
    ($ctx:expr, $args:expr, |$c:ident| $body:expr) => {
        ipc!($ctx, $args, |$c, _| $body)
    };
    // The closure also receives the document KiCad resolved for the board.
    ($ctx:expr, $args:expr, |$c:ident, $doc:pat_param| $body:expr) => {{
        let requested_board = get_path($args, "board")?;
        match with_bound_board_ipc_classified($ctx, &requested_board, move |$c, $doc| $body).await?
        {
            Ok(BoardBinding::Bound(v)) => v,
            Err(konnect_ipc::IpcFailure::Target { error, .. }) => {
                return Ok(crate::tools::ipc_target_error_result(&error))
            }
            Ok(BoardBinding::Unserved { message, .. }) => {
                return Ok(CallToolResult::error(format!(
                    "KiCAD must be running with the board loaded (IPC error: {message})"
                )))
            }
            Err(error) => {
                return Ok(CallToolResult::error(format!(
                    "KiCAD must be running with the board loaded (IPC error: {})",
                    error.message()
                )))
            }
        }
    }};
}

// ─── Tool definitions ─────────────────────────────────────────────────────────

pub fn tools() -> Vec<ToolDef> {
    vec![
        tool!(
            "add_net",
            "Idempotently add a net to the top-level net table of a pre-KiCad-10 board \
             (S-expression insert, no KiCAD IPC required). An existing name returns its \
             observed ID without writing. Fails on a KiCad 10 board, which has no net \
             table — there, name the net on copper (route_trace, add_via, add_copper_pour) \
             instead.",
            json!({
                "type": "object",
                "properties": {
                    "board":    { "type": "string" },
                    "net_name": { "type": "string" }
                },
                "required": ["board", "net_name"]
            }),
            |args, ctx| async move { handle_add_net(args, ctx).await }
        ),
        tool!(
            "route_trace",
            "Route a trace segment between two points on a copper layer.",
            json!({
                "type": "object",
                "properties": {
                    "board":    { "type": "string" },
                    "net_name": { "type": "string" },
                    "layer":    { "type": "string", "description": "Copper layer (e.g. 'F.Cu')" },
                    "x1": { "type": "number" }, "y1": { "type": "number" },
                    "x2": { "type": "number" }, "y2": { "type": "number" },
                    "width": { "type": "number", "default": 0.25 }
                },
                "required": ["board", "net_name", "layer", "x1", "y1", "x2", "y2"]
            }),
            |args, ctx| async move { handle_route_trace(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "route_pad_to_pad",
            "Route a direct trace between two pads of named components (L-bend routing).",
            json!({
                "type": "object",
                "properties": {
                    "board":       { "type": "string" },
                    "net_name":    { "type": "string" },
                    "ref1":        { "type": "string", "description": "First component reference" },
                    "pad1":        { "type": "string", "description": "First pad number" },
                    "ref2":        { "type": "string", "description": "Second component reference" },
                    "pad2":        { "type": "string", "description": "Second pad number" },
                    "layer":       { "type": "string", "default": "F.Cu" },
                    "width":       { "type": "number", "default": 0.25 }
                },
                "required": ["board", "net_name", "ref1", "pad1", "ref2", "pad2"]
            }),
            |args, ctx| async move { handle_route_pad_to_pad(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "add_via",
            "Add a through-hole via at a given position and assign it to a net.",
            json!({
                "type": "object",
                "properties": {
                    "board":     { "type": "string" },
                    "net_name":  { "type": "string" },
                    "x":         { "type": "number" },
                    "y":         { "type": "number" },
                    "drill":     { "type": "number", "description": "Drill diameter in mm", "default": 0.4 },
                    "pad_size":  { "type": "number", "description": "Via pad diameter in mm", "default": 0.8 }
                },
                "required": ["board", "net_name", "x", "y"]
            }),
            |args, ctx| async move { handle_add_via(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "plan_specctra_ses_import",
            "Validate a Freerouting Specctra SES against its revision-bound Konnect manifest and the exact live KiCad board. Returns every track and via that would be created; never mutates or saves the board.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Open source .kicad_pcb used for the DSN export" },
                    "ses_path": { "type": "string", "description": "Freerouting .ses result" },
                    "manifest_path": { "type": "string", "description": "Konnect reverse manifest written with the DSN" }
                },
                "required": ["board", "ses_path", "manifest_path"]
            }),
            |args, ctx| async move { handle_plan_specctra_ses_import(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "apply_specctra_ses",
            "Apply a fully validated Freerouting SES to the exact live KiCad board as one undo transaction, without saving over the source. Creates a new candidate .kicad_pcb, proves IPC read-back counts, and runs KiCad DRC before committing.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Open source .kicad_pcb used for the DSN export" },
                    "ses_path": { "type": "string", "description": "Freerouting .ses result" },
                    "manifest_path": { "type": "string", "description": "Konnect reverse manifest written with the DSN" },
                    "candidate_output_path": { "type": "string", "description": "New .kicad_pcb path. Existing files are never replaced." }
                },
                "required": ["board", "ses_path", "manifest_path", "candidate_output_path"]
            }),
            |args, ctx| async move { handle_apply_specctra_ses(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "add_copper_pour",
            "Alias of pcb_board's add_zone, kept for compatibility: identical arguments, \
             defaults and behaviour. Adds a copper fill zone polygon on a layer/net, trying \
             KiCAD IPC first and falling back to an S-expression file insert (with a warning) \
             only when no live KiCAD answers.",
            crate::tools::pcb_board::zone_schema(),
            |args, ctx| async move { handle_add_copper_pour(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "delete_trace",
            "Delete a trace segment identified by its UUID. Refuses UUIDs that are not observed trace segments on the requested board, then verifies the segment is absent before reporting success. Returns the observed preimage and postcondition.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string" },
                    "uuid":  { "type": "string", "description": "UUID of the track segment to delete" }
                },
                "required": ["board", "uuid"]
            }),
            |args, ctx| async move { handle_delete_trace(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "query_traces",
            "List straight trace segments on the board (not arcs or vias), optionally filtered \
             by exact net and/or layer name. Each result includes the track's UUID, which \
             delete_trace takes. Reads the board open in KiCad and falls back to the saved file \
             when no live KiCad holds it ('board_source' selects; 'source' and \
             'source_evidence' say which was read). From the file, 'uuid' is null for a segment \
             without one, and 'skipped_count' counts malformed segments left out.",
            json!({
                "type": "object",
                "properties": {
                    "board":    { "type": "string" },
                    "net_name": { "type": "string", "description": "Filter by net (optional)" },
                    "layer":    { "type": "string", "description": "Filter by layer (optional)" },
                    "board_source": board_source::board_source_schema()
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_query_traces(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "get_nets_list",
            "Return every net on the PCB with its name and net number, excluding KiCad's \
             unconnected pseudo-net. Reads the board open in KiCad and falls back to the saved \
             file when no live KiCad holds it ('board_source' selects; 'source' and \
             'source_evidence' say which was read). A KiCad 10 file stores no net numbers, so \
             'netcode' is null there.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string" },
                    "board_source": board_source::board_source_schema()
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_get_nets_list(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "modify_trace",
            "Modify a trace segment by deleting and re-adding it with new parameters.",
            json!({
                "type": "object",
                "properties": {
                    "board":     { "type": "string" },
                    "uuid":      { "type": "string" },
                    "net_name":  { "type": "string" },
                    "layer":     { "type": "string" },
                    "x1": { "type": "number" }, "y1": { "type": "number" },
                    "x2": { "type": "number" }, "y2": { "type": "number" },
                    "width":     { "type": "number", "default": 0.25 }
                },
                "required": ["board", "uuid", "net_name", "layer", "x1", "y1", "x2", "y2"]
            }),
            |args, ctx| async move { handle_modify_trace(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        super::routing_items::list_tool(),
        super::routing_edit::edit_tool(),
        tool!(
            "create_netclass",
            "Create or update a netclass in the project's design rules. Writes \
             net_settings in the sibling .kicad_pro (where KiCad keeps netclasses \
             since v7); the board file is never touched. Requires the project file \
             to exist. Refuses while KiCad holds the board or project lock, because KiCad's next \
             save rewrites the project file from its own copy. An update changes only \
             the settings you name. To see what a \
             class holds, call get_netclasses rather than this tool: naming a class \
             that does not exist here creates it with the defaults, so a call meant \
             as a look writes one instead — and its result is nearly \
             indistinguishable from a read of an existing class. The class \
             named 'Default' is special: it is written complete, because KiCad \
             replaces its own default with it and backfills every other class \
             from it. Calling this on an existing, incomplete 'Default' \
             repairs it in place without touching values already set.",
            json!({
                "type": "object",
                "properties": {
                    "board":        { "type": "string", "description": "Path to .kicad_pcb file; the sibling .kicad_pro is edited" },
                    "name":         { "type": "string", "description": "Netclass name (e.g. 'Power')" },
                    "clearance":    { "type": "number", "description": "Clearance in mm", "default": 0.2 },
                    "trace_width":  { "type": "number", "description": "Default trace width in mm", "default": 0.25 },
                    "via_drill":    { "type": "number", "description": "Via drill diameter in mm", "default": 0.4 },
                    "via_diameter": { "type": "number", "description": "Via pad diameter in mm", "default": 0.8 },
                    "diff_pair_width": { "type": "number", "description": "Differential pair trace width in mm" },
                    "diff_pair_gap": { "type": "number", "description": "Differential pair trace gap in mm" },
                    "diff_pair_via_gap": { "type": "number", "description": "Differential pair via gap in mm" }
                },
                "required": ["board", "name"]
            }),
            |args, ctx| async move { handle_create_netclass(args, ctx).await }
        ),
        tool!(
            "delete_netclass",
            "Delete a named non-Default netclass from the sibling .kicad_pro. Remove its project \
             pattern and saved label assignments. Remaining classes and their priority are preserved, \
             with KiCad's normal fallback rules. Does not edit schematic labels or \
             the PCB. Refuses while KiCad holds the board or project lock.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file; the sibling .kicad_pro is edited" },
                    "name": { "type": "string", "description": "Existing non-Default netclass name" }
                },
                "required": ["board", "name"]
            }),
            |args, ctx| async move { handle_delete_netclass(args, ctx).await }
        ),
        tool!(
            "get_netclasses",
            "Read every netclass in the project's design rules, with its settings, \
             its netclass_patterns and the board nets those patterns match. The \
             answer is mixed-source and says so in 'sources': definitions and \
             patterns always come from the sibling .kicad_pro, while the board nets \
             come from the board KiCad holds open where it can and from the saved \
             board file otherwise ('board_source' selects that); KiCad need not be \
             running. Call before create_netclass to see what a class holds — an \
             update changes only the values you name, and this is the only way to \
             see the rest. A net can match several classes: KiCad takes each \
             property from the highest-priority class that sets it (lower number = \
             higher priority) and falls back to Default. Settings are reported \
             resolved, with 'inherits' naming the ones a class takes from the \
             Default rather than setting itself. KiCad 10 leaves an omitted differential pair \
             via gap unset on named classes. 'missing_fields' on the \
             Default names settings nothing can resolve. 'orphan_patterns' \
             lists patterns naming a class that does not exist; \
             'unmatched_patterns' lists patterns whose class exists but which \
             fit no net on the board read (null when its nets are \
             unavailable).",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file; the sibling .kicad_pro is read" },
                    "board_source": board_source::board_source_schema()
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_get_netclasses(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LivePreferredWithFallback),
        tool!(
            "assign_net_to_class",
            "Assign a net to an existing netclass, as a netclass_patterns entry in \
             the sibling .kicad_pro. The class must already exist (create_netclass). \
             Reassigning moves the net's entry to the new class. Refuses while KiCad \
             holds the board or project lock, because KiCad's next save rewrites the project \
             file from its own copy.",
            json!({
                "type": "object",
                "properties": {
                    "board":     { "type": "string", "description": "Path to .kicad_pcb file; the sibling .kicad_pro is edited" },
                    "net_name":  { "type": "string", "description": "Net name to assign" },
                    "netclass":  { "type": "string", "description": "Netclass name to assign the net to" }
                },
                "required": ["board", "net_name", "netclass"]
            }),
            |args, ctx| async move { handle_assign_net_to_class(args, ctx).await }
        ),
        tool!(
            "route_differential_pair",
            "Route a differential pair (two parallel traces with a specified gap).",
            json!({
                "type": "object",
                "properties": {
                    "board":    { "type": "string" },
                    "net_pos":  { "type": "string", "description": "Positive net name" },
                    "net_neg":  { "type": "string", "description": "Negative net name" },
                    "layer":    { "type": "string", "default": "F.Cu" },
                    "x1": { "type": "number" }, "y1": { "type": "number" },
                    "x2": { "type": "number" }, "y2": { "type": "number" },
                    "width": { "type": "number", "default": 0.1 },
                    "gap":   { "type": "number", "description": "Gap between pair traces in mm", "default": 0.1 }
                },
                "required": ["board", "net_pos", "net_neg", "x1", "y1", "x2", "y2"]
            }),
            |args, ctx| async move { handle_route_diff_pair(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
    ]
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

async fn handle_add_net(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let net_name = match require_str(args, "net_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };

    let content = std::fs::read_to_string(&board_path)?;
    let tree = konnect_sexp::parse_sexp(&content)?;

    if board_is_kicad_10(&tree) {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::UnsupportedCapability {
                capability: "legacy_top_level_net_table".to_string(),
                kicad_version: Some("10".to_string()),
            },
            format!(
                "Cannot add net '{net_name}' to this board: it is in the KiCad 10 format, which has \
             no top-level net table. A net exists only by being named on an item — \
             (net \"{net_name}\") on a pad, segment, via or zone — so there is nothing for a \
             file-level insert to add, and appending a net node would report success while \
             KiCad discarded it on load. Create the net by naming it on copper instead: \
             edit_component with pad, net and create_net: true puts it on a pad, and \
             route_trace / add_via / add_copper_pour take a net_name. get_nets_list reads the live net list over IPC."
            ),
        ));
    }

    // Pre-KiCad-10: the top-level table is real, so an insert is meaningful.
    // The next id is one past the highest in use — not the number of "(net "
    // occurrences in the file, which counted every reference on every pad,
    // segment and zone and so collided with existing ids almost immediately.
    let declarations = tree
        .children()
        .into_iter()
        .flatten()
        .filter(|node| node.head() == Some("net"));
    let mut highest_id = 0_i64;
    for declaration in declarations {
        let Some(id) =
            konnect_sexp::net::net_id(declaration).and_then(|value| value.parse::<i64>().ok())
        else {
            continue;
        };
        highest_id = highest_id.max(id);
        if konnect_sexp::net::net_name(declaration) == Some(net_name.as_str()) {
            return Ok(CallToolResult::json(&json!({
                "net_id": id,
                "net_name": net_name,
                "created": false
            })));
        }
    }
    let net_id = highest_id.checked_add(1).context("net ID overflow")?;
    let escaped_name = net_name
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    // Insert before the last closing paren
    let close_pos = content.rfind(')').unwrap_or(content.len());
    let prefix = if content[..close_pos].ends_with(eol) {
        ""
    } else {
        eol
    };
    let net_sexp = format!("{prefix}\t(net {net_id} \"{escaped_name}\"){eol}");
    let new_content = apply_edits(content.clone(), vec![SexpEdit::insert(close_pos, net_sexp)]);
    write_atomic_if_unchanged(&board_path, &content, &new_content)?;

    Ok(CallToolResult::json(
        &json!({ "net_id": net_id, "net_name": net_name, "created": true }),
    ))
}

/// Whether a board is in the KiCad 10 format, where nets are implicit.
///
/// The detection (shape first, version fallback) moved to
/// [`konnect_sexp::net::names_nets_in_place`] so the write side (#192) shares
/// it; this wrapper keeps the call sites readable.
fn board_is_kicad_10(tree: &konnect_sexp::SexpNode) -> bool {
    konnect_sexp::net::names_nets_in_place(tree)
}

async fn handle_route_trace(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let net_name = match require_str(args, "net_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let layer = match require_str(args, "layer") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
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
    let width = args["width"].as_f64().unwrap_or(0.25);

    let net_ipc = net_name.clone();
    let layer_ipc = layer.clone();
    ipc!(ctx, args, |c| c
        .add_track(&net_ipc, &layer_ipc, width, x1, y1, x2, y2));
    Ok(CallToolResult::json(&json!({
        "net": net_name, "layer": layer, "width": width,
        "from": { "x": round6(x1), "y": round6(y1) }, "to": { "x": round6(x2), "y": round6(y2) }
    })))
}

async fn handle_route_pad_to_pad(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let net_name = match require_str(args, "net_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let ref1 = match require_str(args, "ref1") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let pad1 = match require_str(args, "pad1") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let ref2 = match require_str(args, "ref2") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let pad2 = match require_str(args, "pad2") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let layer = args["layer"].as_str().unwrap_or("F.Cu").to_string();
    let width = args["width"].as_f64().unwrap_or(0.25);

    // Both pads come from the board open in KiCad, the one the tracks are
    // written to. The saved file lags any unsaved move, including
    // move_component's own, and routing to it left a dangling track (#700).
    let (net_ipc, layer_ipc) = (net_name.clone(), layer.clone());
    let ends = [(ref1.clone(), pad1.clone()), (ref2.clone(), pad2.clone())];
    let routed = ipc!(ctx, args, |c, document| {
        let [(ref1, pad1), (ref2, pad2)] = &ends;
        let (x1, y1) = match get_live_pad(c, &document, ref1, pad1)? {
            Ok(at) => at,
            Err(message) => return Ok(Err(message)),
        };
        let (x2, y2) = match get_live_pad(c, &document, ref2, pad2)? {
            Ok(at) => at,
            Err(message) => return Ok(Err(message)),
        };
        let segments: &[_] = if (x1 - x2).abs() < 0.01 || (y1 - y2).abs() < 0.01 {
            // Already axis-aligned: single segment
            &[(x1, y1, x2, y2)]
        } else {
            // L-bend: horizontal then vertical
            &[(x1, y1, x2, y1), (x2, y1, x2, y2)]
        };
        c.add_tracks_in(document, &net_ipc, &layer_ipc, width, segments)?;
        Ok(Ok(((x1, y1), (x2, y2))))
    });
    let ((x1, y1), (x2, y2)) = match routed {
        Ok(ends) => ends,
        Err(message) => return Ok(CallToolResult::error(message)),
    };

    Ok(CallToolResult::json(&json!({
        "routed": true,
        "net": net_name, "layer": layer, "width": width,
        "from": { "ref": ref1, "pad": pad1, "x": round6(x1), "y": round6(y1) },
        "to":   { "ref": ref2, "pad": pad2, "x": round6(x2), "y": round6(y2) },
        "source": "ipc"
    })))
}

/// A pad's board position on the live board, or the tool error naming what
/// is missing from it.
fn get_live_pad(
    c: &konnect_ipc::client::KiCadIpcClient,
    document: &konnect_ipc::gen::kiapi::common::types::DocumentSpecifier,
    reference: &str,
    pad: &str,
) -> anyhow::Result<Result<(f64, f64), String>> {
    let Some(pads) = c.get_footprint_pads_in(document.clone(), reference)? else {
        return Ok(Err(format!(
            "Footprint '{reference}' not found on the board open in KiCad"
        )));
    };
    Ok(pads
        .iter()
        .find(|p| p.number == pad)
        .map(|p| (p.x, p.y))
        .ok_or_else(|| format!("Pad '{pad}' not found on '{reference}'")))
}

async fn handle_add_via(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let net_name = match require_str(args, "net_name") {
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
    let drill = args["drill"].as_f64().unwrap_or(0.4);
    let pad_size = args["pad_size"].as_f64().unwrap_or(0.8);

    let net_ipc = net_name.clone();
    ipc!(ctx, args, |c| c.add_via(&net_ipc, x, y, drill, pad_size));
    Ok(CallToolResult::json(
        &json!({ "net": net_name, "x": round6(x), "y": round6(y), "drill": drill, "pad_size": pad_size }),
    ))
}

fn extension_is(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
}

fn invalid_specctra_argument(name: &str, reason: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::InvalidArgument {
            field: name.to_string(),
            reason: reason.to_string(),
        },
        format!("Invalid '{name}': {reason}"),
    )
}

async fn read_specctra_inputs(
    args: &serde_json::Value,
) -> anyhow::Result<Result<(std::path::PathBuf, String, String), CallToolResult>> {
    let ses_path = get_path(args, "ses_path")?;
    let manifest_path = get_path(args, "manifest_path")?;
    if !extension_is(&ses_path, "ses") {
        return Ok(Err(invalid_specctra_argument(
            "ses_path",
            "must have the .ses extension",
        )));
    }
    if !manifest_path.is_file() {
        return Ok(Err(invalid_specctra_argument(
            "manifest_path",
            "must name an existing reverse-manifest JSON file",
        )));
    }
    let ses_source = tokio::fs::read_to_string(&ses_path).await?;
    let manifest_source = tokio::fs::read_to_string(&manifest_path).await?;
    Ok(Ok((ses_path, ses_source, manifest_source)))
}

/// The board minimum track width that KiCad DRC's `track_width` rule
/// enforces, as recorded in the board's saved project.
#[derive(Debug, Clone, serde::Serialize)]
struct TrackWidthBasis {
    min_track_width_mm: f64,
    source: std::path::PathBuf,
    setting: &'static str,
    scope: &'static str,
}

/// KiCad's IPC API exposes no board design rules (`BoardDesignRules` is an
/// empty message in KiCad 10), so the minimum is read from the saved project
/// beside the board. A missing or malformed value refuses the import rather
/// than letting an unknown minimum pass as "no minimum".
async fn board_track_width_basis(
    board: &Path,
    operation: &str,
) -> Result<TrackWidthBasis, CallToolResult> {
    let source = board.with_extension("kicad_pro");
    match super::design_review::saved_project_min_track_width(board).await {
        Ok(min_track_width_mm) => Ok(TrackWidthBasis {
            min_track_width_mm,
            source,
            setting: crate::specctra_ses::MIN_TRACK_WIDTH_SETTING,
            scope: "saved project; unsaved Board Setup edits in the live editor are not visible over IPC",
        }),
        Err(error) => {
            let reasons = vec![format!(
                "cannot determine the board minimum track width ({}): {error:#}; KiCad would fall back to a built-in default that its IPC API does not expose, so Konnect will not guess it; save the project in KiCad so {} records a numeric {}",
                crate::specctra_ses::MIN_TRACK_WIDTH_SETTING,
                source.display(),
                crate::specctra_ses::MIN_TRACK_WIDTH_SETTING,
            )];
            Err(CallToolResult::error_kind(
                ToolErrorKind::PlanBlocked {
                    operation: operation.to_string(),
                    reasons: reasons.clone(),
                },
                format!("{operation} refused: {}", reasons.join("; ")),
            ))
        }
    }
}

fn track_width_blocking_reasons(
    violations: &[crate::specctra_ses::TrackWidthViolation],
    basis: &TrackWidthBasis,
) -> Vec<String> {
    violations
        .iter()
        .map(|violation| {
            format!(
                "SES {} {} on net '{}' layer {} is {} mm wide, below the board minimum track width {} mm ({} in {})",
                violation.primitive,
                violation.index,
                violation.net_name,
                violation.layer,
                violation.width_mm,
                violation.min_track_width_mm,
                basis.setting,
                basis.source.display()
            )
        })
        .collect()
}

async fn handle_plan_specctra_ses_import(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    if !extension_is(&board, "kicad_pcb") {
        return Ok(invalid_specctra_argument(
            "board",
            "must have the .kicad_pcb extension",
        ));
    }
    let (_ses_path, ses_source, manifest_source) = match read_specctra_inputs(args).await? {
        Ok(inputs) => inputs,
        Err(error) => return Ok(error),
    };
    let board = board
        .canonicalize()
        .with_context(|| format!("resolve board {}", board.display()))?;
    let basis = match board_track_width_basis(&board, "plan_specctra_ses_import").await {
        Ok(basis) => basis,
        Err(refusal) => return Ok(refusal),
    };
    let board_for_ipc = board.clone();
    let result = with_board_ipc_classified(ctx, &board, move |client, document| {
        let before = client.save_document_to_string_in(document.clone())?;
        let plan = crate::specctra_ses::parse_import_plan(
            &board_for_ipc,
            &before,
            &manifest_source,
            &ses_source,
        )?;
        let after = client.save_document_to_string_in(document)?;
        if before != after {
            anyhow::bail!("KiCad board changed while the SES import was planned; retry from a stable editor revision");
        }
        Ok(plan)
    })
    .await?;
    match result {
        Ok(plan) => {
            let violations =
                crate::specctra_ses::track_width_violations(&plan, basis.min_track_width_mm);
            let blocking_reasons = track_width_blocking_reasons(&violations, &basis);
            let importable = violations.is_empty();
            Ok(CallToolResult::json(&json!({
                "success": importable,
                "importable": importable,
                "plan_status": if importable { "ready" } else { "blocked" },
                "blocking_reasons": blocking_reasons,
                "track_width_check": {
                    "status": if importable { "pass" } else { "blocked" },
                    "basis": basis,
                    "checked_tracks": plan.tracks.len(),
                    "checked_arcs": plan.arcs.len(),
                    "violations": violations
                },
                "method": "strict_dry_run",
                "board": board,
                "source_sha256": plan.source_sha256,
                "session_id": plan.session_id,
                "track_count": plan.tracks.len(),
                "arc_count": plan.arcs.len(),
                "via_count": plan.vias.len(),
                "preserved_locked_routing": {
                    "tracks": plan.locked_track_count,
                    "vias": plan.locked_via_count
                },
                "tracks": plan.tracks,
                "arcs": plan.arcs,
                "vias": plan.vias,
                "mutated": false
            })))
        }
        Err(failure) => {
            let reason = failure.message().to_string();
            Ok(CallToolResult::error_kind(
                ToolErrorKind::HandlerError {
                    reason: reason.clone(),
                },
                format!("Specctra SES import refused: {reason}"),
            ))
        }
    }
}

#[derive(Debug)]
enum ApplyOutcome {
    Applied(ApplyEvidence),
    TrackWidthBlocked(Vec<crate::specctra_ses::TrackWidthViolation>),
}

#[derive(Debug)]
struct ApplyEvidence {
    source_sha256: String,
    session_id: String,
    track_count: usize,
    arc_count: usize,
    via_count: usize,
    created_count: usize,
    preserved_locked_track_count: usize,
    preserved_locked_via_count: usize,
    drc_violations: usize,
    drc_violations_by_rule: BTreeMap<String, usize>,
    unconnected_items: usize,
    schematic_parity_violations: usize,
}

fn created_route_item_ids(items: &[prost_types::Any]) -> anyhow::Result<Vec<String>> {
    use konnect_ipc::gen::kiapi::board::types::{Arc, Track, Via};

    let mut ids = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let id = if item.type_url.ends_with("kiapi.board.types.Track") {
            Track::decode(item.value.as_slice())?.id
        } else if item.type_url.ends_with("kiapi.board.types.Arc") {
            Arc::decode(item.value.as_slice())?.id
        } else if item.type_url.ends_with("kiapi.board.types.Via") {
            Via::decode(item.value.as_slice())?.id
        } else {
            anyhow::bail!(
                "KiCad returned unexpected created item type '{}' at index {index}",
                item.type_url
            );
        }
        .with_context(|| format!("KiCad returned created route item {index} without a KIID"))?
        .value;
        if id.is_empty() {
            anyhow::bail!("KiCad returned created route item {index} with an empty KIID");
        }
        ids.push(id);
    }
    if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
        anyhow::bail!("KiCad returned duplicate KIIDs for created route items");
    }
    Ok(ids)
}

async fn handle_apply_specctra_ses(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let candidate = get_path(args, "candidate_output_path")?;
    if !extension_is(&board, "kicad_pcb") {
        return Ok(invalid_specctra_argument(
            "board",
            "must have the .kicad_pcb extension",
        ));
    }
    if !extension_is(&candidate, "kicad_pcb") {
        return Ok(invalid_specctra_argument(
            "candidate_output_path",
            "must have the .kicad_pcb extension",
        ));
    }
    let drc_output = candidate.with_extension("drc.json");
    let conflicts = [&candidate, &drc_output]
        .into_iter()
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    if !conflicts.is_empty() {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::Conflict {
                paths: conflicts.clone(),
            },
            format!(
                "Specctra import is non-destructive; candidate or DRC output already exists: {}",
                conflicts.join(", ")
            ),
        ));
    }
    let (_ses_path, ses_source, manifest_source) = match read_specctra_inputs(args).await? {
        Ok(inputs) => inputs,
        Err(error) => return Ok(error),
    };
    let board = board
        .canonicalize()
        .with_context(|| format!("resolve board {}", board.display()))?;
    let basis = match board_track_width_basis(&board, "apply_specctra_ses").await {
        Ok(basis) => basis,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(parent) = candidate
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent).await?;
    }
    let min_track_width_mm = basis.min_track_width_mm;
    let board_for_ipc = board.clone();
    let candidate_for_ipc = candidate.clone();
    let drc_output_for_ipc = drc_output.clone();
    let cli_path = ctx.config.kicad_cli.clone();
    let runtime = tokio::runtime::Handle::current();

    let result = with_board_ipc_classified(ctx, &board, move |client, document| {
        let open_boards = client.get_open_board_paths()?;
        if open_boards.len() != 1 {
            anyhow::bail!(
                "atomic SES import requires exactly one PCB open in KiCad, got {} ({})",
                open_boards.len(),
                open_boards
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let before = client.save_document_to_string_in(document.clone())?;
        let plan = crate::specctra_ses::parse_import_plan(
            &board_for_ipc,
            &before,
            &manifest_source,
            &ses_source,
        )?;
        // Refuse before any IPC write or candidate file: KiCad DRC would flag
        // these as `track_width` only after the live board had been changed.
        let violations = crate::specctra_ses::track_width_violations(&plan, min_track_width_mm);
        if !violations.is_empty() {
            return Ok(ApplyOutcome::TrackWidthBlocked(violations));
        }

        use konnect_ipc::gen::kiapi::common::types::KiCadObjectType as ObjectType;
        let existing_tracks = client.get_items_in(document.clone(), ObjectType::KotPcbTrace)?;
        let existing_arcs = client.get_items_in(document.clone(), ObjectType::KotPcbArc)?;
        let existing_vias = client.get_items_in(document.clone(), ObjectType::KotPcbVia)?;
        if existing_tracks.len() != plan.locked_track_count
            || !existing_arcs.is_empty()
            || existing_vias.len() != plan.locked_via_count
        {
            anyhow::bail!(
                "live locked-routing inventory changed: manifest has {} track(s)/{} via(s), IPC read {} track(s)/{} arc(s)/{} via(s)",
                plan.locked_track_count,
                plan.locked_via_count,
                existing_tracks.len(),
                existing_arcs.len(),
                existing_vias.len()
            );
        }
        let net_codes = client
            .get_nets_in(document.clone())?
            .into_iter()
            .map(|net| (net.name, net.netcode))
            .collect::<BTreeMap<_, _>>();
        let mut items = Vec::with_capacity(plan.tracks.len() + plan.arcs.len() + plan.vias.len());
        for track in &plan.tracks {
            konnect_ipc::builders::try_layer_from_name(&track.layer)?;
            let net_code = *net_codes
                .get(&track.net_name)
                .with_context(|| format!("live board has no net '{}'", track.net_name))?;
            let item = konnect_ipc::builders::build_track(
                &track.net_name,
                net_code,
                &track.layer,
                track.width_mm,
                track.x1_mm,
                track.y1_mm,
                track.x2_mm,
                track.y2_mm,
            )?;
            items.push(konnect_ipc::builders::pack_any(
                &item,
                "kiapi.board.types.Track",
            ));
        }
        for arc in &plan.arcs {
            konnect_ipc::builders::try_layer_from_name(&arc.layer)?;
            let net_code = *net_codes
                .get(&arc.net_name)
                .with_context(|| format!("live board has no net '{}'", arc.net_name))?;
            let item = konnect_ipc::builders::build_track_arc(
                &arc.net_name, net_code, &arc.layer, arc.width_mm,
                arc.start_x_mm, arc.start_y_mm, arc.mid_x_mm, arc.mid_y_mm,
                arc.end_x_mm, arc.end_y_mm,
            )?;
            items.push(konnect_ipc::builders::pack_any(&item, "kiapi.board.types.Arc"));
        }
        for via in &plan.vias {
            let net_code = *net_codes
                .get(&via.net_name)
                .with_context(|| format!("live board has no net '{}'", via.net_name))?;
            let item = konnect_ipc::builders::build_via(
                &via.net_name,
                net_code,
                via.x_mm,
                via.y_mm,
                via.drill_mm,
                via.size_mm,
            )?;
            items.push(konnect_ipc::builders::pack_any(
                &item,
                "kiapi.board.types.Via",
            ));
        }
        let stable = client.save_document_to_string_in(document.clone())?;
        if stable != before {
            anyhow::bail!("KiCad board changed while route items were prepared; retry from a stable editor revision");
        }
        let expected_count = items.len();
        let created_ids = client.run_commit("Import Freerouting SES", |client| {
            let created = client.create_items_in_returning(document.clone(), items)?;
            if created.len() != expected_count {
                anyhow::bail!(
                    "KiCad returned {} created items for {} planned route primitives",
                    created.len(),
                    expected_count
                );
            }
            created_route_item_ids(&created)
        })?;

        // KiCad 10 publishes neither GetItems nor SaveDocumentToString changes
        // while a commit is open. End the single user-visible undo transaction,
        // then validate the exact live inventory and serialized candidate. If
        // any post-commit gate fails, delete only the KIIDs returned by
        // CreateItems in a compensating transaction and prove the original
        // serialized board was restored.
        let operation = (|| {
            let read_tracks = client.get_items_in(document.clone(), ObjectType::KotPcbTrace)?;
            let read_arcs = client.get_items_in(document.clone(), ObjectType::KotPcbArc)?;
            let read_vias = client.get_items_in(document.clone(), ObjectType::KotPcbVia)?;
            if read_tracks.len() != plan.locked_track_count + plan.tracks.len()
                || read_arcs.len() != plan.arcs.len()
                || read_vias.len() != plan.locked_via_count + plan.vias.len()
            {
                anyhow::bail!(
                    "post-commit IPC read-back mismatch: expected {} tracks/{} arcs/{} vias, read {} tracks/{} arcs/{} vias",
                    plan.locked_track_count + plan.tracks.len(),
                    plan.arcs.len(),
                    plan.locked_via_count + plan.vias.len(),
                    read_tracks.len(), read_arcs.len(), read_vias.len()
                );
            }
            let candidate_source = client.save_document_to_string_in(document.clone())?;
            konnect_sexp::write_new_atomic(&candidate_for_ipc, &candidate_source)
                .with_context(|| format!("create candidate {}", candidate_for_ipc.display()))?;
            let drc = runtime.block_on(cli::run_drc(&cli_path, &candidate_for_ipc, false))?;
            let parity_count = drc.schematic_parity.as_ref().map_or(0, Vec::len);
            Ok(ApplyEvidence {
                source_sha256: plan.source_sha256.clone(),
                session_id: plan.session_id.clone(),
                track_count: plan.tracks.len(),
                arc_count: plan.arcs.len(),
                via_count: plan.vias.len(),
                created_count: created_ids.len(),
                preserved_locked_track_count: plan.locked_track_count,
                preserved_locked_via_count: plan.locked_via_count,
                drc_violations: drc.violations.len(),
                drc_violations_by_rule: drc.violations.iter().fold(
                    BTreeMap::new(),
                    |mut counts, violation| {
                        *counts.entry(violation.rule.clone()).or_insert(0) += 1;
                        counts
                    },
                ),
                unconnected_items: drc.unconnected_items.as_ref().map_or(0, Vec::len),
                schematic_parity_violations: parity_count,
            })
        })();
        match operation {
            Ok(evidence) => Ok(ApplyOutcome::Applied(evidence)),
            Err(error) => {
                let rollback = client.run_commit("Rollback failed Freerouting SES import", |client| {
                    client.delete_items_in(document.clone(), created_ids.clone())
                });
                if let Err(rollback_error) = rollback {
                    anyhow::bail!(
                        "SES import failed ({error}); compensating deletion also failed ({rollback_error})"
                    );
                }
                let restored = client.save_document_to_string_in(document.clone())?;
                if restored != before {
                    anyhow::bail!(
                        "SES import failed ({error}); compensating deletion completed but the live board did not return to its exact pre-import serialization"
                    );
                }
                if candidate_for_ipc.exists() {
                    std::fs::remove_file(&candidate_for_ipc).with_context(|| {
                        format!(
                            "SES import failed ({error}); also failed to remove candidate {}",
                            candidate_for_ipc.display()
                        )
                    })?;
                }
                if drc_output_for_ipc.exists() {
                    std::fs::remove_file(&drc_output_for_ipc).with_context(|| {
                        format!(
                            "SES import failed ({error}); also failed to remove DRC output {}",
                            drc_output_for_ipc.display()
                        )
                    })?;
                }
                Err(error)
            }
        }
    })
    .await?;

    match result {
        Ok(ApplyOutcome::TrackWidthBlocked(violations)) => {
            let reasons = track_width_blocking_reasons(&violations, &basis);
            Ok(CallToolResult::error_kind(
                ToolErrorKind::PlanBlocked {
                    operation: "apply_specctra_ses".to_string(),
                    reasons: reasons.clone(),
                },
                format!(
                    "Specctra SES import refused before any board change: {}",
                    reasons.join("; ")
                ),
            ))
        }
        Ok(ApplyOutcome::Applied(evidence)) => Ok(CallToolResult::json(&json!({
            "success": true,
            "method": "strict_atomic_kicad_ipc_import",
            "board": board,
            "candidate_output_path": candidate,
            "source_overwritten": false,
            "undo_description": "Import Freerouting SES",
            "source_sha256": evidence.source_sha256,
            "session_id": evidence.session_id,
            "track_count": evidence.track_count,
            "arc_count": evidence.arc_count,
            "via_count": evidence.via_count,
            "created_count": evidence.created_count,
            "preserved_locked_routing": {
                "tracks": evidence.preserved_locked_track_count,
                "vias": evidence.preserved_locked_via_count
            },
            "ipc_readback": "exact_count_match",
            "track_width_check": {
                "status": "pass",
                "basis": basis,
                "violations": []
            },
            "drc": {
                "clean": evidence.drc_violations == 0
                    && evidence.unconnected_items == 0
                    && evidence.schematic_parity_violations == 0,
                "violations": evidence.drc_violations,
                "violations_by_rule": evidence.drc_violations_by_rule,
                "unconnected_items": evidence.unconnected_items,
                "schematic_parity_violations": evidence.schematic_parity_violations
            }
        }))),
        Err(failure) => {
            let reason = failure.message().to_string();
            Ok(CallToolResult::error_kind(
                ToolErrorKind::HandlerError {
                    reason: reason.clone(),
                },
                format!("Specctra SES import refused or rolled back: {reason}"),
            ))
        }
    }
}

/// `add_copper_pour` is an alias of `add_zone`; both build the same zone
/// through [`crate::tools::pcb_board::add_zone_impl`]. They were two
/// near-identical copies that had already drifted (different `min_width`
/// defaults, and the #192 net-lookup bug had to be fixed twice).
async fn handle_add_copper_pour(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    crate::tools::pcb_board::add_zone_impl(args, ctx).await
}

async fn handle_delete_trace(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let uuid = match require_str(args, "uuid") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };

    let board_ipc = board.clone();
    let uuid_ipc = uuid.clone();
    let deleted = match with_board_ipc_classified(ctx, &board, move |client, _| {
        client.delete_trace_segment_verified(&board_ipc, &uuid_ipc)
    })
    .await?
    {
        Ok(deleted) => deleted,
        Err(error) => {
            return Ok(CallToolResult::error(format!(
                "KiCAD must be running with the board loaded (IPC error: {})",
                error.message()
            )))
        }
    };

    let Some(trace) = deleted else {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::StaleTarget {
                target: uuid,
                reason: "the UUID is not an observed trace segment on the requested board"
                    .to_string(),
            },
            "The requested UUID is not a trace segment on the requested board. No board item was deleted.",
        ));
    };

    Ok(CallToolResult::json(&json!({
        "deleted_uuid": trace.uuid,
        "deleted_type": "trace_segment",
        "preimage": {
            "uuid": trace.uuid,
            "net": trace.net_name,
            "layer": trace.layer,
            "width": trace.width,
            "from": { "x": round6(trace.start.x), "y": round6(trace.start.y) },
            "to": { "x": round6(trace.end.x), "y": round6(trace.end.y) }
        },
        "postcondition": "absent_from_trace_readback"
    })))
}

#[cfg(test)]
mod delete_trace_tests {
    use super::*;
    use crate::tools::pcb_board::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
    use konnect_ipc::gen::kiapi;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn non_trace_and_missing_uuids_refuse_before_delete_items() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("target.kicad_pcb");
        let original = b"(kicad_pcb (version 20260206))";
        std::fs::write(&board, original).unwrap();
        let delete_count = Arc::new(Mutex::new(0usize));
        let delete_count_in_mock = delete_count.clone();
        let server = spawn_kicad_holding_board(&board, move |command| {
            if command.type_url.ends_with("GetItems") {
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items: vec![],
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ));
            }
            if command.type_url.ends_with("DeleteItems") {
                *delete_count_in_mock.lock().unwrap() += 1;
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::DeleteItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        deleted_items: vec![],
                    },
                    "kiapi.common.commands.DeleteItemsResponse",
                ));
            }
            None
        });

        let ctx = ctx_talking_to(server.address().to_string());
        for uuid in ["via-1", "zone-1", "graphic-1", "footprint-1", "missing-1"] {
            let result = handle_delete_trace(
                &json!({ "board": board.to_string_lossy(), "uuid": uuid }),
                &ctx,
            )
            .await
            .unwrap();

            assert!(result.is_error, "{uuid} unexpectedly succeeded");
            assert_eq!(
                crate::mcp::error::extract_error_kind(&result).as_deref(),
                Some("stale_target"),
                "wrong error for {uuid}"
            );
        }
        assert_eq!(*delete_count.lock().unwrap(), 0);
        assert_eq!(std::fs::read(&board).unwrap(), original);
    }

    #[tokio::test]
    async fn success_reports_the_observed_trace_and_verified_postcondition() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("target.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb (version 20260206))").unwrap();
        let deleted = Arc::new(Mutex::new(false));
        let deleted_in_mock = deleted.clone();
        let mut track =
            konnect_ipc::builders::build_track("GND", 7, "F.Cu", 0.4, 1.0, 2.0, 3.0, 4.0).unwrap();
        track.id = Some(kiapi::common::types::Kiid {
            value: "segment-1".to_string(),
        });
        let packed_track = konnect_ipc::builders::pack_any(&track, "kiapi.board.types.Track");
        let server = spawn_kicad_holding_board(&board, move |command| {
            if command.type_url.ends_with("GetItems") {
                let items = if *deleted_in_mock.lock().unwrap() {
                    vec![]
                } else {
                    vec![packed_track.clone()]
                };
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items,
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ));
            }
            if command.type_url.ends_with("DeleteItems") {
                *deleted_in_mock.lock().unwrap() = true;
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::DeleteItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        deleted_items: vec![],
                    },
                    "kiapi.common.commands.DeleteItemsResponse",
                ));
            }
            None
        });

        let result = handle_delete_trace(
            &json!({ "board": board.to_string_lossy(), "uuid": "segment-1" }),
            &ctx_talking_to(server.address().to_string()),
        )
        .await
        .unwrap();

        assert!(!result.is_error);
        let text = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text,
            other => panic!("expected text result, got {other:?}"),
        };
        let body: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["deleted_uuid"], json!("segment-1"));
        assert_eq!(body["deleted_type"], json!("trace_segment"));
        assert_eq!(body["preimage"]["net"], json!("GND"));
        assert_eq!(body["preimage"]["layer"], json!("F.Cu"));
        assert_eq!(body["preimage"]["width"], json!(0.4));
        assert_eq!(body["preimage"]["from"], json!({ "x": 1.0, "y": 2.0 }));
        assert_eq!(body["preimage"]["to"], json!({ "x": 3.0, "y": 4.0 }));
        assert_eq!(body["postcondition"], json!("absent_from_trace_readback"));
    }
}

/// Attach `source` and the shared provenance keys to a routing read.
fn with_routing_provenance(
    mut body: serde_json::Value,
    domain: &str,
    live: bool,
    evidence: serde_json::Value,
) -> CallToolResult {
    let (legacy, origin) = if live {
        ("ipc", board_source::FROM_IPC)
    } else {
        ("file", board_source::FROM_SAVED_BOARD)
    };
    body["source"] = json!(legacy);
    board_source::provenance(&mut body, json!({ domain: origin }), evidence);
    CallToolResult::json(&body)
}

fn unreadable_saved_board(board: &Path, what: &str, reason: &str) -> CallToolResult {
    CallToolResult::error(format!(
        "The {what} could not be read from the saved board '{}': {reason}.",
        board.display()
    ))
}

/// The optional `net_name` / `layer` filters of `query_traces`.
pub(crate) fn trace_filters(
    args: &serde_json::Value,
) -> Result<(Option<String>, Option<String>), CallToolResult> {
    let filter = |field: &str| match args.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid_arg(field, "must be a string")),
    };
    Ok((filter("net_name")?, filter("layer")?))
}

async fn handle_query_traces(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };
    let (net, layer) = match trace_filters(args) {
        Ok(filters) => filters,
        Err(refusal) => return Ok(refusal),
    };

    let (live_net, live_layer) = (net.clone(), layer.clone());
    let observation = board_source::read_board(
        ctx,
        &board_path,
        source,
        "trace list",
        move |c, document| c.get_tracks_in(document, live_net.as_deref(), live_layer.as_deref()),
    )
    .await?;
    match observation {
        board_source::BoardRead::Refused(refusal) => Ok(refusal),
        board_source::BoardRead::Live(tracks) => {
            let items: Vec<serde_json::Value> = tracks
                .iter()
                .map(|t| {
                    json!({
                        "uuid": t.uuid,
                        "net": t.net_name, "layer": t.layer, "width": round6(t.width),
                        "x1": round6(t.start.x), "y1": round6(t.start.y),
                        "x2": round6(t.end.x),   "y2": round6(t.end.y)
                    })
                })
                .collect();
            Ok(with_routing_provenance(
                json!({ "count": items.len(), "traces": items }),
                "traces",
                true,
                board_source::live_evidence(),
            ))
        }
        board_source::BoardRead::Saved(why) => {
            let content = match konnect_sexp::writer::read_consistent(&board_path) {
                Ok(content) => content,
                Err(error) => {
                    return Ok(unreadable_saved_board(
                        &board_path,
                        "trace list",
                        &error.to_string(),
                    ))
                }
            };
            match super::pcb_saved_reads::saved_traces(&content, net.as_deref(), layer.as_deref()) {
                Ok((items, skipped)) => Ok(with_routing_provenance(
                    json!({ "count": items.len(), "traces": items, "skipped_count": skipped }),
                    "traces",
                    false,
                    why.evidence(),
                )),
                Err(reason) => Ok(unreadable_saved_board(&board_path, "trace list", &reason)),
            }
        }
    }
}

async fn handle_get_nets_list(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };
    let observation =
        board_source::read_board(ctx, &board_path, source, "net list", |c, document| {
            c.get_nets_in(document)
        })
        .await?;
    match observation {
        board_source::BoardRead::Refused(refusal) => Ok(refusal),
        board_source::BoardRead::Live(nets) => {
            // KiCad lists its unconnected pseudo-net under an empty name. It
            // is not a net a user has, and the saved-file reader omits it too.
            let items: Vec<serde_json::Value> = nets
                .iter()
                .filter(|n| !n.name.is_empty())
                .map(|n| json!({ "name": n.name, "netcode": n.netcode }))
                .collect();
            Ok(with_routing_provenance(
                json!({ "count": items.len(), "nets": items }),
                "nets",
                true,
                board_source::live_evidence(),
            ))
        }
        board_source::BoardRead::Saved(why) => {
            let content = match konnect_sexp::writer::read_consistent(&board_path) {
                Ok(content) => content,
                Err(error) => {
                    return Ok(unreadable_saved_board(
                        &board_path,
                        "net list",
                        &error.to_string(),
                    ))
                }
            };
            match super::pcb_saved_reads::saved_nets(&content) {
                Ok(nets) => {
                    let items: Vec<serde_json::Value> = nets
                        .iter()
                        .map(|(name, code)| json!({ "name": name, "netcode": code }))
                        .collect();
                    Ok(with_routing_provenance(
                        json!({ "count": items.len(), "nets": items }),
                        "nets",
                        false,
                        why.evidence(),
                    ))
                }
                Err(reason) => Ok(unreadable_saved_board(&board_path, "net list", &reason)),
            }
        }
    }
}

async fn handle_modify_trace(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let uuid = match require_str(args, "uuid") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let net_name = match require_str(args, "net_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let layer = match require_str(args, "layer") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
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
    let width = args["width"].as_f64().unwrap_or(0.25);

    let uuid_ipc = uuid.clone();
    let net_ipc = net_name.clone();
    let layer_ipc = layer.clone();
    ipc!(ctx, args, |c| {
        c.delete_track(&uuid_ipc)?;
        c.add_track(&net_ipc, &layer_ipc, width, x1, y1, x2, y2)
    });
    Ok(CallToolResult::json(&json!({
        "modified_uuid": uuid,
        "net": net_name, "layer": layer, "width": width,
        "from": { "x": round6(x1), "y": round6(y1) }, "to": { "x": round6(x2), "y": round6(y2) }
    })))
}

/// The sibling `<project>.kicad_pro`, which is where KiCad ≥ 7 keeps net
/// classes. The board file has no netclass container at all — the pre-#190
/// code inserted `(netclass …)` as a direct child of `(kicad_pcb`, a token
/// pcbnew's parser rejects, so the board no longer loaded.
fn project_settings_path(board_path: &std::path::Path) -> std::path::PathBuf {
    board_path.with_extension("kicad_pro")
}

/// Load the project JSON, refusing (rather than inventing a file KiCad never
/// reads) when it is absent.
fn load_project_settings(
    board_path: &std::path::Path,
) -> anyhow::Result<Result<(std::path::PathBuf, serde_json::Value, String), CallToolResult>> {
    let pro = project_settings_path(board_path);
    if !pro.exists() {
        return Ok(Err(CallToolResult::error(format!(
            "No project file at {} — net classes live in the .kicad_pro since KiCad 7, \
             and a class written anywhere else is never read. Create the project \
             (KiCad: File > Save a Copy, or place the board inside a project) and retry.",
            pro.display()
        ))));
    }
    let source = konnect_sexp::writer::read_consistent(&pro)?;
    let settings: serde_json::Value = serde_json::from_str(&source)
        .map_err(|e| anyhow::anyhow!("{} is not valid JSON: {e}", pro.display()))?;
    Ok(Ok((pro, settings, source)))
}

/// The netclass writers' guard. Saving the board in KiCad also rewrites the
/// project file from KiCad's own copy, so a netclass edit made here while it
/// holds the board is reported and then silently reverted (#791). It runs
/// before the read as well as the write: while KiCad holds the board, the
/// file can be older than what KiCad holds, so even an answer that changes
/// nothing would come from a stale copy.
async fn refuse_while_kicad_holds_the_board(
    ctx: &ToolContext,
    board_path: &std::path::Path,
) -> anyhow::Result<Option<CallToolResult>> {
    crate::tools::pcb_board::refuse_if_board_open_in_kicad(ctx, board_path, "netclass change").await
}

fn save_project_settings(
    pro: &std::path::Path,
    settings: &serde_json::Value,
    expected: &str,
) -> anyhow::Result<()> {
    // KiCad's own writer emits 2-space-indented JSON with alphabetical keys;
    // serde_json's pretty printer matches both, so the diff stays minimal.
    write_atomic_if_unchanged(
        pro,
        expected,
        &format!("{}\n", serde_json::to_string_pretty(settings)?),
    )?;
    Ok(())
}

/// The class every other class inherits from. `SetName` marks it on an exact
/// match (`netclass.h:96`), so casing matters.
const DEFAULT_CLASS_NAME: &str = "Default";

/// KiCad's own Default, field for field (`netclass.cpp:36-50`). Schematic
/// fields are mils, PCB fields mm.
///
/// A written Default replaces the one KiCad seeds rather than merging with it,
/// and nothing backfills it, so every key omitted here resolves from nothing.
/// Without `wire_width` that means no junction dots anywhere in the project,
/// silently (#326). See `docs/KICAD_NETCLASS_DEFAULTS.md`.
fn kicad_default_class() -> serde_json::Value {
    json!({
        // Ranks the Default last. A C++ int (`net_settings.cpp:69`), so not
        // widened past i32.
        "priority": i32::MAX,
        "schematic_color": "rgba(0, 0, 0, 0.000)",
        "pcb_color": "rgba(0, 0, 0, 0.000)",
        "tuning_profile": "",
        "wire_width": 6,
        "bus_width": 12,
        "line_style": 0,
        "clearance": 0.2,
        "track_width": 0.2,
        "via_diameter": 0.6,
        "via_drill": 0.3,
        "microvia_diameter": 0.3,
        "microvia_drill": 0.1,
        "diff_pair_width": 0.2,
        "diff_pair_gap": 0.25,
        "diff_pair_via_gap": 0.25
    })
}

/// KiCad backfills from Default, never into it. Repair only missing keys.
fn backfill_default_class(class: &mut serde_json::Value) -> Vec<String> {
    let seeded = kicad_default_class();
    let mut backfilled = Vec::new();
    for (key, value) in seeded.as_object().expect("KiCad's defaults are an object") {
        if class[key].is_null() {
            class[key] = value.clone();
            backfilled.push(key.clone());
        }
    }
    backfilled
}

async fn handle_create_netclass(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let name = match require_str(args, "name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    if let Some(refusal) = refuse_while_kicad_holds_the_board(ctx, &board_path).await? {
        return Ok(refusal);
    }
    // KiCad scales every field into signed 32-bit nanometres. Widths and via
    // sizes must be physical; clearances and gaps may be zero. Reject
    // out-of-domain values before touching the project.
    let mut requested = Vec::new();
    for (key, arg, default) in NETCLASS_FIELDS {
        let zero_allowed = matches!(key, "clearance" | "diff_pair_gap" | "diff_pair_via_gap");
        let value = match args.get(arg) {
            None => None,
            Some(_) => match require_f64(args, arg).map(round6) {
                Ok(value)
                    if value <= MAX_NETCLASS_MM
                        && (value > 0.0 || zero_allowed && value == 0.0) =>
                {
                    Some(value)
                }
                Ok(_) if zero_allowed => {
                    return Ok(invalid_arg(
                        arg,
                        &format!("must be within 0..={MAX_NETCLASS_MM} mm"),
                    ))
                }
                Ok(_) => {
                    return Ok(invalid_arg(
                        arg,
                        &format!("must be greater than 0 and at most {MAX_NETCLASS_MM} mm"),
                    ))
                }
                Err(error) => return Ok(error),
            },
        };
        requested.push((key, value, default));
    }
    // Only the Default must be complete. Every other class may stay sparse.
    let is_default = name == DEFAULT_CLASS_NAME;

    konnect_sexp::writer::ensure_kicad_design_document_is_closed(&project_settings_path(
        &board_path,
    ))?;
    let (pro, mut settings, source) = match load_project_settings(&board_path)? {
        Ok(v) => v,
        Err(refusal) => return Ok(refusal),
    };

    let net_settings = settings
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: top level is not a JSON object", pro.display()))?
        .entry("net_settings")
        .or_insert_with(
            || json!({ "classes": [], "meta": { "version": 5 }, "netclass_patterns": [] }),
        );
    let classes = net_settings
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: net_settings is not an object", pro.display()))?
        .entry("classes")
        .or_insert_with(|| json!([]));
    let classes = classes.as_array_mut().ok_or_else(|| {
        anyhow::anyhow!("{}: net_settings.classes is not an array", pro.display())
    })?;

    // KiCad keys classes by name; a second entry with the same name is
    // undefined in its dialog, so an existing class is updated in place.
    let mut changed = true;
    let mut backfilled: Vec<String> = Vec::new();
    let updated = if let Some(class) = classes.iter_mut().find(|c| c["name"] == json!(name)) {
        let before = class.clone();
        for &(key, value, _) in &requested {
            if let Some(value) = value {
                class[key] = json!(value);
            }
        }
        if is_default {
            backfilled = backfill_default_class(class);
        }
        changed = *class != before;
        true
    } else if is_default {
        // A partial write here erases KiCad's values rather than falling back
        // to them, so start from the full set.
        let mut class = kicad_default_class();
        class["name"] = json!(name);
        for &(key, value, _) in &requested {
            if let Some(value) = value {
                class[key] = json!(value);
            }
        }
        classes.push(class);
        false
    } else {
        // Sparse on purpose: a key omitted here resolves from the Default, so
        // writing the full set would sever that inheritance. -1 is what
        // KiCad's constructor gives every non-default class.
        let mut class = json!({ "name": name, "priority": -1 });
        for (key, value, default) in requested {
            if let Some(value) = value.or(default) {
                class[key] = json!(value);
            }
        }
        classes.push(class);
        false
    };
    // Report the class as it now stands rather than the arguments that came
    // in: on an update most of it was never named by the caller.
    let stored = classes
        .iter()
        .find(|c| c["name"] == json!(name))
        .cloned()
        .unwrap_or_else(|| json!({}));
    // Naming no value at all leaves the class exactly as it was, and so does
    // passing the values it already holds. Saving anyway would rewrite the
    // whole project file — the serialiser re-emits the document rather than
    // patching it — for a call that decided nothing.
    if changed {
        save_project_settings(&pro, &settings, &source)?;
    }

    let note = if backfilled.is_empty() {
        "Netclasses live in the project file; assign nets with assign_net_to_class. \
         KiCad reads the change on next project open."
            .to_string()
    } else {
        format!(
            "Repaired an incomplete Default netclass by adding {}. A Default missing \
             wire_width stops Eeschema placing junctions anywhere in the project; \
             reopen the project in KiCad to pick the change up. Netclasses live in the \
             project file; assign nets with assign_net_to_class.",
            backfilled.join(", ")
        )
    };
    Ok(CallToolResult::json(&json!({
        "created_netclass": name,
        "updated_existing": updated,
        "is_default": is_default,
        "clearance": stored["clearance"], "trace_width": stored["track_width"],
        "via_drill": stored["via_drill"], "via_diameter": stored["via_diameter"],
        "diff_pair_width": stored["diff_pair_width"], "diff_pair_gap": stored["diff_pair_gap"],
        "diff_pair_via_gap": stored["diff_pair_via_gap"],
        "file": pro.display().to_string(),
        "note": note
    })))
}

async fn handle_delete_netclass(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let name = match require_str(args, "name") {
        Ok(DEFAULT_CLASS_NAME) => {
            return Ok(invalid_arg(
                "name",
                "the Default netclass cannot be deleted",
            ))
        }
        Ok(name) => name,
        Err(error) => return Ok(error),
    };
    if let Some(refusal) = refuse_while_kicad_holds_the_board(ctx, &board).await? {
        return Ok(refusal);
    }
    konnect_sexp::writer::ensure_kicad_design_document_is_closed(&project_settings_path(&board))?;
    let (project, mut settings, source) = match load_project_settings(&board)? {
        Ok(loaded) => loaded,
        Err(refusal) => return Ok(refusal),
    };
    let unknown = || invalid_arg("name", &format!("netclass '{name}' does not exist"));
    let Some(net_settings) = settings.get_mut("net_settings") else {
        return Ok(unknown());
    };
    let Some(classes) = net_settings.get_mut("classes") else {
        return Ok(unknown());
    };
    let classes = classes
        .as_array_mut()
        .context("net_settings.classes must be an array")?;
    let previous_classes = classes.len();
    classes.retain(|class| class["name"].as_str() != Some(name));
    if classes.len() == previous_classes {
        return Ok(unknown());
    }

    // An explicit Default can be sparse in older files. Preserve its authored
    // values and restore only missing fields. An absent Default is KiCad's
    // complete seeded class, so no new class needs to be written for that case.
    let backfilled = classes
        .iter_mut()
        .find(|class| class["name"].as_str() == Some(DEFAULT_CLASS_NAME))
        .map(backfill_default_class)
        .unwrap_or_default();

    // Remove membership in the deleted class without rewriting it into
    // explicit Default patterns. A net can still match other class patterns,
    // or have other label assignments that take precedence for some fields.
    let mut removed_patterns = 0;
    if let Some(patterns) = net_settings
        .get_mut("netclass_patterns")
        .filter(|value| !value.is_null())
    {
        let patterns = patterns
            .as_array_mut()
            .context("net_settings.netclass_patterns must be an array")?;
        let previous_patterns = patterns.len();
        patterns.retain(|pattern| pattern["netclass"].as_str() != Some(name));
        removed_patterns = previous_patterns - patterns.len();
    }
    let mut removed_label_assignments = 0;
    if let Some(assignments) = net_settings
        .get_mut("netclass_assignments")
        .filter(|value| !value.is_null())
    {
        let assignments = assignments
            .as_object_mut()
            .context("net_settings.netclass_assignments must be an object")?;
        // Older project schemas store a single class string per net. Current
        // KiCad stores lists. Keep either shape for surviving assignments.
        assignments.retain(|_, value| {
            if let Some(classes) = value.as_array_mut() {
                let previous = classes.len();
                classes.retain(|class| class.as_str() != Some(name));
                let removed = previous - classes.len();
                removed_label_assignments += removed;
                removed == 0 || !classes.is_empty()
            } else if value.as_str() == Some(name) {
                removed_label_assignments += 1;
                false
            } else {
                true
            }
        });
    }

    save_project_settings(&project, &settings, &source)?;
    Ok(CallToolResult::json(&json!({
        "deleted_netclass": name,
        "removed_patterns": removed_patterns,
        "removed_label_assignments": removed_label_assignments,
        "backfilled_default_fields": backfilled,
        "file": project.display().to_string(),
    })))
}

/// KiCad's netclass patterns are wildcard expressions: `*` stands for any run
/// of characters including none, `?` for exactly one. A pattern carrying
/// neither is an exact name — which is the shape `assign_net_to_class` writes.
///
/// Iterative rather than recursive: a pattern is user data, and `*`-heavy input
/// makes the naive recursion blow the stack on names a real board can carry.
fn wildcard_matches(pattern: &str, name: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = name.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    // Where to resume if the current `*` turns out to have consumed too little.
    let (mut star, mut retry) = (None, 0usize);

    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            retry = t;
            p += 1;
        } else if let Some(s) = star {
            // Backtrack: let the last `*` swallow one more character.
            p = s + 1;
            retry += 1;
            t = retry;
        } else {
            return false;
        }
    }
    // Trailing `*`s may still match the empty rest.
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

const MAX_NETCLASS_MM: f64 = super::KICAD_BOARD_MAX_MM;

/// KiCad key, tool argument, and creation default for a named class.
/// Differential fields are absent unless explicitly set. KiCad inherits width
/// and gap, but does not inherit the via gap for named classes.
const NETCLASS_FIELDS: [(&str, &str, Option<f64>); 7] = [
    ("clearance", "clearance", Some(0.2)),
    ("track_width", "trace_width", Some(0.25)),
    ("via_drill", "via_drill", Some(0.4)),
    ("via_diameter", "via_diameter", Some(0.8)),
    ("diff_pair_width", "diff_pair_width", None),
    ("diff_pair_gap", "diff_pair_gap", None),
    ("diff_pair_via_gap", "diff_pair_via_gap", None),
];

/// Every distinct net the saved board names, sorted.
///
/// Read with `collect_net_keys`, not `find_all("net")` — KiCad 10 writes no
/// top-level net table at all, so a direct-children scan finds zero nets on
/// every current board and every pattern would match nothing.
fn saved_net_names(board_path: &std::path::Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(board_path)
        .map_err(|e| format!("board could not be read ({e})"))?;
    let tree =
        konnect_sexp::parse_sexp(&text).map_err(|e| format!("board could not be parsed ({e})"))?;
    let mut names: Vec<String> = konnect_sexp::net::collect_net_keys(&tree)
        .into_iter()
        .collect();
    names.sort();
    Ok(names)
}

async fn handle_get_netclasses(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let source = match BoardSource::from_args(args) {
        Ok(source) => source,
        Err(refusal) => return Ok(refusal),
    };
    let (pro, settings, _source) = match load_project_settings(&board_path)? {
        Ok(v) => v,
        Err(refusal) => return Ok(refusal),
    };

    let classes = settings["net_settings"]["classes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let patterns = settings["net_settings"]["netclass_patterns"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    // Only the board nets have two possible sources. Definitions and patterns
    // are project-file facts KiCad's IPC API has no complete equivalent for, so
    // they are read from `.kicad_pro` either way and reported as such.
    let observation =
        board_source::read_board(ctx, &board_path, source, "net list", |client, document| {
            client.get_nets_in(document)
        })
        .await?;
    let (net_names, nets_source, nets_note, evidence) = match observation {
        board_source::BoardRead::Refused(refusal) => return Ok(refusal),
        board_source::BoardRead::Live(nets) => {
            // KiCad reports the unconnected pseudo-net as an empty name. It is
            // not a net a user has, and the saved-file reader drops it too.
            let mut names: Vec<String> = nets
                .into_iter()
                .map(|net| net.name)
                .filter(|name| !name.is_empty())
                .collect();
            names.sort();
            names.dedup();
            (
                names,
                board_source::FROM_IPC,
                "live board in KiCad, read over its IPC API; unsaved edits are included"
                    .to_string(),
                board_source::live_evidence(),
            )
        }
        board_source::BoardRead::Saved(why) => {
            let (names, source, note) = match saved_net_names(&board_path) {
                Ok(names) => (
                    names,
                    board_source::FROM_SAVED_BOARD,
                    format!("board file as last saved. {}", why.detail()),
                ),
                Err(reason) => (
                    Vec::new(),
                    board_source::FROM_UNAVAILABLE,
                    format!("{reason}; nets unavailable. {}", why.detail()),
                ),
            };
            (names, source, note, why.evidence())
        }
    };
    // Without a readable board the nets are unknown, not absent: the patterns
    // below that fit none of them are reported as null rather than all of them.
    let nets_readable = nets_source != board_source::FROM_UNAVAILABLE;

    // What an omitted key resolves to. A Default in the file is the whole
    // fallback, holes included; KiCad's seeded one applies only when the file
    // has none.
    let seeded = kicad_default_class();
    let effective_default = classes
        .iter()
        .find(|c| c["name"] == json!(DEFAULT_CLASS_NAME))
        .cloned()
        .unwrap_or_else(|| seeded.clone());

    let mut out = Vec::new();
    for class in &classes {
        let name = class["name"].as_str().unwrap_or_default().to_string();
        // KiCad's own fallback class. Its clearance explains DRC results that
        // no explicit class accounts for, so it is reported, not filtered.
        let is_default = name == "Default";

        let mine: Vec<&serde_json::Value> = patterns
            .iter()
            .filter(|p| p["netclass"].as_str() == Some(name.as_str()))
            .collect();
        let pattern_strings: Vec<String> = mine
            .iter()
            .filter_map(|p| p["pattern"].as_str().map(String::from))
            .collect();

        let mut matched: Vec<String> = net_names
            .iter()
            .filter(|net| pattern_strings.iter().any(|pat| wildcard_matches(pat, net)))
            .cloned()
            .collect();
        matched.sort();
        matched.dedup();

        let mut entry = json!({
            "name": name,
            "is_default": is_default,
            "priority": class["priority"],
            "patterns": pattern_strings,
            "matched_nets": matched,
        });
        let mut inherits: Vec<&str> = Vec::new();
        for (key, api, _) in NETCLASS_FIELDS {
            let own = class.get(key).filter(|v| !v.is_null());
            entry[api] = match own {
                Some(value) => value.clone(),
                // KiCad 10 NET_SETTINGS::addMissingDefaults deliberately leaves
                // the via gap unset in an aggregate named class.
                None if !is_default && key != "diff_pair_via_gap" => {
                    let inherited = effective_default[key].clone();
                    if !inherited.is_null() {
                        inherits.push(api);
                    }
                    inherited
                }
                None => serde_json::Value::Null,
            };
        }
        entry["inherits"] = json!(inherits);

        // Nothing backfills the Default, so a key missing here is missing
        // project-wide — and KiCad reports none of it.
        if is_default {
            let missing: Vec<&str> = seeded
                .as_object()
                .expect("kicad_default_class builds an object")
                .keys()
                .filter(|key| class.get(*key).is_none_or(|v| v.is_null()))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                entry["note"] = json!(format!(
                    "Incomplete Default: KiCad resolves these from nothing. Repair with \
                     create_netclass(name=\"Default\")."
                ));
            }
            entry["missing_fields"] = json!(missing);
        }
        out.push(entry);
    }

    // A pattern naming a class that does not exist does nothing in KiCad, and
    // is invisible in its dialog. Surfacing it here is the whole point of a
    // read tool: it is the state assign_net_to_class refuses to create but a
    // hand-edited or third-party project file can still hold.
    let orphan_patterns: Vec<serde_json::Value> = patterns
        .iter()
        .filter(|p| {
            let target = p["netclass"].as_str().unwrap_or_default();
            !classes.iter().any(|c| c["name"] == json!(target))
        })
        .cloned()
        .collect();

    // A pattern whose class exists but fits no net on the board is just as
    // silent in KiCad: the class governs nothing, and the dialog shows the
    // pattern beside the others. It is the usual trace of a renamed net, a
    // pattern written for another board, or a glob that never fitted the
    // net's real name. Until now the caller had to subtract `matched_nets`
    // from `patterns` by hand, and a class with three patterns and five nets
    // does not even say which pattern is the idle one. Reported in the shape
    // of the file, like `orphan_patterns`; a pattern with no class is an
    // orphan, not unmatched, so each is listed once. Without a readable board
    // the answer is unknown, and the field says so with null rather than an
    // empty list that would claim every pattern matched.
    let unmatched_patterns: serde_json::Value = if nets_readable {
        json!(patterns
            .iter()
            .filter(|p| {
                let target = p["netclass"].as_str().unwrap_or_default();
                let class_exists = classes.iter().any(|c| c["name"] == json!(target));
                class_exists
                    && p["pattern"]
                        .as_str()
                        .is_some_and(|pat| !net_names.iter().any(|net| wildcard_matches(pat, net)))
            })
            .cloned()
            .collect::<Vec<_>>())
    } else {
        serde_json::Value::Null
    };

    // Netclass membership is many-to-many: KiCad forms an aggregate class per
    // net, taking each property from the highest-priority class that sets it,
    // with Default filling what is left. Naming one winning class per net
    // would be a fiction, so the mapping is reported as it is.
    let mut body = json!({
        "file": pro.display().to_string(),
        "count": out.len(),
        "netclasses": out,
        "nets_on_board": net_names.len(),
        "nets_source": nets_note,
        "orphan_patterns": orphan_patterns,
        "unmatched_patterns": unmatched_patterns,
        "note": "A net can match several classes; KiCad then takes each property from the \
                 highest-priority class that sets it and falls back to Default. Lower \
                 priority numbers rank higher.",
    });
    board_source::provenance(
        &mut body,
        json!({
            "definitions": board_source::FROM_PROJECT_FILE,
            "patterns": board_source::FROM_PROJECT_FILE,
            "board_nets": nets_source,
            "matched_nets": board_source::FROM_DERIVED,
            // Computed from `patterns` and `board_nets`, like `matched_nets` —
            // but a null here is not a computation from an empty list, so it
            // is named for what it is.
            "unmatched_patterns": if nets_readable {
                board_source::FROM_DERIVED
            } else {
                board_source::FROM_UNAVAILABLE
            },
        }),
        evidence,
    );
    Ok(CallToolResult::json(&body))
}

async fn handle_assign_net_to_class(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let net_name = match require_str(args, "net_name") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let netclass = match require_str(args, "netclass") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    if let Some(refusal) = refuse_while_kicad_holds_the_board(ctx, &board_path).await? {
        return Ok(refusal);
    }

    konnect_sexp::writer::ensure_kicad_design_document_is_closed(&project_settings_path(
        &board_path,
    ))?;
    let (pro, mut settings, source) = match load_project_settings(&board_path)? {
        Ok(v) => v,
        Err(refusal) => return Ok(refusal),
    };

    // The class must exist — a pattern naming an unknown class silently does
    // nothing in KiCad, which is exactly the failure shape #190 removed.
    let known: Vec<String> = settings["net_settings"]["classes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if !known.iter().any(|n| n == &netclass) {
        return Ok(CallToolResult::error(format!(
            "Netclass '{}' not found in {} — available: {}. Create it with create_netclass.",
            netclass,
            pro.display(),
            if known.is_empty() {
                "(none)".to_string()
            } else {
                known.join(", ")
            }
        )));
    }

    // Membership is a netclass_patterns entry; the exact net name is a valid
    // pattern. One pattern maps to one class, so a re-assignment moves the
    // entry rather than adding a competing one.
    let patterns = settings["net_settings"]
        .as_object_mut()
        .expect("checked above")
        .entry("netclass_patterns")
        .or_insert_with(|| json!([]));
    let patterns = patterns.as_array_mut().ok_or_else(|| {
        anyhow::anyhow!(
            "{}: net_settings.netclass_patterns is not an array",
            pro.display()
        )
    })?;

    let mut previous_class: Option<String> = None;
    if let Some(entry) = patterns
        .iter_mut()
        .find(|p| p["pattern"] == json!(net_name))
    {
        if entry["netclass"] == json!(netclass) {
            return Ok(CallToolResult::json(&json!({
                "already_assigned": true,
                "net_name": net_name,
                "netclass": netclass,
                "file": pro.display().to_string()
            })));
        }
        previous_class = entry["netclass"].as_str().map(String::from);
        entry["netclass"] = json!(netclass);
    } else {
        patterns.push(json!({ "netclass": netclass, "pattern": net_name }));
    }
    save_project_settings(&pro, &settings, &source)?;

    Ok(CallToolResult::json(&json!({
        "assigned": true,
        "net_name": net_name,
        "netclass": netclass,
        "previous_class": previous_class,
        "file": pro.display().to_string()
    })))
}

async fn handle_route_diff_pair(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let net_pos = match require_str(args, "net_pos") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let net_neg = match require_str(args, "net_neg") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let layer = args["layer"].as_str().unwrap_or("F.Cu").to_string();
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
    let width = match super::opt_positive_f64(args, "width")
        .and_then(|width| super::checked_board_mm(width.unwrap_or(0.1), "width"))
    {
        Ok(width) if width > 0.0 => width,
        Ok(_) => return Ok(invalid_arg("width", "must be at least 1 nm")),
        Err(error) => return Ok(error),
    };
    let gap = match args.get("gap") {
        None => 0.1,
        Some(_) => {
            match require_f64(args, "gap").and_then(|gap| super::checked_board_mm(gap, "gap")) {
                Ok(gap) if gap >= 0.0 => gap,
                Ok(_) => return Ok(invalid_arg("gap", "must not be negative")),
                Err(error) => return Ok(error),
            }
        }
    };
    let offset = (gap + width) / 2.0;

    // Route two parallel traces offset perpendicular to the direction
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt().max(1e-9);
    let perp_x = -dy / len * offset;
    let perp_y = dx / len * offset;
    for (field, base, delta) in [
        ("x1", x1, perp_x),
        ("y1", y1, perp_y),
        ("x2", x2, perp_x),
        ("y2", y2, perp_y),
    ] {
        for value in [base + delta, base - delta] {
            if let Err(error) = super::checked_board_mm(value, field) {
                return Ok(error);
            }
        }
    }

    let np_ipc = net_pos.clone();
    let nn_ipc = net_neg.clone();
    let layer_ipc = layer.clone();
    ipc!(ctx, args, |c| {
        c.add_track(
            &np_ipc,
            &layer_ipc,
            width,
            x1 + perp_x,
            y1 + perp_y,
            x2 + perp_x,
            y2 + perp_y,
        )?;
        c.add_track(
            &nn_ipc,
            &layer_ipc,
            width,
            x1 - perp_x,
            y1 - perp_y,
            x2 - perp_x,
            y2 - perp_y,
        )
    });

    Ok(CallToolResult::json(&json!({
        "net_pos": net_pos, "net_neg": net_neg,
        "layer": layer, "width": width, "gap": gap
    })))
}

/// Manual live acceptance gate for the final #337 undo boundary.
///
/// KiCad IPC can create a named commit but exposes no command that invokes the
/// editor's Undo action. This test therefore performs the complete import,
/// proves that routing appeared, and then waits for the operator to press
/// Ctrl+Z once in PCB Editor. It passes only when the exact pre-import IPC
/// snapshot returns. The UI action is test evidence; Konnect's runtime remains
/// IPC-only.
#[cfg(test)]
mod specctra_live_undo_test {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn response_json(result: &CallToolResult) -> serde_json::Value {
        match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => {
                serde_json::from_str(text).expect("handler returned JSON text")
            }
            other => panic!("expected text content, got {other:?}"),
        }
    }

    #[test]
    fn created_route_items_must_return_unique_kicad_ids() {
        use konnect_ipc::gen::kiapi::board::types::{Track, Via};
        use konnect_ipc::gen::kiapi::common::types::Kiid;

        let track = Track {
            id: Some(Kiid {
                value: "track-id".into(),
            }),
            ..Default::default()
        };
        let via = Via {
            id: Some(Kiid {
                value: "via-id".into(),
            }),
            ..Default::default()
        };
        let items = vec![
            konnect_ipc::builders::pack_any(&track, "kiapi.board.types.Track"),
            konnect_ipc::builders::pack_any(&via, "kiapi.board.types.Via"),
        ];
        assert_eq!(
            created_route_item_ids(&items).unwrap(),
            ["track-id", "via-id"]
        );

        let duplicate = vec![items[0].clone(), items[0].clone()];
        assert!(created_route_item_ids(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("duplicate"));
    }

    #[tokio::test]
    #[ignore = "requires a disposable locked fixture open in KiCad and one manual Ctrl+Z"]
    async fn one_undo_restores_the_exact_pre_import_board_snapshot() {
        let board = std::path::PathBuf::from(
            std::env::var_os("KONNECT_LIVE_SPECCTRA_BOARD")
                .expect("set KONNECT_LIVE_SPECCTRA_BOARD to the disposable open board"),
        )
        .canonicalize()
        .expect("resolve disposable board");
        let ipc_address = std::env::var("KICAD_API_SOCKET")
            .expect("set KICAD_API_SOCKET to the PCB Editor IPC endpoint");
        let kicad_cli = std::env::var("KICAD_CLI_PATH").unwrap_or_else(|_| "kicad-cli".into());
        let freerouting_jar = std::path::PathBuf::from(
            std::env::var_os("FREEROUTING_JAR").expect("set FREEROUTING_JAR"),
        );
        let client = konnect_ipc::KiCadIpcClient::new(&ipc_address);
        let document = client.find_open_board(&board).expect("find open board");
        let before = client
            .save_document_to_string_in(document.clone())
            .expect("capture board before import");
        let rules = client
            .get_effective_routing_rules_in(document.clone())
            .expect("capture routing rules");
        let export = crate::specctra::export_dsn(&board, &before, &rules)
            .expect("export locked-routing fixture");

        let temp = tempfile::tempdir().expect("create output directory");
        let dsn = temp.path().join("board.dsn");
        let manifest = temp.path().join("board.dsn.konnect.json");
        let ses = temp.path().join("board.ses");
        let candidate = temp.path().join("board.freerouted.kicad_pcb");
        std::fs::write(&dsn, export.dsn).expect("write deterministic DSN");
        std::fs::write(&manifest, export.manifest).expect("write reverse manifest");
        crate::freerouting_mcp::route_local(
            &freerouting_jar,
            &dsn,
            &ses,
            &crate::freerouting_mcp::RouteSettings {
                max_passes: Some(20),
                optimizer_enabled: Some(false),
                job_timeout_seconds: Some(120),
                poll_interval: Duration::from_secs(2),
                overall_timeout: Duration::from_secs(180),
            },
        )
        .await
        .expect("route deterministic DSN through local Freerouting MCP");
        let ctx = ToolContext::new(
            ServerConfig {
                kicad_cli,
                kicad_binary: String::new(),
                ipc_address: ipc_address.clone(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        );
        let result = handle_apply_specctra_ses(
            &json!({
                "board": board,
                "ses_path": ses,
                "manifest_path": manifest,
                "candidate_output_path": candidate
            }),
            &ctx,
        )
        .await
        .expect("apply handler returned");
        assert!(!result.is_error, "{}", response_json(&result));
        let body = response_json(&result);
        assert_eq!(body["success"], true);
        assert_eq!(body["undo_description"], "Import Freerouting SES");
        assert!(body["created_count"].as_u64().unwrap_or(0) > 0);

        let after = client
            .save_document_to_string_in(document.clone())
            .expect("capture board after import");
        assert_ne!(after, before, "import created no observable board change");
        eprintln!("LIVE_UNDO_READY: press Ctrl+Z once in PCB Editor");

        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let observed = client
                .save_document_to_string_in(document.clone())
                .expect("observe board while waiting for undo");
            if observed == before {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "one Ctrl+Z did not restore the exact pre-import IPC snapshot within 60 seconds"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

#[cfg(test)]
mod add_net_format_tests {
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

    /// Runs add_net against a throwaway copy of `board` and returns the
    /// handler result together with the file as it stands afterwards, so a
    /// test can assert both what the caller was told and what was written.
    async fn add_net_to(board: &str) -> (CallToolResult, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, board).unwrap();
        let result = handle_add_net(
            &json!({ "board": path.to_str().unwrap(), "net_name": "NEWNET" }),
            &test_ctx(),
        )
        .await
        .expect("handler should return");
        let after = std::fs::read_to_string(&path).unwrap();
        (result, after)
    }

    fn text_of(result: &CallToolResult) -> String {
        match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => text.clone(),
            _ => panic!("expected text content"),
        }
    }

    /// A KiCad 10 board has no net table at all, so there is nothing an insert
    /// can add. Writing one anyway is the "reports success, does nothing"
    /// pattern — the board would be unchanged in KiCad's eyes while the caller
    /// was told the net existed.
    #[tokio::test]
    async fn a_kicad_10_board_is_refused_rather_than_silently_edited() {
        let board = "(kicad_pcb\n\t(version 20260206)\n\
            \t(segment (start 0 0) (end 1 0) (net \"GND\"))\n)\n";
        let (result, after) = add_net_to(board).await;
        assert!(result.is_error, "must fail closed: {}", text_of(&result));
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("unsupported_capability")
        );
        let msg = text_of(&result);
        assert!(msg.contains("KiCad 10"), "{msg}");
        assert!(msg.contains("route_trace"), "must point somewhere: {msg}");
        assert_eq!(after, board, "the board must not be touched");
    }

    /// Even with no net named anywhere, the format version still identifies a
    /// KiCad 10 board, and refusing is the safe direction when structure alone
    /// cannot say.
    #[tokio::test]
    async fn a_blank_kicad_10_board_is_refused_on_its_version() {
        let board = "(kicad_pcb\n\t(version 20260306)\n\t(generator \"pcbnew\")\n)\n";
        let (result, after) = add_net_to(board).await;
        assert!(result.is_error, "{}", text_of(&result));
        assert_eq!(after, board);
    }

    #[tokio::test]
    async fn a_legacy_board_still_gets_its_net() {
        let board = "(kicad_pcb\n  (version 20241229)\n  (net 0 \"\")\n  (net 1 \"GND\")\n)\n";
        let (result, after) = add_net_to(board).await;
        assert!(!result.is_error, "{}", text_of(&result));
        assert_eq!(
            after,
            "(kicad_pcb\n  (version 20241229)\n  (net 0 \"\")\n  (net 1 \"GND\")\n\t(net 2 \"NEWNET\")\n)\n"
        );
    }

    #[tokio::test]
    async fn an_existing_legacy_net_returns_its_id_without_writing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.kicad_pcb");
        let original = "(kicad_pcb\n\t(version 20241229)\n\t(net 0 \"\")\n\t(net 7 \"GND\")\n)\n";
        std::fs::write(&path, original).unwrap();

        let result = handle_add_net(
            &json!({ "board": path.to_str().unwrap(), "net_name": "GND" }),
            &test_ctx(),
        )
        .await
        .expect("handler should return");
        assert!(!result.is_error, "{}", text_of(&result));
        let body: serde_json::Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(body["net_id"], 7);
        assert_eq!(body["created"], false);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[tokio::test]
    async fn a_new_legacy_net_escapes_its_name_and_preserves_crlf() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("board.kicad_pcb");
        let original = "(kicad_pcb\r\n\t(version 20241229)\r\n\t(net 0 \"\")\r\n)\r\n";
        std::fs::write(&path, original).unwrap();
        let result = handle_add_net(
            &json!({ "board": path.to_str().unwrap(), "net_name": "A\\\"B" }),
            &test_ctx(),
        )
        .await
        .expect("handler should return");
        assert!(!result.is_error, "{}", text_of(&result));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "(kicad_pcb\r\n\t(version 20241229)\r\n\t(net 0 \"\")\r\n\t(net 1 \"A\\\\\\\"B\")\r\n)\r\n"
        );
    }

    /// The old id was `content.matches("(net ").count()`, which counted every
    /// reference on every pad, segment and zone — so on any real board the
    /// "next" id collided with ids already in use.
    #[tokio::test]
    async fn the_next_id_is_one_past_the_highest_not_a_count_of_occurrences() {
        let board = "(kicad_pcb\n  (version 20241229)\n  (net 0 \"\")\n  (net 1 \"GND\")\n  \
            (net 7 \"VCC\")\n  (segment (start 0 0) (end 1 0) (net 7))\n  \
            (segment (start 1 0) (end 2 0) (net 7))\n)\n";
        let (result, after) = add_net_to(board).await;
        assert!(!result.is_error, "{}", text_of(&result));
        assert!(after.contains("(net 8 \"NEWNET\")"), "{after}");
    }

    /// A 9.99 development build wrote the legacy shape with a 2025 version
    /// number; treating it as KiCad 10 on the version alone would refuse a
    /// board that an insert works perfectly well on.
    #[tokio::test]
    async fn a_9_99_development_format_is_treated_as_legacy() {
        let board = "(kicad_pcb\n  (version 20250610)\n  (net 0 \"\")\n)\n";
        let (result, after) = add_net_to(board).await;
        assert!(!result.is_error, "{}", text_of(&result));
        assert!(after.contains("(net 1 \"NEWNET\")"), "{after}");
    }
}

/// Netclasses live in `<project>.kicad_pro` since KiCad 7, not the board.
/// The old handlers inserted a `(netclass …)` node into the `.kicad_pcb` —
/// as a direct child of `(kicad_pcb` on any modern board, a token pcbnew's
/// parser rejects outright, so the board no longer loaded (#190).
#[cfg(test)]
mod netclass_tests {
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

    const BOARD: &str = "(kicad_pcb\n\t(version 20250610)\n\t(generator \"pcbnew\")\n)\n";

    /// A board plus, optionally, the sibling `.kicad_pro` KiCad writes.
    fn fixture(with_project: bool) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("demo.kicad_pcb");
        std::fs::write(&board, BOARD).unwrap();
        if with_project {
            std::fs::write(
                dir.path().join("demo.kicad_pro"),
                serde_json::to_string_pretty(&json!({
                    "board": { "design_settings": {} },
                    "meta": { "filename": "demo.kicad_pro", "version": 3 }
                }))
                .unwrap(),
            )
            .unwrap();
        }
        (dir, board)
    }

    fn text_of(r: &CallToolResult) -> String {
        match r.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    fn project_json(board: &std::path::Path) -> serde_json::Value {
        let pro = board.with_extension("kicad_pro");
        serde_json::from_str(&std::fs::read_to_string(pro).unwrap()).unwrap()
    }

    async fn create(board: &std::path::Path, args: serde_json::Value) -> CallToolResult {
        let mut args = args;
        args["board"] = json!(board.to_str().unwrap());
        handle_create_netclass(&args, &test_ctx()).await.unwrap()
    }

    async fn assign(board: &std::path::Path, net: &str, class: &str) -> CallToolResult {
        handle_assign_net_to_class(
            &json!({ "board": board.to_str().unwrap(), "net_name": net, "netclass": class }),
            &test_ctx(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn malformed_differential_fields_leave_the_project_unchanged() {
        let (_dir, board) = fixture(true);
        let project = board.with_extension("kicad_pro");
        let before = std::fs::read(&project).unwrap();
        for value in [json!("wide"), json!(-0.01), json!(2147.483648)] {
            let result = create(
                &board,
                json!({"name":"Pair","trace_width":0.3,"diff_pair_via_gap":value}),
            )
            .await;
            assert!(result.is_error, "{}", text_of(&result));
            let body: serde_json::Value = serde_json::from_str(&text_of(&result)).unwrap();
            assert_eq!(body["error"]["kind"], "invalid_argument");
            assert_eq!(body["error"]["field"], "diff_pair_via_gap");
            assert_eq!(std::fs::read(&project).unwrap(), before);
        }
    }

    /// The board file is data KiCad refuses if a netclass node lands in it;
    /// the class must go into the project file and the board must not change
    /// by a single byte.
    #[tokio::test]
    async fn create_netclass_writes_the_project_file_and_leaves_the_board_alone() {
        let (_dir, board) = fixture(true);
        let result = create(
            &board,
            json!({ "name": "HV", "clearance": 0.5, "trace_width": 0.3 }),
        )
        .await;
        assert!(!result.is_error, "{}", text_of(&result));
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);

        let pro = project_json(&board);
        let classes = pro["net_settings"]["classes"].as_array().unwrap();
        let hv = classes
            .iter()
            .find(|c| c["name"] == "HV")
            .expect("HV class in net_settings.classes");
        assert_eq!(hv["clearance"], json!(0.5));
        assert_eq!(hv["track_width"], json!(0.3));
        assert_eq!(hv["via_diameter"], json!(0.8));
        assert_eq!(hv["via_drill"], json!(0.4));
        // The existing project content survives the edit.
        assert_eq!(pro["meta"]["filename"], json!("demo.kicad_pro"));
    }

    /// #326: a Default written with only the four PCB fields leaves KiCad's
    /// schematic side resolved from nothing — Eeschema silently refuses to
    /// place a junction anywhere in the project. KiCad replaces its own seeded
    /// default with whatever the file holds and backfills nothing into it, so
    /// the file must carry the whole class.
    #[tokio::test]
    async fn create_netclass_writes_the_default_class_complete() {
        let (_dir, board) = fixture(true);
        let result = create(&board, json!({ "name": "Default" })).await;
        assert!(!result.is_error, "{}", text_of(&result));

        let pro = project_json(&board);
        let default = pro["net_settings"]["classes"][0].clone();
        assert_eq!(default["wire_width"], json!(6), "{default}");
        assert_eq!(default["bus_width"], json!(12), "{default}");
        assert_eq!(default["line_style"], json!(0), "{default}");
        // KiCad's own values, not this tool's schema defaults: a written
        // Default replaces the seeded one, so anything else silently re-specs
        // the board's routing rules.
        assert_eq!(default["track_width"], json!(0.2), "{default}");
        assert_eq!(default["via_diameter"], json!(0.6), "{default}");
        assert_eq!(default["via_drill"], json!(0.3), "{default}");
        assert_eq!(default["priority"], json!(i32::MAX), "{default}");
        for key in ["schematic_color", "pcb_color", "tuning_profile"] {
            assert!(default.get(key).is_some(), "{key} missing from {default}");
        }
    }

    /// The caller still wins over KiCad's values on the Default.
    #[tokio::test]
    async fn create_netclass_lets_the_caller_override_the_default_class() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "Default", "trace_width": 0.35 })).await;

        let default = project_json(&board)["net_settings"]["classes"][0].clone();
        assert_eq!(default["track_width"], json!(0.35), "{default}");
        assert_eq!(default["wire_width"], json!(6), "{default}");
    }

    /// The repair path. A project written by an older Konnect already holds a
    /// four-field Default, and KiCad cannot recover it: `addMissingDefaults`
    /// fills other classes *from* the Default, never the Default itself. So
    /// the update path fills what is absent — and nothing else, or this
    /// reintroduces #220.
    #[tokio::test]
    async fn create_netclass_backfills_an_incomplete_default_without_touching_set_values() {
        let (_dir, board) = fixture(true);
        let pro_path = board.with_extension("kicad_pro");
        let mut pro = project_json(&board);
        pro["net_settings"] = json!({
            "classes": [{
                "name": "Default", "priority": 0,
                "clearance": 1.5, "track_width": 0.25,
                "via_drill": 0.4, "via_diameter": 0.8
            }],
            "meta": { "version": 5 },
            "netclass_patterns": []
        });
        std::fs::write(&pro_path, serde_json::to_string_pretty(&pro).unwrap()).unwrap();

        let result = create(&board, json!({ "name": "Default" })).await;
        assert!(!result.is_error, "{}", text_of(&result));

        let default = project_json(&board)["net_settings"]["classes"][0].clone();
        assert_eq!(default["wire_width"], json!(6), "{default}");
        assert_eq!(default["bus_width"], json!(12), "{default}");
        // Everything the file already stated survives, priority included:
        // absent is repaired, present is left alone.
        assert_eq!(default["clearance"], json!(1.5), "{default}");
        assert_eq!(default["track_width"], json!(0.25), "{default}");
        assert_eq!(default["priority"], json!(0), "{default}");

        let echoed: serde_json::Value = serde_json::from_str(&text_of(&result)).unwrap();
        let note = echoed["note"].as_str().unwrap_or_default();
        assert!(note.contains("wire_width"), "{note}");
        assert!(!note.contains("clearance"), "{note}");
    }

    /// Only the Default carries the completeness requirement. A named class
    /// that omits a field inherits it, so writing the full set here would
    /// sever that inheritance and freeze the class against later edits to the
    /// Default.
    #[tokio::test]
    async fn create_netclass_leaves_a_named_class_sparse() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV", "clearance": 0.5 })).await;

        let hv = project_json(&board)["net_settings"]["classes"][0].clone();
        assert!(hv.get("wire_width").is_none(), "{hv}");
        assert!(hv.get("diff_pair_gap").is_none(), "{hv}");
        // KiCad's constructor gives every non-default class -1.
        assert_eq!(hv["priority"], json!(-1), "{hv}");
    }

    /// A project with no Default in its file keeps the one KiCad seeds at
    /// construction, which is complete. Inventing a Default alongside a named
    /// class would replace that healthy class with this tool's idea of it —
    /// the same failure as #326, wearing a different hat.
    #[tokio::test]
    async fn create_netclass_does_not_invent_a_default_alongside_a_named_class() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV" })).await;

        let classes = project_json(&board)["net_settings"]["classes"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(classes.len(), 1, "{classes:?}");
        assert_eq!(classes[0]["name"], json!("HV"), "{classes:?}");
    }

    /// The name is what makes a class the default, not its place in the array:
    /// `SetName` sets `m_isDefault` on an exact match and the loader branches
    /// on that alone. A sparse class sitting at index 0 is ordinary.
    #[tokio::test]
    async fn create_netclass_treats_the_default_by_name_not_by_position() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV" })).await;
        create(&board, json!({ "name": "Default" })).await;

        let classes = project_json(&board)["net_settings"]["classes"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(classes[0]["name"], json!("HV"), "{classes:?}");
        assert!(classes[0].get("wire_width").is_none(), "{classes:?}");
        assert_eq!(classes[1]["name"], json!("Default"), "{classes:?}");
        assert_eq!(classes[1]["wire_width"], json!(6), "{classes:?}");
    }

    /// No project file means nowhere KiCad would ever read the class from;
    /// inventing one risks orphan settings, so the tool refuses instead.
    #[tokio::test]
    async fn create_netclass_without_a_project_file_refuses_and_writes_nothing() {
        let (dir, board) = fixture(false);
        let result = create(&board, json!({ "name": "HV" })).await;
        assert!(result.is_error, "{}", text_of(&result));
        assert!(
            text_of(&result).contains("kicad_pro"),
            "{}",
            text_of(&result)
        );
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
        assert!(!dir.path().join("demo.kicad_pro").exists());
    }

    /// Same name twice updates in place — KiCad keys classes by name and two
    /// entries with one name is undefined behaviour in its dialog.
    #[tokio::test]
    async fn create_netclass_updates_an_existing_class_in_place() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV", "clearance": 0.3 })).await;
        let second = create(&board, json!({ "name": "HV", "clearance": 0.6 })).await;
        assert!(!second.is_error, "{}", text_of(&second));

        let pro = project_json(&board);
        let classes = pro["net_settings"]["classes"].as_array().unwrap();
        assert_eq!(
            classes.iter().filter(|c| c["name"] == "HV").count(),
            1,
            "{classes:?}"
        );
        assert_eq!(classes[0]["clearance"], json!(0.6));
    }

    /// Re-running the tool is how a caller adjusts one setting of a class it
    /// already tuned. Every argument carries a schema default, so applying
    /// those defaults on an update silently reset the three settings the
    /// caller did not name — the clearance a board was routed to, gone on a
    /// call that only meant to widen a track.
    #[tokio::test]
    async fn create_netclass_leaves_settings_the_caller_did_not_name_alone() {
        let (_dir, board) = fixture(true);
        create(
            &board,
            json!({ "name": "HV", "clearance": 1.5, "trace_width": 0.5,
                    "via_drill": 0.45, "via_diameter": 0.85 }),
        )
        .await;
        let second = create(&board, json!({ "name": "HV", "trace_width": 0.9 })).await;
        assert!(!second.is_error, "{}", text_of(&second));

        let pro = project_json(&board);
        let hv = pro["net_settings"]["classes"][0].clone();
        assert_eq!(hv["track_width"], json!(0.9), "the named value changes");
        assert_eq!(hv["clearance"], json!(1.5), "{hv}");
        assert_eq!(hv["via_drill"], json!(0.45), "{hv}");
        assert_eq!(hv["via_diameter"], json!(0.85), "{hv}");

        // The result echoes the stored class, not the one argument passed.
        let echoed: serde_json::Value = serde_json::from_str(&text_of(&second)).unwrap();
        assert_eq!(echoed["clearance"], json!(1.5));
        assert_eq!(echoed["trace_width"], json!(0.9));
    }

    /// With the defaults gone from the update path, a call that names no value
    /// decides nothing — so it must not write. `save_project_settings`
    /// re-serialises the whole document rather than patching it, so saving
    /// anyway rewrites every line of the project file for a call that is, in
    /// effect, a read.
    #[tokio::test]
    async fn a_call_that_changes_nothing_leaves_the_project_file_untouched() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV", "clearance": 1.5 })).await;

        // Re-written by hand in a shape the serialiser would not produce, so
        // any save at all is visible in the bytes.
        let pro = board.with_extension("kicad_pro");
        let compact = serde_json::to_string(
            &serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&pro).unwrap())
                .unwrap(),
        )
        .unwrap();
        std::fs::write(&pro, &compact).unwrap();

        // Naming no value at all: a read.
        let result = create(&board, json!({ "name": "HV" })).await;
        assert!(!result.is_error, "{}", text_of(&result));
        assert_eq!(std::fs::read_to_string(&pro).unwrap(), compact);
        // It still reports what the class holds.
        let echoed: serde_json::Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(echoed["clearance"], json!(1.5));
        assert_eq!(echoed["updated_existing"], json!(true));

        // Naming the values it already holds: also nothing to decide.
        create(&board, json!({ "name": "HV", "clearance": 1.5 })).await;
        assert_eq!(std::fs::read_to_string(&pro).unwrap(), compact);

        // A real change still writes.
        create(&board, json!({ "name": "HV", "clearance": 0.9 })).await;
        assert_ne!(std::fs::read_to_string(&pro).unwrap(), compact);
    }

    /// A new class still gets the documented defaults for whatever the caller
    /// leaves out — the fix above must not turn creation into a partial class.
    #[tokio::test]
    async fn a_new_class_is_still_created_with_the_documented_defaults() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV" })).await;

        let hv = project_json(&board)["net_settings"]["classes"][0].clone();
        assert_eq!(hv["clearance"], json!(0.2), "{hv}");
        assert_eq!(hv["track_width"], json!(0.25), "{hv}");
        assert_eq!(hv["via_drill"], json!(0.4), "{hv}");
        assert_eq!(hv["via_diameter"], json!(0.8), "{hv}");
    }

    /// Membership is a netclass_patterns entry keyed by the exact net name.
    #[tokio::test]
    async fn assign_net_adds_a_pattern_once_and_can_move_it() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV" })).await;
        create(&board, json!({ "name": "LV" })).await;

        let first = assign(&board, "GND", "HV").await;
        assert!(!first.is_error, "{}", text_of(&first));
        let pro = project_json(&board);
        let patterns = pro["net_settings"]["netclass_patterns"].as_array().unwrap();
        assert_eq!(patterns.len(), 1);
        assert_eq!(patterns[0]["netclass"], json!("HV"));
        assert_eq!(patterns[0]["pattern"], json!("GND"));

        // Idempotent.
        let again = assign(&board, "GND", "HV").await;
        let body: serde_json::Value = serde_json::from_str(&text_of(&again)).unwrap();
        assert_eq!(body["already_assigned"], json!(true));
        let pro = project_json(&board);
        assert_eq!(
            pro["net_settings"]["netclass_patterns"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Reassigning moves the one entry rather than adding a second.
        let moved = assign(&board, "GND", "LV").await;
        let body: serde_json::Value = serde_json::from_str(&text_of(&moved)).unwrap();
        assert_eq!(body["previous_class"], json!("HV"), "{body}");
        let pro = project_json(&board);
        let patterns = pro["net_settings"]["netclass_patterns"].as_array().unwrap();
        assert_eq!(patterns.len(), 1);
        assert_eq!(patterns[0]["netclass"], json!("LV"));

        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }

    /// A board whose nets are named the way KiCad 10 writes them: in place, on
    /// the items themselves, with no top-level net table anywhere.
    ///
    /// This shape is the whole point of the fixture. A board carrying the
    /// pre-10 `(net 1 "GND")` table would pass even a collector that only
    /// scans direct children of `(kicad_pcb …)` — and that collector reports
    /// zero nets on every board KiCad 10 saves.
    fn fixture_with_nets(nets: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
        let (dir, board) = fixture(true);
        let mut text = String::from("(kicad_pcb\n\t(version 20260206)\n\t(generator \"pcbnew\")\n");
        text.push_str("\t(footprint \"R_0402\"\n\t\t(layer \"F.Cu\")\n");
        for (i, n) in nets.iter().enumerate() {
            text.push_str(&format!(
                "\t\t(pad \"{}\" smd roundrect\n\t\t\t(at {} 0)\n\t\t\t(net \"{}\")\n\t\t)\n",
                i + 1,
                i,
                n
            ));
        }
        text.push_str("\t)\n");
        // The same nets appear again on copper — KiCad repeats the reference on
        // every item, and a collector that counts occurrences over-reports.
        for n in nets {
            text.push_str(&format!(
                "\t(segment (start 0 0) (end 1 0) (width 0.2) (layer \"F.Cu\") (net \"{n}\"))\n"
            ));
        }
        text.push_str(")\n");
        std::fs::write(&board, text).unwrap();
        (dir, board)
    }

    async fn get_classes(board: &std::path::Path) -> serde_json::Value {
        let result =
            handle_get_netclasses(&json!({ "board": board.to_str().unwrap() }), &test_ctx())
                .await
                .unwrap();
        assert!(!result.is_error, "{}", text_of(&result));
        serde_json::from_str(&text_of(&result)).unwrap()
    }

    #[test]
    fn wildcards_match_the_way_kicad_documents_them() {
        // An exact pattern — what assign_net_to_class writes.
        assert!(wildcard_matches("GND", "GND"));
        assert!(!wildcard_matches("GND", "GNDA"));
        // `*` spans any run, including none.
        assert!(wildcard_matches("HV_*", "HV_IN"));
        assert!(wildcard_matches("HV_*", "HV_"));
        assert!(!wildcard_matches("HV_*", "LV_IN"));
        assert!(wildcard_matches("*", "anything"));
        assert!(wildcard_matches("/Power/*", "/Power/VBUS"));
        // `?` is exactly one character.
        assert!(wildcard_matches("D?", "D0"));
        assert!(!wildcard_matches("D?", "D"));
        assert!(!wildcard_matches("D?", "D12"));
        // Backtracking: the first `*` must give characters back.
        assert!(wildcard_matches("*_P", "USB_D_P"));
        assert!(!wildcard_matches("*_P", "USB_D_N"));
        // A run of stars must not blow up or mis-answer.
        assert!(wildcard_matches("**a**", "xxaxx"));
    }

    /// The read path is the whole point of #222: what a class holds must be
    /// visible before create_netclass overwrites part of it.
    #[tokio::test]
    async fn get_netclasses_reports_settings_patterns_and_matching_nets() {
        let (_dir, board) = fixture_with_nets(&["GND", "HV_IN", "HV_OUT"]);
        create(&board, json!({ "name": "HV", "clearance": 0.5 })).await;
        assign(&board, "GND", "HV").await;

        let body = get_classes(&board).await;
        assert_eq!(body["count"], json!(1));
        let hv = &body["netclasses"][0];
        assert_eq!(hv["name"], json!("HV"));
        assert_eq!(hv["clearance"], json!(0.5));
        // Values the caller never named are reported from the file, not echoed
        // back from the arguments — the gap that made #220 unreviewable.
        assert_eq!(hv["trace_width"], json!(0.25));
        assert_eq!(hv["patterns"], json!(["GND"]));
        assert_eq!(hv["matched_nets"], json!(["GND"]));
        assert_eq!(hv["is_default"], json!(false));
        // Each net is named on a pad *and* on a segment; they are one net each.
        assert_eq!(body["nets_on_board"], json!(3));
    }

    /// The regression this tool would otherwise ship with: KiCad 10 writes no
    /// top-level net table, so reading nets as direct children of
    /// `(kicad_pcb …)` finds nothing and every pattern silently matches
    /// nothing — a plausible-looking empty answer on every current board.
    #[tokio::test]
    async fn nets_named_in_place_are_found_on_a_kicad_10_board() {
        let (_dir, board) = fixture_with_nets(&["GND", "HV_IN"]);
        // No net table at all, the way KiCad 10 saves.
        let text = std::fs::read_to_string(&board).unwrap();
        let tree = konnect_sexp::parse_sexp(&text).unwrap();
        assert_eq!(
            tree.find_all("net").len(),
            0,
            "fixture must not carry a top-level net table"
        );

        create(&board, json!({ "name": "HV" })).await;
        assign(&board, "HV_IN", "HV").await;

        let body = get_classes(&board).await;
        assert_eq!(body["nets_on_board"], json!(2));
        assert_eq!(body["netclasses"][0]["matched_nets"], json!(["HV_IN"]));
    }

    /// The pre-10 shape must keep working: there the name follows a numeric id,
    /// and the same net is repeated as a bare `(net 1)` on every item.
    #[tokio::test]
    async fn the_pre_kicad_10_net_table_still_resolves() {
        let (_dir, board) = fixture(true);
        std::fs::write(
            &board,
            "(kicad_pcb\n\t(version 20250610)\n\t(generator \"pcbnew\")\n\
             \t(net 0 \"\")\n\t(net 1 \"GND\")\n\t(net 2 \"HV_IN\")\n\
             \t(segment (start 0 0) (end 1 0) (net 1))\n)\n",
        )
        .unwrap();
        create(&board, json!({ "name": "HV" })).await;
        assign(&board, "HV_IN", "HV").await;

        let body = get_classes(&board).await;
        // Net 0 is the unconnected pseudo-net and is not a net a user has.
        assert_eq!(body["nets_on_board"], json!(2));
        assert_eq!(body["netclasses"][0]["matched_nets"], json!(["HV_IN"]));
    }

    /// A wildcard pattern is the case a per-net lookup cannot answer: one
    /// class matches many nets, and nothing in the project file lists them.
    #[tokio::test]
    async fn a_wildcard_pattern_resolves_against_the_board_nets() {
        let (_dir, board) = fixture_with_nets(&["HV_IN", "HV_OUT", "GND"]);
        create(&board, json!({ "name": "HV" })).await;
        // assign_net_to_class only writes exact names, so write the wildcard
        // the way a user's KiCad dialog would.
        let pro = board.with_extension("kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["net_settings"]["netclass_patterns"] =
            json!([{ "pattern": "HV_*", "netclass": "HV" }]);
        std::fs::write(&pro, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        assert_eq!(
            body["netclasses"][0]["matched_nets"],
            json!(["HV_IN", "HV_OUT"])
        );
    }

    /// A net may sit in several classes at once — KiCad aggregates them by
    /// priority. Reporting a single winning class per net would be a fiction.
    #[tokio::test]
    async fn one_net_can_belong_to_several_classes() {
        let (_dir, board) = fixture_with_nets(&["USB_DP"]);
        create(&board, json!({ "name": "HighSpeed" })).await;
        create(&board, json!({ "name": "Wide" })).await;
        let pro = board.with_extension("kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["net_settings"]["netclass_patterns"] = json!([
            { "pattern": "USB_*", "netclass": "HighSpeed" },
            { "pattern": "*_DP",  "netclass": "Wide" },
        ]);
        std::fs::write(&pro, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        for class in body["netclasses"].as_array().unwrap() {
            assert_eq!(
                class["matched_nets"],
                json!(["USB_DP"]),
                "both classes claim the net: {class}"
            );
        }
    }

    /// A key absent from a named class is inheritance, not an unset value:
    /// KiCad fills it from the Default at load. Reporting the raw absence as
    /// null told a caller a class had no clearance when it had the Default's,
    /// which is exactly what this tool exists to prevent (#326).
    #[tokio::test]
    async fn get_netclasses_reports_inherited_settings_as_inherited() {
        let (_dir, board) = fixture(true);
        let pro_path = board.with_extension("kicad_pro");
        let mut settings = project_json(&board);
        settings["net_settings"] = json!({
            "classes": [
                { "name": "Default", "clearance": 0.3, "track_width": 0.2,
                  "via_diameter": 0.6, "via_drill": 0.3, "wire_width": 6 },
                { "name": "HV", "clearance": 0.9 }
            ],
            "netclass_patterns": []
        });
        std::fs::write(&pro_path, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        let hv = body["netclasses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "HV")
            .unwrap()
            .clone();
        assert_eq!(hv["clearance"], json!(0.9), "its own value: {hv}");
        assert_eq!(hv["trace_width"], json!(0.2), "resolved from Default: {hv}");
        assert_eq!(
            hv["inherits"],
            json!(["trace_width", "via_drill", "via_diameter"]),
            "{hv}"
        );
    }

    /// The Default is the root of that inheritance and nothing backfills it,
    /// so a key missing here is missing project-wide, with no ERC violation
    /// and no visible error in KiCad. Naming it is the only way a caller finds
    /// out before the junction dots stop working.
    #[tokio::test]
    async fn get_netclasses_names_what_an_incomplete_default_cannot_resolve() {
        let (_dir, board) = fixture(true);
        let pro_path = board.with_extension("kicad_pro");
        let mut settings = project_json(&board);
        settings["net_settings"] = json!({
            "classes": [{ "name": "Default", "clearance": 0.2, "track_width": 0.25,
                          "via_drill": 0.4, "via_diameter": 0.8 }],
            "netclass_patterns": []
        });
        std::fs::write(&pro_path, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        let default = body["netclasses"][0].clone();
        let missing = default["missing_fields"].as_array().unwrap();
        assert!(missing.contains(&json!("wire_width")), "{default}");
        assert!(!missing.contains(&json!("clearance")), "{default}");
        assert!(
            default["note"]
                .as_str()
                .unwrap_or_default()
                .contains("Default"),
            "{default}"
        );
    }

    /// A pattern naming a class that does not exist does nothing in KiCad and
    /// is invisible in its dialog. It is exactly what a read tool is for.
    #[tokio::test]
    async fn a_pattern_naming_no_class_is_reported_as_an_orphan() {
        let (_dir, board) = fixture_with_nets(&["GND"]);
        create(&board, json!({ "name": "HV" })).await;
        let pro = board.with_extension("kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["net_settings"]["netclass_patterns"] =
            json!([{ "pattern": "GND", "netclass": "Vanished" }]);
        std::fs::write(&pro, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        assert_eq!(body["orphan_patterns"][0]["netclass"], json!("Vanished"));
        assert_eq!(body["netclasses"][0]["matched_nets"], json!([]));
    }

    /// A pattern whose class exists but fits no net governs nothing, and
    /// KiCad's dialog shows it beside the ones that work. Subtracting
    /// `matched_nets` from `patterns` by hand does not even say which pattern
    /// is idle, so the tool names it — once, and never the orphan too.
    #[tokio::test]
    async fn a_pattern_fitting_no_net_is_reported_as_unmatched() {
        let (_dir, board) = fixture_with_nets(&["GND", "HV_IN"]);
        create(&board, json!({ "name": "HV" })).await;
        let pro = board.with_extension("kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["net_settings"]["netclass_patterns"] = json!([
            { "pattern": "HV_*", "netclass": "HV" },
            { "pattern": "LV_*", "netclass": "HV" },
            { "pattern": "GND",  "netclass": "Vanished" },
        ]);
        std::fs::write(&pro, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        assert_eq!(
            body["unmatched_patterns"],
            json!([{ "pattern": "LV_*", "netclass": "HV" }]),
            "{body}"
        );
        assert_eq!(body["orphan_patterns"][0]["netclass"], json!("Vanished"));
        assert_eq!(body["netclasses"][0]["matched_nets"], json!(["HV_IN"]));
        assert_eq!(body["sources"]["unmatched_patterns"], json!("derived"));
    }

    /// With no readable board there is no net to fit, and an empty list would
    /// claim every pattern matched. The field is null, and `nets_source` says
    /// why.
    #[tokio::test]
    async fn unmatched_patterns_is_unknown_without_a_readable_board() {
        let (_dir, board) = fixture_with_nets(&["GND"]);
        create(&board, json!({ "name": "HV" })).await;
        assign(&board, "GND", "HV").await;
        std::fs::write(&board, "(kicad_pcb (version 20260206").unwrap();

        let body = get_classes(&board).await;
        assert!(body["unmatched_patterns"].is_null(), "{body}");
        assert_eq!(body["sources"]["unmatched_patterns"], json!("unavailable"));
        assert_eq!(body["nets_on_board"], json!(0));
        assert!(
            body["nets_source"]
                .as_str()
                .unwrap_or_default()
                .contains("nets unavailable"),
            "{body}"
        );
    }

    /// Default is KiCad's fallback and its clearance explains DRC results no
    /// explicit class accounts for, so it is reported and marked.
    #[tokio::test]
    async fn the_default_class_is_reported_and_marked() {
        let (_dir, board) = fixture_with_nets(&["GND"]);
        let pro = board.with_extension("kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["net_settings"] = json!({
            "classes": [{ "name": "Default", "clearance": 0.2, "track_width": 0.25,
                          "priority": i32::MAX }],
            "netclass_patterns": []
        });
        std::fs::write(&pro, serde_json::to_string_pretty(&settings).unwrap()).unwrap();

        let body = get_classes(&board).await;
        assert_eq!(body["netclasses"][0]["is_default"], json!(true));
        assert_eq!(body["netclasses"][0]["priority"], json!(i32::MAX));
    }

    /// Reading must not write. The project file is byte-identical afterwards —
    /// #220's second half was create_netclass rewriting it for a no-op call.
    #[tokio::test]
    async fn reading_leaves_both_files_untouched() {
        let (_dir, board) = fixture_with_nets(&["GND"]);
        create(&board, json!({ "name": "HV" })).await;
        let pro = board.with_extension("kicad_pro");
        let before_pro = std::fs::read_to_string(&pro).unwrap();
        let before_board = std::fs::read_to_string(&board).unwrap();

        get_classes(&board).await;

        assert_eq!(std::fs::read_to_string(&pro).unwrap(), before_pro);
        assert_eq!(std::fs::read_to_string(&board).unwrap(), before_board);
    }

    /// Without a project file there are no netclasses to read, and the refusal
    /// must say where they actually live.
    #[tokio::test]
    async fn reading_without_a_project_file_refuses_with_the_reason() {
        let (_dir, board) = fixture(false);
        let result =
            handle_get_netclasses(&json!({ "board": board.to_str().unwrap() }), &test_ctx())
                .await
                .unwrap();
        assert!(result.is_error);
        assert!(
            text_of(&result).contains("kicad_pro"),
            "{}",
            text_of(&result)
        );
    }

    /// A project with no net_settings at all is a normal new project, not an
    /// error — it simply has no classes yet.
    #[tokio::test]
    async fn a_project_without_net_settings_reads_as_empty() {
        let (_dir, board) = fixture_with_nets(&["GND"]);
        let body = get_classes(&board).await;
        assert_eq!(body["count"], json!(0));
        assert_eq!(body["netclasses"], json!([]));
        assert_eq!(body["nets_on_board"], json!(1));
    }

    /// Assigning to a class that doesn't exist names the ones that do.
    #[tokio::test]
    async fn assign_net_to_a_missing_class_errors_naming_the_available_ones() {
        let (_dir, board) = fixture(true);
        create(&board, json!({ "name": "HV" })).await;
        let result = assign(&board, "GND", "NOPE").await;
        assert!(result.is_error);
        let msg = text_of(&result);
        assert!(msg.contains("HV"), "{msg}");
        assert_eq!(std::fs::read_to_string(&board).unwrap(), BOARD);
    }
}

/// Zones must reference their net in the same shape the board uses — KiCad 10
/// by name, legacy by declared id. Both `add_copper_pour` here and `add_zone`
/// in `pcb_board.rs` used a string-offset id lookup that returned 0 on every
/// KiCad 10 board, silently attaching the pour to the unconnected pseudo-net
/// (#192).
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

    /// KiCad 10 names nets on copper; there is no table and no ids.
    const KICAD_10: &str = "(kicad_pcb\n\t(version 20260206)\n\t(generator \"pcbnew\")\n\t(segment\n\t\t(start 10 10)\n\t\t(end 20 10)\n\t\t(width 0.2)\n\t\t(layer \"F.Cu\")\n\t\t(net \"GND\")\n\t)\n)\n";
    /// Legacy: table at top level, items reference by id.
    const LEGACY: &str = "(kicad_pcb\n  (version 20240108)\n  (generator \"pcbnew\")\n  (net 0 \"\")\n  (net 7 \"GND\")\n  (segment (start 10 10) (end 20 10) (width 0.2) (layer \"F.Cu\") (net 7))\n)\n";

    async fn pour(board: &str, net: &str) -> (CallToolResult, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, board).unwrap();
        let result = handle_add_copper_pour(
            &json!({
                "board": path.to_str().unwrap(), "net_name": net, "layer": "F.Cu",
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
        let (result, after) = pour(KICAD_10, "GND").await;
        assert!(!result.is_error, "{}", text_of(&result));
        let zone_at = after.find("(zone").expect("zone written");
        let zone = &after[zone_at..];
        assert!(zone.contains("(net \"GND\")"), "{zone}");
        assert!(!zone.contains("(net 0)"), "{zone}");
        assert!(
            !zone.contains("net_name"),
            "no net_name token in KiCad 10: {zone}"
        );
        assert!(zone.contains("(layers \"F.Cu\")"), "plural layers: {zone}");
        // The #142 read helpers must see the pour on GND, not orphaned.
        let tree = konnect_sexp::parse_sexp(&after).unwrap();
        assert!(konnect_sexp::net::collect_net_keys(&tree).contains("GND"));
    }

    /// #128 through the alias: same refusal, same unfilled report.
    #[tokio::test]
    async fn the_alias_refuses_an_unknown_net_and_reports_an_unfilled_zone() {
        let (refused, untouched) = pour(KICAD_10, "TYPO_GDN").await;
        assert!(refused.is_error, "{}", text_of(&refused));
        assert_eq!(untouched, KICAD_10);

        let (result, _) = pour(KICAD_10, "GND").await;
        let body: serde_json::Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(body["filled"], json!(false));
    }

    #[tokio::test]
    async fn a_legacy_zone_keeps_the_declared_id_and_net_name_pair() {
        let (result, after) = pour(LEGACY, "GND").await;
        assert!(!result.is_error, "{}", text_of(&result));
        let zone_at = after.find("(zone").expect("zone written");
        let zone = &after[zone_at..];
        assert!(zone.contains("(net 7) (net_name \"GND\")"), "{zone}");
        assert!(zone.contains("(layer \"F.Cu\")"), "singular layer: {zone}");
        assert!(konnect_sexp::parse_sexp(&after).is_ok());
    }

    /// The old lookup fell back to 0 — the orphan. An unknown net on a legacy
    /// board must refuse and leave the file alone.
    #[tokio::test]
    async fn an_undeclared_net_on_a_legacy_board_is_refused_not_zeroed() {
        let (result, after) = pour(LEGACY, "PWR").await;
        assert!(result.is_error, "{}", text_of(&result));
        assert!(text_of(&result).contains("add_net"), "{}", text_of(&result));
        assert_eq!(after, LEGACY, "file must be untouched");
    }

    /// `add_copper_pour` is `add_zone` under an older name. They were two
    /// near-identical copies that had already drifted — `min_width` defaulted
    /// to 0.25 here and 0.2 there, and the #192 net-lookup bug had to be fixed
    /// in both — so the alias is asserted to carry the shared defaults.
    #[tokio::test]
    async fn the_alias_carries_add_zone_s_defaults_and_fallback_warning() {
        let (result, after) = pour(KICAD_10, "GND").await;
        assert!(!result.is_error, "{}", text_of(&result));

        let zone = &after[after.find("(zone").expect("zone written")..];
        assert!(
            zone.contains("(min_thickness 0.2)"),
            "the alias used to default min_width to 0.25: {zone}"
        );
        assert!(zone.contains("(connect_pads (clearance 0.2))"), "{zone}");

        let body: serde_json::Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert_eq!(body["source"], json!("file"));
        assert!(body["warning"]
            .as_str()
            .is_some_and(|w| w.contains("current Konnect server session")));
    }

    /// The new arguments reach the alias too — it is the same handler, and a
    /// schema that advertised them on only one of the two would be a lie.
    #[tokio::test]
    async fn the_alias_accepts_the_new_zone_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.kicad_pcb");
        std::fs::write(&path, KICAD_10).unwrap();
        let result = handle_add_copper_pour(
            &json!({
                "board": path.to_str().unwrap(), "net_name": "GND", "layer": "F.Cu",
                "points": [ {"x": 0.0, "y": 0.0}, {"x": 10.0, "y": 0.0}, {"x": 10.0, "y": 10.0} ],
                "name": "pour", "priority": 1, "pad_connection": "none"
            }),
            &test_ctx(),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{}", text_of(&result));

        let after = std::fs::read_to_string(&path).unwrap();
        let zone = &after[after.find("(zone").expect("zone written")..];
        assert!(zone.contains("(name \"pour\")"), "{zone}");
        assert!(zone.contains("(priority 1)"), "{zone}");
        assert!(zone.contains("(connect_pads no (clearance"), "{zone}");
    }
}

/// `route_pad_to_pad` writes to the live board, so its pad positions must come
/// from there too (#700). The saved board is KiCad's own two-resistor fixture;
/// the mock KiCad holds the same board with R1 moved 10 mm and not saved.
#[cfg(test)]
mod route_pad_to_pad_tests {
    use super::*;
    use crate::tools::pcb_board::board_mock::{
        board_document, ctx_talking_to, spawn_kicad_holding_board,
    };
    use kiapi::common::types::DocumentSpecifier;
    use konnect_ipc::gen::kiapi;
    use std::sync::{Arc, Mutex};

    const SAVED: &str = include_str!("../../tests/fixtures/specctra_two_resistors.kicad_pcb");

    /// Each board command the mock served, with the document it named.
    type Named = Arc<Mutex<Vec<(&'static str, Option<DocumentSpecifier>)>>>;
    /// The (start, end) of every track KiCad was asked to create.
    type Tracks = Arc<Mutex<Vec<((f64, f64), (f64, f64))>>>;

    fn footprint(reference: &str, at: (f64, f64), pads: &[(&str, f64, f64)]) -> prost_types::Any {
        let items = pads
            .iter()
            .map(|(number, x, y)| {
                konnect_ipc::builders::pack_any(
                    &kiapi::board::types::Pad {
                        number: number.to_string(),
                        position: Some(konnect_ipc::builders::vec2(*x, *y).unwrap()),
                        ..Default::default()
                    },
                    "kiapi.board.types.Pad",
                )
            })
            .collect();
        konnect_ipc::builders::pack_any(
            &kiapi::board::types::FootprintInstance {
                position: Some(konnect_ipc::builders::vec2(at.0, at.1).unwrap()),
                reference_field: Some(kiapi::board::types::Field {
                    name: "Reference".to_string(),
                    text: Some(kiapi::board::types::BoardText {
                        text: Some(kiapi::common::types::Text {
                            text: reference.to_string(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                definition: Some(kiapi::board::types::Footprint {
                    items,
                    ..Default::default()
                }),
                ..Default::default()
            },
            "kiapi.board.types.FootprintInstance",
        )
    }

    fn result_text(result: &CallToolResult) -> &str {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text");
        };
        text
    }

    fn point_mm(v: &kiapi::common::types::Vector2) -> (f64, f64) {
        use konnect_ipc::builders::nm_to_mm;
        (nm_to_mm(v.x_nm), nm_to_mm(v.y_nm))
    }

    /// A KiCad holding the board at `board_path` with `footprints` on it, recording the
    /// document each board command names and every track it creates.
    fn spawn_live_board(
        board_path: &Path,
        footprints: Vec<prost_types::Any>,
        named: Named,
        tracks: Tracks,
    ) -> crate::test_support::MockIpcServer {
        spawn_kicad_holding_board(board_path, move |command| {
            let bytes = command.value.as_slice();
            if command.type_url.ends_with("GetItems") {
                let request = kiapi::common::commands::GetItems::decode(bytes).unwrap();
                named
                    .lock()
                    .unwrap()
                    .push(("GetItems", request.header.and_then(|h| h.document)));
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::GetItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        items: footprints.clone(),
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ));
            }
            if command.type_url.ends_with("GetNets") {
                let request = kiapi::board::commands::GetNets::decode(bytes).unwrap();
                named.lock().unwrap().push(("GetNets", request.board));
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::board::commands::NetsResponse {
                        nets: vec![konnect_ipc::builders::net("VCC", 1)],
                    },
                    "kiapi.board.commands.NetsResponse",
                ));
            }
            if command.type_url.ends_with("CreateItems") {
                let request = kiapi::common::commands::CreateItems::decode(bytes).unwrap();
                named
                    .lock()
                    .unwrap()
                    .push(("CreateItems", request.header.and_then(|h| h.document)));
                for item in &request.items {
                    let track = kiapi::board::types::Track::decode(item.value.as_slice()).unwrap();
                    tracks.lock().unwrap().push((
                        point_mm(track.start.as_ref().unwrap()),
                        point_mm(track.end.as_ref().unwrap()),
                    ));
                }
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::CreateItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        created_items: request
                            .items
                            .into_iter()
                            .map(|item| kiapi::common::commands::ItemCreationResult {
                                status: Some(kiapi::common::commands::ItemStatus {
                                    code: kiapi::common::commands::ItemStatusCode::IscOk as i32,
                                    error_message: String::new(),
                                }),
                                item: Some(item),
                            })
                            .collect(),
                    },
                    "kiapi.common.commands.CreateItemsResponse",
                ));
            }
            None
        })
    }

    /// R1 at (100, 60) live, R2 where the file has it. Pad positions are the
    /// file's local offsets (-0.5 / +0.5) added to each live anchor.
    fn moved_r1() -> Vec<prost_types::Any> {
        vec![
            footprint(
                "R1",
                (100.0, 60.0),
                &[("1", 99.5, 60.0), ("2", 100.5, 60.0)],
            ),
            footprint(
                "R2",
                (110.0, 50.0),
                &[("1", 109.5, 50.0), ("2", 110.5, 50.0)],
            ),
        ]
    }

    fn route_args(board_path: &Path, pad1: &str) -> serde_json::Value {
        json!({
            "board": board_path, "net_name": "VCC",
            "ref1": "R1", "pad1": pad1, "ref2": "R2", "pad2": "2"
        })
    }

    fn saved_board() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let board_path = dir.path().join("specctra_two_resistors.kicad_pcb");
        std::fs::write(&board_path, SAVED).unwrap();
        (dir, board_path)
    }

    #[tokio::test]
    async fn routes_between_the_live_pads_not_the_saved_ones() {
        let (_dir, board_path) = saved_board();
        let (named, tracks) = (Named::default(), Tracks::default());
        let server = spawn_live_board(&board_path, moved_r1(), named.clone(), tracks.clone());
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_route_pad_to_pad(&route_args(&board_path, "1"), &ctx)
            .await
            .unwrap();

        assert!(!result.is_error, "{:?}", result.content);
        // The L-bend the issue's save-then-route control produced on KiCad
        // 10.0.6: (99.5, 60) → (110.5, 60) → (110.5, 50). Without the save,
        // the start was the saved (99.5, 50), 10 mm from the live pad.
        assert_eq!(
            *tracks.lock().unwrap(),
            [
                ((99.5, 60.0), (110.5, 60.0)),
                ((110.5, 60.0), (110.5, 50.0))
            ]
        );
        let body: serde_json::Value = serde_json::from_str(result_text(&result)).unwrap();
        assert_eq!(body["source"], "ipc");
        assert_eq!(body["from"]["x"], 99.5);
        assert_eq!(body["from"]["y"], 60.0);
        assert_eq!(body["to"]["x"], 110.5);
        assert_eq!(body["to"]["y"], 50.0);

        // Both pads are read from, and both tracks written to, the document
        // KiCad resolved for this board, not a blank or re-selected one.
        let resolved = Some(board_document(&board_path.to_string_lossy()));
        assert_eq!(
            *named.lock().unwrap(),
            [
                ("GetItems", resolved.clone()),
                ("GetItems", resolved.clone()),
                ("GetNets", resolved.clone()),
                ("CreateItems", resolved),
            ]
        );
        assert_eq!(std::fs::read_to_string(&board_path).unwrap(), SAVED);
    }

    #[tokio::test]
    async fn axis_aligned_live_pads_need_only_one_segment() {
        for (start, end) in [((10.0, 20.0), (10.0, 30.0)), ((10.0, 20.0), (30.0, 20.0))] {
            let (_dir, board_path) = saved_board();
            let (named, tracks) = (Named::default(), Tracks::default());
            let live = vec![
                footprint("R1", start, &[("1", start.0, start.1)]),
                footprint("R2", end, &[("2", end.0, end.1)]),
            ];
            let server = spawn_live_board(&board_path, live, named, tracks.clone());
            let result = handle_route_pad_to_pad(
                &route_args(&board_path, "1"),
                &ctx_talking_to(server.address().into()),
            )
            .await
            .unwrap();
            assert!(!result.is_error, "{result:?}");
            assert_eq!(*tracks.lock().unwrap(), vec![(start, end)]);
            assert_eq!(std::fs::read_to_string(board_path).unwrap(), SAVED);
        }
    }

    #[tokio::test]
    async fn a_footprint_only_in_the_saved_file_is_refused_without_copper() {
        let (_dir, board_path) = saved_board();
        let tracks = Tracks::default();
        let live = vec![footprint("R2", (110.0, 50.0), &[("2", 110.5, 50.0)])];
        let server = spawn_live_board(&board_path, live, Named::default(), tracks.clone());
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_route_pad_to_pad(&route_args(&board_path, "1"), &ctx)
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(
            result_text(&result).contains("Footprint 'R1' not found on the board open in KiCad"),
            "{:?}",
            result.content
        );
        assert!(tracks.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_missing_live_pad_is_refused_without_copper() {
        let (_dir, board_path) = saved_board();
        let tracks = Tracks::default();
        let server = spawn_live_board(&board_path, moved_r1(), Named::default(), tracks.clone());
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_route_pad_to_pad(&route_args(&board_path, "9"), &ctx)
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(
            result_text(&result).contains("Pad '9' not found on 'R1'"),
            "{:?}",
            result.content
        );
        assert!(tracks.lock().unwrap().is_empty());
    }
}

#[cfg(test)]
mod specctra_preflight_contract_tests {
    use super::*;
    use crate::tools::pcb_board::board_mock::ctx_talking_to;
    use konnect_ipc::gen::kiapi;

    fn text(result: &CallToolResult) -> &str {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("text response required");
        };
        text
    }

    #[test]
    fn created_arc_ids_are_retained_and_missing_or_malformed_identity_is_refused() {
        use kiapi::board::types::{Arc, Track, Via};
        use kiapi::common::types::Kiid;
        use konnect_ipc::builders::pack_any;
        let valid = pack_any(
            &Arc {
                id: Some(Kiid {
                    value: "arc-id".into(),
                }),
                ..Default::default()
            },
            "kiapi.board.types.Arc",
        );
        assert_eq!(created_route_item_ids(&[valid]).unwrap(), ["arc-id"]);
        assert_eq!(created_route_item_ids(&[]).unwrap(), Vec::<String>::new());
        for (item, expected) in [
            (
                pack_any(&Track::default(), "kiapi.board.types.Track"),
                "without a KIID",
            ),
            (
                pack_any(
                    &Via {
                        id: Some(Kiid {
                            value: String::new(),
                        }),
                        ..Default::default()
                    },
                    "kiapi.board.types.Via",
                ),
                "empty KIID",
            ),
            (
                pack_any(&Arc::default(), "kiapi.board.types.FootprintInstance"),
                "unexpected created item type",
            ),
        ] {
            assert!(created_route_item_ids(&[item])
                .unwrap_err()
                .to_string()
                .contains(expected));
        }
        for kind in ["Track", "Arc", "Via"] {
            let malformed = prost_types::Any {
                type_url: format!("type.googleapis.com/kiapi.board.types.{kind}"),
                value: vec![0xff],
            };
            assert!(created_route_item_ids(&[malformed]).is_err());
        }
    }

    #[tokio::test]
    async fn plan_and_apply_refuse_bad_extensions_without_touching_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let manifest = dir.path().join("manifest.json");
        let ses = dir.path().join("routing.ses");
        std::fs::write(&board, "source board").unwrap();
        std::fs::write(&manifest, "manifest").unwrap();
        std::fs::write(&ses, "session").unwrap();
        let ctx = ctx_talking_to(String::new());
        let args = json!({"board": board, "candidate_output_path": dir.path().join("candidate.kicad_pcb"), "manifest_path": manifest, "ses_path": ses});
        for field in ["board", "candidate_output_path", "ses_path"] {
            let mut invalid = args.clone();
            invalid[field] = json!(dir.path().join("wrong.txt"));
            let refused = handle_apply_specctra_ses(&invalid, &ctx).await.unwrap();
            assert!(refused.is_error);
            assert!(text(&refused).contains(field), "{}", text(&refused));
            if field != "candidate_output_path" {
                let refused = handle_plan_specctra_ses_import(&invalid, &ctx)
                    .await
                    .unwrap();
                assert!(refused.is_error);
                assert!(text(&refused).contains(field), "{}", text(&refused));
            }
        }
        assert_eq!(std::fs::read_to_string(&board).unwrap(), "source board");
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), "manifest");
        assert_eq!(std::fs::read_to_string(&ses).unwrap(), "session");
    }

    #[tokio::test]
    async fn apply_preserves_existing_candidate_and_drc_reports() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let candidate = dir.path().join("candidate.kicad_pcb");
        let drc = candidate.with_extension("drc.json");
        std::fs::write(&board, "source").unwrap();
        for path in [&candidate, &drc] {
            std::fs::write(path, "existing evidence").unwrap();
            let result = handle_apply_specctra_ses(
                &json!({"board": board, "candidate_output_path": candidate}),
                &ctx_talking_to(String::new()),
            )
            .await
            .unwrap();
            assert!(result.is_error);
            assert!(
                text(&result).contains("already exists"),
                "{}",
                text(&result)
            );
            assert_eq!(std::fs::read_to_string(path).unwrap(), "existing evidence");
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&board).unwrap(), "source");
    }

    #[tokio::test]
    async fn session_inputs_require_an_existing_manifest_and_readable_session() {
        let dir = tempfile::tempdir().unwrap();
        let ses = dir.path().join("routing.SES");
        let manifest = dir.path().join("manifest.json");
        let args = json!({"ses_path": ses, "manifest_path": manifest});
        let refusal = read_specctra_inputs(&args).await.unwrap().unwrap_err();
        assert!(text(&refusal).contains("manifest_path"));
        std::fs::write(&manifest, "manifest").unwrap();
        assert!(read_specctra_inputs(&args).await.is_err());
        std::fs::write(&ses, "session").unwrap();
        let (path, session, reverse_manifest) = read_specctra_inputs(&args).await.unwrap().unwrap();
        assert_eq!(path, ses);
        assert_eq!(session, "session");
        assert_eq!(reverse_manifest, "manifest");
    }
}

#[cfg(test)]
mod specctra_track_width_tests {
    //! Issue #84: a SES narrower than the board's minimum track width is
    //! reported by the dry run and refused before any live IPC write or
    //! candidate file.
    use super::*;
    use crate::specctra_ses::test_fixtures::{fixture, sample_ses};
    use crate::tools::pcb_board::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
    use konnect_ipc::gen::kiapi;
    use std::sync::{Arc, Mutex};

    type Served = Arc<Mutex<Vec<String>>>;

    const WIDE_WIRE: &str =
        "(wire (path F.Cu 2500 995000 -500000 1050000 -500000 1050000 -510000))";

    fn text(result: &CallToolResult) -> &str {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("text response required");
        };
        text
    }

    /// A 0.15 mm Freerouting path, as in the issue's KiCad 10.0.8 control.
    fn narrow_ses() -> String {
        sample_ses().replace(
            WIDE_WIRE,
            "(wire (path F.Cu 1500 995000 -500000 1050000 -500000 1050000 -510000))",
        )
    }

    fn write_project(board: &std::path::Path, min_track_width: serde_json::Value) {
        std::fs::write(
            board.with_extension("kicad_pro"),
            json!({"board": {"design_settings": {"rules": {"min_track_width": min_track_width}}}})
                .to_string(),
        )
        .unwrap();
    }

    /// A KiCad holding `board` whose serialized source is `source`. Every
    /// command name it receives is recorded so a test can prove that no
    /// commit or create was ever sent.
    fn spawn_live(
        board: &std::path::Path,
        source: String,
        served: Served,
    ) -> crate::test_support::MockIpcServer {
        use prost::Message;
        spawn_kicad_holding_board(board, move |command| {
            let name = command
                .type_url
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_string();
            served.lock().unwrap().push(name);
            if command.type_url.ends_with("SaveDocumentToString") {
                let request =
                    kiapi::common::commands::SaveDocumentToString::decode(command.value.as_slice())
                        .unwrap();
                return Some(konnect_ipc::builders::pack_any(
                    &kiapi::common::commands::SavedDocumentResponse {
                        document: request.document,
                        contents: source.clone(),
                    },
                    "kiapi.common.commands.SavedDocumentResponse",
                ));
            }
            None
        })
    }

    struct Inputs {
        _dir: tempfile::TempDir,
        board: std::path::PathBuf,
        source: String,
        args: serde_json::Value,
    }

    fn inputs(ses: &str) -> Inputs {
        let (dir, board, source, manifest) = fixture();
        let board = board.canonicalize().unwrap();
        let manifest_path = dir.path().join("board.konnect-manifest.json");
        let ses_path = dir.path().join("board.ses");
        std::fs::write(&manifest_path, manifest).unwrap();
        std::fs::write(&ses_path, ses).unwrap();
        let args = json!({
            "board": board,
            "manifest_path": manifest_path,
            "ses_path": ses_path,
            "candidate_output_path": dir.path().join("candidate.kicad_pcb"),
        });
        Inputs {
            _dir: dir,
            board,
            source,
            args,
        }
    }

    fn mutating(served: &Served) -> Vec<String> {
        served
            .lock()
            .unwrap()
            .iter()
            .filter(|name| {
                ["BeginCommit", "CreateItems", "EndCommit", "DeleteItems"].contains(&name.as_str())
            })
            .cloned()
            .collect()
    }

    #[tokio::test]
    async fn dry_run_reports_each_narrow_primitive_with_net_layer_width_and_basis() {
        let case = inputs(&narrow_ses());
        write_project(&case.board, json!(0.2));
        let served = Served::default();
        let server = spawn_live(&case.board, case.source.clone(), served.clone());
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_plan_specctra_ses_import(&case.args, &ctx)
            .await
            .unwrap();

        assert!(!result.is_error, "{}", text(&result));
        let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
        assert_eq!(body["importable"], false, "{body:#}");
        assert_eq!(body["success"], false);
        assert_eq!(body["plan_status"], "blocked");
        assert_eq!(body["mutated"], false);
        let check = &body["track_width_check"];
        assert_eq!(check["status"], "blocked");
        assert_eq!(check["basis"]["min_track_width_mm"], 0.2);
        assert_eq!(
            check["basis"]["setting"],
            "board.design_settings.rules.min_track_width"
        );
        assert_eq!(
            check["basis"]["source"],
            json!(case.board.with_extension("kicad_pro"))
        );
        let violations = check["violations"].as_array().unwrap();
        assert_eq!(violations.len(), 2, "{check:#}");
        for (index, violation) in violations.iter().enumerate() {
            assert_eq!(violation["primitive"], "track");
            assert_eq!(violation["index"], index);
            assert_eq!(violation["net_name"], "GND");
            assert_eq!(violation["layer"], "F.Cu");
            assert_eq!(violation["width_mm"], 0.15);
            assert_eq!(violation["min_track_width_mm"], 0.2);
        }
        let reasons = body["blocking_reasons"].as_array().unwrap();
        assert_eq!(reasons.len(), 2);
        assert!(reasons[0].as_str().unwrap().contains("GND"));
        assert!(mutating(&served).is_empty());
    }

    #[tokio::test]
    async fn dry_run_at_the_board_minimum_is_importable() {
        let case = inputs(sample_ses());
        write_project(&case.board, json!(0.25));
        let served = Served::default();
        let server = spawn_live(&case.board, case.source.clone(), served.clone());
        let ctx = ctx_talking_to(server.address().to_string());

        let result = handle_plan_specctra_ses_import(&case.args, &ctx)
            .await
            .unwrap();

        assert!(!result.is_error, "{}", text(&result));
        let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
        assert_eq!(body["success"], true, "{body:#}");
        assert_eq!(body["importable"], true);
        assert_eq!(body["plan_status"], "ready");
        assert_eq!(body["track_width_check"]["status"], "pass");
        assert_eq!(body["track_width_check"]["violations"], json!([]));
        assert_eq!(body["blocking_reasons"], json!([]));
        assert_eq!(body["track_count"], 2);
    }

    #[tokio::test]
    async fn apply_refuses_a_narrow_session_before_any_ipc_write_or_candidate() {
        let case = inputs(&narrow_ses());
        write_project(&case.board, json!(0.2));
        let served = Served::default();
        let server = spawn_live(&case.board, case.source.clone(), served.clone());
        let ctx = ctx_talking_to(server.address().to_string());
        let candidate =
            std::path::PathBuf::from(case.args["candidate_output_path"].as_str().unwrap());

        let result = handle_apply_specctra_ses(&case.args, &ctx).await.unwrap();

        assert!(result.is_error, "{}", text(&result));
        let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
        assert_eq!(body["error"]["kind"], "plan_blocked", "{body:#}");
        assert_eq!(body["error"]["operation"], "apply_specctra_ses");
        let reasons = body["error"]["reasons"].as_array().unwrap();
        assert_eq!(reasons.len(), 2);
        let reason = reasons[0].as_str().unwrap();
        for needle in ["GND", "F.Cu", "0.15", "0.2", "min_track_width"] {
            assert!(reason.contains(needle), "{needle} missing from {reason}");
        }
        assert!(
            served
                .lock()
                .unwrap()
                .iter()
                .any(|name| name == "SaveDocumentToString"),
            "the plan was bound to the live board"
        );
        assert!(mutating(&served).is_empty(), "{:?}", served.lock().unwrap());
        assert!(!candidate.exists());
        assert!(!candidate.with_extension("drc.json").exists());
        assert_eq!(std::fs::read_to_string(&case.board).unwrap(), case.source);
    }

    #[tokio::test]
    async fn an_unreadable_board_minimum_refuses_before_contacting_kicad() {
        for project in [None, Some(json!("0.2")), Some(json!(-0.1))] {
            let case = inputs(sample_ses());
            if let Some(value) = project {
                write_project(&case.board, value);
            }
            let served = Served::default();
            let server = spawn_live(&case.board, case.source.clone(), served.clone());
            let ctx = ctx_talking_to(server.address().to_string());
            for result in [
                handle_plan_specctra_ses_import(&case.args, &ctx)
                    .await
                    .unwrap(),
                handle_apply_specctra_ses(&case.args, &ctx).await.unwrap(),
            ] {
                assert!(result.is_error, "{}", text(&result));
                let body: serde_json::Value = serde_json::from_str(text(&result)).unwrap();
                assert_eq!(body["error"]["kind"], "plan_blocked", "{body:#}");
                assert!(text(&result).contains("min_track_width"), "{body:#}");
            }
            assert!(
                served.lock().unwrap().is_empty(),
                "{:?}",
                served.lock().unwrap()
            );
        }
    }
}

#[cfg(test)]
mod coverage_legacy_net_no_write {
    use super::*;
    use crate::tools::pcb_board::board_mock::ctx_talking_to;

    #[tokio::test]
    async fn adding_an_existing_legacy_net_preserves_its_id_and_all_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let source = "(kicad_pcb (version 20240108) (net invalid \"X\") (net 7 \"GND\"))";
        std::fs::write(&board, source).unwrap();
        let result = handle_add_net(
            &json!({"board":board,"net_name":"GND"}),
            &ctx_talking_to(String::new()),
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("text expected")
        };
        let result: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(result["created"], false);
        assert_eq!(result["net_id"], 7);
        assert_eq!(std::fs::read_to_string(board).unwrap(), source);
    }
}
