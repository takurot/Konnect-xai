//! #37: `rename_schematic_net_label` renames a placed local label in place and
//! refuses a rename that would join or split nets. Acceptance ids (R1…) refer
//! to `docs/plans/issue-37-rename-net-label.md`.

use super::sch_label_rename::{
    bus_member as is_bus_member, bus_name as is_bus_name, net_changes, rename_label, RenameRequest,
    RENAME_SCOPES,
};
use super::*;
use crate::mcp::protocol::ToolContent;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `Device:R` (pins 3.81 mm above and below the origin) and a `GND` power
/// symbol whose pin sits on its origin.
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

/// A resistor whose pin 1 is at (`x`, 97.79) and pin 2 at (`x`, 105.41).
fn resistor(reference: &str, x: f64) -> String {
    format!(
        "\t(symbol (lib_id \"Device:R\") (at {x} 101.6 0) (unit 1) (uuid \"u-{reference}\")\n\
         \t\t(property \"Reference\" \"{reference}\" (at {x} 100 0))\n\
         \t\t(property \"Value\" \"V\" (at {x} 101.6 0))\n\
         \t\t(instances (project \"s\" (path \"/root\" (reference \"{reference}\") (unit 1))))\n\
         \t)\n"
    )
}

/// A `power:GND` placement whose Value, the net KiCad names, is `value`.
fn power(reference: &str, value: &str, x: f64, y: f64) -> String {
    format!(
        "\t(symbol (lib_id \"power:GND\") (at {x} {y} 0) (unit 1) (uuid \"u-{reference}\")\n\
         \t\t(property \"Reference\" \"{reference}\" (at {x} {y} 0))\n\
         \t\t(property \"Value\" \"{value}\" (at {x} {y} 0))\n\
         \t\t(instances (project \"s\" (path \"/root\" (reference \"{reference}\") (unit 1))))\n\
         \t)\n"
    )
}

fn sheet(items: &[String]) -> String {
    let items: String = items.concat();
    format!(
        "(kicad_sch\n\t(version 20250610)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n\t(paper \"A4\")\n\
         {LIB_SYMBOLS}{items}\
         \t(sheet_instances (path \"/\" (page \"1\")))\n)\n"
    )
}

fn wire(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> String {
    format!("\t(wire (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"{uuid}\"))\n")
}

/// A local label with KiCad's usual effects block.
fn label(net: &str, x: f64, y: f64, uuid: &str) -> String {
    format!(
        "\t(label \"{net}\"\n\t\t(at {x} {y} 0)\n\t\t(effects (font (size 1.27 1.27)) (justify left bottom))\n\
         \t\t(uuid \"{uuid}\")\n\t)\n"
    )
}

fn global(net: &str, x: f64, y: f64, uuid: &str) -> String {
    format!("\t(global_label \"{net}\" (shape input) (at {x} {y} 0) (uuid \"{uuid}\"))\n")
}

fn hierarchical(net: &str, x: f64, y: f64, uuid: &str) -> String {
    format!("\t(hierarchical_label \"{net}\" (shape input) (at {x} {y} 0) (uuid \"{uuid}\"))\n")
}

/// `R1` pin 1 wired up to (x, 88.9), where the label sits.
fn labelled_resistor(reference: &str, x: f64, net: &str, label_uuid: &str) -> Vec<String> {
    vec![
        resistor(reference, x),
        wire(x, 97.79, x, 88.9, &format!("w-{reference}")),
        label(net, x, 88.9, label_uuid),
    ]
}

fn fixture(source: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.kicad_sch");
    std::fs::write(&path, source).unwrap();
    (dir, path)
}

fn definition(tool: &str) -> ToolDef {
    sch_batch::tools()
        .into_iter()
        .find(|definition| definition.name == tool)
        .unwrap_or_else(|| panic!("{tool} is registered in sch_batch"))
}

async fn rename(path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    (definition("rename_schematic_net_label").handler)(&args, context)
        .await
        .unwrap()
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

async fn renamed(path: &Path, args: Value) -> Value {
    let result = rename(path, args.clone()).await;
    assert!(!result.is_error, "{args}: {result:?}");
    body(&result)
}

/// Refused as `kind` (naming `field` when given) with the file untouched.
async fn assert_refused(path: &Path, args: Value, kind: &str, field: Option<&str>) -> Value {
    let before = read(path);
    let result = rename(path, args.clone()).await;
    assert!(result.is_error, "accepted {args}: {result:?}");
    let error = body(&result)["error"].clone();
    assert_eq!(error["kind"], kind, "{args}: {error}");
    if let Some(field) = field {
        assert_eq!(error["field"], field, "{args}: {error}");
    }
    assert_eq!(read(path), before, "{args} changed the file");
    error
}

/// `SIG` on R1's wire and on R2's wire: one net, joined only by the name.
fn split_sheet() -> String {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.extend(labelled_resistor("R2", 127.0, "SIG", "l-2"));
    sheet(&items)
}

// ─── R1, R2: rename one label in place; the repeat is a no-op ───────────────

#[tokio::test]
async fn rename_rewrites_only_the_text_and_repeats_as_a_no_op() {
    let original = sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1"));
    let (_dir, path) = fixture(&original);

    let response = renamed(&path, json!({ "uuid": "l-1", "new_name": "DATA" })).await;
    assert_eq!(response["old_name"], "SIG", "{response}");
    assert_eq!(response["new_name"], "DATA", "{response}");
    assert_eq!(response["scope"], "label", "{response}");
    assert_eq!(response["already_named"], false, "{response}");
    assert_eq!(response["renamed_count"], 1, "{response}");
    assert_eq!(response["renamed"][0]["uuid"], "l-1", "{response}");
    assert_eq!(response["renamed"][0]["type"], "label", "{response}");
    assert_eq!(response["renamed"][0]["x"], 101.6, "{response}");
    assert_eq!(response["renamed"][0]["y"], 88.9, "{response}");
    assert_eq!(response["net_name_after"], "DATA", "{response}");
    assert_eq!(response["connectivity_changes"], json!([]), "{response}");
    assert_eq!(response["warnings"], json!([]), "{response}");
    // Byte-for-byte: only the quoted text changed.
    assert_eq!(
        read(&path),
        original.replace("(label \"SIG\"", "(label \"DATA\"")
    );

    let written = read(&path);
    for again in [
        json!({ "uuid": "l-1", "new_name": "DATA" }),
        json!({ "net": "SIG", "x": 101.6, "y": 88.9, "new_name": "DATA" }),
    ] {
        let response = renamed(&path, again.clone()).await;
        assert_eq!(response["already_named"], true, "{again}: {response}");
        assert_eq!(response["renamed_count"], 0, "{again}: {response}");
        assert_eq!(read(&path), written, "{again} must not write");
    }
}

// ─── R3: selectors ──────────────────────────────────────────────────────────

#[tokio::test]
async fn selecting_by_text_and_position_matches_selecting_by_uuid() {
    let original = sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1"));
    let (_dir, by_uuid) = fixture(&original);
    let (_other, by_position) = fixture(&original);
    renamed(&by_uuid, json!({ "uuid": "l-1", "new_name": "DATA" })).await;
    renamed(
        &by_position,
        json!({ "net": "SIG", "x": 101.6, "y": 88.9, "new_name": "DATA" }),
    )
    .await;
    assert_eq!(read(&by_uuid), read(&by_position));
}

#[tokio::test]
async fn bad_selectors_are_refused_without_writing() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(label("TWIN", 150.0, 50.0, "l-twin-a"));
    items.push(label("TWIN", 150.0, 50.0, "l-twin-b"));
    let (_dir, path) = fixture(&sheet(&items));

    for args in [
        json!({ "new_name": "X" }),
        json!({ "uuid": "l-1", "net": "SIG", "new_name": "X" }),
        json!({ "uuid": "l-1", "x": 101.6, "new_name": "X" }),
        json!({ "net": "SIG", "x": 101.6, "new_name": "X" }),
        json!({ "uuid": "", "new_name": "X" }),
        json!({ "uuid": 7, "new_name": "X" }),
    ] {
        assert_refused(&path, args, "invalid_argument", None).await;
    }
    let error = assert_refused(
        &path,
        json!({ "net": "SIG", "x": 1.0, "y": 2.0, "new_name": "X" }),
        "stale_target",
        None,
    )
    .await;
    assert!(error.to_string().contains("101.6"), "lists SIG: {error}");
    assert_refused(
        &path,
        json!({ "uuid": "nope", "new_name": "X" }),
        "stale_target",
        None,
    )
    .await;
    assert_refused(
        &path,
        json!({ "net": "TWIN", "x": 150.0, "y": 50.0, "new_name": "X" }),
        "ambiguous_target",
        None,
    )
    .await;
    // Two blocks sharing one uuid.
    let shared = sheet(&[label("A", 10.0, 10.0, "dup"), label("B", 20.0, 10.0, "dup")]);
    let (_dup_dir, dup) = fixture(&shared);
    assert_refused(
        &dup,
        json!({ "uuid": "dup", "new_name": "X" }),
        "ambiguous_target",
        None,
    )
    .await;
}

// ─── R4, R5: splitting a net joined by name ─────────────────────────────────

#[tokio::test]
async fn renaming_one_of_two_same_name_labels_is_a_split() {
    let (_dir, path) = fixture(&split_sheet());
    let error = assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA" }),
        "plan_blocked",
        None,
    )
    .await;
    assert_eq!(error["operation"], "rename_schematic_net_label", "{error}");
    let reasons = error["reasons"].to_string();
    assert!(reasons.contains("split"), "{reasons}");
    assert!(
        reasons.contains("R1 pin 1") && reasons.contains("R2 pin 1"),
        "{reasons}"
    );

    let response = renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "allow_connectivity_change": true }),
    )
    .await;
    let changes = response["connectivity_changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["kind"], "split", "{changes:?}");
    assert!(read(&path).contains("(label \"DATA\""));
    assert!(read(&path).contains("(label \"SIG\""));
}

#[tokio::test]
async fn scope_net_renames_every_same_name_label_in_one_write() {
    let original = split_sheet();
    let (_dir, path) = fixture(&original);
    let response = renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "scope": "net" }),
    )
    .await;
    assert_eq!(response["scope"], "net", "{response}");
    assert_eq!(response["renamed_count"], 2, "{response}");
    let uuids: Vec<&str> = response["renamed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["uuid"].as_str().unwrap())
        .collect();
    assert_eq!(uuids, ["l-1", "l-2"], "{response}");
    assert_eq!(response["connectivity_changes"], json!([]), "{response}");
    assert_eq!(read(&path), original.replace("\"SIG\"", "\"DATA\""));
}

// ─── R6: merging two nets ───────────────────────────────────────────────────

#[tokio::test]
async fn renaming_to_another_nets_name_is_a_merge() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.extend(labelled_resistor("R2", 127.0, "CLK", "l-2"));
    let (_dir, path) = fixture(&sheet(&items));
    let error = assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "CLK" }),
        "plan_blocked",
        None,
    )
    .await;
    let reasons = error["reasons"].to_string();
    assert!(reasons.contains("join"), "{reasons}");
    assert!(
        reasons.contains("R1 pin 1") && reasons.contains("R2 pin 1"),
        "{reasons}"
    );

    let response = renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "CLK", "allow_connectivity_change": true }),
    )
    .await;
    let changes = response["connectivity_changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["kind"], "merge", "{changes:?}");
}

// ─── R7: the old name would stay on the net ─────────────────────────────────

#[tokio::test]
async fn a_second_label_with_the_old_name_on_the_wire_blocks_a_single_rename() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(wire(101.6, 88.9, 114.3, 88.9, "w-ext"));
    items.push(label("SIG", 114.3, 88.9, "l-1b"));
    let original = sheet(&items);
    let (_dir, path) = fixture(&original);
    for allow in [false, true] {
        let error = assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": "DATA", "allow_connectivity_change": allow }),
            "plan_blocked",
            None,
        )
        .await;
        let reasons = error["reasons"].to_string();
        assert!(
            reasons.contains("l-1b") && reasons.contains("scope"),
            "{reasons}"
        );
    }
    let response = renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "scope": "net" }),
    )
    .await;
    assert_eq!(response["renamed_count"], 2, "{response}");
    assert_eq!(read(&path), original.replace("\"SIG\"", "\"DATA\""));
}

// ─── R8: global and hierarchical labels are not renamed ─────────────────────

#[tokio::test]
async fn global_and_hierarchical_labels_are_refused() {
    let (_dir, path) = fixture(&sheet(&[
        global("G", 50.0, 50.0, "g-1"),
        hierarchical("H", 80.0, 50.0, "h-1"),
    ]));
    for (args, word) in [
        (json!({ "uuid": "g-1", "new_name": "X" }), "global"),
        (
            json!({ "net": "H", "x": 80.0, "y": 50.0, "new_name": "X" }),
            "hierarchical",
        ),
    ] {
        let error = assert_refused(&path, args, "plan_blocked", None).await;
        assert!(error["reasons"].to_string().contains(word), "{error}");
    }
}

// ─── R9: argument validation, handler and schema ────────────────────────────

#[tokio::test]
async fn malformed_arguments_are_refused_by_the_handler() {
    let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
    for name in [
        json!(""),
        json!("  "),
        json!("A\nB"),
        json!(5),
        json!(null),
        json!("D[0..7]"),
        json!("{A B}"),
        json!("X{Y}"),
        json!("${VAR}"),
    ] {
        assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": name }),
            "invalid_argument",
            Some("new_name"),
        )
        .await;
    }
    assert_refused(
        &path,
        json!({ "uuid": "l-1" }),
        "invalid_argument",
        Some("new_name"),
    )
    .await;
    for scope in [json!("sheet"), json!(1)] {
        assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": "X", "scope": scope }),
            "invalid_argument",
            Some("scope"),
        )
        .await;
    }
    assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "X", "allow_connectivity_change": "yes" }),
        "invalid_argument",
        Some("allow_connectivity_change"),
    )
    .await;
}

#[test]
fn schema_advertises_exactly_the_accepted_scopes() {
    let tool = definition("rename_schematic_net_label");
    let schema = &tool.input_schema;
    assert_eq!(schema["properties"]["scope"]["enum"], json!(RENAME_SCOPES));
    let valid = |args: Value| tool.input_validator.is_valid(&args);
    let base = json!({ "schematic": "s.kicad_sch", "uuid": "l-1", "new_name": "X" });
    assert!(valid(base.clone()));
    for (key, value) in [
        ("scope", json!("sheet")),
        ("new_name", json!(5)),
        ("allow_connectivity_change", json!("yes")),
    ] {
        let mut args = base.clone();
        args[key] = value;
        assert!(!valid(args), "{key}");
    }
    let mut missing = base;
    missing.as_object_mut().unwrap().remove("new_name");
    assert!(!valid(missing));
}

// ─── R10: escaping ──────────────────────────────────────────────────────────

#[tokio::test]
async fn quotes_and_backslashes_are_written_escaped_and_read_back() {
    let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
    let name = "A\"B\\C";
    let response = renamed(&path, json!({ "uuid": "l-1", "new_name": name })).await;
    assert_eq!(response["new_name"], name, "{response}");
    assert!(
        read(&path).contains(r#"(label "A\"B\\C""#),
        "{}",
        read(&path)
    );
    let tree = konnect_sexp::parse_sexp(&read(&path)).unwrap();
    let labels = konnect_sexp::schematic::extract_labels(&tree);
    assert_eq!(labels[0].net, name);
}

// ─── R11: the write is revision-checked ─────────────────────────────────────

#[test]
fn a_concurrent_edit_between_read_and_write_is_a_conflict() {
    let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
    let stale = read(&path);
    let external = stale.replace("(paper \"A4\")", "(paper \"A3\")");
    std::fs::write(&path, &external).unwrap();
    let request =
        RenameRequest::parse(&json!({ "uuid": "l-1", "new_name": "DATA" })).expect("valid request");
    let error = rename_label(&path, &stale, &request).expect_err("stale bytes must not win");
    assert!(
        matches!(
            error.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error:?}"
    );
    assert_eq!(read(&path), external, "the external edit survives");
}

// ─── R12: a failed read after the write is uncertain ────────────────────────

#[tokio::test]
async fn failed_readback_after_the_write_is_uncertain() {
    let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
    crate::tools::fail_next_committed_read(crate::tools::CommittedRead::Reload, "disk gone");
    let result = rename(&path, json!({ "uuid": "l-1", "new_name": "DATA" })).await;
    assert!(result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(
        response["error"]["kind"], "mutation_outcome_uncertain",
        "{response}"
    );
    assert_eq!(response["outcome"]["status"], "uncertain", "{response}");
    assert!(read(&path).contains("(label \"DATA\""));
}

// ─── R13: same-sheet names of every kind join ───────────────────────────────

#[tokio::test]
async fn renaming_to_a_global_hierarchical_or_power_name_on_the_sheet_is_a_merge() {
    for other in [
        vec![
            resistor("R2", 127.0),
            wire(127.0, 97.79, 127.0, 88.9, "w-R2"),
            global("VBUS", 127.0, 88.9, "g-1"),
        ],
        vec![
            resistor("R2", 127.0),
            wire(127.0, 97.79, 127.0, 88.9, "w-R2"),
            hierarchical("VBUS", 127.0, 88.9, "h-1"),
        ],
        vec![
            resistor("R2", 127.0),
            wire(127.0, 97.79, 127.0, 88.9, "w-R2"),
            power("#PWR01", "VBUS", 127.0, 88.9),
        ],
    ] {
        let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
        items.extend(other);
        let (_dir, path) = fixture(&sheet(&items));
        let error = assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": "VBUS" }),
            "plan_blocked",
            None,
        )
        .await;
        let reasons = error["reasons"].to_string();
        assert!(reasons.contains("join"), "{reasons}");
        assert!(reasons.contains("off this sheet"), "{reasons}");
    }
}

#[tokio::test]
async fn escape_tokens_and_markup_are_plain_text() {
    for name in ["A{slash}B", "~{RST}", "V_{CC}", "A/B"] {
        let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
        let response = renamed(&path, json!({ "uuid": "l-1", "new_name": name })).await;
        assert_eq!(response["new_name"], name, "{response}");
    }
}

// ─── R15: bus members ───────────────────────────────────────────────────────

#[tokio::test]
async fn renaming_to_or_from_a_bus_member_is_refused() {
    for (bus, from, to) in [
        ("D[0..7]", "SIG", "D3"),
        ("D[0..7]", "D3", "SIG"),
        ("USB{DP DM}", "SIG", "USB.DP"),
        ("{SDA SCL}", "SIG", "SCL"),
    ] {
        let mut items = labelled_resistor("R1", 101.6, from, "l-1");
        items.push(label(bus, 200.0, 50.0, "l-bus"));
        let (_dir, path) = fixture(&sheet(&items));
        let error = assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": to }),
            "plan_blocked",
            None,
        )
        .await;
        assert!(error["reasons"].to_string().contains("bus"), "{error}");
    }
}

#[test]
fn bus_syntax_is_told_apart_from_escape_tokens_and_markup() {
    for bus in ["D[0..7]", "{A B}", "NAME{A B}", "X{Y}", "{A}"] {
        assert!(is_bus_name(bus), "{bus}");
    }
    for plain in [
        "A{slash}B",
        "~{RST}",
        "^{2}",
        "V_{CC}",
        "SIG",
        "A[3]",
        "x{brace}",
    ] {
        assert!(!is_bus_name(plain), "{plain}");
    }
    assert!(is_bus_member("D0", "D[0..7]"));
    assert!(is_bus_member("D7", "D[0..7]"));
    assert!(!is_bus_member("D8", "D[0..7]"));
    assert!(!is_bus_member("DATA", "D[0..7]"));
    assert!(is_bus_member("USB.DP", "USB{DP DM}"));
    assert!(!is_bus_member("DP", "USB{DP DM}"));
    assert!(is_bus_member("SCL", "{SDA SCL}"));
    assert!(is_bus_member("M.A2", "M{A[0..3] B}"));
}

// ─── R16: a label without a uuid ────────────────────────────────────────────

#[tokio::test]
async fn a_label_without_a_uuid_is_refused() {
    let (_dir, path) = fixture(&sheet(&["\t(label \"OLD\" (at 50 50 0))\n".to_owned()]));
    let error = assert_refused(
        &path,
        json!({ "net": "OLD", "x": 50.0, "y": 50.0, "new_name": "NEW" }),
        "plan_blocked",
        None,
    )
    .await;
    assert!(error["reasons"].to_string().contains("uuid"), "{error}");
}

// ─── R17: scope net matches spelling variants ───────────────────────────────

#[tokio::test]
async fn scope_net_renames_slash_spelling_variants_together() {
    let mut items = labelled_resistor("R1", 101.6, "A/B", "l-1");
    items.extend(labelled_resistor("R2", 127.0, "A{slash}B", "l-2"));
    let (_dir, path) = fixture(&sheet(&items));
    let response = renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "C", "scope": "net" }),
    )
    .await;
    assert_eq!(response["renamed_count"], 2, "{response}");
    assert!(!read(&path).contains("A{slash}B"));
}

// ─── R18: warnings and the resulting net name ───────────────────────────────

#[tokio::test]
async fn warnings_and_net_name_after_report_what_kicad_will_flag() {
    // A GND power symbol on the renamed net names it whatever the label says.
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(wire(101.6, 88.9, 101.6, 80.0, "w-gnd"));
    items.push(power("#PWR01", "GND", 101.6, 80.0));
    items.push(label("data", 200.0, 50.0, "l-lower"));
    let (_dir, path) = fixture(&sheet(&items));
    let response = renamed(&path, json!({ "uuid": "l-1", "new_name": "DATA" })).await;
    assert_eq!(response["net_name_after"], "GND", "{response}");
    let warnings = response["warnings"].to_string();
    assert!(
        warnings.contains("data"),
        "case-only difference: {warnings}"
    );

    let response = renamed(&path, json!({ "uuid": "l-1", "new_name": "GND" })).await;
    let warnings = response["warnings"].to_string();
    assert!(
        warnings.contains("power"),
        "same local/global name: {warnings}"
    );
}

// ─── The guard itself ───────────────────────────────────────────────────────

#[test]
fn the_guard_compares_groupings_not_names() {
    let before = split_sheet();
    assert!(net_changes(&before, &before).unwrap().is_empty());
    // Renaming both labels changes every name and no grouping.
    let both = before.replace("\"SIG\"", "\"DATA\"");
    assert!(net_changes(&before, &both).unwrap().is_empty());
    let one = before.replacen("(label \"SIG\"", "(label \"DATA\"", 1);
    let split = net_changes(&before, &one).unwrap();
    assert_eq!(split.len(), 1, "{split:?}");
    assert_eq!(split[0].kind(), "split");
    let merge = net_changes(&one, &before).unwrap();
    assert_eq!(merge.len(), 1, "{merge:?}");
    assert_eq!(merge[0].kind(), "merge");
}

// ─── R4, R5, R6, R13, R14: KiCad's netlister is the oracle ──────────────────

/// Each net of the kicad-cli netlist as (name, sorted "REF:PIN" nodes).
async fn kicad_nets(path: &Path) -> Vec<(String, Vec<String>)> {
    let output = path.with_extension("net");
    let cli = crate::kicad_install::find_cli("").expect("installed kicad-cli");
    crate::tools::cli::export_netlist(&cli.display().to_string(), path, &output, "kicadsexpr")
        .await
        .unwrap();
    let netlist = konnect_sexp::parse_sexp(&std::fs::read_to_string(output).unwrap()).unwrap();
    let mut nets: Vec<(String, Vec<String>)> = netlist
        .find("nets")
        .expect("nets section")
        .find_all("net")
        .into_iter()
        .map(|net| {
            let mut nodes: Vec<String> = net
                .find_all("node")
                .into_iter()
                .map(|node| {
                    format!(
                        "{}:{}",
                        node.find_str("ref").unwrap_or_default(),
                        node.find_str("pin").unwrap_or_default()
                    )
                })
                .collect();
            nodes.sort();
            (net.find_str("name").unwrap_or_default().to_owned(), nodes)
        })
        .collect();
    nets.sort();
    nets
}

fn net_of<'n>(nets: &'n [(String, Vec<String>)], node: &str) -> &'n (String, Vec<String>) {
    nets.iter()
        .find(|(_, nodes)| nodes.iter().any(|n| n == node))
        .unwrap_or_else(|| panic!("{node} in {nets:?}"))
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_follows_a_plain_rename_a_scope_net_rename_and_an_allowed_split() {
    // R14: same partition, the net renamed.
    let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
    renamed(&path, json!({ "uuid": "l-1", "new_name": "DATA" })).await;
    assert_eq!(net_of(&kicad_nets(&path).await, "R1:1").0, "/DATA");

    // R5: both labels renamed, the two pins stay on one net.
    let (_dir, path) = fixture(&split_sheet());
    let before = kicad_nets(&path).await;
    assert_eq!(net_of(&before, "R1:1").1, ["R1:1", "R2:1"]);
    renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "scope": "net" }),
    )
    .await;
    let after = kicad_nets(&path).await;
    assert_eq!(net_of(&after, "R1:1").0, "/DATA");
    assert_eq!(net_of(&after, "R1:1").1, ["R1:1", "R2:1"]);

    // R4: the allowed split leaves two nets.
    let (_dir, path) = fixture(&split_sheet());
    renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "allow_connectivity_change": true }),
    )
    .await;
    let after = kicad_nets(&path).await;
    assert_eq!(net_of(&after, "R1:1").1, ["R1:1"]);
    assert_eq!(net_of(&after, "R2:1").1, ["R2:1"]);
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_confirms_every_merge_the_guard_refuses() {
    // R6 and R13: what the guard calls a merge, KiCad merges when written.
    let others = [
        label("VBUS", 127.0, 88.9, "l-2"),
        global("VBUS", 127.0, 88.9, "g-1"),
        hierarchical("VBUS", 127.0, 88.9, "h-1"),
        power("#PWR01", "VBUS", 127.0, 88.9),
    ];
    for other in others {
        let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
        items.extend([
            resistor("R2", 127.0),
            wire(127.0, 97.79, 127.0, 88.9, "w-R2"),
            other.clone(),
        ]);
        let (_dir, path) = fixture(&sheet(&items));
        let before = kicad_nets(&path).await;
        assert_eq!(net_of(&before, "R1:1").1, ["R1:1"], "{other}");
        assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": "VBUS" }),
            "plan_blocked",
            None,
        )
        .await;
        renamed(
            &path,
            json!({ "uuid": "l-1", "new_name": "VBUS", "allow_connectivity_change": true }),
        )
        .await;
        let after = kicad_nets(&path).await;
        assert_eq!(net_of(&after, "R1:1").1, ["R1:1", "R2:1"], "{other}");
    }
}
