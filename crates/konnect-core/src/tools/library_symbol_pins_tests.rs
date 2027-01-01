//! `edit_library_symbol`: pin edits of one symbol in a `.kicad_sym`
//! (issue #30, slice S3).

use super::library_drill_tests::{body, refused_field};
use super::library_symbol_edit_tests::Library;
use super::library_symbol_tests::clauses;
use super::symbol_edit::{plan_edit, published, SymbolEdit};
use super::*;
use serde_json::Value;

/// `Dual` shows its supply pins 8 and 4 on both units, and its unit 1 has two
/// body styles. Pin 4 of unit 1 is stacked with pin 9, a second ground.
const LIB: &str = r#"(kicad_symbol_lib
	(version 20251024)
	(generator "kicad_symbol_editor")
	(generator_version "10.0")
	(symbol "Dual"
		(duplicate_pin_numbers_are_jumpers no)
		(property "Reference" "U" (at 0 0 0))
		(property "Value" "Dual" (at 0 0 0))
		(property "MPN" "(pin input line (at 1 2 0))" (at 0 0 0))
		(symbol "Dual_0_1"
			(rectangle (start -5.08 5.08) (end 5.08 -5.08))
		)
		(symbol "Dual_1_1"
			(pin input line
				(at -7.62 2.54 0)
				(length 2.54)
				(name "IN" (effects (font (size 1 1))))
				(number "3" (effects (font (size 1 1))))
				(alternate "ALT" output clock)
			)
			(pin power_in line
				(at 0 7.62 270)
				(length 2.54)
				(name "VCC")
				(number "8")
			)
			(pin power_in line
				(at 0 -7.62 90)
				(length 2.54)
				(name "GND")
				(number "4")
			)
			(pin power_in line
				(at 0 -7.62 90)
				(length 2.54)
				(hide yes)
				(name "GND")
				(number "9")
			)
		)
		(symbol "Dual_1_2"
			(pin input line
				(at -10.16 2.54 0)
				(length 2.54)
				(name "IN")
				(number "3")
			)
		)
		(symbol "Dual_2_1"
			(pin input line
				(at -7.62 0 0)
				(length 2.54)
				(name "IN2")
				(number "5")
			)
			(pin power_in line
				(at 0 7.62 270)
				(length 2.54)
				(name "VCC")
				(number "8")
			)
			(pin power_in line
				(at 0 -7.62 90)
				(length 2.54)
				(name "GND")
				(number "4")
			)
		)
	)
	(symbol "Variant"
		(extends "Dual")
		(property "Value" "Variant" (at 0 0 0))
	)
	(symbol "VariantB"
		(extends "Variant")
		(property "Value" "VariantB" (at 0 0 0))
	)
)
"#;

async fn edit(library: &Library, pins: Value) -> Value {
    library.edit("Dual", json!({ "pins": pins })).await
}

async fn blocked(library: &Library, pins: Value) -> String {
    let reasons = library.blocked("Dual", json!({ "pins": pins })).await;
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    reasons.into_iter().next().unwrap()
}

/// `LIB` with each `(from, to)` applied once, which must change it.
fn with(changes: &[(&str, &str)]) -> String {
    changes.iter().fold(LIB.to_string(), |text, (from, to)| {
        let changed = text.replacen(from, to, 1);
        assert_ne!(changed, text, "{from}");
        changed
    })
}

#[tokio::test]
async fn one_pin_takes_every_setting_and_keeps_the_rest_of_its_text() {
    for newline in ["\n", "\r\n"] {
        let library = Library::new(&LIB.replace('\n', newline));
        let response = edit(
            &library,
            json!([{"number": "3", "body_style": 1, "set": {
                "number": "13", "name": "~{RST} \"(at 1 2)\" a\\b", "type": "output",
                "style": "inverted", "x": -12.7, "y": 0, "angle": 90, "length": 5.08, "hide": true
            }}]),
        )
        .await;
        let expected = with(&[
            ("(pin input line\n", "(pin output inverted\n"),
            ("(at -7.62 2.54 0)", "(at -12.7 0 90)"),
            ("(length 2.54)", "(length 5.08)\n\t\t\t\t(hide yes)"),
            (r#"(name "IN" "#, r#"(name "~{RST}_\"(at_1_2)\"_a\\b" "#),
            (r#"(number "3" "#, r#"(number "13" "#),
        ]);
        assert_eq!(library.text(), expected.replace('\n', newline));
        assert_eq!(response["changed"], true, "{response}");
        // KiCad reads a space in a pin name as an underscore.
        assert_eq!(
            response["changed_pins"],
            json!([{
                "unit": 1, "body_style": 1, "number": "13",
                "name": "~{RST}_\"(at_1_2)\"_a\\b", "type": "output", "style": "inverted",
                "x": -12.7, "y": 0.0, "angle": 90.0, "length": 5.08, "hide": true,
                "was": {
                    "number": "3", "name": "IN", "type": "input", "style": "line",
                    "x": -7.62, "y": 2.54, "angle": 0.0, "length": 2.54, "hide": false
                }
            }])
        );
    }
}

#[tokio::test]
async fn duplicate_power_pins_are_hidden_on_the_unit_named() {
    let library = Library::new(LIB);
    let response = edit(
        &library,
        json!([
            {"number": "8", "unit": 2, "set": {"hide": true}},
            {"number": "4", "unit": 2, "set": {"hide": true}}
        ]),
    )
    .await;
    let (before, unit_2) = LIB.split_at(LIB.find("(symbol \"Dual_2_1\"").unwrap());
    let hidden = |text: &str, angle: &str| {
        let at = format!("{angle})\n\t\t\t\t(length 2.54)");
        text.replacen(&at, &format!("{at}\n\t\t\t\t(hide yes)"), 1)
    };
    let expected = format!("{before}{}", hidden(&hidden(unit_2, "270"), "90"));
    assert_eq!(library.text(), expected);
    assert_eq!(response["moved_pins"], json!([]), "{response}");
    // Showing them again restores the file.
    let pins = ["8", "4"].map(|n| json!({"number": n, "unit": 2, "set": {"hide": false}}));
    edit(&library, json!(pins)).await;
    assert_eq!(library.text(), LIB);
}

/// Wires attach at pin positions, so a placed copy is not refreshed without
/// `allow_pin_moves` once a pin has another number or position.
#[tokio::test]
async fn pins_a_wire_could_lose_are_reported_as_moved() {
    for (set, moved) in [
        (json!({"x": -10.16}), json!(["5"])),
        (json!({"number": "6"}), json!(["6"])),
        (
            json!({"angle": 180, "length": 1.27, "type": "output"}),
            json!([]),
        ),
    ] {
        let library = Library::new(LIB);
        let response = edit(&library, json!([{"number": "5", "set": set}])).await;
        assert_eq!(response["moved_pins"], moved, "{response}");
        let advice = response["placed_symbols"].as_str().unwrap();
        assert_eq!(advice.contains("allow_pin_moves"), moved != json!([]));
    }
}

#[tokio::test]
async fn a_pin_moved_onto_another_reports_the_pins_it_now_touches() {
    let library = Library::new(LIB);
    let response = edit(
        &library,
        json!([{"number": "5", "set": {"x": 0, "y": 7.62}}]),
    )
    .await;
    assert_eq!(response["changed_pins"][0]["same_point_as"], json!(["8"]));
}

#[tokio::test]
async fn a_pin_edit_names_the_symbols_that_share_the_pins() {
    let library = Library::new(LIB);
    let response = edit(&library, json!([{"number": "5", "set": {"name": "B"}}])).await;
    assert_eq!(
        response["pins_shared_with"],
        json!(["Variant", "VariantB"]),
        "{response}"
    );
    let response = library
        .edit("Dual", json!({"properties": {"description": "x"}}))
        .await;
    assert_eq!(response["pins_shared_with"], json!([]));
}

#[tokio::test]
async fn a_derived_symbol_is_refused_and_names_the_owner_of_its_pins() {
    let library = Library::new(LIB);
    let pins = json!({"pins": [{"number": "5", "set": {"name": "B"}}]});
    for symbol in ["Variant", "VariantB"] {
        let reasons = library.blocked(symbol, pins.clone()).await;
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(reasons[0].starts_with("not_own_pins: "), "{reasons:?}");
        assert!(reasons[0].contains("edit 'Dual' instead"), "{reasons:?}");
    }
    let library = Library::new(&with(&[("(extends \"Dual\")", "(extends \"Gone\")")]));
    let reasons = library.blocked("VariantB", pins).await;
    assert!(reasons[0].contains("'Gone'"), "{reasons:?}");
}

#[tokio::test]
async fn a_selector_that_does_not_name_one_pin_is_refused_with_the_candidates() {
    let library = Library::new(LIB);
    for (pin, expected) in [
        (json!({"number": "8"}), ["unit 1", "unit 2"]),
        (json!({"number": "3"}), ["body style 1", "body style 2"]),
        (json!({"number": "77"}), ["'77'", "no pin"]),
        (json!({"number": "5", "unit": 1}), ["'5'", "no pin"]),
        (json!({"number": "5", "name": "IN"}), ["'5'", "no pin"]),
    ] {
        let mut pin = pin;
        pin["set"] = json!({"name": "X"});
        let reason = blocked(&library, json!([pin])).await;
        for part in expected {
            assert!(reason.contains(part), "{reason}");
        }
    }
}

/// KiCad's own libraries have a few symbols that use one number twice by
/// mistake. The name tells the two apart.
#[tokio::test]
async fn a_number_used_twice_in_a_unit_can_be_corrected() {
    let library = Library::new(&with(&[("(number \"5\")", "(number \"8\")")]));
    edit(
        &library,
        json!([{"number": "8", "name": "IN2", "set": {"number": "5"}}]),
    )
    .await;
    assert_eq!(library.text(), LIB);
    // Nothing tells these apart.
    let same = with(&[(
        "(name \"GND\")\n\t\t\t\t(number \"9\")",
        "(name \"GND\")\n\t\t\t\t(number \"4\")",
    )]);
    let reason = blocked(
        &Library::new(&same),
        json!([{"number": "4", "unit": 1, "set": {"name": "X"}}]),
    )
    .await;
    assert!(reason.contains("unit 1"), "{reason}");
}

#[tokio::test]
async fn a_number_another_pin_of_the_unit_has_is_refused() {
    let library = Library::new(LIB);
    let renumber =
        |from: &str, to: &str| json!([{"number": from, "unit": 1, "set": {"number": to}}]);
    for (pins, taken) in [
        (renumber("4", "8"), "8"),
        // Two pins given one number.
        (
            json!([
                {"number": "4", "unit": 1, "set": {"number": "1"}},
                {"number": "8", "unit": 1, "set": {"number": "1"}}
            ]),
            "1",
        ),
        (
            json!([{"number": "3", "body_style": 1, "set": {"number": "9"}}]),
            "9",
        ),
    ] {
        let reasons = library.blocked("Dual", json!({ "pins": pins })).await;
        for reason in &reasons {
            assert!(reason.contains(&format!("'{taken}'")), "{reason}");
        }
    }
    // Another unit, or a body style drawn instead of this one, may share it.
    edit(&library, renumber("9", "5")).await;
    edit(
        &library,
        json!([{"number": "3", "body_style": 2, "set": {"number": "8"}}]),
    )
    .await;
    // Unit 0 is drawn with every unit.
    let shared = with(&[("Dual_2_1", "Dual_0_1")]);
    let reason = blocked(&Library::new(&shared), renumber("4", "5")).await;
    assert!(reason.contains("'5'"), "{reason}");
    let jumpers = with(&[("jumpers no", "jumpers yes")]);
    edit(&Library::new(&jumpers), renumber("4", "8")).await;
}

/// A second call would swap the numbers back.
#[tokio::test]
async fn swapping_two_numbers_is_refused_with_a_repeatable_way() {
    let in_unit = json!([
        {"number": "4", "unit": 1, "set": {"number": "8"}},
        {"number": "8", "unit": 1, "set": {"number": "4"}}
    ]);
    let across_units = json!([
        {"number": "5", "set": {"number": "9"}},
        {"number": "9", "set": {"number": "5"}}
    ]);
    // Pin 5 is numbered 8 as well, and only the names tell the two apart.
    let selected_names = json!([
        {"number": "8", "name": "IN2", "set": {"name": "VCC"}},
        {"number": "8", "name": "VCC", "unit": 2, "set": {"name": "IN2"}}
    ]);
    for (source, pins) in [
        (LIB.to_string(), in_unit.clone()),
        (with(&[("jumpers no", "jumpers yes")]), in_unit),
        (LIB.to_string(), across_units),
        (
            with(&[("(number \"5\")", "(number \"8\")")]),
            selected_names,
        ),
    ] {
        let library = Library::new(&source);
        let reasons = library.blocked("Dual", json!({ "pins": pins })).await;
        assert_eq!(reasons.len(), 2, "{reasons:?}");
        assert!(reasons[0].contains("swap"), "{reasons:?}");
    }
}

#[tokio::test]
async fn the_same_pin_edit_twice_writes_nothing_the_second_time() {
    let library = Library::new(LIB);
    let pins = json!([
        {"number": "3", "body_style": 1, "set": {"number": "1", "name": "CAN TX", "x": -7.620_04}},
        {"number": "5", "name": "IN2", "set": {"name": "RX", "angle": -90, "hide": true}}
    ]);
    edit(&library, pins.clone()).await;
    let written = library.text();
    assert!(written.contains("(at -7.62 2.54 0)"));
    let response = edit(&library, pins).await;
    assert_eq!(response["changed"], false, "{response}");
    assert_eq!(response["changed_pins"], json!([]));
    assert_eq!(response["unchanged_pins"][0]["number"], "1");
    assert_eq!(response["unchanged_pins"][1]["number"], "5");
    assert_eq!(library.text(), written);
    // Pin 1 exists, but it is not what these calls would have made of pin 3.
    for set in [
        json!({"number": "1", "name": "B"}),
        json!({"number": "1", "x": 0}),
    ] {
        let pin = json!({"number": "3", "unit": 1, "body_style": 1, "set": set});
        let reason = blocked(&library, json!([pin])).await;
        assert!(reason.contains("no pin"), "{reason}");
    }
}

/// KiCad 8 and older write the bare word, which KiCad 10 reads as well.
#[tokio::test]
async fn an_older_library_gets_the_hide_its_kicad_reads() {
    let source = with(&[("20251024", "20231120"), ("\n\t\t\t\t(hide yes)", " hide")]);
    let library = Library::new(&source);
    edit(&library, json!([{"number": "5", "set": {"hide": true}}])).await;
    let hidden = "(at -7.62 0 0)\n\t\t\t\t(length 2.54) hide\n";
    assert!(library.text().contains(hidden));
    edit(&library, json!([{"number": "5", "set": {"hide": false}}])).await;
    assert_eq!(library.text(), source);
    edit(&library, json!([{"number": "9", "set": {"hide": false}}])).await;
    assert!(!library.text().contains("hide"));
}

#[tokio::test]
async fn an_explicitly_visible_pin_is_hidden_once() {
    let source = with(&[("(hide yes)", "(hide no)")]);
    let library = Library::new(&source);
    let response = edit(&library, json!([{"number": "9", "set": {"hide": false}}])).await;
    assert_eq!(response["changed"], false);
    edit(&library, json!([{"number": "9", "set": {"hide": true}}])).await;
    assert_eq!(library.text(), LIB);
}

/// `create_symbol` takes `~` for an unnamed pin, which KiCad 10 writes empty.
#[tokio::test]
async fn a_pin_loses_its_name_with_a_tilde_or_an_empty_text() {
    for name in ["", "~"] {
        let library = Library::new(LIB);
        let pins = json!([{"number": "5", "set": {"name": name}}]);
        let response = edit(&library, pins).await;
        assert_eq!(response["changed_pins"][0]["name"], "", "{response}");
    }
}

#[tokio::test]
async fn a_bad_pin_edit_keeps_a_good_property_edit_from_being_written() {
    let library = Library::new(LIB);
    let reasons = library
        .blocked(
            "Dual",
            json!({
                "properties": {"description": "fine"},
                "rename_fields": {"Nope": "Other"},
                "pins": [
                    {"number": "5", "set": {"name": "fine"}},
                    {"number": "77", "set": {"name": "X"}}
                ]
            }),
        )
        .await;
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    let response = library
        .edit(
            "Dual",
            json!({
                "properties": {"fields": {"LCSC": "C1"}},
                "rename_fields": {"MPN": "Part"},
                "pins": [{"number": "5", "set": {"name": "B"}}]
            }),
        )
        .await;
    assert_eq!(
        response["properties"]["Part"],
        "(pin input line (at 1 2 0))"
    );
    assert_eq!(response["properties"]["LCSC"], "C1");
    assert_eq!(response["changed_pins"][0]["name"], "B");
}

#[tokio::test]
async fn one_pin_named_by_two_edits_is_refused() {
    let library = Library::new(LIB);
    let reason = blocked(
        &library,
        json!([
            {"number": "5", "set": {"name": "A"}},
            {"number": "5", "unit": 2, "set": {"name": "B"}}
        ]),
    )
    .await;
    assert!(
        reason.contains("pins[0]") && reason.contains("pins[1]"),
        "{reason}"
    );
    // A selector that finds nothing does not shift the others.
    let pins = json!([
        {"number": "77", "set": {"name": "A"}},
        {"number": "5", "set": {"name": "A"}},
        {"number": "5", "set": {"name": "B"}}
    ]);
    let reasons = library.blocked("Dual", json!({ "pins": pins })).await;
    assert!(reasons[1].starts_with("pins[1] and pins[2]"), "{reasons:?}");
}

/// KiCad would not load it, or takes the last of two clauses.
#[tokio::test]
async fn pins_this_tool_cannot_read_as_kicad_does_are_refused() {
    for change in [
        ("(number \"5\")", "(number \"5\") (number \"6\")"),
        ("(number \"5\")", ""),
        ("(at -7.62 0 0)", "(at -7.62 0)"),
        ("Dual_2_1", "Other"),
    ] {
        let library = Library::new(&with(&[change]));
        let reason = blocked(
            &library,
            json!([{"number": "3", "body_style": 1, "set": {"name": "B"}}]),
        )
        .await;
        assert!(reason.contains("symbol editor"), "{reason}");
        // Its properties are still editable.
        library
            .edit("Dual", json!({"properties": {"description": "x"}}))
            .await;
    }
}

#[tokio::test]
async fn malformed_pin_arguments_are_refused_without_writing() {
    let library = Library::new(LIB);
    let set = |set: Value| json!([{"number": "5", "set": set}]);
    for (pins, field) in [
        (json!([]), "pins"),
        (json!({}), "pins"),
        (json!(["5"]), "pins[0]"),
        (json!([{"set": {"name": "A"}}]), "pins[0].number"),
        (
            json!([{"number": 5, "set": {"name": "A"}}]),
            "pins[0].number",
        ),
        (json!([{"number": "5"}]), "pins[0].set"),
        (json!([{"number": "5", "set": {}}]), "pins[0].set"),
        (
            json!([{"number": "5", "name": "B", "x": 1, "set": {"y": 1}}]),
            "pins[0]",
        ),
        (
            json!([{"number": "5", "unit": "A", "set": {"y": 1}}]),
            "pins[0].unit",
        ),
        (
            json!([{"number": "5", "unit": -1, "set": {"y": 1}}]),
            "pins[0].unit",
        ),
        (
            json!([{"number": "5", "unit": null, "set": {"y": 1}}]),
            "pins[0].unit",
        ),
        (
            json!([{"number": "5", "body_style": 1.5, "set": {"y": 1}}]),
            "pins[0].body_style",
        ),
        (
            json!([{"number": "5", "name": 1, "set": {"y": 1}}]),
            "pins[0].name",
        ),
        (set(json!({"colour": "red"})), "pins[0].set"),
        (set(json!({"number": ""})), "pins[0].set.number"),
        (set(json!({"number": " "})), "pins[0].set.number"),
        (set(json!({"number": "~"})), "pins[0].set.number"),
        (set(json!({"number": 5})), "pins[0].set.number"),
        (set(json!({"name": null})), "pins[0].set.name"),
        (set(json!({"name": "A\nB"})), "pins[0].set.name"),
        (set(json!({"type": "not_connected"})), "pins[0].set.type"),
        (set(json!({"style": "round"})), "pins[0].set.style"),
        (set(json!({"x": "1"})), "pins[0].set.x"),
        (set(json!({"y": 151_849.0})), "pins[0].set.y"),
        (set(json!({"angle": 45})), "pins[0].set.angle"),
        (set(json!({"angle": null})), "pins[0].set.angle"),
        (set(json!({"length": -2.54})), "pins[0].set.length"),
        (set(json!({"length": 151_849.0})), "pins[0].set.length"),
        (set(json!({"hide": "yes"})), "pins[0].set.hide"),
    ] {
        let result = library.call("Dual", json!({ "pins": pins })).await;
        assert!(result.is_error, "{pins}");
        assert_eq!(refused_field(&result), field, "{pins}");
    }
    assert_eq!(library.text(), LIB);
}

#[test]
fn a_pin_that_reads_back_differently_is_an_uncertain_outcome() {
    let args = json!({"pins": [{"number": "5", "set": {"name": "B", "x": -10.16}}]});
    let edit = SymbolEdit::from_args(&args).unwrap();
    let plan = plan_edit(LIB, "Dual", &edit).unwrap().unwrap();
    let path = Path::new("/x/Parts.kicad_sym");
    let good = plan.candidate().to_string();
    published(path, &plan, Ok(good.clone())).unwrap();
    let last = good.rfind("(pin ").unwrap();
    let without_last = format!("{}(arc {}", &good[..last], &good[last + 5..]);
    for (observed, pin) in [
        (
            good.replace("(name \"B\")", "(name \"C\")"),
            "pin '5' of unit 2",
        ),
        (LIB.to_string(), "pin '5' of unit 2"),
        (good.replacen("270", "90", 1), "pin '8' of unit 1"),
        (
            good.replace("(number \"9\")", "(number \"10\")"),
            "pin '9' of unit 1",
        ),
        (
            good.replacen("(pin input line\n", "(arc\n", 1),
            "number of pins",
        ),
        (without_last, "number of pins"),
    ] {
        let refused = published(path, &plan, Ok(observed)).unwrap_err();
        let error = &body(&refused)["error"];
        assert_eq!(error["kind"], "mutation_outcome_uncertain");
        let reason = error["reason"].as_str().unwrap();
        assert!(reason.contains(pin), "{reason}");
    }
}

/// The argument uses the pin words of `create_symbol`.
#[test]
fn create_symbol_and_the_editor_share_one_pin_vocabulary() {
    let tools = tools();
    let schema = |name: &str| {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        tool.input_schema["properties"]["pins"]["items"]["properties"].clone()
    };
    let (create, edit) = (schema("create_symbol"), schema("edit_library_symbol"));
    let (create, set) = (create.as_object().unwrap(), &edit["set"]["properties"]);
    let names = |map: &serde_json::Map<String, Value>| {
        map.keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(names(create), names(set.as_object().unwrap()));
    for (name, schema) in create {
        for key in ["type", "enum"] {
            assert_eq!(set[name][key], schema[key], "{name}");
        }
        assert!(set[name].get("default").is_none(), "{name}");
    }
}

const SOURCE: &str = include_str!("../../tests/fixtures/symbol_pin_edit_source.kicad_sym");
const EDITS: &str = include_str!("../../tests/fixtures/symbol_pin_edit.args.json");

/// The library `kicad-cli sym upgrade` wrote from the edited one
/// (`symbol_pin_edit_kicad10.README.md`).
const KICAD: &str = include_str!("../../tests/fixtures/symbol_pin_edit_kicad10.kicad_sym");

#[tokio::test]
async fn kicad_keeps_every_edited_pin() {
    let library = Library::new(SOURCE);
    for mut args in serde_json::from_str::<Vec<Value>>(EDITS).unwrap() {
        let symbol = args["symbol_name"].take();
        library.edit(symbol.as_str().unwrap(), args).await;
    }
    let written = library.text();
    let kicad = clauses(KICAD);
    assert_eq!(kicad.len(), 34);
    assert_eq!(clauses(&written), kicad);
    // Negative controls: one lost or misplaced value is a difference.
    for (from, to) in [
        ("(hide yes)\n\t\t\t\t(name \"V+\"", "(name \"V+\""),
        ("tri_state", "output"),
        ("inverted", "line"),
        ("-7.62 -3.81", "-7.62 -2.54"),
        ("(length 5.08)", "(length 2.54)"),
        ("OUT_A", "OUT A"),
    ] {
        let without = written.replacen(from, to, 1);
        assert_ne!(without, written, "{from}");
        assert_ne!(clauses(&without), kicad, "{from}");
    }
}
