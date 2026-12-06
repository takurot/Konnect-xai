//! #37: `mirror_schematic_component` sets a placed symbol's mirror, one unit
//! or all, and refuses a mirror that would change what its pins connect to.
//! Acceptance ids (M1…) refer to `docs/plans/issue-37-mirror-symbol.md`.

use super::sch_mirror::{connectivity_changes, mirror_component, ConnectivitySnapshot};
use super::*;
use crate::mcp::protocol::ToolContent;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `Device:R` (pins on its vertical axis), `Test:Asym` (pins 2.54 mm right of
/// the origin, so a `y` mirror moves them) and the two-unit `Test:Dual`.
const LIB_SYMBOLS: &str = "\t(lib_symbols\n\
     \t\t(symbol \"Device:R\"\n\t\t\t(symbol \"R_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) (name \"~\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"~\") (number \"2\"))\n\
     \t\t\t)\n\t\t)\n\
     \t\t(symbol \"Test:Asym\"\n\t\t\t(symbol \"Asym_1_1\"\n\
     \t\t\t\t(pin passive line (at 2.54 3.81 270) (length 1.27) (name \"~\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 2.54 -3.81 90) (length 1.27) (name \"~\") (number \"2\"))\n\
     \t\t\t)\n\t\t)\n\
     \t\t(symbol \"Test:Dual\"\n\
     \t\t\t(symbol \"Dual_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) (name \"~\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"~\") (number \"2\"))\n\
     \t\t\t)\n\
     \t\t\t(symbol \"Dual_2_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) (name \"~\") (number \"3\"))\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"~\") (number \"4\"))\n\
     \t\t\t)\n\t\t)\n\
     \t)\n";

struct Placement<'a> {
    lib_id: &'a str,
    reference: &'a str,
    x: f64,
    y: f64,
    rotation: f64,
    mirror: Option<&'a str>,
    unit: u32,
}

fn placed(lib_id: &str, reference: &str, x: f64, y: f64) -> Placement<'static> {
    // Leaked so fixtures can be built from literals without lifetimes noise.
    let lib_id: &'static str = Box::leak(lib_id.to_owned().into_boxed_str());
    let reference: &'static str = Box::leak(reference.to_owned().into_boxed_str());
    Placement {
        lib_id,
        reference,
        x,
        y,
        rotation: 0.0,
        mirror: None,
        unit: 1,
    }
}

impl<'a> Placement<'a> {
    fn mirrored(self, mirror: &'a str) -> Self {
        Self {
            mirror: Some(mirror),
            ..self
        }
    }

    fn unit(self, unit: u32) -> Self {
        Self { unit, ..self }
    }

    /// The Reference text sits 2.54 mm right of and 1.27 mm above the origin,
    /// so a reflection on either axis visibly moves it.
    fn source(&self) -> String {
        let Placement {
            lib_id,
            reference,
            x,
            y,
            rotation,
            mirror,
            unit,
        } = self;
        let mirror = mirror.map(|m| format!("(mirror {m}) ")).unwrap_or_default();
        let (rx, ry) = (
            konnect_sexp::geometry::round6(x + 2.54),
            konnect_sexp::geometry::round6(y - 1.27),
        );
        format!(
            "\t(symbol (lib_id \"{lib_id}\") (at {x} {y} {rotation}) {mirror}(unit {unit}) (uuid \"u-{reference}-{unit}\")\n\
             \t\t(property \"Reference\" \"{reference}\" (at {rx} {ry} 0))\n\
             \t\t(property \"Value\" \"V\" (at {x} {y} 0))\n\
             \t\t(instances (project \"s\" (path \"/root\" (reference \"{reference}\") (unit {unit}))))\n\
             \t)\n"
        )
    }
}

fn sheet(placements: &[Placement], extra: &str) -> String {
    let symbols: String = placements.iter().map(Placement::source).collect();
    format!(
        "(kicad_sch\n\t(version 20250610)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n\t(paper \"A4\")\n\
         {LIB_SYMBOLS}{extra}{symbols}\
         \t(sheet_instances (path \"/\" (page \"1\")))\n)\n"
    )
}

fn wire(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> String {
    format!("\t(wire (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"{uuid}\"))\n")
}

fn label(net: &str, x: f64, y: f64, uuid: &str) -> String {
    format!("\t(label \"{net}\" (at {x} {y} 0) (uuid \"{uuid}\"))\n")
}

fn fixture(source: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.kicad_sch");
    std::fs::write(&path, source).unwrap();
    (dir, path)
}

fn definition(tool: &str) -> ToolDef {
    sch_components::tools()
        .into_iter()
        .find(|definition| definition.name == tool)
        .unwrap_or_else(|| panic!("{tool} is registered"))
}

async fn call(tool: &str, path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    (definition(tool).handler)(&args, context).await.unwrap()
}

async fn mirror(path: &Path, args: Value) -> CallToolResult {
    call("mirror_schematic_component", path, args).await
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

/// Refused as `kind` (naming `field` when given) with the file untouched.
async fn assert_refused(path: &Path, args: Value, kind: &str, field: Option<&str>) -> Value {
    let before = read(path);
    let result = mirror(path, args.clone()).await;
    assert!(result.is_error, "accepted {args}: {result:?}");
    let error = body(&result)["error"].clone();
    assert_eq!(error["kind"], kind, "{args}: {error}");
    if let Some(field) = field {
        assert_eq!(error["field"], field, "{args}: {error}");
    }
    assert_eq!(read(path), before, "{args} changed the file");
    error
}

async fn pin_y(path: &Path, reference: &str, number: &str) -> (f64, f64) {
    let result = call(
        "get_schematic_pin_locations",
        path,
        json!({ "reference": reference }),
    )
    .await;
    let response = body(&result);
    let pin = response["pins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pin| pin["number"] == number)
        .unwrap_or_else(|| panic!("pin {number} in {response}"))
        .clone();
    (pin["x"].as_f64().unwrap(), pin["y"].as_f64().unwrap())
}

fn symbol_block<'s>(source: &'s str, reference: &str, unit: u32) -> &'s str {
    let start = source
        .find(&format!("(uuid \"u-{reference}-{unit}\")"))
        .unwrap_or_else(|| panic!("{reference} unit {unit} in sheet"));
    let start = source[..start].rfind("(symbol").unwrap();
    // Balanced to its closing paren; the fixtures quote no parentheses.
    let mut depth = 0usize;
    for (offset, byte) in source[start..].bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced symbol block")
}

// ─── M1, M2: an unwired symbol mirrors; the same call twice is a no-op ──────

#[tokio::test]
async fn mirror_reflects_an_unwired_symbol_and_repeats_as_a_no_op() {
    let (_dir, path) = fixture(&sheet(&[placed("Device:R", "R1", 101.6, 101.6)], ""));
    assert_eq!(pin_y(&path, "R1", "1").await, (101.6, 97.79));

    let result = mirror(&path, json!({ "reference": "R1", "mirror": "x" })).await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["mirrored"], "R1", "{response}");
    assert_eq!(response["mirror"], "x", "{response}");
    assert_eq!(response["already_mirrored"], false, "{response}");
    assert_eq!(response["changed_units"], json!([1]), "{response}");
    assert_eq!(response["connectivity_changes"], json!([]), "{response}");
    assert_eq!(response["mirror_x"], true, "{response}");
    assert_eq!(response["mirror_y"], false, "{response}");
    assert_eq!(response["placements"][0]["x"], 101.6, "{response}");
    assert_eq!(response["placements"][0]["y"], 101.6, "{response}");
    assert_eq!(response["placements"][0]["rotation"], 0.0, "{response}");
    // The Reference text reflects about the horizontal axis with the body.
    let reference = &response["placements"][0]["field_placements"]["Reference"];
    assert_eq!(
        (reference["x"].clone(), reference["y"].clone()),
        (json!(104.14), json!(102.87))
    );

    let written = read(&path);
    assert!(
        symbol_block(&written, "R1", 1).contains("(mirror x)"),
        "{written}"
    );
    // (mirror x) on a vertical resistor swaps its pins (#204 readback).
    assert_eq!(pin_y(&path, "R1", "1").await, (101.6, 105.41));

    let again = mirror(&path, json!({ "reference": "R1", "mirror": "x" })).await;
    assert!(!again.is_error, "{again:?}");
    let again = body(&again);
    assert_eq!(again["already_mirrored"], true, "{again}");
    assert_eq!(again["changed_units"], json!([]), "{again}");
    assert_eq!(again["mirror_x"], true, "{again}");
    assert_eq!(read(&path), written, "the repeat must not write");
}

// ─── M3: "none" clears the token ────────────────────────────────────────────

#[tokio::test]
async fn mirror_none_removes_the_token() {
    let (_dir, path) = fixture(&sheet(
        &[placed("Device:R", "R1", 101.6, 101.6).mirrored("y")],
        "",
    ));
    let result = mirror(&path, json!({ "reference": "R1", "mirror": "none" })).await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["mirror"], "none", "{response}");
    assert_eq!(response["mirror_y"], false, "{response}");
    assert!(!symbol_block(&read(&path), "R1", 1).contains("(mirror"));
}

// ─── M4, M13: one unit only ─────────────────────────────────────────────────

/// `U1` unit 1 at (150, 100) is unwired; unit 2 at (175, 100) has a wire
/// ending on pin 3 at (175, 96.19).
fn dual_sheet() -> String {
    sheet(
        &[
            placed("Test:Dual", "U1", 150.0, 100.0),
            placed("Test:Dual", "U1", 175.0, 100.0).unit(2),
        ],
        &wire(175.0, 96.19, 175.0, 88.9, "w-u1b"),
    )
}

#[tokio::test]
async fn mirror_one_unit_leaves_the_other_and_guards_only_what_moves() {
    let (_dir, path) = fixture(&dual_sheet());
    // Unit 2 is wired: its mirror would pull pin 3 off the wire.
    assert_refused(
        &path,
        json!({ "reference": "U1", "mirror": "x", "unit": 2 }),
        "plan_blocked",
        None,
    )
    .await;

    let result = mirror(
        &path,
        json!({ "reference": "U1", "mirror": "x", "unit": 1 }),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["changed_units"], json!([1]), "{response}");
    let written = read(&path);
    assert!(symbol_block(&written, "U1", 1).contains("(mirror x)"));
    let unit2 = symbol_block(&written, "U1", 2);
    assert!(!unit2.contains("(mirror"), "{unit2}");
    assert!(
        unit2.contains("(at 177.54 98.73 0)"),
        "unit 2's Reference stays put: {unit2}"
    );

    let error = assert_refused(
        &path,
        json!({ "reference": "U1", "mirror": "x", "unit": 3 }),
        "invalid_argument",
        Some("unit"),
    )
    .await;
    assert!(
        error["reason"].as_str().unwrap().contains("[1, 2]"),
        "{error}"
    );
}

// ─── M5, M6: wired pins ─────────────────────────────────────────────────────

/// `R2`'s pin 1 at (127, 97.79) ends a wire that carries the `SIG` label.
fn wired_sheet() -> String {
    sheet(
        &[placed("Device:R", "R2", 127.0, 101.6)],
        &format!(
            "{}{}",
            wire(127.0, 97.79, 127.0, 88.9, "w-r2"),
            label("SIG", 127.0, 88.9, "l-sig")
        ),
    )
}

#[tokio::test]
async fn mirror_that_moves_a_wired_pin_is_refused_unless_allowed() {
    let (_dir, path) = fixture(&wired_sheet());
    let error = assert_refused(
        &path,
        json!({ "reference": "R2", "mirror": "x" }),
        "plan_blocked",
        None,
    )
    .await;
    assert_eq!(error["operation"], "mirror_schematic_component", "{error}");
    let reasons = error["reasons"].to_string();
    assert!(reasons.contains("R2 unit 1 pin 1"), "{reasons}");
    assert!(reasons.contains("SIG"), "{reasons}");

    let result = mirror(
        &path,
        json!({ "reference": "R2", "mirror": "x", "allow_connectivity_change": true }),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    let changes = response["connectivity_changes"].as_array().unwrap();
    // Pin 1 leaves SIG, pin 2 joins it.
    let pin = |number: &str| {
        changes
            .iter()
            .find(|change| change["reference"] == "R2" && change["pin"] == number)
            .unwrap_or_else(|| panic!("pin {number} in {changes:?}"))
    };
    assert_eq!(pin("1")["nets_before"], json!(["SIG"]), "{changes:?}");
    assert_eq!(pin("1")["nets_after"], json!([]), "{changes:?}");
    assert_eq!(pin("2")["nets_after"], json!(["SIG"]), "{changes:?}");
    assert!(symbol_block(&read(&path), "R2", 1).contains("(mirror x)"));
}

#[tokio::test]
async fn mirror_whose_pins_stay_put_writes_over_wires() {
    let (_dir, path) = fixture(&wired_sheet());
    // (mirror y) negates X; the resistor's pins sit on x = 0.
    let result = mirror(&path, json!({ "reference": "R2", "mirror": "y" })).await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["changed_units"], json!([1]), "{response}");
    assert_eq!(response["connectivity_changes"], json!([]), "{response}");
    assert!(symbol_block(&read(&path), "R2", 1).contains("(mirror y)"));
}

// ─── M7: argument validation, handler and schema ────────────────────────────

#[tokio::test]
async fn malformed_arguments_are_refused_by_the_handler() {
    let (_dir, path) = fixture(&sheet(&[placed("Device:R", "R1", 101.6, 101.6)], ""));
    for value in [None, Some(json!(null)), Some(json!("xy")), Some(json!(1))] {
        let mut args = json!({ "reference": "R1" });
        if let Some(value) = value {
            args["mirror"] = value;
        }
        assert_refused(&path, args, "invalid_argument", Some("mirror")).await;
    }
    for unit in [json!(0), json!(1.5), json!(-1), json!("1")] {
        assert_refused(
            &path,
            json!({ "reference": "R1", "mirror": "x", "unit": unit }),
            "invalid_argument",
            Some("unit"),
        )
        .await;
    }
    assert_refused(
        &path,
        json!({ "reference": "R1", "mirror": "x", "allow_connectivity_change": "yes" }),
        "invalid_argument",
        Some("allow_connectivity_change"),
    )
    .await;
    assert_refused(
        &path,
        json!({ "reference": "R9", "mirror": "x" }),
        "stale_target",
        None,
    )
    .await;
}

#[test]
fn schema_advertises_exactly_the_accepted_axes() {
    let mirror_tool = definition("mirror_schematic_component");
    let schema = &mirror_tool.input_schema;
    assert_eq!(
        schema["properties"]["mirror"]["enum"],
        json!(sch_components::MIRROR_AXES)
    );
    assert_eq!(
        definition("add_schematic_component").input_schema["properties"]["mirror"]["enum"],
        json!(sch_components::MIRROR_AXES)
    );
    let valid = |args: Value| mirror_tool.input_validator.is_valid(&args);
    let base = json!({ "schematic": "s.kicad_sch", "reference": "R1", "mirror": "x" });
    assert!(valid(base.clone()));
    for (key, value) in [
        ("mirror", json!("xy")),
        ("unit", json!(0)),
        ("allow_connectivity_change", json!("yes")),
    ] {
        let mut args = base.clone();
        args[key] = value;
        assert!(!valid(args), "{key}");
    }
    let mut missing = base;
    missing.as_object_mut().unwrap().remove("mirror");
    assert!(!valid(missing));
}

// ─── M8: a failed read after the write is uncertain, not an error ───────────

#[tokio::test]
async fn failed_readback_after_the_write_is_uncertain() {
    let (_dir, path) = fixture(&sheet(&[placed("Device:R", "R1", 101.6, 101.6)], ""));
    crate::tools::fail_next_committed_read(crate::tools::CommittedRead::Reload, "disk gone");
    let result = mirror(&path, json!({ "reference": "R1", "mirror": "x" })).await;
    assert!(result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(
        response["error"]["kind"], "mutation_outcome_uncertain",
        "{response}"
    );
    assert_eq!(response["outcome"]["status"], "uncertain", "{response}");
    assert!(symbol_block(&read(&path), "R1", 1).contains("(mirror x)"));
}

// ─── M9: the write is revision-checked ──────────────────────────────────────

#[test]
fn a_concurrent_edit_between_read_and_write_is_a_conflict() {
    let (_dir, path) = fixture(&sheet(&[placed("Device:R", "R1", 101.6, 101.6)], ""));
    let stale = read(&path);
    let external = stale.replace("(paper \"A4\")", "(paper \"A3\")");
    std::fs::write(&path, &external).unwrap();
    let request = super::sch_mirror::MirrorRequest {
        reference: "R1".to_owned(),
        mirror: Some("x"),
        unit: None,
        allow_connectivity_change: false,
    };
    let error = mirror_component(&path, &stale, &request).expect_err("stale bytes must not win");
    assert!(
        matches!(
            error.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error:?}"
    );
    assert_eq!(read(&path), external, "the external edit survives");
}

// ─── M11: a no-connect travels with its pin ─────────────────────────────────

#[tokio::test]
async fn a_no_connect_flag_travels_with_the_mirrored_pin() {
    let (_dir, path) = fixture(&sheet(
        &[placed("Device:R", "R5", 101.6, 101.6)],
        "\t(no_connect (at 101.6 97.79) (uuid \"nc-r5\"))\n",
    ));
    let result = mirror(&path, json!({ "reference": "R5", "mirror": "x" })).await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["no_connects_moved_count"], 1, "{response}");
    assert_eq!(
        response["no_connects_moved"][0]["to"]["y"], 105.41,
        "{response}"
    );
    assert_eq!(response["connectivity_changes"], json!([]), "{response}");
}

// ─── M12: landing mid-span, vacating a wire end ─────────────────────────────

#[tokio::test]
async fn a_pin_landing_mid_span_on_another_net_is_refused() {
    // Asym at (200.66, 101.6): pins at x 203.2, mirrored to x 198.12, where a
    // FOO wire passes through without ending.
    let (_dir, path) = fixture(&sheet(
        &[placed("Test:Asym", "U2", 200.66, 101.6)],
        &format!(
            "{}{}",
            wire(193.04, 97.79, 200.66, 97.79, "w-foo"),
            label("FOO", 193.04, 97.79, "l-foo")
        ),
    ));
    assert_eq!(pin_y(&path, "U2", "1").await, (203.2, 97.79));
    let error = assert_refused(
        &path,
        json!({ "reference": "U2", "mirror": "y" }),
        "plan_blocked",
        None,
    )
    .await;
    assert!(error["reasons"].to_string().contains("FOO"), "{error}");
}

#[tokio::test]
async fn vacating_a_wire_end_that_is_left_dangling_is_refused() {
    // Pin 1 moves from one N wire end to another: same net either way, but
    // the wire it leaves would dangle.
    let (_dir, path) = fixture(&sheet(
        &[placed("Test:Asym", "U3", 200.66, 101.6)],
        &format!(
            "{}{}{}{}",
            wire(203.2, 97.79, 203.2, 90.17, "w-a"),
            label("N", 203.2, 90.17, "l-a"),
            wire(198.12, 97.79, 198.12, 90.17, "w-b"),
            label("N", 198.12, 90.17, "l-b")
        ),
    ));
    let error = assert_refused(
        &path,
        json!({ "reference": "U3", "mirror": "y" }),
        "plan_blocked",
        None,
    )
    .await;
    assert!(error["reasons"].to_string().contains("dangling"), "{error}");
}

// ─── M14: clearing (mirror xy) is a half turn for the pins ──────────────────

#[tokio::test]
async fn clearing_a_double_mirror_on_a_wired_symbol_is_refused() {
    // (mirror xy) puts pin 1 at (248.92, 105.41), where a wire ends.
    let (_dir, path) = fixture(&sheet(
        &[placed("Test:Asym", "U4", 251.46, 101.6).mirrored("xy")],
        &format!(
            "{}{}",
            wire(248.92, 105.41, 248.92, 113.03, "w-u4"),
            label("BAR", 248.92, 113.03, "l-bar")
        ),
    ));
    assert_eq!(pin_y(&path, "U4", "1").await, (248.92, 105.41));
    assert_refused(
        &path,
        json!({ "reference": "U4", "mirror": "none" }),
        "plan_blocked",
        None,
    )
    .await;
}

// ─── M15: unresolved pin geometry fails closed ──────────────────────────────

#[tokio::test]
async fn an_unresolved_library_symbol_blocks_the_guard() {
    let (_dir, path) = fixture(&sheet(
        &[
            placed("Device:R", "R1", 101.6, 101.6),
            placed("Missing:Part", "U9", 150.0, 150.0),
        ],
        "",
    ));
    for allow in [false, true] {
        let error = assert_refused(
            &path,
            json!({ "reference": "R1", "mirror": "x", "allow_connectivity_change": allow }),
            "plan_blocked",
            None,
        )
        .await;
        let reasons = error["reasons"].to_string();
        assert!(
            reasons.contains("U9") && reasons.contains("Missing:Part"),
            "{reasons}"
        );
    }
}

// ─── The guard itself ───────────────────────────────────────────────────────

#[test]
fn the_guard_reports_a_pin_swap_and_nothing_for_an_unchanged_sheet() {
    let before = wired_sheet();
    let after = before.replacen("(at 127 101.6 0) ", "(at 127 101.6 0) (mirror x) ", 1);
    assert_ne!(before, after);
    let snapshot = |source: &str| ConnectivitySnapshot::of(source).expect("resolvable sheet");
    assert!(connectivity_changes(&snapshot(&before), &snapshot(&before)).is_empty());
    let changes = connectivity_changes(&snapshot(&before), &snapshot(&after));
    assert_eq!(changes.len(), 2, "{changes:?}");
}

// ─── M10: KiCad's netlister is the oracle for the written cases ─────────────

async fn kicad_nets(path: &Path) -> String {
    let output = path.with_extension("net");
    let cli = crate::kicad_install::find_cli("").expect("installed kicad-cli");
    crate::tools::cli::export_netlist(&cli.display().to_string(), path, &output, "kicadsexpr")
        .await
        .unwrap();
    let netlist = std::fs::read_to_string(output).unwrap();
    let nets = netlist.find("(nets").expect("nets section");
    netlist[nets..].to_owned()
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_is_unchanged_by_a_passing_mirror_and_follows_an_allowed_one() {
    let (_dir, path) = fixture(&wired_sheet());
    let before = kicad_nets(&path).await;
    let result = mirror(&path, json!({ "reference": "R2", "mirror": "y" })).await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(kicad_nets(&path).await, before);

    let result = mirror(
        &path,
        json!({ "reference": "R2", "mirror": "x", "allow_connectivity_change": true }),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let after = kicad_nets(&path).await;
    let sig = after
        .split("(net ")
        .find(|net| net.contains("SIG"))
        .expect("SIG in KiCad netlist");
    assert!(
        sig.contains("(ref \"R2\")") && sig.contains("(pin \"2\")"),
        "{sig}"
    );
}

// ─── Review follow-ups ──────────────────────────────────────────────────────

/// Two placements sharing a reference (`R?` before annotation) stay apart in
/// the guard: the wired one's mirror is a change even though a same-named,
/// unwired placement follows it in the file.
#[test]
fn the_guard_keeps_placements_that_share_a_reference_apart() {
    let wired = placed("Device:R", "R?", 127.0, 101.6).source();
    let unwired = placed("Device:R", "R?", 152.4, 101.6)
        .source()
        .replace("u-R?-1", "u-R?-other");
    let before = sheet(
        &[],
        &format!(
            "{}{}{wired}{unwired}",
            wire(127.0, 97.79, 127.0, 88.9, "w-r"),
            label("SIG", 127.0, 88.9, "l-sig")
        ),
    );
    let after = before.replacen("(at 127 101.6 0) ", "(at 127 101.6 0) (mirror x) ", 1);
    let snapshot = |source: &str| ConnectivitySnapshot::of(source).expect("resolvable sheet");
    let changes = connectivity_changes(&snapshot(&before), &snapshot(&after));
    assert!(!changes.is_empty(), "the wired R? moved off SIG");

    // Two placements with one uuid cannot be told apart: fail closed.
    let ambiguous = sheet(&[], &format!("{wired}{wired}"));
    let reasons = ConnectivitySnapshot::of(&ambiguous)
        .err()
        .expect("duplicate identities are refused");
    assert!(reasons[0].contains("share one identity"), "{reasons:?}");
}

#[test]
fn a_reflection_that_did_not_land_is_reported() {
    let planned = std::collections::BTreeMap::from([(
        "u-R1-1".to_owned(),
        std::collections::BTreeMap::from([("Reference".to_owned(), (104.14, 102.87))]),
    )]);
    let observed = |y: f64| {
        json!({ "units": [{ "uuid": "u-R1-1",
            "field_placements": { "Reference": { "x": 104.14, "y": y } } }] })
    };
    assert!(super::sch_mirror::fields_landed(&observed(102.87), &planned).is_ok());
    let error = super::sch_mirror::fields_landed(&observed(100.33), &planned).unwrap_err();
    assert!(error.contains("Reference"), "{error}");
}
