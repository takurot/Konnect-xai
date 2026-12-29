//! `add_power_symbol`: a power symbol at a point on the sheet (#37,
//! `docs/plans/issue-37-power-symbols.md`).

use crate::mcp::protocol::CallToolResult;
use crate::tool;
use crate::tools::{
    get_path, require_f64, require_str, schematic_rotation_arg, ToolContext, ToolDef,
};
use konnect_schematic_editor as cse;
use konnect_sexp::geometry::round6;
use serde_json::json;

pub(super) fn tool() -> ToolDef {
    tool!(
            "add_power_symbol",
            "Add a power symbol (VCC, GND, etc.) to the schematic. Snaps the position to the \
             1.27mm grid like the other placers, and reports the placed coordinates. Auto-numbers the \
             internal #PWR reference to the lowest number free on the sheet. Preserves every \
             saved hierarchy instance and reports committed-file readback; refuses stale \
             instance metadata before writing.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string" },
                    "power_net": { "type": "string", "description": "Net name (e.g. 'VCC', 'GND')" },
                    "x": { "type": "number" }, "y": { "type": "number" },
                    "rotation": { "type": "number", "description": "Multiple of 90 degrees, normalized modulo 360", "default": 0 }
                },
                "required": ["schematic", "power_net", "x", "y"]
            }),
            |args, ctx| async move { handle_add_power_symbol(args, ctx).await }
        )
        .with_kicad_config()
}

/// The lowest `#PWR` number no symbol on the sheet is using.
///
/// Counting the power symbols instead re-issues a live designator after a
/// deletion: drop `#PWR028` from a sheet of 29 and the count is 28, so the
/// next symbol is handed `#PWR029` — still in use, silently duplicated.
fn next_pwr_number(sch: &cse::Schematic) -> u32 {
    let used: std::collections::HashSet<u32> = sch
        .symbols
        .iter()
        .filter_map(|s| s.reference())
        .filter_map(|r| r.strip_prefix("#PWR"))
        .filter_map(|n| n.parse::<u32>().ok())
        .collect();
    (1u32..).find(|n| !used.contains(n)).unwrap_or(1)
}

pub(super) async fn handle_add_power_symbol(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let power_net = match require_str(args, "power_net") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };
    let x = match require_f64(args, "x") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let y = match require_f64(args, "y") {
        Ok(v) => v,
        Err(e) => return Ok(e),
    };
    let rotation = match schematic_rotation_arg(args.get("rotation"), "rotation", Some(0.0)) {
        Ok(rotation) => rotation,
        Err(error) => return Ok(error),
    };
    // Snap like `place_one_component` does for the other two placers. Wires and
    // labels are snapped to this grid, so a power symbol left off it cannot be
    // reached by them: ERC reports the endpoint off grid and the pin
    // unconnected (#662). Everything below, including the bound placement
    // intent the readback is checked against, uses the snapped point.
    let (x, y) = konnect_sexp::geometry::snap_point(x, y, 1.27);

    let mut sch = cse::Schematic::load(&sch_path)?;
    let context = match crate::tools::sheet_instance_context(&sch_path, &mut sch) {
        Ok(context) => context,
        Err(error) => return Ok(error.into_tool_result()),
    };
    if let Err(error) = crate::tools::validate_sheet_instance_state(&sch_path, &sch, &context) {
        return Ok(error.into_tool_result());
    }

    // Spelled by the rule `annotate_schematic` uses, which is eeschema's:
    // `#PWR01`, `#PWR010`, `#PWR0100`. `{:03}` put a second spelling of the
    // same number beside every eeschema-numbered symbol (#583).
    let pwr_ref = super::sch_annotate::format_designator("#PWR", next_pwr_number(&sch));

    // Embed the power symbol definition in lib_symbols
    let lib_id = format!("power:{}", power_net);
    let src = match crate::tools::library::KiCadSymbolSource::for_file(&sch_path) {
        Ok(source) => source,
        Err(error) => return Ok(error.into_tool_result()),
    };
    if !cse::library::ensure_lib_symbol(&mut sch, &lib_id, &src) {
        return Ok(crate::tools::lib_symbol_not_found_error(&lib_id, &src));
    }
    let metadata = cse::library::symbol_metadata(&sch, &lib_id);
    let placement_fields =
        super::sch_components::PlacementFields::resolve(&lib_id, &metadata, Some(&power_net), None);

    // Build the Symbol struct
    let mut sym = cse::Symbol::new(format!("power:{}", power_net), x, y);
    sym.at.rotation = Some(rotation);
    sym.unit = 1;
    sym.set_attributes(placement_fields.attributes);
    sym.uuid = uuid::Uuid::new_v4().to_string();

    // Property (at …) is absolute sheet coords — same as add_schematic_component.
    // Bare Property::new writes no (at); KiCad then defaults to (0,0) and every
    // #PWR piles up in the top-left corner. Hide Reference like eeschema does
    // (property-level `(hide yes)`, matching what KiCad 10 itself writes).
    //
    // The library anchors matter most here: GND anchors Value below the
    // graphic but VCC/+5V/+3V3 anchor it above, so one fixed offset cannot
    // suit both (#101).
    let anchors = cse::library::field_anchors(&sch, &lib_id);
    let t = konnect_sexp::geometry::PinTransform {
        comp_x: x,
        comp_y: y,
        rotation_deg: rotation,
        mirror_x: false,
        mirror_y: false,
    };
    let (ref_x, ref_y, ref_rot) =
        crate::tools::field_at(anchors.reference_at, crate::tools::FALLBACK_REFERENCE_AT, t);
    let (val_x, val_y, val_rot) =
        crate::tools::field_at(anchors.value_at, crate::tools::FALLBACK_VALUE_AT, t);
    let positioned = crate::tools::positioned_property;
    let centred = cse::library::FieldJustify::default();
    sym.properties.push(positioned(
        "Reference",
        &pwr_ref,
        ref_x,
        ref_y,
        ref_rot,
        true,
        anchors.reference_justify,
    ));
    sym.properties.push(positioned(
        "Value",
        &placement_fields.value,
        val_x,
        val_y,
        val_rot,
        false,
        anchors.value_justify,
    ));
    sym.properties.push(positioned(
        "Footprint",
        &placement_fields.footprint,
        x,
        y,
        0.0,
        true,
        centred,
    ));
    sym.properties.push(positioned(
        "Datasheet",
        &metadata.datasheet,
        x,
        y,
        0.0,
        true,
        centred,
    ));
    sym.properties.push(positioned(
        "Description",
        &metadata.description,
        x,
        y,
        0.0,
        true,
        centred,
    ));

    // Instance entry, keyed to the root sheet UUID like eeschema writes it —
    // without a resolvable "/<root-uuid>" path KiCAD's netlister drops the
    // symbol from net formation.
    for instance_path in &context.instance_paths {
        sym.set_instance_path(&context.project_name, instance_path, &pwr_ref, 1);
    }

    let uuid = sym.uuid.clone();
    let placement = super::sch_components::ComponentTargetUnit::placement(
        &uuid,
        &context,
        &lib_id,
        x,
        y,
        rotation,
        // add_power_symbol takes no mirror; a power symbol is placed upright
        // and the readback asserts nothing put a reflection on it.
        None,
        &pwr_ref,
        &placement_fields,
        1,
    );
    sch.add_symbol(sym);
    sch.overwrite()?;

    // A power pin landing mid-segment on an existing wire needs a junction
    // dot, or KiCad ERC reports it as not connected.
    // The symbol is on disk from here on, so a failure is an uncertain
    // outcome rather than "nothing happened".
    let uncertain = |reason: String| {
        Ok(crate::tools::saved_file_uncertain(
            &sch_path,
            "add_power_symbol",
            reason,
        ))
    };
    let junctions_added = match crate::tools::add_pin_midwire_junctions(&sch_path, &pwr_ref) {
        Ok(junctions) => junctions,
        Err(error) => return uncertain(format!("post-write junction processing failed: {error}")),
    };
    let committed = match crate::tools::load_committed_schematic(&sch_path) {
        Ok(committed) => committed,
        Err(error) => return uncertain(format!("saved schematic could not be reloaded: {error}")),
    };
    let mut observed = match super::sch_components::placed_component_readback(
        &sch_path, &committed, &placement, &context,
    ) {
        Ok(result) => result,
        Err(error) => {
            return uncertain(format!(
                "saved placement readback failed: {}",
                super::sch_components::tool_error_summary(&error)
            ))
        }
    };
    observed["added_power"] = observed["value"].clone();
    observed["junctions_added"] = json!(junctions_added
        .iter()
        .map(|&(x, y)| json!({"x": round6(x), "y": round6(y)}))
        .collect::<Vec<_>>());

    Ok(CallToolResult::json(&observed))
}
