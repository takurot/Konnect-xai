//! #210: `batch_edit_schematic_components` removes and renames fields per
//! item with the single tool's refusals and verified readback, and a batch
//! carrying them is all-or-nothing. Acceptance ids (B1…) refer to
//! `docs/plans/issue-210-batch-field-edits.md`.

use super::*;
use crate::mcp::protocol::ToolContent;
use crate::outcome::BatchOutcome;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SHEET: &str = include_str!("../../tests/fixtures/component_fields_kicad10.kicad_sch");
const TOOL: &str = "batch_edit_schematic_components";

async fn batch(path: &Path, edits: Value) -> CallToolResult {
    batch_with(path, json!({"edits": edits})).await
}

async fn batch_with(path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    let definition = sch_batch::tools()
        .into_iter()
        .find(|definition| definition.name == TOOL)
        .expect("batch edit is registered");
    (definition.handler)(&args, context).await.unwrap()
}

fn body(result: &CallToolResult) -> Value {
    match result.content.first() {
        Some(ToolContent::Text { text }) => {
            serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
        }
        other => panic!("expected text, got {other:?}"),
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn sheet(dir: &tempfile::TempDir, source: &str) -> PathBuf {
    let path = dir.path().join("fields.kicad_sch");
    std::fs::write(&path, source).unwrap();
    path
}

/// The whole batch is refused as `kind`, `index` is the failing item, nothing
/// is applied and the file is byte-identical.
async fn assert_batch_refused(path: &Path, edits: Value, kind: &str, index: usize) -> Value {
    let before = read(path);
    let result = batch(path, edits.clone()).await;
    assert!(result.is_error, "accepted {edits}: {result:?}");
    let response = body(&result);
    assert_eq!(response["error"]["kind"], kind, "{edits}: {response}");
    let outcome = &response["outcome"];
    assert_eq!(outcome["applied"], json!([]), "{edits}: {outcome}");
    assert_eq!(outcome["written"], false, "{edits}: {outcome}");
    assert!(
        outcome["failures"]
            .as_array()
            .unwrap()
            .iter()
            .any(|failure| failure["index"] == index),
        "{edits}: item {index} not named in {outcome}"
    );
    assert_eq!(read(path), before, "{edits} changed the file");
    response
}

fn without_property_blocks(source: &str, name: &str) -> String {
    let opener = format!("(property \"{name}\" ");
    let mut out = source.to_owned();
    while let Some(at) = out.find(&opener) {
        let (start, end) =
            konnect_sexp::writer::find_block_with_leading_whitespace(&out, at).unwrap();
        out.replace_range(start..end, "");
    }
    out
}

/// R1 with a KiCad 10 variant override of `MPN` in its instance path.
fn variant_sheet() -> String {
    let anchor = "\t\t\t\t\t(reference \"R1\")\n\t\t\t\t\t(unit 1)\n";
    assert!(SHEET.contains(anchor));
    SHEET.replace(
        anchor,
        &format!(
            "{anchor}\t\t\t\t\t(variant (name \"Lite\")\n\
             \t\t\t\t\t\t(field (name \"MPN\") (value \"VAR-MPN\"))\n\
             \t\t\t\t\t)\n"
        ),
    )
}

// B1: one batch removes from a three-unit symbol and renames on another part;
// only the removed blocks and the renamed name tokens change.
#[tokio::test]
async fn batch_removes_and_renames_with_verified_readback() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);

    let result = batch(
        &path,
        json!([
            {"reference": "U1", "remove_fields": ["MPN"]},
            {"reference": "R1", "rename_fields": {"LCSC": "LCSC Part"}}
        ]),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["outcome"]["applied"], json!([0, 1]), "{response}");
    assert_eq!(response["outcome"]["written"], true, "{response}");

    let edits = response["field_edits"].as_array().expect("field_edits");
    assert_eq!(edits.len(), 2, "{response}");
    assert_eq!(edits[0]["index"], 0);
    assert_eq!(edits[0]["reference"], "U1");
    assert_eq!(
        edits[0]["removed_fields"],
        json!([{"name": "MPN", "units": 3}])
    );
    let u1_units = edits[0]["units"].as_array().expect("U1 readback");
    assert_eq!(u1_units.len(), 3, "{response}");
    for unit in u1_units {
        assert!(unit["fields"].get("MPN").is_none(), "{unit}");
        assert_eq!(unit["fields"]["LCSC"], "C679002", "{unit}");
    }
    assert_eq!(edits[1]["index"], 1);
    assert_eq!(
        edits[1]["renamed_fields"],
        json!([{"from": "LCSC", "to": "LCSC Part", "units": 1}])
    );
    let r1 = &edits[1]["units"][0];
    assert!(r1["fields"].get("LCSC").is_none(), "{r1}");
    assert_eq!(r1["fields"]["LCSC Part"], "C679001", "{r1}");

    let after = read(&path);
    let expected = SHEET.replace(
        "(property \"LCSC\" \"C679001\"",
        "(property \"LCSC Part\" \"C679001\"",
    );
    let r1_mpn = "(property \"MPN\" \"MPN-679-R1\"";
    assert!(after.contains(r1_mpn));
    assert_eq!(after.matches("(property \"MPN\"").count(), 1);
    assert_eq!(
        without_property_blocks(&after, "MPN"),
        without_property_blocks(&expected, "MPN"),
        "only U1's MPN blocks and R1's LCSC name may differ"
    );
}

// B1: structural edits and value edits in one item land together.
#[tokio::test]
async fn structural_and_value_edits_in_one_item_land_together() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = batch(
        &path,
        json!([{"reference": "R1", "value": "22k", "remove_fields": ["MPN"],
                "fields": {"LCSC": "C1"}}]),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let after = read(&path);
    assert!(!after.contains("MPN-679-R1"));
    assert!(after.contains("(property \"Value\" \"22k\""));
    assert!(after.contains("(property \"LCSC\" \"C1\""));
}

// B2: every single-tool refusal refuses the whole batch, naming the item.
#[tokio::test]
async fn invalid_requests_refuse_the_whole_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let valid = json!({"reference": "U1", "remove_fields": ["LCSC"]});
    for bad in [
        json!({"reference": "R1", "remove_fields": ["Description"]}),
        json!({"reference": "R1", "remove_fields": ["value"]}),
        json!({"reference": "R1", "remove_fields": ["ki_keywords"]}),
        json!({"reference": "R1", "rename_fields": {"Footprint": "X"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "DNP"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "ki_x"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "a\nb"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "MPN"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "LCSC", "LCSC": "MPN"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "Part", "LCSC": "part"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "lcsc", "LCSC": "X"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"}, "remove_fields": ["MPN"]}),
        json!({"reference": "R1", "remove_fields": ["MPN"], "fields": {"MPN": "v"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"}, "fields": {"X": "v"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "Part"}, "fields": {"part": "v"}}),
        json!({"reference": "R1", "remove_fields": ["MPN"], "fields": {"mpn": "v"}}),
        json!({"reference": "R1", "remove_fields": "MPN"}),
        json!({"reference": "R1", "remove_fields": []}),
        json!({"reference": "R1", "remove_fields": [1]}),
        json!({"reference": "R1", "rename_fields": ["MPN"]}),
        json!({"reference": "R1", "rename_fields": {"MPN": 3}}),
        json!({"reference": "R1", "rename_fields": {"Nope": "Never"}}),
    ] {
        let response = assert_batch_refused(
            &path,
            json!([valid.clone(), bad.clone()]),
            "invalid_argument",
            1,
        )
        .await;
        let field = response["error"]["field"].as_str().unwrap_or_default();
        assert!(
            field == "edits[1].remove_fields" || field == "edits[1].rename_fields",
            "{bad}: {response}"
        );
    }
}

// B2: collisions and variant overrides are plan_blocked for the batch.
#[tokio::test]
async fn collisions_and_variant_overrides_are_plan_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, &variant_sheet());
    for (valid, bad) in [
        (
            json!({"reference": "R1", "value": "4k7"}),
            json!({"reference": "U1", "rename_fields": {"MPN": "lcsc"}}),
        ),
        (
            json!({"reference": "U1", "value": "LM2904"}),
            json!({"reference": "R1", "remove_fields": ["MPN"]}),
        ),
        (
            json!({"reference": "U1", "value": "LM2904"}),
            json!({"reference": "R1", "rename_fields": {"LCSC": "MPN2", "MPN": "Part"}}),
        ),
    ] {
        let response =
            assert_batch_refused(&path, json!([valid, bad.clone()]), "plan_blocked", 1).await;
        assert_eq!(response["error"]["operation"], TOOL, "{response}");
    }
}

// B2: one component edited structurally by two items depends on item order.
#[tokio::test]
async fn a_structural_reference_cannot_appear_in_two_items() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    for edits in [
        json!([
            {"reference": "R1", "rename_fields": {"MPN": "Part"}},
            {"reference": "R1", "fields": {"Part": "x"}}
        ]),
        json!([
            {"reference": "R1", "value": "1k"},
            {"reference": "R1", "remove_fields": ["MPN"]}
        ]),
        json!([
            {"reference": "R1", "remove_fields": ["MPN"]},
            {"reference": "R1", "remove_fields": ["LCSC"]}
        ]),
    ] {
        assert_batch_refused(&path, edits, "invalid_argument", 1).await;
    }
}

// B3: a structural batch with any refused item writes nothing.
#[tokio::test]
async fn mixed_batch_with_a_refused_item_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    for bad in [
        json!({"reference": "R99", "value": "1k"}),
        json!({"reference": "R1", "fields": {"Missing": "x"}}),
    ] {
        let response = assert_batch_refused(
            &path,
            json!([{"reference": "U1", "rename_fields": {"MPN": "Part"}}, bad.clone()]),
            "batch_failed",
            1,
        )
        .await;
        assert_eq!(response["updated_count"], 0, "{bad}: {response}");
    }
}

// B4: the same structural batch twice is a no-op the second time.
#[tokio::test]
async fn repeating_a_structural_batch_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let edits = json!([
        {"reference": "U1", "remove_fields": ["MPN"]},
        {"reference": "R1", "rename_fields": {"MPN": "Part"}}
    ]);
    let first = batch(&path, edits.clone()).await;
    assert!(!first.is_error, "{first:?}");
    let written = read(&path);

    let second = batch(&path, edits).await;
    assert!(!second.is_error, "{second:?}");
    let response = body(&second);
    assert_eq!(response["outcome"]["written"], false, "{response}");
    assert_eq!(response["outcome"]["applied"], json!([0, 1]), "{response}");
    assert_eq!(response["field_edits"][0]["already_absent"], json!(["MPN"]));
    assert_eq!(
        response["field_edits"][1]["already_renamed"],
        json!([{"from": "MPN", "to": "Part", "value": "MPN-679-R1"}])
    );
    assert_eq!(read(&path), written);
    let u1_units = response["field_edits"][0]["units"].as_array().unwrap();
    assert_eq!(u1_units.len(), 3, "{response}");
    assert!(u1_units
        .iter()
        .all(|unit| unit["fields"].get("MPN").is_none()));
    assert_eq!(
        response["field_edits"][1]["units"][0]["fields"]["Part"],
        "MPN-679-R1"
    );
}

// A field named as a text variable in the original sheet is reported.
#[tokio::test]
async fn text_variable_references_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let source = SHEET.replace(
        "(property \"Description\" \"Resistor\"",
        "(property \"Description\" \"Resistor ${MPN}\"",
    );
    let path = sheet(&dir, &source);
    let result = batch(
        &path,
        json!([
            {"reference": "U1", "remove_fields": ["LCSC"]},
            {"reference": "R1", "remove_fields": ["MPN"]}
        ]),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let edits = &body(&result)["field_edits"];
    assert_eq!(edits[0]["text_variable_references"], json!([]), "{edits}");
    assert_eq!(
        edits[1]["text_variable_references"],
        json!(["Resistor ${MPN}"]),
        "{edits}"
    );
}

// B5: a prospective document that does not match the plan writes nothing.
#[tokio::test]
async fn prospective_mismatch_refuses_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    sch_components::inject_component_prospective_fault(
        "(property \"LCSC\" \"C679001\"",
        "(property \"MPN\" \"MPN-679-R1\") (property \"LCSC\" \"C679001\"",
    );
    let result = batch(
        &path,
        json!([{"reference": "R1", "remove_fields": ["MPN"]}]),
    )
    .await;
    assert_commit_refused(&result);
    assert_eq!(read(&path), SHEET);
}

fn assert_commit_refused(result: &CallToolResult) {
    assert!(result.is_error, "{result:?}");
    let outcome = &body(result)["outcome"];
    assert_eq!(outcome["status"], "failed", "{outcome}");
    assert_eq!(outcome["written"], false, "{outcome}");
    assert_eq!(outcome["applied"], json!([]), "{outcome}");
}

// B5: a native-attribute batch whose prospective readback differs now also
// carries the batch outcome.
#[tokio::test]
async fn attribute_batch_prospective_mismatch_carries_the_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    sch_components::inject_component_prospective_fault(
        "(property \"Value\" \"10k\"",
        "(property \"Value\" \"11k\"",
    );
    let result = batch(&path, json!([{"reference": "R1", "dnp": true}])).await;
    assert_commit_refused(&result);
    assert_eq!(read(&path), SHEET);
}

// B7: the schema advertises both keys on every item.
#[test]
fn schema_advertises_structural_keys() {
    let definition = sch_batch::tools()
        .into_iter()
        .find(|definition| definition.name == TOOL)
        .unwrap();
    let item = &definition.input_schema["properties"]["edits"]["items"]["properties"];
    assert_eq!(item["remove_fields"]["type"], "array", "{item}");
    assert_eq!(item["rename_fields"]["type"], "object", "{item}");
}

// B9: names with quotes and backslashes rename and remove through the batch.
#[tokio::test]
async fn escaped_names_rename_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let renamed = batch(
        &path,
        json!([{"reference": "R1", "rename_fields": {"MPN": "a\"b\\c"}}]),
    )
    .await;
    assert!(!renamed.is_error, "{renamed:?}");
    assert_eq!(
        body(&renamed)["field_edits"][0]["units"][0]["fields"]["a\"b\\c"],
        "MPN-679-R1"
    );
    assert!(read(&path).contains(r#"(property "a\"b\\c" "MPN-679-R1""#));

    let removed = batch(
        &path,
        json!([{"reference": "R1", "remove_fields": ["a\"b\\c"]}]),
    )
    .await;
    assert!(!removed.is_error, "{removed:?}");
    assert!(!read(&path).contains("MPN-679-R1"));
}

// B9: a case-only rename fixes the spelling of the same field.
#[tokio::test]
async fn case_only_rename_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = batch(
        &path,
        json!([{"reference": "R1", "rename_fields": {"MPN": "mpn"}}]),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert!(read(&path).contains("(property \"mpn\" \"MPN-679-R1\""));
}

// B9: a field held by only some units is removed where it is.
#[tokio::test]
async fn a_field_on_some_units_is_removed_where_present() {
    let dir = tempfile::tempdir().unwrap();
    let opener = "(property \"MPN\" \"MPN-679-U1\"";
    let at = SHEET.find(opener).unwrap();
    let (start, end) = konnect_sexp::writer::find_block_with_leading_whitespace(SHEET, at).unwrap();
    let partial = format!("{}{}", &SHEET[..start], &SHEET[end..]);
    let path = sheet(&dir, &partial);
    let result = batch(
        &path,
        json!([{"reference": "U1", "remove_fields": ["MPN"]}]),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(
        body(&result)["field_edits"][0]["removed_fields"],
        json!([{"name": "MPN", "units": 2}])
    );
    assert!(!read(&path).contains("MPN-679-U1"));
}

// B9: native attributes and structural edits, in one item and in two.
#[tokio::test]
async fn structural_edits_combine_with_native_attributes() {
    for edits in [
        json!([{"reference": "R1", "dnp": true, "remove_fields": ["MPN"]}]),
        json!([
            {"reference": "U1", "dnp": true},
            {"reference": "R1", "remove_fields": ["MPN"]}
        ]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = sheet(&dir, SHEET);
        let result = batch(&path, edits.clone()).await;
        assert!(!result.is_error, "{edits}: {result:?}");
        let response = body(&result);
        assert_eq!(
            response["attributes_observed"].as_array().map(Vec::len),
            Some(1),
            "{edits}: {response}"
        );
        let after = read(&path);
        assert!(!after.contains("MPN-679-R1"), "{edits}");
        assert!(after.contains("(dnp yes)"), "{edits}");
        assert!(
            response["field_edits"][0]["units"][0]["fields"]
                .get("MPN")
                .is_none(),
            "{edits}: {response}"
        );
    }
}

// B9: unannotated symbols that share a unit number cannot be bound.
#[tokio::test]
async fn unannotated_duplicates_are_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(
        &dir,
        &SHEET
            .replace("\"U1\"", "\"U?\"")
            .replace("\"R1\"", "\"U?\""),
    );
    assert_batch_refused(
        &path,
        json!([{"reference": "U?", "remove_fields": ["MPN"]}]),
        "ambiguous_target",
        0,
    )
    .await;
}

// B5: a readback failure after the write is uncertain, one before it failed.
#[test]
fn commit_failures_carry_the_batch_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let committed = BatchOutcome {
        applied: vec![0],
        written: true,
        ..BatchOutcome::new(1)
    };

    let uncertain = sch_batch::batch_commit_failure(
        committed.clone(),
        &crate::tools::mutation_outcome_uncertain(&path, TOOL, "readback differs"),
        &path,
    );
    let response = body(&uncertain);
    assert_eq!(response["error"]["kind"], "mutation_outcome_uncertain");
    assert_eq!(response["outcome"]["status"], "uncertain", "{response}");
    assert_eq!(response["outcome"]["written"], Value::Null, "{response}");
    assert_eq!(response["outcome"]["retry"]["safe"], false, "{response}");

    let refused = sch_batch::batch_commit_failure(
        committed,
        &crate::tools::invalid_arg("edits", "prospective readback differs"),
        &path,
    );
    let response = body(&refused);
    assert_eq!(response["outcome"]["status"], "failed", "{response}");
    assert_eq!(response["outcome"]["written"], false, "{response}");
    assert_eq!(response["outcome"]["applied"], json!([]), "{response}");
}

// B2: a structural item without a reference is refused, naming that key.
#[tokio::test]
async fn a_structural_item_needs_a_reference() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let response = assert_batch_refused(
        &path,
        json!([{"reference": "U1", "value": "LM2904"}, {"remove_fields": ["MPN"]}]),
        "invalid_argument",
        1,
    )
    .await;
    assert_eq!(
        response["error"]["field"], "edits[1].reference",
        "{response}"
    );
}

// B1: a plain field item lands in the same verified write as a structural one.
#[tokio::test]
async fn a_plain_item_lands_beside_a_structural_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = batch(
        &path,
        json!([
            {"reference": "R1", "value": "22k"},
            {"reference": "U1", "remove_fields": ["MPN"]}
        ]),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(body(&result)["outcome"]["applied"], json!([0, 1]));
    let after = read(&path);
    assert!(after.contains("(property \"Value\" \"22k\""));
    assert!(!after.contains("MPN-679-U1"));
    assert!(after.contains("MPN-679-R1"));
}

// #231: create_missing refuses a field differing only in case from an existing
// one, and the whole batch writes nothing.
#[tokio::test]
async fn create_missing_refuses_a_case_variant_of_an_existing_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = batch_with(
        &path,
        json!({
            "create_missing": true,
            "edits": [
                {"reference": "R1", "value": "4k7", "fields": {"Note": "landed?"}},
                {"reference": "U1", "fields": {"mpn": "v"}}
            ]
        }),
    )
    .await;
    assert!(result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(response["error"]["kind"], "plan_blocked", "{response}");
    assert_eq!(response["error"]["operation"], TOOL, "{response}");
    assert!(
        response["error"]["reasons"].to_string().contains("'MPN'"),
        "{response}"
    );
    let outcome = &response["outcome"];
    assert_eq!(outcome["applied"], json!([]), "{outcome}");
    assert_eq!(outcome["written"], false, "{outcome}");
    assert!(
        outcome["failures"]
            .as_array()
            .unwrap()
            .iter()
            .any(|failure| failure["index"] == 1),
        "{outcome}"
    );
    assert_eq!(read(&path), SHEET);
}

#[tokio::test]
async fn create_missing_updates_an_exact_field_name_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = batch_with(
        &path,
        json!({"create_missing": true, "edits": [{"reference": "U1", "fields": {"MPN": "NEW"}}]}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(
        read(&path),
        SHEET.replace(
            "(property \"MPN\" \"MPN-679-U1\"",
            "(property \"MPN\" \"NEW\""
        )
    );
}
