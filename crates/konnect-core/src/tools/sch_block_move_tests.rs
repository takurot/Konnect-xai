//! #37: `move_region` with `include: "all"` moves a block rigidly. Acceptance
//! ids (A1…) refer to `docs/plans/issue-37-move-region.md`.

use super::*;
use crate::mcp::protocol::ToolContent;
use konnect_sexp::geometry::round6;
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const FIXTURE: &str = include_str!("../../tests/fixtures/region_block_kicad10.kicad_sch");
/// The box around the fixture's block.
const BLOCK: [f64; 4] = [90.0, 60.0, 152.0, 108.0];
/// The box around the spot where tests insert one loose item.
const LOOSE: [f64; 4] = [190.0, 90.0, 212.0, 130.0];

pub(super) fn body(result: &CallToolResult) -> Value {
    let ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text result");
    };
    serde_json::from_str(text).unwrap()
}

pub(super) async fn call(args: Value) -> CallToolResult {
    let definition = sch_components::tools()
        .into_iter()
        .find(|definition| definition.name == "move_region")
        .unwrap();
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    (definition.handler)(&args, context).await.unwrap()
}

pub(super) fn request(path: &Path, area: [f64; 4], dx: f64, dy: f64) -> Value {
    json!({
        "schematic": path, "include": "all", "dx": dx, "dy": dy,
        "x1": area[0], "y1": area[1], "x2": area[2], "y2": area[3],
    })
}

fn saved(source: &str) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("region_block_kicad10.kicad_sch");
    std::fs::write(&path, source).unwrap();
    (directory, path)
}

/// Move `area` of `source`; the response and the file afterwards.
async fn moved(source: &str, area: [f64; 4], dx: f64, dy: f64) -> (Value, String) {
    let (_directory, path) = saved(source);
    let result = call(request(&path, area, dx, dy)).await;
    let response = body(&result);
    assert!(!result.is_error, "{response}");
    (response, std::fs::read_to_string(&path).unwrap())
}

/// The refusal reasons, once the file is shown to be untouched.
async fn blocked(source: &str, area: [f64; 4], dx: f64, dy: f64) -> Vec<String> {
    let (_directory, path) = saved(source);
    let result = call(request(&path, area, dx, dy)).await;
    let response = body(&result);
    assert!(result.is_error, "{response}");
    assert_eq!(response["error"]["kind"], "plan_blocked", "{response}");
    assert_eq!(response["error"]["operation"], "move_region", "{response}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    response["error"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reason| reason.as_str().unwrap().to_owned())
        .collect()
}

fn assert_reason(reasons: &[String], parts: &[&str]) {
    assert!(
        reasons
            .iter()
            .any(|reason| parts.iter().all(|part| reason.contains(part))),
        "no reason with {parts:?} in {reasons:#?}"
    );
}

/// The fixture with `items` added at the end of the sheet.
fn with_items(items: &str) -> String {
    let close = FIXTURE.rfind(')').unwrap();
    format!("{}\t{items}\n{}", &FIXTURE[..close], &FIXTURE[close..])
}

/// [`with_items`], with `definition` embedded as well.
fn with_symbol(definition: &str, items: &str) -> String {
    with_items(items).replacen(
        "\t(lib_symbols\n",
        &format!("\t(lib_symbols\n\t\t{definition}\n"),
        1,
    )
}

fn placed(lib_id: &str, reference: &str, x: f64, y: f64) -> String {
    format!(
        "(symbol (lib_id \"{lib_id}\") (at {x} {y} 0) (unit 1) (uuid \"u-{reference}\") \
         (property \"Reference\" \"{reference}\" (at {x} {y} 0) (effects (font (size 1.27 1.27)))))"
    )
}

fn wire(x1: f64, y1: f64, x2: f64, y2: f64) -> String {
    line("wire", x1, y1, x2, y2)
}

fn line(kind: &str, x1: f64, y1: f64, x2: f64, y2: f64) -> String {
    format!("({kind} (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"u-loose\"))")
}

fn area(x1: f64, y1: f64, x2: f64, y2: f64) -> String {
    format!(
        "(rule_area (dnp yes) (polyline (pts (xy {x1} {y1}) (xy {x2} {y1}) (xy {x2} {y2}) \
         (xy {x1} {y2}) (xy {x1} {y1})) (uuid \"u-area\")))"
    )
}

/// Positions in `node`, in file order.
fn positions(node: &SexpNode) -> Vec<(f64, f64)> {
    const TAGS: [&str; 6] = ["at", "xy", "start", "mid", "end", "center"];
    if node.head().is_some_and(|tag| TAGS.contains(&tag)) {
        return vec![(node.get_f64(1).unwrap(), node.get_f64(2).unwrap())];
    }
    node.children()
        .unwrap_or_default()
        .iter()
        .flat_map(positions)
        .collect()
}

/// Every changed token of the file, as (old, new) lines with the same words.
fn changed_lines<'a>(before: &'a str, after: &'a str) -> Vec<(&'a str, &'a str)> {
    assert_eq!(before.lines().count(), after.lines().count());
    before
        .lines()
        .zip(after.lines())
        .filter(|(old, new)| old != new)
        .collect()
}

// ─── A1, A3, A7, A11: what moves and what stays ───────────────────────────────

#[tokio::test]
async fn every_block_item_moves_by_the_offset_and_nothing_else_changes() {
    for (dx, dy) in [(0.0, 50.8), (0.5, 50.0001), (-25.4, 48.26)] {
        let (_, after) = moved(FIXTURE, BLOCK, dx, dy).await;
        for (old, new) in changed_lines(FIXTURE, &after) {
            let tag = new.trim_start().trim_start_matches('(');
            assert!(
                ["at ", "xy ", "start ", "mid ", "end ", "center "]
                    .iter()
                    .any(|known| tag.starts_with(known)),
                "{old} -> {new}"
            );
        }
        let (old, new) = (parse_sexp(FIXTURE).unwrap(), parse_sexp(&after).unwrap());
        let (mut block, mut rest) = (0, 0);
        for (old, new) in old
            .children()
            .unwrap()
            .iter()
            .zip(new.children().unwrap())
            .filter(|(old, _)| old.head().is_some_and(|tag| tag != "lib_symbols"))
        {
            // The fixture's outside parts all start right of x = 170, apart
            // from the frame, which starts left of the block.
            let places = positions(old);
            if places.is_empty() || places[0].0 > 170.0 || places[0].0 < 90.0 {
                assert_eq!(old, new);
                rest += 1;
                continue;
            }
            let expected: Vec<_> = places
                .iter()
                .map(|(x, y)| (round6(x + dx), round6(y + dy)))
                .collect();
            assert_eq!(positions(new), expected, "{old:?}");
            block += 1;
        }
        assert_eq!((block, rest > 10), (38, true));
    }
}

#[tokio::test]
async fn the_response_counts_the_block_by_kind() {
    let (response, after) = moved(FIXTURE, BLOCK, 0.0, 50.8).await;
    assert_eq!(response["include"], "all");
    assert_eq!(
        (&response["dx"], &response["dy"]),
        (&json!(0.0), &json!(50.8))
    );
    assert_eq!(
        response["items_moved"],
        json!({
            "symbol": 7, "wire": 7, "junction": 2, "no_connect": 1, "label": 4,
            "global_label": 1, "hierarchical_label": 1, "netclass_flag": 1, "rule_area": 1,
            "bus": 1, "bus_entry": 2, "sheet": 1, "text": 1, "text_box": 1, "rectangle": 1,
            "circle": 1, "arc": 1, "bezier": 1, "polyline": 1, "table": 1, "image": 1
        }),
        "{response}"
    );
    assert_eq!(response["moved_count"], 7, "{response}");
    assert_eq!(response["moved_unit_count"], 7, "{response}");
    let r1 = response["placements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|placement| placement["reference"] == "R1")
        .unwrap();
    assert_eq!((&r1["x"], &r1["y"]), (&json!(101.6), &json!(127.0)));
    assert_eq!(response["junctions_added_count"], 0);
    assert_eq!(response["junctions_pruned_count"], 0);
    assert_eq!(response["no_connects_moved_count"], 1);
    let marker = &response["no_connects_moved"][0];
    assert_eq!(marker["from"], json!({ "x": 114.3, "y": 77.47 }));
    assert_eq!(marker["to"], json!({ "x": 114.3, "y": 128.27 }));
    // A7: the frame around both halves of the sheet stays.
    assert_eq!(response["drawings_left"][0]["kind"], "rectangle");
    assert_eq!(response["drawings_left"].as_array().unwrap().len(), 1);
    assert!(after.contains("(start 85.09 55.88)"));
}

#[tokio::test]
async fn the_box_corners_may_come_in_any_order() {
    let [x1, y1, x2, y2] = BLOCK;
    let (_, straight) = moved(FIXTURE, BLOCK, 0.0, 50.8).await;
    let (_, swapped) = moved(FIXTURE, [x2, y2, x1, y1], 0.0, 50.8).await;
    assert_eq!(straight, swapped);
}

#[tokio::test]
async fn moving_there_and_back_restores_the_file() {
    let [x1, y1, x2, y2] = BLOCK;
    let (_, there) = moved(FIXTURE, BLOCK, 0.5, 50.0001).await;
    let landed = [x1 + 0.5, y1 + 50.0001, x2 + 0.5, y2 + 50.0001];
    let (_, back) = moved(&there, landed, -0.5, -50.0001).await;
    assert_eq!(back, FIXTURE);
}

#[tokio::test]
async fn a_bus_alias_and_a_symbol_without_pins_do_not_stop_a_move() {
    let source = with_symbol(
        "(symbol \"X:LOGO\" (symbol \"LOGO_0_1\" (rectangle (start -1 1) (end 1 -1))))",
        &format!(
            "(bus_alias \"ALIAS\" (members \"D0\" \"D1\")) {}",
            placed("X:LOGO", "LOGO1", 139.7, 64.77)
        ),
    );
    let (response, _) = moved(&source, BLOCK, 0.0, 50.8).await;
    assert_eq!(response["items_moved"]["symbol"], 8, "{response}");
}

#[tokio::test]
async fn an_empty_box_writes_nothing() {
    let (response, after) = moved(FIXTURE, [1.0, 1.0, 2.0, 2.0], 0.0, 2.54).await;
    assert_eq!(response["moved_count"], 0, "{response}");
    assert_eq!(response["items_moved"], json!({}), "{response}");
    assert_eq!(after, FIXTURE);
}

// ─── A4: refusals ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_item_across_the_edge_blocks_the_move() {
    for (area, kind) in [
        ([90.0, 60.0, 118.0, 108.0], "wire"),
        // Both ends are outside; the wire only passes through.
        ([104.0, 84.0, 106.0, 86.0], "wire"),
        ([126.0, 60.0, 128.0, 80.0], "bus "),
        ([126.0, 70.0, 128.0, 72.0], "bus_entry"),
        ([140.0, 70.0, 151.0, 79.0], "sheet"),
        ([107.0, 90.0, 123.0, 100.0], "rule_area"),
    ] {
        let reasons = blocked(FIXTURE, area, 0.0, 50.8).await;
        assert_reason(&reasons, &[kind, "crosses the edge"]);
    }
}

#[tokio::test]
async fn a_diagonal_wire_beside_the_box_does_not_block() {
    // Its bounding box covers the corner of the block, the wire does not.
    let source = with_items(&wire(140.0, 40.0, 180.0, 70.0));
    moved(&source, BLOCK, 0.0, 50.8).await;
}

#[tokio::test]
async fn an_item_attached_to_something_outside_blocks_the_move() {
    // VCC and its wire, without the R1 pin the wire ends on.
    let reasons = blocked(FIXTURE, [100.0, 66.0, 106.0, 74.0], 0.0, -12.7).await;
    assert_reason(&reasons, &["detach", "wire", "R1", "(101.6, 72.39)"]);
    // R9 without the wire on its pin 2.
    let reasons = blocked(FIXTURE, [176.0, 70.0, 179.0, 79.0], 0.0, -12.7).await;
    assert_reason(&reasons, &["detach", "R9", "wire", "(177.8, 80.01)"]);
    // The R3 no-connect without R3.
    let reasons = blocked(FIXTURE, [113.0, 77.0, 115.0, 78.0], 0.0, -2.54).await;
    assert_reason(&reasons, &["detach", "no_connect", "R3"]);
}

#[tokio::test]
async fn landing_on_something_outside_blocks_the_move() {
    let end = wire(195.58, 100.33, 195.58, 95.25);
    let label = |x: f64, y: f64| format!("(label \"Z\" (at {x} {y} 0) (uuid \"u-loose\"))");
    let point = |kind: &str| format!("({kind} (at 195.58 100.33) (uuid \"u-loose\"))");
    for (item, dx, dy, parts) in [
        // Onto the middle of the OTHER wire, where KiCad needs no dot for a
        // label and would need one for a wire end.
        (
            end.clone(),
            0.0,
            -20.32,
            ["touch", "wire", "(195.58, 80.01)"],
        ),
        (
            label(195.58, 100.33),
            0.0,
            -20.32,
            ["touch", "label", "wire"],
        ),
        (
            point("junction"),
            0.0,
            -20.32,
            ["touch", "junction", "wire"],
        ),
        (
            point("no_connect"),
            0.0,
            -20.32,
            ["touch", "no_connect", "wire"],
        ),
        (
            point("netclass_flag"),
            0.0,
            -20.32,
            ["touch", "netclass_flag", "wire"],
        ),
        // Onto R9 pin 1.
        (end, -17.78, -27.94, ["touch", "R9", "(177.8, 72.39)"]),
        // Onto the sheet pin D0, past the wire that ends there.
        (
            label(195.58, 100.33),
            -58.42,
            -26.67,
            ["touch", "sheet", "(137.16, 73.66)"],
        ),
        (
            line("bus", 195.58, 110.49, 205.74, 110.49),
            20.32,
            -33.02,
            ["touch", "bus ", "(215.9, 77.47)"],
        ),
        (
            "(bus_entry (at 195.58 110.49) (size 2.54 2.54) (uuid \"u-loose\"))".to_owned(),
            17.78,
            -35.56,
            ["touch", "bus_entry", "(215.9, 77.47)"],
        ),
    ] {
        let reasons = blocked(&with_items(&item), LOOSE, dx, dy).await;
        assert_reason(&reasons, &parts);
    }
}

#[tokio::test]
async fn an_outside_item_under_the_landing_wire_blocks_the_move() {
    // The moved wire passes over R9 pin 1 with neither of its ends there.
    let source = with_items(&wire(200.66, 100.33, 205.74, 100.33));
    let reasons = blocked(&source, LOOSE, -25.4, -27.94).await;
    assert_reason(&reasons, &["touch", "R9", "(177.8, 72.39)"]);
}

#[tokio::test]
async fn a_label_almost_on_a_diagonal_wire_touches_it() {
    let items = format!(
        "{} (label \"Z\" (at 195.58 100.33 0) (uuid \"u-z\"))",
        wire(165.1, 120.65, 175.26, 125.73)
    );
    // kicad-cli 10.0.8 joins a label 0.0003 mm off along X, not 0.01 mm.
    let (dx, dy) = (170.18 - 195.58, 123.19 - 100.33);
    let source = with_items(&items);
    let reasons = blocked(&source, LOOSE, dx + 0.0003, dy).await;
    assert_reason(&reasons, &["touch", "label", "wire"]);
    moved(&source, LOOSE, dx + 0.01, dy).await;
}

#[tokio::test]
async fn a_move_that_may_change_a_rule_area_is_blocked() {
    let region = area(195.58, 95.25, 210.82, 105.41);
    // R30 into the area, and out of it.
    let into = with_items(&format!(
        "{region} {}",
        placed("Device:R", "R30", 203.2, 120.65)
    ));
    let only_r30 = [200.0, 118.0, 206.0, 122.0];
    let reasons = blocked(&into, only_r30, 0.0, -20.32).await;
    assert_reason(&reasons, &["rule_area", "R30"]);
    let out = with_items(&format!(
        "{region} {}",
        placed("Device:R", "R30", 203.2, 100.33)
    ));
    let reasons = blocked(&out, [202.0, 99.0, 204.0, 101.0], 0.0, 20.32).await;
    assert_reason(&reasons, &["rule_area", "R30"]);
    // The area moves onto a symbol that stays.
    let reasons = blocked(&into, [195.0, 95.0, 211.0, 106.0], 0.0, 20.32).await;
    assert_reason(&reasons, &["rule_area", "R30"]);
    // A sheet has no connection point here, and still lies in the area.
    let sheet = with_items(&format!(
        "{region} (sheet (at 198.12 97.79) (size 5.08 2.54) (uuid \"u-sheet\"))"
    ));
    let reasons = blocked(&sheet, [198.0, 97.0, 204.0, 101.0], 0.0, 20.32).await;
    assert_reason(&reasons, &["rule_area", "sheet"]);
}

#[tokio::test]
async fn text_that_may_reach_a_rule_area_blocks_the_move() {
    let region = area(195.58, 95.25, 200.66, 127.0);
    let text = "W".repeat(30);
    let library = format!(
        "(symbol \"X:LT\" (symbol \"LT_0_1\" (text \"{text}\" (at 0 0 0) \
         (effects (font (size 1.27 1.27))))))"
    );
    let symbol = placed("X:LT", "U30", 218.44, 110.49);
    let column = [217.0, 100.0, 220.0, 120.0];
    let source = with_symbol(&library, &format!("{region} {symbol}"));
    let reasons = blocked(&source, column, 0.0, 2.54).await;
    assert_reason(&reasons, &["rule_area", "U30"]);

    let field = |value: &str, extra: &str| {
        with_items(&format!(
            "{region} {} (property \"Note\" \"{value}\" (at 218.44 110.49 0) {extra} \
             (effects (font (size 1.27 1.27)))))",
            placed("Device:R", "R30", 218.44, 110.49)
                .strip_suffix(')')
                .unwrap()
        ))
    };
    for (value, extra) in [(text.as_str(), ""), ("${NOTE}", "")] {
        let reasons = blocked(&field(value, extra), column, 0.0, 2.54).await;
        assert_reason(&reasons, &["rule_area", "R30"]);
    }
    // KiCad ignores a hidden field, and a short one cannot reach the area.
    moved(&field(&text, "(hide yes)"), column, 0.0, 2.54).await;
    moved(&field("v", ""), column, 0.0, 2.54).await;
}

#[tokio::test]
async fn a_small_move_inside_a_large_rule_area_is_allowed() {
    let source = with_items(&format!(
        "{} {}",
        area(195.58, 95.25, 220.98, 127.0),
        placed("Device:R", "R30", 208.28, 110.49)
    ));
    moved(&source, [207.0, 109.0, 209.0, 112.0], 2.54, 2.54).await;
    // A sheet without pins is known to be inside by its outline.
    let source = with_items(&format!(
        "{} (sheet (at 203.2 107.95) (size 5.08 2.54) (uuid \"u-sheet\"))",
        area(195.58, 95.25, 220.98, 127.0)
    ));
    moved(&source, [203.0, 107.0, 209.0, 112.0], 2.54, 2.54).await;
}

#[tokio::test]
async fn geometry_that_cannot_be_read_blocks_the_move() {
    let nowhere = placed("X:NONE", "U30", 203.2, 110.49);
    let stub = placed("X:STUB", "U31", 203.2, 110.49);
    let bad_pin = "(symbol \"X:BAD\" (symbol \"BAD_1_1\" (pin passive line (at a 0 0) \
                   (length 1) (name \"~\") (number \"1\"))))";
    for (source, parts) in [
        (with_items("(mystery (at 1 2))"), ["mystery", "kind"]),
        (with_items(&nowhere), ["U30", "pin geometry"]),
        (
            with_symbol("(symbol \"X:STUB\" (extends \"R\"))", &stub),
            ["U31", "pin geometry"],
        ),
        (
            with_symbol(bad_pin, &placed("X:BAD", "U32", 203.2, 110.49)),
            ["U32", "pin geometry"],
        ),
        (
            with_items("(symbol (at 1 2 0) (uuid \"u-odd\"))"),
            ["symbol", "u-odd"],
        ),
        (
            FIXTURE.replacen("(at 107.95 85.09 0)", "(at nope 85.09 0)", 1),
            ["label", "position"],
        ),
        (
            FIXTURE.replacen("(xy 190.5 80.01)", "(xy 190.5)", 1),
            ["wire", "position"],
        ),
        (
            with_items("(wire (pts (xy 1 1)) (uuid \"u-short\"))"),
            ["wire", "u-short"],
        ),
        (
            with_items("(bus_entry (at 1 1) (uuid \"u-entry\"))"),
            ["bus_entry", "u-entry"],
        ),
    ] {
        assert_ne!(source, FIXTURE);
        assert_reason(&blocked(&source, BLOCK, 0.0, 50.8).await, &parts);
    }
}

/// The sheet reader takes a quoted number, the text edit does not, so only the
/// check of the planned text against the plan can catch this.
#[tokio::test]
async fn a_position_the_edit_cannot_move_blocks_the_move() {
    let source = FIXTURE.replacen("(at 107.95 85.09 0)", "(at 107.95 \"85.09\" 0)", 1);
    assert_ne!(source, FIXTURE);
    let reasons = blocked(&source, BLOCK, 0.0, 50.8).await;
    assert_reason(&reasons, &["label", "would not land exactly"]);
}

#[test]
fn an_edit_outside_the_block_is_found() {
    let sheet = |x: i32| parse_sexp(&format!("(kicad_sch (text \"a\" (at {x} 0 0)))")).unwrap();
    let edits = |block: &[usize]| {
        super::sch_block_move::outside_edits(&sheet(1), &sheet(2), &block.iter().copied().collect())
    };
    assert_reason(&edits(&[]), &["would also change text"]);
    assert!(edits(&[0]).is_empty());
}

// ─── Review findings ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_computed_corner_on_the_edge_of_the_box_is_inside() {
    // 0.1 + 0.2 is above 0.3 in floating point.
    let source = with_items("(sheet (at 0.1 0.1) (size 0.2 0.2) (uuid \"u-sheet\"))");
    let (response, _) = moved(&source, [0.0, 0.0, 0.3, 0.3], 2.54, 2.54).await;
    assert_eq!(response["items_moved"]["sheet"], 1, "{response}");
}

#[tokio::test]
async fn an_offset_wider_than_half_the_range_is_allowed() {
    let source = with_items("(text \"far\" (at -100000 10 0) (uuid \"u-far\"))");
    let (_, after) = moved(&source, [-100_001.0, 0.0, -99_999.0, 20.0], 200_000.0, 0.0).await;
    assert!(after.contains("(at 100000 10 0) (uuid \"u-far\")"));
}

#[tokio::test]
async fn a_rule_area_whose_outline_cuts_the_box_blocks_the_move() {
    let source = with_items(
        "(rule_area (polyline (pts (xy 190 90) (xy 210 90) (xy 190 110)) (uuid \"u-area\"))) \
         (text \"note\" (at 200 100 0) (uuid \"u-note\"))",
    );
    let reasons = blocked(&source, [198.0, 98.0, 202.0, 102.0], 0.0, 2.54).await;
    assert_reason(&reasons, &["rule_area"]);
}

#[tokio::test]
async fn an_unreadable_angle_or_missing_anchor_blocks_the_move() {
    for angle in ["NaN", "sideways"] {
        let odd = placed("Device:R", "R30", 203.2, 110.49)
            .replace("110.49 0)", &format!("110.49 {angle})"));
        let reasons = blocked(&with_items(&odd), BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["symbol", "u-R30"]);
    }
    let field = "(property \"Intersheetrefs\" \"\" (at 200 100 0))";
    let label = format!("(global_label \"Z\" {field} (uuid \"u-label\"))");
    let reasons = blocked(&with_items(&label), BLOCK, 0.0, 50.8).await;
    assert_reason(&reasons, &["global_label", "u-label", "position"]);
}

#[tokio::test]
async fn a_field_written_before_the_anchor_is_not_the_anchor() {
    let label = "(global_label \"Z\" (property \"Intersheetrefs\" \"\" (at 20 20 0)) \
                 (at 200 100 0) (uuid \"u-label\"))";
    let (response, after) = moved(&with_items(label), LOOSE, 0.0, 2.54).await;
    assert_eq!(response["items_moved"]["global_label"], 1, "{response}");
    assert!(after.contains("(at 20 22.54 0)) (at 200 102.54 0)"));
}

/// KiCad loads a point past its limit at the limit, so nothing read from the
/// file says where such an item is.
#[tokio::test]
async fn an_item_out_of_kicads_range_blocks_the_move() {
    let source = with_items(&wire(200_000.0, 0.0, 200_000.0, 20.0));
    let reasons = blocked(&source, BLOCK, 0.0, 50.8).await;
    assert_reason(&reasons, &["wire", "range"]);
}

/// KiCad rounds the anchor and the size of a bus entry on their own.
#[tokio::test]
async fn a_bus_entry_ends_where_kicad_loads_it() {
    let source = with_items(&format!(
        "{} (bus_entry (at 200.00004 100) (size 2.54004 2.54) (uuid \"u-entry\"))",
        wire(202.54, 130.0, 202.54, 140.0)
    ));
    let reasons = blocked(&source, [199.0, 99.0, 204.0, 104.0], 0.0, 30.0).await;
    assert_reason(&reasons, &["touch", "bus_entry", "(202.54, 132.54)"]);
}

/// The same for a symbol's origin and its pin offsets (pin 2 of `Device:R` is
/// 3.81 below the origin).
#[tokio::test]
async fn a_pin_ends_where_kicad_loads_it() {
    let source = with_items(&format!(
        "{} {}",
        placed("Device:R", "R30", 200.00004, 100.00004),
        wire(200.0, 103.81, 230.0, 103.81)
    ));
    let reasons = blocked(&source, [199.0, 99.0, 201.0, 101.0], 0.0, 2.54).await;
    assert_reason(&reasons, &["detach", "R30", "(200, 103.81)"]);
}

#[tokio::test]
async fn a_symbol_that_leaves_its_pins_in_doubt_blocks_the_move() {
    for selector in ["(unit bad)", "(unit 1.5)", "(unit 1) (body_style bad)"] {
        let odd = placed("Device:R", "R30", 203.2, 110.49).replace("(unit 1)", selector);
        let reasons = blocked(&with_items(&odd), BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["u-R30", "unit"]);
    }
    // A pin line of unknown length, and an offset KiCad would clamp on load.
    for pin in ["(at 0 0 0) (length bad)", "(at 160000 0 0) (length 1)"] {
        let definition = format!(
            "(symbol \"X:ODD\" (symbol \"ODD_1_1\" (pin passive line {pin} \
             (name \"~\") (number \"1\"))))"
        );
        let source = with_symbol(&definition, &placed("X:ODD", "U30", -10_000.0, 110.49));
        let reasons = blocked(&source, BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["U30", "pin geometry"]);
    }
}

#[tokio::test]
async fn a_circle_that_just_fits_the_box_moves() {
    let source = with_items("(circle (center 0.1 0.1) (radius 0.2) (uuid \"u-circle\"))");
    let (response, _) = moved(&source, [-0.1, -0.1, 0.3, 0.3], 2.54, 2.54).await;
    assert_eq!(response["items_moved"]["circle"], 1, "{response}");
}

#[tokio::test]
async fn an_item_that_only_meets_the_edge_of_the_box_crosses_it() {
    for (item, area, kind) in [
        // The wire meets one corner of the box.
        (wire(0.1, 0.0, 0.5, 0.4), [0.4, 0.0, 0.5, 0.3], "wire"),
        (
            "(sheet (at 210 92) (size 4 4) (uuid \"u-sheet\"))".to_owned(),
            [200.0, 90.0, 210.0, 100.0],
            "sheet",
        ),
    ] {
        let reasons = blocked(&with_items(&item), area, 0.0, 2.54).await;
        assert_reason(&reasons, &[kind, "crosses the edge"]);
    }
    let source = with_items("(rectangle (start 210 92) (end 214 96) (uuid \"u-box\"))");
    let (response, _) = moved(&source, [200.0, 90.0, 210.0, 100.0], 0.0, 2.54).await;
    assert_eq!(response["drawings_left"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn an_incomplete_drawing_blocks_the_move() {
    for item in [
        "(rectangle (start 200 100) (uuid \"u-odd\"))",
        "(text_box \"a\" (at 200 100 0) (uuid \"u-odd\"))",
        "(polyline (pts) (uuid \"u-odd\"))",
        "(bezier (pts (xy 200 100)) (uuid \"u-odd\"))",
    ] {
        let reasons = blocked(&with_items(item), BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["u-odd", "position"]);
    }
}

/// A pin line can reach a rule area that neither its tip nor the body reaches.
#[tokio::test]
async fn a_pin_line_over_a_rule_area_blocks_the_move() {
    let pin_only = "(symbol \"X:PIN\" (symbol \"PIN_1_1\" (pin passive line (at 0 0 0) \
                    (length 25.4) (name \"~\") (number \"1\"))))";
    let source = with_symbol(
        pin_only,
        &format!(
            "{} {}",
            area(210.82, 105.41, 215.9, 115.57),
            placed("X:PIN", "U30", 195.58, 97.79)
        ),
    );
    let reasons = blocked(&source, [195.0, 97.0, 196.0, 98.0], 0.0, 12.7).await;
    assert_reason(&reasons, &["rule_area", "U30"]);
}

#[tokio::test]
async fn a_long_list_of_reasons_is_cut() {
    let wires: String = (0..40)
        .map(|n| {
            wire(
                195.0,
                91.0 + f64::from(n) * 0.5,
                230.0,
                91.0 + f64::from(n) * 0.5,
            )
        })
        .collect();
    let reasons = blocked(&with_items(&wires), LOOSE, 0.0, 2.54).await;
    assert_eq!(reasons.len(), 21, "{reasons:#?}");
    assert!(reasons[20].contains("more"), "{reasons:#?}");
}

// ─── A5, A6, A8, A9: arguments and outcomes ───────────────────────────────────

async fn refused_argument(args: Value) -> Value {
    let result = call(args).await;
    let response = body(&result);
    assert!(result.is_error, "{response}");
    assert_eq!(response["error"]["kind"], "invalid_argument", "{response}");
    response["error"]["field"].clone()
}

#[tokio::test]
async fn bad_arguments_are_named_and_write_nothing() {
    let (_directory, path) = saved(FIXTURE);
    for (dx, dy, named) in [
        (0.0, 0.0, "dx"),
        (0.00005, 0.0, "dx"),
        (0.0, 1.27001, "dy"),
        (151_800.0, 0.0, "dx"),
        (0.0, -151_950.0, "dy"),
        (1e300, 0.0, "dx"),
    ] {
        let args = request(&path, BLOCK, dx, dy);
        assert_eq!(refused_argument(args).await, named, "({dx}, {dy})");
    }
    for include in [json!("wires"), json!(1), json!("")] {
        let mut args = request(&path, BLOCK, 0.0, 50.8);
        args["include"] = include;
        assert_eq!(refused_argument(args).await, "include");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), FIXTURE);
}

#[tokio::test]
async fn symbols_only_stays_the_default() {
    for include in [None, Some(json!("symbols")), Some(Value::Null)] {
        let (_directory, path) = saved(FIXTURE);
        // R9 and its VCC, off the wire that stays.
        let mut args = request(&path, [176.0, 70.0, 179.0, 79.0], 0.0, -12.7);
        match include {
            Some(value) => args["include"] = value,
            None => drop(args.as_object_mut().unwrap().remove("include")),
        }
        let response = body(&call(args).await);
        assert_eq!(response["moved_count"], 2, "{response}");
        assert!(response.get("items_moved").is_none(), "{response}");
    }
}

#[tokio::test]
async fn the_advertised_include_values_are_the_accepted_ones() {
    let definition = sch_components::tools()
        .into_iter()
        .find(|definition| definition.name == "move_region")
        .unwrap();
    let include = &definition.input_schema["properties"]["include"];
    assert_eq!(include["enum"], json!(["symbols", "all"]));
    assert_eq!(include["default"], "symbols");
    for value in include["enum"].as_array().unwrap() {
        let (_directory, path) = saved(FIXTURE);
        let mut args = request(&path, [1.0, 1.0, 2.0, 2.0], 0.0, 2.54);
        args["include"] = value.clone();
        assert!(!call(args).await.is_error, "{value}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_reload_after_the_write_is_uncertain() {
    let (_directory, path) = saved(FIXTURE);
    fail_next_committed_read(CommittedRead::Reload, "injected post-write failure");
    // The injected fault belongs to this thread; the handler moves the work off it.
    let result = super::sch_block_move::move_block(&request(&path, BLOCK, 0.0, 50.8)).unwrap();
    let response = body(&result);
    assert!(result.is_error, "{response}");
    assert_eq!(
        response["error"]["kind"], "mutation_outcome_uncertain",
        "{response}"
    );
    assert_ne!(std::fs::read_to_string(&path).unwrap(), FIXTURE);
}

#[path = "sch_block_move_kicad_tests.rs"]
mod kicad;
