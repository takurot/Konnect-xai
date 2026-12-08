//! #37: title block on schematic sheets and the board. Acceptance ids (T1…)
//! refer to `docs/plans/issue-37-title-block.md`.

use super::title_block::{set_title_block, Document, TitleBlockRequest, FIELDS};
use super::*;
use crate::mcp::protocol::ToolContent;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const WITH_BLOCK: &str = "title_block_kicad10.kicad_sch";
const NO_BLOCK: &str = "title_block_none_kicad10.kicad_sch";
const BOARD_NO_BLOCK: &str = "title_block_none_kicad10.kicad_pcb";
const BOARD_WITH_BLOCK: &str = "saved_reads_kicad10.kicad_pcb";

const FIXTURE_BLOCK: &str = "\t(title_block\n\
     \t\t(title \"Sensor board\")\n\
     \t\t(date \"2026-01-15\")\n\
     \t\t(rev \"A\")\n\
     \t\t(company \"Example Co\")\n\
     \t\t(comment 1 \"First comment\")\n\
     \t\t(comment 4 \"Fourth\")\n\
     \t)\n";

fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// A private copy of `content` named `name`.
fn file(name: &str, content: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

fn copy(fixture: &str) -> (tempfile::TempDir, PathBuf) {
    file(fixture, &fixture_text(fixture))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn definition(tool: &str) -> ToolDef {
    sch_hierarchy::tools()
        .into_iter()
        .chain(pcb_board::tools())
        .find(|definition| definition.name == tool)
        .unwrap_or_else(|| panic!("{tool} is registered"))
}

/// A context with no KiCad: the board guard sees an unreachable endpoint and
/// never touches a running editor.
fn offline() -> Arc<ToolContext> {
    Arc::new(pcb_board::board_mock::ctx_talking_to(String::new()))
}

async fn call_with(
    tool: &str,
    key: &str,
    path: &Path,
    mut args: Value,
    ctx: Arc<ToolContext>,
) -> CallToolResult {
    args[key] = json!(path.display().to_string());
    (definition(tool).handler)(&args, ctx).await.unwrap()
}

async fn set_sch(path: &Path, args: Value) -> CallToolResult {
    call_with(
        "set_schematic_title_block",
        "schematic",
        path,
        args,
        offline(),
    )
    .await
}

async fn set_board(path: &Path, args: Value) -> CallToolResult {
    call_with("set_board_title_block", "board", path, args, offline()).await
}

async fn get_sch(path: &Path) -> CallToolResult {
    call_with(
        "get_schematic_title_block",
        "schematic",
        path,
        json!({}),
        offline(),
    )
    .await
}

fn body(result: &CallToolResult) -> Value {
    match result.content.first() {
        Some(ToolContent::Text { text }) => {
            serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
        }
        other => panic!("expected text, got {other:?}"),
    }
}

fn ok(result: CallToolResult) -> Value {
    assert!(!result.is_error, "{result:?}");
    body(&result)
}

fn error_of(result: &CallToolResult) -> Value {
    assert!(result.is_error, "accepted: {result:?}");
    body(result)["error"].clone()
}

/// `content` with its single `(title_block …)` line range cut out, so two
/// files can be compared everywhere but the block.
fn without_block(content: &str) -> String {
    match content.find("\t(title_block") {
        None => content.to_owned(),
        Some(start) => {
            let end = start + content[start..].find("\n\t)\n").unwrap() + 4;
            format!("{}{}", &content[..start], &content[end..])
        }
    }
}

// ─── T1: only the block changes ─────────────────────────────────────────────

#[tokio::test]
async fn setting_fields_rewrites_only_the_block_in_kicad_format() {
    let (_dir, path) = copy(WITH_BLOCK);
    let before = read(&path);
    let response = ok(set_sch(
        &path,
        json!({ "title": "Motor driver", "revision": "B", "date": "2026-12-08" }),
    )
    .await);

    let expected_block = "\t(title_block\n\
         \t\t(title \"Motor driver\")\n\
         \t\t(date \"2026-12-08\")\n\
         \t\t(rev \"B\")\n\
         \t\t(company \"Example Co\")\n\
         \t\t(comment 1 \"First comment\")\n\
         \t\t(comment 4 \"Fourth\")\n\
         \t)\n";
    assert_eq!(read(&path), before.replace(FIXTURE_BLOCK, expected_block));
    assert_eq!(response["changed"], true);
    assert_eq!(
        response["changed_fields"],
        json!(["title", "date", "revision"])
    );
    assert_eq!(response["title_block"]["title"], "Motor driver");
    assert_eq!(response["title_block"]["company"], "Example Co");
    assert_eq!(response["title_block"]["comment4"], "Fourth");
    assert_eq!(response["title_block"]["comment2"], "");
    assert_eq!(response["title_block_present"], true);
}

// ─── T2: the same call twice ────────────────────────────────────────────────

#[tokio::test]
async fn the_same_call_twice_is_a_no_op() {
    let (_dir, path) = copy(WITH_BLOCK);
    let args = json!({ "title": "Motor driver", "comment2": "x" });
    ok(set_sch(&path, args.clone()).await);
    let written = read(&path);
    let again = ok(set_sch(&path, args).await);
    assert_eq!(again["changed"], false);
    assert_eq!(again["changed_fields"], json!([]));
    assert_eq!(read(&path), written);

    // Values the fixture already holds are a no-op from the start.
    let (_dir, path) = copy(WITH_BLOCK);
    let before = read(&path);
    let same = ok(set_sch(&path, json!({ "title": "Sensor board", "comment9": "" })).await);
    assert_eq!(same["changed"], false);
    assert_eq!(read(&path), before);
}

// ─── T3: partial updates ────────────────────────────────────────────────────

#[tokio::test]
async fn empty_string_clears_null_and_absent_leave() {
    let (_dir, path) = copy(WITH_BLOCK);
    let response = ok(set_sch(
        &path,
        json!({ "comment4": "", "title": null, "company": "New" }),
    )
    .await);
    let text = read(&path);
    assert!(!text.contains("(comment 4"), "{text}");
    assert!(text.contains("(title \"Sensor board\")"), "{text}");
    assert!(text.contains("(company \"New\")"), "{text}");
    assert_eq!(response["changed_fields"], json!(["company", "comment4"]));
    assert_eq!(response["title_block"]["comment4"], "");
}

#[tokio::test]
async fn clearing_every_field_removes_the_block() {
    let (_dir, path) = copy(WITH_BLOCK);
    let before = read(&path);
    let response = ok(set_sch(
        &path,
        json!({
            "title": "", "date": "", "revision": "", "company": "",
            "comment1": "", "comment4": ""
        }),
    )
    .await);
    assert_eq!(read(&path), before.replace(FIXTURE_BLOCK, ""));
    assert_eq!(response["title_block_present"], false);
}

// ─── T4: a missing block is created after (paper …) ─────────────────────────

#[tokio::test]
async fn a_missing_block_is_inserted_after_paper_on_a_sheet() {
    let (_dir, path) = copy(NO_BLOCK);
    let before = read(&path);
    ok(set_sch(&path, json!({ "title": "New", "comment2": "c2" })).await);
    let block = "\t(title_block\n\t\t(title \"New\")\n\t\t(comment 2 \"c2\")\n\t)\n";
    assert_eq!(
        read(&path),
        before.replace("\t(paper \"A4\")\n", &format!("\t(paper \"A4\")\n{block}"))
    );
}

#[tokio::test]
async fn a_missing_block_is_inserted_after_paper_on_a_board() {
    let (_dir, path) = copy(BOARD_NO_BLOCK);
    let before = read(&path);
    let response = ok(set_board(&path, json!({ "title": "Board", "revision": "3" })).await);
    let block = "\t(title_block\n\t\t(title \"Board\")\n\t\t(rev \"3\")\n\t)\n";
    assert_eq!(
        read(&path),
        before.replace("\t(paper \"A4\")\n", &format!("\t(paper \"A4\")\n{block}"))
    );
    assert_eq!(response["source"], "file");
    assert!(response["warning"].is_string(), "{response}");
}

#[tokio::test]
async fn a_board_block_is_rewritten_in_place() {
    let (_dir, path) = copy(BOARD_WITH_BLOCK);
    let before = read(&path);
    let response =
        ok(set_board(&path, json!({ "company": "Other Co", "comment1": "hello" })).await);
    assert_eq!(
        read(&path),
        before.replace(
            "\t\t(company \"Test Co\")\n",
            "\t\t(company \"Other Co\")\n\t\t(comment 1 \"hello\")\n"
        )
    );
    assert_eq!(response["title_block"]["title"], "Board source divergence");
}

#[tokio::test]
async fn a_one_line_block_takes_the_files_indentation() {
    let source = "(kicad_sch\n  (version 20260306)\n  (uuid \"r\")\n  (paper \"A4\")\n  (title_block (title \"Old\"))\n  (lib_symbols)\n)\n";
    let (_dir, path) = file("s.kicad_sch", source);
    ok(set_sch(&path, json!({ "revision": "2" })).await);
    assert_eq!(
        read(&path),
        "(kicad_sch\n  (version 20260306)\n  (uuid \"r\")\n  (paper \"A4\")\n  (title_block\n    (title \"Old\")\n    (rev \"2\")\n  )\n  (lib_symbols)\n)\n"
    );
}

// ─── T5: escaping ───────────────────────────────────────────────────────────

#[tokio::test]
async fn quotes_backslashes_newlines_and_japanese_round_trip() {
    let (_dir, path) = copy(NO_BLOCK);
    let values = json!({
        "title": "a\"b\\c",
        "company": "株式会社テスト",
        "comment1": "line1\nline2",
        "comment9": "${PROJECTNAME} 回路",
    });
    ok(set_sch(&path, values.clone()).await);
    let text = read(&path);
    assert!(text.contains("(title \"a\\\"b\\\\c\")"), "{text}");
    assert!(text.contains("(comment 1 \"line1\\nline2\")"), "{text}");
    let block = ok(get_sch(&path).await)["title_block"].clone();
    for (field, value) in values.as_object().unwrap() {
        assert_eq!(&block[field], value, "{field}");
    }
}

// ─── T6: invalid input ──────────────────────────────────────────────────────

#[tokio::test]
async fn invalid_values_are_refused_at_the_handler_naming_the_field() {
    for (args, field) in [
        (json!({}), "title"),
        (json!({ "title": null }), "title"),
        (json!({ "title": 5 }), "title"),
        (json!({ "comment3": ["x"] }), "comment3"),
        (json!({ "company": "a\tb" }), "company"),
        (json!({ "date": "2026\r01" }), "date"),
        (json!({ "revision": "\u{7}" }), "revision"),
        (json!({ "comment9": "\u{85}" }), "comment9"),
        (json!({ "title": "x", "rev": "B" }), "rev"),
        (json!({ "comment10": "x" }), "comment10"),
    ] {
        let (_dir, path) = copy(WITH_BLOCK);
        let before = read(&path);
        let error = error_of(&set_sch(&path, args.clone()).await);
        assert_eq!(error["kind"], "invalid_argument", "{args}: {error}");
        assert_eq!(error["field"], field, "{args}: {error}");
        assert_eq!(read(&path), before, "{args}");
    }
}

#[tokio::test]
async fn the_wrong_document_is_refused() {
    // A board passed as a schematic, a schematic as a board, and a mislabeled
    // root behind the right extension.
    let (_dir, board) = copy(BOARD_NO_BLOCK);
    let error = error_of(&set_sch(&board, json!({ "title": "x" })).await);
    assert_eq!(
        (error["kind"].as_str(), error["field"].as_str()),
        (Some("invalid_argument"), Some("schematic"))
    );
    let error = error_of(&get_sch(&board).await);
    assert_eq!(error["field"], "schematic");

    let (_dir, sheet) = copy(WITH_BLOCK);
    let error = error_of(&set_board(&sheet, json!({ "title": "x" })).await);
    assert_eq!(
        (error["kind"].as_str(), error["field"].as_str()),
        (Some("invalid_argument"), Some("board"))
    );

    let (_dir, fake) = file(
        "fake.kicad_sch",
        "(kicad_pcb\n\t(version 20260206)\n\t(paper \"A4\")\n)\n",
    );
    let before = read(&fake);
    let error = error_of(&set_sch(&fake, json!({ "title": "x" })).await);
    assert_eq!(error["field"], "schematic");
    assert_eq!(read(&fake), before);
}

#[test]
fn the_schema_advertises_exactly_the_parsed_fields() {
    for tool in ["set_schematic_title_block", "set_board_title_block"] {
        let schema = definition(tool).input_schema;
        for field in FIELDS {
            assert_eq!(
                schema["properties"][field]["type"],
                json!(["string", "null"]),
                "{tool}.{field}"
            );
        }
        let advertised = schema["properties"].as_object().unwrap().len();
        assert_eq!(advertised, FIELDS.len() + 1, "{tool}");
    }
}

#[test]
fn the_served_schema_refuses_wrong_types_and_unknown_keys() {
    let tool = definition("set_schematic_title_block");
    let valid = |args: Value| tool.input_validator.is_valid(&args);
    assert!(valid(
        json!({ "schematic": "a.kicad_sch", "title": "x", "date": null })
    ));
    assert!(!valid(json!({ "schematic": "a.kicad_sch", "title": 5 })));
    assert!(!valid(json!({ "schematic": "a.kicad_sch", "rev": "B" })));
    let reader = definition("get_schematic_title_block");
    assert!(!reader
        .input_validator
        .is_valid(&json!({ "schematic": "a.kicad_sch", "title": "x" })));
}

// ─── Date advisory ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_free_text_date_is_written_with_an_advisory() {
    let (_dir, path) = copy(WITH_BLOCK);
    let response = ok(set_sch(&path, json!({ "date": "8 Dec 2026" })).await);
    assert!(read(&path).contains("(date \"8 Dec 2026\")"));
    assert_eq!(
        response["warnings"].as_array().unwrap().len(),
        1,
        "{response}"
    );

    let response = ok(set_sch(&path, json!({ "date": "2026-12-08" })).await);
    assert_eq!(response["warnings"], json!([]));
    assert_eq!(response["source"], "file");

    let response = ok(set_sch(&path, json!({ "date": "${CURRENT_DATE}" })).await);
    assert_eq!(response["warnings"], json!([]));
}

// ─── T4b: other layouts ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_block_in_another_order_is_rewritten_in_kicad_order_only_on_change() {
    let source = "(kicad_sch\n\t(version 20260306)\n\t(uuid \"r\")\n\t(paper \"A4\")\n\
                  \t(title_block (comment 3 \"c3\") (title \"\") (comment 1 \"c1\") (rev \"A\"))\n\
                  \t(lib_symbols)\n)\n";
    let (_dir, path) = file("s.kicad_sch", source);
    let same = ok(set_sch(&path, json!({ "revision": "A" })).await);
    assert_eq!(same["changed"], false);
    assert_eq!(read(&path), source);

    ok(set_sch(&path, json!({ "company": "Co" })).await);
    assert_eq!(
        read(&path),
        "(kicad_sch\n\t(version 20260306)\n\t(uuid \"r\")\n\t(paper \"A4\")\n\
         \t(title_block\n\t\t(rev \"A\")\n\t\t(company \"Co\")\n\t\t(comment 1 \"c1\")\n\t\t(comment 3 \"c3\")\n\t)\n\
         \t(lib_symbols)\n)\n"
    );

    let empty =
        "(kicad_sch\n\t(version 20260306)\n\t(uuid \"r\")\n\t(paper \"A4\")\n\t(title_block)\n)\n";
    let (_dir, path) = file("e.kicad_sch", empty);
    let same = ok(set_sch(&path, json!({ "title": "" })).await);
    assert_eq!(same["changed"], false);
    assert_eq!(read(&path), empty);
}

// ─── Plan check ─────────────────────────────────────────────────────────────

#[test]
fn the_plan_check_refuses_a_candidate_that_differs_outside_the_block() {
    use super::title_block::{check_plan, TitleBlock};
    let before = fixture_text(WITH_BLOCK);
    let request = TitleBlockRequest::parse(&json!({ "title": "X" })).unwrap();
    let planned = TitleBlock::parse_document(&before)
        .unwrap()
        .merged(&request);
    let good = before.replace("(title \"Sensor board\")", "(title \"X\")");
    check_plan(&before, &good, &planned).expect("the right candidate passes");

    let outside = good.replace("(paper \"A4\")", "(paper \"A3\")");
    assert!(check_plan(&before, &outside, &planned).is_err());
    let wrong_field = before.replace("(title \"Sensor board\")", "(title \"Y\")");
    assert!(check_plan(&before, &wrong_field, &planned).is_err());
    let dropped = before.replace(FIXTURE_BLOCK, "");
    assert!(check_plan(&before, &dropped, &planned).is_err());
}

// ─── T7: content the tool does not model ────────────────────────────────────

#[tokio::test]
async fn a_block_the_tool_cannot_model_is_refused_by_both_tools() {
    for block in [
        "(title_block (title \"a\") (foo \"x\"))",
        "(title_block (title \"a\") (title \"b\"))",
        "(title_block (comment 0 \"x\"))",
        "(title_block (comment 10 \"x\"))",
        "(title_block (comment 1 \"x\") (comment 1 \"y\"))",
        "(title_block (title (nested)))",
        "(title_block (title \"a\")) (title_block (rev \"b\"))",
    ] {
        let source = format!(
            "(kicad_sch\n\t(version 20260306)\n\t(uuid \"r\")\n\t(paper \"A4\")\n\t{block}\n\t(lib_symbols)\n)\n"
        );
        let (_dir, path) = file("s.kicad_sch", &source);
        let error = error_of(&set_sch(&path, json!({ "title": "x" })).await);
        assert_eq!(error["kind"], "plan_blocked", "{block}: {error}");
        assert_eq!(read(&path), source, "{block}");
        let error = error_of(&get_sch(&path).await);
        assert_eq!(error["kind"], "plan_blocked", "{block}: {error}");
    }
}

#[tokio::test]
async fn a_file_without_a_header_to_anchor_on_is_refused() {
    let source = "(kicad_sch\n\t(lib_symbols)\n)\n";
    let (_dir, path) = file("s.kicad_sch", source);
    let error = error_of(&set_sch(&path, json!({ "title": "x" })).await);
    assert_eq!(error["kind"], "plan_blocked", "{error}");
    assert_eq!(read(&path), source);
}

// ─── Reader ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_reader_reports_all_fields_and_presence() {
    let (_dir, path) = copy(WITH_BLOCK);
    let response = ok(get_sch(&path).await);
    assert_eq!(response["title_block_present"], true);
    let block = response["title_block"].as_object().unwrap();
    assert_eq!(block.len(), FIELDS.len());
    assert_eq!(block["revision"], "A");
    assert_eq!(block["comment1"], "First comment");
    assert_eq!(block["comment3"], "");

    let (_dir, path) = copy(NO_BLOCK);
    let response = ok(get_sch(&path).await);
    assert_eq!(response["title_block_present"], false);
    assert_eq!(response["title_block"]["title"], "");
}

// ─── T8: the write is revision-checked ──────────────────────────────────────

#[test]
fn a_concurrent_edit_between_read_and_write_is_a_conflict() {
    let (_dir, path) = copy(WITH_BLOCK);
    let stale = read(&path);
    let external = stale.replace("(paper \"A4\")", "(paper \"A3\")");
    std::fs::write(&path, &external).unwrap();
    let request = TitleBlockRequest::parse(&json!({ "title": "x" })).expect("valid request");
    let error = set_title_block(&path, &stale, Document::Schematic, &request)
        .expect_err("stale bytes must not win");
    assert!(
        matches!(
            error.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::Conflict { .. })
        ),
        "{error:?}"
    );
    assert_eq!(read(&path), external, "the external edit survives");
}

// ─── T9: a failed read after the write is uncertain ─────────────────────────

#[tokio::test]
async fn failed_readback_after_the_write_is_uncertain() {
    let (_dir, path) = copy(WITH_BLOCK);
    crate::tools::fail_next_committed_read(crate::tools::CommittedRead::Reload, "disk gone");
    let result = set_sch(&path, json!({ "title": "After" })).await;
    let response = body(&result);
    assert!(result.is_error, "{response}");
    assert_eq!(
        response["error"]["kind"], "mutation_outcome_uncertain",
        "{response}"
    );
    assert_eq!(response["outcome"]["status"], "uncertain", "{response}");
    assert!(read(&path).contains("(title \"After\")"));
}

// ─── T10: a board KiCad holds open is refused ───────────────────────────────

#[tokio::test]
async fn a_board_open_in_kicad_is_refused_without_writing() {
    // A change, and a call that would be a no-op on the saved file: the live
    // guard runs first, so neither reports the possibly stale file as current.
    let (_dir, path) = copy(BOARD_WITH_BLOCK);
    let before = read(&path);
    for args in [
        json!({ "title": "x" }),
        json!({ "title": "Board source divergence" }),
    ] {
        let server = pcb_board::board_mock::spawn_kicad_holding_board(&path, |_| None);
        let ctx = Arc::new(pcb_board::board_mock::ctx_talking_to(
            server.address().to_string(),
        ));
        let result = call_with("set_board_title_block", "board", &path, args.clone(), ctx).await;
        let message = match result.content.first() {
            Some(ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text, got {other:?}"),
        };
        assert!(result.is_error, "{args}: {message}");
        assert!(
            message.contains("KiCAD currently holds this board open"),
            "{args}: {message}"
        );
        assert_eq!(read(&path), before, "{args}");
    }
}

#[tokio::test]
async fn a_board_no_op_does_not_claim_an_edit() {
    let (_dir, path) = copy(BOARD_WITH_BLOCK);
    let response = ok(set_board(&path, json!({ "title": "Board source divergence" })).await);
    assert_eq!(response["changed"], false);
    assert!(response.get("warning").is_none(), "{response}");
}

// ─── Readback mismatches are uncertain ──────────────────────────────────────

#[test]
fn a_readback_that_differs_from_the_plan_is_an_uncertain_reason() {
    use super::title_block::{read_back, TitleBlock};
    let (_dir, path) = copy(WITH_BLOCK);
    let on_disk = read(&path);
    let planned = TitleBlock::parse_document(&on_disk).unwrap();
    read_back(&path, &on_disk, Document::Schematic, &planned).expect("the plan landed");

    // Other bytes than the candidate.
    let candidate = on_disk.replace("Sensor board", "Other");
    let reason = read_back(&path, &candidate, Document::Schematic, &planned).unwrap_err();
    assert!(reason.contains("planned bytes"), "{reason}");

    // The planned bytes, but not the planned block.
    let request = TitleBlockRequest::parse(&json!({ "title": "Other" })).unwrap();
    let other = planned.merged(&request);
    let reason = read_back(&path, &on_disk, Document::Schematic, &other).unwrap_err();
    assert!(reason.contains("read back as planned"), "{reason}");
}

#[tokio::test]
async fn the_reader_refuses_setter_fields_at_the_handler() {
    let (_dir, path) = copy(WITH_BLOCK);
    let error = error_of(
        &call_with(
            "get_schematic_title_block",
            "schematic",
            &path,
            json!({ "title": "X" }),
            offline(),
        )
        .await,
    );
    assert_eq!(error["kind"], "invalid_argument");
    assert_eq!(error["field"], "title");
}

// ─── T11: get_board_info reports comments ───────────────────────────────────

#[tokio::test]
async fn get_board_info_reads_back_comments_from_the_file() {
    let (_dir, path) = copy(BOARD_NO_BLOCK);
    ok(set_board(
        &path,
        json!({ "comment2": "two", "comment9": "nine", "title": "T" }),
    )
    .await);
    let info = ok(call_with("get_board_info", "board", &path, json!({}), offline()).await);
    assert_eq!(info["source"], "file");
    assert_eq!(info["title"], "T");
    assert_eq!(info["comment2"], "two");
    assert_eq!(info["comment9"], "nine");
    assert_eq!(info["comment1"], "");
}

#[test]
fn the_board_setter_is_registered_closed_board_only() {
    assert_eq!(
        definition("set_board_title_block").board_access,
        BoardAccess::ClosedBoardOnly
    );
}

// ─── T12: a sub-sheet's block is its own ────────────────────────────────────

#[tokio::test]
async fn editing_one_sheet_file_leaves_the_others_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.kicad_sch");
    let child = dir.path().join("child.kicad_sch");
    std::fs::write(&root, fixture_text(WITH_BLOCK)).unwrap();
    std::fs::write(&child, fixture_text(NO_BLOCK)).unwrap();
    let root_before = read(&root);
    ok(set_sch(&child, json!({ "title": "Child" })).await);
    assert_eq!(read(&root), root_before);
    assert_eq!(without_block(&read(&child)), fixture_text(NO_BLOCK));
}

// ─── Real KiCad (T4, T5, T12, T13) ──────────────────────────────────────────

fn kicad_cli() -> PathBuf {
    crate::kicad_install::find_cli("").expect("installed kicad-cli")
}

/// `kicad-cli <kind> upgrade --force` under an isolated config home.
fn kicad_upgrade(kind: &str, path: &Path) {
    let config = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(kicad_cli())
        .args([kind, "upgrade", "--force"])
        .arg(path)
        .env("KICAD_CONFIG_HOME", config.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
}

/// Every text string kicad-cli drew on the SVG pages of `path`.
fn kicad_svg_text(kind: &str, path: &Path) -> Vec<String> {
    let config = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(kicad_cli());
    command.args([kind, "export", "svg", "-o"]).arg(out.path());
    if kind == "pcb" {
        command.args(["--layers", "Edge.Cuts", "--mode-multi"]);
    }
    let status = command
        .arg(path)
        .env("KICAD_CONFIG_HOME", config.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let mut text = Vec::new();
    for entry in std::fs::read_dir(out.path()).unwrap() {
        let svg = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        let mut rest = svg.as_str();
        while let Some(start) = rest.find("<desc>") {
            let after = &rest[start + 6..];
            let end = after.find("</desc>").unwrap();
            text.push(
                after[..end]
                    .replace("&quot;", "\"")
                    .replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">"),
            );
            rest = &after[end..];
        }
    }
    text
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_resaves_written_blocks_byte_identically_and_draws_them() {
    // T4 on a sheet and a board, T5's escapes, T13's rendering.
    let (_dir, sheet) = copy(NO_BLOCK);
    ok(set_sch(
        &sheet,
        json!({
            "title": "a\"b\\c", "date": "2026-12-08", "revision": "R7",
            "company": "株式会社テスト", "comment1": "line1\nline2"
        }),
    )
    .await);
    let written = read(&sheet);
    kicad_upgrade("sch", &sheet);
    assert_eq!(
        read(&sheet),
        written,
        "KiCad re-serialized the sheet differently"
    );
    let drawn = kicad_svg_text("sch", &sheet);
    for expected in [
        "Title: a\"b\\c",
        "Date: 2026-12-08",
        "Rev: R7",
        "株式会社テスト",
        "line1",
        "line2",
        "Title is a\"b\\c",
    ] {
        assert!(
            drawn.iter().any(|t| t == expected),
            "{expected} not in {drawn:?}"
        );
    }

    let (_dir, board) = copy(BOARD_NO_BLOCK);
    ok(set_board(
        &board,
        json!({ "title": "Board T", "revision": "R2", "comment1": "fab note" }),
    )
    .await);
    let written = read(&board);
    kicad_upgrade("pcb", &board);
    assert_eq!(
        read(&board),
        written,
        "KiCad re-serialized the board differently"
    );
    let drawn = kicad_svg_text("pcb", &board);
    for expected in ["Title: Board T", "Rev: R2", "fab note"] {
        assert!(
            drawn.iter().any(|t| t == expected),
            "{expected} not in {drawn:?}"
        );
    }

    // Clearing everything leaves what KiCad would write for an empty block.
    let (_dir, sheet) = copy(WITH_BLOCK);
    ok(set_sch(
        &sheet,
        json!({ "title": "", "date": "", "revision": "", "company": "", "comment1": "", "comment4": "" }),
    )
    .await);
    let written = read(&sheet);
    kicad_upgrade("sch", &sheet);
    assert_eq!(read(&sheet), written);
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_draws_each_sheet_files_own_block_on_every_instance() {
    // T12: one child file placed twice under a root with its own block.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.kicad_sch");
    let child = dir.path().join("child.kicad_sch");
    let sheet = |name: &str, uuid: &str, y: f64, page: &str| {
        format!(
            "\t(sheet (at 100 {y}) (size 20 10) (uuid \"{uuid}\")\n\
             \t\t(property \"Sheetname\" \"{name}\" (at 100 {} 0) (effects (font (size 1.27 1.27))))\n\
             \t\t(property \"Sheetfile\" \"child.kicad_sch\" (at 100 {} 0) (effects (font (size 1.27 1.27))))\n\
             \t\t(instances (project \"root\" (path \"/5c1e0b5a-2f0e-4c8e-9a52-7d1e2c3b4a01\" (page \"{page}\"))))\n\t)\n",
            y - 1.0,
            y + 11.0
        )
    };
    let root_text = fixture_text(WITH_BLOCK).replace(
        "\t(sheet_instances",
        &format!(
            "{}{}\t(sheet_instances",
            sheet("S1", "5c1e0b5a-2f0e-4c8e-9a52-7d1e2c3b4b01", 100.0, "2"),
            sheet("S2", "5c1e0b5a-2f0e-4c8e-9a52-7d1e2c3b4b02", 130.0, "3")
        ),
    );
    std::fs::write(&root, &root_text).unwrap();
    std::fs::write(&child, fixture_text(NO_BLOCK)).unwrap();
    ok(set_sch(&child, json!({ "title": "Child T" })).await);
    assert_eq!(read(&root), root_text);

    let drawn = kicad_svg_text("sch", &root);
    let child_titles = drawn.iter().filter(|t| *t == "Title: Child T").count();
    assert_eq!(child_titles, 2, "{drawn:?}");
    assert!(
        drawn.iter().any(|t| t == "Title: Sensor board"),
        "{drawn:?}"
    );
}
