//! #37: `add_board_outline_path`. See `docs/plans/issue-37-board-outline.md`.

use super::pcb_board::board_mock::{board_document, ctx_talking_to};
use super::pcb_zones_tests::{
    assert_kind, board, body, call, definition, id, offline, ok, read, FIXTURE,
};
use super::*;
use crate::test_support::MockIpcServer;
use kiapi::common::types::graphic_shape::Geometry;
use kiapi::common::{commands as cc, ApiStatusCode};
use konnect_ipc::builders::{self, pack_any};
use konnect_ipc::gen::kiapi;
use prost::Message;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

const TOOL: &str = "add_board_outline_path";

/// The native fixture without its outline, which is one `gr_rect`.
fn bare() -> String {
    let start = FIXTURE.find("\t(gr_rect\n").unwrap();
    let end = start + FIXTURE[start..].find("\n\t)\n").unwrap() + 3;
    assert!(FIXTURE[start..end].contains("Edge.Cuts"));
    format!("{}{}", &FIXTURE[..start], &FIXTURE[end..])
}

/// The bare fixture with `item` as its last item.
fn bare_with(item: &str) -> String {
    let bare = bare();
    let end = bare.rfind(')').unwrap();
    format!("{}\t{item}\n)\n", &bare[..end])
}

/// An L whose inner corner is round: five lines and an arc.
fn request() -> Value {
    json!({ "points": [
        { "x": 100, "y": 100 }, { "x": 140, "y": 100 }, { "x": 140, "y": 115 },
        { "x": 125, "y": 115, "arc_through": { "x": 121.464466, "y": 116.464466 } },
        { "x": 120, "y": 120 }, { "x": 120, "y": 140.0000004 }, { "x": 100, "y": 140 }
    ] })
}

async fn add(path: &Path, args: Value, ctx: &Arc<ToolContext>) -> CallToolResult {
    call(TOOL, path, args, ctx).await
}

#[track_caller]
fn assert_refused(result: &CallToolResult, field: &str) {
    assert_kind(result, "invalid_argument");
    assert_eq!(body(result)["error"]["field"], field, "{}", body(result));
}

// ─── Closed board ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_closed_board_gains_the_outline_and_keeps_every_other_byte() {
    for newline in ["\n", "\r\n"] {
        let content = bare().replace('\n', newline);
        let (_dir, path) = board(&content);
        let ctx = offline();
        let added = ok(add(&path, request(), &ctx).await);

        assert_eq!(added["already_present"], false);
        assert_eq!(added["line_count"], 6);
        assert_eq!(added["arc_count"], 1);
        assert_eq!(
            added["bbox"],
            json!({ "x_min": 100.0, "y_min": 100.0, "x_max": 140.0, "y_max": 140.0 })
        );
        assert_eq!(
            (&added["width"], &added["height"]),
            (&json!(40.0), &json!(40.0))
        );
        assert_eq!(added["footprints_with_edge_cuts"], json!([]));
        assert!(added["note"].as_str().unwrap().contains("DRC"));
        assert_eq!(added["source"], "file");
        assert!(added["fallback_reason"]["kind"].is_string());
        assert!(added["warning"].as_str().unwrap().contains("Reload"));

        let text = read(&path);
        assert_eq!(text.matches('\n').count(), text.matches(newline).count());
        let tree = konnect_sexp::parse_sexp(&text).unwrap();
        let lines = tree.find_all("gr_line");
        assert_eq!(lines.len(), 6);
        let arc = tree.find("gr_arc").unwrap();
        assert_eq!(arc.find("start").unwrap().get_f64(1), Some(125.0));
        assert_eq!(arc.find("end").unwrap().get_f64(2), Some(120.0));
        for item in lines.into_iter().chain([arc]) {
            assert_eq!(item.find_str("layer"), Some("Edge.Cuts"));
            assert_eq!(item.find("stroke").unwrap().find_str("width"), Some("0.05"));
            assert!(added["uuids"]
                .as_array()
                .unwrap()
                .contains(&json!(item.find_str("uuid").unwrap())));
        }

        // The UUIDs are enough to take it away again.
        let uuids = added["uuids"].clone();
        assert_eq!(uuids.as_array().unwrap().len(), 7);
        let gone = ok(call("delete_graphics", &path, json!({ "uuids": uuids }), &ctx).await);
        assert_eq!(gone["deleted"], 7);
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn the_same_outline_is_not_added_twice() {
    let (_dir, path) = board(&bare());
    let ctx = offline();
    let first = ok(add(&path, request(), &ctx).await);
    let after = read(&path);

    let mut started_elsewhere = request();
    started_elsewhere["points"]
        .as_array_mut()
        .unwrap()
        .rotate_left(4);
    let mut closed = request();
    let start = closed["points"][0].clone();
    closed["points"].as_array_mut().unwrap().push(start);
    let mut reversed = request();
    let points = reversed["points"].as_array_mut().unwrap();
    points.reverse();
    let arc = points[3]["arc_through"].take();
    points[2]["arc_through"] = arc;
    for args in [request(), started_elsewhere, closed, reversed] {
        let again = ok(add(&path, args, &ctx).await);
        assert_eq!(again["already_present"], true);
        assert_eq!(again["uuids"], first["uuids"]);
        assert_eq!(again["bbox"], first["bbox"]);
        assert_eq!(read(&path), after);
    }

    let mut other = request();
    other["points"][0]["x"] = json!(99.999);
    assert_kind(&add(&path, other, &ctx).await, "plan_blocked");
    assert_eq!(read(&path), after);
}

/// KiCad may turn an arc round and move its middle point when it saves a board.
#[tokio::test]
async fn an_outline_kicad_saved_is_recognised() {
    let (_dir, path) = board(&bare());
    let ctx = offline();
    ok(add(&path, request(), &ctx).await);
    let text = read(&path);
    let start = text.find("(mid ").unwrap();
    let end = start + text[start..].find(')').unwrap() + 1;
    let saved = text
        .replace(&text[start..end], "(mid 121.464566 116.464366)")
        .replace("(start 125 115)", "(start ARC)")
        .replace("(end 120 120)", "(end 125 115)")
        .replace("(start ARC)", "(start 120 120)");
    assert_ne!(saved, text);
    std::fs::write(&path, &saved).unwrap();
    assert_eq!(
        ok(add(&path, request(), &ctx).await)["already_present"],
        true
    );
    assert_eq!(read(&path), saved);
}

/// KiCad draws an arc whose stored middle point is near an end on the wrong side,
/// so that is not the requested arc although it lies on the same circle.
#[tokio::test]
async fn an_arc_kicad_would_mirror_is_not_the_requested_one() {
    let d_shape = json!({ "points": [
        { "x": 0, "y": 0, "arc_through": { "x": 5, "y": -5 } }, { "x": 10, "y": 0 }
    ] });
    let (_dir, path) = board(&bare());
    ok(add(&path, d_shape.clone(), &offline()).await);
    let written = read(&path);
    let near_the_start = written.replace("(mid 5 -5)", "(mid 0.00001 -0.01)");
    assert_ne!(near_the_start, written);
    std::fs::write(&path, &near_the_start).unwrap();
    assert_kind(&add(&path, d_shape, &offline()).await, "plan_blocked");
    assert_eq!(read(&path), near_the_start);
}

/// The first corner may be repeated at the end, also when an arc starts there.
#[tokio::test]
async fn a_repeated_first_corner_closes_the_outline() {
    let first = json!({ "x": 0, "y": 0, "arc_through": { "x": 5, "y": -5 } });
    let second = json!({ "x": 10, "y": 0, "arc_through": { "x": 5, "y": 5 } });
    let (_dir, path) = board(&bare());
    let closed = json!({ "points": [first, second, first] });
    assert_eq!(ok(add(&path, closed, &offline()).await)["arc_count"], 2);

    let (_dir, path) = board(&bare());
    let another = json!({ "x": 0, "y": 0, "arc_through": { "x": 5, "y": -4 } });
    let contradicting = json!({ "points": [first, second, another] });
    assert_refused(&add(&path, contradicting, &offline()).await, "points");
    assert_eq!(read(&path), bare());
}

// ─── Refusals ────────────────────────────────────────────────────────────────

fn bad_points() -> Vec<Value> {
    let square = |third: Value| json!([{"x":0,"y":0}, {"x":5,"y":0}, third, {"x":0,"y":5}]);
    let many: Vec<Value> = (0..1001)
        .map(|i| f64::from(i) * 0.006)
        .map(|angle| json!({ "x": 100.0 * angle.cos(), "y": 100.0 * angle.sin() }))
        .collect();
    vec![
        Value::Null,
        json!([]),
        json!("square"),
        json!([{"x":0,"y":0}]),
        json!([{"x":0,"y":0}, {"x":5,"y":0}]),
        square(json!(null)),
        square(json!([5, 5])),
        square(json!({"x": 5})),
        square(json!({"x": 5, "y": "5"})),
        square(json!({"x": 5, "y": 2147.5})),
        square(json!({"x": 1e300, "y": 5})),
        // A misspelled arc must not become a straight edge.
        square(json!({"x": 5, "y": 5, "mid": {"x": 3, "y": 6}})),
        square(json!({"x": 5, "y": 5, "arc_through": [3, 6]})),
        square(json!({"x": 5, "y": 5, "arc_through": {"x": 3}})),
        square(json!({"x": 5, "y": 5, "arc_through": {"x": 3, "y": 6, "z": 1}})),
        square(json!({"x": 5, "y": 5, "arc_through": {"x": 3, "y": 9999}})),
        // Two corners that are one after rounding, and a crossing.
        square(json!({"x": 5.0000001, "y": 0})),
        json!([{"x":0,"y":0}, {"x":5,"y":5}, {"x":5,"y":0}, {"x":0,"y":5}]),
        json!(many),
    ]
}

#[tokio::test]
async fn bad_points_are_refused_and_change_nothing() {
    let content = bare();
    let (_dir, path) = board(&content);
    let live = live(&path, &content, Then::Adds);
    for ctx in [&offline(), &live.ctx] {
        for points in bad_points() {
            let shown = points.to_string();
            let result = add(&path, json!({ "points": points }), ctx).await;
            assert!(result.is_error, "{shown:.200}");
            assert_refused(&result, "points");
        }
        assert_refused(&add(&path, json!({}), ctx).await, "points");
    }
    assert!(live.seen().is_empty());
    assert_eq!(read(&path), content);
}

/// An absent and a null `arc_through` are both a straight edge.
#[tokio::test]
async fn a_null_arc_is_a_straight_edge() {
    let (_dir, path) = board(&bare());
    let mut args = request();
    args["points"][0]["arc_through"] = Value::Null;
    assert_eq!(ok(add(&path, args, &offline()).await)["line_count"], 6);
}

#[tokio::test]
async fn any_other_item_of_an_outline_is_in_the_way() {
    let drawn = |shape: &str| {
        format!(
            "({shape} (stroke (width 0.1) (type solid)) (layer \"Edge.Cuts\") (uuid \"{}\"))",
            id(700)
        )
    };
    for (kind, item) in [
        ("line", drawn("gr_line (start 0 0) (end 5 0)")),
        ("rect", drawn("gr_rect (start 0 0) (end 5 5)")),
        ("arc", drawn("gr_arc (start 0 0) (mid 1 1) (end 2 0)")),
        ("circle", drawn("gr_circle (center 0 0) (end 5 0)")),
        ("poly", drawn("gr_poly (pts (xy 0 0) (xy 5 0) (xy 5 5))")),
        (
            "curve",
            drawn("gr_curve (pts (xy 0 0) (xy 5 0) (xy 5 5) (xy 0 5))"),
        ),
    ] {
        let content = bare_with(&item);
        let (_dir, path) = board(&content);
        let result = add(&path, request(), &offline()).await;
        assert_kind(&result, "plan_blocked");
        let message = body(&result)["message"].as_str().unwrap().to_string();
        assert!(message.contains(&format!("1 {kind}")), "{message}");
        assert!(message.contains("delete_graphics"), "{message}");
        assert!(message.contains("types"), "{message}");
        assert_eq!(read(&path), content);

        // What the message advises works.
        let types = json!(["line", "rect", "arc", "circle", "poly", "curve"]);
        let filter = json!({ "layer": "Edge.Cuts", "types": types });
        ok(call("delete_graphics", &path, filter, &offline()).await);
        ok(add(&path, request(), &offline()).await);
    }
}

#[tokio::test]
async fn text_and_other_layers_are_not_an_outline() {
    for item in [
        "(gr_text \"edge\" (at 5 5) (layer \"Edge.Cuts\") (uuid \"t\"))",
        "(gr_text_box \"edge\" (start 5 5) (end 9 9) (layer \"Edge.Cuts\") (uuid \"t\"))",
        "(gr_line (start 0 0) (end 5 0) (layer \"F.SilkS\") (uuid \"t\"))",
    ] {
        let (_dir, path) = board(&bare_with(item));
        ok(add(&path, request(), &offline()).await);
        assert!(read(&path).contains(item));
    }
}

#[tokio::test]
async fn footprints_that_draw_on_edge_cuts_are_named() {
    let footprint = "(footprint \"x:Edge\" (layer \"F.Cu\") (uuid \"f\") (at 120 120) (property \"Reference\" \"J\\\"1\" (at 0 0) (layer \"F.SilkS\")) (fp_line (start 0 0) (end 5 0) (layer \"Edge.Cuts\")))";
    let (_dir, path) = board(&bare_with(footprint));
    let added = ok(add(&path, request(), &offline()).await);
    assert_eq!(added["footprints_with_edge_cuts"], json!(["J\"1"]));
    let note = added["note"].as_str().unwrap();
    assert!(note.contains("may cross"), "{note}");
}

#[tokio::test]
async fn only_a_current_board_file_is_written() {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("sheet.kicad_sch", bare()),
        (
            "sheet.kicad_pcb",
            "(kicad_sch (version 20260206))".to_string(),
        ),
        ("empty.kicad_pcb", String::new()),
        (
            "old.kicad_pcb",
            "(kicad_pcb (version 20221018) (layers (44 \"Edge.Cuts\" user)))".to_string(),
        ),
        (
            "none.kicad_pcb",
            "(kicad_pcb (layers (44 \"Edge.Cuts\" user)))".to_string(),
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, &content).unwrap();
        assert_refused(&add(&path, request(), &offline()).await, "board");
        assert_eq!(read(&path), content);
    }

    // Also when it already has this outline, or another one.
    let (_dir, path) = board(&bare());
    ok(add(&path, request(), &offline()).await);
    for content in [read(&path), FIXTURE.to_string()] {
        let old = content.replacen("(version 20260206)", "(version 20221018)", 1);
        assert_ne!(old, content);
        std::fs::write(&path, &old).unwrap();
        assert_refused(&add(&path, request(), &offline()).await, "board");
        assert_eq!(read(&path), old);
    }
}

/// An item that KiCad could not have written is never taken for a requested edge.
#[tokio::test]
async fn unusable_coordinates_on_the_board_match_nothing() {
    let (_dir, path) = board(&bare());
    let square = json!({ "points": [
        { "x": 0, "y": 0 }, { "x": 40, "y": 0 }, { "x": 40, "y": 40 }, { "x": 0, "y": 40 }
    ] });
    ok(add(&path, square.clone(), &offline()).await);
    let written = read(&path);
    for bad in ["NaN", "1e30"] {
        let broken = written.replacen("(start 0 0)", &format!("(start {bad} 0)"), 1);
        assert_ne!(broken, written);
        std::fs::write(&path, &broken).unwrap();
        let result = add(&path, square.clone(), &offline()).await;
        assert_kind(&result, "plan_blocked");
        assert_eq!(read(&path), broken);
    }
    let arc = "(gr_arc (start -1e13 0) (mid 1e13 0) (end 0 5) (layer \"Edge.Cuts\") (uuid \"a\"))";
    std::fs::write(&path, bare_with(arc)).unwrap();
    let result = add(&path, square, &offline()).await;
    assert_kind(&result, "plan_blocked");
}

#[tokio::test]
async fn a_kicad_lock_file_vetoes_the_file_edit() {
    let content = bare();
    let (_dir, path) = board(&content);
    std::fs::write(
        konnect_sexp::writer::kicad_editor_lock_path(&path).unwrap(),
        "{}",
    )
    .unwrap();
    assert_kind(
        &add(&path, request(), &offline()).await,
        "unsafe_file_fallback",
    );
    assert_eq!(read(&path), content);
}

// ─── Live board ──────────────────────────────────────────────────────────────

/// What the fake KiCad does with the outline.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Then {
    Adds,
    /// Busy twice after the commit; every arc turned round, its middle moved.
    AddsInItsOwnWayAndIsBusy,
    RejectsOneItem,
    RefusesTheCommit,
    DoesNotAnswerTheCommit,
    LosesOneItem,
    AddsAnotherItem,
    AddsAndSendsNoText,
    /// The user draws an edge after the board was read.
    HasANewEdgeInTheCommit,
}

#[derive(Default)]
struct Held {
    text: String,
    /// What the open commit would add.
    staged: String,
    seen: Vec<String>,
    published: bool,
    busy: u32,
}

struct Live {
    held: Arc<Mutex<Held>>,
    ctx: Arc<ToolContext>,
    _server: MockIpcServer,
}

impl Live {
    /// The commands that change something, in order.
    fn seen(&self) -> Vec<String> {
        self.held.lock().unwrap().seen.clone()
    }
}

/// The item as KiCad would save it, from nothing but the message it got.
fn saved_form(item: &prost_types::Any, uuid: &str, turned: bool) -> String {
    let shape = kiapi::board::types::BoardGraphicShape::decode(item.value.as_slice()).unwrap();
    assert_eq!(
        shape.layer,
        kiapi::board::types::BoardLayer::BlEdgeCuts as i32
    );
    let mm = |at: &Option<kiapi::common::types::Vector2>, by: i64| {
        let at = at.as_ref().unwrap();
        format!(
            "{} {}",
            (at.x_nm + by) as f64 / 1e6,
            (at.y_nm + by) as f64 / 1e6
        )
    };
    let drawn = match shape.shape.unwrap().geometry.unwrap() {
        Geometry::Segment(line) => format!(
            "gr_line (start {}) (end {})",
            mm(&line.start, 0),
            mm(&line.end, 0)
        ),
        Geometry::Arc(arc) if turned => format!(
            "gr_arc (start {}) (mid {}) (end {})",
            mm(&arc.end, 0),
            mm(&arc.mid, 80),
            mm(&arc.start, 0)
        ),
        Geometry::Arc(arc) => format!(
            "gr_arc (start {}) (mid {}) (end {})",
            mm(&arc.start, 0),
            mm(&arc.mid, 0),
            mm(&arc.end, 0)
        ),
        other => panic!("{other:?}"),
    };
    format!("\t({drawn} (layer \"Edge.Cuts\") (uuid \"{uuid}\"))\n")
}

/// A KiCad holding `path` open with `text` as its unsaved state. Created items
/// show only after the commit is published.
fn live(path: &Path, text: &str, then: Then) -> Live {
    let document = board_document(&path.to_string_lossy());
    let held = Arc::new(Mutex::new(Held {
        text: text.to_string(),
        ..Held::default()
    }));
    let state = held.clone();
    let server = MockIpcServer::spawn("outline-path", move |request| {
        let command = request.message.expect("a command");
        let mut held = state.lock().unwrap();
        let name = command.type_url.rsplit('.').next().unwrap().to_string();
        let answer = match name.as_str() {
            "GetOpenDocuments" => Ok(pack_any(
                &cc::GetOpenDocumentsResponse {
                    documents: vec![document.clone()],
                },
                "kiapi.common.commands.GetOpenDocumentsResponse",
            )),
            "SaveDocumentToString" if held.busy > 0 => {
                held.busy -= 1;
                Err(ApiStatusCode::AsBusy)
            }
            "SaveDocumentToString" if then == Then::AddsAndSendsNoText && held.published => {
                Err(ApiStatusCode::AsBadRequest)
            }
            "SaveDocumentToString" => Ok(pack_any(
                &cc::SavedDocumentResponse {
                    document: Some(document.clone()),
                    contents: held.text.clone(),
                },
                "kiapi.common.commands.SavedDocumentResponse",
            )),
            "BeginCommit" => {
                held.seen.push("begin".to_string());
                Ok(pack_any(
                    &cc::BeginCommitResponse {
                        id: Some(kiapi::common::types::Kiid {
                            value: "commit".to_string(),
                        }),
                    },
                    "kiapi.common.commands.BeginCommitResponse",
                ))
            }
            "GetItems" => {
                let edge = builders::board_segment("Edge.Cuts", 0.05, 0.0, 0.0, 5.0, 0.0);
                let other = builders::board_segment("F.SilkS", 0.05, 0.0, 0.0, 5.0, 0.0);
                let mut shapes = vec![other.unwrap()];
                if then == Then::HasANewEdgeInTheCommit {
                    shapes.push(edge.unwrap());
                }
                let pack = |shape| pack_any(&shape, "kiapi.board.types.BoardGraphicShape");
                Ok(pack_any(
                    &cc::GetItemsResponse {
                        header: None,
                        items: shapes.into_iter().map(pack).collect(),
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                    },
                    "kiapi.common.commands.GetItemsResponse",
                ))
            }
            "CreateItems" => {
                let request = cc::CreateItems::decode(command.value.as_slice()).unwrap();
                assert_eq!(
                    request.header.unwrap().document.as_ref(),
                    Some(&document),
                    "the bound document"
                );
                held.seen.push(format!("create {}", request.items.len()));
                let turned = then == Then::AddsInItsOwnWayAndIsBusy;
                let lost = usize::from(then == Then::LosesOneItem);
                held.staged = request
                    .items
                    .iter()
                    .enumerate()
                    .skip(lost)
                    .map(|(index, item)| saved_form(item, &id(500 + index as u32), turned))
                    .collect();
                if then == Then::AddsAnotherItem {
                    held.staged.push_str(&format!(
                        "\t(gr_line (start 0 0) (end 5 0) (layer \"Edge.Cuts\") (uuid \"{}\"))\n",
                        id(600)
                    ));
                }
                let results = (0..request.items.len())
                    .map(|index| {
                        let code = if then == Then::RejectsOneItem && index == 3 {
                            cc::ItemStatusCode::IscInvalidData
                        } else {
                            cc::ItemStatusCode::IscOk
                        };
                        cc::ItemCreationResult {
                            status: Some(cc::ItemStatus {
                                code: code as i32,
                                error_message: "mock".to_string(),
                            }),
                            item: None,
                        }
                    })
                    .collect();
                Ok(pack_any(
                    &cc::CreateItemsResponse {
                        header: None,
                        status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                        created_items: results,
                    },
                    "kiapi.common.commands.CreateItemsResponse",
                ))
            }
            "EndCommit" => {
                let request = cc::EndCommit::decode(command.value.as_slice()).unwrap();
                let publish = request.action == cc::CommitAction::CmaCommit as i32;
                held.seen
                    .push(if publish { "publish" } else { "drop" }.to_string());
                let staged = std::mem::take(&mut held.staged);
                let refused = if publish {
                    then == Then::RefusesTheCommit
                } else {
                    // A published commit is gone and cannot be dropped.
                    held.published
                };
                if refused {
                    Err(ApiStatusCode::AsBadRequest)
                } else {
                    if publish {
                        let end = held.text.rfind(')').unwrap();
                        held.text.insert_str(end, &staged);
                        held.published = true;
                        if then == Then::AddsInItsOwnWayAndIsBusy {
                            held.busy = 2;
                        }
                    }
                    if publish && then == Then::DoesNotAnswerTheCommit {
                        Err(ApiStatusCode::AsTimeout)
                    } else {
                        Ok(pack_any(
                            &cc::EndCommitResponse {},
                            "kiapi.common.commands.EndCommitResponse",
                        ))
                    }
                }
            }
            other => panic!("unexpected command {other}"),
        };
        let (code, message) = match answer {
            Ok(message) => (ApiStatusCode::AsOk, Some(message)),
            Err(code) => (code, None),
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
        held,
        ctx: Arc::new(ctx_talking_to(server.address().to_string())),
        _server: server,
    }
}

#[tokio::test]
async fn a_live_board_gets_the_outline_in_one_commit_and_the_file_is_left_alone() {
    for then in [Then::Adds, Then::AddsInItsOwnWayAndIsBusy] {
        // The saved file still has the old outline; the live board decides.
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, &bare(), then);
        let added = ok(add(&path, request(), &live.ctx).await);
        assert_eq!(added["source"], "ipc");
        assert_eq!(added["already_present"], false);
        assert_eq!(
            (&added["line_count"], &added["arc_count"]),
            (&json!(6), &json!(1))
        );
        let uuids: Vec<String> = (500..507).map(id).collect();
        assert_eq!(added["uuids"], json!(uuids), "the UUIDs KiCad gave");
        assert_eq!(live.seen(), ["begin", "create 7", "publish"]);

        let again = ok(add(&path, request(), &live.ctx).await);
        assert_eq!(again["already_present"], true, "{then:?}");
        assert_eq!(again["uuids"], added["uuids"]);
        assert_eq!(live.seen().len(), 3, "sent once");
        assert_eq!(read(&path), FIXTURE);
    }
}

#[tokio::test]
async fn an_outline_only_kicad_holds_is_in_the_way() {
    let content = bare();
    let (_dir, path) = board(&content);
    let live = live(&path, FIXTURE, Then::Adds);
    let result = add(&path, request(), &live.ctx).await;
    assert_kind(&result, "plan_blocked");
    assert!(body(&result)["message"]
        .as_str()
        .unwrap()
        .contains("1 rect"));
    assert!(live.seen().is_empty());
    assert_eq!(read(&path), content);
}

#[tokio::test]
async fn an_edge_drawn_during_the_call_stops_it() {
    let content = bare();
    let (_dir, path) = board(&content);
    let live = live(&path, &content, Then::HasANewEdgeInTheCommit);
    let result = add(&path, request(), &live.ctx).await;
    assert_kind(&result, "stale_target");
    assert_eq!(live.seen(), ["begin", "drop"]);
    assert_eq!(read(&path), content);
}

#[tokio::test]
async fn a_rejected_item_leaves_nothing_of_the_outline() {
    for (then, last) in [
        (Then::RejectsOneItem, "drop"),
        (Then::RefusesTheCommit, "drop"),
    ] {
        let content = bare();
        let (_dir, path) = board(&content);
        let live = live(&path, &content, then);
        let result = add(&path, request(), &live.ctx).await;
        assert!(result.is_error);
        let text = body(&result).to_string();
        assert!(text.contains("was not modified"), "{then:?}: {text}");
        assert_eq!(live.seen().last().unwrap(), last);
        assert_eq!(live.held.lock().unwrap().text, content);
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn an_unproven_live_outline_is_uncertain_and_named() {
    for (then, named) in [
        (Then::LosesOneItem, Some(501)),
        (Then::AddsAnotherItem, Some(600)),
        (Then::AddsAndSendsNoText, None),
    ] {
        let content = bare();
        let (_dir, path) = board(&content);
        let live = live(&path, &content, then);
        let result = add(&path, request(), &live.ctx).await;
        assert_kind(&result, "mutation_outcome_uncertain");
        let message = body(&result)["message"].as_str().unwrap().to_string();
        assert!(message.contains("delete_graphics"), "{message}");
        if let Some(uuid) = named {
            assert!(message.contains(&id(uuid)), "{then:?}: {message}");
        }
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn an_unanswered_commit_is_not_reported_as_unchanged() {
    let content = bare();
    let (_dir, path) = board(&content);
    let live = live(&path, &content, Then::DoesNotAnswerTheCommit);
    let result = add(&path, request(), &live.ctx).await;
    assert!(result.is_error);
    let text = body(&result).to_string();
    assert!(!text.contains("was not modified"), "{text}");
    assert_eq!(read(&path), content);
}

// ─── Contract ────────────────────────────────────────────────────────────────

#[test]
fn the_schema_closes_a_corner() {
    let tool = definition(TOOL);
    assert_eq!(tool.board_access, BoardAccess::LivePreferredWithFallback);
    assert_eq!(tool.input_schema["required"], json!(["board", "points"]));
    let points = &tool.input_schema["properties"]["points"];
    assert_eq!(points["minItems"], 2);
    assert_eq!(points["maxItems"], 1000);
    assert_eq!(points["items"]["additionalProperties"], false);
    let through = &points["items"]["properties"]["arc_through"];
    assert_eq!(through["additionalProperties"], false);
}
