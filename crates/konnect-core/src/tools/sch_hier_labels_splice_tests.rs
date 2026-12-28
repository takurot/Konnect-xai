//! #37: the new blocks are spliced into files KiCad or other tools wrote in
//! less common shapes, and every other byte is kept.

use super::*;

const POINT_AND_PIN: &str = r#"{ "labels": [
    { "name": "IF_A", "x": 50.8, "y": 50.8 },
    { "name": "IF_B", "reference": "R2", "pin_number": "1" }
]}"#;

/// A sheet with no top-level symbol and KiCad 10's closing `embedded_fonts`.
fn symbolless_sheet() -> String {
    let source = sheet(&[]);
    let body = source.strip_suffix(")\n").unwrap();
    format!("{body}\t(embedded_fonts no)\n)\n")
}

async fn splice(original: &str, args: &str, count: usize) -> String {
    let (_dir, path) = fixture(original);
    let response = added(&path, serde_json::from_str(args).unwrap()).await;
    assert_eq!(response["added_count"], count, "{response}");
    let written = read(&path);
    inserted_labels(original, &written, count);
    assert_eq!(hier_labels(&written).len(), count);
    written
}

#[tokio::test]
async fn a_crlf_sheet_keeps_crlf_line_endings() {
    let original = sheet(&base_items()).replace('\n', "\r\n");
    let written = splice(&original, POINT_AND_PIN, 2).await;
    assert!(
        !written.replace("\r\n", "").contains('\n'),
        "no bare LF in a CRLF file: {written:?}"
    );
}

#[tokio::test]
async fn a_sheet_without_a_trailing_newline_keeps_its_last_byte() {
    let original = sheet(&base_items()).trim_end().to_owned();
    let written = splice(&original, POINT_AND_PIN, 2).await;
    assert!(written.ends_with("\n)"), "{written:?}");
}

#[tokio::test]
async fn a_sheet_without_symbols_gets_the_labels_before_its_closing_paren() {
    let original = symbolless_sheet();
    let written = splice(
        &original,
        r#"{ "labels": [{ "name": "IF_A", "x": 50.8, "y": 50.8 }] }"#,
        1,
    )
    .await;
    let tree = konnect_sexp::parse_sexp(&written).unwrap();
    let konnect_sexp::SexpNode::List(children) = &tree else {
        panic!("not a list")
    };
    let tags: Vec<&str> = children[children.len() - 3..]
        .iter()
        .map(|child| child.get(0).and_then(|n| n.as_str()).unwrap())
        .collect();
    assert_eq!(
        tags,
        ["sheet_instances", "embedded_fonts", "hierarchical_label"],
        "kicad-cli 10.0.8 loads a label after embedded_fonts (see the plan)"
    );
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_loads_labels_spliced_into_a_symbolless_crlf_sheet() {
    let original = symbolless_sheet().replace('\n', "\r\n");
    let (_dir, path) = fixture(&original);
    let response = added(
        &path,
        json!({ "labels": [{ "name": "IF_A", "x": 50.8, "y": 50.8 }] }),
    )
    .await;
    let config = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(
        crate::kicad_install::find_cli("").expect("installed kicad-cli"),
    )
    .args(["sch", "upgrade", "--force"])
    .arg(&path)
    .env("KICAD_CONFIG_HOME", config.path())
    .stdin(std::process::Stdio::null())
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let saved = hier_labels(&read(&path));
    assert_eq!(saved.len(), 1, "KiCad kept the label");
    assert_eq!(saved[0].0, "IF_A");
    assert_eq!(saved[0].6, response["labels"][0]["uuid"].as_str().unwrap());
}
