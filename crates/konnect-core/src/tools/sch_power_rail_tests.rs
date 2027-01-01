//! #37 slice B1: `batch_add_power_symbol` with single symbols. Case numbers
//! refer to slice B's "Tests (Red first)" in
//! `docs/plans/issue-37-power-symbols.md`. Expected endpoints are the pin
//! positions kicad-cli 10.0.8 ERC reports for the fixture
//! (`power_rows_kicad10.README.md`).

use super::rail::{add_rail, RailRequest};
use super::tests::{
    assert_kind, body, ctx, fixture, junctions, kicad_erc_types, kicad_nets,
    kicad_upgrade_is_stable, label, part, read, resistor, sheet, sheet_block, wire,
};
use crate::mcp::protocol::CallToolResult;
use crate::tools::{fail_next_committed_read, CommittedRead, ServerConfig, ToolDef};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOOL: &str = "batch_add_power_symbol";
const FIXTURE: &str = include_str!("../../tests/fixtures/power_rows_kicad10.kicad_sch");

fn kicad_fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("power_rows_kicad10.kicad_sch");
    std::fs::write(&path, FIXTURE).unwrap();
    (dir, path)
}

fn served() -> ToolDef {
    crate::tools::sch_batch::tools()
        .into_iter()
        .find(|tool| tool.name == TOOL)
        .unwrap_or_else(|| panic!("{TOOL} is served"))
}

async fn call(path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    (served().handler)(&args, Arc::new(ctx())).await.unwrap()
}

fn rail(net: &str, pins: &[(&str, &str)]) -> Value {
    let pins: Vec<Value> = pins
        .iter()
        .map(|(reference, pin)| json!({ "reference": reference, "pin_number": pin }))
        .collect();
    json!({ "power_net": net, "pins": pins })
}

async fn wrote(path: &Path, args: Value) -> Value {
    let result = call(path, args).await;
    let body = body(&result);
    assert!(!result.is_error, "{body}");
    assert_eq!(body["outcome"]["status"], "complete", "{body}");
    assert_eq!(body["outcome"]["written"], true, "{body}");
    body
}

/// Refused with `kind`, nothing written, and the failing items as
/// (index, kind).
async fn refused(path: &Path, args: Value, kind: &str) -> (Value, Vec<(u64, String)>) {
    let before = read(path);
    let result = call(path, args).await;
    assert_kind(&result, kind);
    assert_eq!(read(path), before, "a refused call writes nothing");
    let body = body(&result);
    let outcome = &body["outcome"];
    assert_eq!(outcome["status"], "failed", "{body}");
    assert_eq!(outcome["applied"], json!([]), "{body}");
    assert_eq!(outcome["written"], false, "{body}");
    let failures = outcome["failures"]
        .as_array()
        .unwrap()
        .iter()
        .map(|failure| {
            (
                failure["index"].as_u64().unwrap(),
                failure["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    (body, failures)
}

fn failing(items: &[(u64, &str)]) -> Vec<(u64, String)> {
    items.iter().map(|&(i, kind)| (i, kind.into())).collect()
}

/// Every placed `lib_id` symbol as (reference, x, y, rotation), by position.
fn placements(path: &Path, lib_id: &str) -> Vec<(String, f64, f64, f64)> {
    let tree = konnect_sexp::parse_sexp(&read(path)).unwrap();
    konnect_sexp::schematic::extract_symbol_instances(&tree)
        .into_iter()
        .filter(|instance| instance.lib_id == lib_id)
        .map(|i| (i.reference, i.x, i.y, i.rotation))
        .collect()
}

fn points(path: &Path, lib_id: &str) -> Vec<(f64, f64)> {
    placements(path, lib_id)
        .into_iter()
        .map(|(_, x, y, _)| (x, y))
        .collect()
}

fn wire_count(path: &Path) -> usize {
    let tree = konnect_sexp::parse_sexp(&read(path)).unwrap();
    konnect_sexp::schematic::extract_wires(&tree).len()
}

// ─── 1, 3: one symbol per point ──────────────────────────────────────────────

#[tokio::test]
async fn each_pin_gets_its_own_symbol_in_one_write() {
    let (_dir, path) = kicad_fixture();
    let pins = [("C1", "2"), ("C2", "2"), ("C3", "2")];
    let body = wrote(&path, rail("GND", &pins)).await;
    let expected = [
        ("#PWR01".to_owned(), 165.1, 105.41, 0.0),
        ("#PWR02".to_owned(), 172.72, 105.41, 0.0),
        ("#PWR03".to_owned(), 180.34, 105.41, 0.0),
    ];
    assert_eq!(placements(&path, "power:GND"), expected);
    assert_eq!(body["outcome"]["applied"], json!([0, 1, 2]), "{body}");
    assert_eq!(body["power_net"], "GND", "{body}");
    assert_eq!(body["already_connected"], json!([]), "{body}");
    assert_eq!(body["joins"], json!([]), "{body}");
    assert_eq!(body["warnings"], json!([]), "{body}");
    let group = &body["groups"][1];
    assert_eq!(
        group["pins"],
        json!([{ "index": 1, "reference": "C2", "pin_number": "2" }]),
        "{body}"
    );
    assert_eq!(group["kind"], "single", "{body}");
    assert_eq!(group["reference"], "#PWR02", "{body}");
    assert_eq!(group["wires"], json!([]), "{body}");
    assert_eq!(group["junctions"], json!([]), "{body}");
    assert_eq!(group["not_joined_reason"], Value::Null, "{body}");
    assert_eq!(
        (&group["x"], &group["y"], &group["rotation"]),
        (&json!(172.72), &json!(105.41), &json!(0.0)),
        "{body}"
    );
    assert!(
        read(&path).contains(group["uuid"].as_str().unwrap()),
        "{body}"
    );
    assert_eq!(wire_count(&path), 1, "no new wire");
}

#[tokio::test]
async fn the_symbol_extends_away_from_the_part() {
    let (_dir, path) = kicad_fixture();
    wrote(&path, rail("GND", &[("C1", "1"), ("C1", "2")])).await;
    assert_eq!(
        placements(&path, "power:GND"),
        [
            ("#PWR01".to_owned(), 165.1, 97.79, 180.0),
            ("#PWR02".to_owned(), 165.1, 105.41, 0.0),
        ]
    );
}

#[tokio::test]
async fn stacked_pins_share_one_symbol() {
    let (_dir, path) = kicad_fixture();
    let pins = [("U1", "23"), ("U1", "35"), ("U1", "8"), ("U1", "47")];
    let body = wrote(&path, rail("GND", &pins)).await;
    assert_eq!(
        points(&path, "power:GND"),
        [(101.6, 142.24), (104.14, 142.24)]
    );
    let indexes = |group: usize| -> Vec<u64> {
        let pins = body["groups"][group]["pins"].as_array().unwrap();
        pins.iter().map(|p| p["index"].as_u64().unwrap()).collect()
    };
    assert_eq!(indexes(0), [0, 1, 3], "{body}");
    assert_eq!(indexes(1), [2], "{body}");
    assert_eq!(body["outcome"]["applied"], json!([0, 1, 2, 3]), "{body}");
    assert!(body["warnings"].to_string().contains("share"), "{body}");
}

/// Two pins 0.005 mm apart are two points in KiCad's 0.0001 mm units: one
/// symbol would leave the other pin unconnected.
#[tokio::test]
async fn pins_a_few_microns_apart_are_not_stacked() {
    let items = [resistor("R1", 101.6, 101.6), resistor("R2", 101.605, 101.6)];
    let (_dir, path) = fixture(&sheet(&items));
    wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2")])).await;
    assert_eq!(
        points(&path, "power:GND"),
        [(101.6, 105.41), (101.605, 105.41)]
    );
}

/// R1 pin 2 ends mid-span on a wire from R2 pin 2, which the call names too,
/// so the junction that joins them joins two requested pins.
#[tokio::test]
async fn a_pin_mid_wire_on_another_requested_net_gets_its_junction() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(95.25, 105.41, 127.0, 105.41, "w-through"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let body = wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2")])).await;
    assert_eq!(junctions(&path), [(101.6, 105.41)]);
    assert_eq!(
        body["groups"][0]["junctions"],
        json!([{ "x": 101.6, "y": 105.41 }]),
        "{body}"
    );
    assert_eq!(body["groups"][1]["junctions"], json!([]), "{body}");
}

// ─── 3a: pins that existing wiring joins ─────────────────────────────────────

/// Resistors at x = 101.6, 114.3 and 127 whose lower pins a wire each and a
/// bar at y = 110.49 join, without a symbol.
fn surviving_bar() -> Vec<String> {
    let mut items = Vec::new();
    for (n, x) in [101.6, 114.3, 127.0].into_iter().enumerate() {
        items.push(resistor(&format!("R{}", n + 1), x, 101.6));
        items.push(wire(x, 105.41, x, 110.49, &format!("w-stub-{n}")));
    }
    items.push(wire(101.6, 110.49, 127.0, 110.49, "w-bar"));
    items.push(
        "\t(junction (at 114.3 110.49) (diameter 0) (color 0 0 0 0) (uuid \"j-1\"))\n".into(),
    );
    items
}

#[tokio::test]
async fn pins_already_wired_together_get_one_symbol_on_the_middle_pin() {
    let (_dir, path) = fixture(&sheet(&surviving_bar()));
    let wires = wire_count(&path);
    let pins = [("R3", "2"), ("R1", "2"), ("R2", "2")];
    let body = wrote(&path, rail("GND", &pins)).await;
    assert_eq!(points(&path, "power:GND"), [(114.3, 105.41)]);
    assert_eq!(wire_count(&path), wires, "no new wire");
    assert_eq!(junctions(&path), [(114.3, 110.49)], "no new junction");
    let groups = body["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{body}");
    assert_eq!(groups[0]["pins"].as_array().unwrap().len(), 3, "{body}");
    assert_eq!(groups[0]["not_joined_reason"], Value::Null, "{body}");
}

#[tokio::test]
async fn an_even_row_takes_the_first_of_its_two_middle_pins() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(101.6, 105.41, 127.0, 105.41, "w-12"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    wrote(&path, rail("GND", &[("R2", "2"), ("R1", "2")])).await;
    assert_eq!(points(&path, "power:GND"), [(101.6, 105.41)]);
}

// ─── 6: refusals list every item ─────────────────────────────────────────────

/// `Dev:STACK` has pin 1 facing down and pin 2 facing right on one point.
const STACK_DEF: &str = "\t\t(symbol \"Dev:STACK\"\n\
     \t\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"STACK\" (at 0 0 0))\n\
     \t\t\t(symbol \"STACK_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"A\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 0 -3.81 180) (length 1.27) (name \"B\") (number \"2\"))\n\
     \t\t\t)\n\t\t)\n";

/// R1 alone, R2 pin 2 on a local label `SIG`, R3 placed twice, and `U1` with
/// two stacked pins facing different ways.
fn refusal_sheet() -> String {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        label("SIG", 127.0, 105.41, "l-sig"),
        resistor("R3", 152.4, 101.6),
        resistor("R3", 177.8, 101.6).replace("u-R3", "u-R3-copy"),
        part("Dev:STACK", "U1", "STACK", 203.2, 101.6),
    ];
    super::role_tests::sheet_with(STACK_DEF, &items)
}

#[tokio::test]
async fn every_refused_item_is_listed_with_its_own_kind() {
    let (_dir, path) = fixture(&refusal_sheet());
    let pins = [
        ("R1", "2"),
        ("R9", "2"),
        ("R1", "7"),
        ("R3", "2"),
        ("U1", "1"),
        ("U1", "2"),
        ("R2", "2"),
        ("R1", "1"),
        ("u-R1", "1"),
    ];
    let (body, failures) = refused(&path, rail("GND", &pins), "plan_blocked").await;
    assert_eq!(
        failures,
        failing(&[
            (1, "not_found"),
            (2, "not_found"),
            (3, "ambiguous_reference"),
            (4, "plan_blocked"),
            (5, "plan_blocked"),
            (6, "would_join_nets"),
            (7, "plan_blocked"),
            (8, "plan_blocked"),
        ]),
        "{body}"
    );
    assert_eq!(body["outcome"]["requested"], 9, "{body}");
    assert!(body["message"].to_string().contains("pins[6]"), "{body}");
}

#[tokio::test]
async fn one_refused_pin_keeps_the_valid_ones_unwritten() {
    let (_dir, path) = fixture(&refusal_sheet());
    let pins = [("R1", "2"), ("R9", "2")];
    let (body, failures) = refused(&path, rail("GND", &pins), "plan_blocked").await;
    assert_eq!(failures, failing(&[(1, "not_found")]), "{body}");
}

/// Every GND symbol is on one net by name, so the net that carries `SIG`
/// holds all three, but only the pin that is on `SIG` is at fault.
#[tokio::test]
async fn a_pin_on_a_named_net_is_the_only_one_blamed() {
    let (_dir, path) = fixture(&refusal_sheet());
    let pins = [("R1", "1"), ("R2", "2"), ("R1", "2")];
    let (body, failures) = refused(&path, rail("GND", &pins), "would_join_nets").await;
    assert_eq!(failures, failing(&[(1, "would_join_nets")]), "{body}");
    assert_eq!(body["error"]["nets"], json!(["GND", "SIG"]), "{body}");
    assert_eq!(body["error"]["at"], json!([[127.0, 105.41]]), "{body}");
    assert!(body["message"].to_string().contains("allow_join"), "{body}");

    let mut args = rail("GND", &pins);
    args["allow_join"] = json!(true);
    let body = wrote(&path, args).await;
    assert_eq!(body["joins"][0]["kind"], "second_name", "{body}");
    assert_eq!(body["joins"][0]["pins"], json!([1]), "{body}");
    assert_eq!(points(&path, "power:GND").len(), 3);
}

/// R1 pin 2 ends mid-span on a wire to R2 pin 2, which the call does not
/// name.
#[tokio::test]
async fn a_junction_that_reaches_an_unrequested_net_blames_its_pin() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        resistor("R3", 152.4, 101.6),
        wire(95.25, 105.41, 127.0, 105.41, "w-through"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let pins = [("R3", "2"), ("R1", "2")];
    let (body, failures) = refused(&path, rail("GND", &pins), "would_join_nets").await;
    assert_eq!(failures, failing(&[(1, "would_join_nets")]), "{body}");
    assert!(body.to_string().contains("R2 pin 2"), "{body}");
}

/// A wire from R1 pin 2 leaves the sheet through sheet pin `VCC_PIC`.
#[tokio::test]
async fn a_pin_whose_net_leaves_through_another_sheet_pin_is_blamed() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 76.2, 101.6),
        wire(101.6, 105.41, 165.1, 105.41, "w-pin"),
        sheet_block("VCC_PIC", 165.1, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let pins = [("R2", "2"), ("R1", "2")];
    let (body, failures) = refused(&path, rail("GND", &pins), "would_join_nets").await;
    assert_eq!(failures, failing(&[(1, "would_join_nets")]), "{body}");
    assert!(body.to_string().contains("VCC_PIC"), "{body}");
}

/// The unnamed net of R1 and R2 is called `Net-(R1-Pad2)`, which is no name
/// the rail conflicts with.
#[tokio::test]
async fn a_pin_on_an_unnamed_wired_net_is_not_blamed_for_another_name() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(101.6, 105.41, 127.0, 105.41, "w-12"),
        resistor("R3", 152.4, 101.6),
        label("SIG", 152.4, 105.41, "l-sig"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let pins = [("R1", "2"), ("R3", "2")];
    let (body, failures) = refused(&path, rail("GND", &pins), "would_join_nets").await;
    assert_eq!(failures, failing(&[(1, "would_join_nets")]), "{body}");
}

/// The sheet's GND net already leaves through sheet pin `RETURN`, so every
/// new GND symbol joins it. R2 also reaches sheet pin `OUT`.
#[tokio::test]
async fn a_conflict_on_the_rail_itself_blames_every_pin() {
    let items = [
        label("GND", 101.6, 50.8, "l-gnd"),
        wire(101.6, 50.8, 165.1, 50.8, "w-return"),
        sheet_block("RETURN", 165.1, 50.8),
        resistor("R1", 76.2, 101.6),
        resistor("R2", 101.6, 101.6),
        wire(101.6, 105.41, 165.1, 105.41, "w-out"),
        sheet_block("OUT", 165.1, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let pins = [("R1", "2"), ("R2", "2")];
    let (body, failures) = refused(&path, rail("GND", &pins), "would_join_nets").await;
    assert_eq!(
        failures,
        failing(&[(0, "would_join_nets"), (1, "would_join_nets")]),
        "{body}"
    );
}

/// A flag names no net, so a junction that joins two requested pins is not
/// what the call asked for.
#[tokio::test]
async fn a_flag_whose_junction_joins_two_requested_pins_is_refused() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(95.25, 105.41, 127.0, 105.41, "w-through"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("PWR_FLAG", &[("R1", "2"), ("R2", "2")]);
    refused(&path, args, "would_join_nets").await;
}

#[tokio::test]
async fn an_unresolved_symbol_blocks_the_call_unless_joins_are_allowed() {
    let items = [
        resistor("R1", 101.6, 101.6),
        part("Missing:X", "U9", "X", 76.2, 76.2),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("GND", &[("R1", "2")]);
    let (body, failures) = refused(&path, args.clone(), "plan_blocked").await;
    assert!(failures.is_empty(), "{body}");
    assert!(body.to_string().contains("U9"), "{body}");

    let mut args = args;
    args["allow_join"] = json!(true);
    let body = wrote(&path, args).await;
    assert!(body["warnings"].to_string().contains("U9"), "{body}");
}

#[tokio::test]
async fn a_rail_without_a_power_symbol_is_refused() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let args = rail("NOPWR", &[("R1", "2")]);
    let (body, _) = refused(&path, args, "invalid_argument").await;
    assert_eq!(body["error"]["field"], "power_net", "{body}");
    let args = rail("NO_SUCH_RAIL_zq9", &[("R1", "2")]);
    let (body, _) = refused(&path, args, "batch_failed").await;
    assert!(
        body["message"].to_string().contains("NO_SUCH_RAIL_zq9"),
        "{body}"
    );
}

/// The writer stores six decimals, and 100.0000499 becomes 100.00005, which
/// KiCad loads one unit further right: the pin would leave the new symbol.
#[tokio::test]
async fn a_rewrite_that_moves_a_target_pin_is_refused() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 100.0000499, 101.6)]));
    let args = rail("GND", &[("R1", "2")]);
    let (body, failures) = refused(&path, args, "plan_blocked").await;
    assert_eq!(failures, failing(&[(0, "plan_blocked")]), "{body}");
}

/// The same move on a pin the call skips as already connected: placing R2's
/// symbol would rewrite R1 off the GND symbol it is on.
#[tokio::test]
async fn a_rewrite_that_moves_a_connected_pin_is_refused() {
    let items = [
        resistor("R1", 100.0000499, 101.6),
        part("power:GND", "#PWR01", "GND", 100.0, 105.41),
        resistor("R2", 127.0, 101.6),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("GND", &[("R1", "2"), ("R2", "2")]);
    let (body, failures) = refused(&path, args, "plan_blocked").await;
    assert_eq!(failures, failing(&[(0, "plan_blocked")]), "{body}");
}

/// Neither pin moves here, but the wire's end does, past R2 pin 2, which is
/// then mid-wire without a junction.
#[tokio::test]
async fn a_rewrite_that_moves_a_shared_wire_off_a_pin_is_refused() {
    let items = [
        resistor("R1", 90.0, 101.6),
        resistor("R2", 100.0, 101.6),
        wire(90.0, 105.41, 100.0000499, 105.41, "w-12"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("GND", &[("R1", "2"), ("R2", "2")]);
    let (body, failures) = refused(&path, args, "plan_blocked").await;
    assert_eq!(failures, failing(&[(1, "plan_blocked")]), "{body}");
}

#[tokio::test]
async fn a_pin_named_many_times_gets_one_reason_per_item() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let args = rail("GND", &[("R1", "2"); 20]);
    let (body, failures) = refused(&path, args, "plan_blocked").await;
    assert_eq!(failures.len(), 20, "{body}");
    assert_eq!(
        body["error"]["reasons"].as_array().unwrap().len(),
        20,
        "{body}"
    );
}

// ─── 7: the same call twice ──────────────────────────────────────────────────

#[tokio::test]
async fn the_same_call_twice_writes_once() {
    let (_dir, path) = kicad_fixture();
    let args = rail("GND", &[("U1", "23"), ("U1", "35"), ("C1", "2")]);
    let first = wrote(&path, args.clone()).await;
    let after_first = read(&path);

    let result = call(&path, args).await;
    let second = body(&result);
    assert!(!result.is_error, "{second}");
    assert_eq!(read(&path), after_first);
    assert_eq!(second["outcome"]["status"], "complete", "{second}");
    assert_eq!(second["outcome"]["applied"], json!([0, 1, 2]), "{second}");
    assert_eq!(second["outcome"]["written"], false, "{second}");
    assert_eq!(second["groups"], json!([]), "{second}");
    // KiCad joins every GND symbol on the sheet by name, so the first one
    // stands for the net of each pin.
    assert_eq!(
        second["already_connected"][2],
        json!({
            "index": 2, "reference": "C1", "pin_number": "2",
            "existing_reference": first["groups"][0]["reference"],
            "existing_uuid": first["groups"][0]["uuid"],
        }),
        "{second}"
    );
}

#[tokio::test]
async fn a_second_call_restores_only_the_missing_symbol() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        part("power:GND", "#PWR01", "GND", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let body = wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2")])).await;
    assert_eq!(
        points(&path, "power:GND"),
        [(101.6, 105.41), (127.0, 105.41)]
    );
    assert_eq!(body["outcome"]["applied"], json!([0, 1]), "{body}");
    assert_eq!(body["already_connected"][0]["index"], 0, "{body}");
    assert_eq!(
        body["already_connected"][0]["existing_reference"], "#PWR01",
        "{body}"
    );
    assert_eq!(body["groups"][0]["reference"], "#PWR02", "{body}");
}

/// 7b: `power:GND` with Value `SIG` names the net `SIG`.
#[tokio::test]
async fn the_placed_value_decides_whether_a_pin_is_on_the_rail() {
    let items = [
        resistor("R1", 101.6, 101.6),
        part("power:GND", "#PWR01", "SIG", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("GND", &[("R1", "2")]);
    let (body, failures) = refused(&path, args, "would_join_nets").await;
    assert_eq!(failures, failing(&[(0, "would_join_nets")]), "{body}");
    assert!(body.to_string().contains("SIG"), "{body}");
}

// ─── 8: uncertain readback, revision race, escaping ──────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn a_failed_readback_is_uncertain() {
    let (_dir, path) = kicad_fixture();
    fail_next_committed_read(CommittedRead::Reload, "injected post-write failure");
    let result = call(&path, rail("GND", &[("C1", "2"), ("C2", "2")])).await;
    assert_kind(&result, "mutation_outcome_uncertain");
    let body = body(&result);
    assert_eq!(body["outcome"]["status"], "uncertain", "{body}");
    assert_eq!(body["outcome"]["applied"], json!([]), "{body}");
    assert_eq!(points(&path, "power:GND").len(), 2);
}

#[test]
fn a_concurrent_edit_between_read_and_write_is_a_conflict() {
    let (_dir, path) = kicad_fixture();
    let external = FIXTURE.replace("(paper \"A4\")", "(paper \"A3\")");
    std::fs::write(&path, &external).unwrap();
    let request = RailRequest::parse(&rail("GND", &[("C1", "2")]))
        .unwrap_or_else(|_| panic!("a valid request"));
    let error = add_rail(&path, FIXTURE, &request).expect_err("stale bytes must not win");
    assert!(
        matches!(
            error.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error:?}"
    );
    assert_eq!(read(&path), external, "the external edit survives");
}

#[tokio::test]
async fn a_name_with_a_quote_and_a_backslash_round_trips() {
    const DEF: &str = "\t\t(symbol \"power:A\\\"B\\\\C\" (power)\n\
         \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
         \t\t\t(property \"Value\" \"A\\\"B\\\\C\" (at 0 0 0))\n\
         \t\t\t(symbol \"A_0_1\" (pin power_in line (at 0 0 90) (length 0) hide (name \"A\") (number \"1\")))\n\
         \t\t)\n";
    let items = [resistor("R1", 101.6, 101.6)];
    let (_dir, path) = fixture(&super::role_tests::sheet_with(DEF, &items));
    let name = "A\"B\\C";
    wrote(&path, rail(name, &[("R1", "1")])).await;
    let tree = konnect_sexp::parse_sexp(&read(&path)).unwrap();
    let values: Vec<String> = konnect_sexp::schematic::extract_symbol_instances(&tree)
        .into_iter()
        .filter(|instance| instance.lib_id == format!("power:{name}"))
        .map(|instance| instance.value)
        .collect();
    assert_eq!(values, [name]);
}

// ─── 6, 9: malformed calls and the advertised schema ─────────────────────────

#[tokio::test]
async fn every_malformed_item_is_listed() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let args = json!({ "power_net": "GND", "pins": [
        { "reference": "R1", "pin_number": "2" },
        { "reference": "R1" },
        { "reference": "R1", "pin_number": 2 },
        { "reference": " ", "pin_number": "2" },
        { "reference": "R1", "pin_number": "1", "direction": "up" },
        "R1.1",
    ]});
    let (body, failures) = refused(&path, args, "invalid_argument").await;
    let expected: Vec<(u64, &str)> = (1..6).map(|index| (index, "invalid_item")).collect();
    assert_eq!(failures, failing(&expected), "{body}");
    assert_eq!(body["error"]["field"], "pins[1].pin_number", "{body}");
    assert_eq!(body["outcome"]["requested"], 6, "{body}");
}

#[tokio::test]
async fn a_malformed_call_names_its_field() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let pin = json!([{ "reference": "R1", "pin_number": "2" }]);
    let cases = [
        (json!({ "power_net": "GND" }), "pins"),
        (json!({ "power_net": "GND", "pins": [] }), "pins"),
        (json!({ "power_net": "GND", "pins": "R1.2" }), "pins"),
        (json!({ "power_net": " GND", "pins": pin }), "power_net"),
        (json!({ "power_net": "G\nND", "pins": pin }), "power_net"),
        (json!({ "pins": pin }), "power_net"),
        (
            json!({ "power_net": "GND", "pins": pin, "allow_join": "yes" }),
            "allow_join",
        ),
    ];
    for (args, field) in cases {
        let before = read(&path);
        let result = call(&path, args.clone()).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], field, "{args}");
        assert_eq!(read(&path), before);
    }
}

#[tokio::test]
async fn a_document_that_is_not_a_schematic_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let args = rail("GND", &[("R1", "2")]);
    for (name, content) in [
        ("p.kicad_pcb", sheet(&[])),
        ("p.kicad_sch", "(kicad_pcb (version 20241229))\n".to_owned()),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, &content).unwrap();
        let result = call(&path, args.clone()).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], "schematic", "{name}");
        assert_eq!(read(&path), content);
    }
}

/// Bars, and so `max_gap` and `stub_length`, come with slice B2.
#[test]
fn the_schema_advertises_only_what_b1_does() {
    let tool = served();
    let schema = &tool.input_schema;
    assert_eq!(
        schema["required"],
        json!(["schematic", "power_net", "pins"])
    );
    let properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    let mut names: Vec<&str> = properties.iter().map(|name| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["allow_join", "pins", "power_net", "schematic"]);
    assert_eq!(schema["properties"]["allow_join"]["default"], false);
    assert_eq!(schema["properties"]["pins"]["minItems"], 1);
    let item = &schema["properties"]["pins"]["items"];
    assert_eq!(item["additionalProperties"], false);
    assert_eq!(item["required"], json!(["reference", "pin_number"]));
}

/// 1: through the served dispatch, once `sch_batch` is loaded.
#[tokio::test]
async fn the_served_dispatch_takes_a_rail() {
    let (_dir, path) = kicad_fixture();
    let handler = crate::mcp::handler::McpHandler::new(ServerConfig {
        kicad_cli: String::new(),
        kicad_binary: String::new(),
        ipc_address: String::new(),
        project_dir: None,
        jlcpcb_db_path: None,
        auto_load_toolsets: true,
        eager_toolsets: false,
    })
    .await
    .unwrap();
    let mut args = rail("GND", &[("C1", "2")]);
    args["schematic"] = json!(path.display().to_string());
    let result = handler
        .handle_message(json!({"jsonrpc": "2.0", "id": 37, "method": "tools/call",
            "params": {"name": TOOL, "arguments": args}}))
        .await
        .unwrap()
        .result
        .unwrap();
    assert_ne!(result["isError"], true, "{result}");
    assert_eq!(points(&path, "power:GND"), [(165.1, 105.41)]);
}

// ─── kicad-cli as the oracle ─────────────────────────────────────────────────

fn on_net(nets: &[(String, Vec<String>)], name: &str) -> Vec<String> {
    nets.iter()
        .find(|(net, _)| net == name)
        .map(|(_, nodes)| nodes.clone())
        .unwrap_or_default()
}

/// Every requested pin on its rail in KiCad's own netlist, with the stacked
/// pins behind one symbol. ERC adds nothing but undriven rails, and a resave
/// by kicad-cli is stable.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_puts_every_requested_pin_on_its_rail() {
    let (_dir, path) = kicad_fixture();
    let erc_before = kicad_erc_types(&path);
    let gnd = [
        ("U1", "23"),
        ("U1", "35"),
        ("U1", "47"),
        ("U1", "8"),
        ("C1", "2"),
        ("C2", "2"),
        ("C3", "2"),
    ];
    wrote(&path, rail("GND", &gnd)).await;
    wrote(&path, rail("VCC", &[("C1", "1"), ("C2", "1")])).await;
    let nets = kicad_nets(&path);
    assert_eq!(
        on_net(&nets, "GND"),
        ["C1:2", "C2:2", "C3:2", "U1:23", "U1:35", "U1:47", "U1:8"],
        "{nets:?}"
    );
    assert_eq!(on_net(&nets, "VCC"), ["C1:1", "C2:1"], "{nets:?}");
    let erc_after = kicad_erc_types(&path);
    let count = |types: &[String], kind: &str| types.iter().filter(|k| *k == kind).count();
    for kind in &erc_after {
        assert!(
            kind == "power_pin_not_driven" || count(&erc_after, kind) <= count(&erc_before, kind),
            "{kind}: before {erc_before:?}, after {erc_after:?}"
        );
    }
    assert_eq!(
        count(&erc_before, "pin_not_connected") - count(&erc_after, "pin_not_connected"),
        7,
        "the stacked pins were reported once: {erc_after:?}"
    );
    kicad_upgrade_is_stable(&path);
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_puts_a_surviving_bar_back_on_its_rail() {
    let (_dir, path) = fixture(&sheet(&surviving_bar()));
    wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2"), ("R3", "2")])).await;
    let nets = kicad_nets(&path);
    assert_eq!(on_net(&nets, "GND"), ["R1:2", "R2:2", "R3:2"], "{nets:?}");
    kicad_upgrade_is_stable(&path);
}

/// The pins 0.005 mm apart: one symbol would have left R2 pin 2 off GND.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_keeps_pins_a_few_microns_apart_on_separate_points() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 101.605, 101.6),
        part("power:GND", "#PWR01", "GND", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    assert_eq!(on_net(&kicad_nets(&path), "GND"), ["R1:2"]);
    wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2")])).await;
    assert_eq!(on_net(&kicad_nets(&path), "GND"), ["R1:2", "R2:2"]);
}
