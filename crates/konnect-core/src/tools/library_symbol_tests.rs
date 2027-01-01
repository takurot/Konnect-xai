//! Properties and hidden pins through `create_symbol` (issue #30, slice S1).

use super::library_drill_tests::{body, ctx, refused_field};
use super::*;

fn pin(number: &str, kind: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut pin = json!({"number": number, "name": format!("P{number}"), "type": kind});
    for (key, value) in extra.as_object().unwrap() {
        pin[key] = value.clone();
    }
    pin
}

fn library(source: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Parts.kicad_sym");
    if let Some(source) = source {
        std::fs::write(&path, source).unwrap();
    }
    (dir, path)
}

/// Create symbol `X` with `extra` arguments in the library at `path`.
async fn create(path: &Path, extra: serde_json::Value) -> CallToolResult {
    let mut args = json!({
        "library_path": path, "name": "X", "reference_prefix": "U",
        "pins": [pin("1", "input", json!({}))]
    });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    handle_create_symbol(&args, &ctx()).await.unwrap()
}

async fn created(extra: serde_json::Value) -> (serde_json::Value, String) {
    let (_dir, path) = library(None);
    let result = create(&path, extra).await;
    assert!(!result.is_error, "{}", body(&result));
    (body(&result), std::fs::read_to_string(&path).unwrap())
}

/// `get_symbol_info` of symbol `X`, found through a project library table.
async fn info(path: &Path) -> serde_json::Value {
    let project = path.parent().unwrap();
    std::fs::write(
        project.join("sym-lib-table"),
        "(sym_lib_table (version 7)\n  (lib (name \"Parts\")(type \"KiCad\")(uri \"${KIPRJMOD}/Parts.kicad_sym\")(options \"\")(descr \"\"))\n)",
    )
    .unwrap();
    let args = json!({"lib_id": "Parts:X", "project_dir": project});
    let result = handle_get_symbol_info(&args, &ctx()).await.unwrap();
    assert!(!result.is_error, "{}", body(&result));
    body(&result)
}

#[tokio::test]
async fn every_property_reads_back_through_get_symbol_info() {
    let (_dir, path) = library(None);
    let result = create(
        &path,
        json!({
            "datasheet": "https://example.com/x.pdf",
            "footprint": "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
            "description": "Dual \"rail\" amp",
            "keywords": "dual opamp",
            "fp_filters": ["SOIC*3.9x4.9mm*", "DIP*W7.62mm*"],
            "fields": {"LCSC": "C7950", "MPN": "LM358DR", "Notes": ""}
        }),
    )
    .await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(
        info(&path).await["properties"],
        json!({
            "Reference": "U", "Value": "X",
            "Footprint": "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
            "Datasheet": "https://example.com/x.pdf",
            "Description": "Dual \"rail\" amp",
            "LCSC": "C7950", "MPN": "LM358DR", "Notes": "",
            "ki_keywords": "dual opamp",
            "ki_fp_filters": "SOIC*3.9x4.9mm* DIP*W7.62mm*"
        })
    );
    assert_eq!(
        body(&result)["properties"],
        json!({
            "footprint": "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
            "datasheet": "https://example.com/x.pdf",
            "description": "Dual \"rail\" amp",
            "keywords": "dual opamp",
            "fp_filters": ["SOIC*3.9x4.9mm*", "DIP*W7.62mm*"],
            "fields": {"LCSC": "C7950", "MPN": "LM358DR", "Notes": ""}
        })
    );
}

/// KiCad drops an empty `ki_*` record, so none is written.
#[tokio::test]
async fn empty_properties_add_nothing_to_the_file() {
    let (_, plain) = created(json!({})).await;
    assert!(!plain.contains("ki_"), "{plain}");
    let (_, empty) = created(json!({
        "footprint": "", "description": "", "keywords": "", "fp_filters": [], "fields": {}
    }))
    .await;
    assert_eq!(empty, plain);
}

async fn assert_refused(extra: serde_json::Value, field: &str) {
    let (_dir, path) = library(None);
    let result = create(&path, extra.clone()).await;
    assert_eq!(refused_field(&result), field, "{extra}");
    assert!(!path.exists(), "{extra} wrote a library");
}

#[tokio::test]
async fn names_kicad_owns_and_colliding_names_are_refused_as_fields() {
    for name in [
        "Reference",
        "Value",
        "Footprint",
        "footprint",
        "Datasheet",
        "Description",
        "ki_x",
        "KI_keywords",
        "DNP",
        "dnp",
        "",
        "  ",
        "a\nb",
    ] {
        assert_refused(json!({"fields": {name: "v"}}), "fields").await;
    }
    assert_refused(json!({"fields": {"MPN": "a", "mpn": "b"}}), "fields").await;
}

#[tokio::test]
async fn malformed_present_values_are_refused_instead_of_defaulted() {
    for (extra, field) in [
        (json!({"name": "a\nb"}), "name"),
        (json!({"reference_prefix": "U\n"}), "reference_prefix"),
        (json!({"value": "a\nb"}), "value"),
        (json!({"value": 5}), "value"),
        (json!({"value": null}), "value"),
        (json!({"datasheet": 5}), "datasheet"),
        (json!({"datasheet": "a\nb"}), "datasheet"),
        (json!({"show_pin_names": "no"}), "show_pin_names"),
        (json!({"show_pin_numbers": 0}), "show_pin_numbers"),
        (json!({"show_pin_numbers": null}), "show_pin_numbers"),
        (json!({"glyph": 3}), "glyph"),
        (json!({"footprint": 5}), "footprint"),
        (json!({"footprint": "SOIC-8"}), "footprint"),
        (json!({"footprint": "Package_SO:"}), "footprint"),
        (json!({"footprint": ":SOIC-8"}), "footprint"),
        (json!({"footprint": "A:B:C"}), "footprint"),
        (json!({"footprint": null}), "footprint"),
        (json!({"description": ["x"]}), "description"),
        (json!({"description": "a\tb"}), "description"),
        (json!({"keywords": ["a", "b"]}), "keywords"),
        (json!({"fp_filters": "SOIC*"}), "fp_filters"),
        (json!({"fp_filters": ["SOIC*", 3]}), "fp_filters[1]"),
        (json!({"fp_filters": ["SOIC* DIP*"]}), "fp_filters[0]"),
        (json!({"fp_filters": [""]}), "fp_filters[0]"),
        (json!({"fields": ["MPN"]}), "fields"),
        (json!({"fields": {"MPN": 358}}), "fields"),
        (json!({"fields": {"MPN": "a\nb"}}), "fields"),
    ] {
        assert_refused(extra, field).await;
    }
    for (key, value) in [
        ("number", json!("1\n")),
        ("name", json!("a\tb")),
        ("hide", json!("yes")),
        ("hide", json!(1)),
        ("hide", json!(null)),
        ("style", json!("bubble")),
        ("style", json!(7)),
        ("x", json!("5")),
        ("y", json!("5")),
        ("angle", json!("90")),
        ("length", json!("2.54")),
    ] {
        let bad = pin("1", "input", json!({key: value}));
        assert_refused(json!({"pins": [bad]}), &format!("pins[0].{key}")).await;
        assert_refused(
            json!({"units": [{"pins": [bad]}]}),
            &format!("units[0].pins[0].{key}"),
        )
        .await;
    }
    let bad = pin("9", "power_in", json!({"x": 0, "y": 0, "hide": "yes"}));
    let unit = json!({"pins": [pin("1", "input", json!({}))]});
    assert_refused(
        json!({"units": [unit], "power_pins": [bad]}),
        "power_pins[0].hide",
    )
    .await;
    let unit = json!({"glyph": 3, "pins": [pin("1", "input", json!({}))]});
    assert_refused(json!({"units": [unit]}), "units[0].glyph").await;
}

/// Each pin's number and whether KiCad's `(hide yes)` directly follows its
/// length, where KiCad writes it.
fn hidden_in_file(source: &str) -> Vec<(String, bool)> {
    let root = parse_sexp(source).unwrap();
    descendants_with_head(&root, "pin")
        .into_iter()
        .map(|pin| {
            let children = pin.children().unwrap();
            let heads: Vec<_> = children.iter().map(|child| child.head()).collect();
            let hidden = pin.find_str("hide") == Some("yes");
            if hidden {
                assert_eq!(heads[3..6], [Some("at"), Some("length"), Some("hide")]);
            } else {
                assert!(!heads.contains(&Some("hide")));
            }
            (pin.find_str("number").unwrap().to_string(), hidden)
        })
        .collect()
}

#[tokio::test]
async fn hidden_pins_are_hidden_on_every_kind_of_body() {
    let hidden = json!({"hide": true, "x": -5.08, "y": 0});
    let shown = json!({"hide": false, "x": -5.08, "y": 2.54});
    let rect = vec![pin("1", "input", hidden.clone()), pin("2", "input", shown)];
    let buffer = vec![
        pin("1", "input", hidden.clone()),
        pin("2", "output", json!({"hide": true})),
        pin("3", "power_in", hidden.clone()),
        pin("4", "power_in", json!({})),
    ];
    let gate = vec![
        pin("1", "input", json!({})),
        pin("2", "input", json!({})),
        pin("3", "output", json!({})),
        pin("4", "power_in", hidden.clone()),
    ];
    let line = json!([{"type": "line", "start": {"x": 0, "y": 0}, "end": {"x": 1, "y": 1}, "stroke_width_mm": 0.2}]);
    for (case, args, numbers) in [
        ("rectangle", json!({"pins": rect}), vec!["1"]),
        ("drawn", json!({"pins": rect, "graphics": line}), vec!["1"]),
        (
            "glyph with a power unit",
            json!({"pins": buffer, "glyph": "buffer"}),
            vec!["1", "2", "3"],
        ),
        ("gate", json!({"pins": gate, "glyph": "and"}), vec!["4"]),
        (
            "units",
            json!({
                "units": [{"pins": [pin("5", "input", hidden.clone())]}],
                "power_pins": [pin("6", "power_in", hidden.clone())]
            }),
            vec!["5", "6"],
        ),
        (
            "none",
            json!({"pins": [pin("1", "input", json!({}))]}),
            vec![],
        ),
    ] {
        let (response, written) = created(args).await;
        let in_file: Vec<_> = hidden_in_file(&written)
            .into_iter()
            .filter_map(|(number, hidden)| hidden.then_some(number))
            .collect();
        assert_eq!(in_file, numbers, "{case}: {written}");
        assert_eq!(response["hidden_pins"], json!(numbers), "{case}");
    }
}

#[tokio::test]
async fn get_symbol_info_reports_hidden_pins_in_both_spellings() {
    let source = "(kicad_symbol_lib (version 20231120) (generator \"x\")\n  (symbol \"X\" (symbol \"X_1_1\"\n    (pin passive line (at 0 0 0) (length 1) (hide yes) (name \"A\") (number \"1\"))\n    (pin passive line (at 0 0 0) (length 1) hide (name \"B\") (number \"2\"))\n    (pin passive line (at 0 0 0) (length 1) (hide no) (name \"C\") (number \"3\"))\n    (pin passive line (at 0 0 0) (length 1) (name \"hide\") (number \"4\")))))";
    let (_dir, path) = library(Some(source));
    let info = info(&path).await;
    let hidden: Vec<_> = info["pins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pin| pin["hide"].as_bool())
        .collect();
    assert_eq!(hidden, [Some(true), Some(true), Some(false), Some(false)]);
}

const OLD_SYMBOL: &str = "(symbol \"Old\" (property \"Note\" \"(version 20240108) (generator \\\"k\\\") (generator_version \" (at 0 0 0)))";

#[tokio::test]
async fn header_updates_leave_the_same_text_inside_a_property_alone() {
    for newline in ["\n", "\r\n"] {
        let source = format!("(kicad_symbol_lib\n  (version 20240108)\n  (generator \"konnect\")\n  {OLD_SYMBOL}\n)\n")
            .replace('\n', newline);
        let (_dir, path) = library(Some(&source));
        let result = create(&path, json!({})).await;
        assert!(!result.is_error, "{}", body(&result));
        let written = std::fs::read_to_string(&path).unwrap();
        let header = format!("(kicad_symbol_lib\n  (version 20251024)\n  (generator \"konnect\")\n  (generator_version \"10.0\")\n  {OLD_SYMBOL}\n")
            .replace('\n', newline);
        assert!(written.starts_with(&header), "{written}");
    }
}

#[tokio::test]
async fn a_header_konnect_did_not_write_stays() {
    for header in [
        "(version 20231120) (generator kicad_symbol_editor)",
        "(version 20271231) (generator \"k\") (generator_version \"11.0\")",
    ] {
        let source = format!("(kicad_symbol_lib {header} {OLD_SYMBOL})");
        let (_dir, path) = library(Some(&source));
        let result = create(&path, json!({})).await;
        assert!(!result.is_error, "{}", body(&result));
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            written.starts_with(source.trim_end_matches(')')),
            "{written}"
        );
    }
}

#[tokio::test]
async fn the_header_stays_ahead_of_symbols_added_to_a_compact_library() {
    let source = "(kicad_symbol_lib (version 20240108) (generator \"konnect\"))";
    let (_dir, path) = library(Some(source));
    for name in ["X", "Y"] {
        let result = create(&path, json!({"name": name})).await;
        assert!(!result.is_error, "{}", body(&result));
    }
    let root = parse_sexp(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let children = root.children().unwrap()[1..].iter();
    let heads: Vec<_> = children.map(|child| child.head().unwrap()).collect();
    assert_eq!(
        heads,
        [
            "version",
            "generator",
            "generator_version",
            "symbol",
            "symbol"
        ]
    );
}

/// The values the `create_symbol` schema advertises are the accepted ones.
#[tokio::test]
async fn the_schema_advertises_the_pin_styles_the_handler_accepts() {
    let tools = tools();
    let tool = tools
        .iter()
        .find(|tool| tool.name == "create_symbol")
        .unwrap();
    let pins = &tool.input_schema["properties"]["pins"]["items"]["properties"];
    for style in pins["style"]["enum"].as_array().unwrap() {
        let style = style.as_str().unwrap();
        let (_, written) =
            created(json!({"pins": [pin("1", "input", json!({"style": style}))]})).await;
        assert!(written.contains(&format!("(pin input {style} ")), "{style}");
    }
    assert_eq!(pins["hide"]["type"], "boolean");
}

#[test]
fn a_symbol_that_reads_back_differently_is_refused() {
    let properties =
        SymbolProperties::from_args(&json!({"fields": {"MPN": "A"}, "keywords": "k"})).unwrap();
    let symbol = |clauses: &str, hide: &str| {
        let source = format!("(kicad_symbol_lib (symbol \"X\" {clauses} (symbol \"X_0_1\" (pin input line (at 0 0 0) (length 1) {hide} (name \"A\") (number \"1\")))))");
        parse_sexp(&source).unwrap()
    };
    let hidden = ["1".to_string()];
    let check = |library| refuse_symbol_that_differs(&library, "X", &properties, &hidden);
    let clauses = properties.clauses();
    check(symbol(&clauses, "(hide yes)")).unwrap();
    for (case, library) in [
        ("shown pin", symbol(&clauses, "")),
        (
            "changed field",
            symbol(&clauses.replace("\"A\"", "\"B\""), "(hide yes)"),
        ),
        ("lost properties", symbol("", "(hide yes)")),
        ("no symbol", parse_sexp("(kicad_symbol_lib)").unwrap()),
    ] {
        let refused = check(library).expect_err(case);
        assert_eq!(refused_field(&refused), "name", "{case}");
    }
}

/// A hidden pin may sit on a visible one of the same name, which is how a
/// duplicate ground is drawn. KiCad connects the two.
#[tokio::test]
async fn a_hidden_power_pin_may_stack_on_the_visible_pin_of_the_same_name() {
    let unit = json!({"pins": [pin("1", "input", json!({}))]});
    let ground = |number: &str, name: &str, hide: bool| {
        json!({
            "number": number, "name": name, "type": "power_in",
            "x": 0, "y": -7.62, "angle": 90, "hide": hide
        })
    };
    for (case, first, second, accepted) in [
        ("hidden duplicate", "GND", ground("9", "GND", true), true),
        ("visible duplicate", "GND", ground("9", "GND", false), false),
        ("another net", "GND", ground("9", "VEE", true), false),
        (
            "a pin given another point",
            "GND",
            {
                let mut elsewhere = ground("9", "GND", true);
                elsewhere["y"] = json!(-5.08);
                elsewhere
            },
            false,
        ),
        ("unnamed pins", "~", ground("9", "~", true), false),
        ("blank names", "", ground("9", "", true), false),
    ] {
        let (_dir, path) = library(None);
        let power = [ground("4", first, false), second];
        let result = create(&path, json!({"units": [unit], "power_pins": power})).await;
        if accepted {
            assert!(!result.is_error, "{case}: {}", body(&result));
        } else {
            assert_eq!(refused_field(&result), "power_pins", "{case}");
        }
    }
}

/// Without angles Konnect lays power pins out itself, and must not pull a
/// hidden duplicate off the pin that connects it.
#[tokio::test]
async fn the_power_layout_keeps_a_hidden_duplicate_on_its_visible_pin() {
    let power = |number: &str, name: &str, kind: &str, x: f64, hide: bool| json!({"number": number, "name": name, "type": kind, "x": x, "y": 0, "hide": hide});
    let supplies = json!([
        power("4", "GND", "power_in", 0.0, false),
        power("9", "GND", "passive", 0.0, true),
        power("8", "VCC", "power_in", 2.54, false),
        power("7", "GND", "passive", 5.08, true),
    ]);
    let unit = json!({"pins": [pin("1", "input", json!({}))]});
    let (response, _) = created(json!({"units": [unit], "power_pins": supplies})).await;
    let at = |number: &str| position(&response, number);
    assert_eq!(at("9"), at("4"), "{response}");
    for (one, other) in [("8", "4"), ("7", "4"), ("7", "8")] {
        assert_ne!(at(one), at(other), "{response}");
    }
}

/// The unit a pin is on and where it ended up.
fn position(response: &serde_json::Value, number: &str) -> (u64, f64, f64) {
    let units = response["units"].as_array().unwrap().iter();
    let mut pins = units.flat_map(|unit| {
        let pins = unit["pins"].as_array().unwrap().iter();
        pins.map(move |pin| (unit["unit"].as_u64().unwrap(), pin))
    });
    let (unit, pin) = pins.find(|(_, pin)| pin["number"] == number).unwrap();
    (unit, pin["x"].as_f64().unwrap(), pin["y"].as_f64().unwrap())
}

#[tokio::test]
async fn automatic_layouts_keep_a_hidden_duplicate_on_its_visible_supply() {
    let signals = |inputs: usize| {
        let mut pins: Vec<_> = (1..=inputs)
            .map(|n| pin(&n.to_string(), "input", json!({})))
            .collect();
        pins.push(pin("3", "output", json!({})));
        pins
    };
    let supply = |number: &str, kind: &str, name: &str, hide: bool| {
        pin(number, kind, json!({"name": name, "hide": hide}))
    };
    for (glyph, inputs, duplicate) in [("and", 2, "power_in"), ("buffer", 1, "passive")] {
        let mut pins = signals(inputs);
        pins.extend([
            supply("8", "power_in", "VCC", false),
            supply("4", "power_in", "GND", false),
            supply("9", duplicate, "GND", true),
        ]);
        let (response, _) = created(json!({"glyph": glyph, "pins": pins})).await;
        assert_eq!(response["units"][0]["body"], glyph, "{response}");
        let at = |number: &str| position(&response, number);
        assert_eq!(at("9"), at("4"), "{response}");
        assert_ne!(at("9"), at("8"), "{response}");
    }
    // A hidden supply named like a signal still gets the power unit.
    let pins = json!([
        supply("1", "input", "VREF", false),
        pin("2", "output", json!({})),
        supply("3", "power_in", "VREF", true),
    ]);
    let (response, _) = created(json!({"glyph": "buffer", "pins": pins})).await;
    assert_eq!(position(&response, "3").0, 2, "{response}");
    // A plain rectangle distributes pins without coordinates.
    let pins = json!([
        supply("1", "power_in", "VCC", false),
        supply("2", "power_in", "GND", false),
        supply("3", "passive", "GND", true),
    ]);
    let (response, _) = created(json!({"pins": pins})).await;
    let at = |number: &str| position(&response, number);
    assert_eq!(at("3"), at("2"), "{response}");
    assert_ne!(at("3"), at("1"), "{response}");
    // A glyph has room for two supplies. A third used to land on the first.
    for names in [["VCC", "GND", "VDDIO"], ["~", "GND", "~"]] {
        let mut pins = signals(2);
        for (row, (number, name)) in ["8", "4", "5"].iter().zip(names).enumerate() {
            let y = 7.62 + 2.54 * row as f64;
            pins.push(pin(number, "power_in", json!({"name": name, "y": y})));
        }
        let (response, _) = created(json!({"glyph": "and", "pins": pins})).await;
        assert_eq!(response["units"][0]["body"], "rectangle", "{response}");
        for (one, other) in [("8", "4"), ("8", "5"), ("4", "5")] {
            assert_ne!(position(&response, one), position(&response, other));
        }
    }
}

const ARGS: &str = include_str!("../../tests/fixtures/symbol_properties.args.json");

/// The library `kicad-cli sym upgrade` wrote from the tool's output
/// (`symbol_properties_kicad10.README.md`).
const KICAD: &str = include_str!("../../tests/fixtures/symbol_properties_kicad10.kicad_sym");

/// `node` with its numbers rounded to a nanometre.
fn rounded(node: &SexpNode) -> SexpNode {
    match node {
        SexpNode::Atom(text) => match text.parse::<f64>() {
            Ok(number) => SexpNode::Atom(round6(number).to_string()),
            Err(_) => node.clone(),
        },
        SexpNode::Str(_) => node.clone(),
        SexpNode::List(children) => SexpNode::List(children.iter().map(rounded).collect()),
    }
}

/// Every property by symbol and name, and every pin by unit and number.
pub(super) fn clauses(source: &str) -> std::collections::BTreeMap<String, SexpNode> {
    let root = parse_sexp(source).unwrap();
    let text = |node: &SexpNode| node.get(1).unwrap().as_str().unwrap().to_string();
    let mut clauses = std::collections::BTreeMap::new();
    for symbol in root.find_all("symbol") {
        for property in symbol.find_all("property") {
            let key = format!("{} property {}", text(symbol), text(property));
            assert!(clauses.insert(key, rounded(property)).is_none());
        }
        for unit in symbol.find_all("symbol") {
            for pin in unit.find_all("pin") {
                let number = pin.find_str("number").unwrap();
                let key = format!("pin {} {number}", text(unit));
                assert!(clauses.insert(key, rounded(pin)).is_none());
            }
        }
    }
    clauses
}

#[tokio::test]
async fn kicad_keeps_every_property_and_pin_of_a_created_symbol() {
    let (_dir, path) = library(None);
    let mut args: serde_json::Value = serde_json::from_str(ARGS).unwrap();
    args["library_path"] = json!(path);
    let result = handle_create_symbol(&args, &ctx()).await.unwrap();
    assert!(!result.is_error, "{}", body(&result));
    let written = std::fs::read_to_string(&path).unwrap();
    let kicad = clauses(KICAD);
    assert_eq!(kicad.len(), 16);
    assert_eq!(clauses(&written), kicad);
    // Negative controls: one lost clause is a difference.
    for lost in [
        "\n      (hide yes)",
        " (hide yes)",
        "SOIC*3.9x4.9mm* ",
        "SENS-1",
    ] {
        let without = written.replacen(lost, "", 1);
        assert_ne!(without, written, "{lost}");
        assert_ne!(clauses(&without), kicad, "{lost}");
    }
}
