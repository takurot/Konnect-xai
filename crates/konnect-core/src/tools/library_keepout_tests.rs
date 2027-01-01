//! Keepouts through `create_footprint` (issue #30, slice P6).

use super::library_drill_tests::{body, create, created, item_clauses, refused_field};
use super::*;

fn square() -> serde_json::Value {
    json!([{"x": 0, "y": 0}, {"x": 4, "y": 0}, {"x": 4, "y": 2}, {"x": 0, "y": 2}])
}

fn keepout() -> serde_json::Value {
    json!({"layers": ["F.Cu"], "points": square(), "disallow": ["tracks"]})
}

fn with_keepouts(keepouts: serde_json::Value) -> serde_json::Value {
    json!({
        "name": "X",
        "pads": [{
            "number": "1", "type": "smd", "shape": "rect",
            "x": -3, "y": 0, "width": 1, "height": 1
        }],
        "texts": [{"text": "ANT", "at": {"x": 2, "y": 1}, "layer": "F.Fab"}],
        "model": {"path": "x.step"},
        "keepouts": keepouts
    })
}

#[tokio::test]
async fn a_keepout_is_written_as_kicad_writes_it() {
    let (result, written) = create(with_keepouts(json!([keepout()]))).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["keepout_count"], 1);
    let written = written.unwrap();
    let zone = concat!(
        r#"(zone (layer "F.Cu") (hatch full 0.508) (connect_pads (clearance 0)) "#,
        "(min_thickness 0.254) (keepout (tracks not_allowed) (vias allowed) (pads allowed) ",
        r#"(copperpour allowed) (footprints allowed)) (placement (enabled no) (sheetname "")) "#,
        "(fill (thermal_gap 0.508) (thermal_bridge_width 0.508) (island_removal_mode 0)) ",
        "(polygon (pts (xy 0 0) (xy 4 0) (xy 4 2) (xy 0 2))))"
    );
    assert!(written.contains(zone), "{written}");
    let root = parse_sexp(&written).unwrap();
    let heads: Vec<_> = root
        .children()
        .unwrap()
        .iter()
        .map(SexpNode::head)
        .collect();
    assert_eq!(heads[heads.len() - 2..], [Some("zone"), Some("model")]);

    let (result, _) = create(with_keepouts(json!([]))).await;
    assert_eq!(body(&result)["keepout_count"], 0);
}

#[tokio::test]
async fn keepout_layers_are_written_by_name_in_kicads_order() {
    let every_copper_layer: Vec<String> = ["F.Cu".to_string(), "B.Cu".to_string()]
        .into_iter()
        .chain((1..=30).map(|n| format!("In{n}.Cu")))
        .collect();
    for (layers, expected) in [
        (
            json!(["In2.Cu", "B.Cu", "F.Cu"]),
            vec!["F.Cu", "B.Cu", "In2.Cu"],
        ),
        (json!(["In30.Cu"]), vec!["In30.Cu"]),
        (
            json!(["*.Cu"]),
            every_copper_layer.iter().map(String::as_str).collect(),
        ),
        (
            json!(["F.Cu", "*.Cu"]),
            every_copper_layer.iter().map(String::as_str).collect(),
        ),
    ] {
        let mut item = keepout();
        item["layers"] = layers;
        let root = parse_sexp(&created(with_keepouts(json!([item]))).await).unwrap();
        let zone = root.find("zone").unwrap();
        let names = zone.find("layers").or_else(|| zone.find("layer")).unwrap();
        let names = names.children().unwrap()[1..].iter();
        let names: Vec<_> = names.map(|name| name.as_str().unwrap()).collect();
        assert_eq!(names, expected);
        assert_eq!(zone.find("layer").is_some(), expected.len() == 1);
    }
}

#[tokio::test]
async fn only_the_listed_kinds_are_not_allowed() {
    for (argument, token) in [
        ("tracks", "tracks"),
        ("vias", "vias"),
        ("pads", "pads"),
        ("copper_pour", "copperpour"),
        ("footprints", "footprints"),
    ] {
        let mut item = keepout();
        item["disallow"] = json!([argument]);
        let root = parse_sexp(&created(with_keepouts(json!([item]))).await).unwrap();
        let rules = root.find("zone").unwrap().find("keepout").unwrap();
        for kind in ["tracks", "vias", "pads", "copperpour", "footprints"] {
            let expected = if kind == token {
                "not_allowed"
            } else {
                "allowed"
            };
            assert_eq!(rules.find_str(kind), Some(expected), "{argument}: {kind}");
        }
    }
}

#[tokio::test]
async fn repeated_vertices_are_dropped_as_kicad_drops_them() {
    let mut item = keepout();
    item["points"] = json!([
        {"x": 0, "y": 0}, {"x": 4, "y": 0}, {"x": 4.0000001, "y": 0},
        {"x": 4, "y": 2.5}, {"x": 0, "y": 0}
    ]);
    let written = created(with_keepouts(json!([item]))).await;
    assert!(
        written.contains("(pts (xy 0 0) (xy 4 0) (xy 4 2.5))"),
        "{written}"
    );
}

#[tokio::test]
async fn a_malformed_keepout_is_refused_on_the_value_at_fault_without_writing() {
    let points = |points: &[(f64, f64)]| {
        let point = |&(x, y): &(f64, f64)| json!({"x": x, "y": y});
        json!(points.iter().map(point).collect::<Vec<_>>())
    };
    for (key, value, field) in [
        ("layers", json!(null), "layers"),
        ("layers", json!("F.Cu"), "layers"),
        ("layers", json!([]), "layers"),
        ("layers", json!([1]), "layers[0]"),
        ("layers", json!(["F.Cu", "F.SilkS"]), "layers[1]"),
        ("layers", json!(["F&B.Cu"]), "layers[0]"),
        ("layers", json!(["In31.Cu"]), "layers[0]"),
        ("layers", json!(["Ant.Cu"]), "layers[0]"),
        ("points", json!(null), "points"),
        ("points", json!({"x": 0, "y": 0}), "points"),
        (
            "points",
            json!([{"x": 0, "y": 0}, {"x": 1}, {"x": 1, "y": 1}]),
            "points[1].y",
        ),
        ("points", json!([{"x": "0", "y": 0}]), "points[0].x"),
        ("points", json!([[0, 0], [1, 0], [1, 1]]), "points[0].x"),
        (
            "points",
            points(&[(0.0, 0.0), (3000.0, 0.0), (0.0, 1.0)]),
            "points[1].x",
        ),
        ("points", points(&[(0.0, 0.0), (1.0, 0.0)]), "points"),
        (
            "points",
            points(&[(0.0, 0.0), (1.0, 0.0), (1.0, 0.0), (0.0, 0.0)]),
            "points",
        ),
        // Two vertices that differ by less than KiCad stores are one.
        (
            "points",
            points(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1e-7)]),
            "points",
        ),
        // A bow tie, a line, a spike and a vertex on another edge.
        (
            "points",
            points(&[(0.0, 0.0), (2.0, 2.0), (2.0, 0.0), (0.0, 2.0)]),
            "points",
        ),
        (
            "points",
            points(&[(0.0, 0.0), (0.1, 0.1), (0.3, 0.3)]),
            "points",
        ),
        (
            "points",
            points(&[(0.0, 0.0), (2.0, 0.0), (4.0, 0.0), (2.0, 0.0), (2.0, 2.0)]),
            "points",
        ),
        (
            "points",
            points(&[(0.0, 0.0), (4.0, 0.0), (4.0, 2.0), (2.0, 0.0), (0.0, 2.0)]),
            "points",
        ),
        ("disallow", json!(null), "disallow"),
        ("disallow", json!("tracks"), "disallow"),
        ("disallow", json!([]), "disallow"),
        ("disallow", json!(["tracks", "copperpour"]), "disallow[1]"),
        ("disallow", json!([true]), "disallow[0]"),
        ("net", json!("GND"), "net"),
    ] {
        let mut item = keepout();
        item[key] = value.clone();
        let (result, written) = create(with_keepouts(json!([keepout(), item]))).await;
        assert_eq!(
            refused_field(&result),
            format!("keepouts[1].{field}"),
            "{key}: {value}"
        );
        assert_eq!(written, None, "{key}: {value}");
    }
    for (keepouts, field) in [
        (json!(null), "keepouts"),
        (json!(keepout()), "keepouts"),
        (json!(["F.Cu"]), "keepouts[0]"),
    ] {
        let (result, _) = create(with_keepouts(keepouts)).await;
        assert_eq!(refused_field(&result), field);
    }
}

#[tokio::test]
async fn footprints_need_an_outer_layer_because_kicad_checks_no_other() {
    let mut item = keepout();
    item["disallow"] = json!(["tracks", "footprints"]);
    item["layers"] = json!(["In1.Cu", "In2.Cu"]);
    let (result, _) = create(with_keepouts(json!([item]))).await;
    assert_eq!(refused_field(&result), "keepouts[0].disallow");
    item["layers"] = json!(["In1.Cu", "B.Cu"]);
    created(with_keepouts(json!([item]))).await;
}

#[tokio::test]
async fn live_placement_still_refuses_a_keepout_by_name() {
    let written = created(with_keepouts(json!([keepout()]))).await;
    let root = parse_sexp(&written).unwrap();
    let refusal = crate::tools::library_footprint::validate_supported_children(&root);
    let reason = refusal.unwrap_err().to_string();
    assert!(reason.contains("'zone'"), "{reason}");
}

#[tokio::test]
async fn every_advertised_keepout_value_is_accepted() {
    let create_footprint = tools()
        .into_iter()
        .find(|tool| tool.name == "create_footprint")
        .unwrap();
    let schema = &create_footprint.input_schema["properties"]["keepouts"]["items"];
    assert_eq!(schema["required"], json!(["layers", "points", "disallow"]));
    let kinds = schema["properties"]["disallow"]["items"]["enum"].clone();
    assert_eq!(kinds.as_array().map(Vec::len), Some(5));
    let mut item = keepout();
    item["disallow"] = kinds;
    let written = created(with_keepouts(json!([item]))).await;
    assert_eq!(written.matches("not_allowed").count(), 5);
}

#[test]
fn a_keepout_that_does_not_read_back_is_found() {
    use crate::tools::footprint_keepouts::{first_missing, keepouts_arg};
    let mut inner = keepout();
    inner["layers"] = json!(["In1.Cu", "In2.Cu"]);
    let keepouts = keepouts_arg(&json!({"keepouts": [keepout(), inner]})).unwrap();
    let sexps: Vec<_> = keepouts.iter().map(|keepout| keepout.to_sexp()).collect();
    let missing = |zones: &[&str]| {
        let root = parse_sexp(&format!("(footprint \"X\" {})", zones.join(" "))).unwrap();
        first_missing(&root, &keepouts)
    };
    assert_eq!(missing(&[&sexps[0], &sexps[1]]), None);
    assert_eq!(missing(&[&sexps[1]]), Some(0));
    for (from, to) in [
        ("(tracks not_allowed)", "(tracks allowed)"),
        (" \"In2.Cu\"", ""),
        ("(xy 4 2)", "(xy 4 3)"),
    ] {
        let changed = sexps[1].replacen(from, to, 1);
        assert_ne!(changed, sexps[1], "{from}");
        assert_eq!(missing(&[&sexps[0], &changed]), Some(1), "{from}");
    }
}

/// The file headless KiCad 10.0.8 wrote from this tool's output
/// (`footprint_keepouts_kicad10.README.md`).
const KEEPOUTS_KICAD: &str =
    include_str!("../../tests/fixtures/footprint_keepouts_kicad10.kicad_mod");

#[tokio::test]
async fn kicad_keeps_every_keepout_clause() {
    let args = include_str!("../../tests/fixtures/footprint_keepouts.args.json");
    let written = created(serde_json::from_str(args).unwrap()).await;
    let clauses = |source: &str| item_clauses(source, |item| item.head() == Some("zone"));
    assert_eq!(clauses(&written).len(), 3);
    assert_eq!(clauses(&written), clauses(KEEPOUTS_KICAD));
    // Negative controls: one lost or changed clause is a difference.
    for (clause, replacement) in [
        ("(tracks not_allowed)", "(tracks allowed)"),
        ("(copperpour not_allowed) ", ""),
        ("(xy 6.5 -4)", "(xy 6.5 -3)"),
        (" \"In30.Cu\"", ""),
    ] {
        let lost = written.replacen(clause, replacement, 1);
        assert_ne!(lost, written, "{clause}");
        assert_ne!(clauses(&lost), clauses(KEEPOUTS_KICAD), "{clause}");
    }
}
