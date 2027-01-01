//! #37 slice B2: `batch_add_power_symbol` joins a row of pins under one
//! symbol. Case numbers refer to slice B's "Tests (Red first)" in
//! `docs/plans/issue-37-power-symbols.md`.

use super::rail_tests::{
    call, failing, kicad_fixture, placements, points, rail, refused, served, surviving_bar, wrote,
};
use super::tests::{
    assert_kind, body, fixture, junctions, label, part, read, resistor, sheet, sheet_block, wire,
};
use serde_json::{json, Value};
use std::path::Path;

type Segment = ((f64, f64), (f64, f64));

fn wires(path: &Path) -> Vec<Segment> {
    let tree = konnect_sexp::parse_sexp(&read(path)).unwrap();
    konnect_sexp::schematic::extract_wires(&tree)
        .iter()
        .map(|w| ((w.x1, w.y1), (w.x2, w.y2)))
        .collect()
}

/// `count` resistors from x = 101.6 in steps of `pitch`, lower pins at
/// y = 105.41.
pub(super) fn row(count: usize, pitch: f64) -> Vec<String> {
    (0..count)
        .map(|n| resistor(&format!("R{}", n + 1), 101.6 + pitch * n as f64, 101.6))
        .collect()
}

pub(super) const LOWER: [(&str, &str); 4] = [("R1", "2"), ("R2", "2"), ("R3", "2"), ("R4", "2")];

fn kinds(body: &Value) -> Vec<&str> {
    let groups = body["groups"].as_array().unwrap();
    groups.iter().map(|g| g["kind"].as_str().unwrap()).collect()
}

fn with(mut args: Value, key: &str, value: Value) -> Value {
    args[key] = value;
    args
}

// ─── 2, 3, 7c: the bar ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_row_of_capacitors_shares_one_symbol_on_a_bar() {
    let (_dir, path) = kicad_fixture();
    let pins = [("C3", "2"), ("C1", "2"), ("C2", "2")];
    let body = wrote(&path, rail("GND", &pins)).await;
    assert_eq!(
        placements(&path, "power:GND"),
        [("#PWR01".to_owned(), 172.72, 107.95, 0.0)]
    );
    let added = [
        ((165.1, 105.41), (165.1, 107.95)),
        ((172.72, 105.41), (172.72, 107.95)),
        ((180.34, 105.41), (180.34, 107.95)),
        ((165.1, 107.95), (180.34, 107.95)),
    ];
    assert_eq!(wires(&path)[1..], added);
    assert_eq!(junctions(&path), [(172.72, 107.95)]);

    let groups = body["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{body}");
    let group = &groups[0];
    assert_eq!(group["kind"], "bar", "{body}");
    assert_eq!(
        group["pins"],
        json!([
            { "index": 1, "reference": "C1", "pin_number": "2" },
            { "index": 2, "reference": "C2", "pin_number": "2" },
            { "index": 0, "reference": "C3", "pin_number": "2" },
        ]),
        "{body}"
    );
    assert_eq!(
        (&group["x"], &group["y"], &group["rotation"]),
        (&json!(172.72), &json!(107.95), &json!(0.0)),
        "{body}"
    );
    let reported: Vec<Value> = added
        .iter()
        .map(|((x1, y1), (x2, y2))| json!({ "x1": x1, "y1": y1, "x2": x2, "y2": y2 }))
        .collect();
    assert_eq!(group["wires"], json!(reported), "{body}");
    assert_eq!(
        group["junctions"],
        json!([{ "x": 172.72, "y": 107.95 }]),
        "{body}"
    );
    assert_eq!(group["not_joined_reason"], Value::Null, "{body}");
    assert_eq!(body["outcome"]["applied"], json!([0, 1, 2]), "{body}");
    assert_eq!(body["joins"], json!([]), "{body}");
}

/// The plan's table: the symbol is on a bar end for two pins, and on the
/// planned junction of the second stub for three and four.
#[tokio::test]
async fn the_bar_takes_its_shape_from_the_number_of_pins() {
    for (count, symbol_x, dots) in [
        (2, 101.6, vec![]),
        (3, 109.22, vec![(109.22, 107.95)]),
        (4, 109.22, vec![(109.22, 107.95), (116.84, 107.95)]),
    ] {
        let (_dir, path) = fixture(&sheet(&row(count, 7.62)));
        let body = wrote(&path, rail("GND", &LOWER[..count])).await;
        assert_eq!(kinds(&body), ["bar"], "{count}: {body}");
        assert_eq!(
            placements(&path, "power:GND"),
            [("#PWR01".to_owned(), symbol_x, 107.95, 0.0)],
            "{count}"
        );
        assert_eq!(junctions(&path), dots, "{count}");
        assert_eq!(wires(&path).len(), count + 1, "{count}");
    }
}

#[tokio::test]
async fn upward_pins_get_their_bar_above_the_part() {
    let (_dir, path) = fixture(&sheet(&row(2, 7.62)));
    for net in ["VCC", "GND"] {
        let (_dir, path) = fixture(&read(&path));
        wrote(&path, rail(net, &[("R1", "1"), ("R2", "1")])).await;
        let rotation = if net == "VCC" { 0.0 } else { 180.0 };
        assert_eq!(
            placements(&path, &format!("power:{net}")),
            [("#PWR01".to_owned(), 101.6, 95.25, rotation)]
        );
        assert_eq!(wires(&path)[2], ((101.6, 95.25), (109.22, 95.25)));
    }
}

/// A resistor with pin 1 facing left at (`x` - 3.81, `y`) and pin 2 facing
/// right at (`x` + 3.81, `y`).
fn turned(reference: &str, x: f64, y: f64) -> String {
    resistor(reference, x, y).replacen(&format!("(at {x} {y} 0)"), &format!("(at {x} {y} 90)"), 1)
}

/// Pins on the right and the left edge of a part get a vertical bar.
#[tokio::test]
async fn sideways_pins_get_a_vertical_bar() {
    let (_dir, path) = fixture(&sheet(&[
        turned("R1", 101.6, 101.6),
        turned("R2", 101.6, 109.22),
    ]));
    wrote(&path, rail("GND", &[("R1", "1"), ("R2", "1")])).await;
    wrote(&path, rail("VCC", &[("R1", "2"), ("R2", "2")])).await;
    assert_eq!(
        wires(&path),
        [
            ((97.79, 101.6), (95.25, 101.6)),
            ((97.79, 109.22), (95.25, 109.22)),
            ((95.25, 101.6), (95.25, 109.22)),
            ((105.41, 101.6), (107.95, 101.6)),
            ((105.41, 109.22), (107.95, 109.22)),
            ((107.95, 101.6), (107.95, 109.22)),
        ]
    );
    assert_eq!(placements(&path, "power:GND")[0].3, 270.0);
    assert_eq!(placements(&path, "power:VCC")[0].3, 270.0);
}

#[tokio::test]
async fn stacked_pins_are_one_stub_of_the_bar() {
    let (_dir, path) = kicad_fixture();
    let pins = [("U1", "23"), ("U1", "35"), ("U1", "8"), ("U1", "47")];
    let body = wrote(&path, rail("GND", &pins)).await;
    assert_eq!(points(&path, "power:GND"), [(101.6, 144.78)]);
    assert_eq!(wires(&path).len(), 1 + 3);
    assert_eq!(kinds(&body), ["bar"], "{body}");
    assert_eq!(body["groups"][0]["pins"].as_array().unwrap().len(), 4);
    assert!(body["warnings"].to_string().contains("share"), "{body}");
}

// ─── 4: which pins are nearby ────────────────────────────────────────────────

#[tokio::test]
async fn max_gap_is_the_largest_gap_joined() {
    for (gap, expected) in [
        (json!(7.6), vec!["single", "single"]),
        (json!(7.62), vec!["bar"]),
        (json!(0), vec!["single", "single"]),
    ] {
        let (_dir, path) = fixture(&sheet(&row(2, 7.62)));
        let args = with(rail("GND", &LOWER[..2]), "max_gap", gap.clone());
        let body = wrote(&path, args).await;
        assert_eq!(kinds(&body), expected, "{gap}: {body}");
        assert_eq!(body["groups"][0]["not_joined_reason"], Value::Null);
    }
}

#[tokio::test]
async fn a_row_splits_at_a_gap_wider_than_the_default() {
    let mut items = row(2, 7.62);
    items.push(resistor("R3", 129.54, 101.6));
    items.push(resistor("R4", 139.7, 101.6));
    let content = sheet(&items);
    let (_dir, path) = fixture(&content);
    let body = wrote(&path, rail("GND", &LOWER)).await;
    assert_eq!(kinds(&body), ["bar", "bar"], "{body}");
    assert_eq!(
        points(&path, "power:GND"),
        [(101.6, 107.95), (129.54, 107.95)]
    );

    let (_dir, path) = fixture(&content);
    let args = with(rail("GND", &LOWER), "max_gap", json!(20.32));
    let body = wrote(&path, args).await;
    assert_eq!(kinds(&body), ["bar"], "{body}");
}

/// R1 faces down at y = 105.41, R2 right at x = 105.41, and R3 down 1.27 mm
/// deeper than R1, all within the gap.
#[tokio::test]
async fn pins_that_face_other_ways_or_end_on_another_row_stay_separate() {
    let items = [
        resistor("R1", 101.6, 101.6),
        turned("R2", 101.6, 109.22),
        resistor("R3", 109.22, 102.87),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    let body = wrote(&path, rail("GND", &LOWER[..3])).await;
    assert_eq!(kinds(&body), ["single"; 3], "{body}");
}

/// A pin 0.005 mm deeper is on the row, and its stub ends on the bar.
#[tokio::test]
async fn a_pin_a_few_microns_off_the_row_meets_the_bar() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 109.22, 101.605),
        resistor("R3", 116.84, 101.6),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    wrote(&path, rail("GND", &LOWER[..3])).await;
    assert_eq!(
        wires(&path),
        [
            ((101.6, 105.41), (101.6, 107.95)),
            ((109.22, 105.415), (109.22, 107.95)),
            ((116.84, 105.41), (116.84, 107.95)),
            ((101.6, 107.95), (116.84, 107.95)),
        ]
    );
}

/// 105.42 - 105.41 is a little over 0.01 in binary.
#[tokio::test]
async fn a_pin_exactly_at_the_depth_tolerance_is_on_the_row() {
    let items = [resistor("R1", 101.6, 101.6), resistor("R2", 109.22, 101.61)];
    let (_dir, path) = fixture(&sheet(&items));
    let body = wrote(&path, rail("GND", &LOWER[..2])).await;
    assert_eq!(kinds(&body), ["bar"], "{body}");
}

/// The first pin is 0.005 mm off the grid that the others are on.
#[tokio::test]
async fn an_off_grid_pin_does_not_pull_the_bar_off_grid() {
    let mut items = row(3, 7.62);
    items[0] = resistor("R1", 101.6, 101.605);
    let (_dir, path) = fixture(&sheet(&items));
    wrote(&path, rail("GND", &LOWER[..3])).await;
    assert_eq!(points(&path, "power:GND"), [(109.22, 107.95)]);
}

#[tokio::test]
async fn stub_length_moves_the_bar() {
    let (_dir, path) = fixture(&sheet(&row(2, 7.62)));
    let args = with(rail("GND", &LOWER[..2]), "stub_length", json!(5.08));
    wrote(&path, args).await;
    assert_eq!(points(&path, "power:GND"), [(101.6, 110.49)]);
}

#[tokio::test]
async fn a_malformed_spacing_names_its_field() {
    let (_dir, path) = fixture(&sheet(&row(2, 7.62)));
    let before = read(&path);
    for (field, value) in [
        ("max_gap", json!(-0.01)),
        ("max_gap", json!("10.16")),
        ("max_gap", Value::Null),
        ("stub_length", json!(0)),
        ("stub_length", json!(-2.54)),
        ("stub_length", json!(2.5)),
        ("stub_length", json!(1e-9)),
        ("stub_length", json!("2.54")),
        ("stub_length", Value::Null),
        ("stub_length", json!(1.27e6)),
    ] {
        let args = with(rail("GND", &LOWER[..2]), field, value.clone());
        let result = call(&path, args).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], field, "{value}");
        assert_eq!(read(&path), before);
    }
}

#[test]
fn the_schema_advertises_every_argument_and_item_key() {
    let tool = served();
    let schema = &tool.input_schema;
    assert_eq!(
        schema["required"],
        json!(["schematic", "power_net", "pins"])
    );
    let properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    let mut names: Vec<&str> = properties.iter().map(|name| name.as_str()).collect();
    names.sort_unstable();
    let expected = [
        "allow_join",
        "max_gap",
        "pins",
        "power_net",
        "schematic",
        "stub_length",
    ];
    assert_eq!(names, expected);
    assert_eq!(schema["properties"]["max_gap"]["default"], 10.16);
    assert_eq!(schema["properties"]["stub_length"]["default"], 2.54);
    assert_eq!(schema["properties"]["allow_join"]["default"], false);
    assert_eq!(schema["properties"]["pins"]["minItems"], 1);
    let item = &schema["properties"]["pins"]["items"];
    assert_eq!(item["additionalProperties"], false);
    assert_eq!(item["required"], json!(["reference", "pin_number"]));
}

// ─── 5: the collision fallback ───────────────────────────────────────────────

/// C5 and C6 have a labelled wire end between them on the line of the bar.
#[tokio::test]
async fn a_bar_that_would_touch_a_wire_falls_back_to_single_symbols() {
    let (_dir, path) = kicad_fixture();
    let pins = [("C5", "2"), ("C6", "2"), ("C1", "2"), ("C2", "2")];
    let body = wrote(&path, rail("GND", &pins)).await;
    assert_eq!(kinds(&body), ["single", "single", "bar"], "{body}");
    for group in 0..2 {
        let reason = body["groups"][group]["not_joined_reason"].as_str().unwrap();
        assert!(reason.contains("wire"), "{reason}");
        assert!(reason.contains("SIG"), "{reason}");
        assert!(reason.contains("(199.39, 107.95)"), "{reason}");
    }
    assert_eq!(body["groups"][2]["not_joined_reason"], Value::Null);
    assert_eq!(
        points(&path, "power:GND"),
        [(195.58, 105.41), (203.2, 105.41), (165.1, 107.95)]
    );
    assert_eq!(wires(&path).len(), 1 + 3);
}

/// Every kind of item the bar or a stub of R1 and R2 can touch.
#[tokio::test]
async fn every_kind_of_obstacle_is_named() {
    let node = |text: &str| format!("\t{text}\n");
    let cases = [
        ("label", "label 'SIG'", label("SIG", 104.14, 107.95, "l-1")),
        ("pin", "R9 pin 1", resistor("R9", 104.14, 111.76)),
        (
            "power symbol",
            "#PWR09 pin 1",
            part("power:VCC", "#PWR09", "VCC", 104.14, 107.95),
        ),
        ("sheet pin", "sheet pin", sheet_block("OUT", 104.14, 107.95)),
        (
            "junction",
            "junction",
            node("(junction (at 104.14 107.95) (diameter 0) (color 0 0 0 0) (uuid \"j-1\"))"),
        ),
        (
            "no-connect",
            "no-connect",
            node("(no_connect (at 104.14 107.95) (uuid \"n-1\"))"),
        ),
        (
            "bus",
            "bus",
            node("(bus (pts (xy 104.14 100) (xy 104.14 120)) (uuid \"b-1\"))"),
        ),
        (
            "bus entry",
            "bus entry",
            node("(bus_entry (at 104.14 107.95) (size 2.54 2.54) (uuid \"e-1\"))"),
        ),
        (
            "bus entry of unknown size",
            "bus entry whose ends cannot be read",
            node("(bus_entry (at 200 150) (uuid \"e-1\"))"),
        ),
        (
            "crossing wire",
            "wire",
            wire(104.14, 100.0, 104.14, 120.0, "w-1"),
        ),
        (
            "diagonal wire",
            "wire",
            wire(101.6, 104.14, 109.22, 111.76, "w-1"),
        ),
        (
            "wire along the bar",
            "wire",
            wire(102.87, 107.95, 104.14, 107.95, "w-1"),
        ),
        (
            "wire across a stub",
            "wire",
            wire(99.06, 106.68, 104.14, 106.68, "w-1"),
        ),
        (
            "wire just off the bar",
            "wire",
            wire(102.87, 107.955, 104.14, 107.955, "w-1"),
        ),
    ];
    for (case, named, item) in cases {
        let mut items = row(2, 7.62);
        items.push(item);
        let (_dir, path) = fixture(&sheet(&items));
        let body = wrote(&path, rail("GND", &LOWER[..2])).await;
        assert_eq!(kinds(&body), ["single", "single"], "{case}: {body}");
        let reason = body["groups"][0]["not_joined_reason"].as_str().unwrap();
        assert!(reason.contains(named), "{case}: {reason}");
        assert_eq!(
            points(&path, "power:GND"),
            [(101.6, 105.41), (109.22, 105.41)],
            "{case}"
        );
    }
}

/// A wire of R1's own net may leave its pin at an angle, and may not run out
/// along the stub.
#[tokio::test]
async fn a_wire_of_a_requested_pin_blocks_the_bar_only_along_it() {
    for (case, item, expected) in [
        (
            "sideways",
            wire(101.6, 105.41, 96.52, 105.41, "w-1"),
            vec!["bar"],
        ),
        (
            "at a small angle to the stub",
            wire(101.6, 105.41, 102.1, 107.95, "w-1"),
            vec!["bar"],
        ),
        (
            "along the stub",
            wire(101.6, 105.41, 101.6, 115.57, "w-1"),
            vec!["single", "single"],
        ),
        (
            "a short way along the stub",
            wire(101.6, 105.41, 101.6, 105.43, "w-1"),
            vec!["single", "single"],
        ),
    ] {
        let mut items = row(2, 7.62);
        items.push(item);
        let (_dir, path) = fixture(&sheet(&items));
        let body = wrote(&path, rail("GND", &LOWER[..2])).await;
        assert_eq!(kinds(&body), expected, "{case}: {body}");
    }
}

/// Two rows that face each other 5.08 mm apart would share one bar line. The
/// second keeps clear of the bar the call has just planned.
#[tokio::test]
async fn a_bar_planned_earlier_in_the_call_is_an_obstacle() {
    let mut items = row(2, 7.62);
    items.push(resistor("R3", 101.6, 114.3));
    items.push(resistor("R4", 109.22, 114.3));
    let (_dir, path) = fixture(&sheet(&items));
    let pins = [("R1", "2"), ("R2", "2"), ("R3", "1"), ("R4", "1")];
    let body = wrote(&path, rail("GND", &pins)).await;
    assert_eq!(kinds(&body), ["bar", "single", "single"], "{body}");
    let reason = body["groups"][1]["not_joined_reason"].as_str().unwrap();
    assert!(reason.contains("another bar of this call"), "{reason}");
}

/// A flag names no net, so a bar would join nets the caller did not ask to
/// join.
#[tokio::test]
async fn a_flag_is_never_put_on_a_bar() {
    let (_dir, path) = fixture(&sheet(&row(2, 7.62)));
    let body = wrote(&path, rail("PWR_FLAG", &LOWER[..2])).await;
    assert_eq!(kinds(&body), ["single", "single"], "{body}");
    let reason = body["groups"][0]["not_joined_reason"].as_str().unwrap();
    assert!(reason.contains("names no net"), "{reason}");
    assert!(wires(&path).is_empty());
}

// ─── 6: refusals inside a bar ────────────────────────────────────────────────

/// R2 is on `SIG`. The bar would join all three, and only R2 is at fault.
#[tokio::test]
async fn only_the_pin_with_another_name_is_blamed_for_its_bar() {
    let mut items = row(3, 7.62);
    items.push(label("SIG", 109.22, 105.41, "l-sig"));
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("GND", &LOWER[..3]);
    let (body, failures) = refused(&path, args.clone(), "would_join_nets").await;
    assert_eq!(failures, failing(&[(1, "would_join_nets")]), "{body}");
    assert_eq!(body["error"]["nets"], json!(["GND", "SIG"]), "{body}");

    let body = wrote(&path, with(args, "allow_join", json!(true))).await;
    assert_eq!(kinds(&body), ["bar"], "{body}");
    assert_eq!(body["joins"][0]["pins"], json!([1]), "{body}");
}

/// R1 pin 2 is on a `GND` label whose net leaves through sheet pin `RETURN`.
/// Every new GND symbol joins that net by name, so both pins are at fault.
#[tokio::test]
async fn a_conflict_on_the_rail_itself_blames_the_whole_bar() {
    let mut items = row(2, 7.62);
    items.extend([
        label("GND", 101.6, 105.41, "l-gnd"),
        label("GND", 101.6, 50.8, "l-gnd-2"),
        wire(101.6, 50.8, 165.1, 50.8, "w-return"),
        sheet_block("RETURN", 165.1, 50.8),
    ]);
    let (_dir, path) = fixture(&sheet(&items));
    let args = rail("GND", &LOWER[..2]);
    let (body, failures) = refused(&path, args, "would_join_nets").await;
    let both = failing(&[(0, "would_join_nets"), (1, "would_join_nets")]);
    assert_eq!(failures, both, "{body}");
}

/// `Dev:WIDE` has two pins facing down 7.62 mm apart. Placed here, pin 2 is
/// past KiCad's coordinate limit, and so would be its stub.
#[tokio::test]
async fn a_bar_that_leaves_the_coordinate_range_is_refused() {
    const WIDE: &str = "\t\t(symbol \"Dev:WIDE\"\n\
         \t\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\
         \t\t\t(property \"Value\" \"WIDE\" (at 0 0 0))\n\
         \t\t\t(symbol \"WIDE_1_1\"\n\
         \t\t\t\t(pin passive line (at 0 -3.81 90) (length 1.27) (name \"A\") (number \"1\"))\n\
         \t\t\t\t(pin passive line (at 7.62 -3.81 90) (length 1.27) (name \"B\") (number \"2\"))\n\
         \t\t\t)\n\t\t)\n";
    let items = [part("Dev:WIDE", "U1", "WIDE", 151841.58, 101.6)];
    let (_dir, path) = fixture(&super::role_tests::sheet_with(WIDE, &items));
    let args = rail("GND", &[("U1", "1"), ("U1", "2")]);
    let (body, failures) = refused(&path, args, "plan_blocked").await;
    assert_eq!(failures.len(), 2, "{body}");
    assert!(body.to_string().contains("range"), "{body}");
}

// ─── 7, 7a: calling again ────────────────────────────────────────────────────

/// Delete every GND symbol from the sheet, as a hand edit would.
fn delete_gnd_symbols(path: &Path) {
    let source = read(path);
    let mut sch = konnect_schematic_editor::Schematic::from_source(path, &source).unwrap();
    sch.symbols.retain(|symbol| symbol.lib_id != "power:GND");
    std::fs::write(path, sch.to_source()).unwrap();
}

#[tokio::test]
async fn the_same_bar_twice_writes_once() {
    let (_dir, path) = fixture(&sheet(&row(3, 7.62)));
    wrote(&path, rail("GND", &LOWER[..3])).await;
    let first = read(&path);
    let second = body(&call(&path, rail("GND", &LOWER[..3])).await);
    assert_eq!(read(&path), first);
    assert_eq!(second["outcome"]["written"], false, "{second}");
    assert_eq!(second["already_connected"].as_array().unwrap().len(), 3);
}

/// 7a: only the symbol is gone. The bar is not drawn again.
#[tokio::test]
async fn a_bar_without_its_symbol_gets_only_the_symbol_back() {
    let (_dir, path) = fixture(&sheet(&row(3, 7.62)));
    wrote(&path, rail("GND", &LOWER[..3])).await;
    delete_gnd_symbols(&path);
    assert!(points(&path, "power:GND").is_empty());
    let (drawn, dots) = (wires(&path), junctions(&path));
    assert_eq!((drawn.len(), dots.len()), (4, 1));

    let body = wrote(&path, rail("GND", &LOWER[..3])).await;
    assert_eq!(points(&path, "power:GND"), [(109.22, 105.41)]);
    assert_eq!((wires(&path), junctions(&path)), (drawn, dots));
    assert_eq!(kinds(&body), ["single"], "{body}");
    assert_eq!(body["groups"][0]["not_joined_reason"], Value::Null);
}

/// R1 faces up above R2, which faces down, on one wire. The order of the
/// call does not move the symbol.
#[tokio::test]
async fn the_order_of_the_call_does_not_move_the_symbol() {
    let items = [
        resistor("R1", 101.6, 101.6),
        wire(101.6, 97.79, 96.52, 97.79, "w-1"),
        wire(96.52, 97.79, 96.52, 105.41, "w-2"),
        wire(96.52, 105.41, 101.6, 105.41, "w-3"),
    ];
    for pins in [[("R1", "1"), ("R1", "2")], [("R1", "2"), ("R1", "1")]] {
        let (_dir, path) = fixture(&sheet(&items));
        wrote(&path, rail("GND", &pins)).await;
        assert_eq!(points(&path, "power:GND"), [(101.6, 97.79)], "{pins:?}");
    }
}

/// Pins that wiring already joins never take part in a new bar, whatever is
/// next to them.
#[tokio::test]
async fn a_surviving_bar_does_not_grow_a_second_one() {
    let mut items = surviving_bar();
    items.push(resistor("R4", 134.62, 101.6));
    let (_dir, path) = fixture(&sheet(&items));
    let body = wrote(&path, rail("GND", &LOWER)).await;
    assert_eq!(kinds(&body), ["single", "single"], "{body}");
    assert_eq!(
        points(&path, "power:GND"),
        [(114.3, 105.41), (134.62, 105.41)]
    );
}
