//! #37 slice A2: `add_power_symbol` on a named pin. Case numbers refer to
//! "Tests (Red first)" in `docs/plans/issue-37-power-symbols.md`. Expected
//! endpoints are the pin positions kicad-cli 10.0.8 ERC reports for the
//! fixture (`power_on_pin_kicad10.README.md`).

use super::anchor::{rotation_for, BODY_DIRECTIONS};
use super::role_tests::{sheet_with, OFFSET_DEF};
use super::tests::{
    assert_refused, body, call, fixture, junctions, kicad_erc_types, kicad_nets,
    kicad_upgrade_is_stable, label, part, placed, read, resistor, sheet, wire,
};
use super::tool;
use crate::tools::ServerConfig;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const FIXTURE: &str = include_str!("../../tests/fixtures/power_on_pin_kicad10.kicad_sch");

fn kicad_fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("power_on_pin_kicad10.kicad_sch");
    std::fs::write(&path, FIXTURE).unwrap();
    (dir, path)
}

fn on_pin(net: &str, reference: &str, pin: &str) -> Value {
    json!({ "power_net": net, "reference": reference, "pin_number": pin })
}

/// Every placed `lib_id` symbol as (x, y, rotation).
fn placements(path: &Path, lib_id: &str) -> Vec<(f64, f64, f64)> {
    let tree = konnect_sexp::parse_sexp(&read(path)).unwrap();
    konnect_sexp::schematic::extract_symbol_instances(&tree)
        .into_iter()
        .filter(|instance| instance.lib_id == lib_id)
        .map(|instance| (instance.x, instance.y, instance.rotation))
        .collect()
}

// ─── 2, 3, 4: where the symbol lands and which way it faces ──────────────────

/// (net, reference, pin, endpoint, rotation): pins facing each way, a
/// mirrored resistor (R3), the power unit of a dual op-amp placed apart from
/// its first unit (U1 pins 4 and 8), and an off-grid pin (R4 pin 1).
type OnPin = (&'static str, &'static str, &'static str, (f64, f64), f64);
const ON_PINS: [OnPin; 9] = [
    ("VCC", "R1", "1", (101.6, 72.39), 0.0),
    ("GND", "R1", "2", (101.6, 80.01), 0.0),
    ("GND", "R2", "1", (123.19, 76.2), 270.0),
    ("VCC", "R2", "2", (130.81, 76.2), 270.0),
    ("-12V", "R3", "1", (156.21, 76.2), 270.0),
    ("-12V", "R3", "2", (148.59, 76.2), 90.0),
    ("VCC", "U1", "8", (124.46, 106.68), 0.0),
    ("GND", "U1", "4", (124.46, 121.92), 0.0),
    ("VCC", "R4", "1", (149.352, 84.328), 0.0),
];

#[tokio::test]
async fn a_pin_anchor_puts_the_symbol_on_the_endpoint_facing_away_from_the_part() {
    for (net, reference, pin, (x, y), rotation) in ON_PINS {
        let (_dir, path) = kicad_fixture();
        let result = call(&path, on_pin(net, reference, pin)).await;
        assert!(!result.is_error, "{reference}.{pin}: {}", body(&result));
        assert_eq!(
            placements(&path, &format!("power:{net}")),
            [(x, y, rotation)],
            "{reference}.{pin}"
        );
        let body = body(&result);
        assert_eq!(body["written"], true, "{body}");
        assert_eq!(body["already_connected"], false, "{body}");
        assert_eq!(body["joins"], json!([]), "{body}");
        assert_eq!(body["anchor"]["reference"], reference, "{body}");
        assert_eq!(body["anchor"]["pin_number"], pin, "{body}");
    }
}

#[tokio::test]
async fn auto_names_the_direction_it_resolved() {
    let (_dir, path) = kicad_fixture();
    let result = body(&call(&path, on_pin("GND", "R2", "1")).await);
    assert_eq!(result["anchor"]["direction"], "left", "{result}");
}

/// Q10: `auto` points a ground away from the part too, so on an up-facing
/// pin it hangs upside down rather than over the part's body.
#[tokio::test]
async fn a_ground_on_an_up_facing_pin_is_inverted() {
    let (_dir, path) = kicad_fixture();
    assert!(!call(&path, on_pin("GND", "U1", "8")).await.is_error);
    assert_eq!(placements(&path, "power:GND"), [(124.46, 106.68, 180.0)]);
}

#[tokio::test]
async fn a_named_direction_turns_the_body_that_way() {
    let (_dir, path) = kicad_fixture();
    let mut args = on_pin("GND", "R1", "2");
    args["direction"] = json!("right");
    let result = body(&call(&path, args).await);
    assert_eq!(result["anchor"]["direction"], "right", "{result}");
    assert_eq!(placements(&path, "power:GND"), [(101.6, 80.01, 90.0)]);
}

#[tokio::test]
async fn a_point_call_on_the_off_grid_pin_is_still_snapped() {
    let (_dir, path) = kicad_fixture();
    let result = call(
        &path,
        json!({ "power_net": "VCC", "x": 149.352, "y": 84.328 }),
    )
    .await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(placements(&path, "power:VCC"), [(149.86, 83.82, 0.0)]);
    assert_eq!(body(&result)["anchor"], Value::Null);
}

#[tokio::test]
async fn an_ambiguous_reference_writes_nothing() {
    let twice = [
        resistor("R1", 101.6, 101.6),
        resistor("R1", 127.0, 101.6).replace("u-R1", "u-R1-copy"),
    ];
    let (_dir, path) = fixture(&sheet(&twice));
    let body = assert_refused(&path, on_pin("GND", "R1", "2"), "ambiguous_reference").await;
    assert!(body.to_string().contains("u-R1-copy"), "{body}");
}

#[tokio::test]
async fn a_missing_part_or_pin_writes_nothing() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let body = assert_refused(&path, on_pin("GND", "R9", "2"), "invalid_argument").await;
    assert!(body.to_string().contains("reference"), "{body}");
    let body = assert_refused(&path, on_pin("GND", "R1", "7"), "invalid_argument").await;
    assert!(body.to_string().contains("pin_number"), "{body}");
}

#[tokio::test]
async fn a_placement_uuid_names_the_part() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let result = call(&path, on_pin("GND", "u-R1", "2")).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(placements(&path, "power:GND"), [(101.6, 105.41, 0.0)]);
}

// ─── 5: one anchor per call ──────────────────────────────────────────────────

#[tokio::test]
async fn each_malformed_anchor_names_its_field() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let cases = [
        (
            json!({ "power_net": "GND", "x": 50.8, "y": 50.8, "reference": "R1", "pin_number": "2" }),
            "reference",
        ),
        (json!({ "power_net": "GND" }), "x"),
        (json!({ "power_net": "GND", "x": 50.8 }), "y"),
        (json!({ "power_net": "GND", "y": 50.8 }), "x"),
        (
            json!({ "power_net": "GND", "reference": "R1" }),
            "pin_number",
        ),
        (
            json!({ "power_net": "GND", "pin_number": "2" }),
            "reference",
        ),
        (
            json!({ "power_net": "GND", "reference": "R1", "pin_number": "2", "rotation": 90 }),
            "rotation",
        ),
        (
            json!({ "power_net": "GND", "x": 50.8, "y": 50.8, "direction": "up" }),
            "direction",
        ),
        (
            json!({ "power_net": "GND", "reference": "R1", "pin_number": "2", "direction": "sideways" }),
            "direction",
        ),
        (
            json!({ "power_net": "GND", "reference": "R1", "pin_number": 2 }),
            "pin_number",
        ),
        (
            json!({ "power_net": "GND", "reference": " ", "pin_number": "2" }),
            "reference",
        ),
    ];
    for (args, field) in cases {
        let body = assert_refused(&path, args.clone(), "invalid_argument").await;
        assert_eq!(body["error"]["field"], field, "{args}: {body}");
    }
}

// ─── 6, 6a: the guard keys the requested group on the pin ────────────────────

#[tokio::test]
async fn a_pin_on_a_named_net_is_refused() {
    let items = [
        resistor("R1", 101.6, 101.6),
        wire(101.6, 97.79, 101.6, 90.17, "w-sig"),
        label("SIG", 101.6, 90.17, "l-sig"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let body = assert_refused(&path, on_pin("GND", "R1", "1"), "would_join_nets").await;
    assert!(body.to_string().contains("SIG"), "{body}");
}

/// 6a as written: R1 pin 2 ends mid-span on a wire to R2 pin 2, with no
/// junction, so in KiCad the pin is not on that wire.
#[tokio::test]
async fn a_junction_that_would_join_the_pin_to_a_passing_wire_is_refused() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(95.25, 105.41, 127.0, 105.41, "w-through"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let refused = assert_refused(&path, on_pin("GND", "R1", "2"), "would_join_nets").await;
    assert!(refused.to_string().contains("R2 pin 2"), "{refused}");

    let mut args = on_pin("GND", "R1", "2");
    args["allow_join"] = json!(true);
    let result = call(&path, args).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["joins"][0]["kind"], "merge");
    assert_eq!(placed(&path, "power:GND").len(), 1);
    assert_eq!(junctions(&path), [(101.6, 105.41)]);
}

/// R1 pin 2 already carries a local `GND` label on a stub, and a wire to R2
/// pin 2 passes through its endpoint with no junction. A point call there
/// lets one foreign group through as the net it points at; a pin call names
/// R1 pin 2's net, so R2's net is foreign.
#[tokio::test]
async fn only_the_named_pin_group_is_requested() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(101.6, 105.41, 101.6, 110.49, "w-stub"),
        label("GND", 101.6, 110.49, "l-gnd"),
        wire(95.25, 105.41, 127.0, 105.41, "w-through"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let refused = assert_refused(&path, on_pin("GND", "R1", "2"), "would_join_nets").await;
    assert!(refused.to_string().contains("R2 pin 2"), "{refused}");
}

#[tokio::test]
async fn a_pin_on_an_unnamed_net_takes_the_rail_elsewhere_on_the_sheet() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 127.0, 101.6),
        wire(101.6, 105.41, 127.0, 105.41, "w-12"),
        part("power:GND", "#PWR01", "GND", 50.8, 50.8),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let result = call(&path, on_pin("GND", "R1", "2")).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["joins"], json!([]));
}

#[tokio::test]
async fn a_hidden_target_pin_is_written_with_a_warning() {
    let items = [part("Dev:U_HIDDEN", "U1", "U", 152.4, 101.6)];
    let (_dir, path) = fixture(&sheet(&items));
    let result = call(&path, on_pin("VCC", "U1", "2")).await;
    assert!(!result.is_error, "{}", body(&result));
    let body = body(&result);
    assert!(body["warnings"].to_string().contains("hidden"), "{body}");
    assert_eq!(placements(&path, "power:VCC"), [(152.4, 105.41, 180.0)]);
}

// ─── 7, 7a: a pin already on the rail ────────────────────────────────────────

#[tokio::test]
async fn the_same_pin_twice_is_already_connected() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    let first = body(&call(&path, on_pin("GND", "R1", "2")).await);
    assert_eq!(first["written"], true, "{first}");
    let after_first = read(&path);
    let second = call(&path, on_pin("GND", "R1", "2")).await;
    assert!(!second.is_error, "{}", body(&second));
    let second = body(&second);
    assert_eq!(second["already_connected"], true, "{second}");
    assert_eq!(second["written"], false, "{second}");
    assert_eq!(second["reference"], first["reference"], "{second}");
    assert_eq!(second["uuid"], first["uuid"], "{second}");
    assert_eq!(read(&path), after_first);
}

#[tokio::test]
async fn a_pin_wired_to_the_rail_is_already_connected() {
    let items = [
        resistor("R1", 101.6, 101.6),
        wire(101.6, 105.41, 101.6, 110.49, "w-down"),
        part("power:GND", "#PWR07", "GND", 101.6, 110.49),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let before = read(&path);
    let result = body(&call(&path, on_pin("GND", "R1", "2")).await);
    assert_eq!(result["already_connected"], true, "{result}");
    assert_eq!(result["reference"], "#PWR07", "{result}");
    assert_eq!(
        (result["x"].clone(), result["y"].clone()),
        (json!(101.6), json!(110.49))
    );
    assert_eq!(read(&path), before);
}

/// KiCad joins same-named points on a sheet, so a local `GND` label on the
/// pin and a GND symbol elsewhere already put the pin on GND.
#[tokio::test]
async fn a_pin_on_the_rail_by_name_is_already_connected() {
    let items = [
        resistor("R1", 101.6, 101.6),
        label("GND", 101.6, 105.41, "l-gnd"),
        part("power:GND", "#PWR03", "GND", 50.8, 50.8),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let result = body(&call(&path, on_pin("GND", "R1", "2")).await);
    assert_eq!(result["already_connected"], true, "{result}");
    assert_eq!(result["reference"], "#PWR03", "{result}");
}

#[tokio::test]
async fn a_repeated_pwr_flag_on_a_pin_is_already_connected() {
    let (_dir, path) = fixture(&sheet(&[resistor("R1", 101.6, 101.6)]));
    assert!(!call(&path, on_pin("PWR_FLAG", "R1", "2")).await.is_error);
    let after_first = read(&path);
    let second = body(&call(&path, on_pin("PWR_FLAG", "R1", "2")).await);
    assert_eq!(second["already_connected"], true, "{second}");
    assert_eq!(read(&path), after_first);
}

#[tokio::test]
async fn the_placed_value_decides_whether_the_pin_is_on_the_rail() {
    let edited = [
        resistor("R1", 101.6, 101.6),
        part("power:GND", "#PWR01", "SIG", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&edited));
    let refused = assert_refused(&path, on_pin("GND", "R1", "2"), "would_join_nets").await;
    assert!(refused.to_string().contains("SIG"), "{refused}");

    let renamed = [
        resistor("R1", 101.6, 101.6),
        part("power:VCC", "#PWR01", "GND", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&renamed));
    let result = body(&call(&path, on_pin("GND", "R1", "2")).await);
    assert_eq!(result["already_connected"], true, "{result}");
}

/// A flag names no net, so one whose Value reads `GND` leaves the pin off
/// the GND rail.
#[tokio::test]
async fn a_flag_whose_value_reads_the_rail_does_not_connect_the_pin() {
    let items = [
        resistor("R1", 101.6, 101.6),
        part("power:PWR_FLAG", "#FLG01", "GND", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let result = body(&call(&path, on_pin("GND", "R1", "2")).await);
    assert_eq!(result["written"], true, "{result}");
    assert_eq!(placed(&path, "power:GND").len(), 1);
}

// ─── Fix round 1: body style, coordinate range, KiCad units ─────────────────

/// `Dev:DS`: body style 1 has pin 1 hidden above the origin and pin 3 on the
/// right; body style 2 has only pin 1, visible, below the origin.
const BODY_STYLES_DEF: &str = "\t\t(symbol \"Dev:DS\"\n\
     \t\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"DS\" (at 0 0 0))\n\
     \t\t\t(symbol \"DS_1_1\"\n\
     \t\t\t\t(pin passive line (at 0 3.81 270) (length 1.27) hide (name \"A\") (number \"1\"))\n\
     \t\t\t\t(pin passive line (at 2.54 0 180) (length 1.27) (name \"B\") (number \"3\"))\n\
     \t\t\t)\n\
     \t\t\t(symbol \"DS_1_2\"\n\
     \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"A\") (number \"1\"))\n\
     \t\t\t)\n\t\t)\n";

/// `Dev:DS` placed at (152.4, 101.6) with body style 2.
fn second_body_style() -> (tempfile::TempDir, PathBuf) {
    let placed = part("Dev:DS", "U1", "DS", 152.4, 101.6).replacen(
        "(unit 1) (uuid",
        "(unit 1) (body_style 2) (uuid",
        1,
    );
    fixture(&sheet_with(BODY_STYLES_DEF, &[placed]))
}

#[tokio::test]
async fn a_pin_anchor_takes_the_pin_of_the_placed_body_style() {
    let (_dir, path) = second_body_style();
    let result = call(&path, on_pin("GND", "U1", "1")).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(placements(&path, "power:GND"), [(152.4, 105.41, 0.0)]);
}

#[tokio::test]
async fn a_pin_hidden_only_in_another_body_style_gets_no_hidden_warning() {
    let (_dir, path) = second_body_style();
    let result = body(&call(&path, on_pin("VCC", "U1", "1")).await);
    assert_eq!(result["written"], true, "{result}");
    assert!(
        !result["warnings"].to_string().contains("hidden"),
        "{result}"
    );
}

#[tokio::test]
async fn a_pin_only_in_another_body_style_is_refused() {
    let (_dir, path) = second_body_style();
    let body = assert_refused(&path, on_pin("GND", "U1", "3"), "invalid_argument").await;
    assert_eq!(body["error"]["field"], "pin_number", "{body}");
}

/// `power:OFF` has its pin 2.54 mm above the origin, so on a pin at
/// y = 151847 (inside the range) its origin would be at y = 151849.54,
/// which KiCad clamps, pulling the pin off its target.
#[tokio::test]
async fn an_origin_past_the_coordinate_range_is_refused() {
    let (_dir, path) = fixture(&sheet_with(
        OFFSET_DEF,
        &[resistor("R1", 101.6, 151_843.19)],
    ));
    let body = assert_refused(&path, on_pin("OFF", "R1", "2"), "invalid_argument").await;
    assert!(body.to_string().contains("151849.54"), "{body}");
}

/// `Dev:Q` has pin 1 at x = 2.54004 and is placed at x = 100.00004. KiCad
/// reads each in 0.0001 mm units, 2.54 and 100, so the pin is at 102.54, not
/// at the 102.5401 the summed value rounds to.
const SUB_UNIT_DEF: &str = "\t\t(symbol \"Dev:Q\"\n\
     \t\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"Q\" (at 0 0 0))\n\
     \t\t\t(symbol \"Q_1_1\"\n\
     \t\t\t\t(pin passive line (at 2.54004 0 180) (length 1.27) (name \"A\") (number \"1\"))\n\
     \t\t\t)\n\t\t)\n";

fn sub_unit_part() -> (tempfile::TempDir, PathBuf) {
    let placed = part("Dev:Q", "U1", "Q", 100.00004, 101.6);
    fixture(&sheet_with(SUB_UNIT_DEF, &[placed]))
}

#[tokio::test]
async fn the_endpoint_adds_coordinates_as_kicad_loads_them() {
    let (_dir, path) = sub_unit_part();
    let result = body(&call(&path, on_pin("VCC", "U1", "1")).await);
    assert_eq!(result["written"], true, "{result}");
    assert_eq!(placements(&path, "power:VCC"), [(102.54, 101.6, 270.0)]);
    assert!(
        !result["warnings"].to_string().contains("touches nothing"),
        "{result}"
    );
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_connects_a_pin_whose_coordinates_carry_sub_unit_digits() {
    let (_dir, path) = sub_unit_part();
    assert!(!call(&path, on_pin("VCC", "U1", "1")).await.is_error);
    let nets = kicad_nets(&path);
    assert!(
        nets.contains(&("VCC".to_owned(), vec!["U1:1".to_owned()])),
        "{nets:?}"
    );
}

// ─── 10: the orientation rule ────────────────────────────────────────────────

#[test]
fn the_orientation_rule_turns_each_pin_angle_to_each_body_direction() {
    // (pin angle a, body direction d, rotation): transform_direction(a, r) == d.
    let table = [
        (0.0, 0.0, 0.0),
        (0.0, 90.0, 90.0),
        (0.0, 180.0, 180.0),
        (0.0, 270.0, 270.0),
        (90.0, 0.0, 270.0),
        (90.0, 90.0, 0.0),
        (90.0, 180.0, 90.0),
        (90.0, 270.0, 180.0),
        (180.0, 0.0, 180.0),
        (180.0, 90.0, 270.0),
        (180.0, 180.0, 0.0),
        (180.0, 270.0, 90.0),
        (270.0, 0.0, 90.0),
        (270.0, 90.0, 180.0),
        (270.0, 180.0, 270.0),
        (270.0, 270.0, 0.0),
    ];
    for (pin, body, rotation) in table {
        assert_eq!(
            rotation_for(pin, body),
            Some(rotation),
            "pin {pin}, body {body}"
        );
    }
}

// ─── 1, 12: the advertised schema ────────────────────────────────────────────

#[test]
fn the_schema_advertises_the_pin_anchor() {
    let tool = tool();
    let schema = &tool.input_schema;
    assert_eq!(schema["required"], json!(["schematic", "power_net"]));
    let advertised: Vec<&str> = schema["properties"]["direction"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    let parsed: Vec<&str> = BODY_DIRECTIONS.iter().map(|(name, _)| *name).collect();
    assert_eq!(advertised, parsed);
    assert_eq!(schema["properties"]["direction"]["default"], "auto");
    for key in ["reference", "pin_number"] {
        assert_eq!(schema["properties"][key]["type"], "string", "{key}");
    }
}

#[tokio::test]
async fn the_served_dispatch_takes_a_pin_anchor() {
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
    let result = handler
        .handle_message(json!({"jsonrpc": "2.0", "id": 37, "method": "tools/call",
            "params": {"name": "add_power_symbol", "arguments": {
                "schematic": path.display().to_string(),
                "power_net": "GND", "reference": "R1", "pin_number": "2"}}}))
        .await
        .unwrap()
        .result
        .unwrap();
    assert_ne!(result["isError"], true, "{result}");
    assert_eq!(placements(&path, "power:GND"), [(101.6, 80.01, 0.0)]);
}

// ─── kicad-cli as the oracle ─────────────────────────────────────────────────

/// Every target of the fixture on its rail in KiCad's own netlist, one call
/// per pin on one copy. ERC adds nothing but undriven power pins and one
/// off-grid endpoint, the symbol on R4's off-grid pin, which only an
/// off-grid symbol reaches. A resave by kicad-cli is stable.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_puts_each_target_pin_on_its_rail() {
    let (_dir, path) = kicad_fixture();
    let erc_before = kicad_erc_types(&path);
    for (net, reference, pin, _, _) in ON_PINS {
        let result = call(&path, on_pin(net, reference, pin)).await;
        assert!(!result.is_error, "{reference}.{pin}: {}", body(&result));
    }
    let nets = kicad_nets(&path);
    let on = |name: &str| -> Vec<String> {
        nets.iter()
            .find(|(net, _)| net == name)
            .map(|(_, nodes)| nodes.clone())
            .unwrap_or_default()
    };
    assert_eq!(on("VCC"), ["R1:1", "R2:2", "R4:1", "U1:8"], "{nets:?}");
    assert_eq!(on("GND"), ["R1:2", "R2:1", "U1:4"], "{nets:?}");
    assert_eq!(on("-12V"), ["R3:1", "R3:2"], "{nets:?}");
    let erc_after = kicad_erc_types(&path);
    let count = |types: &[String], kind: &str| types.iter().filter(|k| *k == kind).count();
    for kind in &erc_after {
        let allowed = match kind.as_str() {
            "power_pin_not_driven" => usize::MAX,
            "endpoint_off_grid" => count(&erc_before, kind) + 1,
            _ => count(&erc_before, kind),
        };
        assert!(
            count(&erc_after, kind) <= allowed,
            "{kind}: before {erc_before:?}, after {erc_after:?}"
        );
    }
    assert_eq!(count(&erc_after, "pin_not_connected"), 4, "{erc_after:?}");
    kicad_upgrade_is_stable(&path);
}
