use super::*;
use crate::tools::ToolContext;
use std::path::{Path, PathBuf};

fn context() -> ToolContext {
    ToolContext::new(
        Default::default(),
        std::sync::Arc::new(crate::router::ToolRouter::new()),
    )
}

fn fixture(points: &[(&str, f64, f64)]) -> (tempfile::TempDir, PathBuf, String) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("route.kicad_sch");
    let mut content = String::from(
        r#"(kicad_sch (version 20250610) (uuid "11111111-1111-4111-8111-111111111111")
      (lib_symbols (symbol "Test:P" (symbol "P_1_1"
        (pin passive line (at 0 0 0) (length 0) (name "P") (number "1")))))"#,
    );
    for (index, &(reference, x, y)) in points.iter().enumerate() {
        content.push_str(&format!(
            r#"(symbol (lib_id "Test:P") (at {x} {y} 0) (unit 1)
          (uuid "22222222-2222-4222-8222-{index:012}")
          (property "Reference" "{reference}" (at {x} {y} 0)))"#
        ));
    }
    content.push(')');
    std::fs::write(&path, &content).unwrap();
    (directory, path, content)
}

fn assert_refused_unchanged(path: &Path, before: &str, result: CallToolResult) {
    assert!(result.is_error, "{result:?}");
    assert!(
        error_text(&result).contains("would_join_nets"),
        "{result:?}"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), before);
}

#[tokio::test]
async fn later_crossing_route_refuses_the_whole_batch_without_writing() {
    let (_directory, path, before) = fixture(&[
        ("R1", 0., 0.),
        ("R2", 10., 0.),
        ("R3", 5., -5.),
        ("R4", 5., 5.),
    ]);
    let result = handle_batch_connect_pins(
        &json!({"schematic":path,"connections":[
          {"ref1":"R1","pin1":"1","ref2":"R2","pin2":"1"},
          {"ref1":"R3","pin1":"1","ref2":"R4","pin2":"1"}
        ]}),
        &context(),
    )
    .await
    .unwrap();
    assert_refused_unchanged(&path, &before, result);
}

#[tokio::test]
async fn net_stub_crossing_a_foreign_pin_refuses_without_writing() {
    let (_directory, path, before) = fixture(&[("R1", 0., 0.), ("C1", 5., 0.)]);
    let result = handle_batch_connect_to_net(&json!({"schematic":path,"net":"Signal","stub_length":10.,"direction":"right","pins":[{"reference":"R1","pin_number":"1"}]}), &context()).await.unwrap();
    assert_refused_unchanged(&path, &before, result);
}

#[tokio::test]
async fn allow_join_is_explicit_and_boolean() {
    let (_directory, path, before) = fixture(&[("R1", 0., 0.), ("C1", 5., 0.)]);
    let mut args = json!({"schematic":path,"net":"Signal","stub_length":10.,"direction":"right","pins":[{"reference":"R1","pin_number":"1"}],"allow_join":"yes"});
    let result = handle_batch_connect_to_net(&args, &context())
        .await
        .unwrap();
    assert!(result.is_error);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    args["allow_join"] = json!(true);
    let result = handle_batch_connect_to_net(&args, &context())
        .await
        .unwrap();
    assert!(!result.is_error, "{result:?}");
    assert_ne!(std::fs::read_to_string(&path).unwrap(), before);
}

#[tokio::test]
async fn passthrough_refuses_a_foreign_pin_without_writing() {
    let (_directory, path, before) = fixture(&[("R1", 0., 0.), ("C1", 1.27, 0.)]);
    let result = handle_connect_passthrough(
        &json!({"schematic":path,"net_name":"SIGNAL","x":0.,"y":0.,"direction":"right"}),
        &context(),
    )
    .await
    .unwrap();
    assert_refused_unchanged(&path, &before, result);
}

#[tokio::test]
async fn passthrough_writes_an_unobstructed_stub() {
    let (_directory, path, _before) = fixture(&[("R1", 0., 0.)]);
    let result = handle_connect_passthrough(
        &json!({"schematic":path,"net_name":"SIGNAL","x":0.,"y":0.,"direction":"right"}),
        &context(),
    )
    .await
    .unwrap();
    assert!(!result.is_error, "{result:?}");
    let text = std::fs::read_to_string(path).unwrap();
    let root = konnect_sexp::parse_sexp(&text).unwrap();
    let wire = konnect_sexp::schematic::extract_wires(&root).remove(0);
    assert_eq!((wire.x1, wire.y1, wire.x2, wire.y2), (0., 0., 2.54, 0.));
}

/// R1 pin 1 at the origin, wired up to a local label `SCL`.
fn pin_on_a_labelled_wire() -> (tempfile::TempDir, PathBuf, String) {
    let (directory, path, content) = fixture(&[("R1", 0., 0.)]);
    let content = format!(
        "{}(wire (pts (xy 0 0) (xy 0 -5)) (uuid \"w-scl\"))\
         (label \"SCL\" (at 0 -5 0) (uuid \"l-scl\")))",
        content.strip_suffix(')').unwrap()
    );
    std::fs::write(&path, &content).unwrap();
    (directory, path, content)
}

#[tokio::test]
async fn connect_to_net_refuses_a_second_name_on_a_labelled_pin() {
    let (_directory, path, before) = pin_on_a_labelled_wire();
    let connect = crate::tools::sch_wiring::tools()
        .into_iter()
        .find(|definition| definition.name == "connect_to_net")
        .unwrap();
    let args = json!({"schematic": path, "reference": "R1", "pin_number": "1", "net": "SDA"});
    let result = (connect.handler)(&args, std::sync::Arc::new(context()))
        .await
        .unwrap();
    assert_refused_unchanged(&path, &before, result);
}

#[tokio::test]
async fn batch_connect_to_net_refuses_a_second_name_on_a_labelled_pin() {
    let (_directory, path, before) = pin_on_a_labelled_wire();
    let args = json!({"schematic": path, "net_name": "SDA", "pins": [{"reference": "R1", "pin_number": "1"}]});
    let result = handle_batch_connect_to_net(&args, &context())
        .await
        .unwrap();
    assert_refused_unchanged(&path, &before, result);
}

/// R1 on a wire labelled `SCL`, R2 on a wire labelled `SDA`, and R3 bare.
fn pins_on_scl_sda_and_nothing() -> (tempfile::TempDir, PathBuf) {
    let (directory, path, content) = fixture(&[("R1", 0., 0.), ("R2", 20., 0.), ("R3", 40., 0.)]);
    let content = format!(
        "{}(wire (pts (xy 0 0) (xy 0 -5)) (uuid \"w-scl\"))\
         (label \"SCL\" (at 0 -5 0) (uuid \"l-scl\"))\
         (wire (pts (xy 20 0) (xy 20 -5)) (uuid \"w-sda\"))\
         (label \"SDA\" (at 20 -5 0) (uuid \"l-sda\")))",
        content.strip_suffix(')').unwrap()
    );
    std::fs::write(&path, content).unwrap();
    (directory, path)
}

async fn connect_to_sda(path: &Path, options: serde_json::Value) -> serde_json::Value {
    let mut args = json!({"schematic": path, "net_name": "SDA", "pins": [
        {"reference": "R1", "pin_number": "1"},
        {"reference": "R2", "pin_number": "1"},
        {"reference": "R3", "pin_number": "1"}]});
    for (key, value) in options.as_object().unwrap() {
        args[key] = value.clone();
    }
    let result = handle_batch_connect_to_net(&args, &context())
        .await
        .unwrap();
    assert!(!result.is_error, "{result:?}");
    serde_json::from_str(&error_text(&result)).unwrap()
}

/// Sorted `(name, x, y)` of every label in the saved sheet.
fn saved_labels(path: &Path) -> Vec<(String, f64, f64)> {
    let root = konnect_sexp::parse_sexp(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut labels: Vec<_> = extract_all_net_labels(&root)
        .into_iter()
        .map(|label| (label.net, label.x, label.y))
        .collect();
    labels.sort_by(|a, b| a.partial_cmp(b).unwrap());
    labels
}

fn label(net: &str, x: f64, y: f64) -> (String, f64, f64) {
    (net.to_string(), x, y)
}

#[tokio::test]
async fn a_second_name_refuses_only_its_own_item() {
    let (_directory, path) = pins_on_scl_sda_and_nothing();
    let body = connect_to_sda(&path, json!({})).await;
    let outcome = &body["outcome"];
    assert_eq!(outcome["status"], "partial", "{body}");
    assert_eq!(outcome["applied"], json!([1, 2]), "{body}");
    assert_eq!(outcome["failures"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(outcome["failures"][0]["index"], 0, "{body}");
    assert_eq!(outcome["failures"][0]["kind"], "would_join_nets", "{body}");
    let message = outcome["failures"][0]["message"].as_str().unwrap();
    assert!(message.contains("SCL"), "{message}");
    assert_eq!(body["errors"], json!([message]), "{body}");
    assert_eq!(
        saved_labels(&path),
        [
            label("SCL", 0., -5.),
            label("SDA", 20., -5.),
            label("SDA", 20., 0.),
            label("SDA", 40., 0.)
        ]
    );
}

#[tokio::test]
async fn a_second_name_refuses_only_its_own_item_with_stub_wires() {
    let (_directory, path) = pins_on_scl_sda_and_nothing();
    let body = connect_to_sda(&path, json!({"stub_length": 2.54, "direction": "right"})).await;
    assert_eq!(body["outcome"]["applied"], json!([1, 2]), "{body}");
    assert_eq!(body["outcome"]["failures"][0]["kind"], "would_join_nets");
    assert_eq!(
        saved_labels(&path),
        [
            label("SCL", 0., -5.),
            label("SDA", 20., -5.),
            label("SDA", 22.54, 0.),
            label("SDA", 42.54, 0.)
        ]
    );
}

#[tokio::test]
async fn a_global_name_on_a_local_net_of_that_name_refuses_only_its_own_item() {
    let (_directory, path) = pins_on_scl_sda_and_nothing();
    let body = connect_to_sda(&path, json!({"label_type": "global_label"})).await;
    let failures = body["outcome"]["failures"].as_array().unwrap();
    let refused: Vec<_> = failures
        .iter()
        .map(|failure| (failure["index"].clone(), failure["kind"].clone()))
        .collect();
    assert_eq!(
        refused,
        [
            (json!(0), json!("would_join_nets")),
            (json!(1), json!("would_join_nets"))
        ]
    );
    assert_eq!(body["outcome"]["applied"], json!([2]), "{body}");
}

#[tokio::test]
async fn allow_join_gives_a_named_pin_a_second_name() {
    let (_directory, path) = pins_on_scl_sda_and_nothing();
    let body = connect_to_sda(&path, json!({"allow_join": true})).await;
    assert_eq!(body["outcome"]["status"], "complete", "{body}");
    assert!(saved_labels(&path).contains(&label("SDA", 0., 0.)));
}

#[tokio::test]
async fn a_named_pin_whose_stub_crosses_a_foreign_pin_refuses_the_whole_batch() {
    let (_directory, path, content) = fixture(&[("R1", 0., 0.), ("C1", 5., 0.), ("R3", 40., 0.)]);
    let before = format!(
        "{}(wire (pts (xy 0 0) (xy 0 -5)) (uuid \"w-scl\"))\
         (label \"SCL\" (at 0 -5 0) (uuid \"l-scl\")))",
        content.strip_suffix(')').unwrap()
    );
    std::fs::write(&path, &before).unwrap();
    let args = json!({"schematic": path, "net_name": "SDA", "stub_length": 10.,
        "direction": "right", "pins": [
        {"reference": "R3", "pin_number": "1"},
        {"reference": "R1", "pin_number": "1"}]});
    let result = handle_batch_connect_to_net(&args, &context())
        .await
        .unwrap();
    assert_refused_unchanged(&path, &before, result);
}

/// R1 bare at the origin and R2 at (5, 0) with a local label `SDA` on it.
fn bare_pin_beside_a_local_sda() -> (tempfile::TempDir, PathBuf, String) {
    let (directory, path, content) = fixture(&[("R1", 0., 0.), ("R2", 5., 0.)]);
    let content = format!(
        "{}(label \"SDA\" (at 5 0 0) (uuid \"l-sda\")))",
        content.strip_suffix(')').unwrap()
    );
    std::fs::write(&path, &content).unwrap();
    (directory, path, content)
}

#[tokio::test]
async fn a_global_stub_over_a_local_net_of_that_name_refuses_the_whole_batch() {
    for order in [["R1", "R2"], ["R2", "R1"]] {
        let (_directory, path, before) = bare_pin_beside_a_local_sda();
        let pins = order.map(|reference| json!({"reference": reference, "pin_number": "1"}));
        let args = json!({"schematic": path, "net_name": "SDA", "label_type": "global_label",
            "stub_length": 10., "direction": "right", "pins": pins});
        let result = handle_batch_connect_to_net(&args, &context())
            .await
            .unwrap();
        assert_refused_unchanged(&path, &before, result);
    }
}

#[tokio::test]
async fn allow_join_writes_a_global_label_over_a_local_one_of_that_name() {
    let (_directory, path, _) = bare_pin_beside_a_local_sda();
    let args = json!({"schematic": path, "net_name": "SDA", "label_type": "global_label",
        "allow_join": true, "pins": [{"reference": "R2", "pin_number": "1"}]});
    let result = handle_batch_connect_to_net(&args, &context())
        .await
        .unwrap();
    assert!(!result.is_error, "{result:?}");
    let root = konnect_sexp::parse_sexp(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        extract_all_net_labels(&root)
            .iter()
            .any(|l| l.kind == LabelKind::GlobalLabel && (l.x, l.y) == (5., 0.)),
        "{result:?}"
    );
}
