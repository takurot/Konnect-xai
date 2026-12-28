//! #37: `batch_add_hierarchical_labels` writes a sheet interface in one call,
//! all items or none. Acceptance ids (A1…) refer to
//! `docs/plans/issue-37-batch-hierarchical-labels.md`.

use super::sch_hier_labels::{
    add_hierarchical_labels, check_plan, HierLabelRequest, PlannedLabel, DIRECTIONS, SHAPES,
};
use super::sch_hier_labels_args::ITEM_KEYS;
use super::sch_label_rename_guard::{merges_from_additions, SheetNets};
use super::*;
use crate::mcp::protocol::ToolContent;
use konnect_sexp::geometry::round6;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOOL: &str = "batch_add_hierarchical_labels";

/// `Device:R` (pin 1 3.81 mm above the origin, pin 2 below) and `power:GND`.
const LIB_SYMBOLS: &str = "\t(lib_symbols\n\
     \t\t(symbol \"Device:R\"\n\t\t\t(symbol \"R_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) (name \"~\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"~\") (number \"2\"))\n\
     \t\t\t)\n\t\t)\n\
     \t\t(symbol \"power:GND\" (power) (pin_names (offset 0)) (in_bom no) (on_board yes)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"GND\" (at 0 0 0))\n\
     \t\t\t(symbol \"GND_0_1\" (pin power_in line (at 0 0 90) (length 0) hide (name \"GND\") (number \"1\")))\n\
     \t\t)\n\
     \t)\n";

/// A resistor with pin 1 at (`x`, `y` - 3.81) and pin 2 at (`x`, `y` + 3.81).
fn resistor_at(reference: &str, x: f64, y: f64) -> String {
    format!(
        "\t(symbol (lib_id \"Device:R\") (at {x} {y} 0) (unit 1) (uuid \"u-{reference}\")\n\
         \t\t(property \"Reference\" \"{reference}\" (at {x} {y} 0))\n\
         \t\t(property \"Value\" \"V\" (at {x} {y} 0))\n\
         \t\t(instances (project \"s\" (path \"/root\" (reference \"{reference}\") (unit 1))))\n\
         \t)\n"
    )
}

/// Pin 1 at (`x`, 97.79), pin 2 at (`x`, 105.41).
fn resistor(reference: &str, x: f64) -> String {
    resistor_at(reference, x, 101.6)
}

fn power(reference: &str, value: &str, x: f64, y: f64) -> String {
    format!(
        "\t(symbol (lib_id \"power:GND\") (at {x} {y} 0) (unit 1) (uuid \"u-{reference}\")\n\
         \t\t(property \"Reference\" \"{reference}\" (at {x} {y} 0))\n\
         \t\t(property \"Value\" \"{value}\" (at {x} {y} 0))\n\
         \t\t(instances (project \"s\" (path \"/root\" (reference \"{reference}\") (unit 1))))\n\
         \t)\n"
    )
}

fn wire(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> String {
    format!("\t(wire (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"{uuid}\"))\n")
}

fn label(net: &str, x: f64, y: f64, uuid: &str) -> String {
    format!(
        "\t(label \"{net}\" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid \"{uuid}\"))\n"
    )
}

fn hierarchical(net: &str, shape: &str, x: f64, y: f64, uuid: &str) -> String {
    format!(
        "\t(hierarchical_label \"{net}\" (shape {shape}) (at {x} {y} 0) (effects (font (size 1.27 1.27)) (justify left)) (uuid \"{uuid}\"))\n"
    )
}

fn sheet(items: &[String]) -> String {
    format!(
        "(kicad_sch\n\t(version 20250610)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n\t(paper \"A4\")\n\
         {LIB_SYMBOLS}{}\
         \t(sheet_instances (path \"/\" (page \"1\")))\n)\n",
        items.concat()
    )
}

/// R1 pin 1 wired up to a local label `SIG` at (101.6, 88.9); R2 at x 127 and
/// R3 at x 152.4 unwired.
fn base_items() -> Vec<String> {
    vec![
        resistor("R1", 101.6),
        resistor("R2", 127.0),
        resistor("R3", 152.4),
        wire(101.6, 97.79, 101.6, 88.9, "w-R1"),
        label("SIG", 101.6, 88.9, "l-sig"),
    ]
}

fn fixture_named(source: &str, file: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file);
    std::fs::write(&path, source).unwrap();
    (dir, path)
}

fn fixture(source: &str) -> (tempfile::TempDir, PathBuf) {
    fixture_named(source, "s.kicad_sch")
}

fn kicad_fixture(name: &str) -> (tempfile::TempDir, PathBuf) {
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap();
    fixture_named(&source, name)
}

fn definition() -> ToolDef {
    sch_batch::tools()
        .into_iter()
        .find(|definition| definition.name == TOOL)
        .unwrap_or_else(|| panic!("{TOOL} is registered in sch_batch"))
}

async fn call(path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    (definition().handler)(&args, context).await.unwrap()
}

fn body(result: &CallToolResult) -> Value {
    match result.content.first() {
        Some(ToolContent::Text { text }) => {
            serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
        }
        other => panic!("expected text, got {other:?}"),
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

async fn added(path: &Path, args: Value) -> Value {
    let result = call(path, args.clone()).await;
    assert!(!result.is_error, "{args}: {}", body(&result));
    body(&result)
}

/// Refused with top-level `kind`, the file untouched, nothing applied, and
/// exactly `failed` listed in `outcome.failures` with their kinds.
async fn refused(path: &Path, args: Value, kind: &str, failed: &[(usize, &str)]) -> Value {
    let before = read(path);
    let result = call(path, args.clone()).await;
    let response = body(&result);
    assert!(result.is_error, "accepted {args}: {response}");
    assert_eq!(response["error"]["kind"], kind, "{args}: {response}");
    assert_eq!(read(path), before, "a refusal must not write: {args}");
    let outcome = &response["outcome"];
    assert_eq!(outcome["status"], "failed", "{response}");
    assert_eq!(outcome["written"], false, "{response}");
    assert_eq!(outcome["applied"], json!([]), "{response}");
    let listed: Vec<(usize, String)> = outcome["failures"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["index"].as_u64().unwrap() as usize,
                f["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let expected: Vec<(usize, String)> = failed
        .iter()
        .map(|(index, kind)| (*index, (*kind).to_owned()))
        .collect();
    assert_eq!(listed, expected, "{args}: {response}");
    response
}

/// Every hierarchical label in the file as (text, shape, x, y, rotation,
/// justify, uuid), through the parser rather than the tool.
fn hier_labels(source: &str) -> Vec<(String, String, f64, f64, f64, String, String)> {
    let tree = konnect_sexp::parse_sexp(source).unwrap();
    tree.find_all("hierarchical_label")
        .into_iter()
        .map(|node| {
            let at = node.find("at").unwrap();
            let num = |i: usize| at.get(i).and_then(|n| n.as_str()).unwrap().parse().unwrap();
            let justify = node
                .find("effects")
                .and_then(|e| e.find("justify"))
                .and_then(|j| j.get(1))
                .and_then(|n| n.as_str())
                .unwrap_or_default()
                .to_owned();
            (
                node.get(1).and_then(|n| n.as_str()).unwrap().to_owned(),
                node.find("shape")
                    .and_then(|s| s.get(1))
                    .and_then(|n| n.as_str())
                    .unwrap()
                    .to_owned(),
                num(1),
                num(2),
                num(3),
                justify,
                node.find_str("uuid").unwrap().to_owned(),
            )
        })
        .collect()
}

fn warnings(response: &Value) -> String {
    response["warnings"].to_string()
}

// ─── Registration ──────────────────────────────────────────────────────────

#[test]
fn the_tool_is_served_in_sch_batch() {
    let names: Vec<&str> = crate::router::registry::tools_for("sch_batch")
        .unwrap()
        .iter()
        .map(|definition| definition.name)
        .collect();
    assert!(names.contains(&TOOL), "{names:?}");
}

// ─── A1: 26 point labels, one write, every other byte kept ─────────────────

#[tokio::test]
async fn twenty_six_point_labels_land_in_one_write_and_keep_every_other_byte() {
    let (_dir, path) = kicad_fixture("single_pin_nets_child.kicad_sch");
    let original = read(&path);
    let items: Vec<Value> = (0..26)
        .map(|i| {
            json!({
                "name": format!("SIG{i}"),
                "shape": SHAPES[i % SHAPES.len()],
                "x": 203.2,
                "y": 25.4 + 5.08 * i as f64,
            })
        })
        .collect();
    let response = added(&path, json!({ "labels": items })).await;
    assert_eq!(response["added_count"], 26, "{response}");
    assert_eq!(response["already_present_count"], 0, "{response}");
    assert_eq!(response["outcome"]["status"], "complete", "{response}");
    assert_eq!(response["outcome"]["written"], true, "{response}");
    assert_eq!(
        response["outcome"]["applied"],
        json!((0..26).collect::<Vec<_>>())
    );

    let written = read(&path);
    let common = original
        .bytes()
        .zip(written.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let prefix = original[..common].rfind('\n').map_or(0, |at| at + 1);
    let suffix = original.len() - prefix;
    assert!(
        written.ends_with(&original[prefix..]),
        "the original bytes survive around one inserted run of whole lines"
    );
    let inserted = &written[prefix..written.len() - suffix];
    let wrapped = konnect_sexp::parse_sexp(&format!("(inserted\n{inserted})")).unwrap();
    let konnect_sexp::SexpNode::List(children) = &wrapped else {
        panic!("not a list")
    };
    assert_eq!(children.len(), 27, "only the 26 new blocks are inserted");
    assert!(
        inserted.starts_with("\t(hierarchical_label \"SIG0\"\n\t\t(shape input)\n"),
        "KiCad's layout, the name on the opening line: {inserted}"
    );
    assert!(children[1..]
        .iter()
        .all(|child| child.get(0).and_then(|n| n.as_str()) == Some("hierarchical_label")));

    let labels = hier_labels(&written);
    assert_eq!(labels.len(), 27, "the existing SHEET_NET label is kept");
    for (i, entry) in response["labels"].as_array().unwrap().iter().enumerate() {
        assert_eq!(entry["index"], i);
        assert_eq!(entry["status"], "added");
        assert_eq!(entry["anchor"], Value::Null);
        let uuid = entry["uuid"].as_str().unwrap();
        let (text, shape, x, y, rotation, justify, _) = labels
            .iter()
            .find(|label| label.6 == uuid)
            .unwrap_or_else(|| panic!("uuid {uuid} is in the file"))
            .clone();
        assert_eq!(text, format!("SIG{i}"));
        assert_eq!(shape, SHAPES[i % SHAPES.len()]);
        assert_eq!(
            (x, y, rotation),
            (203.2, round6(25.4 + 5.08 * i as f64), 0.0)
        );
        assert_eq!(justify, "left");
        assert_eq!(entry["x"], x);
        assert_eq!(entry["y"], y);
        assert_eq!(entry["shape"], shape);
    }
    assert!(warnings(&response).contains("dangling"), "{response}");
    assert!(
        response["next_step"]
            .as_str()
            .unwrap()
            .contains("import_sheet_pins"),
        "{response}"
    );
}

// ─── A2: pin anchors take batch_connect_to_net's placement ─────────────────

#[tokio::test]
async fn pin_anchors_land_on_the_pin_with_the_label_pointing_away_from_the_body() {
    let (_dir, path) = kicad_fixture("batch_connect_kicad10.kicad_sch");
    let response = added(
        &path,
        json!({ "labels": [
            { "name": "RIGHT_PIN", "reference": "U1", "pin_number": "5" },
            { "name": "MIRRORED", "shape": "output", "reference": "U2", "pin_number": "5" },
            { "name": "LEFT_PIN", "shape": "bidirectional", "reference": "R1", "pin_number": "1" },
            { "name": "FORCED", "reference": "U1", "pin_number": "8", "direction": "left" },
        ]}),
    )
    .await;
    // The oracle is batch_connect_kicad10.README.md's table, written by main.
    let expected = [
        ("RIGHT_PIN", "input", 116.84, 93.98, 0.0, "left"),
        ("MIRRORED", "output", 162.56, 93.98, 180.0, "right"),
        ("LEFT_PIN", "bidirectional", 59.69, 63.5, 180.0, "right"),
        ("FORCED", "input", 101.6, 86.36, 180.0, "right"),
    ];
    let labels = hier_labels(&read(&path));
    for (entry, (name, shape, x, y, rotation, justify)) in
        response["labels"].as_array().unwrap().iter().zip(expected)
    {
        let found = labels
            .iter()
            .find(|label| label.6 == entry["uuid"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            (
                found.0.as_str(),
                found.1.as_str(),
                found.2,
                found.3,
                found.4
            ),
            (name, shape, x, y, rotation),
            "{entry}"
        );
        assert_eq!(found.5, justify, "{name}");
        assert_eq!(entry["rotation"], rotation, "{entry}");
        assert!(entry["anchor"]["reference"].is_string(), "{entry}");
    }
    assert_eq!(response["labels"][3]["anchor"]["direction"], "left");
}

// ─── A3: the same call twice ────────────────────────────────────────────────

#[tokio::test]
async fn the_same_call_twice_writes_nothing_the_second_time() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let args = json!({ "labels": [
        { "name": "A", "reference": "R2", "pin_number": "1" },
        { "name": "B", "shape": "output", "x": 50.8, "y": 50.8, "rotation": 90 },
    ]});
    let first = added(&path, args.clone()).await;
    let after_first = read(&path);
    let second = added(&path, args).await;
    assert_eq!(read(&path), after_first, "the second call writes nothing");
    assert_eq!(second["outcome"]["written"], false, "{second}");
    assert_eq!(second["outcome"]["status"], "complete", "{second}");
    assert_eq!(second["added_count"], 0);
    assert_eq!(second["already_present_count"], 2);
    for (a, b) in first["labels"]
        .as_array()
        .unwrap()
        .iter()
        .zip(second["labels"].as_array().unwrap())
    {
        assert_eq!(b["status"], "already_present", "{b}");
        assert_eq!(a["uuid"], b["uuid"], "the existing label is reported");
    }
}

// ─── A4: refusals ───────────────────────────────────────────────────────────

#[tokio::test]
async fn every_malformed_item_is_listed_and_nothing_is_written() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = refused(
        &path,
        json!({ "labels": [
            { "name": "BOTH", "x": 1.27, "y": 1.27, "reference": "R2", "pin_number": "1" },
            { "name": "NEITHER" },
            { "name": "HALF", "x": 1.27 },
            { "name": "KEY", "x": 1.27, "y": 1.27, "colour": "red" },
            { "name": "SHAPE", "x": 1.27, "y": 1.27, "shape": "round" },
            { "name": "   ", "x": 1.27, "y": 1.27 },
            { "name": "A\nB", "x": 1.27, "y": 1.27 },
            { "name": "D[0..7]", "x": 1.27, "y": 1.27 },
            { "name": " LEAD", "x": 1.27, "y": 1.27 },
            { "name": "TRAIL ", "x": 1.27, "y": 1.27 },
            { "name": "ROT", "reference": "R2", "pin_number": "1", "rotation": 90 },
            { "name": "DIR", "reference": "R2", "pin_number": "1", "direction": "sideways" },
            { "name": "OK", "x": 2.54, "y": 2.54 },
            "not an object",
        ]}),
        "invalid_argument",
        &[
            (0, "invalid_item"),
            (1, "invalid_item"),
            (2, "invalid_item"),
            (3, "invalid_item"),
            (4, "invalid_item"),
            (5, "invalid_item"),
            (6, "invalid_item"),
            (7, "invalid_item"),
            (8, "invalid_item"),
            (9, "invalid_item"),
            (10, "invalid_item"),
            (11, "invalid_item"),
            (13, "invalid_item"),
        ],
    )
    .await;
    assert!(
        response["error"]["field"]
            .as_str()
            .unwrap()
            .starts_with("labels[0]"),
        "{response}"
    );
    let failures = response["outcome"]["failures"].to_string();
    assert!(
        failures.contains("colour"),
        "the unknown key is named: {failures}"
    );
}

#[tokio::test]
async fn call_level_arguments_are_checked_by_the_handler() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    for (args, field) in [
        (json!({ "labels": [] }), "labels"),
        (json!({ "labels": "x" }), "labels"),
        (json!({}), "labels"),
        (
            json!({ "labels": [{ "name": "A", "x": 1.27, "y": 1.27 }], "allow_join": "yes" }),
            "allow_join",
        ),
    ] {
        let before = read(&path);
        let result = call(&path, args.clone()).await;
        let response = body(&result);
        assert!(result.is_error, "{args}");
        assert_eq!(response["error"]["kind"], "invalid_argument", "{response}");
        assert_eq!(response["error"]["field"], field, "{response}");
        assert_eq!(read(&path), before);
    }
    let (_dir, board) = fixture_named(&sheet(&base_items()), "b.kicad_pcb");
    let result = call(
        &board,
        json!({ "labels": [{ "name": "A", "x": 1.27, "y": 1.27 }] }),
    )
    .await;
    assert_eq!(
        body(&result)["error"]["field"],
        "schematic",
        "{}",
        body(&result)
    );
}

#[tokio::test]
async fn a_missing_reference_or_pin_refuses_the_batch() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "B", "reference": "R99", "pin_number": "1" },
            { "name": "C", "reference": "R3", "pin_number": "9" },
        ]}),
        "plan_blocked",
        &[(1, "not_found"), (2, "not_found")],
    )
    .await;
}

#[tokio::test]
async fn duplicate_names_in_one_batch_are_refused_through_slash_spellings() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = refused(
        &path,
        json!({ "labels": [
            { "name": "A/B", "x": 50.8, "y": 50.8 },
            { "name": "OTHER", "x": 50.8, "y": 55.88 },
            { "name": "A{slash}B", "x": 50.8, "y": 60.96 },
        ]}),
        "plan_blocked",
        &[(0, "plan_blocked"), (2, "plan_blocked")],
    )
    .await;
    assert_eq!(response["error"]["operation"], TOOL, "{response}");
}

#[tokio::test]
async fn an_existing_hierarchical_label_of_the_name_blocks_the_item() {
    let mut items = base_items();
    items.push(hierarchical("IFACE", "input", 50.8, 50.8, "h-1"));
    let (_dir, path) = fixture(&sheet(&items));
    let response = refused(
        &path,
        json!({ "labels": [{ "name": "IFACE", "x": 63.5, "y": 50.8 }] }),
        "plan_blocked",
        &[(0, "plan_blocked")],
    )
    .await;
    assert!(response.to_string().contains("h-1"), "{response}");
    refused(
        &path,
        json!({ "labels": [{ "name": "IFACE", "shape": "output", "x": 50.8, "y": 50.8 }] }),
        "plan_blocked",
        &[(0, "plan_blocked")],
    )
    .await;
    let response = added(
        &path,
        json!({ "labels": [{ "name": "IFACE", "x": 50.8, "y": 50.8 }] }),
    )
    .await;
    assert_eq!(response["labels"][0]["status"], "already_present");
    assert_eq!(response["labels"][0]["uuid"], "h-1");
}

#[tokio::test]
async fn two_items_on_one_point_are_refused_including_stacked_pins() {
    // R5 pin 2 and R6 pin 1 share (177.8, 105.41).
    let mut items = base_items();
    items.push(resistor_at("R5", 177.8, 101.6));
    items.push(resistor_at("R6", 177.8, 109.22));
    let (_dir, path) = fixture(&sheet(&items));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "x": 50.8, "y": 50.8 },
            { "name": "B", "x": 50.8, "y": 50.8 },
        ]}),
        "plan_blocked",
        &[(0, "plan_blocked"), (1, "plan_blocked")],
    )
    .await;
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R5", "pin_number": "2" },
            { "name": "B", "reference": "R6", "pin_number": "1" },
        ]}),
        "plan_blocked",
        &[(0, "plan_blocked"), (1, "plan_blocked")],
    )
    .await;
    let response = added(
        &path,
        json!({ "labels": [{ "name": "A", "reference": "R5", "pin_number": "2" }] }),
    )
    .await;
    assert_eq!(response["labels"][0]["x"], 177.8);
    assert_eq!(response["labels"][0]["y"], 105.41);
    assert_eq!(
        hier_labels(&read(&path)).len(),
        1,
        "one label serves both pins"
    );
}

// ─── A5: joins ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_name_already_used_by_a_local_label_on_another_net_is_a_join() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let args = json!({ "labels": [{ "name": "SIG", "reference": "R2", "pin_number": "1" }] });
    let response = refused(
        &path,
        args.clone(),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    assert!(
        response["error"]["nets"].to_string().contains("SIG"),
        "{response}"
    );
    let message = response["outcome"]["failures"][0]["message"].to_string();
    assert!(
        message.contains("R1 pin 1") && message.contains("R2 pin 1"),
        "{message}"
    );

    let mut allowed = args;
    allowed["allow_join"] = json!(true);
    let response = added(&path, allowed).await;
    assert_eq!(response["added_count"], 1);
    assert_eq!(response["joins"].as_array().unwrap().len(), 1, "{response}");
}

#[tokio::test]
async fn a_pin_whose_net_already_carries_another_name_is_a_join() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = refused(
        &path,
        json!({ "labels": [{ "name": "DATA", "reference": "R1", "pin_number": "1" }] }),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    let nets = response["error"]["nets"].to_string();
    assert!(nets.contains("SIG") && nets.contains("DATA"), "{nets}");
    let response = added(
        &path,
        json!({ "labels": [{ "name": "DATA", "reference": "R1", "pin_number": "1" }], "allow_join": true }),
    )
    .await;
    assert!(
        !response["joins"].as_array().unwrap().is_empty(),
        "{response}"
    );
}

#[tokio::test]
async fn the_same_name_already_on_the_anchor_net_is_not_a_join() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = added(
        &path,
        json!({ "labels": [{ "name": "SIG", "reference": "R1", "pin_number": "1" }] }),
    )
    .await;
    assert_eq!(response["joins"], json!([]), "{response}");
    assert_eq!(response["added_count"], 1);
}

#[tokio::test]
async fn a_point_on_a_wire_joins_that_wire_net() {
    // Mid-span of R1's wire, which carries SIG.
    let (_dir, path) = fixture(&sheet(&base_items()));
    refused(
        &path,
        json!({ "labels": [{ "name": "DATA", "x": 101.6, "y": 93.98 }] }),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    added(
        &path,
        json!({ "labels": [{ "name": "DATA", "x": 101.6, "y": 93.98 }], "allow_join": true }),
    )
    .await;

    // An unnamed wire: the label names it, so the wire's pin is now on it.
    let mut items = base_items();
    items.push(wire(127.0, 97.79, 127.0, 88.9, "w-R2"));
    let (_dir, path) = fixture(&sheet(&items));
    let response = added(
        &path,
        json!({ "labels": [{ "name": "NEW", "x": 127.0, "y": 93.98 }] }),
    )
    .await;
    assert!(!warnings(&response).contains("dangling"), "{response}");
    refused(
        &path,
        json!({ "labels": [{ "name": "OTHER", "reference": "R2", "pin_number": "1" }] }),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
}

#[tokio::test]
async fn two_new_names_on_one_unnamed_net_are_a_join() {
    // R2 pin 1 and R3 pin 1 on one wire, and a wire end above R2.
    let mut items = base_items();
    items.push(wire(127.0, 97.79, 152.4, 97.79, "w-R2-R3"));
    items.push(wire(127.0, 97.79, 127.0, 88.9, "w-R2-up"));
    let (_dir, path) = fixture(&sheet(&items));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "B", "reference": "R3", "pin_number": "1" },
        ]}),
        "would_join_nets",
        &[(0, "would_join_nets"), (1, "would_join_nets")],
    )
    .await;
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "x": 127.0, "y": 88.9 },
            { "name": "B", "reference": "R3", "pin_number": "1" },
        ]}),
        "would_join_nets",
        &[(0, "would_join_nets"), (1, "would_join_nets")],
    )
    .await;
}

#[tokio::test]
async fn a_power_symbol_name_on_another_net_is_a_join_and_a_warning_when_allowed() {
    let mut items = base_items();
    items.push(power("#PWR01", "GND", 76.2, 120.0));
    let (_dir, path) = fixture(&sheet(&items));
    let args = json!({ "labels": [{ "name": "GND", "reference": "R2", "pin_number": "2" }] });
    refused(
        &path,
        args.clone(),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    let mut allowed = args;
    allowed["allow_join"] = json!(true);
    let response = added(&path, allowed).await;
    assert!(warnings(&response).contains("power symbol"), "{response}");
}

// ─── A6: a mixed batch writes nothing ───────────────────────────────────────

#[tokio::test]
async fn a_valid_item_next_to_a_refused_one_is_not_written() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "DATA", "reference": "R1", "pin_number": "1" },
        ]}),
        "would_join_nets",
        &[(1, "would_join_nets")],
    )
    .await;
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "B", "reference": "R99", "pin_number": "1" },
        ]}),
        "plan_blocked",
        &[(1, "not_found")],
    )
    .await;
}

// ─── A7: names are escaped and read back exactly ───────────────────────────

#[tokio::test]
async fn quotes_backslashes_non_ascii_and_slashes_round_trip_through_the_parser() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let names = ["a\"b\\c", "Ü€ß", "A/B", "C{slash}D"];
    let items: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(i, name)| json!({ "name": name, "x": 25.4, "y": 25.4 + 5.08 * i as f64 }))
        .collect();
    let response = added(&path, json!({ "labels": items })).await;
    let written = read(&path);
    assert!(written.contains("\"a\\\"b\\\\c\""), "escaped in the file");
    let texts: Vec<String> = hier_labels(&written).into_iter().map(|l| l.0).collect();
    assert_eq!(texts, names, "parse_sexp reads back the exact names");
    for (entry, name) in response["labels"].as_array().unwrap().iter().zip(names) {
        assert_eq!(entry["name"], name);
    }
}

// ─── A8: the write is revision-checked ─────────────────────────────────────

#[test]
fn a_concurrent_edit_between_read_and_write_is_a_conflict() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let stale = read(&path);
    let external = stale.replace("(paper \"A4\")", "(paper \"A3\")");
    std::fs::write(&path, &external).unwrap();
    let request = HierLabelRequest::parse(&json!({ "labels": [
        { "name": "A", "reference": "R2", "pin_number": "1" }
    ]}))
    .unwrap_or_else(|_| panic!("valid request"));
    let error =
        add_hierarchical_labels(&path, &stale, &request).expect_err("stale bytes must not win");
    assert!(
        matches!(
            error.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error:?}"
    );
    assert_eq!(read(&path), external, "the external edit survives");
}

// ─── A9: a failed readback is uncertain ────────────────────────────────────

#[tokio::test]
async fn failed_readback_after_the_write_is_uncertain() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    crate::tools::fail_next_committed_read(crate::tools::CommittedRead::Reload, "disk gone");
    let result = call(
        &path,
        json!({ "labels": [{ "name": "A", "reference": "R2", "pin_number": "1" }] }),
    )
    .await;
    let response = body(&result);
    assert!(result.is_error, "{response}");
    assert_eq!(
        response["error"]["kind"], "mutation_outcome_uncertain",
        "{response}"
    );
    assert_eq!(response["outcome"]["status"], "uncertain", "{response}");
    assert_eq!(response["outcome"]["written"], Value::Null, "{response}");
    assert_eq!(hier_labels(&read(&path)).len(), 1, "the label was written");
}

// ─── A10: the schema and the parser agree ──────────────────────────────────

#[test]
fn the_schema_advertises_exactly_what_the_parser_accepts() {
    let schema = definition().input_schema;
    let item = &schema["properties"]["labels"]["items"];
    assert_eq!(item["properties"]["shape"]["enum"], json!(SHAPES));
    assert_eq!(item["properties"]["direction"]["enum"], json!(DIRECTIONS));
    let mut advertised: Vec<&str> = item["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    advertised.sort();
    let mut accepted = ITEM_KEYS.to_vec();
    accepted.sort();
    assert_eq!(advertised, accepted);
    assert_eq!(item["additionalProperties"], false);
    assert_eq!(
        SHAPES,
        ["input", "output", "bidirectional", "tri_state", "passive"]
    );
    for shape in SHAPES {
        assert!(HierLabelRequest::parse(
            &json!({ "labels": [{ "name": "A", "x": 1.27, "y": 1.27, "shape": shape }] })
        )
        .is_ok());
    }
    for direction in DIRECTIONS {
        assert!(HierLabelRequest::parse(&json!({ "labels": [
            { "name": "A", "reference": "R1", "pin_number": "1", "direction": direction }
        ]}))
        .is_ok());
    }
    let description = definition().description.to_lowercase();
    for claim in ["all-or-nothing", "import_sheet_pins", "allow_join"] {
        assert!(description.contains(claim), "{claim}: {description}");
    }
}

// ─── Warnings ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_project_root_sheet_and_a_case_variant_are_warned() {
    let mut items = base_items();
    items.push(label("data", 25.4, 25.4, "l-data"));
    let (dir, path) = fixture_named(&sheet(&items), "proj.kicad_sch");
    std::fs::write(dir.path().join("proj.kicad_pro"), "{}").unwrap();
    let response = added(
        &path,
        json!({ "labels": [{ "name": "DATA", "reference": "R2", "pin_number": "1" }] }),
    )
    .await;
    let text = warnings(&response);
    assert!(text.contains("root sheet"), "{text}");
    assert!(text.contains("only in case"), "{text}");
    assert!(
        !text.contains("dangling"),
        "a pin anchor is not dangling: {text}"
    );
}

// ─── The plan check (step 7) ───────────────────────────────────────────────

fn planned(uuid: &str, rotation: f64) -> PlannedLabel {
    PlannedLabel {
        index: 0,
        name: "A".to_owned(),
        shape: "input",
        x: 50.8,
        y: 50.8,
        rotation,
        uuid: uuid.to_owned(),
        existing: false,
        pin: None,
    }
}

#[test]
fn the_plan_check_refuses_a_candidate_that_differs_from_the_plan() {
    let before = sheet(&base_items());
    let block = hierarchical("A", "input", 50.8, 50.8, "n-1");
    let candidate = sheet(&[base_items(), vec![block.clone()]].concat());
    check_plan(&before, &candidate, &[planned("n-1", 0.0)]).expect("the plan matches");

    let changed = candidate.replace("(paper \"A4\")", "(paper \"A3\")");
    assert!(check_plan(&before, &changed, &[planned("n-1", 0.0)]).is_err());
    assert!(check_plan(&before, &candidate, &[planned("n-1", 90.0)]).is_err());
    assert!(check_plan(&before, &candidate, &[planned("n-2", 0.0)]).is_err());
}

// ─── The additions-only merge variant ──────────────────────────────────────

fn merges(before: &[String], added: &[String]) -> Vec<String> {
    let before_source = sheet(before);
    let after_source = sheet(&[before.to_vec(), added.to_vec()].concat());
    let before = SheetNets::of(&before_source).unwrap();
    let after = SheetNets::of(&after_source).unwrap();
    merges_from_additions(&before, &after)
        .unwrap()
        .iter()
        .map(|merge| format!("{:?} {}", merge.added, merge.change.to_json()))
        .collect()
}

#[test]
fn the_additions_only_variant_reports_merges_and_nothing_else() {
    let base = base_items();
    let through_name = merges(&base, &[hierarchical("SIG", "input", 127.0, 97.79, "n-1")]);
    assert_eq!(through_name.len(), 1, "{through_name:?}");
    assert!(through_name[0].contains("n-1"), "{through_name:?}");

    let through_wire = merges(
        &base,
        &[
            wire(127.0, 97.79, 152.4, 97.79, "w-new"),
            hierarchical("X", "input", 200.0, 50.0, "n-1"),
        ],
    );
    assert_eq!(through_wire.len(), 1, "{through_wire:?}");

    assert!(merges(&base, &[hierarchical("FREE", "input", 200.0, 50.0, "n-1")]).is_empty());
    // A second name on one net merges no groups; the alias rule catches it.
    assert!(merges(&base, &[hierarchical("DATA", "input", 101.6, 97.79, "n-1")]).is_empty());

    let before = SheetNets::of(&sheet(&base)).unwrap();
    let fewer = SheetNets::of(&sheet(&base[..2])).unwrap();
    assert!(merges_from_additions(&before, &fewer).is_err());
}

// ─── A11: KiCad's netlister is the oracle ──────────────────────────────────

#[path = "sch_hier_labels_kicad_tests.rs"]
mod kicad_oracle;
