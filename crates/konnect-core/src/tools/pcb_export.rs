//! `pcb_export` toolset — Gerber, PDF, SVG, 3D, BOM, netlist, position file, DRC,
//! zone refill, and DXF/GenCAD/IPC-2581/ODB++ interchange formats.
//!
//! Most operations delegate to `kicad-cli` via the `cli` module. `refill_zones`
//! and revision-bound Specctra export use the KiCad IPC API.

use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;
use crate::tools::{get_path, require_array, with_ipc, ToolContext, ToolDef};
use anyhow::Context;
use konnect_sexp::geometry::round6;
use serde_json::json;
use std::path::{Path, PathBuf};

use super::cli;

// ─── Severity filter helpers ──────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum FabricationUnits {
    Mm,
    In,
}

impl FabricationUnits {
    const OPTIONS: [Self; 2] = [Self::Mm, Self::In];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Mm => "mm",
            Self::In => "in",
        }
    }
}

#[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum OdbCompression {
    Zip,
    None,
    Tgz,
}

impl OdbCompression {
    const OPTIONS: [Self; 3] = [Self::Zip, Self::None, Self::Tgz];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::None => "none",
            Self::Tgz => "tgz",
        }
    }
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "error" => 2,
        "warning" => 1,
        _ => 0,
    }
}

fn invalid_export_argument(field: &str, reason: impl Into<String>) -> CallToolResult {
    let reason = reason.into();
    CallToolResult::error_kind(
        crate::mcp::error::ToolErrorKind::InvalidArgument {
            field: field.to_string(),
            reason: reason.clone(),
        },
        format!("Argument '{field}' is invalid: {reason}"),
    )
}

pub(crate) fn optional_string_array(
    args: &serde_json::Value,
    field: &str,
) -> Result<Vec<String>, CallToolResult> {
    let Some(value) = args.get(field) else {
        return Ok(Vec::new());
    };
    let Some(values) = value.as_array() else {
        return Err(invalid_export_argument(field, "must be an array"));
    };
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value.as_str().map(String::from).ok_or_else(|| {
                invalid_export_argument(&format!("{field}[{index}]"), "must be a layer name string")
            })
        })
        .collect()
}

const FRONT_PLOT_LAYERS: [&str; 5] = ["F.Cu", "F.Paste", "F.SilkS", "F.Mask", "Edge.Cuts"];

async fn pcb_plot_layers(
    board: &Path,
    args: &serde_json::Value,
) -> Result<Vec<String>, CallToolResult> {
    use konnect_ipc::builders::{layer_from_name, layer_name};

    let requested = optional_string_array(args, "layers")?;
    let source = tokio::fs::read_to_string(board).await.map_err(|error| {
        invalid_export_argument("board", format!("cannot read its plot layers: {error}"))
    })?;
    let parsed = konnect_sexp::parse_sexp(&source).map_err(|error| {
        invalid_export_argument("board", format!("cannot read its plot layers: {error}"))
    })?;
    let board_layers = konnect_sexp::layers::layers(&parsed);
    let enabled = |canonical: &str| board_layers.iter().any(|layer| layer.name == canonical);
    if requested.is_empty() {
        let selected: Vec<_> = FRONT_PLOT_LAYERS
            .into_iter()
            .filter(|name| enabled(name))
            .map(String::from)
            .collect();
        if selected.is_empty() {
            return Err(invalid_export_argument(
                "board",
                "no front plot layer is enabled",
            ));
        }
        return Ok(selected);
    }

    let mut selected = Vec::with_capacity(requested.len());
    for (index, name) in requested.iter().enumerate() {
        let canonical = if let Some(layer) = layer_name(layer_from_name(name.trim())) {
            if !enabled(layer) {
                return Err(invalid_export_argument(
                    &format!("layers[{index}]"),
                    format!("'{name}' is not enabled on the board"),
                ));
            }
            layer
        } else {
            // Resolve user-facing names from the saved layer table. KiCad can
            // silently drop unknown or disabled names in a mixed selection.
            let mut matching = board_layers
                .iter()
                .filter(|layer| layer.user_name.as_deref() == Some(name.as_str()));
            matching
                .next()
                .filter(|_| matching.next().is_none())
                .and_then(|layer| layer_name(layer_from_name(&layer.name)))
                .ok_or_else(|| {
                    invalid_export_argument(
                        &format!("layers[{index}]"),
                        format!("'{name}' is not an unambiguous KiCad layer or board layer alias"),
                    )
                })?
        };
        if !selected.iter().any(|name| name == canonical) {
            selected.push(canonical.to_owned());
        }
    }
    Ok(selected)
}

/// Default Gerber selection for a fabrication package: every enabled copper
/// layer plus solder mask, silkscreen, and the board outline. It deliberately
/// excludes drawings, comments, adhesive, courtyard, fab, and margin layers.
pub(crate) fn standard_gerber_layers(board_source: &str) -> anyhow::Result<Vec<String>> {
    let board = konnect_sexp::parser::parse_sexp(board_source)?;
    let layers = konnect_sexp::layers::layers(&board)
        .into_iter()
        .filter(|layer| {
            layer.is_copper()
                || matches!(
                    layer.name.as_str(),
                    "F.Mask" | "B.Mask" | "F.SilkS" | "B.SilkS" | "Edge.Cuts"
                )
        })
        .map(|layer| layer.name)
        .collect::<Vec<_>>();
    if layers.is_empty() {
        anyhow::bail!("board declares no standard fabrication layers");
    }
    Ok(layers)
}

pub(crate) fn validate_position_values(
    format: &str,
    side: &str,
    units: &str,
) -> Result<(), (&'static str, String)> {
    if !matches!(format, "csv" | "gerber") {
        return Err((
            "format",
            format!("must be 'csv' or 'gerber', got '{format}'"),
        ));
    }
    if !matches!(side, "front" | "back" | "both") {
        return Err((
            "side",
            format!("must be 'front', 'back', or 'both', got '{side}'"),
        ));
    }
    if !matches!(units, "mm" | "in") {
        return Err(("units", format!("must be 'mm' or 'in', got '{units}'")));
    }
    if format == "gerber" && side == "both" {
        return Err((
            "side",
            "Gerber position output supports only 'front' or 'back'".to_string(),
        ));
    }
    Ok(())
}

// ─── Tool definitions ─────────────────────────────────────────────────────────

pub fn tools() -> Vec<ToolDef> {
    vec![
        tool!(
            "export_gerber",
            "Export Gerber production files using kicad-cli. By default Konnect selects all \
             enabled copper layers, masks, silkscreens, and Edge.Cuts while excluding \
             documentation-only layers.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output_dir": { "type": "string", "description": "Directory to write Gerber files into" },
                    "layers": {
                        "type": "array",
                        "description": "Exact layer names to export. Omit or pass an empty array to auto-select enabled copper, F/B.Mask, F/B.SilkS, and Edge.Cuts.",
                        "items": { "type": "string" }
                    },
                    "drill_file": { "type": "boolean", "description": "Also generate Excellon drill file", "default": true }
                },
                "required": ["board", "output_dir"]
            }),
            |args, ctx| async move { handle_export_gerber(args, ctx).await }
        ),
        tool!(
            "export_pdf",
            "Export the PCB layout to a PDF file using kicad-cli.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output PDF file path" },
                    "layers": {
                        "type": "array",
                        "description": "Canonical layer names or saved-board layer aliases. Omit or use [] for F.Cu, F.Paste, F.SilkS, F.Mask, Edge.Cuts.",
                        "items": { "type": "string" }
                    },
                    "black_and_white": { "type": "boolean", "description": "Render in black and white", "default": false }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_pdf(args, ctx).await }
        ),
        tool!(
            "export_svg",
            "Export the PCB layout to an SVG file using kicad-cli.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output SVG file path" },
                    "layers": {
                        "type": "array",
                        "description": "Canonical layer names or saved-board layer aliases. Omit or use [] for F.Cu, F.Paste, F.SilkS, F.Mask, Edge.Cuts.",
                        "items": { "type": "string" }
                    },
                    "black_and_white": { "type": "boolean", "description": "Render in black and white", "default": false }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_svg(args, ctx).await }
        ),
        tool!(
            "export_3d",
            "Export the PCB as a 3D model (STEP or VRML) using kicad-cli.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output file path (.step or .wrl)" },
                    "format": {
                        "type": "string",
                        "description": "Export format: 'step' (default) or 'vrml'",
                        "default": "step"
                    },
                    "include_unspecified": {
                        "type": "boolean",
                        "description": "Include footprints with unspecified 3D models",
                        "default": false
                    }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_3d(args, ctx).await }
        ),
        tool!(
            "export_bom",
            "Generate a Bill of Materials (BOM) CSV from the schematic's component data.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file (BOM uses schematic data)" },
                    "output": { "type": "string", "description": "Output CSV file path" },
                    "format": {
                        "type": "string",
                        "enum": ["csv"],
                        "description": "BOM format. KiCad 10's schematic BOM export is CSV.",
                        "default": "csv"
                    },
                    "fields": {
                        "type": "string",
                        "description": "Ordered, comma-separated columns to export, e.g. 'Reference,Value,Footprint,MPN,${QUANTITY}'. Any schematic field name works — this is how MPN/LCSC columns reach the fab. Omit for KiCAD's default Reference,Value,Footprint,QUANTITY,DNP."
                    },
                    "labels": {
                        "type": "string",
                        "description": "Ordered, comma-separated column headings matching 'fields'. Omit to label each column with its field name."
                    },
                    "group_by": {
                        "type": "string",
                        "description": "Comma-separated fields whose matching references collapse into one row, e.g. 'Value,Footprint'. Omit for one row per symbol."
                    },
                    "exclude_dnp": {
                        "type": "boolean",
                        "description": "Exclude 'Do Not Place' components",
                        "default": true
                    }
                },
                "required": ["schematic", "output"]
            }),
            |args, ctx| async move { handle_export_bom(args, ctx).await }
        ),
        tool!(
            "export_netlist",
            "Export IPC-D-356 from the saved PCB, or export a KiCad netlist from the saved schematic. \
             KiCad format resolves a PCB input to its same-stem schematic; source reports the file read.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb, or a .kicad_sch path for kicad format" },
                    "output": { "type": "string", "description": "Output netlist file path" },
                    "format": {
                        "type": "string",
                        "description": "kicad uses the schematic; ipc and ipcd356 use the PCB.",
                        "enum": ["kicad", "ipc", "ipcd356"],
                        "default": "kicad"
                    }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_netlist(args, ctx).await }
        ),
        tool!(
            "export_specctra_dsn",
            "Export a Specctra DSN routing job from an exact open KiCad PCB Editor revision. \
             The default Rust profile supports two copper layers, front-side components, \
             circular, rectangular, roundrect and oval pads, and locked tracks and vias. \
             It refuses unsupported padstacks and custom rules. An authenticated KiCad 10 \
             ActionPlugin may export a native DSN. For a board outside the SES profile, it \
             emits a snapshot-bound export receipt with ses_importable:false.",
            json!({
                "type": "object",
                "properties": {
                    "board": {
                        "type": "string",
                        "description": "Path to the .kicad_pcb file currently open in KiCad PCB Editor"
                    },
                    "output": {
                        "type": "string",
                        "description": "New .dsn file path. Existing files are never replaced."
                    },
                    "manifest_output_path": {
                        "type": "string",
                        "description": "Optional new reverse-manifest or native export receipt JSON path. Defaults to <output>.konnect.json. Existing files are never replaced."
                    },
                    "native_bridge_mode": {
                        "type": "string",
                        "enum": ["prefer", "require", "disable"],
                        "default": "disable",
                        "description": "KiCad 10 native-export policy. Rust-only 'disable' is the default; 'prefer' explicitly opts into the enabled authenticated ActionPlugin bridge with the Rust exporter as fallback; 'require' refuses fallback."
                    }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_specctra_dsn(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "export_position_file",
            "Generate a component placement (pick-and-place) position file for SMT assembly. \
             KiCad automatically omits footprints marked exclude_from_pos_files.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output position file path" },
                    "format": {
                        "type": "string",
                        "description": "File format: 'csv' (default) or 'gerber'",
                        "enum": ["csv", "gerber"],
                        "default": "csv"
                    },
                    "side": {
                        "type": "string",
                        "description": "Board side: 'front', 'back', or 'both'",
                        "enum": ["front", "back", "both"],
                        "default": "both"
                    },
                    "units": {
                        "type": "string",
                        "description": "Coordinate units for CSV: 'mm' (default) or 'in'. Gerber position output has format-defined units.",
                        "enum": ["mm", "in"],
                        "default": "mm"
                    }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_position_file(args, ctx).await }
        ),
        tool!(
            "export_dxf",
            "Export the PCB to DXF using kicad-cli, one file per requested layer. \
             Useful for mechanical CAD interchange (enclosures, panelization, laser cutting).",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output_dir": { "type": "string", "description": "Directory to write DXF files into (one per layer)" },
                    "layers": {
                        "type": "array",
                        "description": "Layer names to export, e.g. ['Edge.Cuts', 'F.Cu']",
                        "items": { "type": "string" }
                    }
                },
                "required": ["board", "output_dir", "layers"]
            }),
            |args, ctx| async move { handle_export_dxf(args, ctx).await }
        ),
        tool!(
            "export_gencad",
            "Export the PCB in GenCAD format using kicad-cli. GenCAD is accepted by some \
             CAM and test-fixture tooling as an alternative to a raw Gerber bundle.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output .cad file path" }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_gencad(args, ctx).await }
        ),
        tool!(
            "export_ipc2581",
            "Export the PCB in IPC-2581 format using kicad-cli. IPC-2581 is a unified \
             fabrication/assembly/test data format accepted by many contract manufacturers \
             as an alternative to a Gerber + drill + BOM + pick-and-place bundle.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output file path (.xml)" },
                    "units": { "type": "string", "enum": FabricationUnits::OPTIONS, "description": "Output units: 'mm' (default) or 'in'", "default": "mm" },
                    "compress": { "type": "boolean", "description": "Compress the output into a zip archive", "default": false }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_ipc2581(args, ctx).await }
        ),
        tool!(
            "export_odb",
            "Export the PCB in ODB++ format using kicad-cli. ODB++ is a unified fabrication \
             data format accepted by many fab houses as an alternative to a Gerber + drill bundle.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Output file path" },
                    "units": { "type": "string", "enum": FabricationUnits::OPTIONS, "description": "Output units: 'mm' (default) or 'in'", "default": "mm" },
                    "compression": { "type": "string", "enum": OdbCompression::OPTIONS, "description": "Compression mode: 'zip' (default), 'none', or 'tgz'", "default": "zip" }
                },
                "required": ["board", "output"]
            }),
            |args, ctx| async move { handle_export_odb(args, ctx).await }
        ),
        tool!(
            "refill_zones",
            "Refill all copper pour zones on the board. KiCad IPC refills the complete board; per-zone selection is not available.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" }
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_refill_zones(args, ctx).await }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
        tool!(
            "get_drc_violations",
            "Run the Design Rule Check (DRC) on the PCB and return a list of violations. \
             Provided in `pcb_export` because the output is handy to bundle alongside \
             Gerbers when preparing a build package. For interactive / iterative DRC \
             work, prefer `run_drc` (verification toolset) — same kicad-cli check, \
             cleaner summary with error/warning counts.",
            json!({
                "type": "object",
                "properties": {
                    "board": { "type": "string", "description": "Path to .kicad_pcb file" },
                    "output": { "type": "string", "description": "Optional path to write DRC report JSON" },
                    "sync_live_board": { "type": "boolean", "default": false, "description": "Bind the requested open board, optionally refill, save and verify its persisted snapshot before CLI DRC. Finish other mutations first." },
                    "refill_zones": { "type": "boolean", "default": false, "description": "Refill before checking: persisted IPC fill with sync_live_board, analysis-only CLI fill otherwise." },
                    "severity": {
                        "type": "string",
                        "enum": cli::ReportSeverity::OPTIONS,
                        "description": "Minimum severity to include: 'error', 'warning' (default), 'info'",
                        "default": "warning"
                    }
                },
                "required": ["board"]
            }),
            |args, ctx| async move { handle_get_drc_violations(args, ctx).await }
        ),
    ]
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

async fn handle_export_gerber(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output_dir = get_path(args, "output_dir")?;
    let drill = args["drill_file"].as_bool().unwrap_or(true);
    cli::ensure_export_destination_is_not_design_file(&output_dir)?;

    let requested_layers = match optional_string_array(args, "layers") {
        Ok(layers) => layers,
        Err(error) => return Ok(error),
    };
    let layers = if requested_layers.is_empty() {
        let board_source = tokio::fs::read_to_string(&board).await?;
        standard_gerber_layers(&board_source)?
    } else {
        requested_layers
    };
    let layer_refs = layers.iter().map(String::as_str).collect::<Vec<_>>();

    // Ensure output dir exists
    tokio::fs::create_dir_all(&output_dir).await?;

    let cli = &ctx.config.kicad_cli;
    let mut verified_files = cli::export_gerber(cli, &board, &output_dir, &layer_refs).await?;

    if drill {
        // kicad-cli also has a dedicated drill export. Its --output is a
        // directory: the gerber directory itself, so the PTH and NPTH files
        // land beside the gerbers the way a fab expects them. The previous
        // `output_dir.join("drill.drl")` made KiCad create a *directory*
        // called drill.drl and bury the drill files inside it, where the
        // listing below never saw them.
        verified_files.extend(cli::export_drill(cli, &board, &output_dir).await?);
    }

    // Report only files that this export path verified as regular and
    // non-empty; never echo a directory listing containing stale artifacts.
    let mut files = verified_files
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().to_string())
        .collect::<Vec<_>>();
    files.sort();

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "output_dir": output_dir.to_str().unwrap_or(""),
            "layers": layers,
            "files": files
        }))
        .unwrap(),
    ))
}

async fn handle_export_pdf(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;

    let layers = match pcb_plot_layers(&board, args).await {
        Ok(layers) => layers,
        Err(error) => return Ok(error),
    };
    let layer_refs: Vec<&str> = layers.iter().map(|s| s.as_str()).collect();
    let black_and_white = args["black_and_white"].as_bool().unwrap_or(false);

    let cli = &ctx.config.kicad_cli;
    cli::export_pdf(cli, &board, &output, &layer_refs, black_and_white).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "output": output.to_str().unwrap_or(""),
            "layers_used": layers,
            "black_and_white": black_and_white
        }))
        .unwrap(),
    ))
}

async fn handle_export_svg(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;

    let layers = match pcb_plot_layers(&board, args).await {
        Ok(layers) => layers,
        Err(error) => return Ok(error),
    };
    let layer_refs: Vec<&str> = layers.iter().map(|s| s.as_str()).collect();
    let black_and_white = args["black_and_white"].as_bool().unwrap_or(false);

    let cli = &ctx.config.kicad_cli;
    cli::export_svg_pcb(cli, &board, &output, &layer_refs, black_and_white).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "output": output.to_str().unwrap_or(""),
            "layers_used": layers,
            "black_and_white": black_and_white
        }))
        .unwrap(),
    ))
}

async fn handle_export_3d(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;
    let format = args["format"].as_str().unwrap_or("step");
    let include_unspecified = args["include_unspecified"].as_bool().unwrap_or(false);

    let cli = &ctx.config.kicad_cli;
    cli::export_3d(cli, &board, &output, format, include_unspecified).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "format": format,
            "include_unspecified": include_unspecified,
            "output": output.to_str().unwrap_or("")
        }))
        .unwrap(),
    ))
}

async fn handle_export_bom(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let schematic = get_path(args, "schematic")?;
    let output = get_path(args, "output")?;
    let format = args["format"].as_str().unwrap_or("csv");
    if format != "csv" {
        let reason = format!("only 'csv' is supported, got '{format}'");
        return Ok(CallToolResult::error_kind(
            crate::mcp::error::ToolErrorKind::InvalidArgument {
                field: "format".to_string(),
                reason: reason.clone(),
            },
            format!("Argument 'format' is invalid: {reason}"),
        ));
    }
    let options = cli::BomOptions {
        fields: args["fields"].as_str(),
        labels: args["labels"].as_str(),
        group_by: args["group_by"].as_str(),
        // The schema has advertised this default since the tool shipped; the
        // handler never read it, so DNP parts landed in every BOM.
        exclude_dnp: args["exclude_dnp"].as_bool().unwrap_or(true),
    };

    let cli = &ctx.config.kicad_cli;
    cli::export_bom(cli, &schematic, &output, &options).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "output": output.to_str().unwrap_or(""),
            "format": format,
            "fields": options.fields,
            "exclude_dnp": options.exclude_dnp
        }))
        .unwrap(),
    ))
}

async fn handle_export_netlist(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;
    let format = match args.get("format") {
        None => "kicad",
        Some(value) => match value.as_str() {
            Some(format @ ("kicad" | "ipc" | "ipcd356")) => format,
            _ => {
                return Ok(invalid_export_argument(
                    "format",
                    "must be kicad, ipc, or ipcd356",
                ));
            }
        },
    };
    let source = match format {
        "kicad" if extension_is(&board, "kicad_sch") => board.clone(),
        "kicad" if extension_is(&board, "kicad_pcb") => board.with_extension("kicad_sch"),
        "ipc" | "ipcd356" if extension_is(&board, "kicad_pcb") => board.clone(),
        _ => {
            return Ok(invalid_export_argument(
                "board",
                "use a .kicad_pcb for IPC-D-356 or a .kicad_pcb/.kicad_sch for kicad",
            ));
        }
    };
    if !source.is_file() {
        let detail = if format == "kicad" {
            "pass a saved schematic explicitly or call generate_netlist with the schematic path"
        } else {
            "pass a saved PCB"
        };
        return Ok(invalid_export_argument(
            "board",
            format!("export source {} is not a file; {detail}", source.display()),
        ));
    }
    if [&board, &source].into_iter().any(|input| {
        output == *input
            || output.canonicalize().is_ok_and(|destination| {
                input
                    .canonicalize()
                    .is_ok_and(|source| source == destination)
            })
    }) {
        return Ok(invalid_export_argument(
            "output",
            "must differ from the design input",
        ));
    }

    cli::export_native_netlist(&ctx.config.kicad_cli, &source, &output, format == "kicad").await?;

    Ok(CallToolResult::json(&json!({
        "success": true,
        "format": format,
        "output": output,
        "source": source,
    })))
}

fn extension_is(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
}

fn default_specctra_manifest_path(output_path: &Path) -> PathBuf {
    let mut name = output_path.as_os_str().to_os_string();
    name.push(".konnect.json");
    PathBuf::from(name)
}

fn existing_export_targets(paths: &[&Path]) -> Vec<String> {
    paths
        .iter()
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect()
}

fn write_specctra_export_pair(
    output_path: &Path,
    dsn: &str,
    manifest_output_path: &Path,
    manifest: &str,
) -> anyhow::Result<()> {
    if let Some(parent) = output_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create DSN output directory {}", parent.display()))?;
    }
    if let Some(parent) = manifest_output_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create manifest output directory {}", parent.display()))?;
    }

    // Both writes are create-new and individually atomic. If the second write
    // loses a race, remove only the exact DSN this call just created so callers
    // never receive half of a routing job.
    konnect_sexp::write_new_atomic(output_path, dsn)
        .with_context(|| format!("create DSN {}", output_path.display()))?;
    if let Err(error) = konnect_sexp::write_new_atomic(manifest_output_path, manifest) {
        let cleanup = std::fs::remove_file(output_path);
        if let Err(cleanup_error) = cleanup {
            return Err(anyhow::anyhow!(error)).context(format!(
                "create manifest {} failed and cleanup of newly-created DSN {} also failed: {cleanup_error}",
                manifest_output_path.display(),
                output_path.display()
            ));
        }
        return Err(anyhow::anyhow!(error))
            .with_context(|| format!("create manifest {}", manifest_output_path.display()));
    }
    Ok(())
}

fn resolve_native_bridge_mode(args: &serde_json::Value) -> &str {
    args["native_bridge_mode"].as_str().unwrap_or("disable")
}

async fn handle_export_specctra_dsn(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board_path = get_path(args, "board")?;
    let output_path = get_path(args, "output")?;
    let manifest_output_path = args["manifest_output_path"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| default_specctra_manifest_path(&output_path));
    let native_bridge_mode = resolve_native_bridge_mode(args);

    for (field, destination) in [
        ("output", &output_path),
        ("manifest_output_path", &manifest_output_path),
    ] {
        if let Err(error) = cli::ensure_export_destination_is_not_design_file(destination) {
            return Ok(invalid_export_argument(field, error.to_string()));
        }
    }

    if !extension_is(&board_path, "kicad_pcb") {
        return Ok(invalid_export_argument(
            "board",
            "must have the .kicad_pcb extension",
        ));
    }
    if !extension_is(&output_path, "dsn") {
        return Ok(invalid_export_argument(
            "output",
            "must have the .dsn extension",
        ));
    }
    if output_path == manifest_output_path {
        return Ok(invalid_export_argument(
            "manifest_output_path",
            "must not name the DSN output path",
        ));
    }
    if !matches!(native_bridge_mode, "prefer" | "require" | "disable") {
        return Ok(invalid_export_argument(
            "native_bridge_mode",
            "must be 'prefer', 'require', or 'disable'",
        ));
    }
    let conflicts = existing_export_targets(&[&output_path, &manifest_output_path]);
    if !conflicts.is_empty() {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::Conflict {
                paths: conflicts.clone(),
            },
            format!(
                "Specctra export is non-destructive; remove or choose new output paths: {}",
                conflicts.join(", ")
            ),
        ));
    }
    let board_path = board_path
        .canonicalize()
        .with_context(|| format!("resolve board {}", board_path.display()))?;
    let custom_rules_path = board_path.with_extension("kicad_dru");
    let custom_rules_reason = format!(
        "custom DRC rules are outside the first supported routing profile ({})",
        custom_rules_path.display()
    );
    let had_custom_rules = custom_rules_path.is_file();
    if native_bridge_mode == "disable" && had_custom_rules {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::HandlerError {
                reason: custom_rules_reason.clone(),
            },
            format!("Specctra export refused: {custom_rules_reason}"),
        ));
    }
    let requested = board_path.clone();
    let source_snapshot = match with_ipc(ctx.config.ipc_address.clone(), move |client| {
        client.save_document_to_string_in(client.find_open_board(&requested)?)
    })
    .await?
    {
        Ok(source) => source,
        Err(reason) => {
            return Ok(CallToolResult::error(format!(
                "Specctra export refused: {reason}"
            )))
        }
    };

    // Try the native exporter before inspecting Rust-only profile restrictions.
    let mut bridge_diagnostics = Vec::new();
    let native = if native_bridge_mode == "disable" {
        None
    } else {
        let attempt = crate::native_specctra_bridge::try_export(&board_path).await;
        bridge_diagnostics = attempt.diagnostics;
        if native_bridge_mode == "require" && attempt.export.is_none() {
            return Ok(CallToolResult::error(format!(
                "KiCad 10 native Specctra bridge was required but unavailable: {}",
                bridge_diagnostics.join("; ")
            )));
        }
        attempt.export
    };

    let has_custom_rules = had_custom_rules || custom_rules_path.is_file();
    let requested = board_path.clone();
    let expected = source_snapshot.clone();
    let rules =
        match with_ipc(ctx.config.ipc_address.clone(), move |client| {
            let document = client.find_open_board(&requested)?;
            if client.save_document_to_string_in(document.clone())? != expected {
                return Ok(None);
            }
            if has_custom_rules {
                return Ok(Some(None));
            }
            let rules = client.get_effective_routing_rules_in(document.clone());
            if client.save_document_to_string_in(document)? != expected {
                return Ok(None);
            }
            Ok(Some(Some(rules)))
        })
        .await?
        {
            Ok(Some(rules)) => rules,
            Ok(None) => return Ok(CallToolResult::error_kind(
                ToolErrorKind::Conflict {
                    paths: vec![board_path.display().to_string()],
                },
                "KiCad board changed during Specctra export; retry from a stable editor revision",
            )),
            Err(reason) => {
                return Ok(CallToolResult::error(format!(
                    "Specctra export refused: {reason}"
                )))
            }
        };
    let baseline = match rules {
        Some(rules) => rules
            .context("capture effective KiCad routing rules")
            .and_then(|rules| crate::specctra::export_dsn(&board_path, &source_snapshot, &rules)),
        None => Err(anyhow::anyhow!(custom_rules_reason)),
    };

    let mut method = "kicad_ipc_snapshot";
    let mut bridge_pid = None;
    let mut bridge_protocol_version = None;
    let export = if let Some(native) = native {
        let adopted = match &baseline {
            Ok(baseline) => crate::specctra::adopt_native_dsn(baseline.clone(), native.dsn),
            Err(reason) => crate::specctra::native_export_only(
                &board_path,
                &source_snapshot,
                native.dsn,
                &format!("{reason:#}"),
            ),
        };
        match adopted {
            Ok(export) => {
                method = "kicad10_native_actionplugin";
                bridge_pid = Some(native.plugin_pid);
                bridge_protocol_version = Some(native.protocol_version);
                export
            }
            Err(error) if native_bridge_mode == "prefer" && baseline.is_ok() => {
                bridge_diagnostics.push(format!(
                    "native DSN semantic validation failed; used Rust fallback: {error:#}"
                ));
                baseline.expect("checked available Rust fallback")
            }
            Err(error) => {
                return Ok(CallToolResult::error(format!(
                    "KiCad native Specctra export failed semantic validation: {error:#}"
                )))
            }
        }
    } else {
        match baseline {
            Ok(export) => export,
            Err(error) => {
                return Ok(CallToolResult::error(format!(
                    "Specctra export refused: {error:#}"
                )))
            }
        }
    };

    let output_for_write = output_path.clone();
    let manifest_for_write = manifest_output_path.clone();
    let dsn_for_write = export.dsn.clone();
    let manifest_text_for_write = export.manifest.clone();
    crate::tools::blocking_work::spawn_tracked_blocking(move || {
        write_specctra_export_pair(
            &output_for_write,
            &dsn_for_write,
            &manifest_for_write,
            &manifest_text_for_write,
        )
    })
    .await
    .map_err(|error| anyhow::anyhow!("Specctra output writer panicked: {error}"))??;

    Ok(CallToolResult::text(
        json!({
            "success": true,
            "method": method,
            "native_bridge_mode": native_bridge_mode,
            "native_bridge_pid": bridge_pid,
            "native_bridge_protocol_version": bridge_protocol_version,
            "native_bridge_diagnostics": bridge_diagnostics,
            "board": board_path,
            "output": output_path,
            "manifest_output_path": manifest_output_path,
            "source_sha256": export.source_sha256,
            "ses_importable": export.ses_importable,
            "component_count": export.component_count,
            "pad_count": export.pad_count,
            "net_count": export.net_count,
            "routing_class_count": export.class_count,
            "capabilities": {
                "dsn_export_available": true,
                "ses_import_available": export.ses_importable,
                "freerouting_bridge_available": false,
                "source_revision_bound": true,
                "supported_profile": export.ses_importable.then_some(
                    "two_layer_front_side_circle_rect_roundrect_oval_no_unlocked_routing_or_zones"
                )
            }
        })
        .to_string(),
    ))
}

async fn handle_export_position_file(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;
    let format = args["format"].as_str().unwrap_or("csv");
    let side = args["side"].as_str().unwrap_or("both");
    let units = args["units"].as_str().unwrap_or("mm");

    if let Err((field, reason)) = validate_position_values(format, side, units) {
        return Ok(invalid_export_argument(field, reason));
    }

    let cli = &ctx.config.kicad_cli;
    cli::export_position_file(cli, &board, &output, format, units, side).await?;

    let mut result = json!({
        "success": true,
        "format": format,
        "side": side,
        "output": output.to_str().unwrap_or("")
    });
    if format != "gerber" {
        result["units"] = json!(units);
    }
    Ok(CallToolResult::text(
        serde_json::to_string(&result).unwrap(),
    ))
}

async fn handle_export_dxf(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output_dir = get_path(args, "output_dir")?;
    cli::ensure_export_destination_is_not_design_file(&output_dir)?;
    // Required here, unlike `export_pdf`/`export_svg` where it is genuinely
    // optional. An omitted `layers` became an empty vec, and `cli.rs` only
    // passes `--layers` when the list is non-empty — so the flag vanished from
    // the kicad-cli command line and kicad-cli applied its own default layer
    // set. Files appeared in `output_dir` and the tool reported success for an
    // export nobody specified (#218).
    let layers: Vec<String> = match require_array(args, "layers") {
        Ok(a) => a
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        Err(e) => return Ok(e),
    };
    let layer_refs: Vec<&str> = layers.iter().map(|s| s.as_str()).collect();

    tokio::fs::create_dir_all(&output_dir).await?;

    let cli = &ctx.config.kicad_cli;
    cli::export_dxf(cli, &board, &output_dir, &layer_refs).await?;

    let mut files = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(&output_dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            files.push(entry.file_name().to_string_lossy().to_string());
        }
    }
    files.sort();

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "output_dir": output_dir.to_str().unwrap_or(""),
            "files": files
        }))
        .unwrap(),
    ))
}

async fn handle_export_gencad(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;

    let cli = &ctx.config.kicad_cli;
    cli::export_gencad(cli, &board, &output).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "output": output.to_str().unwrap_or("")
        }))
        .unwrap(),
    ))
}

async fn handle_export_ipc2581(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;
    let units = match super::optional_enum(
        args,
        "units",
        &FabricationUnits::OPTIONS,
        FabricationUnits::Mm,
    ) {
        Ok(units) => units.as_str(),
        Err(error) => return Ok(error),
    };
    let compress = args["compress"].as_bool().unwrap_or(false);

    let cli = &ctx.config.kicad_cli;
    cli::export_ipc2581(cli, &board, &output, units, compress).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "units": units,
            "compressed": compress,
            "output": output.to_str().unwrap_or("")
        }))
        .unwrap(),
    ))
}

async fn handle_export_odb(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let output = get_path(args, "output")?;
    let units = match super::optional_enum(
        args,
        "units",
        &FabricationUnits::OPTIONS,
        FabricationUnits::Mm,
    ) {
        Ok(units) => units.as_str(),
        Err(error) => return Ok(error),
    };
    let compression = match super::optional_enum(
        args,
        "compression",
        &OdbCompression::OPTIONS,
        OdbCompression::Zip,
    ) {
        Ok(compression) => compression.as_str(),
        Err(error) => return Ok(error),
    };

    let cli = &ctx.config.kicad_cli;
    cli::export_odb(cli, &board, &output, units, compression).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "units": units,
            "compression": compression,
            "output": output.to_str().unwrap_or("")
        }))
        .unwrap(),
    ))
}

async fn handle_refill_zones(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    match super::drc::refill(ctx, &board).await? {
        Ok(()) => Ok(CallToolResult::text(
            serde_json::to_string(&json!({
                "success": true,
                "method": "ipc",
                "zones_refilled": true,
                "saved": false,
                "board": board.to_str().unwrap_or("")
            }))
            .unwrap(),
        )),
        Err(error) => Ok(error),
    }
}

async fn handle_get_drc_violations(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let severity_filter = match cli::ReportSeverity::from_args(args) {
        Ok(severity) => severity.as_str(),
        Err(error) => return Ok(error),
    };
    let min_rank = severity_rank(severity_filter);

    let (report, provenance) = match super::drc::run(ctx, &board, args).await? {
        Ok(result) => result,
        Err(error) => return Ok(error),
    };

    // Optionally write report
    if let Some(out_path) = args["output"].as_str() {
        let publication = async {
            let json = serde_json::to_string_pretty(&report)?;
            super::drc::write_report(out_path, &json).await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = publication {
            return super::drc::report_write_failure(&provenance, &board, out_path, error);
        }
    }

    let filtered: Vec<_> = report
        .all()
        .filter(|v| severity_rank(&v.severity) >= min_rank)
        .collect();

    let summary = json!({
        "total": report.all().count(),
        "source": provenance.source,
        "live_board_synced": provenance.live_board_synced,
        "zones_refilled": provenance.zones_refilled,
        "zone_refill_source": provenance.zone_refill_source,
        "design_rule_violations": report.violations.len(),
        "unconnected_items": report.unconnected_items.as_ref().map(Vec::len),
        "schematic_parity": report.schematic_parity.as_ref().map(Vec::len),
        "categories_not_reported": report.missing_categories(),
        "schematic_parity_diagnostic": report.schematic_parity_diagnostic,
        "filtered_count": filtered.len(),
        "severity_filter": severity_filter,
        "violations": filtered.iter().map(|v| json!({
            "severity": v.severity,
            "rule": v.rule,
            "description": v.description,
            "pos": v.pos.as_ref().map(|p| json!({ "x": round6(p.x), "y": round6(p.y) })),
            "items": v.items
        })).collect::<Vec<_>>()
    });

    Ok(CallToolResult::text(
        serde_json::to_string(&summary).unwrap(),
    ))
}

#[cfg(test)]
mod new_export_format_tests {
    //! Tests for `export_dxf`/`export_gencad`/`export_ipc2581`/`export_odb`.
    //!
    //! These handlers shell out to `kicad-cli`, which isn't available in CI
    //! (see ROADMAP.md's "mocked IPC endpoint" item — no kicad-cli mock exists
    //! yet either), so we can only test what's reachable without it:
    //! argument validation (missing required args fail before ever touching
    //! `kicad-cli`) and that a missing/unconfigured `kicad-cli` binary produces
    //! a clean error instead of a panic.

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

    #[tokio::test]
    async fn registered_export_and_rule_options_refuse_values_outside_their_enum() {
        use crate::mcp::handler::McpHandler;
        use crate::router::registry::tools_for;

        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("source.kicad_pcb");
        let schematic = dir.path().join("source.kicad_sch");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(&schematic, crate::tools::blank_schematic_template()).unwrap();
        let output = dir.path().join("output");
        let fake_cli = cli::test_support::write_script(
            dir.path(),
            "unexpected-cli",
            "#!/bin/sh\nprintf started > \"$0.started\"\nexit 3\n",
            "@echo off\r\necho started>\"%~f0.started\"\r\nexit /b 3\r\n",
        );
        let marker = PathBuf::from(format!("{}.started", fake_cli.display()));
        let mut config = test_ctx().config;
        config.kicad_cli = fake_cli.display().to_string();
        config.eager_toolsets = true;
        let handler = McpHandler::new(config.clone()).await.unwrap();
        let direct_ctx = Arc::new(ToolContext::new(config, Arc::new(ToolRouter::new())));

        let units = &["mm", "in"][..];
        let severity = &["error", "warning", "info"][..];
        for (toolset, name, field, choices, default, unknown) in [
            (
                "pcb_export",
                "export_ipc2581",
                "units",
                units,
                "mm",
                "furlong",
            ),
            ("pcb_export", "export_odb", "units", units, "mm", "furlong"),
            (
                "pcb_export",
                "export_odb",
                "compression",
                &["zip", "none", "tgz"],
                "zip",
                "rar",
            ),
            (
                "pcb_export",
                "get_drc_violations",
                "severity",
                severity,
                "warning",
                "bogus",
            ),
            (
                "verification",
                "run_drc",
                "severity",
                severity,
                "warning",
                "bogus",
            ),
            (
                "sch_export",
                "run_erc",
                "severity",
                severity,
                "warning",
                "bogus",
            ),
        ] {
            let tool = tools_for(toolset)
                .unwrap()
                .into_iter()
                .find(|tool| tool.name == name)
                .unwrap();
            let option = &tool.input_schema["properties"][field];
            assert_eq!(option["enum"], json!(choices), "{name}.{field}");
            assert_eq!(option["default"], default, "{name}.{field}");
            let mut args = if toolset == "sch_export" {
                json!({"schematic": schematic, "output": output})
            } else {
                json!({"board": board, "output": output})
            };
            assert!(
                tool.input_validator.is_valid(&args),
                "{name}.{field} default"
            );
            for choice in choices {
                args[field] = json!(choice);
                assert!(
                    tool.input_validator.is_valid(&args),
                    "{name}.{field} {choice}"
                );
            }
            for bad in [json!(unknown), json!(null), json!(7)] {
                args[field] = bad;
                let direct = (tool.handler)(&args, direct_ctx.clone()).await.unwrap();
                let served = handler
                    .handle_message(json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": name, "arguments": args},
                    }))
                    .await
                    .unwrap()
                    .result
                    .unwrap();
                for result in [serde_json::to_value(direct).unwrap(), served] {
                    assert_eq!(result["isError"], true, "{name}.{field}: {result}");
                    let details: serde_json::Value =
                        serde_json::from_str(result["content"][0]["text"].as_str().unwrap())
                            .unwrap();
                    assert_eq!(
                        details["error"]["kind"], "invalid_argument",
                        "{name}: {details}"
                    );
                    assert_eq!(details["error"]["field"], field, "{name}: {details}");
                }
                assert!(!marker.exists(), "{name} attempted to invoke KiCad");
                assert!(!output.exists(), "{name} published an artifact");
            }
        }
    }

    #[test]
    fn specctra_manifest_defaults_beside_dsn() {
        assert_eq!(
            default_specctra_manifest_path(Path::new("build/clock.dsn")),
            PathBuf::from("build/clock.dsn.konnect.json")
        );
    }

    #[test]
    fn rust_specctra_export_is_the_default_path() {
        assert_eq!(resolve_native_bridge_mode(&json!({})), "disable");
        assert_eq!(
            resolve_native_bridge_mode(&json!({ "native_bridge_mode": "prefer" })),
            "prefer"
        );
    }

    #[test]
    fn specctra_pair_writer_removes_partial_dsn_if_manifest_creation_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dsn = dir.path().join("board.dsn");
        let manifest = dir.path().join("board.dsn.konnect.json");
        std::fs::write(&manifest, "owned by another process").expect("seed conflict");

        let error = write_specctra_export_pair(&dsn, "(pcb board)", &manifest, "{}")
            .expect_err("existing manifest must be preserved");

        assert!(error.to_string().contains("create manifest"));
        assert!(!dsn.exists(), "a failed pair must not leave a DSN behind");
        assert_eq!(
            std::fs::read_to_string(manifest).unwrap(),
            "owned by another process"
        );
    }

    #[tokio::test]
    async fn specctra_export_reports_existing_output_as_structured_conflict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        let output = dir.path().join("board.dsn");
        std::fs::write(&board, "(kicad_pcb)").expect("board fixture");
        std::fs::write(&output, "do not replace").expect("seed conflict");

        let result =
            handle_export_specctra_dsn(&json!({ "board": board, "output": output }), &test_ctx())
                .await
                .expect("conflict is an MCP result");

        assert!(result.is_error);
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("conflict")
        );
        assert_eq!(std::fs::read_to_string(output).unwrap(), "do not replace");
    }

    #[tokio::test]
    async fn specctra_export_refuses_custom_rule_file_before_ipc() {
        let dir = tempfile::tempdir().expect("tempdir");
        let board = dir.path().join("board.kicad_pcb");
        let rules = dir.path().join("board.kicad_dru");
        let output = dir.path().join("board.dsn");
        std::fs::write(&board, "(kicad_pcb)").expect("board fixture");
        std::fs::write(&rules, "(rule custom)").expect("custom rules fixture");

        let result =
            handle_export_specctra_dsn(&json!({ "board": board, "output": output }), &test_ctx())
                .await
                .expect("unsupported profile is an MCP result");

        assert!(result.is_error);
        assert!(!output.exists());
        let text = match result.content.first().unwrap() {
            crate::mcp::protocol::ToolContent::Text { text } => text,
            _ => panic!("expected text result"),
        };
        assert!(text.contains("custom DRC rules"), "{text}");
    }

    #[tokio::test]
    async fn export_dxf_missing_board_returns_error() {
        let ctx = test_ctx();
        let args = json!({ "output_dir": "out", "layers": ["Edge.Cuts"] });
        assert!(handle_export_dxf(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_dxf_fails_gracefully_without_kicad_cli() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx();
        let args = json!({
            "board": dir.path().join("board.kicad_pcb").to_str().unwrap(),
            "output_dir": dir.path().join("out").to_str().unwrap(),
            "layers": ["Edge.Cuts", "F.Cu"]
        });
        // kicad_cli is "" in test_ctx, so spawning must fail — but as a
        // returned error, not a panic.
        assert!(handle_export_dxf(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_gencad_missing_output_returns_error() {
        let ctx = test_ctx();
        let args = json!({ "board": "board.kicad_pcb" });
        assert!(handle_export_gencad(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_gencad_fails_gracefully_without_kicad_cli() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx();
        let args = json!({
            "board": dir.path().join("board.kicad_pcb").to_str().unwrap(),
            "output": dir.path().join("board.cad").to_str().unwrap()
        });
        assert!(handle_export_gencad(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_ipc2581_missing_board_returns_error() {
        let ctx = test_ctx();
        let args = json!({ "output": "board.xml" });
        assert!(handle_export_ipc2581(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_ipc2581_fails_gracefully_without_kicad_cli() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx();
        let args = json!({
            "board": dir.path().join("board.kicad_pcb").to_str().unwrap(),
            "output": dir.path().join("board.xml").to_str().unwrap(),
            "units": "mm",
            "compress": true
        });
        assert!(handle_export_ipc2581(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_odb_missing_output_returns_error() {
        let ctx = test_ctx();
        let args = json!({ "board": "board.kicad_pcb" });
        assert!(handle_export_odb(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_odb_reports_an_empty_archive_as_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty = dir.path().join("empty.zip");
        std::fs::write(&empty, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let cli = crate::tools::cli::test_support::write_script(
            dir.path(),
            "empty-odb-cli",
            &format!("#!/bin/sh\ncp \"{}\" \"$5\"\nexit 0\n", empty.display()),
            &format!(
                "@echo off\r\ncopy /Y \"{}\" \"%~5\" >nul\r\nexit /b 0\r\n",
                empty.display()
            ),
        );
        let mut ctx = test_ctx();
        ctx.config.kicad_cli = cli.to_str().unwrap().into();
        let output = dir.path().join("board-odb.zip");
        let args = json!({
            "board": dir.path().join("board.kicad_pcb").to_str().unwrap(),
            "output": output.to_str().unwrap(),
        });

        let error = handle_export_odb(&args, &ctx).await.unwrap_err();

        assert!(format!("{error:#}").contains("matrix/matrix"), "{error:#}");
        assert!(!output.exists());
    }

    #[tokio::test]
    async fn export_odb_fails_gracefully_without_kicad_cli() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx();
        let args = json!({
            "board": dir.path().join("board.kicad_pcb").to_str().unwrap(),
            "output": dir.path().join("board_odb.zip").to_str().unwrap(),
            "units": "mm",
            "compression": "zip"
        });
        assert!(handle_export_odb(&args, &ctx).await.is_err());
    }

    #[tokio::test]
    async fn export_bom_rejects_a_format_kicad_cannot_produce() {
        let ctx = test_ctx();
        let result = handle_export_bom(
            &json!({
                "schematic": "/tmp/design.kicad_sch",
                "output": "/tmp/bom.xlsx",
                "format": "xlsx"
            }),
            &ctx,
        )
        .await
        .expect("validation does not spawn kicad-cli");

        assert!(result.is_error);
        let text = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text,
            other => panic!("expected text error, got {other:?}"),
        };
        let error: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(error["error"]["field"], "format");
    }
}

/// `export_dxf` declares `layers` required and defaulted it to an empty list.
/// `cli.rs` only passes `--layers` when the list is non-empty, so the flag
/// vanished from the kicad-cli command line entirely and kicad-cli applied its
/// own default layer set — a different export than the one asked for, reported
/// as success (#218).
///
/// `export_pdf` and `export_svg` share the same reading code but declare
/// `layers` optional, and must keep accepting its absence.
#[cfg(test)]
mod required_layers_tests {
    use super::*;
    use crate::tools::ServerConfig;
    use serde_json::json;
    use std::sync::Arc;

    fn ctx() -> Arc<ToolContext> {
        Arc::new(ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(crate::router::ToolRouter::new()),
        ))
    }

    fn schema_requires(tool_name: &str, key: &str) -> bool {
        tools()
            .into_iter()
            .find(|t| t.name == tool_name)
            .unwrap_or_else(|| panic!("{tool_name} is registered"))
            .input_schema["required"]
            .as_array()
            .map(|r| r.iter().any(|v| v.as_str() == Some(key)))
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn export_dxf_refuses_a_missing_layers_argument() {
        assert!(schema_requires("export_dxf", "layers"));
        let dir = tempfile::tempdir().unwrap();
        let def = tools()
            .into_iter()
            .find(|t| t.name == "export_dxf")
            .expect("registered");
        let result = (def.handler)(
            &json!({
                "board": dir.path().join("b.kicad_pcb").display().to_string(),
                "output_dir": dir.path().join("out").display().to_string(),
            }),
            ctx(),
        )
        .await
        .expect("no anyhow");

        assert!(result.is_error);
        let text = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text, got {other:?}"),
        };
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(parsed["error"]["kind"], "invalid_argument");
        assert_eq!(parsed["error"]["field"], "layers");
        assert!(
            !dir.path().join("out").exists(),
            "a refused export must not create its output directory"
        );
    }

    /// The neighbouring exporters read `layers` the same way but do not require
    /// it. Requiring it there would break every caller that omits it today.
    #[tokio::test]
    async fn plots_only_claim_enabled_standard_or_custom_layers() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("two-layer.kicad_pcb");
        tokio::fs::write(
            &board,
            r#"(kicad_pcb (layers
            (0 "F.Cu" signal) (31 "B.Cu" signal)
            (37 "F.SilkS" user "Custom legend"))) "#,
        )
        .await
        .unwrap();

        assert_eq!(
            pcb_plot_layers(&board, &json!({})).await.unwrap(),
            ["F.Cu", "F.SilkS"]
        );
        assert_eq!(
            pcb_plot_layers(
                &board,
                &json!({"layers":["F.Cu","Custom legend","F.SilkS"]})
            )
            .await
            .unwrap(),
            ["F.Cu", "F.SilkS"]
        );
        for layer in ["not-a-layer", "In1.Cu"] {
            let result = pcb_plot_layers(&board, &json!({"layers":["F.Cu",layer]}))
                .await
                .unwrap_err();
            assert!(result.is_error);
        }
    }

    #[test]
    fn export_pdf_and_svg_keep_layers_optional() {
        for tool_name in ["export_pdf", "export_svg", "export_gerber"] {
            assert!(
                !schema_requires(tool_name, "layers"),
                "{tool_name} must keep `layers` optional"
            );
        }
    }
}

#[cfg(test)]
mod fabrication_option_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use serde_json::json;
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

    #[test]
    fn default_gerbers_include_only_manufacturing_layers() {
        // KiCad 9 output from the IPC test fixture, including the real layer
        // table order and every documentation-only layer this filter excludes.
        let board = include_str!("../../../konnect-ipc/tests/fixtures/live_ipc.kicad_pcb");
        assert_eq!(
            standard_gerber_layers(board).unwrap(),
            [
                "F.Cu",
                "B.Cu",
                "F.SilkS",
                "B.SilkS",
                "F.Mask",
                "B.Mask",
                "Edge.Cuts"
            ]
        );
    }

    #[test]
    fn public_schemas_describe_the_options_that_reach_kicad() {
        let gerber = tools()
            .into_iter()
            .find(|tool| tool.name == "export_gerber")
            .unwrap();
        assert!(gerber.input_schema["properties"]["layers"]["description"]
            .as_str()
            .unwrap()
            .contains("auto-select"));

        let position = tools()
            .into_iter()
            .find(|tool| tool.name == "export_position_file")
            .unwrap();
        assert_eq!(
            position.input_schema["properties"]["units"]["enum"],
            json!(["mm", "in"])
        );
        assert_eq!(
            position.input_schema["properties"]["side"]["enum"],
            json!(["front", "back", "both"])
        );
        assert!(position.description.contains("exclude_from_pos_files"));
    }

    #[tokio::test]
    async fn impossible_gerber_side_is_rejected_before_running_kicad() {
        let result = handle_export_position_file(
            &json!({
                "board": "/tmp/board.kicad_pcb",
                "output": "/tmp/positions.gbr",
                "format": "gerber",
                "side": "both",
                "units": "mm"
            }),
            &ctx(),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        let text = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text,
            other => panic!("expected text error, got {other:?}"),
        };
        let error: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(error["error"]["field"], "side");
    }

    #[test]
    fn malformed_layer_items_name_their_index() {
        let error = optional_string_array(&json!({ "layers": ["F.Cu", 7] }), "layers")
            .expect_err("numeric layer must be rejected");
        let text = match error.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text,
            other => panic!("expected text error, got {other:?}"),
        };
        let error: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(error["error"]["field"], "layers[1]");
    }
}

#[cfg(test)]
mod export_boundary_contract_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    fn context() -> ToolContext {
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

    fn response_body(result: &CallToolResult) -> serde_json::Value {
        let wire = serde_json::to_value(result).unwrap();
        serde_json::from_str(wire["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn registered_export_paths_refuse_design_files_before_work() {
        use crate::mcp::handler::McpHandler;
        use crate::router::registry::tools_for;

        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("source.kicad_pcb");
        let schematic = dir.path().join("source.kicad_sch");
        std::fs::write(
            &board,
            r#"(kicad_pcb (layers (0 "F.Cu" signal) (44 "Edge.Cuts" user)))"#,
        )
        .unwrap();
        std::fs::write(&schematic, crate::tools::blank_schematic_template()).unwrap();
        let protected = dir.path().join("designs");
        std::fs::create_dir(&protected).unwrap();
        let cli = cli::test_support::write_script(
            dir.path(),
            "unexpected-cli",
            "#!/bin/sh\nprintf started > \"$0.started\"\nexit 3\n",
            "@echo off\r\necho started>\"%~f0.started\"\r\nexit /b 3\r\n",
        );
        let marker = PathBuf::from(format!("{}.started", cli.display()));
        let mut config = context().config;
        config.kicad_cli = cli.display().to_string();
        config.eager_toolsets = true;
        let handler = McpHandler::new(config).await.unwrap();

        let mut failures = Vec::new();
        let mut checked = 0;
        for toolset in ["pcb_export", "sch_export", "verification", "manufacturing"] {
            for tool in tools_for(toolset).unwrap() {
                let properties = &tool.input_schema["properties"];
                for field in ["output", "output_dir", "manifest_output_path"] {
                    if properties.get(field).is_none() {
                        continue;
                    }
                    checked += 1;
                    for name in [
                        "board.kicad_pcb",
                        "sheet.kicad_sch",
                        "project.kicad_pro",
                        "library.KICAD_SYM",
                        "footprint.kicad_mod",
                        "part.pretty",
                        "sym-lib-table",
                    ] {
                        let path = protected.join(name);
                        std::fs::write(&path, b"original design bytes").unwrap();
                        let mut arguments = json!({});
                        if properties.get("board").is_some() {
                            arguments["board"] = json!(board);
                        }
                        if properties.get("schematic").is_some() {
                            arguments["schematic"] = json!(schematic);
                        }
                        if tool.name == "export_dxf" {
                            arguments["layers"] = json!(["Edge.Cuts"]);
                        }
                        if tool.name == "export_manufacturing_package" {
                            arguments["include_assembly"] = json!(false);
                        }
                        if tool.name == "export_specctra_dsn" {
                            arguments["output"] = json!(dir.path().join("new.dsn"));
                        }
                        arguments[field] = json!(path);
                        let response = handler
                            .handle_message(json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "tools/call",
                                "params": { "name": tool.name, "arguments": arguments }
                            }))
                            .await
                            .unwrap()
                            .result
                            .expect("tool returns a JSON-RPC result");
                        let text = response["content"][0]["text"].as_str().unwrap();
                        if response["isError"] != true
                            || !text.contains("reserved for a KiCad design or library")
                        {
                            failures.push(format!("{} {field} {name}: {text}", tool.name));
                        }
                        if marker.exists() {
                            failures.push(format!("{} {field} {name}: CLI started", tool.name));
                            std::fs::remove_file(&marker).unwrap();
                        }
                        assert_eq!(std::fs::read(&path).unwrap(), b"original design bytes");
                    }
                }
            }
        }
        assert!(
            checked >= 21,
            "export catalogue only covered {checked} paths"
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn default_plot_refuses_a_board_without_enabled_front_layers() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("back-only.kicad_pcb");
        std::fs::write(&board, r#"(kicad_pcb (layers (31 "B.Cu" signal)))"#).unwrap();

        let error = pcb_plot_layers(&board, &json!({"layers": []}))
            .await
            .unwrap_err();
        let error = response_body(&error);
        assert_eq!(error["error"]["field"], "board");
        assert_eq!(error["error"]["reason"], "no front plot layer is enabled");
    }

    #[tokio::test]
    async fn kicad_netlist_reads_the_schematic_and_preserves_design_input() {
        let dir = tempfile::tempdir().unwrap();
        let executable = cli::test_support::write_script(
            dir.path(),
            "schematic-netlist-cli",
            r#"#!/bin/sh
[ "$1 $2 $3 $4 $6 $7" = "sch export netlist --output --format kicadsexpr" ] || exit 3
printf '%s' "$8" > "$5"
"#,
            "@echo off\r\nif not \"%~1 %~2 %~3 %~4 %~6 %~7\"==\"sch export netlist --output --format kicadsexpr\" exit /b 3\r\n<nul set /p \"=%~8\">\"%~5\"\r\nexit /b 0\r\n",
        );
        let mut ctx = context();
        ctx.config.kicad_cli = executable.to_string_lossy().into_owned();
        let schematic = dir.path().join("fixture.kicad_sch");
        let board = schematic.with_extension("kicad_pcb");
        let output = schematic.with_extension("net");
        std::fs::write(&schematic, "(kicad_sch)").unwrap();
        std::fs::write(&board, "(kicad_pcb)").unwrap();

        for input in [&schematic, &board] {
            let result = handle_export_netlist(
                &json!({"board":input,"output":output,"format":"kicad"}),
                &ctx,
            )
            .await
            .unwrap();
            assert!(!result.is_error);
            assert_eq!(response_body(&result)["source"], json!(schematic));
            assert_eq!(
                std::fs::read_to_string(&output).unwrap(),
                schematic.to_str().unwrap()
            );
        }

        for (input, output, format, field, reason) in [
            (
                &board,
                &schematic,
                "kicad",
                "output",
                "must differ from the design input",
            ),
            (&output, &board, "kicad", "board", "use a .kicad_pcb"),
            (
                &board.with_file_name("missing.kicad_pcb"),
                &output,
                "ipc",
                "board",
                "pass a saved PCB",
            ),
        ] {
            let result = handle_export_netlist(
                &json!({"board":input,"output":output,"format":format}),
                &ctx,
            )
            .await
            .unwrap();
            assert!(result.is_error);
            let error = response_body(&result);
            assert_eq!(error["error"]["field"], field);
            assert!(error["error"]["reason"].as_str().unwrap().contains(reason));
        }
        assert_eq!(std::fs::read_to_string(schematic).unwrap(), "(kicad_sch)");
        assert_eq!(std::fs::read_to_string(board).unwrap(), "(kicad_pcb)");
    }

    #[tokio::test]
    async fn pcb_netlist_ipc_formats_dispatch_to_native_export() {
        let dir = tempfile::tempdir().unwrap();
        let fake = cli::test_support::write_script(
            dir.path(),
            "netlist-cli",
            r#"#!/bin/sh
[ "$1 $2 $3 $4" = "pcb export ipcd356 --output" ] || exit 3
printf '%s' "$6" > "$5"
"#,
            "@echo off\r\nif not \"%~1 %~2 %~3 %~4\"==\"pcb export ipcd356 --output\" exit /b 3\r\n<nul set /p \"=%~6\">\"%~5\"\r\nexit /b 0\r\n",
        );
        let mut ctx = context();
        ctx.config.kicad_cli = fake.to_string_lossy().into_owned();
        let board = dir.path().join("fixture.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        for format in ["ipc", "ipcd356"] {
            let output = dir.path().join(format!("{format}.d356"));
            let result = handle_export_netlist(
                &json!({"board":board,"output":output,"format":format}),
                &ctx,
            )
            .await
            .expect("native IPC-D-356 CLI call");
            assert!(!result.is_error);
            assert_eq!(
                std::fs::read_to_string(&output).unwrap(),
                board.to_str().unwrap()
            );
        }
    }

    #[tokio::test]
    async fn malformed_pcb_netlist_requests_refuse_before_running_cli() {
        let schema = tools()
            .into_iter()
            .find(|tool| tool.name == "export_netlist")
            .unwrap()
            .input_schema;
        assert_eq!(
            schema["properties"]["format"]["enum"],
            json!(["kicad", "ipc", "ipcd356"])
        );
        let dir = tempfile::tempdir().unwrap();
        let fake = cli::test_support::write_script(
            dir.path(),
            "netlist-cli",
            "#!/bin/sh\nprintf started > \"$0.started\"\nexit 0\n",
            "@echo off\r\necho started>\"%~f0.started\"\r\nexit /b 0\r\n",
        );
        let mut ctx = context();
        ctx.config.kicad_cli = fake.to_string_lossy().into_owned();
        let board = dir.path().join("fixture.kicad_pcb");
        let output = dir.path().join("nested/out.net");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        for (input, format, field) in [
            (&board, json!("bogus"), "format"),
            (&board, json!(9), "format"),
            (&board, json!("kicad"), "board"),
            (&board.with_extension("kicad_sch"), json!("ipc"), "board"),
        ] {
            let result = handle_export_netlist(
                &json!({"board":input,"output":output,"format":format}),
                &ctx,
            )
            .await
            .unwrap();
            assert!(result.is_error, "unexpected success for {input:?} {format}");
            let Some(crate::mcp::protocol::ToolContent::Text { text }) = result.content.first()
            else {
                panic!("expected structured invalid_argument");
            };
            let error: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(error["error"]["kind"], "invalid_argument");
            assert_eq!(error["error"]["field"], field);
        }
        for name in ["sibling.KICAD_SYM", "fp-lib-table"] {
            let protected = dir.path().join(name);
            std::fs::write(&protected, "design").unwrap();
            let error = handle_export_netlist(
                &json!({"board":board,"output":protected,"format":"ipc"}),
                &ctx,
            )
            .await
            .unwrap_err();
            assert!(error
                .to_string()
                .contains("reserved for a KiCad design or library"));
            assert_eq!(std::fs::read_to_string(protected).unwrap(), "design");
        }
        assert!(!PathBuf::from(format!("{}.started", fake.display())).exists());
        assert!(!output.parent().unwrap().exists());
    }

    #[test]
    fn position_options_refuse_the_incompatible_field_and_layer_lists_require_strings() {
        for (format, side, units, field) in [
            ("pdf", "both", "mm", "format"),
            ("csv", "left", "mm", "side"),
            ("csv", "both", "cm", "units"),
            ("gerber", "both", "mm", "side"),
        ] {
            assert_eq!(
                validate_position_values(format, side, units).unwrap_err().0,
                field
            );
        }
        for (format, side, units) in [
            ("csv", "front", "mm"),
            ("csv", "back", "in"),
            ("csv", "both", "mm"),
            ("gerber", "front", "mm"),
            ("gerber", "back", "mm"),
        ] {
            assert!(validate_position_values(format, side, units).is_ok());
        }
        assert!(optional_string_array(&json!({}), "layers")
            .unwrap()
            .is_empty());
        assert!(optional_string_array(&json!({"layers":"F.Cu"}), "layers").is_err());
        assert!(optional_string_array(&json!({"layers":["F.Cu",null]}), "layers").is_err());
        assert!(standard_gerber_layers("(kicad_pcb (layers (44 \"Edge.Cuts\" user)))").is_ok());
        assert!(standard_gerber_layers("(kicad_pcb (layers (49 \"F.Fab\" user)))").is_err());
    }

    #[tokio::test]
    async fn specctra_preflight_refuses_invalid_identity_and_mode_without_creating_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.kicad_pcb");
        let output = dir.path().join("output.dsn");
        let manifest = dir.path().join("output.json");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let good = json!({"board":board,"output":output,"manifest_output_path":manifest});
        for (field, value) in [
            ("board", json!(dir.path().join("board.kicad_sch"))),
            ("output", json!(dir.path().join("output.txt"))),
            ("manifest_output_path", json!(output)),
            ("native_bridge_mode", json!("auto")),
        ] {
            let mut args = good.clone();
            args[field] = value;
            let result = handle_export_specctra_dsn(&args, &context()).await.unwrap();
            assert!(result.is_error, "accepted {args}");
            assert!(!output.exists() && !manifest.exists());
        }
        std::fs::write(board.with_extension("kicad_dru"), "(version 1)").unwrap();
        let result = handle_export_specctra_dsn(&good, &context()).await.unwrap();
        assert!(result.is_error);
        assert!(!output.exists() && !manifest.exists());
        assert_eq!(std::fs::read_to_string(board).unwrap(), "(kicad_pcb)");
    }

    #[test]
    fn complete_export_pair_is_create_only_and_preserves_existing_dsn() {
        let dir = tempfile::tempdir().unwrap();
        let dsn = dir.path().join("dsn/board.dsn");
        let manifest = dir.path().join("manifest/board.json");
        write_specctra_export_pair(&dsn, "(pcb board)", &manifest, "{\"snapshot\":1}").unwrap();
        assert_eq!(std::fs::read_to_string(&dsn).unwrap(), "(pcb board)");
        assert_eq!(
            std::fs::read_to_string(&manifest).unwrap(),
            "{\"snapshot\":1}"
        );
        assert!(write_specctra_export_pair(&dsn, "replacement", &manifest, "replacement").is_err());
        assert_eq!(std::fs::read_to_string(dsn).unwrap(), "(pcb board)");
        assert_eq!(
            std::fs::read_to_string(manifest).unwrap(),
            "{\"snapshot\":1}"
        );
    }
}
