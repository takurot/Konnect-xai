//! #37 slice A1, fix round 2: the guard, the no-op and the contact warning
//! read a power symbol's pin as KiCad connects it. A power pin is a pin, so it
//! meets a wire interior only through a junction, a `PWR_FLAG` pin is a
//! terminal even though it names nothing, and a diagonal wire is a wire.

use super::role_tests::{sheet_with, OFFSET_DEF, STYLED_DEF};
use super::tests::{
    assert_refused, body, call, fixture, gnd, joined, junctions, label, part, placed, read,
    resistor, sheet, wire,
};
use serde_json::json;

/// `power:ALT`: a `(power)` rail whose only pin is in body style 2, so a
/// placement in body style 1 has no pin at all.
const ALT_ONLY_DEF: &str = "\t\t(symbol \"power:ALT\" (power)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"ALT\" (at 0 0 0))\n\
     \t\t\t(symbol \"ALT_1_2\" (pin power_in line (at 0 0 270) (length 0) hide (name \"ALT\") (number \"1\")))\n\
     \t\t)\n";

// ─── The no-op reports the existing symbol ───────────────────────────────────

#[tokio::test]
async fn a_no_op_reports_where_the_existing_symbol_is() {
    // The existing OFF is turned 180 degrees at (50.8, 45.72), so its pin is
    // at (50.8, 48.26), where a new OFF at (50.8, 50.8) would put its pin.
    let existing = [part("power:OFF", "#PWR01", "OFF", 50.8, 45.72).replacen(
        "(at 50.8 45.72 0) (unit 1)",
        "(at 50.8 45.72 180) (unit 1)",
        1,
    )];
    let (_dir, path) = fixture(&sheet_with(OFFSET_DEF, &existing));
    let before = read(&path);
    let result = body(&call(&path, json!({ "power_net": "OFF", "x": 50.8, "y": 50.8 })).await);
    assert_eq!(result["already_present"], true, "{result}");
    assert_eq!(result["uuid"], "u-#PWR01", "{result}");
    assert_eq!(
        (result["x"].clone(), result["y"].clone()),
        (json!(50.8), json!(45.72)),
        "{result}"
    );
    assert_eq!(read(&path), before);
}

// ─── The contact warning reads active pins only ──────────────────────────────

#[tokio::test]
async fn a_point_on_only_an_inactive_body_style_pin_touches_nothing() {
    // The existing BS is body style 1 turned 180 degrees at (50.8, 55.88):
    // its active pin is at (50.8, 55.88), and only its inactive style 2 pin
    // would be at (50.8, 50.8).
    let existing = [part("power:BS", "#PWR01", "BS", 50.8, 55.88).replacen(
        "(at 50.8 55.88 0) (unit 1)",
        "(at 50.8 55.88 180) (unit 1)",
        1,
    )];
    let (_dir, path) = fixture(&sheet_with(STYLED_DEF, &existing));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{}", body(&result));
    let result = body(&result);
    assert!(
        result["warnings"].to_string().contains("touches nothing"),
        "{result}"
    );
}

// ─── Diagonal wires ──────────────────────────────────────────────────────────

/// R1 pin 2 at (25.4, 25.4) starts a 45 degree wire to (50.8, 50.8).
fn diagonal() -> Vec<String> {
    vec![
        resistor("R1", 25.4, 21.59),
        wire(25.4, 25.4, 50.8, 50.8, "w-diag"),
    ]
}

#[tokio::test]
async fn a_symbol_on_the_end_of_a_diagonal_wire_touches_it() {
    let (_dir, path) = fixture(&sheet(&[wire(25.4, 25.4, 50.8, 50.8, "w-diag")]));
    let result = call(&path, gnd(25.4, 25.4)).await;
    assert!(!result.is_error, "{}", body(&result));
    let result = body(&result);
    assert!(
        !result["warnings"].to_string().contains("touches nothing"),
        "{result}"
    );
}

#[tokio::test]
async fn a_symbol_in_the_middle_of_a_diagonal_wire_gets_its_junction() {
    let (_dir, path) = fixture(&sheet(&diagonal()));
    let result = call(&path, gnd(38.1, 38.1)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(
        body(&result)["junctions_added"],
        json!([{"x": 38.1, "y": 38.1}])
    );
    assert_eq!(junctions(&path), [(38.1, 38.1)]);
}

#[tokio::test]
async fn a_symbol_in_the_middle_of_a_diagonal_wire_to_a_label_is_refused() {
    let mut items = diagonal();
    items.push(label("SIG", 50.8, 50.8, "l-sig"));
    let (_dir, path) = fixture(&sheet(&items));
    let refused = assert_refused(&path, gnd(38.1, 38.1), "would_join_nets").await;
    assert!(refused.to_string().contains("SIG"), "{refused}");
}

/// The electrical graph other tools read sees the same diagonal: a label in
/// its middle and a dot in its middle are on the wire's net.
#[test]
fn the_electrical_graph_attaches_to_the_middle_of_a_diagonal_wire() {
    use crate::tools::sch_connectivity::{analysis_net_graph, analysis_net_labels};
    let mut items = diagonal();
    items.push(label("SIG", 38.1, 38.1, "l-sig"));
    let tree = konnect_sexp::parse_sexp(&sheet(&items)).unwrap();
    let wires = konnect_sexp::schematic::extract_wires(&tree);
    let labels = analysis_net_labels(&tree);
    let mut graph = analysis_net_graph(&tree, &wires, &labels);
    let end = graph.root_at(25.4, 25.4);
    assert_eq!(graph.name_of_root(end).as_deref(), Some("SIG"));
}

// ─── A definition with no active pin ─────────────────────────────────────────

#[tokio::test]
async fn a_definition_with_no_pin_in_the_placed_body_style_is_refused() {
    let (_dir, path) = fixture(&sheet_with(ALT_ONLY_DEF, &[]));
    let alt = json!({ "power_net": "ALT", "x": 50.8, "y": 50.8 });
    let refused = assert_refused(&path, alt, "invalid_argument").await;
    assert!(refused.to_string().contains("no pin"), "{refused}");
}

// ─── The schematic extension ─────────────────────────────────────────────────

#[tokio::test]
async fn an_upper_case_schematic_extension_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.KICAD_SCH");
    std::fs::write(&path, sheet(&[])).unwrap();
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(placed(&path, "power:GND").len(), 1);
}

// ─── A power pin meets a wire interior only through a junction ───────────────

/// A GND symbol sits mid-span on the wire from R1 pin 1 to label `SIG`, with
/// no junction, so in KiCad it is not on `SIG`. R2 pin 2 is on GND through a
/// second symbol.
fn gnd_mid_span_on_sig() -> Vec<String> {
    vec![
        resistor("R1", 101.6, 101.6),
        wire(101.6, 97.79, 101.6, 90.17, "w-sig"),
        label("SIG", 101.6, 90.17, "l-sig"),
        part("power:GND", "#PWR01", "GND", 101.6, 93.98),
        resistor("R2", 127.0, 101.6),
        part("power:GND", "#PWR02", "GND", 127.0, 105.41),
    ]
}

#[tokio::test]
async fn a_flag_whose_junction_joins_a_mid_span_gnd_to_sig_is_refused() {
    let (_dir, path) = fixture(&sheet(&gnd_mid_span_on_sig()));
    let flag = json!({ "power_net": "PWR_FLAG", "x": 101.6, "y": 93.98 });
    let refused = assert_refused(&path, flag, "would_join_nets").await;
    let text = refused.to_string();
    assert!(text.contains("SIG") && text.contains("GND"), "{refused}");
}

// ─── A PWR_FLAG pin is a terminal ────────────────────────────────────────────

/// A wire whose only terminal is a `PWR_FLAG` crosses an unnamed wire from
/// R1 pin 2, with no junction at (114.3, 105.41).
fn flag_wire_crossing_r1() -> Vec<String> {
    vec![
        part("power:PWR_FLAG", "#FLG01", "PWR_FLAG", 88.9, 105.41),
        wire(88.9, 105.41, 127.0, 105.41, "w-flag"),
        resistor("R1", 114.3, 95.25),
        wire(114.3, 99.06, 114.3, 111.76, "w-r1"),
    ]
}

#[tokio::test]
async fn a_rail_whose_junction_joins_a_flag_wire_to_a_pin_is_refused() {
    let (_dir, path) = fixture(&sheet(&flag_wire_crossing_r1()));
    let refused = assert_refused(&path, gnd(114.3, 105.41), "would_join_nets").await;
    assert!(refused.to_string().contains("#FLG01"), "{refused}");

    let result = call(&path, joined(114.3, 105.41)).await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(body(&result)["joins"].as_array().map(Vec::len), Some(1));
}

// ─── kicad-cli as the oracle ─────────────────────────────────────────────────

/// KiCad connects a pin in the middle of a diagonal wire through its dot:
/// R1 pin 2, at the wire's far end, is on GND.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_connects_a_symbol_in_the_middle_of_a_diagonal_wire_through_its_dot() {
    let (_dir, path) = fixture(&sheet(&diagonal()));
    assert!(!call(&path, gnd(38.1, 38.1)).await.is_error);
    let nets = super::tests::kicad_nets(&path);
    assert!(
        nets.contains(&("GND".to_owned(), vec!["R1:2".into()])),
        "{nets:?}"
    );
}

/// KiCad connects a label in the middle of a diagonal wire, as the electrical
/// graph now does.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_connects_a_label_in_the_middle_of_a_diagonal_wire() {
    let mut items = diagonal();
    items.push(label("SIG", 38.1, 38.1, "l-sig"));
    let (_dir, path) = fixture(&sheet(&items));
    let nets = super::tests::kicad_nets(&path);
    assert!(
        nets.iter()
            .any(|(name, nodes)| name.ends_with("SIG") && nodes == &["R1:2"]),
        "{nets:?}"
    );
}

/// Before the call KiCad keeps the mid-span GND off `SIG`; the flag's dot
/// puts R1 pin 1 on GND.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_joins_gnd_to_sig_through_the_flags_dot() {
    let (_dir, path) = fixture(&sheet(&gnd_mid_span_on_sig()));
    let before = super::tests::kicad_nets(&path);
    assert!(
        before
            .iter()
            .any(|(name, nodes)| name.ends_with("SIG") && nodes == &["R1:1"]),
        "{before:?}"
    );
    assert!(
        before.contains(&("GND".to_owned(), vec!["R2:2".into()])),
        "{before:?}"
    );
    let flag = json!({ "power_net": "PWR_FLAG", "x": 101.6, "y": 93.98, "allow_join": true });
    assert!(!call(&path, flag).await.is_error);
    let after = super::tests::kicad_nets(&path);
    assert!(
        after.contains(&("GND".to_owned(), vec!["R1:1".into(), "R2:2".into()])),
        "{after:?}"
    );
}
