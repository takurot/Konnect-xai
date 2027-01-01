//! Edge cases of a block move: how KiCad loads and rounds geometry, and sheets
//! that leave something in doubt.

use super::*;

#[tokio::test]
async fn a_computed_corner_on_the_edge_of_the_box_is_inside() {
    // 0.1 + 0.2 is above 0.3 in floating point.
    let source = with_items("(sheet (at 0.1 0.1) (size 0.2 0.2) (uuid \"u-sheet\"))");
    let (response, _) = moved(&source, [0.0, 0.0, 0.3, 0.3], 2.54, 2.54).await;
    assert_eq!(response["items_moved"]["sheet"], 1, "{response}");
}

#[tokio::test]
async fn an_offset_wider_than_half_the_range_is_allowed() {
    let source = with_items("(text \"far\" (at -100000 10 0) (uuid \"u-far\"))");
    let (_, after) = moved(&source, [-100_001.0, 0.0, -99_999.0, 20.0], 200_000.0, 0.0).await;
    assert!(after.contains("(at 100000 10 0) (uuid \"u-far\")"));
}

#[tokio::test]
async fn a_rule_area_whose_outline_cuts_the_box_blocks_the_move() {
    let source = with_items(
        "(rule_area (polyline (pts (xy 190 90) (xy 210 90) (xy 190 110)) (uuid \"u-area\"))) \
         (text \"note\" (at 200 100 0) (uuid \"u-note\"))",
    );
    let reasons = blocked(&source, [198.0, 98.0, 202.0, 102.0], 0.0, 2.54).await;
    assert_reason(&reasons, &["rule_area"]);
}

#[tokio::test]
async fn an_unreadable_angle_or_missing_anchor_blocks_the_move() {
    for angle in ["NaN", "sideways"] {
        let odd = placed("Device:R", "R30", 203.2, 110.49)
            .replace("110.49 0)", &format!("110.49 {angle})"));
        let reasons = blocked(&with_items(&odd), BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["symbol", "u-R30"]);
    }
    let field = "(property \"Intersheetrefs\" \"\" (at 200 100 0))";
    let label = format!("(global_label \"Z\" {field} (uuid \"u-label\"))");
    let reasons = blocked(&with_items(&label), BLOCK, 0.0, 50.8).await;
    assert_reason(&reasons, &["global_label", "u-label", "position"]);
}

#[tokio::test]
async fn a_field_written_before_the_anchor_is_not_the_anchor() {
    let label = "(global_label \"Z\" (property \"Intersheetrefs\" \"\" (at 20 20 0)) \
                 (at 200 100 0) (uuid \"u-label\"))";
    let (response, after) = moved(&with_items(label), LOOSE, 0.0, 2.54).await;
    assert_eq!(response["items_moved"]["global_label"], 1, "{response}");
    assert!(after.contains("(at 20 22.54 0)) (at 200 102.54 0)"));
}

/// KiCad loads a point past its limit at the limit, so nothing read from the
/// file says where such an item is.
#[tokio::test]
async fn an_item_out_of_kicads_range_blocks_the_move() {
    let source = with_items(&wire(200_000.0, 0.0, 200_000.0, 20.0));
    let reasons = blocked(&source, BLOCK, 0.0, 50.8).await;
    assert_reason(&reasons, &["wire", "range"]);
}

/// KiCad rounds the anchor and the size of a bus entry on their own.
#[tokio::test]
async fn a_bus_entry_ends_where_kicad_loads_it() {
    let source = with_items(&format!(
        "{} (bus_entry (at 200.00004 100) (size 2.54004 2.54) (uuid \"u-entry\"))",
        wire(202.54, 130.0, 202.54, 140.0)
    ));
    let reasons = blocked(&source, [199.0, 99.0, 204.0, 104.0], 0.0, 30.0).await;
    assert_reason(&reasons, &["touch", "bus_entry", "(202.54, 132.54)"]);
}

/// The same for a symbol's origin and its pin offsets (pin 2 of `Device:R` is
/// 3.81 below the origin).
#[tokio::test]
async fn a_pin_ends_where_kicad_loads_it() {
    let source = with_items(&format!(
        "{} {}",
        placed("Device:R", "R30", 200.00004, 100.00004),
        wire(200.0, 103.81, 230.0, 103.81)
    ));
    let reasons = blocked(&source, [199.0, 99.0, 201.0, 101.0], 0.0, 2.54).await;
    assert_reason(&reasons, &["detach", "R30", "(200, 103.81)"]);
}

#[tokio::test]
async fn a_symbol_that_leaves_its_pins_in_doubt_blocks_the_move() {
    for selector in ["(unit bad)", "(unit 1.5)", "(unit 1) (body_style bad)"] {
        let odd = placed("Device:R", "R30", 203.2, 110.49).replace("(unit 1)", selector);
        let reasons = blocked(&with_items(&odd), BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["u-R30", "unit"]);
    }
    // A pin line of unknown length, and an offset KiCad would clamp on load.
    for pin in [
        "(at 0 0 0) (length bad)",
        "(at 160000 0 0) (length 1)",
        "(at 0 0 sideways) (length 1)",
    ] {
        let definition = format!(
            "(symbol \"X:ODD\" (symbol \"ODD_1_1\" (pin passive line {pin} \
             (name \"~\") (number \"1\"))))"
        );
        let source = with_symbol(&definition, &placed("X:ODD", "U30", -10_000.0, 110.49));
        let reasons = blocked(&source, BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["U30", "pin geometry"]);
    }
}

#[tokio::test]
async fn items_that_only_look_close_do_not_block_the_move() {
    // The corner of a triangle's bounding box, and the middle of a bus entry.
    let triangle = "(rule_area (polyline (pts (xy 190 90) (xy 212 90) (xy 190 112)) \
                    (uuid \"u-area\"))) (text \"note\" (at 208 108 0) (uuid \"u-note\"))";
    moved(
        &with_items(triangle),
        [206.0, 106.0, 210.0, 110.0],
        0.0,
        2.54,
    )
    .await;
    let entry = "(bus_entry (at 200 120) (size 2.54 2.54) (uuid \"u-entry\")) \
                 (label \"Z\" (at 201.27 101.27 0) (uuid \"u-z\"))";
    moved(&with_items(entry), [201.0, 101.0, 202.0, 102.0], 0.0, 20.0).await;
}

/// A gap smaller than KiCad's rounding does not show that a symbol is clear of
/// a rule area.
#[tokio::test]
async fn a_rule_area_a_rounding_step_away_blocks_the_move() {
    let body = "(symbol \"X:BOX\" (symbol \"BOX_1_1\" (rectangle (start 0 0) (end 1.00006 1))))";
    let symbol = "(symbol (lib_id \"X:BOX\") (at 200.00006 100 0) (unit 1) (uuid \"u-U30\"))";
    let source = with_symbol(
        body,
        &format!("{} {symbol}", area(201.00014, 110.0, 206.0, 118.0)),
    );
    let reasons = blocked(&source, [199.0, 99.0, 201.0, 101.0], 0.0, 12.7).await;
    assert_reason(&reasons, &["rule_area", "u-U30"]);
}

#[tokio::test]
async fn a_circle_that_just_fits_the_box_moves() {
    let source = with_items("(circle (center 0.1 0.1) (radius 0.2) (uuid \"u-circle\"))");
    let (response, _) = moved(&source, [-0.1, -0.1, 0.3, 0.3], 2.54, 2.54).await;
    assert_eq!(response["items_moved"]["circle"], 1, "{response}");
}

#[tokio::test]
async fn an_item_that_only_meets_the_edge_of_the_box_crosses_it() {
    for (item, area, kind) in [
        // The wire meets one corner of the box.
        (wire(0.1, 0.0, 0.5, 0.4), [0.4, 0.0, 0.5, 0.3], "wire"),
        (
            "(sheet (at 210 92) (size 4 4) (uuid \"u-sheet\"))".to_owned(),
            [200.0, 90.0, 210.0, 100.0],
            "sheet",
        ),
    ] {
        let reasons = blocked(&with_items(&item), area, 0.0, 2.54).await;
        assert_reason(&reasons, &[kind, "crosses the edge"]);
    }
    let source = with_items("(rectangle (start 210 92) (end 214 96) (uuid \"u-box\"))");
    let (response, _) = moved(&source, [200.0, 90.0, 210.0, 100.0], 0.0, 2.54).await;
    assert_eq!(response["drawings_left"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn an_incomplete_drawing_blocks_the_move() {
    for item in [
        "(rectangle (start 200 100) (uuid \"u-odd\"))",
        "(text_box \"a\" (at 200 100 0) (uuid \"u-odd\"))",
        "(polyline (pts) (uuid \"u-odd\"))",
        "(bezier (pts (xy 200 100)) (uuid \"u-odd\"))",
    ] {
        let reasons = blocked(&with_items(item), BLOCK, 0.0, 50.8).await;
        assert_reason(&reasons, &["u-odd", "position"]);
    }
}

/// A pin line can reach a rule area that neither its tip nor the body reaches.
#[tokio::test]
async fn a_pin_line_over_a_rule_area_blocks_the_move() {
    let pin_only = "(symbol \"X:PIN\" (symbol \"PIN_1_1\" (pin passive line (at 0 0 0) \
                    (length 25.4) (name \"~\") (number \"1\"))))";
    let source = with_symbol(
        pin_only,
        &format!(
            "{} {}",
            area(210.82, 105.41, 215.9, 115.57),
            placed("X:PIN", "U30", 195.58, 97.79)
        ),
    );
    let reasons = blocked(&source, [195.0, 97.0, 196.0, 98.0], 0.0, 12.7).await;
    assert_reason(&reasons, &["rule_area", "U30"]);
}

#[tokio::test]
async fn a_long_list_of_reasons_is_cut() {
    let wires: String = (0..40)
        .map(|n| {
            wire(
                195.0,
                91.0 + f64::from(n) * 0.5,
                230.0,
                91.0 + f64::from(n) * 0.5,
            )
        })
        .collect();
    let reasons = blocked(&with_items(&wires), LOOSE, 0.0, 2.54).await;
    assert_eq!(reasons.len(), 21, "{reasons:#?}");
    assert!(reasons[20].contains("more"), "{reasons:#?}");
}

#[tokio::test]
async fn a_symbol_with_a_doubtful_unit_blocks_the_move() {
    let symbol = placed("Device:R", "R30", 203.2, 110.49);
    // `Device:R` has no unit 2, so it would seem to have no pins.
    let missing = symbol.replace("(unit 1)", "(unit 2)");
    let reasons = blocked(&with_items(&missing), BLOCK, 0.0, 50.8).await;
    assert_reason(&reasons, &["u-R30", "pin geometry"]);
}

/// KiCad shows the unit that the sheet path of the open project names, and a
/// sheet can keep paths of several projects. The pins of every named unit count.
#[tokio::test]
async fn the_units_of_every_sheet_instance_count() {
    let pin = |x: i32| {
        format!("(pin passive line (at {x} 0 0) (length 1) (name \"~\") (number \"{x}\"))")
    };
    let definition = format!(
        "(symbol \"X:TWO\" (symbol \"TWO_1_1\" {}) (symbol \"TWO_2_1\" {}))",
        pin(-5),
        pin(5)
    );
    let symbol = |units: [u32; 2]| {
        let paths = units.map(|unit| {
            format!("(project \"p{unit}\" (path \"/a\" (reference \"U30\") (unit {unit})))")
        });
        let placed = placed("X:TWO", "U30", 200.0, 100.0);
        format!(
            "{} (instances {}))",
            placed.strip_suffix(')').unwrap(),
            paths.concat()
        )
    };
    // The wire ends on the pin of unit 2; the placement itself says unit 1.
    let wire = wire(205.0, 100.0, 230.0, 100.0);
    let only = [199.0, 99.0, 201.0, 101.0];
    let source = with_symbol(&definition, &format!("{} {wire}", symbol([1, 2])));
    let reasons = blocked(&source, only, 0.0, 2.54).await;
    assert_reason(&reasons, &["detach", "U30", "(205, 100)"]);
    let source = with_symbol(&definition, &format!("{} {wire}", symbol([1, 1])));
    moved(&source, only, 0.0, 2.54).await;
    // KiCad 6 keeps the units in one table on the root sheet.
    let table = "(symbol_instances (path \"/a/u-U30\" (reference \"U30\") (unit 2)))";
    let source = with_symbol(&definition, &format!("{} {wire} {table}", symbol([1, 1])));
    let reasons = blocked(&source, only, 0.0, 2.54).await;
    assert_reason(&reasons, &["detach", "U30", "(205, 100)"]);
    let source = with_symbol(&definition, &symbol([1, 3]));
    let reasons = blocked(&source, only, 0.0, 2.54).await;
    assert_reason(&reasons, &["U30", "pin geometry"]);
}

/// A custom font can be wider than the stroke font the reach is sized for.
#[tokio::test]
async fn text_in_a_custom_font_near_a_rule_area_blocks_the_move() {
    let symbol = placed("Device:R", "R30", 218.44, 110.49)
        .replace("(font (size", "(font (face \"Wide\") (size");
    let source = with_items(&format!("{} {symbol}", area(195.58, 95.25, 200.66, 127.0)));
    let reasons = blocked(&source, [217.0, 100.0, 220.0, 120.0], 0.0, 2.54).await;
    assert_reason(&reasons, &["rule_area", "R30"]);
}

/// A reused sheet can show a longer reference than the saved field holds.
#[tokio::test]
async fn the_longest_reference_near_a_rule_area_counts() {
    let symbol = |shown: &str| {
        format!(
            "{} (instances (project \"p\" (path \"/a\" (reference \"{shown}\") (unit 1)))))",
            placed("Device:R", "R30", 218.44, 110.49)
                .strip_suffix(')')
                .unwrap()
        )
    };
    let region = area(195.58, 95.25, 200.66, 127.0);
    let only = [217.0, 100.0, 220.0, 120.0];
    let source = with_items(&format!("{region} {}", symbol(&"R".repeat(30))));
    let reasons = blocked(&source, only, 0.0, 2.54).await;
    assert_reason(&reasons, &["rule_area", "R30"]);
    let source = with_items(&format!("{region} {}", symbol("R31")));
    moved(&source, only, 0.0, 2.54).await;
}
