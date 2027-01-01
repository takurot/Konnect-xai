//! #37 slice A1: `add_power_symbol` validates `power_net`, refuses joins it was
//! not asked for, and writes once. Case numbers refer to "Tests (Red first)"
//! in `docs/plans/issue-37-power-symbols.md`.

use super::*;
use crate::mcp::error::extract_error_kind;
use crate::mcp::protocol::ToolContent;
use crate::router::ToolRouter;
use crate::tools::{fail_next_committed_read, CommittedRead, ServerConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ROOT: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// `Device:R` (pin 1 3.81 mm above the origin, pin 2 below), a part with a
/// hidden `VCC` power input, and stock-shaped `power:GND`, `power:VCC` and
/// `power:PWR_FLAG` (each `(power)` with one pin at its origin).
const LIB_SYMBOLS: &str = "\t(lib_symbols\n\
     \t\t(symbol \"Device:R\"\n\
     \t\t\t(property \"Reference\" \"R\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"R\" (at 0 0 0))\n\
     \t\t\t(symbol \"R_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) (name \"~\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"~\") (number \"2\"))\n\
     \t\t\t)\n\t\t)\n\
     \t\t(symbol \"Dev:U_HIDDEN\"\n\
     \t\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"U\" (at 0 0 0))\n\
     \t\t\t(symbol \"U_HIDDEN_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) (name \"IN\") (number \"1\"))\n\
     \t\t\t\t(pin power_in line (at 0 -3.81 90) (length 1.27) hide (name \"VCC\") (number \"2\"))\n\
     \t\t\t)\n\t\t)\n\
     \t\t(symbol \"power:GND\" (power) (pin_names (offset 0)) (in_bom no) (on_board yes)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 -6.35 0))\n\
     \t\t\t(property \"Value\" \"GND\" (at 0 -3.81 0))\n\
     \t\t\t(symbol \"GND_0_1\" (pin power_in line (at 0 0 270) (length 0) hide (name \"GND\") (number \"1\")))\n\
     \t\t)\n\
     \t\t(symbol \"power:VCC\" (power) (pin_names (offset 0)) (in_bom no) (on_board yes)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 -3.81 0))\n\
     \t\t\t(property \"Value\" \"VCC\" (at 0 3.556 0))\n\
     \t\t\t(symbol \"VCC_0_1\" (pin power_in line (at 0 0 90) (length 0) hide (name \"VCC\") (number \"1\")))\n\
     \t\t)\n\
     \t\t(symbol \"power:PWR_FLAG\" (power) (pin_names (offset 0)) (in_bom no) (on_board yes)\n\
     \t\t\t(property \"Reference\" \"#FLG\" (at 0 1.905 0))\n\
     \t\t\t(property \"Value\" \"PWR_FLAG\" (at 0 3.81 0))\n\
     \t\t\t(symbol \"PWR_FLAG_0_1\" (pin power_out line (at 0 0 90) (length 0) (name \"pwr\") (number \"1\")))\n\
     \t\t)\n\
     \t\t(symbol \"power:NOPWR\"\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"NOPWR\" (at 0 0 0))\n\
     \t\t\t(symbol \"NOPWR_0_1\" (pin power_in line (at 0 0 90) (length 0) (name \"NOPWR\") (number \"1\")))\n\
     \t\t)\n\
     \t)\n";

/// A `(power)` definition whose name holds a quote and a backslash. kicad-cli
/// 10.0.8 refuses to load a sheet holding it (exit 3), so only the escaping
/// test embeds it.
const ESCAPED_DEF: &str = "\t\t(symbol \"power:A\\\"B\\\\C\" (power)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"A\\\"B\\\\C\" (at 0 0 0))\n\
     \t\t\t(symbol \"A_0_1\" (pin power_in line (at 0 0 90) (length 0) hide (name \"A\") (number \"1\")))\n\
     \t\t)\n";

/// A placed symbol whose instance record matches a sheet file named `p`.
pub(super) fn part(lib_id: &str, reference: &str, value: &str, x: f64, y: f64) -> String {
    format!(
        "\t(symbol (lib_id \"{lib_id}\") (at {x} {y} 0) (unit 1) (uuid \"u-{reference}\")\n\
         \t\t(property \"Reference\" \"{reference}\" (at {x} {y} 0))\n\
         \t\t(property \"Value\" \"{value}\" (at {x} {y} 0))\n\
         \t\t(instances (project \"p\" (path \"/{ROOT}\" (reference \"{reference}\") (unit 1))))\n\
         \t)\n"
    )
}

/// A resistor with pin 1 at (`x`, `y` - 3.81) and pin 2 at (`x`, `y` + 3.81).
pub(super) fn resistor(reference: &str, x: f64, y: f64) -> String {
    part("Device:R", reference, "10k", x, y)
}

pub(super) fn wire(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> String {
    format!("\t(wire (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"{uuid}\"))\n")
}

pub(super) fn label(net: &str, x: f64, y: f64, uuid: &str) -> String {
    format!(
        "\t(label \"{net}\" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid \"{uuid}\"))\n"
    )
}

/// A sheet block with one sheet pin `name` at (`x`, `y`) on its left edge.
pub(super) fn sheet_block(name: &str, x: f64, y: f64) -> String {
    format!(
        "\t(sheet (at {x} {top}) (size 20.32 10.16) (uuid \"sheet-child\")\n\
         \t\t(property \"Sheetname\" \"child\" (at {x} {top} 0))\n\
         \t\t(property \"Sheetfile\" \"child.kicad_sch\" (at {x} {bottom} 0))\n\
         \t\t(pin \"{name}\" input (at {x} {y} 180) (uuid \"sheet-pin-{name}\")\n\
         \t\t\t(effects (font (size 1.27 1.27)) (justify left)))\n\
         \t)\n",
        top = y - 5.08,
        bottom = y + 5.08,
    )
}

pub(super) fn sheet(items: &[String]) -> String {
    format!(
        "(kicad_sch\n\t(version 20250610)\n\t(generator \"eeschema\")\n\t(uuid \"{ROOT}\")\n\t(paper \"A4\")\n\
         {LIB_SYMBOLS}{}\
         \t(sheet_instances (path \"/\" (page \"1\")))\n)\n",
        items.concat()
    )
}

pub(super) fn fixture(content: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.kicad_sch");
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

pub(super) fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

pub(super) fn ctx() -> ToolContext {
    ToolContext::new(ServerConfig::default(), Arc::new(ToolRouter::new()))
}

pub(super) async fn call(path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    handle_add_power_symbol(&args, &ctx()).await.unwrap()
}

pub(super) fn body(result: &CallToolResult) -> Value {
    match &result.content[0] {
        ToolContent::Text { text } => serde_json::from_str(text).unwrap(),
        other => panic!("expected a JSON text response, got {other:?}"),
    }
}

pub(super) fn gnd(x: f64, y: f64) -> Value {
    json!({ "power_net": "GND", "x": x, "y": y })
}

pub(super) fn joined(x: f64, y: f64) -> Value {
    json!({ "power_net": "GND", "x": x, "y": y, "allow_join": true })
}

pub(super) fn assert_kind(result: &CallToolResult, kind: &str) {
    assert!(result.is_error, "{result:?}");
    assert_eq!(
        extract_error_kind(result).as_deref(),
        Some(kind),
        "{result:?}"
    );
}

/// Refused with `kind`, nothing written.
pub(super) async fn assert_refused(path: &Path, args: Value, kind: &str) -> Value {
    let before = read(path);
    let result = call(path, args).await;
    assert_kind(&result, kind);
    assert_eq!(read(path), before, "a refused call writes nothing");
    body(&result)
}

pub(super) fn placed(path: &Path, lib_id: &str) -> Vec<(String, String, f64, f64)> {
    let tree = konnect_sexp::parse_sexp(&read(path)).unwrap();
    konnect_sexp::schematic::extract_symbol_instances(&tree)
        .into_iter()
        .filter(|instance| instance.lib_id == lib_id)
        .map(|instance| (instance.reference, instance.value, instance.x, instance.y))
        .collect()
}

pub(super) fn junctions(path: &Path) -> Vec<(f64, f64)> {
    let tree = konnect_sexp::parse_sexp(&read(path)).unwrap();
    konnect_sexp::schematic::extract_junctions(&tree)
}

// ─── 5: power_net is a KiCad name ────────────────────────────────────────────

#[tokio::test]
async fn a_malformed_power_net_is_an_invalid_argument() {
    let (_dir, path) = fixture(&sheet(&[]));
    for bad in [
        json!(""),
        json!("   "),
        json!("GND\n"),
        json!("G\tND"),
        json!(" GND"),
        json!(7),
    ] {
        let args = json!({ "power_net": bad, "x": 50.8, "y": 50.8 });
        let body = assert_refused(&path, args, "invalid_argument").await;
        assert!(body.to_string().contains("power_net"), "{bad}: {body}");
    }
}

#[tokio::test]
async fn a_definition_without_the_power_marker_is_refused() {
    let (_dir, path) = fixture(&sheet(&[]));
    let args = json!({ "power_net": "NOPWR", "x": 50.8, "y": 50.8 });
    let body = assert_refused(&path, args, "invalid_argument").await;
    assert!(body.to_string().contains("not a power symbol"), "{body}");
}

#[tokio::test]
async fn a_document_that_is_not_a_schematic_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.kicad_pcb");
    std::fs::write(&path, sheet(&[])).unwrap();
    assert_refused(&path, gnd(50.8, 50.8), "invalid_argument").await;
}

// ─── 6: the join guard ───────────────────────────────────────────────────────

/// R1 pin 1 runs up a wire to a local label `SIG`.
fn sig_net() -> Vec<String> {
    vec![
        resistor("R1", 101.6, 101.6),
        wire(101.6, 97.79, 101.6, 90.17, "w-sig"),
        label("SIG", 101.6, 90.17, "l-sig"),
    ]
}

#[tokio::test]
async fn a_symbol_on_a_pin_of_a_named_net_is_refused() {
    let (_dir, path) = fixture(&sheet(&sig_net()));
    let body = assert_refused(&path, gnd(101.6, 97.79), "would_join_nets").await;
    let text = body.to_string();
    assert!(
        text.contains("SIG") && text.contains("allow_join"),
        "{body}"
    );
}

#[tokio::test]
async fn a_symbol_mid_wire_on_a_named_net_is_refused() {
    let (_dir, path) = fixture(&sheet(&sig_net()));
    let body = assert_refused(&path, gnd(101.6, 93.98), "would_join_nets").await;
    assert!(body.to_string().contains("SIG"), "{body}");
}

#[tokio::test]
async fn allow_join_writes_a_second_name_and_lists_it() {
    let (_dir, path) = fixture(&sheet(&sig_net()));
    let result = call(&path, joined(101.6, 97.79)).await;
    assert!(!result.is_error, "{result:?}");
    let body = body(&result);
    let joins = body["joins"].as_array().unwrap();
    assert_eq!(joins.len(), 1, "{body}");
    assert_eq!(joins[0]["kind"], "second_name", "{body}");
    assert_eq!(joins[0]["nets"], json!(["SIG", "GND"]), "{body}");
    assert_eq!(placed(&path, "power:GND").len(), 1);
}

/// The guard reads the candidate after the library definition is embedded:
/// `power:RAIL` is not in the sheet, only in the project's `power` library.
#[tokio::test]
async fn a_definition_loaded_from_the_project_library_is_guarded() {
    let (dir, path) = fixture(&sheet(&sig_net()));
    std::fs::write(
        dir.path().join("rails.kicad_sym"),
        "(kicad_symbol_lib (version 20241209) (generator \"test\")\n\
         \t(symbol \"RAIL\" (power) (property \"Reference\" \"#PWR\" (at 0 0 0)) (property \"Value\" \"RAIL\" (at 0 0 0))\n\
         \t\t(symbol \"RAIL_0_1\" (pin power_in line (at 0 0 90) (length 0) hide (name \"RAIL\") (number \"1\"))))\n)\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("sym-lib-table"),
        r#"(sym_lib_table (lib (name "power") (type "KiCad") (uri "${KIPRJMOD}/rails.kicad_sym") (options "") (descr "")))"#,
    )
    .unwrap();
    let rail =
        |allow: bool| json!({ "power_net": "RAIL", "x": 101.6, "y": 97.79, "allow_join": allow });
    let refused = assert_refused(&path, rail(false), "would_join_nets").await;
    assert!(refused.to_string().contains("SIG"), "{refused}");
    let result = call(&path, rail(true)).await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(placed(&path, "power:RAIL").len(), 1);
}

/// R1 pin 2 runs right, R2 pin 1 runs up; the two wires cross at
/// (114.3, 105.41) with no junction.
fn crossing() -> Vec<String> {
    vec![
        resistor("R1", 101.6, 101.6),
        resistor("R2", 114.3, 115.57),
        wire(101.6, 105.41, 120.65, 105.41, "w-h"),
        wire(114.3, 111.76, 114.3, 99.06, "w-v"),
    ]
}

#[tokio::test]
async fn a_symbol_on_a_crossing_of_two_nets_is_refused() {
    let (_dir, path) = fixture(&sheet(&crossing()));
    let body = assert_refused(&path, gnd(114.3, 105.41), "would_join_nets").await;
    let text = body.to_string();
    assert!(
        text.contains("R1 pin 2") && text.contains("R2 pin 1"),
        "{body}"
    );
}

#[tokio::test]
async fn allow_join_on_a_crossing_writes_the_junction_and_lists_the_merge() {
    let (_dir, path) = fixture(&sheet(&crossing()));
    let result = call(&path, joined(114.3, 105.41)).await;
    assert!(!result.is_error, "{result:?}");
    let body = body(&result);
    assert_eq!(body["joins"][0]["kind"], "merge", "{body}");
    assert_eq!(junctions(&path), [(114.3, 105.41)]);
}

#[tokio::test]
async fn a_hidden_power_pin_of_another_name_is_a_second_name() {
    let items = [part("Dev:U_HIDDEN", "U1", "U", 152.4, 101.6)];
    let (_dir, path) = fixture(&sheet(&items));
    let body = assert_refused(&path, gnd(152.4, 105.41), "would_join_nets").await;
    assert!(body.to_string().contains("VCC"), "{body}");
}

#[tokio::test]
async fn a_net_that_leaves_through_a_sheet_pin_of_another_name_is_refused() {
    let items = [
        sheet_block("VCC_PIC", 165.1, 85.09),
        wire(165.1, 85.09, 152.4, 85.09, "w-pin"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let refused = assert_refused(&path, gnd(158.75, 85.09), "would_join_nets").await;
    assert!(refused.to_string().contains("VCC_PIC"), "{refused}");

    let result = call(&path, joined(158.75, 85.09)).await;
    assert!(!result.is_error, "{result:?}");
    let body = body(&result);
    assert_eq!(body["joins"][0]["kind"], "sheet_pin", "{body}");
}

/// R1 pin 2 and R2 pin 2 share an unnamed net; a GND symbol sits elsewhere.
fn unnamed_net_and_a_gnd_elsewhere() -> Vec<String> {
    vec![
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(101.6, 105.41, 127.0, 105.41, "w-12"),
        part("power:GND", "#PWR01", "GND", 50.8, 50.8),
    ]
}

#[tokio::test]
async fn an_unnamed_pin_net_takes_the_rail_even_with_the_rail_elsewhere() {
    let (_dir, path) = fixture(&sheet(&unnamed_net_and_a_gnd_elsewhere()));
    let result = call(&path, gnd(101.6, 105.41)).await;
    assert!(!result.is_error, "{}", body(&result));
    let body = body(&result);
    assert_eq!(body["joins"], json!([]), "{body}");
    assert_eq!(body["reference"], "#PWR02", "{body}");
    assert_eq!(placed(&path, "power:GND").len(), 2);
}

/// 6a: R1 pin 2 ends on a wire that runs on to R2 pin 2, with no junction,
/// so in KiCad the pin is not on that wire.
fn pin_mid_wire() -> Vec<String> {
    vec![
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(95.25, 105.41, 127.0, 105.41, "w-through"),
    ]
}

#[tokio::test]
async fn a_junction_that_would_join_a_pin_to_a_passing_wire_is_refused() {
    let (_dir, path) = fixture(&sheet(&pin_mid_wire()));
    let refused = assert_refused(&path, gnd(101.6, 105.41), "would_join_nets").await;
    assert!(refused.to_string().contains("R2 pin 2"), "{refused}");

    let result = call(&path, joined(101.6, 105.41)).await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(placed(&path, "power:GND").len(), 1);
    assert_eq!(junctions(&path), [(101.6, 105.41)]);
}

// ─── 6b: placements whose pins nobody can list ───────────────────────────────

#[tokio::test]
async fn an_unresolved_symbol_blocks_the_guard_unless_joins_are_allowed() {
    let items = [part("Missing:X", "U9", "X", 76.2, 76.2)];
    let (_dir, path) = fixture(&sheet(&items));
    let refused = assert_refused(&path, gnd(50.8, 50.8), "plan_blocked").await;
    assert!(refused.to_string().contains("U9"), "{refused}");

    let result = call(&path, joined(50.8, 50.8)).await;
    assert!(!result.is_error, "{result:?}");
    let body = body(&result);
    let warnings = body["warnings"].to_string();
    assert!(warnings.contains("U9"), "{body}");
}

#[tokio::test]
async fn a_resolved_sheet_writes_without_the_unresolved_warning() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 76.2, 76.2)]));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{result:?}");
    let body = body(&result);
    assert!(!body["warnings"].to_string().contains("R1"), "{body}");
}

// ─── 7: the same point twice ─────────────────────────────────────────────────

#[tokio::test]
async fn the_same_point_twice_is_a_no_op() {
    let (_dir, path) = fixture(&sheet(&[]));
    let first = call(&path, gnd(50.8, 50.8)).await;
    assert!(!first.is_error, "{first:?}");
    let first = body(&first);
    assert_eq!(first["written"], true, "{first}");
    assert_eq!(first["already_present"], false, "{first}");
    assert!(
        first["warnings"].to_string().contains("touches nothing"),
        "{first}"
    );
    let after_first = read(&path);

    let second = call(&path, gnd(50.8 + 0.4, 50.8)).await;
    assert!(!second.is_error, "{second:?}");
    let second = body(&second);
    assert_eq!(second["already_present"], true, "{second}");
    assert_eq!(second["written"], false, "{second}");
    assert_eq!(second["reference"], first["reference"], "{second}");
    assert_eq!(second["uuid"], first["uuid"], "{second}");
    assert_eq!(read(&path), after_first, "the second call writes nothing");
}

#[tokio::test]
async fn a_repeated_pwr_flag_is_a_no_op() {
    let (_dir, path) = fixture(&sheet(&[]));
    let flag = json!({ "power_net": "PWR_FLAG", "x": 50.8, "y": 50.8 });
    assert!(!call(&path, flag.clone()).await.is_error);
    let after_first = read(&path);
    let second = call(&path, flag).await;
    assert_eq!(body(&second)["already_present"], true, "{}", body(&second));
    assert_eq!(read(&path), after_first);
}

#[tokio::test]
async fn the_placed_value_names_the_rail_not_the_lib_id() {
    let edited = [part("power:GND", "#PWR01", "SIG", 50.8, 50.8)];
    let (_dir, path) = fixture(&sheet(&edited));
    let refused = assert_refused(&path, gnd(50.8, 50.8), "would_join_nets").await;
    assert!(refused.to_string().contains("SIG"), "{refused}");

    let renamed = [part("power:VCC", "#PWR01", "GND", 50.8, 50.8)];
    let (_dir, path) = fixture(&sheet(&renamed));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert_eq!(body(&result)["already_present"], true, "{result:?}");
}

// ─── 8: one write ────────────────────────────────────────────────────────────

/// R1 pin 2 and R2 pin 2 joined by one wire; (114.3, 105.41) is mid-wire.
fn wired_pair() -> Vec<String> {
    vec![
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(101.6, 105.41, 127.0, 105.41, "w-12"),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn the_mid_wire_junction_lands_in_the_same_write() {
    let (_dir, path) = fixture(&sheet(&wired_pair()));
    fail_next_committed_read(CommittedRead::Junctions, "a second pass ran");
    let result = call(&path, gnd(114.3, 105.41)).await;
    assert!(!result.is_error, "{result:?}");
    assert!(
        crate::tools::committed_read_fault(CommittedRead::Junctions).is_err(),
        "no junction pass re-read the file after the write"
    );
    assert_eq!(
        body(&result)["junctions_added"],
        json!([{"x": 114.3, "y": 105.41}])
    );
    assert_eq!(placed(&path, "power:GND").len(), 1);
    assert_eq!(junctions(&path), [(114.3, 105.41)]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_readback_is_uncertain_and_the_file_holds_both() {
    let (_dir, path) = fixture(&sheet(&wired_pair()));
    fail_next_committed_read(CommittedRead::Reload, "injected post-write failure");
    let result = call(&path, gnd(114.3, 105.41)).await;
    assert_kind(&result, "mutation_outcome_uncertain");
    assert_eq!(body(&result)["outcome"]["status"], "uncertain");
    assert_eq!(placed(&path, "power:GND").len(), 1);
    assert_eq!(junctions(&path), [(114.3, 105.41)]);
}

// ─── 9: the write is revision-checked ────────────────────────────────────────

#[test]
fn a_concurrent_edit_between_read_and_write_is_a_conflict() {
    let (_dir, path) = fixture(&sheet(&wired_pair()));
    let stale = read(&path);
    let external = stale.replace("(paper \"A4\")", "(paper \"A3\")");
    std::fs::write(&path, &external).unwrap();
    let request = PowerRequest::parse(&gnd(114.3, 105.41)).unwrap_or_else(|_| panic!("valid"));
    let error = add_power_symbol(&path, &stale, &request).expect_err("stale bytes must not win");
    assert!(
        matches!(
            error.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error:?}"
    );
    assert_eq!(read(&path), external, "the external edit survives");
}

// ─── 11: escaping ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_name_with_a_quote_and_a_backslash_round_trips() {
    let nopwr = "\t\t(symbol \"power:NOPWR\"";
    let (_dir, path) = fixture(&sheet(&[]).replacen(nopwr, &format!("{ESCAPED_DEF}{nopwr}"), 1));
    let name = "A\"B\\C";
    let result = call(&path, json!({ "power_net": name, "x": 50.8, "y": 50.8 })).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["value"], name);
    let symbols = placed(&path, &format!("power:{name}"));
    assert_eq!(symbols.len(), 1, "{}", read(&path));
    assert_eq!(symbols[0].1, name);
}

// ─── The advertised schema ───────────────────────────────────────────────────

#[test]
fn the_schema_advertises_allow_join() {
    let tool = tool();
    let allow = &tool.input_schema["properties"]["allow_join"];
    assert_eq!(allow["type"], "boolean");
    assert_eq!(allow["default"], false);
}

// ─── kicad-cli as the oracle ─────────────────────────────────────────────────

fn kicad_cli() -> PathBuf {
    crate::kicad_install::find_cli("").expect("installed kicad-cli")
}

/// Each net of the kicad-cli netlist as (name, sorted "REF:PIN" nodes).
pub(super) fn kicad_nets(path: &Path) -> Vec<(String, Vec<String>)> {
    let output = path.with_extension("net");
    let status = std::process::Command::new(kicad_cli())
        .args(["sch", "export", "netlist", "--format", "kicadsexpr", "-o"])
        .arg(&output)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "netlist export of {}", path.display());
    let netlist = konnect_sexp::parse_sexp(&read(&output)).unwrap();
    netlist
        .find("nets")
        .expect("nets section")
        .find_all("net")
        .into_iter()
        .map(|net| {
            let mut nodes: Vec<String> = net
                .find_all("node")
                .into_iter()
                .map(|node| {
                    let reference = node.find_str("ref").unwrap_or_default();
                    format!("{reference}:{}", node.find_str("pin").unwrap_or_default())
                })
                .collect();
            nodes.sort();
            (net.find_str("name").unwrap_or_default().to_owned(), nodes)
        })
        .collect()
}

/// The ERC violation types kicad-cli reports, sorted, without the library
/// table findings an isolated configuration adds.
pub(super) fn kicad_erc_types(path: &Path) -> Vec<String> {
    let output = path.with_extension("erc.json");
    std::process::Command::new(kicad_cli())
        .args(["sch", "erc", "--severity-all", "--format", "json", "-o"])
        .arg(&output)
        .arg(path)
        .status()
        .unwrap();
    let report: Value = serde_json::from_str(&read(&output)).unwrap();
    let mut types: Vec<String> = report["sheets"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|sheet| sheet["violations"].as_array().cloned().unwrap_or_default())
        .filter_map(|violation| violation["type"].as_str().map(str::to_owned))
        .filter(|kind| kind != "lib_symbol_issues")
        .collect();
    types.sort();
    types
}

/// `kicad-cli sch upgrade --force` loads and saves the file; a second run
/// must change nothing.
pub(super) fn kicad_upgrade_is_stable(path: &Path) {
    let copy = path.with_file_name("upgraded.kicad_sch");
    std::fs::copy(path, &copy).unwrap();
    let upgrade = || {
        let status = std::process::Command::new(kicad_cli())
            .args(["sch", "upgrade", "--force"])
            .arg(&copy)
            .status()
            .unwrap();
        assert!(status.success(), "upgrade of {}", copy.display());
        read(&copy)
    };
    let first = upgrade();
    assert_eq!(upgrade(), first, "a second upgrade changes nothing");
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_puts_a_mid_wire_power_symbol_on_the_wire_net() {
    let (_dir, path) = fixture(&sheet(&wired_pair()));
    let erc_before = kicad_erc_types(&path);
    assert!(!call(&path, gnd(114.3, 105.41)).await.is_error);
    let nets = kicad_nets(&path);
    assert!(
        nets.contains(&("GND".to_owned(), vec!["R1:2".into(), "R2:2".into()])),
        "{nets:?}"
    );
    let erc_after = kicad_erc_types(&path);
    let added: Vec<&String> = erc_after
        .iter()
        .filter(|kind| {
            erc_before.iter().filter(|k| k == kind).count()
                < erc_after.iter().filter(|k| k == kind).count()
        })
        .collect();
    assert!(
        added.iter().all(|kind| *kind == "power_pin_not_driven"),
        "before {erc_before:?}, after {erc_after:?}"
    );
    kicad_upgrade_is_stable(&path);
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_names_an_unnamed_pin_net_after_the_rail_elsewhere_on_the_sheet() {
    let (_dir, path) = fixture(&sheet(&unnamed_net_and_a_gnd_elsewhere()));
    assert!(!call(&path, gnd(101.6, 105.41)).await.is_error);
    let nets = kicad_nets(&path);
    assert!(
        nets.contains(&("GND".to_owned(), vec!["R1:2".into(), "R2:2".into()])),
        "{nets:?}"
    );
    kicad_upgrade_is_stable(&path);
}

/// The refused crossing really is a join in KiCad: with `allow_join` the
/// two pins end up on one GND net.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_joins_the_crossing_that_the_guard_refuses() {
    let (_dir, path) = fixture(&sheet(&crossing()));
    let before = kicad_nets(&path);
    assert!(
        !before.iter().any(|(_, nodes)| nodes == &["R1:2", "R2:1"]),
        "{before:?}"
    );
    assert!(!call(&path, joined(114.3, 105.41)).await.is_error);
    let nets = kicad_nets(&path);
    assert!(
        nets.contains(&("GND".to_owned(), vec!["R1:2".into(), "R2:1".into()])),
        "{nets:?}"
    );
}

/// The refused sheet-pin case: the net KiCad names after the sub-sheet would
/// be renamed by the symbol.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_of_a_point_on_a_named_pin_net_carries_the_other_name() {
    let (_dir, path) = fixture(&sheet(&sig_net()));
    let before = kicad_nets(&path);
    assert!(
        before
            .iter()
            .any(|(name, nodes)| name.ends_with("SIG") && nodes == &["R1:1"]),
        "{before:?}"
    );
}
