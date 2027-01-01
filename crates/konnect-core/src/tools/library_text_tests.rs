//! User text through `create_footprint` and `set_footprint_graphics` (issue
//! #30, slice P5).

use super::library_drill_tests::{body, create, created, ctx, item_clauses, refused_field};
use super::*;
use crate::tools::footprint_graphics::handle_set_footprint_graphics;

const AWKWARD: &str = "say \"hi\" \\ C:\\new\n(at 9 9) ${REFERENCE} 抵抗";

fn with_texts(texts: serde_json::Value) -> serde_json::Value {
    json!({
        "name": "X",
        "pads": [{
            "number": "1", "type": "smd", "shape": "rect",
            "x": 0, "y": 0, "width": 1, "height": 1
        }],
        "texts": texts
    })
}

fn silk(text: &str) -> serde_json::Value {
    json!({"text": text, "at": {"x": 0, "y": 3}, "layer": "F.SilkS"})
}

/// A footprint file holding `items`, its root indented by tabs as KiCad does.
fn saved(items: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    let source = format!(
        "(footprint \"X\"\n\t(version 20260206)\n\t(layer \"F.Cu\")\n\t{}\n)\n",
        items.join("\n\t")
    );
    std::fs::write(&path, source).unwrap();
    (dir, path)
}

async fn set(path: &Path, mode: &str, layer: &str, graphics: serde_json::Value) -> CallToolResult {
    let args = json!({
        "footprint_path": path, "selector": {"layer": layer},
        "mode": mode, "graphics": graphics
    });
    handle_set_footprint_graphics(&args, &ctx()).await.unwrap()
}

/// The text items `get_footprint_info` reports.
async fn read_texts(path: &Path) -> Vec<serde_json::Value> {
    let args = json!({"footprint_path": path, "include_graphics": true});
    let result = handle_get_footprint_info(&args, &ctx()).await.unwrap();
    let body = body(&result);
    assert!(!result.is_error, "{body}");
    let graphics = body["graphics"].as_array().unwrap();
    assert_eq!(body["graphic_count"], graphics.len());
    let texts = graphics.iter().filter(|item| item["type"] == "text");
    texts.cloned().collect()
}

async fn read_written(source: &str) -> Vec<serde_json::Value> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    std::fs::write(&path, source).unwrap();
    read_texts(&path).await
}

const OUTLINE: &str =
    r#"(fp_line (start 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer "F.SilkS"))"#;
const REFERENCE: &str = r#"(property "Reference" "REF**" (at 0 -2 0) (layer "F.SilkS"))"#;
const LEGACY_REFERENCE: &str = r#"(fp_text reference "REF**" (at 0 -2) (layer "F.SilkS"))"#;
const LEGACY_VALUE: &str = r#"(fp_text value "X" (at 0 2) (layer "F.SilkS"))"#;
const PAD: &str = r#"(pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu"))"#;

fn user_text(text: &str, layer: &str) -> String {
    format!(
        "(fp_text user {} (at 1 2 0) (layer {layer}) (effects (font (size 1 1) (thickness 0.15))))",
        konnect_sexp::quoted(text)
    )
}

#[tokio::test]
async fn awkward_text_is_written_escaped_and_read_back_exactly() {
    let (result, written) = create(with_texts(json!([silk(AWKWARD)]))).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["text_count"], 1);
    let written = written.unwrap();
    let escaped = r#"(fp_text user "say \"hi\" \\ C:\\new\n(at 9 9) ${REFERENCE} 抵抗" (at 0 3 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))"#;
    assert!(written.contains(escaped), "{written}");
    let expected = json!({
        "type": "text", "text": AWKWARD, "at": {"x": 0.0, "y": 3.0}, "rotation": 0.0,
        "layer": "F.SilkS", "height_mm": 1.0, "width_mm": 1.0, "thickness_mm": 0.15,
        "knockout": false, "mirrored": false, "hidden": false, "item_id": null
    });
    assert_eq!(
        read_written(&written).await,
        std::slice::from_ref(&expected)
    );

    let (_dir, path) = saved(&[REFERENCE, PAD]);
    let graphics = json!([{"type": "text", "text": AWKWARD, "at": {"x": 0, "y": 3}}]);
    let result = set(&path, "append", "F.SilkS", graphics).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["added_count"], 1);
    assert!(std::fs::read_to_string(&path).unwrap().contains(escaped));
    assert_eq!(read_texts(&path).await, [expected]);
}

#[tokio::test]
async fn every_text_attribute_is_stored_as_kicad_keeps_it() {
    for (extra, clauses) in [
        (
            json!({"height_mm": 0.8}),
            r#"(at 0 3 0) (layer "F.SilkS") (effects (font (size 0.8 0.8) (thickness 0.12))))"#,
        ),
        (
            json!({"height_mm": 2, "width_mm": 1, "thickness_mm": 0.25, "rotation": -90}),
            r#"(at 0 3 270) (layer "F.SilkS") (effects (font (size 2 1) (thickness 0.25))))"#,
        ),
        (
            json!({"rotation": 405.5, "knockout": true}),
            r#"(at 0 3 45.5) (layer "F.SilkS" knockout) (effects"#,
        ),
        (json!({"rotation": -0.0000001}), r#"(at 0 3 0) "#),
        (
            json!({"layer": "B.SilkS"}),
            r#"(layer "B.SilkS") (effects (font (size 1 1) (thickness 0.15)) (justify mirror)))"#,
        ),
    ] {
        let mut text = silk("T");
        for (key, value) in extra.as_object().unwrap() {
            text[key] = value.clone();
        }
        let written = created(with_texts(json!([text]))).await;
        assert!(written.contains(clauses), "{extra}: {written}");
    }
}

#[tokio::test]
async fn a_malformed_text_is_refused_on_the_value_at_fault_without_writing() {
    let point = json!({"x": 0, "y": 0});
    for (key, value, field) in [
        ("text", json!("a\tb"), "text"),
        ("text", json!("a\rb"), "text"),
        ("text", json!("a\u{7}"), "text"),
        ("text", json!("\u{85}"), "text"),
        ("text", json!(""), "text"),
        ("text", json!(" \n"), "text"),
        ("text", json!(5), "text"),
        ("text", json!(null), "text"),
        ("at", json!(null), "at"),
        ("at", json!([0, 0]), "at"),
        ("at", json!({"x": 0}), "at.y"),
        ("at", json!({"x": "0", "y": 0}), "at.x"),
        ("at", json!({"x": 3000, "y": 0}), "at.x"),
        ("rotation", json!("90"), "rotation"),
        ("rotation", json!(null), "rotation"),
        ("height_mm", json!(0), "height_mm"),
        ("height_mm", json!(0.0009), "height_mm"),
        ("height_mm", json!(251), "height_mm"),
        ("height_mm", json!(null), "height_mm"),
        ("width_mm", json!("1"), "width_mm"),
        ("width_mm", json!(-1), "width_mm"),
        ("thickness_mm", json!(0), "thickness_mm"),
        ("thickness_mm", json!(1e-7), "thickness_mm"),
        ("thickness_mm", json!(0.26), "thickness_mm"),
        ("knockout", json!("yes"), "knockout"),
        ("knockout", json!(null), "knockout"),
        ("hide", json!(true), "hide"),
        ("hide", json!(false), "hide"),
        ("size", json!(1), "size"),
    ] {
        let mut text = json!({"text": "T", "at": point, "layer": "F.SilkS"});
        text[key] = value.clone();
        let (result, written) = create(with_texts(json!([silk("ok"), text]))).await;
        assert_eq!(
            refused_field(&result),
            format!("texts[1].{field}"),
            "{key}: {value}"
        );
        assert_eq!(written, None, "{key}: {value}");

        text["type"] = json!("text");
        text.as_object_mut().unwrap().remove("layer");
        let (_dir, path) = saved(&[PAD]);
        let before = std::fs::read_to_string(&path).unwrap();
        let result = set(&path, "append", "F.SilkS", json!([text])).await;
        assert_eq!(
            refused_field(&result),
            format!("graphics[0].{field}"),
            "{key}: {value}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
    // A quarter of this height is 0.25000075 mm, so 0.250001 is too wide.
    let mut text = silk("T");
    text["height_mm"] = json!(1.000003);
    text["thickness_mm"] = json!(0.250001);
    let (result, _) = create(with_texts(json!([text]))).await;
    assert_eq!(refused_field(&result), "texts[0].thickness_mm");
    for layer in [
        json!("Silk"),
        json!("*.Cu"),
        json!("User.+1"),
        json!("In+1.Cu"),
        json!(null),
        json!(1),
    ] {
        let mut text = silk("T");
        text["layer"] = layer.clone();
        let (result, _) = create(with_texts(json!([text]))).await;
        assert_eq!(refused_field(&result), "texts[0].layer", "{layer}");
    }
    for (texts, field) in [
        (json!(null), "texts"),
        (json!("T"), "texts"),
        (json!(["T"]), "texts[0]"),
    ] {
        let (result, _) = create(with_texts(texts)).await;
        assert_eq!(refused_field(&result), field);
    }
    // `set_footprint_graphics` takes the layer from its selector.
    let (_dir, path) = saved(&[PAD]);
    let mut text = silk("T");
    text["type"] = json!("text");
    let result = set(&path, "append", "F.SilkS", json!([text])).await;
    assert_eq!(refused_field(&result), "graphics[0].layer");
}

#[tokio::test]
async fn replace_swaps_the_layers_user_text_and_keeps_everything_else() {
    let old = user_text("old", "\"F.SilkS\"");
    let older = user_text("older", "\"F.SilkS\" knockout");
    let fab = user_text("fab", "\"F.Fab\"");
    let kept = [
        REFERENCE,
        LEGACY_REFERENCE,
        LEGACY_VALUE,
        OUTLINE,
        &fab,
        PAD,
    ];
    let (_dir, path) = saved(&[
        REFERENCE,
        LEGACY_REFERENCE,
        LEGACY_VALUE,
        &old,
        OUTLINE,
        &older,
        &fab,
        PAD,
    ]);
    let new = json!([{"type": "text", "text": "new", "at": {"x": 1, "y": 2}}]);
    let result = set(&path, "replace", "F.SilkS", new.clone()).await;
    let response = body(&result);
    assert!(!result.is_error, "{response}");
    assert_eq!(response["matched_count"], 2);
    let written = std::fs::read_to_string(&path).unwrap();
    for item in kept {
        assert!(written.contains(item), "{item}: {written}");
    }
    let contents = |texts: Vec<serde_json::Value>| -> Vec<String> {
        let text = |item: &serde_json::Value| item["text"].as_str().unwrap().to_string();
        texts.iter().map(text).collect()
    };
    assert_eq!(contents(read_texts(&path).await), ["new", "fab"]);
    set(&path, "replace", "F.SilkS", new).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

    // A call that lists only shapes leaves the text alone, as it always has.
    let line = json!([{
        "type": "line", "start": {"x": 0, "y": 0}, "end": {"x": 5, "y": 0}, "stroke_width_mm": 0.2
    }]);
    let result = set(&path, "replace", "F.SilkS", line).await;
    assert_eq!(body(&result)["matched_count"], 1);
    assert_eq!(contents(read_texts(&path).await), ["new", "fab"]);
    assert!(!std::fs::read_to_string(&path).unwrap().contains(OUTLINE));
}

#[tokio::test]
async fn replace_refuses_a_grouped_text() {
    let text = user_text("old", "\"F.SilkS\"").replacen("(at", "(uuid \"a-1\") (at", 1);
    let (_dir, path) = saved(&[&text, r#"(group "g" (members "a-1"))"#]);
    let before = std::fs::read_to_string(&path).unwrap();
    let new = json!([{"type": "text", "text": "new", "at": {"x": 1, "y": 2}}]);
    let result = set(&path, "replace", "F.SilkS", new).await;
    assert_eq!(body(&result)["error"]["kind"], "conflict");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[tokio::test]
async fn a_footprint_without_pads_keeps_its_texts() {
    let args = json!({"name": "Logo", "pads": [], "texts": [silk("Logo")]});
    assert_eq!(read_written(&created(args).await).await.len(), 1);
}

#[tokio::test]
async fn saved_text_forms_are_read() {
    let plain = r#"(fp_text user "hide" (at 1 2) (layer "F.Fab") (effects (font (size 2 1))))"#;
    let hidden = r#"(fp_text user "h" (at 1 2 90) (layer "F.Fab") hide (effects (font (size 1 1) (thickness 0.1)) (justify left mirror)) (tstamp "t-1"))"#;
    let bare = r#"(fp_text user "b" (at 1 2) (layer "F.Fab"))"#;
    let (_dir, path) = saved(&[plain, hidden, bare]);
    let texts = read_texts(&path).await;
    assert_eq!(texts[0]["hidden"], false);
    assert_eq!(texts[0]["height_mm"], 2.0);
    assert_eq!(texts[0]["width_mm"], 1.0);
    assert_eq!(texts[0]["thickness_mm"], json!(null));
    assert_eq!(texts[1]["hidden"], true);
    assert_eq!(texts[1]["mirrored"], true);
    assert_eq!(texts[1]["item_id"], "t-1");
    assert_eq!(texts[2]["height_mm"], json!(null));

    let args = json!({"footprint_path": path, "graphics_layer": "F.SilkS"});
    let result = handle_get_footprint_info(&args, &ctx()).await.unwrap();
    assert_eq!(body(&result)["graphics"], json!([]));

    for at in [
        "",
        "(at NaN 2)",
        "(at 1 inf)",
        "(at 1 2 bad)",
        "(at 1 2 NaN)",
    ] {
        let (_dir, path) = saved(&[&format!("(fp_text user \"b\" {at} (layer \"F.Fab\"))")]);
        let args = json!({"footprint_path": path, "include_graphics": true});
        let result = handle_get_footprint_info(&args, &ctx()).await.unwrap();
        assert_eq!(refused_field(&result), "footprint_path", "{at}");
    }
    let (_dir, path) = saved(&[
        r#"(fp_text user "b" (at 1 2 unlocked) (layer "F.Fab") (effects (font (size 1 1))))"#,
    ]);
    assert_eq!(read_texts(&path).await[0]["rotation"], 0.0);
}

#[tokio::test]
async fn a_malformed_saved_font_is_refused_not_reported_as_absent() {
    for font in [
        "(size 1)",
        "(size 1 bad)",
        "(size NaN 1)",
        "(size 1 1) (thickness NaN)",
        "(size 1 1) (thickness)",
    ] {
        let text =
            format!("(fp_text user \"b\" (at 1 2) (layer \"F.Fab\") (effects (font {font})))");
        let (_dir, path) = saved(&[&text]);
        let args = json!({"footprint_path": path, "include_graphics": true});
        let result = handle_get_footprint_info(&args, &ctx()).await.unwrap();
        assert_eq!(refused_field(&result), "footprint_path", "{font}");
    }
}

#[tokio::test]
async fn text_on_a_courtyard_layer_is_not_a_courtyard() {
    let mut text = silk("T");
    text["layer"] = json!("F.CrtYd");
    let (result, written) = create(json!({"name": "X", "pads": [], "texts": [text]})).await;
    let response = body(&result);
    assert_eq!(response["courtyard"], false, "{response}");
    assert_eq!(response["courtyard_layers"], json!([]));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    std::fs::write(&path, written.unwrap()).unwrap();
    let args = json!({"footprint_path": path});
    let result = handle_get_footprint_info(&args, &ctx()).await.unwrap();
    assert_eq!(body(&result)["has_courtyard"], false);
}

#[tokio::test]
async fn replace_finds_the_old_text_whatever_the_space_round_the_root_tag() {
    let (_dir, path) = saved(&[&user_text("old", "\"F.SilkS\""), PAD]);
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, source.replacen("(footprint", "( footprint", 1)).unwrap();
    let new = json!([{"type": "text", "text": "new", "at": {"x": 1, "y": 2}}]);
    let result = set(&path, "replace", "F.SilkS", new).await;
    assert_eq!(body(&result)["matched_count"], 1);
    assert_eq!(read_texts(&path).await.len(), 1);
}

#[tokio::test]
async fn live_placement_carries_front_text_and_names_what_it_cannot() {
    use crate::tools::library_footprint::validate_supported_children;
    use crate::tools::pcb_components::extract_graphic_definitions;
    let supported = |source: &str| {
        let root = parse_sexp(source).unwrap();
        validate_supported_children(&root).map_err(|error| error.to_string())
    };
    let mut text = silk(AWKWARD);
    text["rotation"] = json!(90);
    text["height_mm"] = json!(0.8);
    let written = created(with_texts(json!([text, silk("hide")]))).await;
    assert_eq!(supported(&written), Ok(()));
    let texts: Vec<_> = extract_graphic_definitions(&written)
        .unwrap()
        .into_iter()
        .filter_map(|graphic| match graphic {
            konnect_ipc::IpcGraphicDefinition::Text {
                text,
                position,
                rotation,
                layer,
                size,
                stroke_width_mm,
            } => Some((text, position, rotation, layer, size, stroke_width_mm)),
            _ => None,
        })
        .collect();
    let silk_layer = || "F.SilkS".to_string();
    assert_eq!(
        texts,
        [
            (
                AWKWARD.to_string(),
                (0.0, 3.0),
                90.0,
                silk_layer(),
                0.8,
                0.12
            ),
            ("hide".to_string(), (0.0, 3.0), 0.0, silk_layer(), 1.0, 0.15),
        ]
    );
    for (key, value, named) in [
        ("knockout", json!(true), "knockout"),
        ("layer", json!("B.SilkS"), "justify"),
        ("width_mm", json!(0.9), "non-square"),
    ] {
        let mut text = silk("T");
        text[key] = value;
        let written = created(with_texts(json!([text]))).await;
        let reason = supported(&written).unwrap_err();
        assert!(reason.contains(named), "{key}: {reason}");
    }
}

#[test]
fn both_schemas_take_the_same_text() {
    let create = tools()
        .into_iter()
        .find(|tool| tool.name == "create_footprint")
        .unwrap();
    let mut item = create.input_schema["properties"]["texts"]["items"].clone();
    let set = crate::tools::footprint_graphics::tool();
    let kinds = &set.input_schema["properties"]["graphics"]["items"]["oneOf"];
    let mut text = kinds
        .as_array()
        .unwrap()
        .iter()
        .find(|kind| kind["properties"]["type"]["const"] == "text")
        .expect("a text kind")
        .clone();
    text["properties"].as_object_mut().unwrap().remove("type");
    assert_eq!(text["required"], json!(["type", "text", "at"]));
    assert!(item["properties"]["layer"].is_object());
    item["properties"].as_object_mut().unwrap().remove("layer");
    assert_eq!(text["properties"], item["properties"]);
    assert_eq!(item["required"], json!(["text", "at", "layer"]));
}

#[test]
fn a_text_that_does_not_read_back_is_found() {
    use crate::tools::footprint_text::{first_missing, texts_arg};
    let texts = texts_arg(&json!({"texts": [silk("a"), silk("a"), silk("b")]})).unwrap();
    let footprint = |texts: &[&str]| parse_sexp(&format!("(footprint \"X\" {})", texts.join(" ")));
    let sexps: Vec<_> = texts.iter().map(|text| text.to_sexp()).collect();
    let missing = |written: &[&str]| first_missing(&footprint(written).unwrap(), &texts);
    assert_eq!(missing(&[&sexps[0], &sexps[1], &sexps[2]]), None);
    assert_eq!(missing(&[&sexps[0], &sexps[2]]), Some(1));
    let moved = sexps[2].replace("(at 0 3 0)", "(at 0 3 1)");
    assert_eq!(missing(&[&sexps[0], &sexps[1], &moved]), Some(2));
}

/// The file headless KiCad 10.0.8 wrote from this tool's output
/// (`footprint_texts_kicad10.README.md`).
const TEXTS_KICAD: &str = include_str!("../../tests/fixtures/footprint_texts_kicad10.kicad_mod");

#[tokio::test]
async fn kicad_keeps_every_text_clause() {
    let args = include_str!("../../tests/fixtures/footprint_texts.args.json");
    let written = created(serde_json::from_str(args).unwrap()).await;
    let clauses = |source: &str| {
        item_clauses(source, |item| {
            item.head() == Some("fp_text") && item.get(1).unwrap().as_str() == Some("user")
        })
    };
    assert_eq!(clauses(&written).len(), 5);
    assert_eq!(clauses(&written), clauses(TEXTS_KICAD));
    // Negative controls: one lost or changed clause is a difference.
    for (clause, replacement) in [
        (" knockout", ""),
        (" (justify mirror)", ""),
        ("(at 0 0 270)", "(at 0 0 90)"),
        ("(size 2 1)", "(size 1 2)"),
    ] {
        let lost = written.replacen(clause, replacement, 1);
        assert_ne!(lost, written, "{clause}");
        assert_ne!(clauses(&lost), clauses(TEXTS_KICAD), "{clause}");
    }
}
