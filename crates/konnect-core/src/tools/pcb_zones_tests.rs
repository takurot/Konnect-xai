//! #37: `list_zones` and `delete_zone`. See `docs/plans/issue-37-delete-zone.md`.

use super::pcb_board::board_mock::{ctx_talking_to, spawn_kicad_holding_board};
use super::*;
use crate::mcp::error::extract_error_kind;
use crate::mcp::protocol::ToolContent;
use crate::test_support::MockIpcServer;
use konnect_ipc::builders::pack_any;
use konnect_ipc::gen::kiapi;
use prost::Message;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(super) const FIXTURE: &str = include_str!("../../tests/fixtures/zones_kicad10.kicad_pcb");

pub(super) fn id(n: u32) -> String {
    format!("37000000-0000-4000-8000-{n:012}")
}

pub(super) fn board(content: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zones.kicad_pcb");
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

pub(super) fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

pub(super) fn offline() -> Arc<ToolContext> {
    Arc::new(ctx_talking_to(String::new()))
}

pub(super) fn definition(tool: &str) -> ToolDef {
    pcb_board::tools()
        .into_iter()
        .find(|definition| definition.name == tool)
        .unwrap_or_else(|| panic!("{tool} is registered"))
}

pub(super) async fn call(
    tool: &str,
    path: &Path,
    mut args: Value,
    ctx: &Arc<ToolContext>,
) -> CallToolResult {
    args["board"] = json!(path);
    match (definition(tool).handler)(&args, ctx.clone()).await {
        Ok(result) => result,
        Err(error) => CallToolResult::error(format!("{error:#}")),
    }
}

pub(super) fn body(result: &CallToolResult) -> Value {
    match result.content.first() {
        Some(ToolContent::Text { text }) => {
            serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
        }
        other => panic!("expected text, got {other:?}"),
    }
}

pub(super) fn ok(result: CallToolResult) -> Value {
    assert!(!result.is_error, "{}", body(&result));
    body(&result)
}

pub(super) async fn list(path: &Path, ctx: &Arc<ToolContext>) -> Value {
    ok(call("list_zones", path, json!({}), ctx).await)
}

pub(super) fn zone(listed: &Value, uuid: &str) -> Value {
    listed["zones"]
        .as_array()
        .expect("zones")
        .iter()
        .find(|zone| zone["uuid"] == uuid)
        .unwrap_or_else(|| panic!("no zone {uuid} in {listed}"))
        .clone()
}

pub(super) async fn delete(
    path: &Path,
    uuid: &str,
    revision: &Value,
    ctx: &Arc<ToolContext>,
) -> CallToolResult {
    call(
        "delete_zone",
        path,
        json!({ "uuid": uuid, "expected_zone_revision": revision }),
        ctx,
    )
    .await
}

async fn list_then_delete(path: &Path, uuid: &str) -> CallToolResult {
    let ctx = offline();
    let revision = zone(&list(path, &ctx).await, uuid)["revision"].clone();
    delete(path, uuid, &revision, &ctx).await
}

#[track_caller]
pub(super) fn assert_kind(result: &CallToolResult, kind: &str) {
    assert!(result.is_error, "{}", body(result));
    assert_eq!(
        extract_error_kind(result).as_deref(),
        Some(kind),
        "{}",
        body(result)
    );
}

/// `content` without the lines of the zone block carrying `uuid`.
fn without_zone(content: &str, uuid: &str) -> String {
    let mut out = String::new();
    let mut block: Option<String> = None;
    for line in content.split_inclusive('\n') {
        let text = line.trim_end();
        if text == "\t(zone" {
            block = Some(String::new());
        }
        match block.as_mut() {
            Some(lines) => {
                lines.push_str(line);
                if text == "\t)" {
                    let lines = block.take().unwrap();
                    if !lines.contains(uuid) {
                        out.push_str(&lines);
                    }
                }
            }
            None => out.push_str(line),
        }
    }
    out
}

// ─── Closed board ────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_list_describes_every_zone_and_counts_teardrops() {
    let (_dir, path) = board(FIXTURE);
    let listed = list(&path, &offline()).await;

    assert_eq!(listed["source"], "file");
    assert_eq!(listed["sources"]["zones"], "saved_board");
    assert_eq!(listed["count"], 7);
    assert_eq!(listed["teardrop_count"], 1);

    let pour = zone(&listed, &id(1));
    assert_eq!(pour["kind"], "copper");
    assert_eq!(pour["name"], "gnd pour");
    assert_eq!(pour["net"], "GND");
    assert_eq!(pour["layers"], json!(["F.Cu"]));
    assert_eq!(pour["priority"], 0);
    assert_eq!(pour["locked"], false);
    assert_eq!(pour["delete_blocked"], Value::Null);
    assert_eq!(
        pour["outline_points_bbox"],
        json!({ "x_min": 102.0, "y_min": 102.0, "x_max": 118.0, "y_max": 110.0 })
    );
    assert!(pour["revision"].as_str().unwrap().starts_with("saved:"));

    assert_eq!(zone(&listed, &id(2))["priority"], 2);
    let area = zone(&listed, &id(3));
    assert_eq!(area["kind"], "rule_area");
    assert_eq!(area["net"], Value::Null);
    let logo = zone(&listed, &id(7));
    assert_eq!(logo["kind"], "graphical");
    assert_eq!(logo["name"], "logo \"(zone\\");
    for locked in [5, 8] {
        let zone = zone(&listed, &id(locked));
        assert_eq!(zone["locked"], true);
        assert!(zone["delete_blocked"].as_str().unwrap().contains("locked"));
    }
}

#[tokio::test]
async fn a_closed_board_loses_the_zone_and_no_other_byte() {
    for (newline, n) in [("\n", 1), ("\r\n", 1), ("\n", 7), ("\n", 2)] {
        let content = FIXTURE.replace('\n', newline);
        let (_dir, path) = board(&content);
        let result = ok(list_then_delete(&path, &id(n)).await);

        assert_eq!(read(&path), without_zone(&content, &id(n)));
        assert_eq!(result["deleted_uuid"], json!(id(n)));
        assert_eq!(result["deleted_type"], "zone");
        assert_eq!(result["zone"]["uuid"], json!(id(n)));
        assert_eq!(result["postcondition"], "absent_from_zone_readback");
        assert_eq!(result["removed_from_groups"], json!([]));
        assert_eq!(result["source"], "file");
        assert!(result["fallback_reason"]["kind"].is_string());
        assert!(result["warning"].as_str().unwrap().contains("Reload"));
        assert!(result["fill_note"].as_str().unwrap().contains("DRC"));
    }
}

#[tokio::test]
async fn several_zones_go_from_one_list() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    let listed = list(&path, &ctx).await;
    for n in [1, 2] {
        ok(delete(&path, &id(n), &zone(&listed, &id(n))["revision"], &ctx).await);
    }
    assert_eq!(list(&path, &ctx).await["count"], 5);
}

#[tokio::test]
async fn a_grouped_zone_also_leaves_its_group() {
    let (_dir, path) = board(FIXTURE);
    let result = ok(list_then_delete(&path, &id(3)).await);
    assert_eq!(
        result["removed_from_groups"],
        json!([{ "name": "rf", "uuid": id(80), "now_empty": false }])
    );
    let text = read(&path);
    assert!(!text.contains(&id(3)));
    assert!(
        text.contains(&format!("(members \"{}\")", id(91))),
        "{text}"
    );

    let result = ok(list_then_delete(&path, &id(4)).await);
    assert_eq!(result["removed_from_groups"][0]["now_empty"], true);
    assert!(read(&path).contains("(members)"));
}

#[tokio::test]
async fn a_second_identical_deletion_is_stale_and_writes_nothing() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    let revision = zone(&list(&path, &ctx).await, &id(1))["revision"].clone();
    ok(delete(&path, &id(1), &revision, &ctx).await);
    let after = read(&path);
    assert_kind(
        &delete(&path, &id(1), &revision, &ctx).await,
        "stale_target",
    );
    assert_eq!(read(&path), after);
}

#[tokio::test]
async fn a_zone_edited_after_the_list_is_refused_but_other_edits_are_not() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    let listed = list(&path, &ctx).await;
    let edited = FIXTURE.replace("(priority 2)", "(priority 3)");
    std::fs::write(&path, &edited).unwrap();

    let stale = delete(&path, &id(2), &zone(&listed, &id(2))["revision"], &ctx).await;
    assert_kind(&stale, "stale_target");
    assert_eq!(read(&path), edited);
    ok(delete(&path, &id(1), &zone(&listed, &id(1))["revision"], &ctx).await);
}

#[tokio::test]
async fn zones_that_must_stay_are_refused_untouched() {
    let unlocked_member = FIXTURE.replacen("\t\t(locked yes)\n\t\t(layer \"F.Cu\")\n\t\t(uuid \"37000000-0000-4000-8000-000000000008\")", "\t\t(layer \"F.Cu\")\n\t\t(uuid \"37000000-0000-4000-8000-000000000008\")", 1);
    assert_ne!(unlocked_member, FIXTURE);
    let nested = unlocked_member
        .replacen("\t\t(locked yes)\n\t\t(members", "\t\t(members", 1)
        .replacen(
            "\n\t(embedded_fonts no)\n)",
            &format!("\n\t(group \"outer\"\n\t\t(uuid \"{}\")\n\t\t(locked yes)\n\t\t(members \"{}\")\n\t)\n\t(embedded_fonts no)\n)", id(83), id(82)),
            1,
        );
    let locked = format!(
        "(locked yes)\n\t\t(layer \"F.Cu\")\n\t\t(uuid \"{}\")",
        id(5)
    );
    let lock_form =
        |form: &str| FIXTURE.replacen(&locked, &locked.replace("(locked yes)", form), 1);
    assert_ne!(lock_form("locked"), FIXTURE);

    // KiCad 9 gives teardrops a UUID; KiCad 10 does not.
    let with_teardrop_uuid = FIXTURE.replacen(
        "\t\t(net \"SIG\")\n\t\t(layer \"F.Cu\")\n",
        &format!(
            "\t\t(net \"SIG\")\n\t\t(layer \"F.Cu\")\n\t\t(uuid \"{}\")\n",
            id(6)
        ),
        1,
    );
    assert_ne!(with_teardrop_uuid, FIXTURE);

    let without_layer = FIXTURE.replacen(
        &format!("\t\t(layer \"F.Cu\")\n\t\t(uuid \"{}\")", id(3)),
        &format!("\t\t(uuid \"{}\")", id(3)),
        1,
    );
    assert_ne!(without_layer, FIXTURE);

    for (content, n, why) in [
        (without_layer, 3, "no layer"),
        (FIXTURE.to_string(), 5, "locked"),
        (lock_form("locked"), 5, "locked"),
        (lock_form("(locked)"), 5, "locked"),
        (FIXTURE.to_string(), 8, "group"),
        (unlocked_member, 8, "group"),
        (nested, 8, "group"),
        (with_teardrop_uuid, 6, "teardrop"),
    ] {
        let (_dir, path) = board(&content);
        let ctx = offline();
        let listed = list(&path, &ctx).await;
        let revision = listed["zones"]
            .as_array()
            .unwrap()
            .iter()
            .find(|zone| zone["uuid"] == id(n))
            .map_or(json!("saved:unlisted"), |zone| {
                let blocked = zone["delete_blocked"].as_str();
                assert!(
                    blocked.is_some_and(|text| text.contains(why)),
                    "{why}: {zone}"
                );
                zone["revision"].clone()
            });
        let result = delete(&path, &id(n), &revision, &ctx).await;
        assert_kind(&result, "plan_blocked");
        assert!(body(&result)["message"].as_str().unwrap().contains(why));
        assert_eq!(read(&path), content);
    }
    let (_dir, path) = board(&lock_form("(locked no)"));
    ok(list_then_delete(&path, &id(5)).await);
}

#[tokio::test]
async fn identity_is_checked_against_the_whole_board() {
    // Two zones with one UUID.
    let shared = FIXTURE.replace(&id(2), &id(1));
    let (_dir, path) = board(&shared);
    let ctx = offline();
    let pour = zone(&list(&path, &ctx).await, &id(1));
    assert!(pour["delete_blocked"].as_str().unwrap().contains("share"));
    let result = delete(&path, &id(1), &pour["revision"], &ctx).await;
    assert_kind(&result, "ambiguous_target");
    assert_eq!(read(&path), shared);

    // A UUID the zone shares with a graphic: KiCad would be asked to delete
    // whichever item it finds first.
    let collided = FIXTURE.replace(&id(91), &id(1));
    let (_dir, path) = board(&collided);
    let live = live(&path, &collided, Then::Deletes);
    for ctx in [&ctx, &live.ctx] {
        let zone = zone(&list(&path, ctx).await, &id(1));
        assert!(zone["delete_blocked"].as_str().unwrap().contains("share"));
        let result = delete(&path, &id(1), &zone["revision"], ctx).await;
        assert_kind(&result, "ambiguous_target");
    }
    assert!(live.deletes.lock().unwrap().is_empty());
    assert_eq!(read(&path), collided);

    let (_dir, path) = board(FIXTURE);
    // The UUID of something else, and of nothing.
    for other in [id(90), id(100), "missing".to_string()] {
        let result = delete(&path, &other, &pour["revision"], &ctx).await;
        assert_kind(&result, "stale_target");
    }

    // A zone that belongs to a footprint is not a board zone.
    let inside = format!("(kicad_pcb (version 20260206) (footprint \"T:P\" (layer \"F.Cu\") (zone (layer \"F.Cu\") (uuid \"{}\") (keepout (tracks not_allowed)) (polygon (pts (xy 0 0) (xy 1 0) (xy 1 1))))))", id(1));
    let (_dir, path) = board(&inside);
    assert_eq!(list(&path, &ctx).await["count"], 0);
    assert_kind(
        &delete(&path, &id(1), &pour["revision"], &ctx).await,
        "stale_target",
    );
    assert_eq!(read(&path), inside);
}

#[tokio::test]
async fn older_formats_name_zones_by_tstamp_and_nets_by_number() {
    let old = "(kicad_pcb (version 20221018) (net 0 \"\") (net 1 \"GND\")\n  (zone (net 1) (net_name \"GND\") (layers \"F&B.Cu\") (tstamp aa-1) (hatch edge 0.5)\n    (polygon (pts (xy 0 0) (xy 5 0) (xy 5 5)))\n  )\n  (zone (net 0) (net_name \"\") (layer \"F.Cu\") (hatch edge 0.5)\n    (polygon (pts (arc (start 0 0) (mid 2 -1) (end 4 0)) (xy 4 4)))\n  )\n  (group \"\" (id g-1)\n    (members\n      aa-1\n      bb-2\n    )\n  )\n)\n";
    let (_dir, path) = board(old);
    let listed = list(&path, &offline()).await;
    let pour = zone(&listed, "aa-1");
    assert_eq!(pour["net"], "GND");
    assert_eq!(pour["kind"], "copper");
    assert_eq!(pour["layers"], json!(["F&B.Cu"]));
    let anonymous = &listed["zones"][1];
    assert_eq!(anonymous["uuid"], Value::Null);
    assert_eq!(anonymous["net"], Value::Null);
    assert!(anonymous["delete_blocked"]
        .as_str()
        .unwrap()
        .contains("UUID"));
    assert_eq!(anonymous["outline_points_bbox"]["y_min"], -1.0);

    ok(list_then_delete(&path, "aa-1").await);
    let text = read(&path);
    assert!(!text.contains("aa-1"), "{text}");
    assert!(text.contains("(members\n      bb-2\n    )"), "{text}");
    konnect_sexp::parse_sexp(&text).unwrap();
}

#[tokio::test]
async fn malformed_requests_are_refused_before_any_read() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    for (args, field) in [
        (json!({ "expected_zone_revision": "saved:x" }), "uuid"),
        (
            json!({ "uuid": "", "expected_zone_revision": "saved:x" }),
            "uuid",
        ),
        (
            json!({ "uuid": 7, "expected_zone_revision": "saved:x" }),
            "uuid",
        ),
        (json!({ "uuid": id(1) }), "expected_zone_revision"),
        (
            json!({ "uuid": id(1), "expected_zone_revision": "" }),
            "expected_zone_revision",
        ),
        (
            json!({ "uuid": id(1), "expected_zone_revision": null }),
            "expected_zone_revision",
        ),
    ] {
        let result = call("delete_zone", &path, args, &ctx).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], field);
    }
    assert_eq!(read(&path), FIXTURE);

    let dir = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("sheet.kicad_sch", FIXTURE),
        ("sheet.kicad_pcb", "(kicad_sch (version 1))"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        let result = delete(&path, &id(1), &json!("saved:x"), &ctx).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], "board");
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn a_kicad_lock_file_vetoes_the_file_edit() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    let revision = zone(&list(&path, &ctx).await, &id(1))["revision"].clone();
    std::fs::write(
        konnect_sexp::writer::kicad_editor_lock_path(&path).unwrap(),
        "{}",
    )
    .unwrap();
    let result = delete(&path, &id(1), &revision, &ctx).await;
    assert_kind(&result, "unsafe_file_fallback");
    assert_eq!(read(&path), FIXTURE);
}

// ─── Live board ──────────────────────────────────────────────────────────────

use kiapi::common::ApiStatusCode;

/// What the fake KiCad does with a deletion and the read after it.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    Deletes,
    KeepsTheZone,
    SendsNoText,
    SendsAnotherZoneId,
    IsBusyTwice,
    RefusesTheDeletion,
}

struct Live {
    text: Arc<Mutex<String>>,
    deletes: Arc<Mutex<Vec<String>>>,
    ctx: Arc<ToolContext>,
    _server: MockIpcServer,
}

pub(super) fn kiid(value: &str) -> Option<kiapi::common::types::Kiid> {
    Some(kiapi::common::types::Kiid {
        value: value.to_string(),
    })
}

/// A KiCad holding `path` open with `text` as its unsaved state.
fn live(path: &Path, text: &str, then: Then) -> Live {
    let document = pcb_board::board_mock::board_document(&path.to_string_lossy());
    let text = Arc::new(Mutex::new(text.to_string()));
    let deletes = Arc::new(Mutex::new(Vec::new()));
    let (held, log) = (text.clone(), deletes.clone());
    let busy = Mutex::new(0);
    let server = MockIpcServer::spawn("zones", move |request| {
        let command = request.message.expect("a command");
        let mut deletes = log.lock().unwrap();
        let (code, message) = match command.type_url.rsplit('.').next().unwrap() {
            "GetOpenDocuments" => (
                ApiStatusCode::AsOk,
                Some(pack_any(
                    &kiapi::common::commands::GetOpenDocumentsResponse {
                        documents: vec![document.clone()],
                    },
                    "kiapi.common.commands.GetOpenDocumentsResponse",
                )),
            ),
            "SaveDocumentToString" if *busy.lock().unwrap() > 0 => {
                *busy.lock().unwrap() -= 1;
                (ApiStatusCode::AsBusy, None)
            }
            "SaveDocumentToString" if then == Then::SendsNoText && !deletes.is_empty() => {
                (ApiStatusCode::AsOk, None)
            }
            "SaveDocumentToString" => (
                ApiStatusCode::AsOk,
                Some(pack_any(
                    &kiapi::common::commands::SavedDocumentResponse {
                        document: Some(document.clone()),
                        contents: held.lock().unwrap().clone(),
                    },
                    "kiapi.common.commands.SavedDocumentResponse",
                )),
            ),
            "DeleteItems" => {
                let ids: Vec<String> =
                    kiapi::common::commands::DeleteItems::decode(command.value.as_slice())
                        .unwrap()
                        .item_ids
                        .into_iter()
                        .map(|id| id.value)
                        .collect();
                deletes.extend(ids.clone());
                if !matches!(then, Then::KeepsTheZone | Then::RefusesTheDeletion) {
                    let mut text = held.lock().unwrap();
                    *text = without_zone(&text, &ids[0]);
                }
                if then == Then::IsBusyTwice {
                    *busy.lock().unwrap() = 2;
                }
                if then == Then::RefusesTheDeletion {
                    (ApiStatusCode::AsBusy, None)
                } else {
                    (
                        ApiStatusCode::AsOk,
                        Some(pack_any(
                            &kiapi::common::commands::DeleteItemsResponse {
                                header: None,
                                status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                                deleted_items: (then == Then::SendsAnotherZoneId)
                                    .then(|| kiapi::common::commands::ItemDeletionResult {
                                        id: kiid("other"),
                                        status: 1,
                                    })
                                    .into_iter()
                                    .collect(),
                            },
                            "kiapi.common.commands.DeleteItemsResponse",
                        )),
                    )
                }
            }
            _ => (ApiStatusCode::AsOk, None),
        };
        kiapi::common::ApiResponse {
            status: Some(kiapi::common::ApiResponseStatus {
                status: code as i32,
                error_message: String::new(),
            }),
            header: None,
            message,
        }
    });
    Live {
        text,
        deletes,
        ctx: Arc::new(ctx_talking_to(server.address().to_string())),
        _server: server,
    }
}

#[tokio::test]
async fn a_live_zone_is_deleted_in_kicad_and_the_file_is_left_alone() {
    // KiCad answers with its own state, where the pour has an unsaved name.
    let unsaved = FIXTURE.replace("gnd pour", "renamed");
    for then in [Then::Deletes, Then::IsBusyTwice] {
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, &unsaved, then);
        let listed = list(&path, &live.ctx).await;
        assert_eq!(listed["source"], "ipc");
        assert_eq!(listed["sources"]["zones"], "ipc");
        let pour = zone(&listed, &id(1));
        assert_eq!(pour["name"], "renamed");
        assert!(pour["revision"].as_str().unwrap().starts_with("live:"));

        let result = ok(delete(&path, &id(1), &pour["revision"], &live.ctx).await);
        assert_eq!(result["source"], "ipc");
        assert_eq!(result["zone"]["net"], "GND");
        assert_eq!(result["postcondition"], "absent_from_zone_readback");
        assert_eq!(*live.deletes.lock().unwrap(), [id(1)], "sent once");
        assert_eq!(read(&path), FIXTURE);
    }
}

/// KiCad refills in the background. A refill is not an edit of the zone; any
/// other change is.
#[tokio::test]
async fn a_refill_keeps_the_revision_and_an_edit_does_not() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, Then::Deletes);
    let revision = || async { zone(&list(&path, &live.ctx).await, &id(1))["revision"].clone() };
    let unfilled = revision().await;

    let at = FIXTURE.find("\t\t(name \"gnd pour\")").unwrap();
    let (head, tail) = FIXTURE.split_at(at);
    let filled = tail.replacen("\t\t(fill\n", "\t\t(fill yes\n", 1).replacen(
        "\n\t)\n",
        "\n\t\t(filled_polygon\n\t\t\t(layer \"F.Cu\")\n\t\t\t(pts\n\t\t\t\t(xy 102 102) (xy 118 102) (xy 118 110)\n\t\t\t)\n\t\t)\n\t)\n",
        1,
    );
    assert_ne!(filled, tail);
    *live.text.lock().unwrap() = format!("{head}{filled}");
    assert_eq!(revision().await, unfilled);

    for (from, to) in [
        ("(hatch edge 0.5)", "(hatch edge 0.6)"),
        ("(xy 118 110)", "(xy 118 111)"),
    ] {
        *live.text.lock().unwrap() = format!("{head}{}", tail.replacen(from, to, 1));
        assert_ne!(revision().await, unfilled);
        let result = delete(&path, &id(1), &unfilled, &live.ctx).await;
        assert_kind(&result, "stale_target");
    }
    assert!(live.deletes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn live_refusals_send_no_deletion() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, &FIXTURE.replace(&id(7), &id(2)), Then::Deletes);
    let listed = list(&path, &live.ctx).await;
    for (n, kind) in [
        (5, "plan_blocked"),
        (8, "plan_blocked"),
        (2, "ambiguous_target"),
        (90, "stale_target"),
    ] {
        let revision = listed["zones"]
            .as_array()
            .unwrap()
            .iter()
            .find(|zone| zone["uuid"] == id(n))
            .map_or(json!("live:unlisted"), |zone| zone["revision"].clone());
        assert_kind(&delete(&path, &id(n), &revision, &live.ctx).await, kind);
    }
    assert!(live.deletes.lock().unwrap().is_empty());
    assert_eq!(read(&path), FIXTURE);
}

/// A revision read from one source never authorises a deletion in the other,
/// and the refusal says which source to list.
#[tokio::test]
async fn a_revision_does_not_cross_from_file_to_kicad_or_back() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, Then::Deletes);
    let saved = call(
        "list_zones",
        &path,
        json!({ "board_source": "saved" }),
        &live.ctx,
    )
    .await;
    let saved = zone(&ok(saved), &id(1))["revision"].clone();
    let listed = zone(&list(&path, &live.ctx).await, &id(1))["revision"].clone();
    for (revision, ctx, source) in [
        (saved, live.ctx.clone(), "live"),
        (listed, offline(), "saved"),
    ] {
        let result = delete(&path, &id(1), &revision, &ctx).await;
        assert_kind(&result, "stale_target");
        let message = body(&result)["message"].as_str().unwrap().to_string();
        assert!(
            message.contains(&format!("not read from the {source} board"))
                && message.contains(&format!("board_source='{source}'")),
            "{message}"
        );
    }
    assert!(live.deletes.lock().unwrap().is_empty());
    assert_eq!(read(&path), FIXTURE);
}

#[tokio::test]
async fn an_unproven_live_deletion_is_uncertain_not_success_or_refusal() {
    for then in [
        Then::KeepsTheZone,
        Then::SendsNoText,
        Then::SendsAnotherZoneId,
    ] {
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, FIXTURE, then);
        let revision = zone(&list(&path, &live.ctx).await, &id(1))["revision"].clone();
        let result = delete(&path, &id(1), &revision, &live.ctx).await;
        assert_kind(&result, "mutation_outcome_uncertain");
        assert_eq!(live.deletes.lock().unwrap().len(), 1);
        assert_eq!(read(&path), FIXTURE);
    }
}

#[tokio::test]
async fn a_deletion_kicad_refuses_is_reported_as_not_applied() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, Then::RefusesTheDeletion);
    let revision = zone(&list(&path, &live.ctx).await, &id(1))["revision"].clone();
    let result = delete(&path, &id(1), &revision, &live.ctx).await;
    assert!(result.is_error);
    let text = body(&result).to_string();
    assert!(text.contains("was not modified"), "{text}");
    assert_eq!(read(&path), FIXTURE);
}

#[tokio::test]
async fn a_live_reply_without_board_text_is_not_an_empty_board() {
    let (_dir, path) = board(FIXTURE);
    let server = spawn_kicad_holding_board(&path, |_| None);
    let ctx = Arc::new(ctx_talking_to(server.address().to_string()));
    assert_kind(
        &call("list_zones", &path, json!({}), &ctx).await,
        "editor_unavailable",
    );
    let result = delete(&path, &id(1), &json!("live:x"), &ctx).await;
    assert!(result.is_error);
    assert_eq!(read(&path), FIXTURE);
}

// ─── Contract ────────────────────────────────────────────────────────────────

#[test]
fn the_tools_declare_their_board_access_and_required_arguments() {
    let delete = definition("delete_zone");
    assert_eq!(delete.board_access, BoardAccess::LivePreferredWithFallback);
    assert_eq!(
        delete.input_schema["required"],
        json!(["board", "uuid", "expected_zone_revision"])
    );
    let list = definition("list_zones");
    assert_eq!(list.board_access, BoardAccess::LivePreferredWithFallback);
    assert_eq!(list.input_schema["required"], json!(["board"]));
}
