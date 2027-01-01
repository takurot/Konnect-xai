//! The silkscreen choice and courtyard sides of `create_footprint` (issue #30,
//! slice P4).

use super::library_drill_tests::{body, create, created, refused_field};
use super::*;
use konnect_sexp::parser::parse_sexp;

fn pad(kind: &str, x: f64, layers: &[&str]) -> serde_json::Value {
    let mut pad = json!({
        "number": "1", "type": kind, "shape": "rect",
        "x": x, "y": 0, "width": 1, "height": 1
    });
    if kind.ends_with("thru_hole") {
        pad["drill"] = json!(0.5);
    }
    if !layers.is_empty() {
        pad["layers"] = json!(layers);
    }
    pad
}

/// The kind and `start`/`end` corners of each graphic and text on a layer.
fn on_layer(written: &str, layer: &str) -> Vec<(String, Vec<f64>)> {
    let root = parse_sexp(written).unwrap();
    root.children()
        .unwrap()
        .iter()
        .filter(|item| item.find_str("layer") == Some(layer))
        .map(|item| {
            let corners = ["start", "end"]
                .iter()
                .filter_map(|corner| item.find(corner))
                .flat_map(|corner| [corner.get_f64(1).unwrap(), corner.get_f64(2).unwrap()])
                .collect();
            let kind = match item.head().unwrap() {
                "fp_text" => item.get(1).unwrap().as_str().unwrap(),
                head => head,
            };
            (kind.to_string(), corners)
        })
        .collect()
}

#[tokio::test]
async fn the_courtyard_follows_the_side_of_the_pad_copper() {
    let back: &[&str] = &["B.Cu", "B.Paste", "B.Mask"];
    let courtyard = |x: f64| vec![("fp_rect".to_string(), vec![-0.75, -0.75, x + 0.75, 0.75])];
    for (case, pads, layers) in [
        ("front", vec![pad("smd", 0.0, &[])], vec!["F.CrtYd"]),
        ("back", vec![pad("smd", 0.0, back)], vec!["B.CrtYd"]),
        (
            "both sides",
            vec![pad("smd", 0.0, back), pad("smd", 3.0, &[])],
            vec!["F.CrtYd", "B.CrtYd"],
        ),
        (
            "one pad on both sides",
            vec![pad("smd", 0.0, &["F.Cu", "B.Cu"])],
            vec!["F.CrtYd", "B.CrtYd"],
        ),
        (
            "through-hole",
            vec![pad("thru_hole", 0.0, &[])],
            vec!["F.CrtYd"],
        ),
        (
            "through-hole with back copper only",
            vec![pad("thru_hole", 0.0, &["B.Cu", "B.Mask"])],
            vec!["F.CrtYd"],
        ),
        (
            "through-hole beside a back pad",
            vec![pad("thru_hole", 0.0, &[]), pad("smd", 3.0, back)],
            vec!["F.CrtYd", "B.CrtYd"],
        ),
        (
            "back pad with an unplated locating hole",
            vec![pad("smd", 0.0, back), pad("np_thru_hole", 3.0, &[])],
            vec!["B.CrtYd"],
        ),
        (
            "back pad with a front paste opening",
            vec![pad("smd", 0.0, back), pad("smd", 3.0, &["F.Paste"])],
            vec!["B.CrtYd"],
        ),
        (
            "no copper",
            vec![pad("np_thru_hole", 0.0, &[])],
            vec!["F.CrtYd"],
        ),
    ] {
        let last = pads.last().unwrap()["x"].as_f64().unwrap();
        let args = json!({"name": "X", "pads": pads, "courtyard_clearance": 0.25});
        let (result, written) = create(args).await;
        let response = body(&result);
        assert_eq!(
            response["courtyard_layers"],
            json!(layers),
            "{case}: {response}"
        );
        let written = written.unwrap();
        for layer in ["F.CrtYd", "B.CrtYd"] {
            let expected = match layers.contains(&layer) {
                true => courtyard(last),
                false => vec![],
            };
            assert_eq!(on_layer(&written, layer), expected, "{case} {layer}");
        }
    }
}

#[tokio::test]
async fn a_footprint_without_pads_reports_no_courtyard() {
    let (result, _) = create(json!({"name": "X", "pads": []})).await;
    assert_eq!(body(&result)["courtyard_layers"], json!([]));
}

#[tokio::test]
async fn no_silkscreen_keeps_the_pin_1_mark_and_the_reference_on_fab() {
    let args = |silkscreen: serde_json::Value| {
        let mut args = json!({"name": "X", "pads": [pad("smd", 0.0, &[]), pad("smd", 3.0, &[])]});
        if !silkscreen.is_null() {
            args["silkscreen"] = silkscreen;
        }
        args
    };
    let kinds = |written: &str, layer: &str| -> Vec<String> {
        on_layer(written, layer)
            .into_iter()
            .map(|(kind, _)| kind)
            .collect()
    };
    let default = created(args(json!(null))).await;
    assert_eq!(created(args(json!("outline"))).await, default);
    assert_eq!(
        kinds(&default, "F.SilkS"),
        ["fp_rect", "fp_circle", "reference"]
    );

    let bare = created(args(json!("none"))).await;
    assert!(!bare.contains("SilkS"), "{bare}");
    assert_eq!(kinds(&bare, "F.Fab"), ["fp_poly", "reference", "value"]);
    // Four corners, one of them cut: the pin-1 mark.
    let root = parse_sexp(&bare).unwrap();
    let outline = root.find("fp_poly").unwrap().find("pts").unwrap();
    assert_eq!(outline.find_all("xy").len(), 5, "{bare}");
}

#[tokio::test]
async fn an_unknown_silkscreen_value_is_refused_without_writing() {
    for value in [json!("None"), json!(""), json!(false), json!(null)] {
        let args = json!({"name": "X", "pads": [pad("smd", 0.0, &[])], "silkscreen": value});
        let (result, written) = create(args).await;
        assert_eq!(refused_field(&result), "silkscreen", "{value}");
        assert_eq!(written, None, "{value}");
    }
}

#[tokio::test]
async fn the_schema_advertises_the_silkscreen_values_the_handler_accepts() {
    let tools = tools();
    let tool = tools.iter().find(|tool| tool.name == "create_footprint");
    let schema = &tool.unwrap().input_schema["properties"]["silkscreen"];
    assert_eq!(schema["default"], "outline");
    assert_eq!(schema["enum"], json!(["outline", "none"]));
    for value in schema["enum"].as_array().unwrap() {
        created(json!({"name": "X", "pads": [pad("smd", 0.0, &[])], "silkscreen": value})).await;
    }
}
