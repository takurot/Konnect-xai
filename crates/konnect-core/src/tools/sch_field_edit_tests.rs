//! #37: `edit_schematic_component` removes and renames custom fields on a
//! placed symbol, and sets `Value` honestly. Acceptance ids (A1…) refer to
//! `docs/plans/issue-37-symbol-fields.md`.

use super::*;
use crate::mcp::protocol::ToolContent;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SHEET: &str = include_str!("../../tests/fixtures/component_fields_kicad10.kicad_sch");
const POWER_SHEET: &str = include_str!("../../tests/fixtures/power_rail.kicad_sch");

fn definition(tool: &str) -> ToolDef {
    sch_components::tools()
        .into_iter()
        .chain(sch_batch::tools())
        .find(|definition| definition.name == tool)
        .unwrap_or_else(|| panic!("{tool} is registered"))
}

async fn call(tool: &str, path: &Path, mut args: Value) -> CallToolResult {
    args["schematic"] = json!(path.display().to_string());
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    (definition(tool).handler)(&args, context).await.unwrap()
}

async fn edit(path: &Path, args: Value) -> CallToolResult {
    call("edit_schematic_component", path, args).await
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

/// Refused as `kind` (naming `field` when given) with the file untouched.
async fn assert_refused(path: &Path, args: Value, kind: &str, field: Option<&str>) -> Value {
    let before = read(path);
    let result = edit(path, args.clone()).await;
    assert!(result.is_error, "accepted {args}: {result:?}");
    let error = body(&result)["error"].clone();
    assert_eq!(error["kind"], kind, "{args}: {error}");
    if let Some(field) = field {
        assert_eq!(error["field"], field, "{args}: {error}");
    }
    assert_eq!(read(path), before, "{args} changed the file");
    error
}

/// The text of every `(property "name" …)` block in `source`, removed, so a
/// remove can be checked as "exactly these blocks went away".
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

// A1: remove from a single-unit and a three-unit symbol.
#[tokio::test]
async fn remove_deletes_the_field_from_every_unit_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);

    let result = edit(&path, json!({"reference": "U1", "remove_fields": ["MPN"]})).await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(
        response["removed_fields"],
        json!([{"name": "MPN", "units": 3}]),
        "{response}"
    );
    for unit in response["units"].as_array().unwrap() {
        assert!(unit["fields"].get("MPN").is_none(), "{unit}");
        assert_eq!(unit["fields"]["LCSC"], "C679002", "{unit}");
    }

    // Exactly U1's three MPN blocks are gone; R1's MPN and every other byte stay.
    let after = read(&path);
    let r1_mpn = "(property \"MPN\" \"MPN-679-R1\"";
    assert!(after.contains(r1_mpn));
    let expected = without_property_blocks(SHEET, "MPN");
    assert_eq!(
        without_property_blocks(&after, "MPN"),
        expected,
        "only MPN blocks may differ"
    );
    assert_eq!(after.matches("(property \"MPN\"").count(), 1);
}

// A2: rename keeps value, position, visibility and every other byte.
#[tokio::test]
async fn rename_changes_only_the_name_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);

    let result = edit(
        &path,
        json!({"reference": "U1", "rename_fields": {"LCSC": "LCSC Part"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    assert_eq!(
        response["renamed_fields"],
        json!([{"from": "LCSC", "to": "LCSC Part", "units": 3}]),
        "{response}"
    );
    for unit in response["units"].as_array().unwrap() {
        assert!(unit["fields"].get("LCSC").is_none(), "{unit}");
        assert_eq!(unit["fields"]["LCSC Part"], "C679002", "{unit}");
    }
    let after = read(&path);
    let expected = SHEET.replace(
        "(property \"LCSC\" \"C679002\"",
        "(property \"LCSC Part\" \"C679002\"",
    );
    assert_eq!(after, expected);
}

// A10: names with quotes and backslashes are escaped (#11).
#[tokio::test]
async fn escaped_names_rename_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);

    let renamed = edit(
        &path,
        json!({"reference": "R1", "rename_fields": {"MPN": "a\"b\\c"}}),
    )
    .await;
    assert!(!renamed.is_error, "{renamed:?}");
    assert_eq!(body(&renamed)["fields"]["a\"b\\c"], "MPN-679-R1");
    assert!(read(&path).contains(r#"(property "a\"b\\c" "MPN-679-R1""#));

    let removed = edit(
        &path,
        json!({"reference": "R1", "remove_fields": ["a\"b\\c"]}),
    )
    .await;
    assert!(!removed.is_error, "{removed:?}");
    assert!(!read(&path).contains("MPN-679-R1"));
}

// A3: mandatory, reserved and malformed requests are refused before writing.
#[tokio::test]
async fn mandatory_reserved_and_malformed_requests_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    for name in [
        "Reference",
        "Value",
        "Footprint",
        "Datasheet",
        "Description",
        "value",
    ] {
        assert_refused(
            &path,
            json!({"reference": "R1", "remove_fields": [name]}),
            "invalid_argument",
            Some("remove_fields"),
        )
        .await;
        assert_refused(
            &path,
            json!({"reference": "R1", "rename_fields": {name: "Other"}}),
            "invalid_argument",
            Some("rename_fields"),
        )
        .await;
        assert_refused(
            &path,
            json!({"reference": "R1", "rename_fields": {"MPN": name}}),
            "invalid_argument",
            Some("rename_fields"),
        )
        .await;
    }
    for bad_new in ["DNP", "dnp", "ki_keywords", "", "   ", "a\nb", "MPN"] {
        assert_refused(
            &path,
            json!({"reference": "R1", "rename_fields": {"MPN": bad_new}}),
            "invalid_argument",
            Some("rename_fields"),
        )
        .await;
    }
    for (key, value) in [
        ("remove_fields", json!("MPN")),
        ("remove_fields", json!([1])),
        ("remove_fields", json!([])),
        ("remove_fields", json!(["MPN", "MPN"])),
        ("remove_fields", json!([""])),
        ("rename_fields", json!(["MPN"])),
        ("rename_fields", json!({"MPN": 3})),
        ("rename_fields", json!({})),
    ] {
        assert_refused(
            &path,
            json!({"reference": "R1", key: value}),
            "invalid_argument",
            Some(key),
        )
        .await;
    }
}

// A3: overlapping requests in one call are ambiguous.
#[tokio::test]
async fn overlapping_requests_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    for args in [
        json!({"reference": "R1", "rename_fields": {"MPN": "X", "LCSC": "X"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"}, "remove_fields": ["MPN"]}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"}, "remove_fields": ["X"]}),
        json!({"reference": "R1", "rename_fields": {"MPN": "LCSC", "LCSC": "MPN"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X", "X": "Y"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "Part", "LCSC": "part"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "lcsc", "LCSC": "X"}}),
        json!({"reference": "R1", "remove_fields": ["MPN"], "fields": {"MPN": "v"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"}, "fields": {"X": "v"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"}, "fields": {"MPN": "v"}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "Part"}, "fields": {"part": "v"}}),
        json!({"reference": "R1", "remove_fields": ["MPN"],
               "field_placements": {"mpn": {"hide": false}}}),
        json!({"reference": "R1", "remove_fields": ["MPN"],
               "field_placements": {"MPN": {"hide": false}}}),
        json!({"reference": "R1", "rename_fields": {"MPN": "X"},
               "field_placements": {"X": {"hide": false}}}),
    ] {
        assert_refused(&path, args, "invalid_argument", None).await;
    }
}

// A3: a rename onto a field the symbol already has is refused.
#[tokio::test]
async fn rename_onto_an_existing_field_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let error = assert_refused(
        &path,
        json!({"reference": "U1", "rename_fields": {"MPN": "LCSC"}}),
        "plan_blocked",
        None,
    )
    .await;
    assert!(error.to_string().contains("LCSC"), "{error}");
}

// A4: the same call twice writes nothing the second time.
#[tokio::test]
async fn repeating_remove_or_rename_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);

    let first = edit(&path, json!({"reference": "R1", "remove_fields": ["MPN"]})).await;
    assert!(!first.is_error, "{first:?}");
    let after_first = read(&path);
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let second = edit(&path, json!({"reference": "R1", "remove_fields": ["MPN"]})).await;
    assert!(!second.is_error, "{second:?}");
    let response = body(&second);
    assert_eq!(response["already_absent"], json!(["MPN"]), "{response}");
    assert_eq!(response["removed_fields"], json!([]), "{response}");
    assert_eq!(read(&path), after_first);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );

    let rename = json!({"reference": "R1", "rename_fields": {"LCSC": "JLC"}});
    assert!(!edit(&path, rename.clone()).await.is_error);
    let after_rename = read(&path);
    let again = edit(&path, rename).await;
    assert!(!again.is_error, "{again:?}");
    assert_eq!(
        body(&again)["already_renamed"],
        json!([{"from": "LCSC", "to": "JLC", "value": "C679001"}])
    );
    assert_eq!(read(&path), after_rename);
}

// A5: a rename with neither name present cannot be a retry.
#[tokio::test]
async fn rename_of_a_missing_field_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    assert_refused(
        &path,
        json!({"reference": "R1", "rename_fields": {"Nope": "Other"}}),
        "invalid_argument",
        Some("rename_fields"),
    )
    .await;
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
             \t\t\t\t\t\t(field (name \"Alt\") (value \"VAR-ALT\"))\n\
             \t\t\t\t\t)\n"
        ),
    )
}

// A6: a field a variant overrides cannot be removed or renamed, nor can
// another field take the overridden name.
#[tokio::test]
async fn variant_overrides_block_remove_and_rename() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, &variant_sheet());
    for args in [
        json!({"reference": "R1", "remove_fields": ["MPN"]}),
        json!({"reference": "R1", "rename_fields": {"MPN": "Part"}}),
        json!({"reference": "R1", "rename_fields": {"LCSC": "Alt"}}),
    ] {
        let error = assert_refused(&path, args, "plan_blocked", None).await;
        assert!(error.to_string().contains("Lite"), "{error}");
    }
    // A field no variant names is still free to go.
    let result = edit(&path, json!({"reference": "R1", "remove_fields": ["LCSC"]})).await;
    assert!(!result.is_error, "{result:?}");
}

// A7: an equal value writes nothing; a new value leaves Reference,
// instances and lib_symbols alone and reports the library default.
#[tokio::test]
async fn value_is_idempotent_and_keeps_annotation() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);

    let same = edit(&path, json!({"reference": "R1", "value": "10k"})).await;
    assert!(!same.is_error, "{same:?}");
    let response = body(&same);
    assert_eq!(response["unchanged_fields"], json!(["Value"]), "{response}");
    assert_eq!(response["changes"], json!([]), "{response}");
    assert_eq!(response["library_value"], "R", "{response}");
    assert_eq!(read(&path), SHEET);

    let changed = edit(&path, json!({"reference": "R1", "value": "4k7"})).await;
    assert!(!changed.is_error, "{changed:?}");
    let response = body(&changed);
    assert_eq!(response["value"], "4k7", "{response}");
    assert_eq!(response["reference"], "R1", "{response}");
    assert_eq!(response["library_value"], "R", "{response}");
    assert_eq!(
        read(&path),
        SHEET.replace("(property \"Value\" \"10k\"", "(property \"Value\" \"4k7\"")
    );
}

// Equal custom field values are a no-op too, not a "No fields were updated" error.
#[tokio::test]
async fn equal_custom_field_value_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = edit(
        &path,
        json!({"reference": "U1", "fields": {"MPN": "MPN-679-U1"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(body(&result)["unchanged_fields"], json!(["MPN"]));
    assert_eq!(read(&path), SHEET);
}

// A8: a power symbol's Value is its net name.
#[tokio::test]
async fn power_symbol_value_change_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, POWER_SHEET);
    assert_refused(
        &path,
        json!({"reference": "#PWR01", "value": "VCC"}),
        "plan_blocked",
        None,
    )
    .await;
    let same = edit(&path, json!({"reference": "#PWR01", "value": "GND"})).await;
    assert!(!same.is_error, "{same:?}");
    assert_eq!(read(&path), POWER_SHEET);
    // An ordinary part on the same sheet is still editable.
    let r1 = edit(&path, json!({"reference": "R1", "value": "22k"})).await;
    assert!(!r1.is_error, "{r1:?}");
}

// A8: the batch tool refuses the power symbol item through value or fields.Value.
#[tokio::test]
async fn batch_refuses_power_symbol_value_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, POWER_SHEET);
    for item in [
        json!({"reference": "#PWR01", "value": "VCC"}),
        json!({"reference": "#PWR01", "fields": {"Value": "VCC"}}),
    ] {
        let result = call(
            "batch_edit_schematic_components",
            &path,
            json!({"edits": [item.clone()]}),
        )
        .await;
        assert!(result.is_error, "accepted {item}: {result:?}");
        assert_eq!(read(&path), POWER_SHEET, "{item}");
    }
}

// Remove/rename refuse the UUID selector like every other field edit.
#[tokio::test]
async fn uuid_selector_refuses_structural_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    assert_refused(
        &path,
        json!({"uuid": "8b9b7750-3421-4b18-92a3-4bddb63e9056", "new_reference": "R9",
               "remove_fields": ["MPN"]}),
        "invalid_argument",
        Some("remove_fields"),
    )
    .await;
}

// A strings referencing a removed field are reported, not rewritten.
#[tokio::test]
async fn text_variable_references_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let source = SHEET.replace(
        "(property \"Description\" \"Resistor\"",
        "(property \"Description\" \"Resistor ${MPN}\"",
    );
    let path = sheet(&dir, &source);
    let result = edit(&path, json!({"reference": "R1", "remove_fields": ["MPN"]})).await;
    assert!(!result.is_error, "{result:?}");
    let refs = body(&result)["text_variable_references"].clone();
    assert_eq!(refs, json!(["Resistor ${MPN}"]), "{refs}");
}

// Structural edits combine with value edits in one verified write.
#[tokio::test]
async fn structural_and_value_edits_land_together() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = edit(
        &path,
        json!({"reference": "U1", "value": "LM2904", "remove_fields": ["MPN"],
               "rename_fields": {"LCSC": "JLC"}, "fields": {"Note": "x"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let response = body(&result);
    for unit in response["units"].as_array().unwrap() {
        assert_eq!(unit["fields"]["Value"], "LM2904");
        assert_eq!(unit["fields"]["JLC"], "C679002");
        assert_eq!(unit["fields"]["Note"], "x");
        assert!(unit["fields"].get("MPN").is_none());
    }
}

// A11: a prospective write that does not match the plan writes nothing.
#[tokio::test]
async fn prospective_mismatch_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    // Put the removed field back into the prospective document.
    sch_components::inject_component_prospective_fault(
        "(property \"LCSC\" \"C679001\"",
        "(property \"MPN\" \"MPN-679-R1\") (property \"LCSC\" \"C679001\"",
    );
    let result = edit(&path, json!({"reference": "R1", "remove_fields": ["MPN"]})).await;
    assert!(result.is_error, "{result:?}");
    assert_eq!(read(&path), SHEET);
}

// A14: a case-only rename fixes the spelling of the same field.
#[tokio::test]
async fn case_only_rename_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = edit(
        &path,
        json!({"reference": "R1", "rename_fields": {"MPN": "mpn"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(body(&result)["fields"]["mpn"], "MPN-679-R1");
    // A case-only collision with a different field is still refused.
    assert_refused(
        &path,
        json!({"reference": "R1", "rename_fields": {"mpn": "lcsc"}}),
        "plan_blocked",
        None,
    )
    .await;
}

// A13: a structural edit is all-or-nothing with the rest of the call.
#[tokio::test]
async fn structural_edit_with_a_failing_value_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    // U1's unit 2 block (first placed unit in the file; two-tab indent, the
    // lib_symbols copy has three) loses its Value, so the value edit fails on
    // that unit.
    let at = SHEET.find("\n\t\t(property \"Value\" \"LM358\"").unwrap() + 1;
    let (start, end) = konnect_sexp::writer::find_block_with_leading_whitespace(SHEET, at).unwrap();
    let mut source = SHEET.to_owned();
    source.replace_range(start..end, "");
    let path = sheet(&dir, &source);
    let result = edit(
        &path,
        json!({"reference": "U1", "value": "LM2904", "remove_fields": ["MPN"]}),
    )
    .await;
    assert!(result.is_error, "{result:?}");
    assert_eq!(read(&path), source);
}

#[tokio::test]
async fn uuid_selector_refuses_rename_fields_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    assert_refused(
        &path,
        json!({"uuid": "8b9b7750-3421-4b18-92a3-4bddb63e9056", "new_reference": "R9",
               "rename_fields": {"MPN": "X"}}),
        "invalid_argument",
        Some("rename_fields"),
    )
    .await;
}

/// A local power symbol with an ordinary reference, drawn through a
/// `lib_name` that differs from its `lib_id`, so only the embedded
/// library symbol's `(power local)` marks it as a power symbol.
const LOCAL_POWER_SHEET: &str = "(kicad_sch\n  (version 20260306)\n  (generator \"eeschema\")\n  (uuid \"root\")\n  (lib_symbols\n    (symbol \"VLOCAL_1\"\n      (power local)\n      (property \"Value\" \"VLOCAL\" (at 0 0 0))\n      (symbol \"VLOCAL_1_1_1\"\n        (pin power_in line (at 0 0 270) (length 0) (name \"\") (number \"1\"))\n      )\n    )\n  )\n  (symbol\n    (lib_name \"VLOCAL_1\")\n    (lib_id \"power:VLOCAL\")\n    (at 100 110 0)\n    (unit 1)\n    (uuid \"p1\")\n    (property \"Reference\" \"P1\" (at 100 110 0))\n    (property \"Value\" \"VLOCAL\" (at 100 110 0))\n  )\n  (sheet_instances (path \"/\" (page \"1\")))\n)\n";

// Review: the library `(power local)` marker, reached through lib_name, is
// enough on its own (no `#` reference) in both tools.
#[tokio::test]
async fn local_power_symbol_found_through_lib_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, LOCAL_POWER_SHEET);
    assert_refused(
        &path,
        json!({"reference": "P1", "value": "VOTHER"}),
        "plan_blocked",
        None,
    )
    .await;
    let batch = call(
        "batch_edit_schematic_components",
        &path,
        json!({"edits": [{"reference": "P1", "fields": {"value": "VOTHER"}}]}),
    )
    .await;
    assert!(batch.is_error, "{batch:?}");
    let batch = call(
        "batch_edit_schematic_components",
        &path,
        json!({"edits": [{"reference": "P1", "value": "VOTHER"}]}),
    )
    .await;
    assert!(batch.is_error, "{batch:?}");
    assert_eq!(read(&path), LOCAL_POWER_SHEET);
}

// Review: a private property renames and removes by its name token only.
#[tokio::test]
async fn private_property_renames_and_removes_byte_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let source = SHEET.replace(
        "(property \"MPN\" \"MPN-679-R1\"",
        "(property private \"MPN\" \"MPN-679-R1\"",
    );
    let path = sheet(&dir, &source);
    let renamed = edit(
        &path,
        json!({"reference": "R1", "rename_fields": {"MPN": "Part"}}),
    )
    .await;
    assert!(!renamed.is_error, "{renamed:?}");
    let expected = source.replace(
        "(property private \"MPN\" \"MPN-679-R1\"",
        "(property private \"Part\" \"MPN-679-R1\"",
    );
    assert_eq!(read(&path), expected);
    let removed = edit(&path, json!({"reference": "R1", "remove_fields": ["Part"]})).await;
    assert!(!removed.is_error, "{removed:?}");
    let at = expected.find("(property private \"Part\"").unwrap();
    let (start, end) =
        konnect_sexp::writer::find_block_with_leading_whitespace(&expected, at).unwrap();
    let mut gone = expected.clone();
    gone.replace_range(start..end, "");
    assert_eq!(read(&path), gone);
}

// Review: a CRLF file keeps its line endings and loses exactly the block.
#[tokio::test]
async fn crlf_file_removes_and_renames_byte_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let source = SHEET.replace('\n', "\r\n");
    let path = sheet(&dir, &source);
    let result = edit(
        &path,
        json!({"reference": "R1", "remove_fields": ["MPN"], "rename_fields": {"LCSC": "JLC"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let at = source.find("(property \"MPN\" \"MPN-679-R1\"").unwrap();
    let (start, end) =
        konnect_sexp::writer::find_block_with_leading_whitespace(&source, at).unwrap();
    let mut expected = source.clone();
    expected.replace_range(start..end, "");
    let expected = expected.replace(
        "(property \"LCSC\" \"C679001\"",
        "(property \"JLC\" \"C679001\"",
    );
    assert_eq!(read(&path), expected);
}

// Review: `${NAME}` only counts inside the symbol; `${REF:NAME}` anywhere.
#[tokio::test]
async fn bare_text_variables_count_only_inside_the_symbol() {
    let dir = tempfile::tempdir().unwrap();
    // The library copy (first) gets a bare `${MPN}`, U1's unit 2 (second) a
    // qualified `${R1:MPN}`; only the qualified one names R1's field.
    let source = SHEET
        .replacen(
            "(property \"Description\" \"Low-Power, Dual",
            "(property \"Description\" \"${MPN} Low-Power, Dual",
            1,
        )
        .replacen(
            "\t\t(property \"Description\" \"Low-Power, Dual",
            "\t\t(property \"Description\" \"${R1:MPN} Low-Power, Dual",
            1,
        );
    assert_eq!(source.matches("MPN} Low-Power").count(), 2);
    let path = sheet(&dir, &source);
    let result = edit(&path, json!({"reference": "R1", "remove_fields": ["MPN"]})).await;
    assert!(!result.is_error, "{result:?}");
    let refs = body(&result)["text_variable_references"].clone();
    let refs = refs.as_array().unwrap();
    assert_eq!(refs.len(), 1, "{refs:?}");
    assert!(refs[0].as_str().unwrap().contains("${R1:MPN}"));
}

// Review: a name removed in the same call does not block a rename onto it.
#[tokio::test]
async fn rename_onto_a_name_removed_in_the_same_call_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = edit(
        &path,
        json!({"reference": "R1", "remove_fields": ["mpn_old"], "rename_fields": {"LCSC": "Part"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    let source = SHEET.replace(
        "(property \"MPN\" \"MPN-679-R1\"",
        "(property \"mpn\" \"MPN-679-R1\"",
    );
    let path = sheet(&dir, &source);
    let result = edit(
        &path,
        json!({"reference": "R1", "remove_fields": ["mpn"], "rename_fields": {"LCSC": "MPN"}}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(body(&result)["fields"]["MPN"], "C679001");
}

// #231: a `fields` entry differing only in case from an existing field would
// leave two fields that exports and BOM presets cannot tell apart.
#[tokio::test]
async fn a_field_differing_only_in_case_is_plan_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    for (args, existing) in [
        (json!({"reference": "U1", "fields": {"mpn": "v"}}), "MPN"),
        (json!({"reference": "R1", "fields": {"Lcsc": "v"}}), "LCSC"),
        (
            json!({"reference": "R1", "fields": {"Note": "landed?", "mpn": "v"}}),
            "MPN",
        ),
        (
            json!({"reference": "R1", "value": "4k7", "fields": {"mpn": "v"}}),
            "MPN",
        ),
    ] {
        let error = assert_refused(&path, args.clone(), "plan_blocked", None).await;
        assert_eq!(error["operation"], "edit_schematic_component", "{error}");
        let reasons = error["reasons"].to_string();
        assert!(
            reasons.contains(&format!("'{existing}'")),
            "{args}: {error}"
        );
    }
    assert_eq!(read(&path), SHEET);
}

#[tokio::test]
async fn an_exact_field_name_still_updates_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = sheet(&dir, SHEET);
    let result = edit(&path, json!({"reference": "U1", "fields": {"MPN": "NEW"}})).await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(
        read(&path),
        SHEET.replace(
            "(property \"MPN\" \"MPN-679-U1\"",
            "(property \"MPN\" \"NEW\""
        )
    );
}

// #231: the other writers that create a field share the refusal.
#[tokio::test]
async fn annotation_and_group_writers_refuse_a_case_variant() {
    let dir = tempfile::tempdir().unwrap();
    let source = SHEET.replace(
        "(property \"MPN\" \"MPN-679-R1\"",
        "(property \"group\" \"MPN-679-R1\"",
    );
    let path = sheet(&dir, &source);
    for (tool, args) in [
        (
            "add_component_annotation",
            json!({"reference": "R1", "key": "Lcsc", "value": "v"}),
        ),
        (
            "group_components",
            json!({"group_name": "G", "references": ["R1"]}),
        ),
    ] {
        let result = call(tool, &path, args).await;
        assert!(result.is_error, "{tool}: {result:?}");
        assert!(
            body(&result).to_string().contains("would collide"),
            "{tool}: {result:?}"
        );
        assert_eq!(read(&path), source, "{tool} changed the file");
    }
}

#[tokio::test]
async fn group_components_refuses_only_the_colliding_component() {
    let dir = tempfile::tempdir().unwrap();
    let source = SHEET.replace(
        "(property \"MPN\" \"MPN-679-R1\"",
        "(property \"group\" \"MPN-679-R1\"",
    );
    let path = sheet(&dir, &source);
    let result = call(
        "group_components",
        &path,
        json!({"group_name": "G", "references": ["R1", "U1"]}),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert!(
        body(&result).to_string().contains("would collide"),
        "{result:?}"
    );
    let written = read(&path);
    assert!(written.contains("(property \"group\" \"MPN-679-R1\""));
    assert_eq!(written.matches("(property \"Group\" \"G\"").count(), 3);
    assert_eq!(written.matches("(property \"Group\" \"MPN").count(), 0);
}
