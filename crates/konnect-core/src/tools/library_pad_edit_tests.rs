use super::*;
use crate::router::ToolRouter;
use crate::tools::ServerConfig;
use std::sync::Arc;

const FOOTPRINT: &str = concat!(
    "(footprint \"X\" (version 20240108) (generator \"pcbnew\")\n",
    "  (layer \"F.Cu\")\n",
    "  (pad \"1\" smd rect (at 1 2 90) (size 1 1.5) (layers \"F.Cu\" \"F.Paste\" \"F.Mask\"))\n",
    "  (pad \"2\" thru_hole circle (at 3 4) (size 1.6 1.6) (drill 0.8) (layers \"*.Cu\"))\n",
    "  (pad \"2\" smd rect (at 5 6) (size 1 1) (layers \"F.Cu\"))\n",
    "  (pad \"3\" smd roundrect\n",
    "    (at 7 8)\n",
    "    (size 2 2)\n",
    "    (roundrect_rratio 0.1)\n",
    "    (layers \"F.Cu\"))\n",
    "  (pad \"4\" smd rect\n",
    "    (at 9 10)\n",
    "    (size 2 2)\n",
    "    (layers \"F.Cu\"))\n",
    ")\n"
);

fn ctx() -> ToolContext {
    ToolContext::new(ServerConfig::default(), Arc::new(ToolRouter::new()))
}

fn footprint_file(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

fn text(result: &CallToolResult) -> String {
    match result.content.first() {
        Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
        other => panic!("expected text, got {other:?}"),
    }
}

async fn edit(path: &std::path::Path, mut args: serde_json::Value) -> CallToolResult {
    args["footprint_path"] = json!(path.display().to_string());
    handle_edit_footprint_pad(&args, &ctx()).await.unwrap()
}

async fn edited(args: serde_json::Value) -> String {
    let (_d, path) = footprint_file(FOOTPRINT);
    let result = edit(&path, args).await;
    assert!(!result.is_error, "{}", text(&result));
    std::fs::read_to_string(&path).unwrap()
}

#[tokio::test]
async fn moving_one_axis_keeps_the_other_and_the_rotation() {
    let after = edited(json!({"pad_number": "1", "x": 10.5})).await;
    assert!(after.contains("(at 10.5 2 90)"), "{after}");
    let after = edited(json!({"pad_number": "1", "y": -3.25})).await;
    assert!(after.contains("(at 1 -3.25 90)"), "{after}");
}

#[tokio::test]
async fn resizing_one_dimension_keeps_the_other() {
    let after = edited(json!({"pad_number": "1", "width": 2.5})).await;
    assert!(after.contains("(size 2.5 1.5)"), "{after}");
    let after = edited(json!({"pad_number": "1", "height": 0.75})).await;
    assert!(after.contains("(size 1 0.75)"), "{after}");
}

#[tokio::test]
async fn drill_is_replaced_when_present() {
    let after = edited(json!({"pad_number": "2", "drill": 1.1})).await;
    assert!(
        after.contains("(drill 1.1)") && !after.contains("(drill 0.8)"),
        "{after}"
    );
}

#[tokio::test]
async fn renumbering_changes_only_the_first_matching_pad_unless_match_all_is_set() {
    let after = edited(json!({"pad_number": "2", "new_number": "9"})).await;
    assert_eq!(after.matches("(pad \"9\"").count(), 1, "{after}");
    assert_eq!(after.matches("(pad \"2\"").count(), 1, "{after}");

    let after = edited(json!({"pad_number": "2", "new_number": "9", "match_all": true})).await;
    assert_eq!(after.matches("(pad \"9\"").count(), 2, "{after}");
    assert_eq!(after.matches("(pad \"2\"").count(), 0, "{after}");
}

#[tokio::test]
async fn changing_to_roundrect_adds_a_ratio_in_the_pads_own_layout() {
    let after = edited(json!({"pad_number": "1", "shape": "roundrect"})).await;
    assert!(after.contains("smd roundrect (at 1 2 90)"), "{after}");
    assert!(
        after.contains(" (roundrect_rratio 0.25))"),
        "inline pad: {after}"
    );

    let after = edited(json!({"pad_number": "4", "shape": "roundrect"})).await;
    assert!(
        after.contains("\n    (roundrect_rratio 0.25)"),
        "multi-line pad: {after}"
    );
}

#[tokio::test]
async fn leaving_roundrect_drops_the_ratio_and_keeping_it_does_not_duplicate_it() {
    let after = edited(json!({"pad_number": "3", "shape": "oval"})).await;
    assert!(!after.contains("(roundrect_rratio 0.1)"), "{after}");
    let after = edited(json!({"pad_number": "3", "shape": "roundrect"})).await;
    assert_eq!(after.matches("roundrect_rratio").count(), 1, "{after}");
    assert!(after.contains("(roundrect_rratio 0.1)"), "{after}");
}

#[tokio::test]
async fn a_zone_connection_is_reported_as_read_back_from_the_written_pad() {
    let (_d, path) = footprint_file(FOOTPRINT);
    let result = edit(&path, json!({"pad_number": "1", "zone_connect": "thermal"})).await;
    assert!(!result.is_error, "{}", text(&result));
    let body: serde_json::Value = serde_json::from_str(&text(&result)).unwrap();
    assert_eq!(body["zone_connect"], "thermal");
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("(zone_connect"));
}

#[tokio::test]
async fn every_invalid_pad_edit_argument_is_refused_without_writing() {
    let cases = [
        (json!({"pad_number": "1", "new_number": 5}), "new_number"),
        (json!({"pad_number": "1", "match_all": "yes"}), "match_all"),
        (
            json!({"pad_number": "1", "shape": "hexagon"}),
            "unsupported standard shape 'hexagon'",
        ),
        (
            json!({"pad_number": "1", "shape": 3}),
            "must be a string when supplied",
        ),
        (
            json!({"pad_number": "1", "zone_connect": "sideways"}),
            "unsupported zone connection 'sideways'",
        ),
        (
            json!({"pad_number": "1", "zone_connect": 1}),
            "zone_connect",
        ),
        (
            json!({"pad_number": "77", "x": 1.0}),
            "pad '77' was not found",
        ),
    ];
    for (args, needle) in cases {
        let (_d, path) = footprint_file(FOOTPRINT);
        let result = edit(&path, args.clone()).await;
        assert!(result.is_error, "{args}: {}", text(&result));
        assert!(
            text(&result).contains(needle),
            "{needle}: {}",
            text(&result)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), FOOTPRINT, "{args}");
    }
    let (_d, path) = footprint_file(FOOTPRINT);
    let result = handle_edit_footprint_pad(
        &json!({"footprint_path": path.display().to_string(), "x": 1.0}),
        &ctx(),
    )
    .await
    .unwrap();
    assert!(result.is_error, "pad_number is required");
}

#[tokio::test]
async fn a_file_that_is_not_a_footprint_is_refused_untouched() {
    for (content, needle) in [
        ("(kicad_sch (version 1))", "footprint_path"),
        ("(footprint \"X\" (pad \"1\"", "malformed"),
    ] {
        let (_d, path) = footprint_file(content);
        let result = edit(&path, json!({"pad_number": "1", "x": 1.0})).await;
        assert!(result.is_error, "{content}: {}", text(&result));
        assert!(
            text(&result).contains(needle),
            "{needle}: {}",
            text(&result)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }
}

const DRILLS: &str = include_str!("../../tests/fixtures/pad_drill_shapes_kicad10.kicad_mod");
const CRLF_TABS: &str = include_str!("../../tests/fixtures/pad_zone_connect_kicad10.kicad_mod");

fn refused_field(result: &CallToolResult) -> serde_json::Value {
    assert!(result.is_error, "{}", text(result));
    let body: serde_json::Value = serde_json::from_str(&text(result)).unwrap();
    assert_eq!(body["error"]["kind"], "invalid_argument", "{body}");
    body["error"]["field"].clone()
}

async fn edit_source(source: &str, args: serde_json::Value) -> (CallToolResult, String) {
    let (_d, path) = footprint_file(source);
    let result = edit(&path, args).await;
    (result, std::fs::read_to_string(&path).unwrap())
}

fn replaced_after(source: &str, anchor: &str, from: &str, to: &str) -> String {
    let start = source.find(anchor).expect("anchor");
    let tail = &source[start..];
    assert!(tail.contains(from), "{from} after {anchor}");
    format!("{}{}", &source[..start], tail.replacen(from, to, 1))
}

#[tokio::test]
async fn a_numeric_drill_on_an_oval_hole_is_refused_on_drill_without_writing() {
    for pad in ["2", "3"] {
        let (result, after) = edit_source(DRILLS, json!({"pad_number": pad, "drill": 1.2})).await;
        assert_eq!(refused_field(&result), "drill", "pad {pad}: {after}");
        assert!(text(&result).contains("oval"), "{}", text(&result));
        assert_eq!(after, DRILLS, "pad {pad}");
    }
}

fn drill_pad(drill: &str) -> String {
    format!("(footprint \"X\"\n  (pad \"1\" thru_hole circle (at 0 0) (size 2 2) {drill} (layers \"*.Cu\"))\n)\n")
}

#[tokio::test]
async fn a_round_drill_written_with_two_equal_numbers_is_resized_on_both() {
    for (before, expected) in [
        ("(drill 0.8 0.8)", "(drill 1.2 1.2)"),
        (
            "(drill 0.8 0.80 (offset 0 1))",
            "(drill 1.2 1.2 (offset 0 1))",
        ),
    ] {
        let source = drill_pad(before);
        let (result, after) = edit_source(&source, json!({"pad_number": "1", "drill": 1.2})).await;
        assert!(!result.is_error, "{before}: {}", text(&result));
        assert_eq!(after, drill_pad(expected), "{before}");
    }
}

async fn assert_drill_refused_untouched(drills: &[&str]) {
    for drill in drills {
        let source = drill_pad(drill);
        let (result, after) = edit_source(&source, json!({"pad_number": "1", "drill": 1.2})).await;
        assert_eq!(refused_field(&result), "drill", "{drill}: {after}");
        assert_eq!(after, source, "{drill}");
    }
}

#[tokio::test]
async fn a_drill_with_two_unequal_numbers_is_refused_on_drill_without_writing() {
    assert_drill_refused_untouched(&["(drill 0.8 1)", "(drill 0.8 1 (offset 0 1))"]).await;
}

#[tokio::test]
async fn a_quoted_oval_or_a_non_numeric_drill_is_refused_on_drill_without_writing() {
    assert_drill_refused_untouched(&[
        "(drill \"oval\" 1 2)",
        "(drill \"oval\" 1 2 (offset 0 1))",
        "(drill wide)",
    ])
    .await;
    let (result, _) = edit_source(
        &drill_pad("(drill \"oval\" 1 2)"),
        json!({"pad_number": "1", "drill": 1.2}),
    )
    .await;
    assert!(text(&result).contains("oval hole"), "{}", text(&result));
}

#[tokio::test]
async fn a_numeric_drill_keeps_the_offset_kicad_nests_inside_it() {
    let (result, after) = edit_source(DRILLS, json!({"pad_number": "1", "drill": 1.2})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(after, DRILLS.replacen("(drill 1\n", "(drill 1.2\n", 1));
}

#[tokio::test]
async fn a_pad_number_that_looks_like_a_clause_is_neither_edited_nor_mistaken_for_one() {
    let source = DRILLS.replacen("(pad \"4\"", "(pad \"(at 9)\"", 1);
    let (result, after) = edit_source(&source, json!({"pad_number": "(at 9)", "x": 5})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        after,
        replaced_after(&source, "(pad \"(at 9)\"", "(at 12 0)", "(at 5 0)")
    );

    let source = DRILLS.replacen("(pad \"4\"", "(pad \"(size 1)\"", 1);
    let (result, after) = edit_source(&source, json!({"pad_number": "(size 1)", "width": 3})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        after,
        replaced_after(&source, "(pad \"(size 1)\"", "(size 2 2)", "(size 3 2)")
    );

    let source = DRILLS.replacen("(pad \"4\"", "(pad \"a\\\"b\"", 1);
    let (result, after) =
        edit_source(&source, json!({"pad_number": "a\"b", "new_number": "7"})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(after, source.replacen("(pad \"a\\\"b\"", "(pad \"7\"", 1));
}

#[tokio::test]
async fn a_non_number_coordinate_is_refused_on_its_field() {
    for field in ["x", "y"] {
        let (result, after) = edit_source(FOOTPRINT, json!({"pad_number": "1", field: "5"})).await;
        assert_eq!(refused_field(&result), field);
        assert_eq!(after, FOOTPRINT, "{field}");
    }
}

#[tokio::test]
async fn editing_a_kicad_saved_crlf_tab_pad_changes_only_the_edited_bytes() {
    let pad = "\t(pad \"1\" thru_hole circle";
    let cases = [
        (json!({"x": 1.5}), "(at 0 0)", "(at 1.5 0)"),
        (json!({"y": -2}), "(at 0 0)", "(at 0 -2)"),
        (json!({"width": 4}), "(size 3.6 3.6)", "(size 4 3.6)"),
        (json!({"height": 4}), "(size 3.6 3.6)", "(size 3.6 4)"),
        (json!({"drill": 3}), "(drill 3.2)", "(drill 3)"),
        (json!({"new_number": "9"}), "(pad \"1\"", "(pad \"9\""),
        (
            json!({"shape": "oval"}),
            "thru_hole circle",
            "thru_hole oval",
        ),
        (json!({"shape": "roundrect"}), "circle\r\n", "roundrect\r\n"),
    ];
    for (mut args, from, to) in cases {
        args["pad_number"] = json!("1");
        let (result, after) = edit_source(CRLF_TABS, args.clone()).await;
        assert!(!result.is_error, "{args}: {}", text(&result));
        let mut expected = replaced_after(CRLF_TABS, pad, from, to);
        if args["shape"] == "roundrect" {
            expected = replaced_after(
                &expected,
                "\t(pad \"1\" thru_hole roundrect",
                "(remove_unused_layers no)\r\n",
                "(remove_unused_layers no)\r\n\t\t(roundrect_rratio 0.25)\r\n",
            );
        }
        assert_eq!(after, expected, "{args}");
    }

    for args in [
        json!({"pad_number": "1"}),
        json!({"pad_number": "1", "x": 0, "y": 0, "width": 3.6, "drill": 3.2}),
    ] {
        let (result, after) = edit_source(CRLF_TABS, args.clone()).await;
        assert!(!result.is_error, "{args}: {}", text(&result));
        assert_eq!(
            after, CRLF_TABS,
            "{args} must leave the file byte-identical"
        );
    }
}

#[tokio::test]
async fn saved_pads_report_the_offset_kicad_nests_inside_the_drill() {
    let (_d, path) = footprint_file(DRILLS);
    let result = handle_get_footprint_info(
        &json!({"footprint_path": path.display().to_string(), "include_pads": true}),
        &ctx(),
    )
    .await
    .unwrap();
    assert!(!result.is_error, "{}", text(&result));
    let body: serde_json::Value = serde_json::from_str(&text(&result)).unwrap();
    let offset = |index: usize| body["pads"][index]["copper_layers"][0]["offset"].clone();
    assert_eq!(offset(0), json!({"x": 0.5, "y": 0.0}), "{body}");
    assert_eq!(offset(2), json!({"x": 0.0, "y": 1.0}), "{body}");
    for index in [1, 3] {
        assert!(offset(index).is_null(), "pad {index}: {body}");
    }
}

#[test]
fn a_child_goes_where_kicad_writes_it_and_a_repeated_one_is_refused() {
    use super::pad_edit::set_pad_child;
    let set = |pad, head, clause| set_pad_child(pad, head, clause, "x");
    assert_eq!(
        set("(pad \"1\" smd rect)", "drill", Some("(drill 1)")).unwrap(),
        "(pad \"1\" smd rect (drill 1))"
    );
    assert_eq!(
        set("(pad \"1\" smd rect (at 1 2) (uuid \"u\"))", "at", None).unwrap(),
        "(pad \"1\" smd rect (uuid \"u\"))"
    );
    let repeated = "(pad \"1\" smd rect (at 1 2) (layers \"F.Cu\") (at 3 4))";
    for clause in [Some("(at 5 6)"), None] {
        assert_eq!(
            refused_field(&set(repeated, "at", clause).unwrap_err()),
            "x"
        );
    }
}

#[tokio::test]
async fn an_edit_with_nothing_to_change_in_the_pad_is_refused_on_its_field() {
    let cases = [
        (
            "(pad \"1\" smd rect (size 1 1) (layers \"F.Cu\"))",
            json!({"x": 1}),
            "x",
        ),
        (
            "(pad \"1\" smd rect (at 0) (size 1 1) (layers \"F.Cu\"))",
            json!({"y": 1}),
            "y",
        ),
        (
            "(pad \"1\" smd rect (at 0 0) (layers \"F.Cu\"))",
            json!({"height": 1}),
            "height",
        ),
        (
            "(pad \"1\" thru_hole rect (at 0 0) (size 1 1) (drill (offset 0 1)) (layers \"*.Cu\"))",
            json!({"drill": 0.5}),
            "drill",
        ),
    ];
    for (pad, mut args, field) in cases {
        let source = format!("(footprint \"X\"\n  {pad}\n)\n");
        args["pad_number"] = json!("1");
        let (result, after) = edit_source(&source, args.clone()).await;
        assert_eq!(refused_field(&result), field, "{args}");
        assert_eq!(after, source, "{args}");
    }
}

const DRILLS_EDITED_BY_KICAD: &str =
    include_str!("../../tests/fixtures/pad_drill_shapes_edited_kicad10.kicad_mod");

#[tokio::test]
async fn edited_drill_pads_match_what_kicad_wrote_back_after_upgrade() {
    let (_d, path) = footprint_file(DRILLS);
    for args in [
        json!({"pad_number": "1", "drill": 1.2}),
        json!({"pad_number": "3", "x": 9}),
        json!({"pad_number": "4", "shape": "roundrect"}),
    ] {
        let result = edit(&path, args.clone()).await;
        assert!(!result.is_error, "{args}: {}", text(&result));
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        DRILLS_EDITED_BY_KICAD
    );
}

#[tokio::test]
async fn match_all_refuses_every_pad_when_one_matching_hole_is_oval() {
    let source = DRILLS.replacen("(pad \"2\"", "(pad \"1\"", 1);
    let (result, after) = edit_source(
        &source,
        json!({"pad_number": "1", "drill": 1.2, "match_all": true}),
    )
    .await;
    assert_eq!(refused_field(&result), "drill");
    assert_eq!(after, source);
}

#[tokio::test]
async fn a_non_ascii_pad_number_is_edited_as_a_token() {
    let source = DRILLS.replacen("(pad \"4\"", "(pad \"端子(at 1)\"", 1);
    let (result, after) = edit_source(
        &source,
        json!({"pad_number": "端子(at 1)", "x": 5, "new_number": "端子2"}),
    )
    .await;
    assert!(!result.is_error, "{}", text(&result));
    let expected = replaced_after(&source, "(pad \"端子(at 1)\"", "(at 12 0)", "(at 5 0)")
        .replacen("(pad \"端子(at 1)\"", "(pad \"端子2\"", 1);
    assert_eq!(after, expected);
}

#[tokio::test]
async fn an_explicit_null_coordinate_leaves_the_pad_alone() {
    let (result, after) = edit_source(FOOTPRINT, json!({"pad_number": "1", "x": null})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(after, FOOTPRINT);
}

#[test]
fn an_added_drill_goes_before_a_fab_property() {
    use super::pad_edit::set_pad_child;
    assert_eq!(
        set_pad_child(
            "(pad \"1\" smd rect\n\t(at 0 0)\n\t(size 1 1)\n\t(property pad_prop_bga)\n\t(layers \"F.Cu\")\n)",
            "drill",
            Some("(drill 0.3)"),
            "drill"
        )
        .unwrap(),
        "(pad \"1\" smd rect\n\t(at 0 0)\n\t(size 1 1)\n\t(drill 0.3)\n\t(property pad_prop_bga)\n\t(layers \"F.Cu\")\n)"
    );
}

fn one_pad(pad: &str) -> String {
    format!("(footprint \"X\"\n  {pad}\n)\n")
}

async fn assert_refused_untouched(source: &str, args: serde_json::Value, field: &str) {
    let (result, after) = edit_source(source, args.clone()).await;
    assert_eq!(refused_field(&result), field, "{args}: {after}");
    assert_eq!(after, source, "{args}");
}

#[tokio::test]
async fn a_pad_with_a_repeated_edited_child_is_refused_on_the_edited_field() {
    let th = "(pad \"1\" thru_hole circle (at 0 0) (size 2 2)";
    let cases = [
        (
            format!("{th} (drill 0.8) (drill oval 1 2 (offset 0 1)) (layers \"*.Cu\"))"),
            json!({"drill": 1.2}),
            "drill",
        ),
        (
            format!("{th} (at 3 4) (layers \"*.Cu\"))"),
            json!({"x": 1}),
            "x",
        ),
        (
            format!("{th} (layers \"*.Cu\") (zone_connect 1) (zone_connect 2))"),
            json!({"zone_connect": "none"}),
            "zone_connect",
        ),
        (
            "(pad \"1\" smd rect (at 0 0) (size 2 2) (layers \"F.Cu\") (chamfer_ratio 0.1) (chamfer_ratio 0.2))".to_string(),
            json!({"shape": "oval"}),
            "shape",
        ),
    ];
    for (pad, mut args, field) in cases {
        args["pad_number"] = json!("1");
        assert_refused_untouched(&one_pad(&pad), args.clone(), field).await;
        args["match_all"] = json!(true);
        let clean =
            "(pad \"1\" thru_hole circle (at 9 9) (size 2 2) (drill 0.8) (layers \"*.Cu\"))";
        assert_refused_untouched(
            &format!("(footprint \"X\"\n  {clean}\n  {pad}\n)\n"),
            args,
            field,
        )
        .await;
    }
    // Negative control: the same edit on a pad with one drill succeeds.
    let source = one_pad(&format!("{th} (drill 0.8) (layers \"*.Cu\"))"));
    let (result, after) = edit_source(&source, json!({"pad_number": "1", "drill": 1.2})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(after, source.replacen("(drill 0.8)", "(drill 1.2)", 1));
}

#[tokio::test]
async fn a_pad_with_a_quoted_child_head_is_refused_before_writing() {
    let th = "(pad \"1\" thru_hole circle (at 0 0) (size 2 2)";
    assert_refused_untouched(
        &one_pad(&format!("{th} (\"drill\" oval 1 2) (layers \"*.Cu\"))")),
        json!({"pad_number": "1", "drill": 1.2}),
        "drill",
    )
    .await;
    assert_refused_untouched(
        &one_pad(&format!(
            "{th} (drill 0.8) (layers \"*.Cu\") (\"zone_connect\" 2))"
        )),
        json!({"pad_number": "1", "zone_connect": "none"}),
        "zone_connect",
    )
    .await;
    // Negative control: the bare head is edited.
    let source = one_pad(&format!(
        "{th} (drill 0.8) (layers \"*.Cu\") (zone_connect 2))"
    ));
    let (result, after) =
        edit_source(&source, json!({"pad_number": "1", "zone_connect": "none"})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        after,
        source.replacen("(zone_connect 2)", "(zone_connect 0)", 1)
    );
}

#[tokio::test]
async fn a_bare_number_replacing_a_quoted_token_stays_a_separate_token() {
    for (at, expected) in [
        ("(at \"1\"2 90)", "(at 3 2 90)"),
        ("(at \"1\"2)", "(at 3 2)"),
    ] {
        let source = one_pad(&format!(
            "(pad \"1\" smd rect {at} (size 2 2) (layers \"F.Cu\"))"
        ));
        let (result, after) = edit_source(&source, json!({"pad_number": "1", "x": 3})).await;
        assert!(!result.is_error, "{at}: {}", text(&result));
        assert_eq!(after, source.replacen(at, expected, 1));
    }
}

#[tokio::test]
async fn a_numeric_drill_on_a_pad_without_a_hole_is_refused_on_drill() {
    for kind in ["smd", "connect"] {
        let source = one_pad(&format!(
            "(pad \"1\" {kind} rect (at 0 0) (size 1 1.5) (layers \"F.Cu\" \"F.Mask\"))"
        ));
        let (result, after) = edit_source(&source, json!({"pad_number": "1", "drill": 0.6})).await;
        assert_eq!(refused_field(&result), "drill", "{kind}: {after}");
        assert!(text(&result).contains(kind), "{}", text(&result));
        assert_eq!(after, source, "{kind}");
    }
    // Negative control: a thru-hole pad without a drill gets one.
    let source = one_pad("(pad \"1\" thru_hole circle (at 0 0) (size 2 2) (layers \"*.Cu\"))");
    let (result, after) = edit_source(&source, json!({"pad_number": "1", "drill": 0.6})).await;
    assert!(!result.is_error, "{}", text(&result));
    assert_eq!(
        after,
        source.replacen("(size 2 2)", "(size 2 2) (drill 0.6)", 1)
    );
}

#[tokio::test]
async fn a_drill_that_is_not_a_finite_number_is_refused_on_drill() {
    assert_drill_refused_untouched(&["(drill nan)", "(drill inf)", "(drill inf inf)"]).await;
    let (result, after) = edit_source(FOOTPRINT, json!({"pad_number": "2", "drill": "0.6"})).await;
    assert_eq!(refused_field(&result), "drill");
    assert_eq!(after, FOOTPRINT);
}
