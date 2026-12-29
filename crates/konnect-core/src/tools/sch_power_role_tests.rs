//! #37 slice A1, fix round 1: the point no-op matches what the existing
//! symbol's pin does in KiCad (its electrical type, its active body style, its
//! exact position), and the join guard covers flags and placements the new
//! definition repairs.

use super::tests::{
    assert_refused, body, call, fixture, gnd, junctions, label, part, placed, read, resistor,
    sheet, wire,
};
use serde_json::json;

/// `sheet(items)` with `definition` embedded beside the stock ones.
pub(super) fn sheet_with(definition: &str, items: &[String]) -> String {
    let anchor = "\t\t(symbol \"power:NOPWR\"";
    sheet(items).replacen(anchor, &format!("{definition}{anchor}"), 1)
}

/// `power:OFF`: a `(power)` rail whose pin sits 2.54 mm above the origin, so
/// a placement at (x, y) puts the pin at (x, y - 2.54).
pub(super) const OFFSET_DEF: &str = "\t\t(symbol \"power:OFF\" (power)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"OFF\" (at 0 0 0))\n\
     \t\t\t(symbol \"OFF_0_1\" (pin power_in line (at 0 2.54 270) (length 0) hide (name \"OFF\") (number \"1\")))\n\
     \t\t)\n";

/// `power:BS`: body style 1 has the pin at the origin, body style 2 has it
/// 5.08 mm below.
pub(super) const STYLED_DEF: &str = "\t\t(symbol \"power:BS\" (power)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"BS\" (at 0 0 0))\n\
     \t\t\t(symbol \"BS_1_1\" (pin power_in line (at 0 0 270) (length 0) hide (name \"BS\") (number \"1\")))\n\
     \t\t\t(symbol \"BS_1_2\" (pin power_in line (at 0 -5.08 270) (length 0) hide (name \"BS\") (number \"1\")))\n\
     \t\t)\n";

// ─── The no-op matches the electrical role ───────────────────────────────────

#[tokio::test]
async fn a_flag_whose_value_reads_gnd_does_not_ground_the_point() {
    let flag = [part("power:PWR_FLAG", "#FLG01", "GND", 50.8, 50.8)];
    let (_dir, path) = fixture(&sheet(&flag));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["written"], true, "{}", body(&result));
    assert_eq!(placed(&path, "power:GND").len(), 1);
}

#[tokio::test]
async fn a_rail_whose_value_reads_pwr_flag_does_not_flag_the_point() {
    let rail = [part("power:GND", "#PWR01", "PWR_FLAG", 50.8, 50.8)];
    let (_dir, path) = fixture(&sheet(&rail));
    let flag = json!({ "power_net": "PWR_FLAG", "x": 50.8, "y": 50.8 });
    let result = call(&path, flag).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["written"], true, "{}", body(&result));
    assert_eq!(placed(&path, "power:PWR_FLAG").len(), 1);
}

// ─── The no-op and the contact warning read the pin, not the origin ──────────

#[tokio::test]
async fn a_definition_with_an_offset_pin_is_a_no_op_the_second_time() {
    // R1 pin 2 sits at (50.8, 48.26), where OFF's pin lands.
    let (_dir, path) = fixture(&sheet_with(OFFSET_DEF, &[resistor("R1", 50.8, 44.45)]));
    let off = json!({ "power_net": "OFF", "x": 50.8, "y": 50.8 });
    let first = call(&path, off.clone()).await;
    assert!(!first.is_error, "{}", body(&first));
    let first = body(&first);
    assert!(
        !first["warnings"].to_string().contains("touches nothing"),
        "{first}"
    );
    let after_first = read(&path);

    let second = body(&call(&path, off).await);
    assert_eq!(second["already_present"], true, "{second}");
    assert_eq!(second["uuid"], first["uuid"], "{second}");
    assert_eq!(read(&path), after_first, "the second call writes nothing");
}

#[tokio::test]
async fn an_existing_pin_a_fraction_off_the_point_is_not_there() {
    // KiCad compares in 0.0001 mm: 50.805 is not 50.8.
    let near = [part("power:GND", "#PWR01", "GND", 50.805, 50.8)];
    let (_dir, path) = fixture(&sheet(&near));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["written"], true, "{}", body(&result));
    assert_eq!(placed(&path, "power:GND").len(), 2);
}

// ─── Inactive body styles carry no pin ───────────────────────────────────────

#[tokio::test]
async fn an_inactive_body_style_pin_is_not_on_the_point() {
    // The existing BS is body style 1 turned 180 degrees: its pin is at
    // (50.8, 55.88), and only its style 2 pin would be at (50.8, 50.8). Read
    // with every style on both sides, the two symbols would hold the same
    // pair of points.
    let existing = [part("power:BS", "#PWR01", "BS", 50.8, 55.88).replacen(
        "(at 50.8 55.88 0) (unit 1)",
        "(at 50.8 55.88 180) (unit 1)",
        1,
    )];
    let (_dir, path) = fixture(&sheet_with(STYLED_DEF, &existing));
    let result = call(&path, json!({ "power_net": "BS", "x": 50.8, "y": 50.8 })).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["written"], true, "{}", body(&result));
    assert_eq!(placed(&path, "power:BS").len(), 2);
}

#[tokio::test]
async fn no_junction_lands_on_an_inactive_body_style_pin() {
    // The new BS's style 2 pin would sit mid-wire at (50.8, 55.88).
    let bare = [wire(40.64, 55.88, 63.5, 55.88, "w-bare")];
    let (_dir, path) = fixture(&sheet_with(STYLED_DEF, &bare));
    let result = call(&path, json!({ "power_net": "BS", "x": 50.8, "y": 50.8 })).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(
        body(&result)["junctions_added"],
        json!([]),
        "{}",
        body(&result)
    );
    assert_eq!(junctions(&path), []);
}

// ─── The junction planner compares points as KiCad does ──────────────────────

#[tokio::test]
async fn a_pin_a_fraction_inside_a_wire_end_gets_its_junction() {
    let near_end = [wire(50.795, 50.8, 63.5, 50.8, "w-near")];
    let (_dir, path) = fixture(&sheet(&near_end));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(junctions(&path), [(50.8, 50.8)]);
}

/// The same planner serves `add_schematic_component`: a resistor pin 0.005 mm
/// inside a wire end, with a dot 0.005 mm away, still needs its own dot.
#[test]
fn the_shared_planner_adds_a_dot_for_a_pin_near_a_wire_end_and_a_dot() {
    let items = [
        resistor("R1", 101.6, 101.6),
        wire(101.595, 105.41, 127.0, 105.41, "w-near"),
        "\t(junction (at 101.605 105.41) (diameter 0) (color 0 0 0 0) (uuid \"j-near\"))\n"
            .to_owned(),
    ];
    let tree = konnect_sexp::parse_sexp(&sheet(&items)).unwrap();
    assert_eq!(
        crate::tools::pin_midwire_junctions(&tree, "R1"),
        [(101.6, 105.41)]
    );
}

// ─── The guard ───────────────────────────────────────────────────────────────

/// A flag names no net, so a merge it causes has no rail to share: a flag at
/// a crossing of `PWR_FLAG` and `SIG` joins two nets.
#[tokio::test]
async fn a_flag_on_a_crossing_of_a_net_named_like_it_is_refused() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 114.3, 115.57),
        wire(101.6, 105.41, 120.65, 105.41, "w-h"),
        wire(114.3, 111.76, 114.3, 99.06, "w-v"),
        label("PWR_FLAG", 120.65, 105.41, "l-flag"),
        label("SIG", 114.3, 99.06, "l-sig"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let flag = json!({ "power_net": "PWR_FLAG", "x": 114.3, "y": 105.41 });
    let refused = assert_refused(&path, flag, "would_join_nets").await;
    assert!(refused.to_string().contains("SIG"), "{refused}");
}

/// `power:RAIL` is placed on R1 pin 2 but not embedded. Placing RAIL
/// elsewhere embeds it from the project library, which names R1's net: a
/// change the caller never asked for, so it needs `allow_join`.
#[tokio::test]
async fn a_placement_the_new_definition_repairs_blocks_the_guard() {
    let items = [
        resistor("R1", 101.6, 101.6),
        part("power:RAIL", "#PWR01", "RAIL", 101.6, 105.41),
    ];
    let (dir, path) = fixture(&sheet(&items));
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
        |allow: bool| json!({ "power_net": "RAIL", "x": 50.8, "y": 50.8, "allow_join": allow });
    let refused = assert_refused(&path, rail(false), "plan_blocked").await;
    assert!(refused.to_string().contains("#PWR01"), "{refused}");

    let result = call(&path, rail(true)).await;
    assert!(!result.is_error, "{result:?}");
    assert!(
        body(&result)["warnings"].to_string().contains("#PWR01"),
        "{}",
        body(&result)
    );
}

/// KiCad's own netlist: the dot for a pin 0.005 mm inside a wire end is what
/// puts the wire, and R1 pin 2 at its far end, on GND.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_connects_a_pin_a_fraction_inside_a_wire_end_through_its_dot() {
    let items = [
        resistor("R1", 63.5, 46.99),
        wire(50.795, 50.8, 63.5, 50.8, "w-near"),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    assert!(!call(&path, gnd(50.8, 50.8)).await.is_error);
    let nets = super::tests::kicad_nets(&path);
    assert!(
        nets.contains(&("GND".to_owned(), vec!["R1:2".into()])),
        "{nets:?}"
    );
}
