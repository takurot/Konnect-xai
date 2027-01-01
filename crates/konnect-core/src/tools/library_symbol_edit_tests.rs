//! `edit_library_symbol`: property edits of one symbol in a `.kicad_sym`
//! (issue #30, slice S2).

use super::library_drill_tests::{body, ctx, refused_field};
use super::library_symbol_tests::clauses;
use super::symbol_edit::{commit, plan_edit, published, SymbolEdit};
use super::*;

/// `Base` has a user field that `Derived` only inherits, and one it overrides.
/// `Other` is a symbol no edit here names.
const LIB: &str = r#"(kicad_symbol_lib
	(version 20251024)
	(generator "kicad_symbol_editor")
	(generator_version "10.0")
	(symbol "Base"
		(in_bom yes)
		(property "Reference" "U" (at 0 7.62 0) (effects (font (size 1.27 1.27))))
		(property "Value" "Base" (at 0 5.08 0) (effects (font (size 1.27 1.27))))
		(property "Footprint" "Package_SO:SOIC-8" (at 0 0 0) (hide yes))
		(property "Datasheet" "" (at 0 0 0) (hide yes))
		(property "Description" "Base part" (at 0 0 0) (hide yes))
		(property "MPN" "B-1" (at 1 -7.62 90) (effects (font (size 2 2) (bold yes))))
		(property "Vendor" "Acme" (at 0 0 0) (hide yes))
		(property "ki_keywords" "base" (at 0 0 0) (hide yes))
		(property "ki_locked" "" (at 0 0 0) (hide yes))
		(symbol "Base_1_1"
			(pin input line (at -5.08 0 0) (length 2.54) (name "(property \"MPN\" \"x\")") (number "1"))
		)
		(embedded_fonts no)
	)
	(symbol "Derived"
		(extends "Base")
		(property "Reference" "U" (at 0 7.62 0))
		(property "Value" "Derived" (at 0 5.08 0))
		(property "Footprint" "Package_SO:TSSOP-8" (at 0 0 0) (hide yes))
		(property "Datasheet" "" (at 0 0 0) (hide yes))
		(property "Description" "" (at 0 0 0) (hide yes))
		(property "MPN" "D-1" (at 0 0 0) (hide yes))
		(embedded_fonts no)
	)
	(symbol "Other"
		(property "Reference" "R" (at 0 0 0))
		(property "Value" "Other" (at 0 0 0))
		(property "MPN" "B-1" (at 0 0 0))
	)
)
"#;

pub(super) struct Library {
    _dir: tempfile::TempDir,
    pub(super) path: PathBuf,
}

impl Library {
    pub(super) fn new(source: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Parts.kicad_sym");
        std::fs::write(&path, source).unwrap();
        Self { _dir: dir, path }
    }

    pub(super) fn text(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }

    pub(super) async fn call(&self, symbol: &str, args: serde_json::Value) -> CallToolResult {
        let mut args = args;
        args["library_path"] = json!(self.path);
        args["symbol_name"] = json!(symbol);
        handle_edit_library_symbol(&args, &ctx()).await.unwrap()
    }

    pub(super) async fn edit(&self, symbol: &str, args: serde_json::Value) -> serde_json::Value {
        let result = self.call(symbol, args).await;
        assert!(!result.is_error, "{}", body(&result));
        body(&result)
    }

    /// The reasons of a `plan_blocked` refusal that left the file alone.
    pub(super) async fn blocked(&self, symbol: &str, args: serde_json::Value) -> Vec<String> {
        let before = self.text();
        let result = self.call(symbol, args).await;
        let body = body(&result);
        assert!(result.is_error, "{body}");
        assert_eq!(body["error"]["kind"], "plan_blocked", "{body}");
        assert_eq!(body["error"]["operation"], "edit_library_symbol");
        assert_eq!(self.text(), before);
        serde_json::from_value(body["error"]["reasons"].clone()).unwrap()
    }
}

/// The source of each top-level symbol by name.
fn symbols(source: &str) -> std::collections::BTreeMap<String, String> {
    find_direct_child_blocks(source, "kicad_symbol_lib")
        .into_iter()
        .filter_map(|(start, end)| {
            let node = parse_sexp(&source[start..end]).unwrap();
            let name = node.get(1)?.as_str()?.to_string();
            (node.head() == Some("symbol")).then(|| (name, source[start..end].to_string()))
        })
        .collect()
}

fn property_names(source: &str, symbol: &str) -> Vec<String> {
    let node = parse_sexp(&symbols(source)[symbol]).unwrap();
    let properties = node.find_all("property").into_iter();
    properties
        .map(|property| property.get(1).unwrap().as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn one_call_sets_removes_and_renames() {
    let library = Library::new(LIB);
    let response = library
        .edit(
            "Base",
            json!({
                "properties": {
                    "footprint": "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
                    "datasheet": "https://example.com/b.pdf",
                    "description": "Dual \"rail\" amp",
                    "keywords": "dual opamp",
                    "fp_filters": ["SOIC*3.9x4.9mm*", "DIP*"],
                    "fields": {"LCSC": "C7950"}
                },
                "remove_fields": ["Vendor"],
                "rename_fields": {"MPN": "Part Number"}
            }),
        )
        .await;
    assert_eq!(response["changed"], true, "{response}");
    let properties = json!({
        "Reference": "U", "Value": "Base",
        "Footprint": "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
        "Datasheet": "https://example.com/b.pdf",
        "Description": "Dual \"rail\" amp",
        "Part Number": "B-1", "LCSC": "C7950",
        "ki_keywords": "dual opamp", "ki_fp_filters": "SOIC*3.9x4.9mm* DIP*",
        "ki_locked": ""
    });
    assert_eq!(response["properties"], properties);
    assert_eq!(response["removed_fields"], json!(["Vendor"]));
    assert_eq!(
        response["renamed_fields"],
        json!([{"from": "MPN", "to": "Part Number"}])
    );
    assert_eq!(
        response["set_fields"],
        json!([
            "Footprint",
            "Datasheet",
            "Description",
            "ki_keywords",
            "ki_fp_filters",
            "LCSC"
        ])
    );
    // KiCad's own order, with the record Konnect does not model in its place.
    assert_eq!(
        property_names(&library.text(), "Base"),
        [
            "Reference",
            "Value",
            "Footprint",
            "Datasheet",
            "Description",
            "Part Number",
            "LCSC",
            "ki_keywords",
            "ki_fp_filters",
            "ki_locked"
        ]
    );
}

/// An edit replaces one text, and keeps where and how it is drawn.
#[tokio::test]
async fn setting_a_field_changes_only_its_text() {
    for newline in ["\n", "\r\n"] {
        let source = LIB.replace('\n', newline);
        let library = Library::new(&source);
        let value = r#"C:\new "(at 1 2)" ${MPN}"#;
        library
            .edit("Base", json!({"properties": {"fields": {"MPN": value}}}))
            .await;
        let expected = source.replacen(
            r#"(property "MPN" "B-1" (at 1"#,
            r#"(property "MPN" "C:\\new \"(at 1 2)\" ${MPN}" (at 1"#,
            1,
        );
        assert_ne!(expected, source);
        assert_eq!(library.text(), expected);
    }
}

#[tokio::test]
async fn a_new_field_takes_the_indentation_and_line_endings_around_it() {
    let source = LIB.replace('\n', "\r\n");
    let library = Library::new(&source);
    library
        .edit("Base", json!({"properties": {"fields": {"LCSC": "C1"}}}))
        .await;
    let written = library.text();
    let added = written.find("(property \"LCSC\" \"C1\"").unwrap();
    assert!(written[..added].ends_with("(hide yes))\r\n\t\t"));
    assert!(written[added..].contains("\r\n\t\t(property \"ki_keywords\""));
    assert!(!written.replace("\r\n", "").contains('\n'));
    library
        .edit("Base", json!({"remove_fields": ["LCSC"]}))
        .await;
    assert_eq!(library.text(), source);
}

#[tokio::test]
async fn every_other_symbol_keeps_its_bytes() {
    for edited in ["Base", "Derived"] {
        let library = Library::new(LIB);
        library
            .edit(
                edited,
                json!({
                    "properties": {"footprint": "A:B", "keywords": "", "fields": {"New": "1"}},
                    "rename_fields": {"MPN": "Part"}
                }),
            )
            .await;
        let (before, after) = (symbols(LIB), symbols(&library.text()));
        for (name, source) in &before {
            assert_eq!(after[name] == *source, name != edited, "{edited}: {name}");
        }
    }
}

#[tokio::test]
async fn the_same_call_twice_writes_nothing_the_second_time() {
    let library = Library::new(LIB);
    let args = json!({
        "properties": {"description": "New", "fp_filters": ["A*"], "fields": {"LCSC": "C1"}},
        "remove_fields": ["Vendor"],
        "rename_fields": {"MPN": "Part"}
    });
    library.edit("Base", args.clone()).await;
    let written = library.text();
    // An atomic replacement would leave a file with a new date.
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let file = std::fs::File::options().write(true).open(&library.path);
    file.unwrap().set_modified(old).unwrap();
    let response = library.edit("Base", args).await;
    let modified = std::fs::metadata(&library.path).unwrap().modified();
    assert_eq!(modified.unwrap(), old);
    assert_eq!(library.text(), written);
    assert_eq!(response["changed"], false, "{response}");
    assert_eq!(response["set_fields"], json!([]));
    assert_eq!(
        response["unchanged_fields"],
        json!(["Description", "ki_fp_filters", "LCSC"])
    );
    assert_eq!(response["already_absent"], json!(["Vendor"]));
    assert_eq!(
        response["already_renamed"],
        json!([{"from": "MPN", "to": "Part", "value": "B-1"}])
    );
}

/// KiCad drops an empty `ki_*` record and restores a missing mandatory field,
/// so an absent one and an empty one are the same.
#[tokio::test]
async fn clearing_what_is_already_empty_changes_nothing() {
    let library = Library::new(LIB);
    let response = library
        .edit(
            "Other",
            json!({"properties": {"footprint": "", "datasheet": "~", "keywords": "", "fp_filters": []}}),
        )
        .await;
    assert_eq!(response["changed"], false, "{response}");
    assert_eq!(library.text(), LIB);
    library
        .edit("Base", json!({"properties": {"keywords": ""}}))
        .await;
    let names = property_names(&library.text(), "Base");
    assert!(!names.contains(&"ki_keywords".to_string()), "{names:?}");
}

#[tokio::test]
async fn one_refused_operation_refuses_the_whole_call_and_lists_every_reason() {
    let library = Library::new(LIB);
    let reasons = library
        .blocked(
            "Base",
            json!({
                "properties": {"description": "fine", "fields": {"vendor": "x"}},
                "remove_fields": ["Gone"],
                "rename_fields": {"Nope": "Other"}
            }),
        )
        .await;
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert!(reasons.iter().any(|reason| reason.contains("'Vendor'")));
    assert!(reasons.iter().any(|reason| reason.contains("'Nope'")));
    let reasons = library
        .blocked("Base", json!({"rename_fields": {"MPN": "vendor"}}))
        .await;
    assert!(reasons[0].contains("'Vendor'"), "{reasons:?}");
}

#[tokio::test]
async fn a_field_a_derived_symbol_only_inherits_cannot_be_removed_or_renamed() {
    let library = Library::new(LIB);
    for args in [
        json!({"remove_fields": ["Vendor"]}),
        json!({"rename_fields": {"Vendor": "Maker"}}),
        // `Derived` has an `MPN`, which does not make this rename done.
        json!({"rename_fields": {"Vendor": "MPN"}, "properties": {"description": "x"}}),
    ] {
        let reasons = library.blocked("Derived", args).await;
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(reasons[0].starts_with("not_own_field: "), "{reasons:?}");
        assert!(reasons[0].contains("'Base'"), "{reasons:?}");
    }
    // Setting it gives the derived symbol a copy of its own.
    let response = library
        .edit(
            "Derived",
            json!({"properties": {"fields": {"Vendor": "Own"}}}),
        )
        .await;
    assert_eq!(response["properties"]["Vendor"], "Own");
    assert_eq!(symbols(&library.text())["Base"], symbols(LIB)["Base"]);
}

/// Names differing only in case would both show on the derived symbol.
#[tokio::test]
async fn a_new_name_may_not_differ_only_in_case_along_the_extends_chain() {
    let library = Library::new(&LIB.replace("\"MPN\" \"D-1\"", "\"Lot\" \"D-1\""));
    for (symbol, args) in [
        (
            "Derived",
            json!({"properties": {"fields": {"vendor": "x"}}}),
        ),
        ("Derived", json!({"rename_fields": {"Lot": "vendor"}})),
        ("Base", json!({"properties": {"fields": {"LOT": "x"}}})),
        ("Base", json!({"rename_fields": {"MPN": "lot"}})),
    ] {
        let reasons = library.blocked(symbol, args.clone()).await;
        assert_eq!(reasons.len(), 1, "{args}: {reasons:?}");
    }
    // The copy on `Derived` would stay next to the renamed field.
    let library = Library::new(LIB);
    let reasons = library
        .blocked("Base", json!({"rename_fields": {"MPN": "mpn"}}))
        .await;
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    // Following a parent's change of case is the way out of such a pair.
    let library = Library::new(&LIB.replace("\"MPN\" \"D-1\"", "\"mpn\" \"D-1\""));
    let response = library
        .edit("Derived", json!({"rename_fields": {"mpn": "MPN"}}))
        .await;
    assert_eq!(response["properties"]["MPN"], "D-1");
}

#[tokio::test]
async fn editing_a_parent_names_the_derived_symbols_that_keep_their_own_copy() {
    let library = Library::new(LIB);
    let response = library
        .edit(
            "Base",
            json!({"properties": {
                "footprint": "A:B", "description": "New", "fields": {"MPN": "B-2", "Vendor": "V"}
            }}),
        )
        .await;
    // `Description` is empty on `Derived`, so KiCad shows the parent's there.
    assert_eq!(
        response["derived_symbols"],
        json!([{"name": "Derived", "own_copies": ["Footprint", "MPN"]}]),
        "{response}"
    );
    let response = library
        .edit("Base", json!({"rename_fields": {"MPN": "Part"}}))
        .await;
    assert_eq!(
        response["derived_symbols"],
        json!([{"name": "Derived", "own_copies": ["MPN"]}])
    );
}

/// KiCad shows the parent's value where a derived symbol has none of its own.
#[tokio::test]
async fn clearing_a_derived_copy_reports_the_value_it_falls_back_to() {
    let library = Library::new(LIB);
    let response = library
        .edit(
            "Derived",
            json!({
                "properties": {"footprint": "", "fields": {"Vendor": ""}},
                "remove_fields": ["MPN"]
            }),
        )
        .await;
    assert_eq!(response["extends"], "Base");
    // An empty user field is still the symbol's own.
    assert_eq!(
        response["inherited_fields"],
        json!([
            {"name": "Footprint", "value": "Package_SO:SOIC-8", "from": "Base"},
            {"name": "MPN", "value": "B-1", "from": "Base"}
        ]),
        "{response}"
    );
}

/// KiCad reads a `~` datasheet in a file older than its version 10 as empty,
/// and a parent's `ki_description` as its description.
#[tokio::test]
async fn older_spellings_of_an_empty_or_inherited_property_are_understood() {
    let tilde = LIB.replace(
        "\"Derived\" (at 0 5.08 0))\n\t\t(property \"Footprint\" \"Package_SO:TSSOP-8\" (at 0 0 0) (hide yes))\n\t\t(property \"Datasheet\" \"\"",
        "\"Derived\" (at 0 5.08 0))\n\t\t(property \"Footprint\" \"Package_SO:TSSOP-8\" (at 0 0 0) (hide yes))\n\t\t(property \"Datasheet\" \"~\"",
    );
    assert_ne!(tilde, LIB);
    let args = json!({"properties": {"datasheet": "https://example.com"}});
    let own = json!([{"name": "Derived", "own_copies": ["Datasheet"]}]);
    for (version, derived) in [("20251024", own), ("20241209", json!([]))] {
        let library = Library::new(&tilde.replace("20251024", version));
        let response = library.edit("Base", args.clone()).await;
        assert_eq!(response["derived_symbols"], derived, "{version}");
    }
    let source = LIB
        .replace(
            "(property \"Description\" \"Base",
            "(property \"ki_description\" \"Base",
        )
        .replace("\"Description\" \"\"", "\"Description\" \"Own\"");
    let response = Library::new(&source)
        .edit("Derived", json!({"properties": {"description": ""}}))
        .await;
    assert_eq!(
        response["inherited_fields"],
        json!([{"name": "Description", "value": "Base part", "from": "Base"}])
    );
}

/// `${NAME}` stops resolving when the field goes, so the edited symbol is
/// what counts.
#[tokio::test]
async fn text_that_still_names_a_removed_or_renamed_field_is_reported() {
    let source = LIB.replace("\"Acme\"", "\"${MPN}\"");
    for (fields, left) in [
        (
            json!({"LCSC": "see ${MPN}"}),
            json!(["${MPN}", "see ${MPN}"]),
        ),
        (json!({"Vendor": "${Part}"}), json!([])),
    ] {
        let response = Library::new(&source)
            .edit(
                "Base",
                json!({"properties": {"fields": fields}, "rename_fields": {"MPN": "Part"}}),
            )
            .await;
        assert_eq!(response["text_variable_references"], left);
    }
}

#[tokio::test]
async fn a_cyclic_or_dangling_extends_chain_ends() {
    let cyclic = r#"(kicad_symbol_lib (version 20251024)
  (symbol "A" (extends "B") (property "X" "a"))
  (symbol "B" (extends "A") (property "X" "b"))
  (symbol "C" (extends "Gone") (property "X" "c")))"#;
    let library = Library::new(cyclic);
    for symbol in ["A", "B", "C"] {
        let response = library
            .edit(symbol, json!({"properties": {"fields": {"X": "new"}}}))
            .await;
        assert_eq!(response["properties"]["X"], "new", "{response}");
    }
}

/// KiCad 7 and older keep the description in `ki_description`.
#[tokio::test]
async fn a_description_kept_under_its_old_name_is_edited_there() {
    let source = LIB.replace(
        "(property \"Description\" \"Base",
        "(property \"ki_description\" \"Base",
    );
    let library = Library::new(&source);
    let response = library
        .edit("Base", json!({"properties": {"description": "New"}}))
        .await;
    assert_eq!(response["properties"]["ki_description"], "New");
    assert_eq!(response["set_fields"], json!(["ki_description"]));
    assert!(response["properties"].get("Description").is_none());
    // With both, KiCad takes the later one.
    let both = LIB.replace("\"Vendor\" \"Acme\"", "\"ki_description\" \"old\"");
    let reasons = Library::new(&both)
        .blocked("Base", json!({"properties": {"description": "New"}}))
        .await;
    assert!(reasons[0].contains("'ki_description'"), "{reasons:?}");
}

#[tokio::test]
async fn a_name_the_symbol_holds_twice_is_refused() {
    let doubled = LIB.replace("\"Vendor\" \"Acme\"", "\"MPN\" \"second\"");
    let library = Library::new(&doubled);
    for args in [
        json!({"properties": {"fields": {"MPN": "x"}}}),
        json!({"remove_fields": ["MPN"]}),
        json!({"rename_fields": {"MPN": "Part"}}),
    ] {
        let reasons = library.blocked("Base", args).await;
        assert!(reasons[0].contains("more than one 'MPN'"), "{reasons:?}");
    }
    // Another field of the same symbol is still editable.
    library
        .edit("Base", json!({"properties": {"description": "x"}}))
        .await;
}

#[tokio::test]
async fn malformed_arguments_are_refused_without_writing() {
    let library = Library::new(LIB);
    for (args, field) in [
        (json!({}), "properties"),
        (json!({"properties": {}}), "properties"),
        (json!({"properties": {"fields": {}}}), "properties"),
        (json!({"properties": []}), "properties"),
        (
            json!({"properties": {"description": "x", "value": "x"}}),
            "properties",
        ),
        (
            json!({"properties": {"description": "x", "Footprint": "A:B"}}),
            "properties",
        ),
        (json!({"properties": {"footprint": "SOIC"}}), "footprint"),
        (json!({"properties": {"footprint": null}}), "footprint"),
        (
            json!({"properties": {"description": "a\nb"}}),
            "description",
        ),
        (json!({"properties": {"keywords": 1}}), "keywords"),
        (
            json!({"properties": {"fp_filters": ["a b"]}}),
            "fp_filters[0]",
        ),
        (
            json!({"properties": {"fields": {"ki_locked": "x"}}}),
            "fields",
        ),
        (json!({"properties": {"fields": {"DNP": "x"}}}), "fields"),
        (json!({"properties": {"fields": {"MPN": null}}}), "fields"),
        (json!({"remove_fields": ["Footprint"]}), "remove_fields"),
        (json!({"remove_fields": "MPN"}), "remove_fields"),
        (json!({"rename_fields": {"MPN": "Value"}}), "rename_fields"),
        (
            json!({"properties": {"fields": {"MPN": "x"}}, "remove_fields": ["MPN"]}),
            "remove_fields",
        ),
    ] {
        let result = library.call("Base", args.clone()).await;
        assert_eq!(refused_field(&result), field, "{args}");
    }
    let edit = json!({"properties": {"description": "x"}});
    for name in ["Missing", "Base_1_1", "base"] {
        let result = library.call(name, edit.clone()).await;
        assert_eq!(refused_field(&result), "symbol_name");
    }
    assert_eq!(library.text(), LIB);
}

#[tokio::test]
async fn a_document_that_is_not_one_symbol_library_is_refused() {
    let edit = json!({"properties": {"description": "x"}});
    for (source, field) in [
        ("(kicad_sch (symbol \"Base\"))".to_string(), "library_path"),
        (format!("{LIB}(extra)"), "library_path"),
        (
            LIB.replace("(symbol \"Other\"", "(symbol \"Base\""),
            "symbol_name",
        ),
    ] {
        let library = Library::new(&source);
        let result = library.call("Base", edit.clone()).await;
        assert_eq!(refused_field(&result), field);
        assert_eq!(library.text(), source);
    }
    let mut args = edit;
    args["library_path"] = json!("/x/Parts.kicad_sch");
    args["symbol_name"] = json!("Base");
    let result = handle_edit_library_symbol(&args, &ctx()).await.unwrap();
    assert_eq!(refused_field(&result), "library_path");
}

fn planned(args: serde_json::Value) -> super::symbol_edit::SymbolEditPlan {
    let edit = SymbolEdit::from_args(&args).unwrap();
    plan_edit(LIB, "Base", &edit).unwrap().unwrap()
}

#[test]
fn an_edit_made_by_another_program_meanwhile_survives() {
    let library = Library::new(LIB);
    let plan = planned(json!({"properties": {"description": "New"}}));
    let external = LIB.replace("Acme", "Somebody else");
    std::fs::write(&library.path, &external).unwrap();
    let error = commit(&library.path, LIB, &plan).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error}"
    );
    assert_eq!(library.text(), external);
}

/// What the file holds after the write decides, operation by operation.
#[test]
fn a_file_that_reads_back_differently_is_an_uncertain_outcome() {
    let plan = planned(json!({
        "properties": {"description": "New", "fields": {"LCSC": "C1"}},
        "remove_fields": ["Vendor"],
        "rename_fields": {"MPN": "Part"}
    }));
    let path = Path::new("/x/Parts.kicad_sym");
    let good = plan.candidate().to_string();
    published(path, &plan, Ok(good.clone())).unwrap();
    for (case, observed, named) in [
        (
            "lost text",
            good.replace("\"New\"", "\"\""),
            vec!["Description"],
        ),
        (
            "original",
            LIB.to_string(),
            vec!["Description", "LCSC", "Vendor", "MPN", "Part"],
        ),
        (
            "untouched property",
            good.replace("\"ki_locked\" \"\"", "\"ki_locked\" \"x\""),
            vec!["ki_locked"],
        ),
        ("not a library", "(kicad_sch)".to_string(), vec![]),
        (
            "no symbol",
            good.replace("(symbol \"Base\"", "(symbol \"Gone\""),
            vec!["Base"],
        ),
        (
            "two symbols",
            good.replace("(symbol \"Other\"", "(symbol \"Base\""),
            vec!["Base"],
        ),
    ] {
        let refused = published(path, &plan, Ok(observed)).expect_err(case);
        let error = &body(&refused)["error"];
        assert_eq!(error["kind"], "mutation_outcome_uncertain", "{case}");
        let reason = error["reason"].as_str().unwrap();
        for name in named {
            assert!(reason.contains(&format!("'{name}'")), "{case}: {reason}");
        }
    }
    let gone = std::io::Error::from(std::io::ErrorKind::NotFound).into();
    published(path, &plan, Err(gone)).unwrap_err();
}

#[tokio::test]
async fn create_symbol_and_the_editor_share_one_property_vocabulary() {
    let tools = tools();
    let schema = |name: &str| {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        tool.input_schema["properties"].clone()
    };
    let (create, edit) = (schema("create_symbol"), schema("edit_library_symbol"));
    let properties = edit["properties"]["properties"].as_object().unwrap();
    assert_eq!(properties.len(), 6);
    assert_eq!(edit["properties"]["additionalProperties"], false);
    for (name, schema) in properties {
        assert_eq!(create[name]["type"], schema["type"], "{name}");
    }
}

const SOURCE: &str = include_str!("../../tests/fixtures/symbol_edit_source.kicad_sym");
const EDITS: &str = include_str!("../../tests/fixtures/symbol_edit.args.json");

/// The library `kicad-cli sym upgrade` wrote from the edited one
/// (`symbol_edit_kicad10.README.md`).
const KICAD: &str = include_str!("../../tests/fixtures/symbol_edit_kicad10.kicad_sym");

#[tokio::test]
async fn kicad_keeps_every_edited_property() {
    let library = Library::new(SOURCE);
    for mut args in serde_json::from_str::<Vec<serde_json::Value>>(EDITS).unwrap() {
        let symbol = args["symbol_name"].take();
        library.edit(symbol.as_str().unwrap(), args).await;
    }
    let written = library.text();
    let kicad = clauses(KICAD);
    assert_eq!(kicad.len(), 20);
    assert_eq!(clauses(&written), kicad);
    // KiCad also keeps the order the properties were written in.
    for symbol in ["Base", "Derived"] {
        assert_eq!(
            property_names(&written, symbol),
            property_names(KICAD, symbol)
        );
    }
    // Negative controls: one lost or misplaced clause is a difference.
    for (from, to) in [
        ("(hide yes)", ""),
        ("DIP*W7.62mm* ", ""),
        ("2.54 -10.16 90", "0 0 0"),
        ("\"Manufacturer\"", "\"Maker\""),
    ] {
        let without = written.replacen(from, to, 1);
        assert_ne!(without, written, "{from}");
        assert_ne!(clauses(&without), kicad, "{from}");
    }
}
