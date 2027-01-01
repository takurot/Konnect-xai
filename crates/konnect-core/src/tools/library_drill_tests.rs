//! Oval holes and drill offsets through `create_footprint` and
//! `edit_footprint_pad` (issue #30, slice P2).

use super::*;
use crate::router::ToolRouter;
use crate::tools::ServerConfig;
use std::sync::Arc;

const USB_C_ARGS: &str = include_str!("../../tests/fixtures/usb_c_oval_drills.args.json");

pub(super) fn ctx() -> ToolContext {
    ToolContext::new(ServerConfig::default(), Arc::new(ToolRouter::new()))
}

pub(super) fn body(result: &CallToolResult) -> serde_json::Value {
    match result.content.first() {
        Some(crate::mcp::protocol::ToolContent::Text { text }) => {
            serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
        }
        other => panic!("expected text, got {other:?}"),
    }
}

pub(super) fn refused_field(result: &CallToolResult) -> String {
    let body = body(result);
    assert!(result.is_error, "{body}");
    assert_eq!(body["error"]["kind"], "invalid_argument", "{body}");
    body["error"]["field"].as_str().unwrap().to_string()
}

pub(super) async fn create(mut args: serde_json::Value) -> (CallToolResult, Option<String>) {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("X.kicad_mod");
    args["output"] = json!(output);
    let result = handle_create_footprint(&args, &ctx()).await.unwrap();
    (result, std::fs::read_to_string(&output).ok())
}

pub(super) async fn created(args: serde_json::Value) -> String {
    let (result, written) = create(args).await;
    assert!(!result.is_error, "{}", body(&result));
    written.unwrap()
}

pub(super) fn one_pad(pad: serde_json::Value) -> serde_json::Value {
    json!({"name": "X", "pads": [pad]})
}

fn slot(drill: serde_json::Value) -> serde_json::Value {
    json!({
        "number": "1", "type": "thru_hole", "shape": "oval",
        "x": 0, "y": 0, "width": 1.2, "height": 2, "drill": drill
    })
}

pub(super) async fn edit(path: &Path, mut args: serde_json::Value) -> CallToolResult {
    args["footprint_path"] = json!(path);
    args["pad_number"] = json!("1");
    handle_edit_footprint_pad(&args, &ctx()).await.unwrap()
}

pub(super) fn saved(pad: &str) -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    let source = format!("(footprint \"X\"\n  {pad}\n)\n");
    std::fs::write(&path, &source).unwrap();
    (dir, path, source)
}

fn th(drill: &str) -> String {
    format!("(pad \"1\" thru_hole oval (at 0 0) (size 2 3) {drill} (layers \"*.Cu\"))")
}

pub(super) async fn edited(pad: &str, args: serde_json::Value) -> (serde_json::Value, String) {
    let (_dir, path, _) = saved(pad);
    let result = edit(&path, args.clone()).await;
    assert!(!result.is_error, "{args}: {}", body(&result));
    (body(&result), std::fs::read_to_string(&path).unwrap())
}

#[tokio::test]
async fn an_oval_hole_and_its_offset_are_written_where_kicad_writes_them() {
    for (drill, clause) in [
        (
            json!({"shape": "oval", "width": 0.6, "height": 1.7, "offset": {"x": -0.1, "y": 0.05}}),
            "(size 1.2 2) (drill oval 0.6 1.7 (offset -0.1 0.05)) (layers",
        ),
        (
            json!({"shape": "oval", "width": 0.6, "height": 1.2}),
            "(drill oval 0.6 1.2) ",
        ),
        // KiCad 10.0.8 writes an oval hole of one size with one number, and
        // no offset at all for (0, 0).
        (
            json!({"shape": "oval", "width": 0.6, "height": 0.6, "offset": {"x": 0, "y": 0}}),
            "(drill oval 0.6) ",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": {"x": 0, "y": 0.2}}),
            "(drill 0.6 (offset 0 0.2)) ",
        ),
        (json!({"shape": "circle", "diameter": 0.6}), "(drill 0.6) "),
        (json!(0.6), "(drill 0.6) "),
    ] {
        let written = created(one_pad(slot(drill.clone()))).await;
        assert!(written.contains(clause), "{drill}: {written}");
    }
}

#[tokio::test]
async fn a_malformed_drill_is_refused_on_the_value_at_fault_without_writing() {
    for (drill, field) in [
        (
            json!({"shape": "oval", "width": 0.6, "height": 0}),
            ".height",
        ),
        (
            json!({"shape": "oval", "width": 0.6, "height": 4e-7}),
            ".height",
        ),
        (json!({"shape": "oval", "width": -1, "height": 1}), ".width"),
        (
            json!({"shape": "oval", "width": "1", "height": 1}),
            ".width",
        ),
        (json!({"shape": "oval", "width": 0.6}), ".height"),
        (json!({"shape": "oval", "diameter": 0.6}), ".diameter"),
        (json!({"shape": "circle"}), ".diameter"),
        (json!({"shape": "circle", "diameter": 3000}), ".diameter"),
        (
            json!({"shape": "circle", "diameter": 0.6, "width": 1}),
            ".width",
        ),
        (json!({"shape": "slot", "width": 1, "height": 1}), ".shape"),
        (json!({"width": 0.6, "height": 1}), ".shape"),
        (
            json!({"shape": "circle", "diameter": 0.6, "depth": 1}),
            ".depth",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": {"x": 1}}),
            ".offset.y",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": {"x": "1", "y": 0}}),
            ".offset.x",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": {"x": 1, "y": 3000}}),
            ".offset.y",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": {"x": 1, "y": 0, "z": 0}}),
            ".offset.z",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": [1, 0]}),
            ".offset",
        ),
        (
            json!({"shape": "circle", "diameter": 0.6, "offset": null}),
            ".offset",
        ),
        (json!("0.6"), ""),
        (json!(null), ""),
    ] {
        let (result, written) = create(one_pad(slot(drill.clone()))).await;
        assert_eq!(
            refused_field(&result),
            format!("pads[0].drill{field}"),
            "{drill}"
        );
        assert_eq!(written, None, "{drill}");
    }
}

#[tokio::test]
async fn an_oval_hole_larger_than_its_pad_is_refused() {
    for (width, height, field) in [(1.3, 1.5, "width"), (1.0, 2.1, "height")] {
        let drill = json!({"shape": "oval", "width": width, "height": height});
        let (result, written) = create(one_pad(slot(drill))).await;
        assert_eq!(refused_field(&result), format!("pads[0].drill.{field}"));
        assert_eq!(written, None);
    }
    // A non-plated slot with no copper round it is the size of its pad.
    let mut pad = slot(json!({"shape": "oval", "width": 1.2, "height": 2}));
    pad["type"] = json!("np_thru_hole");
    assert!(created(one_pad(pad)).await.contains("(drill oval 1.2 2)"));
}

#[tokio::test]
async fn what_kicad_drops_from_a_pad_is_refused_instead_of_written() {
    let mut pad = slot(json!(0.6));
    pad["type"] = json!("smd");
    let (result, written) = create(one_pad(pad)).await;
    assert_eq!(refused_field(&result), "pads[0].drill");
    assert_eq!(written, None);

    let mut pad = slot(json!(0.6));
    pad["roundrect_rratio"] = json!(0.25);
    let (result, written) = create(one_pad(pad)).await;
    assert_eq!(refused_field(&result), "pads[0].roundrect_rratio");
    assert_eq!(written, None);

    let mut pad = slot(json!(0.6));
    pad["rotation"] = json!("90");
    let (result, written) = create(one_pad(pad)).await;
    assert_eq!(refused_field(&result), "pads[0].rotation");
    assert_eq!(written, None);
}

#[tokio::test]
async fn courtyard_and_silk_enclose_copper_the_offset_moves() {
    let rect = |source: &str, layer: &str| {
        let root = parse_sexp(source).unwrap();
        let rect = root
            .find_all("fp_rect")
            .into_iter()
            .find(|rect| rect.find_str("layer") == Some(layer))
            .unwrap();
        ["start", "end"].map(|corner| {
            let corner = rect.find(corner).unwrap();
            [corner.get_f64(1).unwrap(), corner.get_f64(2).unwrap()]
        })
    };
    let with_offset = |rotation: f64| {
        let mut pad =
            slot(json!({"shape": "circle", "diameter": 0.6, "offset": {"x": 1, "y": 0.25}}));
        pad["rotation"] = json!(rotation);
        pad["height"] = json!(1.2);
        one_pad(pad)
    };
    let flat = created(with_offset(0.0)).await;
    assert_eq!(rect(&flat, "F.CrtYd"), [[-0.8, -0.85], [2.1, 1.35]]);
    assert_eq!(rect(&flat, "F.SilkS"), [[-0.45, -0.5], [1.75, 1.0]]);
    // The box covers the 0.6 mm hole at (0, 0) as well as the copper. The
    // offset is in the pad's own frame, so a quarter turn moves it.
    let turned = created(with_offset(90.0)).await;
    assert_eq!(rect(&turned, "F.CrtYd"), [[-0.85, -2.1], [1.35, 0.8]]);

    let mut long = slot(json!(0.6));
    long["width"] = json!(4);
    long["height"] = json!(1);
    long["rotation"] = json!(90);
    let long = created(one_pad(long)).await;
    assert_eq!(rect(&long, "F.CrtYd"), [[-1.0, -2.5], [1.0, 2.5]]);
}

#[tokio::test]
async fn an_edit_sets_an_oval_hole_and_keeps_moves_or_clears_the_offset() {
    let oval = |offset: serde_json::Value| {
        let mut drill = json!({"shape": "oval", "width": 1, "height": 2});
        if offset != "absent" {
            drill["offset"] = offset;
        }
        json!({ "drill": drill })
    };
    for (before, args, after) in [
        ("(drill 0.8)", oval(json!("absent")), "(drill oval 1 2)"),
        (
            "(drill 0.8 (offset 0.5 0))",
            oval(json!("absent")),
            "(drill oval 1 2 (offset 0.5 0))",
        ),
        (
            "(drill 0.8 (offset 0.5 0))",
            oval(json!({"x": 0, "y": -0.5})),
            "(drill oval 1 2 (offset 0 -0.5))",
        ),
        (
            "(drill oval 1 2 (offset 0.5 0))",
            oval(json!(null)),
            "(drill oval 1 2)",
        ),
        (
            "(drill oval 1 2 (offset 0.5 0))",
            json!({"drill": {"shape": "circle", "diameter": 0.9}}),
            "(drill 0.9 (offset 0.5 0))",
        ),
    ] {
        let (response, written) = edited(&th(before), args.clone()).await;
        assert_eq!(written, format!("(footprint \"X\"\n  {}\n)\n", th(after)));
        assert_eq!(response["changed"], true, "{before} {args}");
    }
    let (response, _) = edited(&th("(drill 0.8 (offset 0.5 0))"), oval(json!("absent"))).await;
    assert_eq!(
        response["drill"],
        json!({"shape": "oval", "width": 1.0, "height": 2.0, "offset": {"x": 0.5, "y": 0.0}}),
        "{response}"
    );
}

#[tokio::test]
async fn pads_that_end_up_different_are_reported_one_by_one() {
    let pads = ["(offset 1 0)", "(offset 1 0)", "(offset 0 1)"]
        .map(|offset| th(&format!("(drill 0.8 {offset})")));
    let args = json!({"match_all": true, "drill": 0.9});
    let (response, _) = edited(&pads.join("\n  "), args).await;
    let x: Vec<_> = (0..3)
        .map(|pad| response["drill"][pad]["offset"]["x"].as_f64())
        .collect();
    assert_eq!(x, [Some(1.0), Some(1.0), Some(0.0)], "{response}");
}

#[tokio::test]
async fn a_repeated_edit_writes_nothing_and_says_so() {
    let kicad = include_str!("../../tests/fixtures/pad_drill_shapes_kicad10.kicad_mod");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    std::fs::write(&path, kicad).unwrap();
    let mut args = json!({
        "footprint_path": path, "pad_number": "3", "x": 8, "shape": "oval",
        "drill": {"shape": "oval", "width": 1, "height": 2, "offset": {"x": 0, "y": 1}}
    });
    let result = handle_edit_footprint_pad(&args, &ctx()).await.unwrap();
    let response = body(&result);
    assert_eq!(response["changed"], false, "{response}");
    assert_eq!(response["matched_count"], 1, "{response}");
    assert_eq!(response["updated_count"], 0, "{response}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), kicad);

    args["drill"]["height"] = json!(1.5);
    for changed in [true, false] {
        let result = handle_edit_footprint_pad(&args, &ctx()).await.unwrap();
        assert_eq!(body(&result)["changed"], changed, "{}", body(&result));
    }
}

#[tokio::test]
async fn a_refused_drill_edit_names_the_field_and_leaves_the_file_alone() {
    let smd = "(pad \"1\" smd rect (at 0 0) (size 2 3) (layers \"F.Cu\"))".to_string();
    let oval = json!({"shape": "oval", "width": 1, "height": 2});
    for (pad, args, field) in [
        (smd, json!({"drill": oval}), "drill"),
        (
            th("(drill 0.8)"),
            json!({"drill": {"shape": "oval", "width": 1, "height": 3.1}}),
            "drill.height",
        ),
        (
            th("(drill 0.8)"),
            json!({"drill": {"shape": "oval", "width": 1, "height": 0}}),
            "drill.height",
        ),
        // The pad shrinks below the hole it already has.
        (th("(drill oval 1 2)"), json!({"height": 1.9}), "height"),
        // The offset to keep cannot be read.
        (
            th("(drill 0.8 (offset x 0))"),
            json!({"drill": oval}),
            "drill",
        ),
        (
            th("(drill 0.8 (offset 3000 0))"),
            json!({"drill": oval}),
            "drill",
        ),
        (
            th("(drill 0.8) (drill 0.9)"),
            json!({"drill": oval}),
            "drill",
        ),
        (th("(drill 0.8)"), json!({"drill": true}), "drill"),
    ] {
        let (_dir, path, source) = saved(&pad);
        let result = edit(&path, args.clone()).await;
        assert_eq!(refused_field(&result), field, "{pad} {args}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source, "{args}");
    }
    // A hole already too wide does not hide that the new height is too small.
    let (_dir, path, source) = saved(&th("(drill oval 1.2 2)").replace("(size 2 3)", "(size 1 3)"));
    let result = edit(&path, json!({"height": 1.5})).await;
    assert_eq!(refused_field(&result), "height");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    assert!(!edit(&path, json!({"x": 1})).await.is_error);
    // The same call with room for the hole goes through.
    let (_, written) = edited(
        &th("(drill 0.8)"),
        json!({"height": 3.5, "drill": {"shape": "oval", "width": 1, "height": 3.1}}),
    )
    .await;
    assert!(
        written.contains("(size 2 3.5) (drill oval 1 3.1)"),
        "{written}"
    );
}

/// KiCad 10.0.8 keeps `(drill (offset X Y))` on an smd pad: copper moved off
/// its position, with no hole. Stock footprints use it (Raspberry Pi Pico).
#[tokio::test]
async fn an_smd_pad_with_an_offset_and_no_hole_reads_and_edits() {
    let pad =
        "(pad \"1\" smd rect (at 0 0) (size 3.8 2.2) (drill (offset -0.8 0)) (layers \"F.Cu\"))";
    let (response, written) = edited(pad, json!({"width": 3, "drill": null})).await;
    assert!(written.contains("(size 3 2.2) (drill (offset -0.8 0))"));
    assert_eq!(response["changed"], true);

    let (_dir, path, _) = saved(pad);
    let result = handle_get_footprint_info(
        &json!({"footprint_path": path, "include_pads": true}),
        &ctx(),
    )
    .await
    .unwrap();
    let info = body(&result);
    assert!(!result.is_error, "{info}");
    assert!(info["pads"][0]["drill"].is_null(), "{info}");
    assert_eq!(
        info["pads"][0]["copper_layers"][0]["offset"],
        json!({"x": -0.8, "y": 0.0}),
        "{info}"
    );
}

/// The plan check in both tools can fail: text that does not hold the
/// request is refused before the write.
#[test]
fn text_that_does_not_hold_the_request_is_refused() {
    let pad = PadSpec::from_args(
        &slot(json!({"shape": "oval", "width": 0.6, "height": 1.7, "offset": {"x": 0.1, "y": 0}})),
        "pads[0]",
    )
    .unwrap();
    let text = pad.to_sexp();
    let footprint = |pads: &str| parse_sexp(&format!("(footprint \"X\" {pads})")).unwrap();
    let planned = [pad];
    refuse_pads_that_differ(&footprint(&text), &planned).unwrap();
    for (pads, field) in [
        (text.replace(" (offset 0.1 0)", ""), "pads[0]"),
        (text.replace("1.7", "1.6"), "pads[0]"),
        (String::new(), "pads[0]"),
        (format!("{text} {text}"), "pads[1]"),
    ] {
        let error = refuse_pads_that_differ(&footprint(&pads), &planned).unwrap_err();
        assert_eq!(refused_field(&error), field, "{pads}");
    }

    let held = th("(drill oval 1 2 (offset 0 1))");
    for (args, differs) in [
        (
            json!({"x": 0, "y": 0, "width": 2, "height": 3, "shape": "oval"}),
            None,
        ),
        (json!({"x": 1}), Some("x")),
        (json!({"y": 1}), Some("y")),
        (json!({"width": 1}), Some("width")),
        (json!({"height": 2}), Some("height")),
        (json!({"shape": "rect"}), Some("shape")),
        (json!({"new_number": "2"}), Some("new_number")),
        (json!({"zone_connect": "solid"}), Some("zone_connect")),
        (json!({"drill": 1}), Some("drill")),
        (
            json!({"drill": {"shape": "oval", "width": 1, "height": 2}}),
            None,
        ),
        (
            json!({"drill": {"shape": "oval", "width": 1, "height": 2, "offset": null}}),
            Some("drill"),
        ),
        (
            json!({"drill": {"shape": "oval", "width": 1, "height": 2, "offset": {"x": 1, "y": 1}}}),
            Some("drill"),
        ),
    ] {
        let read = PadPatch::from_args(&args).unwrap().read_back(&held);
        match differs {
            None => assert!(read.is_ok(), "{args}"),
            Some(field) => {
                let error = body(&read.unwrap_err());
                let reason = error["error"]["reason"].as_str().unwrap();
                assert!(
                    reason.contains(&format!("requested {field}")),
                    "{args}: {reason}"
                );
            }
        }
    }
}

/// The drill argument both schemas advertise is the one the handlers parse.
#[test]
fn the_drill_schema_accepts_what_the_handlers_accept() {
    let schema = |name: &str, pointer: &str| {
        let tool = tools().into_iter().find(|tool| tool.name == name).unwrap();
        jsonschema::validator_for(tool.input_schema.pointer(pointer).unwrap()).unwrap()
    };
    let create = schema(
        "create_footprint",
        "/properties/pads/items/properties/drill",
    );
    let edit = schema("edit_footprint_pad", "/properties/drill");
    for (drill, accepted) in [
        (json!(0.8), true),
        (json!({"shape": "circle", "diameter": 0.8}), true),
        (
            json!({"shape": "oval", "width": 1, "height": 2, "offset": {"x": 1, "y": 0}}),
            true,
        ),
        (json!({"shape": "slot", "width": 1, "height": 2}), false),
        (json!({"shape": "oval", "width": 0, "height": 2}), false),
        (
            json!({"shape": "circle", "diameter": 0.8, "depth": 1}),
            false,
        ),
        (
            json!({"shape": "circle", "diameter": 0.8, "offset": {"x": 1}}),
            false,
        ),
        (json!("0.8"), false),
        (json!({"shape": "oval", "width": 1}), false),
        (json!({"shape": "circle", "width": 1, "height": 1}), false),
        (json!({"shape": "circle", "diameter": 1, "width": 1}), false),
        (json!({"diameter": 1}), false),
    ] {
        assert_eq!(create.is_valid(&drill), accepted, "{drill}");
        assert_eq!(edit.is_valid(&drill), accepted, "{drill}");
        let parsed = crate::tools::pad_spec::DrillArg::parse(&drill, "drill");
        assert_eq!(parsed.is_ok(), accepted, "{drill}");
    }
    let clear = json!({"shape": "circle", "diameter": 0.8, "offset": null});
    assert!(edit.is_valid(&clear) && !create.is_valid(&clear));
}

/// Each pad's header and modelled clauses as raw tokens, numbers in nm, keyed
/// by number and position. It does not go through `PadSpec`.
pub(super) fn pad_clauses(source: &str) -> Vec<(String, String)> {
    item_clauses(source, |item| item.head() == Some("pad"))
}

/// The clauses of the footprint children that `selected` picks.
pub(super) fn item_clauses(
    source: &str,
    selected: impl Fn(&SexpNode) -> bool,
) -> Vec<(String, String)> {
    fn tokens(node: &SexpNode, out: &mut Vec<String>) {
        match node.children() {
            Some(children) => {
                out.push("(".into());
                children.iter().for_each(|child| tokens(child, out));
                out.push(")".into());
            }
            None => {
                let atom = node.as_str().unwrap();
                out.push(
                    atom.parse::<f64>()
                        .map_or(atom.to_string(), |mm| format!("{:.0}nm", mm * 1e6)),
                );
            }
        }
    }
    let root = parse_sexp(source).unwrap();
    let mut items: Vec<_> = root
        .children()
        .unwrap()
        .iter()
        .filter(|item| selected(item))
        .map(|item| {
            let mut clauses = Vec::new();
            for child in item.children().unwrap() {
                match child.head() {
                    // KiCad adds these to what it saves.
                    Some("uuid" | "remove_unused_layers") => {}
                    // A set: KiCad writes the names in its own order.
                    Some("layers") => {
                        let mut names = Vec::new();
                        tokens(child, &mut names);
                        names.sort();
                        clauses.extend(names);
                    }
                    _ => tokens(child, &mut clauses),
                }
            }
            let owner = format!("{:?} {:?}", item.get(1), item.find("at"));
            (owner, clauses.join(" "))
        })
        .collect();
    items.sort();
    items
}

/// The file headless KiCad 10.0.8 wrote from this tool's output
/// (`usb_c_oval_drills_kicad10.README.md`).
const USB_C_KICAD: &str = include_str!("../../tests/fixtures/usb_c_oval_drills_kicad10.kicad_mod");

#[tokio::test]
async fn a_usb_c_receptacle_keeps_every_pad_clause_through_kicad() {
    let written = created(serde_json::from_str(USB_C_ARGS).unwrap()).await;
    assert_eq!(written.matches("(drill oval ").count(), 4, "{written}");
    assert_eq!(pad_clauses(&written), pad_clauses(USB_C_KICAD));
    // Negative control: one lost offset is a difference.
    let lost = written.replacen(" (offset 0.1 0)", "", 1);
    assert_ne!(lost, written);
    assert_ne!(pad_clauses(&lost), pad_clauses(USB_C_KICAD));
}
