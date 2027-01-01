//! Chamfers, fabrication properties and mask/paste margins through
//! `create_footprint` and `edit_footprint_pad` (issue #30, slice P3).

use super::library_drill_tests::{
    body, create, created, ctx, edit, edited, one_pad, pad_clauses, refused_field, saved,
};
use super::*;

const MODULE_ARGS: &str = include_str!("../../tests/fixtures/castellated_module.args.json");

/// Measured pads as KiCad 10.0.8 wrote them (`pad_fab_clauses_kicad10.README.md`).
const KICAD: &str = include_str!("../../tests/fixtures/pad_fab_clauses_kicad10.kicad_mod");

fn pad_with(extra: serde_json::Value) -> serde_json::Value {
    let mut pad = json!({
        "number": "1", "type": "smd", "shape": "rect",
        "x": 0, "y": 0, "width": 1, "height": 2
    });
    for (key, value) in extra.as_object().unwrap() {
        pad[key] = value.clone();
    }
    pad
}

fn smd(shape: &str, clauses: &str) -> String {
    format!("(pad \"1\" smd {shape} (at 0 0) (size 1 2) (layers \"F.Cu\"){clauses})")
}

async fn refused_create(extra: serde_json::Value) -> String {
    let (result, written) = create(one_pad(pad_with(extra.clone()))).await;
    let field = refused_field(&result);
    assert_eq!(written, None, "{extra}");
    field
}

#[tokio::test]
async fn new_clauses_are_written_where_kicad_writes_them() {
    for (extra, clauses) in [
        (
            json!({"shape": "chamfered_rect", "chamfer": {"ratio": 0.25, "corners": ["bottom_right", "top_left"]}}),
            "smd roundrect (at 0 0) (size 1 2) (layers \"F.Cu\" \"F.Paste\" \"F.Mask\") \
             (roundrect_rratio 0) (chamfer_ratio 0.25) (chamfer top_left bottom_right))",
        ),
        (
            json!({"shape": "chamfered_rect", "roundrect_rratio": 0.1, "chamfer": {"ratio": 0.5, "corners": ["top_right"]}}),
            "(roundrect_rratio 0.1) (chamfer_ratio 0.5) (chamfer top_right))",
        ),
        (
            json!({"fab_property": "bga"}),
            "(size 1 2) (property pad_prop_bga) (layers",
        ),
        (
            json!({"type": "np_thru_hole", "drill": 1, "fab_property": "mechanical"}),
            "(drill 1) (property pad_prop_mechanical) (layers",
        ),
        (
            json!({"solder_paste_ratio": -0.1, "solder_paste_margin": -0.05, "solder_mask_margin": 0.05}),
            "\"F.Mask\") (solder_mask_margin 0.05) (solder_paste_margin -0.05) \
             (solder_paste_margin_ratio -0.1))",
        ),
    ] {
        let written = created(one_pad(pad_with(extra.clone()))).await;
        assert!(written.contains(clauses), "{extra}: {written}");
    }
}

#[tokio::test]
async fn a_malformed_value_is_refused_on_its_field_without_writing() {
    let chamfer =
        |chamfer: serde_json::Value| json!({"shape": "chamfered_rect", "chamfer": chamfer});
    for (extra, field) in [
        (
            chamfer(json!({"ratio": 0.2, "corners": ["middle"]})),
            "chamfer.corners[0]",
        ),
        (
            chamfer(json!({"ratio": 0.2, "corners": ["top_left", "top_left"]})),
            "chamfer.corners[1]",
        ),
        (
            chamfer(json!({"ratio": 0.2, "corners": [1]})),
            "chamfer.corners[0]",
        ),
        (
            chamfer(json!({"ratio": 0.2, "corners": []})),
            "chamfer.corners",
        ),
        (chamfer(json!({"ratio": 0.2})), "chamfer.corners"),
        (chamfer(json!({"corners": ["top_left"]})), "chamfer.ratio"),
        (
            chamfer(json!({"ratio": 0, "corners": ["top_left"]})),
            "chamfer.ratio",
        ),
        (
            chamfer(json!({"ratio": 0.51, "corners": ["top_left"]})),
            "chamfer.ratio",
        ),
        (
            chamfer(json!({"ratio": 0.2, "corners": ["top_left"], "size": 1})),
            "chamfer.size",
        ),
        (chamfer(json!(0.2)), "chamfer"),
        (chamfer(json!(null)), "chamfer"),
        (json!({"shape": "chamfered_rect"}), "chamfer"),
        (json!({"fab_property": "pad_prop_bga"}), "fab_property"),
        (json!({"fab_property": 1}), "fab_property"),
        (json!({"fab_property": null}), "fab_property"),
        (json!({"solder_mask_margin": "0.1"}), "solder_mask_margin"),
        (json!({"solder_mask_margin": 3000}), "solder_mask_margin"),
        (json!({"solder_paste_margin": null}), "solder_paste_margin"),
        (json!({"solder_paste_ratio": -10}), "solder_paste_ratio"),
        (json!({"solder_paste_ratio": "x"}), "solder_paste_ratio"),
    ] {
        assert_eq!(
            refused_create(extra.clone()).await,
            format!("pads[0].{field}"),
            "{extra}"
        );
    }
}

#[tokio::test]
async fn a_chamfer_on_another_shape_is_refused() {
    let chamfer = json!({"ratio": 0.2, "corners": ["top_left"]});
    for shape in ["circle", "rect", "oval", "roundrect"] {
        let extra = json!({"shape": shape, "chamfer": chamfer});
        assert_eq!(refused_create(extra).await, "pads[0].chamfer", "{shape}");

        let (_dir, path, before) = saved(&smd("rect", ""));
        for args in [
            json!({"shape": shape, "chamfer": chamfer}),
            json!({"chamfer": chamfer}),
        ] {
            assert_eq!(
                refused_field(&edit(&path, args).await),
                "chamfer",
                "{shape}"
            );
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
}

/// KiCad 10.0.8 reads a zero margin in a footprint older than format 20240202
/// as no override, and `create_footprint` writes format 20240108.
#[tokio::test]
async fn a_zero_margin_kicad_would_drop_is_refused() {
    for field in [
        "solder_mask_margin",
        "solder_paste_margin",
        "solder_paste_ratio",
    ] {
        for zero in [0.0, 4e-7] {
            if field == "solder_paste_ratio" && zero != 0.0 {
                continue;
            }
            assert_eq!(
                refused_create(json!({ field: zero })).await,
                format!("pads[0].{field}")
            );
        }
        let pad = smd("rect", "");
        for (version, kept) in [
            ("(version 20240201) ", false),
            ("", false),
            ("(version 20240202) ", true),
        ] {
            let (_dir, path, _) = saved(&format!("{version}{pad}"));
            let before = std::fs::read_to_string(&path).unwrap();
            let result = edit(&path, json!({ field: 0 })).await;
            if kept {
                assert!(!result.is_error, "{}", body(&result));
                assert_eq!(body(&result)[field], 0.0, "{}", body(&result));
                assert!(std::fs::read_to_string(&path).unwrap().contains(" 0)"));
            } else {
                assert_eq!(refused_field(&result), field, "{version}");
                assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            }
        }
    }
}

#[tokio::test]
async fn an_edit_sets_replaces_and_removes_each_clause() {
    let corner = |ratio: f64| json!({"ratio": ratio, "corners": ["top_left"]});
    for (before, args, after) in [
        (
            smd("rect", " (uuid \"u\")"),
            json!({"shape": "chamfered_rect", "chamfer": corner(0.25)}),
            smd("roundrect", " (roundrect_rratio 0) (chamfer_ratio 0.25) (chamfer top_left) (uuid \"u\")"),
        ),
        // A rounded pad keeps its corner radius.
        (
            smd("roundrect", " (roundrect_rratio 0.1)"),
            json!({"shape": "chamfered_rect", "chamfer": corner(0.25)}),
            smd("roundrect", " (roundrect_rratio 0.1) (chamfer_ratio 0.25) (chamfer top_left)"),
        ),
        (
            smd("roundrect", " (roundrect_rratio 0) (chamfer_ratio 0.2) (chamfer top_right)"),
            json!({"chamfer": corner(0.3), "roundrect_rratio": 0.05}),
            smd("roundrect", " (roundrect_rratio 0.05) (chamfer_ratio 0.3) (chamfer top_left)"),
        ),
        // Square corners are no roundrect, so the default radius applies.
        (
            smd("roundrect", " (roundrect_rratio 0) (chamfer_ratio 0.2) (chamfer top_right)"),
            json!({"shape": "roundrect"}),
            smd("roundrect", " (roundrect_rratio 0.25)"),
        ),
        (
            smd("roundrect", " (roundrect_rratio 0.1) (chamfer_ratio 0.2) (chamfer top_right)"),
            json!({"shape": "rect"}),
            smd("rect", ""),
        ),
        (
            smd("rect", ""),
            json!({"shape": "roundrect", "roundrect_rratio": 0.3}),
            smd("roundrect", " (roundrect_rratio 0.3)"),
        ),
        (
            smd("rect", " (solder_mask_margin 0.1) (solder_paste_margin 0.2) (solder_paste_margin_ratio 0.3)"),
            json!({"solder_mask_margin": null, "solder_paste_margin": -0.2, "solder_paste_ratio": null}),
            smd("rect", " (solder_paste_margin -0.2)"),
        ),
    ] {
        let (response, written) = edited(&before, args.clone()).await;
        assert_eq!(written, format!("(footprint \"X\"\n  {after}\n)\n"), "{args}");
        assert_eq!(response["changed"], true, "{args}");
    }

    let fab = smd("rect", "");
    let (response, written) = edited(&fab, json!({"fab_property": "testpoint"})).await;
    assert!(
        written.contains("(size 1 2) (property pad_prop_testpoint) (layers"),
        "{written}"
    );
    assert_eq!(response["fab_property"], "testpoint");
    let held = fab.replace("(layers", "(property pad_prop_bga) (layers");
    let (response, written) = edited(&held, json!({"fab_property": null})).await;
    assert!(written.contains(&fab), "{written}");
    assert!(response["fab_property"].is_null(), "{response}");
    assert!(response.as_object().unwrap().contains_key("fab_property"));
}

/// The corner radius an edit leaves, for pads the model cannot read or KiCad
/// would read differently.
#[tokio::test]
async fn an_edit_of_an_odd_pad_leaves_the_corners_it_says() {
    let corner = json!({"ratio": 0.3, "corners": ["top_left"]});
    let mut wrong = Vec::new();
    for (before, args, after) in [
        // KiCad refuses the `chamfered_rect` token, so a corner edit mends it.
        (
            smd("chamfered_rect", " (chamfer_ratio 0.2) (chamfer top_left)"),
            json!({"chamfer": corner}),
            smd("roundrect", " (chamfer_ratio 0.3) (chamfer top_left)"),
        ),
        // KiCad keeps this ratio, which the model refuses.
        (
            smd(
                "roundrect",
                " (roundrect_rratio 0) (chamfer_ratio 0.7) (chamfer top_left)",
            ),
            json!({"shape": "roundrect"}),
            smd("roundrect", " (roundrect_rratio 0.25)"),
        ),
        // KiCad ignores the ratio of a rect pad.
        (
            smd("rect", " (roundrect_rratio 0.4)"),
            json!({"shape": "chamfered_rect", "chamfer": corner}),
            smd(
                "roundrect",
                " (roundrect_rratio 0) (chamfer_ratio 0.3) (chamfer top_left)",
            ),
        ),
    ] {
        let (_, written) = edited(&before, args.clone()).await;
        if written != format!("(footprint \"X\"\n  {after}\n)\n") {
            wrong.push(format!("{before} {args} -> {written}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn an_edit_reports_what_the_written_pad_holds() {
    let args = json!({
        "shape": "chamfered_rect",
        "chamfer": {"ratio": 0.25, "corners": ["bottom_left", "top_left"]},
        "roundrect_rratio": 0.1, "solder_mask_margin": 0.05000004,
        "solder_paste_margin": -0.1, "solder_paste_ratio": -0.05
    });
    let (response, _) = edited(&smd("rect", ""), args).await;
    for (field, held) in [
        ("shape", json!("chamfered_rect")),
        (
            "chamfer",
            json!({"ratio": 0.25, "corners": ["top_left", "bottom_left"]}),
        ),
        ("roundrect_rratio", json!(0.1)),
        ("solder_mask_margin", json!(0.05)),
        ("solder_paste_margin", json!(-0.1)),
        ("solder_paste_ratio", json!(-0.05)),
    ] {
        assert_eq!(response[field], held, "{response}");
    }
}

#[tokio::test]
async fn an_edit_that_cannot_hold_is_refused_without_writing() {
    for (pad, args, field) in [
        (
            smd("rect", ""),
            json!({"shape": "chamfered_rect"}),
            "chamfer",
        ),
        (
            smd(
                "roundrect",
                " (roundrect_rratio 0.1) (chamfer_ratio 0.2) (chamfer)",
            ),
            json!({"shape": "chamfered_rect"}),
            "chamfer",
        ),
        (
            smd("rect", ""),
            json!({"roundrect_rratio": 0.1}),
            "roundrect_rratio",
        ),
        (
            smd("roundrect", " (chamfer_ratio 0) (chamfer top_left)"),
            json!({"shape": "chamfered_rect"}),
            "chamfer",
        ),
        // KiCad reads this pad as chamfered with a radius of 0.25, so a radius
        // of 0 must not be written without asking.
        (
            smd("rect", " (chamfer_ratio 0.2) (chamfer top_left)"),
            json!({"shape": "chamfered_rect"}),
            "chamfer",
        ),
        (
            smd("roundrect", ""),
            json!({"shape": "rect", "roundrect_rratio": 0.1}),
            "roundrect_rratio",
        ),
        (
            smd("roundrect", ""),
            json!({"roundrect_rratio": null}),
            "roundrect_rratio",
        ),
        (smd("roundrect", ""), json!({"chamfer": null}), "chamfer"),
        (
            smd("rect", ""),
            json!({"fab_property": "gold"}),
            "fab_property",
        ),
        (
            smd("rect", " (property pad_prop_bga) (property pad_prop_bga)"),
            json!({"fab_property": "testpoint"}),
            "fab_property",
        ),
    ] {
        let (_dir, path, before) = saved(&pad);
        let result = edit(&path, args.clone()).await;
        assert_eq!(refused_field(&result), field, "{args}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
}

/// Setting every clause KiCad wrote to the value it already has changes no
/// byte, whatever KiCad's layout or corner order.
#[tokio::test]
async fn repeating_what_kicad_wrote_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("PadFab.kicad_mod");
    std::fs::write(&path, KICAD).unwrap();
    for (pad, mut args) in [
        (
            "1",
            json!({"shape": "chamfered_rect", "roundrect_rratio": 0, "chamfer": {"ratio": 0.25, "corners": ["bottom_right", "top_left"]}}),
        ),
        ("2", json!({"shape": "chamfered_rect"})),
        (
            "3",
            json!({"solder_mask_margin": 0.05, "solder_paste_margin": -0.05, "solder_paste_ratio": -0.1}),
        ),
        (
            "4",
            json!({"solder_mask_margin": 0, "solder_paste_margin": 0, "solder_paste_ratio": 0}),
        ),
        (
            "",
            json!({"fab_property": "heatsink", "solder_mask_margin": 0.1}),
        ),
        (
            "6",
            json!({"fab_property": "testpoint", "solder_mask_margin": null}),
        ),
    ] {
        args["footprint_path"] = json!(path);
        args["pad_number"] = json!(pad);
        let result = handle_edit_footprint_pad(&args, &ctx()).await.unwrap();
        assert_eq!(body(&result)["changed"], false, "{}", body(&result));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), KICAD, "{pad}");
    }
}

#[tokio::test]
async fn saved_pads_report_their_fabrication_clauses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("PadFab.kicad_mod");
    std::fs::write(&path, KICAD).unwrap();
    let args = json!({"footprint_path": path, "include_pads": true});
    let info = body(&handle_get_footprint_info(&args, &ctx()).await.unwrap());
    let pads = &info["pads"];
    assert_eq!(pads[0]["fab_property"], "heatsink", "{info}");
    assert_eq!(pads[3]["solder_mask_margin"], 0.05, "{info}");
    assert_eq!(pads[3]["solder_paste_margin"], -0.05, "{info}");
    assert_eq!(pads[3]["solder_paste_ratio"], -0.1, "{info}");
    assert_eq!(pads[4]["solder_mask_margin"], 0.0, "{info}");
    for field in ["fab_property", "solder_mask_margin", "solder_paste_ratio"] {
        assert_eq!(
            pads[1].get(field),
            Some(&serde_json::Value::Null),
            "{field}: {info}"
        );
    }
}

#[test]
fn both_schemas_advertise_what_the_handlers_accept() {
    let validator = |name: &str, pointer: &str, field: &str| {
        let tool = tools().into_iter().find(|tool| tool.name == name).unwrap();
        let schema = tool.input_schema.pointer(&format!("{pointer}/{field}"));
        jsonschema::validator_for(schema.unwrap_or_else(|| panic!("{name} has no {field}")))
            .unwrap()
    };
    let create = |field: &str| {
        validator(
            "create_footprint",
            "/properties/pads/items/properties",
            field,
        )
    };
    let edit = |field: &str| validator("edit_footprint_pad", "/properties", field);
    for (field, value, accepted) in [
        ("shape", json!("chamfered_rect"), true),
        (
            "chamfer",
            json!({"ratio": 0.5, "corners": ["top_left", "top_right", "bottom_left", "bottom_right"]}),
            true,
        ),
        (
            "chamfer",
            json!({"ratio": 0, "corners": ["top_left"]}),
            false,
        ),
        (
            "chamfer",
            json!({"ratio": 0.6, "corners": ["top_left"]}),
            false,
        ),
        ("chamfer", json!({"ratio": 0.1, "corners": []}), false),
        (
            "chamfer",
            json!({"ratio": 0.1, "corners": ["top_left", "top_left"]}),
            false,
        ),
        (
            "chamfer",
            json!({"ratio": 0.1, "corners": ["middle"]}),
            false,
        ),
        ("chamfer", json!({"ratio": 0.1}), false),
        (
            "chamfer",
            json!({"ratio": 0.1, "corners": ["top_left"], "x": 1}),
            false,
        ),
        ("chamfer", json!(null), false),
        ("roundrect_rratio", json!(0.5), true),
        ("roundrect_rratio", json!(0.6), false),
        ("fab_property", json!("gold"), false),
        ("solder_mask_margin", json!(-0.1), true),
        ("solder_paste_margin", json!("1"), false),
        ("solder_paste_ratio", json!(1), true),
        ("solder_paste_ratio", json!(1.1), false),
    ] {
        assert_eq!(
            create(field).is_valid(&value),
            accepted,
            "create {field} {value}"
        );
        assert_eq!(
            edit(field).is_valid(&value),
            accepted,
            "edit {field} {value}"
        );
        let parsed = PadPatch::from_args(&json!({ field: value.clone() }));
        assert_eq!(parsed.is_ok(), accepted, "{field} {value}");
    }
    for (_, name, _) in crate::tools::pad_spec::PAD_FAB_PROPERTIES {
        assert!(create("fab_property").is_valid(&json!(name)), "{name}");
        assert!(edit("fab_property").is_valid(&json!(name)), "{name}");
        PadPatch::from_args(&json!({ "fab_property": name })).unwrap();
    }
    for field in [
        "fab_property",
        "solder_mask_margin",
        "solder_paste_margin",
        "solder_paste_ratio",
    ] {
        assert!(edit(field).is_valid(&json!(null)), "{field}");
        assert!(!create(field).is_valid(&json!(null)), "{field}");
    }
}

/// The plan check can fail for each new argument.
#[test]
fn a_pad_that_lost_a_requested_clause_is_refused() {
    let held = smd("rect", "");
    for (args, field) in [
        (json!({"roundrect_rratio": 0.1}), "roundrect_rratio"),
        (
            json!({"chamfer": {"ratio": 0.1, "corners": ["top_left"]}}),
            "chamfer",
        ),
        (json!({"fab_property": "bga"}), "fab_property"),
        (json!({"solder_mask_margin": 1}), "solder_mask_margin"),
        (json!({"solder_paste_margin": 1}), "solder_paste_margin"),
        (json!({"solder_paste_ratio": 1}), "solder_paste_ratio"),
    ] {
        let error = PadPatch::from_args(&args)
            .unwrap()
            .read_back(&held)
            .unwrap_err();
        let reason = body(&error)["error"]["reason"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(reason.contains(&format!("requested {field}")), "{reason}");
    }
}

/// The file headless KiCad 10.0.8 wrote from this tool's output
/// (`castellated_module_kicad10.README.md`).
const MODULE_KICAD: &str =
    include_str!("../../tests/fixtures/castellated_module_kicad10.kicad_mod");

#[tokio::test]
async fn a_castellated_module_keeps_every_pad_clause_through_kicad() {
    let written = created(serde_json::from_str(MODULE_ARGS).unwrap()).await;
    assert_eq!(
        written.matches("pad_prop_castellated").count(),
        6,
        "{written}"
    );
    assert_eq!(pad_clauses(&written), pad_clauses(MODULE_KICAD));
    // Negative controls: one lost clause is a difference.
    for clause in [
        " (property pad_prop_heatsink)",
        " (chamfer top_left)",
        " (solder_mask_margin 0.05)",
        " (solder_paste_margin_ratio -0.05)",
    ] {
        let lost = written.replacen(clause, "", 1);
        assert_ne!(lost, written, "{clause}");
        assert_ne!(pad_clauses(&lost), pad_clauses(MODULE_KICAD), "{clause}");
    }
}

#[tokio::test]
async fn generated_silk_stays_outside_a_widened_mask_opening() {
    let silk = |source: String| {
        let root = parse_sexp(&source).unwrap();
        let rects = root.find_all("fp_rect");
        let silk = rects
            .iter()
            .find(|rect| rect.find_str("layer") == Some("F.SilkS"))
            .unwrap();
        let end = silk.find("end").unwrap();
        [end.get_f64(1).unwrap(), end.get_f64(2).unwrap()]
    };
    for (extra, end) in [
        (json!({}), [0.65, 1.15]),
        (json!({"solder_mask_margin": 0.2}), [0.85, 1.35]),
        (json!({"solder_mask_margin": -0.2}), [0.65, 1.15]),
        (
            json!({"solder_mask_margin": 0.2, "layers": ["B.Cu", "B.Mask"]}),
            [0.65, 1.15],
        ),
    ] {
        let written = created(one_pad(pad_with(extra.clone()))).await;
        assert_eq!(silk(written), end, "{extra}");
    }

    // The 1 mm high reference stays above the silk line at -3.15.
    let written = created(one_pad(pad_with(json!({"solder_mask_margin": 2})))).await;
    let root = parse_sexp(&written).unwrap();
    let reference = root.find("fp_text").unwrap().find("at").unwrap();
    assert_eq!(reference.get_f64(2), Some(-4.15), "{written}");
}
