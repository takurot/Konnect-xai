//! #37 slice A1, fix round 3: a power pin that names nothing is still a
//! terminal, saved coordinates past KiCad's range are read where KiCad loads
//! them, a refusal names the point where the pin lands, the written point
//! stays inside KiCad's range after snapping, and the no-op matches the
//! symbol's power scope.

use super::role_tests::{sheet_with, OFFSET_DEF};
use super::tests::{
    assert_refused, body, call, fixture, gnd, junctions, label, part, placed, read, resistor,
    sheet, wire,
};
use crate::tools::sch_connectivity::{schematic_point, wire_covers_point};
use serde_json::json;

/// `power:LGND`: a `(power local)` rail at its origin. Placed with the Value
/// `GND`, it names a net `GND` that stays on its own sheet.
const LOCAL_DEF: &str = "\t\t(symbol \"power:LGND\" (power local)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"GND\" (at 0 0 0))\n\
     \t\t\t(symbol \"LGND_0_1\" (pin power_in line (at 0 0 270) (length 0) hide (name \"GND\") (number \"1\")))\n\
     \t\t)\n";

/// `power:GGND`: the stock GND shape spelled `(power global)`.
const GLOBAL_DEF: &str = "\t\t(symbol \"power:GGND\" (power global)\n\
     \t\t\t(property \"Reference\" \"#PWR\" (at 0 0 0))\n\
     \t\t\t(property \"Value\" \"GND\" (at 0 0 0))\n\
     \t\t\t(symbol \"GGND_0_1\" (pin power_in line (at 0 0 270) (length 0) hide (name \"GND\") (number \"1\")))\n\
     \t\t)\n";

// ─── A power pin that names nothing is a terminal ────────────────────────────

/// A wire whose only terminal is a GND symbol with Value `value` crosses an
/// unnamed wire from R1 pin 2, with no junction at (114.3, 105.41).
fn rail_wire_crossing_r1(value: &str) -> Vec<String> {
    vec![
        part("power:GND", "#PWR01", value, 88.9, 105.41),
        wire(88.9, 105.41, 127.0, 105.41, "w-rail"),
        resistor("R1", 114.3, 95.25),
        wire(114.3, 99.06, 114.3, 111.76, "w-r1"),
    ]
}

#[tokio::test]
async fn a_junction_that_joins_an_empty_value_rail_wire_to_a_pin_is_refused() {
    // An empty Value names no net, so the symbol's pin is the wire's only
    // item; the junction at the crossing joins it to R1's net.
    let (_dir, path) = fixture(&sheet(&rail_wire_crossing_r1("")));
    let refused = assert_refused(&path, gnd(114.3, 105.41), "would_join_nets").await;
    assert!(refused.to_string().contains("R1 pin 2"), "{refused}");
}

#[tokio::test]
async fn a_rail_at_a_crossing_with_its_own_rail_wire_is_written() {
    // The rail wire already carries GND, so naming R1's net GND joins
    // nothing the caller did not name.
    let (_dir, path) = fixture(&sheet(&rail_wire_crossing_r1("GND")));
    let result = call(&path, gnd(114.3, 105.41)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(junctions(&path), [(114.3, 105.41)]);
}

// ─── Saved coordinates past KiCad's range ────────────────────────────────────

/// kicad-cli 10.0.8 `sch upgrade` saves a wire written from -1e15 to 1e15 as
/// -151848.5687 to 151848.5687: KiCad clamps every point on load.
#[test]
fn a_point_past_kicads_range_is_read_where_kicad_loads_it() {
    let limit = 151_848.568_7;
    assert_eq!(schematic_point(1e15, -1e15), schematic_point(limit, -limit));
    assert_eq!(
        schematic_point(f64::INFINITY, 0.0),
        schematic_point(limit, 0.0)
    );
    let flat = konnect_sexp::schematic::Wire {
        x1: -1e15,
        y1: 50.8,
        x2: 1e15,
        y2: 50.8,
        uuid: None,
    };
    assert!(wire_covers_point(0.0, 50.8, &flat));
    assert!(wire_covers_point(limit, 50.8, &flat));
    let diagonal = konnect_sexp::schematic::Wire {
        x1: -1e15,
        y1: 0.0,
        x2: 1e15,
        y2: 1.0,
        uuid: None,
    };
    assert!(!wire_covers_point(0.0, 0.0, &diagonal));
    assert!(wire_covers_point(-limit, 0.0, &diagonal));
}

/// The guard reads the far wire without a panic; the shared writer then
/// refuses the document, whose 1e15 mm is no i64 nanometre value, and nothing
/// is written.
#[tokio::test]
async fn a_saved_wire_past_kicads_range_is_guarded_without_a_panic() {
    let (_dir, path) = fixture(&sheet(&[wire(-1e15, 50.8, 1e15, 50.8, "w-far")]));
    let before = read(&path);
    let mut args = gnd(101.6, 50.8);
    args["schematic"] = json!(path.display().to_string());
    let outcome = super::handle_add_power_symbol(&args, &super::tests::ctx()).await;
    let error = outcome.expect_err("the writer refuses the document");
    assert!(
        error.to_string().contains("not finite or representable"),
        "{error}"
    );
    assert_eq!(read(&path), before);
}

// ─── A refusal names where the pin lands ─────────────────────────────────────

#[tokio::test]
async fn a_refusal_names_the_point_of_an_offset_pin() {
    // OFF placed at (50.8, 50.8) puts its pin on label SIG at (50.8, 48.26).
    let (_dir, path) = fixture(&sheet_with(
        OFFSET_DEF,
        &[label("SIG", 50.8, 48.26, "l-sig")],
    ));
    let off = json!({ "power_net": "OFF", "x": 50.8, "y": 50.8 });
    let refused = assert_refused(&path, off, "would_join_nets").await;
    assert_eq!(refused["error"]["at"], json!([[50.8, 48.26]]), "{refused}");
    let text = refused.to_string();
    assert!(
        text.contains("(50.8, 48.26)") && !text.contains("(50.8, 50.8)"),
        "{refused}"
    );
}

// ─── The written point stays inside KiCad's range ────────────────────────────

#[tokio::test]
async fn a_coordinate_that_snaps_past_the_limit_is_refused() {
    // 151848.56 is inside the limit, but snaps to 151848.82, outside it.
    let (_dir, path) = fixture(&sheet(&[]));
    let far = json!({ "power_net": "GND", "x": 151_848.56, "y": 50.8 });
    let refused = assert_refused(&path, far, "invalid_argument").await;
    assert!(refused.to_string().contains("151848.82"), "{refused}");
}

#[tokio::test]
async fn an_offset_pin_past_the_limit_is_refused() {
    // The origin (50.8, -151847.55) is on the grid and inside the limit; the
    // pin 2.54 mm above it is not.
    let (_dir, path) = fixture(&sheet_with(OFFSET_DEF, &[]));
    let off = json!({ "power_net": "OFF", "x": 50.8, "y": -151_847.55 });
    let refused = assert_refused(&path, off, "invalid_argument").await;
    assert!(refused.to_string().contains("pin"), "{refused}");
}

// ─── The no-op matches the power scope ───────────────────────────────────────

#[tokio::test]
async fn a_local_gnd_at_the_point_does_not_satisfy_a_global_gnd() {
    let local = [part("power:LGND", "#PWR01", "GND", 50.8, 50.8)];
    let (_dir, path) = fixture(&sheet_with(LOCAL_DEF, &local));
    let result = call(&path, gnd(50.8, 50.8)).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["written"], true, "{}", body(&result));
    assert_eq!(placed(&path, "power:GND").len(), 1);
}

#[tokio::test]
async fn a_power_global_gnd_at_the_point_satisfies_a_legacy_power_gnd() {
    let global = [part("power:GGND", "#PWR01", "GND", 50.8, 50.8)];
    let (_dir, path) = fixture(&sheet_with(GLOBAL_DEF, &global));
    let before = read(&path);
    let result = body(&call(&path, gnd(50.8, 50.8)).await);
    assert_eq!(result["already_present"], true, "{result}");
    assert_eq!(read(&path), before);
}

// ─── kicad-cli as the oracle ─────────────────────────────────────────────────

/// On the root sheet KiCad 10.0.8 joins a local GND to the global GND, so the
/// second symbol the scope rule writes there is redundant but joins nothing.
/// On a child sheet the local one is its own net (`/child/GND`), as
/// `docs/plans/issue-37-power-symbols.md` records.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_joins_a_local_gnd_to_the_global_gnd_on_the_root_sheet() {
    let items = [
        resistor("R1", 50.8, 46.99),
        part("power:LGND", "#PWR01", "GND", 50.8, 50.8),
        resistor("R2", 101.6, 46.99),
        part("power:GND", "#PWR02", "GND", 101.6, 50.8),
    ];
    let (_dir, path) = fixture(&sheet_with(LOCAL_DEF, &items));
    let nets = super::tests::kicad_nets(&path);
    assert!(
        nets.contains(&("GND".to_owned(), vec!["R1:2".into(), "R2:2".into()])),
        "{nets:?}"
    );
}
