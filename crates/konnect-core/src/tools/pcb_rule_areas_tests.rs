//! #37: `add_rule_area`. See `docs/plans/issue-37-rule-area.md`.

use super::pcb_board::board_mock::{board_document, ctx_talking_to};
use super::pcb_rule_areas::Forbidden;
use super::pcb_zones_tests::*;
use super::*;
use crate::test_support::MockIpcServer;
use kiapi::board::types::{zone::Settings, BoardLayer, Zone};
use kiapi::common::ApiStatusCode;
use konnect_ipc::builders::{layer_name, pack_any};
use konnect_ipc::gen::kiapi;
use prost::Message;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A rectangle with no item of the fixture's zones equal to it.
fn request() -> Value {
    json!({
        "layers": ["B.Cu", "F.Cu"],
        "points": [
            { "x": 140, "y": 102.5 }, { "x": 150, "y": 102.5 },
            { "x": 150, "y": 110 }, { "x": 140, "y": 110.0000004 }
        ],
        "disallow": ["vias", "tracks"],
        "name": "a\"(zone b\\c"
    })
}

fn with(key: &str, value: Value) -> Value {
    let mut args = request();
    args[key] = value;
    args
}

/// The fixture with one inner copper layer.
fn four_layers() -> String {
    let four = FIXTURE.replacen(
        "\t\t(2 \"B.Cu\" signal)\n",
        "\t\t(4 \"In1.Cu\" signal)\n\t\t(2 \"B.Cu\" signal)\n",
        1,
    );
    assert_ne!(four, FIXTURE);
    four
}

async fn add(path: &Path, args: Value, ctx: &Arc<ToolContext>) -> CallToolResult {
    call("add_rule_area", path, args, ctx).await
}

#[track_caller]
fn assert_refused(result: &CallToolResult, field: &str) {
    assert_kind(result, "invalid_argument");
    assert_eq!(body(result)["error"]["field"], field, "{}", body(result));
}

// ─── Closed board ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_closed_board_gains_the_area_and_keeps_every_other_byte() {
    for newline in ["\n", "\r\n"] {
        let content = FIXTURE.replace('\n', newline);
        let (_dir, path) = board(&content);
        let ctx = offline();
        let added = ok(add(&path, request(), &ctx).await);

        assert_eq!(added["already_present"], false);
        assert_eq!(added["source"], "file");
        assert!(added["fallback_reason"]["kind"].is_string());
        assert!(added["warning"].as_str().unwrap().contains("Reload"));
        assert!(added["note"].as_str().unwrap().contains("DRC"));

        let text = read(&path);
        assert_eq!(text.contains("\r\n"), newline == "\r\n");
        assert!(!text.replace("\r\n", "").contains('\r'));
        assert_eq!(
            text.matches('\n').count() == text.matches("\r\n").count(),
            newline == "\r\n",
            "one kind of line ending"
        );
        assert!(text.contains("(layers \"F.Cu\" \"B.Cu\")"), "stack order");
        for line in [
            "(tracks not_allowed)",
            "(vias not_allowed)",
            "(pads allowed)",
            "(copperpour allowed)",
            "(footprints allowed)",
        ] {
            assert!(text.contains(line), "{line}");
        }

        // What the other two tools make of it.
        let uuid = added["uuid"].as_str().unwrap().to_string();
        let listed = list(&path, &ctx).await;
        assert_eq!(listed["count"], 8);
        let area = zone(&listed, &uuid);
        assert_eq!(area["kind"], "rule_area");
        assert_eq!(area["name"], "a\"(zone b\\c");
        assert_eq!(area["layers"], json!(["F.Cu", "B.Cu"]));
        assert_eq!(area["disallowed"], json!(["tracks", "vias"]));
        assert_eq!(area["locked"], false);
        assert_eq!(
            area["outline_points_bbox"],
            json!({ "x_min": 140.0, "y_min": 102.5, "x_max": 150.0, "y_max": 110.0 })
        );
        let mut described = area.clone();
        described.as_object_mut().unwrap().remove("delete_blocked");
        assert_eq!(added["rule_area"], described);

        ok(delete(&path, &uuid, &area["revision"], &ctx).await);
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn the_same_area_is_not_added_twice() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    let first = ok(add(&path, request(), &ctx).await);
    let after = read(&path);

    let mut started_elsewhere = request();
    started_elsewhere["points"]
        .as_array_mut()
        .unwrap()
        .rotate_left(2);
    let mut reversed = request();
    reversed["points"].as_array_mut().unwrap().reverse();
    let mut closed = request();
    let start = closed["points"][0].clone();
    closed["points"].as_array_mut().unwrap().push(start);
    for args in [
        request(),
        started_elsewhere,
        reversed,
        closed,
        with("layers", json!(["F.Cu", "B.Cu"])),
        with("disallow", json!(["tracks", "vias"])),
    ] {
        let again = ok(add(&path, args, &ctx).await);
        assert_eq!(again["already_present"], true);
        assert_eq!(again["uuid"], first["uuid"]);
        assert_eq!(read(&path), after);
    }

    let mut moved = request();
    moved["points"][0]["x"] = json!(140.000001);
    for (count, args) in [
        (9, moved),
        (10, with("layers", json!(["F.Cu"]))),
        (11, with("disallow", json!(["vias"]))),
        (12, with("name", Value::Null)),
    ] {
        let other = ok(add(&path, args, &ctx).await);
        assert_eq!(other["already_present"], false);
        assert_eq!(list(&path, &ctx).await["count"], count);
    }
}

/// Areas KiCad or an older version wrote are recognised, and one that no
/// request can describe is in nobody's way.
#[tokio::test]
async fn areas_already_on_the_board_are_compared_by_meaning() {
    let ctx = offline();
    // Fixture area 08, in a locked group.
    let (_dir, path) = board(FIXTURE);
    let same = json!({
        "layers": ["F.Cu"], "disallow": ["tracks", "vias", "copper_pour"], "name": "in locked group",
        "points": [{"x":112,"y":128},{"x":120,"y":128},{"x":120,"y":136},{"x":112,"y":136}]
    });
    let result = ok(add(&path, same, &ctx).await);
    assert_eq!(result["already_present"], true);
    assert_eq!(result["uuid"], id(8));
    assert_eq!(read(&path), FIXTURE);

    let square = json!([{"x":0,"y":0},{"x":5,"y":0},{"x":5,"y":5}]);
    let old = |layers: &str, outline: &str| {
        format!("(kicad_pcb (version 20221018) (layers (0 \"F.Cu\" signal) (1 \"In1.Cu\" signal) (31 \"B.Cu\" signal)) (net 0 \"\")\n  (zone (net 0) (net_name \"\") (layers {layers}) (tstamp aa-1) (hatch edge 0.5) (keepout (tracks not_allowed) (vias allowed) (pads allowed) (copperpour allowed) (footprints allowed))\n    {outline}\n  )\n)\n")
    };
    let points = "(polygon (pts (xy 0 0) (xy 5 0) (xy 5 5)))";
    for (layers, asked) in [
        ("*.Cu", json!(["F.Cu", "In1.Cu", "B.Cu"])),
        ("F&B.Cu", json!(["F.Cu", "B.Cu"])),
    ] {
        let (_dir, path) = board(&old(layers, points));
        let args = json!({ "layers": asked, "points": square, "disallow": ["tracks"] });
        let result = ok(add(&path, args, &ctx).await);
        assert_eq!(result["uuid"], "aa-1", "{layers}");
        assert_eq!(result["already_present"], true);
    }
    // Another tool may repeat the first vertex to close the outline.
    let closed = "(polygon (pts (xy 0 0) (xy 5 0) (xy 5 5) (xy 0 0)))";
    let (_dir, path) = board(&old("F&B.Cu", closed));
    let args = json!({ "layers": ["F.Cu", "B.Cu"], "points": square, "disallow": ["tracks"] });
    assert_eq!(ok(add(&path, args, &ctx).await)["already_present"], true);
    for outline in [
        "(polygon (pts (arc (start 0 0) (mid 2 -1) (end 5 0)) (xy 5 5)))".to_string(),
        format!("{points} {points}"),
    ] {
        let (_dir, path) = board(&old("F&B.Cu", &outline));
        let args = json!({ "layers": ["F.Cu", "B.Cu"], "points": square, "disallow": ["tracks"] });
        let result = ok(add(&path, args, &ctx).await);
        assert_eq!(result["already_present"], false);
        let listed = list(&path, &ctx).await;
        assert_eq!(listed["count"], 2);
        assert_eq!(zone(&listed, "aa-1")["disallowed"], json!(["tracks"]));
    }
}

/// KiCad 7 and older name an item by `tstamp` and cannot read `uuid` in a zone.
#[tokio::test]
async fn an_older_format_gets_its_own_identity_token() {
    for (version, token) in [(20221018, "(tstamp "), (20240108, "(uuid ")] {
        let content = format!("(kicad_pcb (version {version}) (layers (0 \"F.Cu\" signal) (31 \"B.Cu\" signal)) (net 0 \"\"))");
        let (_dir, path) = board(&content);
        let added = ok(add(&path, request(), &offline()).await);
        let text = read(&path);
        let uuid = added["uuid"].as_str().unwrap();
        assert!(text.contains(&format!("{token}\"{uuid}\")")), "{text}");
    }
    let content = "(kicad_pcb (version 20171130) (layers (0 F.Cu signal) (31 B.Cu signal)))";
    let (_dir, path) = board(content);
    assert_refused(&add(&path, request(), &offline()).await, "board");
    assert_eq!(read(&path), content);
}

#[tokio::test]
async fn a_refill_is_needed_only_when_a_pour_shares_a_layer() {
    for (disallow, layers, needed) in [
        (json!(["copper_pour"]), json!(["F.Cu"]), true),
        (json!(["copper_pour"]), json!(["In1.Cu"]), false),
        (json!(["tracks", "vias"]), json!(["F.Cu"]), false),
    ] {
        let content = four_layers();
        let (_dir, path) = board(&content);
        let mut args = with("disallow", disallow);
        args["layers"] = layers;
        let added = ok(add(&path, args, &offline()).await);
        assert_eq!(added["refill_needed"], needed, "{added}");
        assert_eq!(
            added["note"].as_str().unwrap().contains("refill_zones"),
            needed
        );
    }
}

// ─── Refusals ────────────────────────────────────────────────────────────────

fn bad_requests() -> Vec<(Value, &'static str)> {
    let points = |points: Value| with("points", points);
    let mut bad = vec![
        (points(json!([{"x":0,"y":0},{"x":5,"y":0}])), "points"),
        // Two vertices that are one after rounding to a nanometre.
        (
            points(json!([{"x":0,"y":0},{"x":5,"y":0},{"x":5.0000001,"y":0}])),
            "points",
        ),
        (
            points(json!([{"x":0,"y":0},{"x":5,"y":0},{"x":9,"y":0}])),
            "points",
        ),
        (
            points(json!([{"x":0,"y":0},{"x":5,"y":5},{"x":5,"y":0},{"x":0,"y":5}])),
            "points",
        ),
        (
            points(json!([{"x":0,"y":0},{"x":5,"y":0},{"x":5}])),
            "points",
        ),
        (
            points(json!([{"x":0,"y":0},{"x":5,"y":0},{"x":5,"y":"5"}])),
            "points",
        ),
        (
            points(json!([{"x":0,"y":0},{"x":2147.5,"y":0},{"x":5,"y":5}])),
            "points",
        ),
        (with("layers", json!(["F.SilkS"])), "layers"),
        (with("layers", json!(["In1.Cu"])), "layers"),
        (with("layers", json!(["In7.Cu", "F.Cu"])), "layers"),
        (with("layers", json!(["*.Cu"])), "layers"),
        (with("disallow", json!(["zones"])), "disallow"),
        (with("disallow", json!(["copperpour"])), "disallow"),
        (with("name", json!(7)), "name"),
        (with("name", json!("two\nlines")), "name"),
    ];
    for field in ["layers", "disallow", "points"] {
        for value in [
            Value::Null,
            json!([]),
            json!("F.Cu"),
            json!([7]),
            json!([null]),
        ] {
            bad.push((with(field, value), field));
        }
    }
    bad.push((with("layers", json!(["F.Cu", "F.Cu"])), "layers"));
    bad.push((with("disallow", json!(["vias", "vias"])), "disallow"));
    bad
}

#[tokio::test]
async fn bad_requests_name_the_argument_and_change_nothing() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, Then::Adds);
    for ctx in [&offline(), &live.ctx] {
        for (args, field) in bad_requests() {
            let shown = args.to_string();
            let result = add(&path, args, ctx).await;
            assert!(result.is_error, "{shown}");
            assert_refused(&result, field);
        }
    }
    assert!(live.created.lock().unwrap().is_empty());
    assert_eq!(read(&path), FIXTURE);
}

/// KiCad reports a footprint only inside an area on its own outer layer.
#[tokio::test]
async fn footprints_need_an_outer_layer() {
    let content = "(kicad_pcb (version 20260206) (layers (0 \"F.Cu\" signal) (4 \"In1.Cu\" signal) (2 \"B.Cu\" signal)))";
    let (_dir, path) = board(content);
    let args = |layers: Value| {
        let mut args = with("disallow", json!(["footprints"]));
        args["layers"] = layers;
        args
    };
    let inner = add(&path, args(json!(["In1.Cu"])), &offline()).await;
    assert_refused(&inner, "disallow");
    assert_eq!(read(&path), content);
    ok(add(&path, args(json!(["In1.Cu", "B.Cu"])), &offline()).await);
}

#[tokio::test]
async fn only_a_board_file_is_written() {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("sheet.kicad_sch", FIXTURE),
        ("sheet.kicad_pcb", "(kicad_sch (version 1))"),
        ("empty.kicad_pcb", ""),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        assert_refused(&add(&path, request(), &offline()).await, "board");
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn a_kicad_lock_file_vetoes_the_file_edit() {
    let (_dir, path) = board(FIXTURE);
    std::fs::write(
        konnect_sexp::writer::kicad_editor_lock_path(&path).unwrap(),
        "{}",
    )
    .unwrap();
    let result = add(&path, request(), &offline()).await;
    assert_kind(&result, "unsafe_file_fallback");
    assert_eq!(read(&path), FIXTURE);
}

// ─── Live board ──────────────────────────────────────────────────────────────

/// What the fake KiCad does with `CreateItems` and the read after it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Then {
    Adds,
    AddsAndIsBusyTwice,
    /// The answer names no item, yet the area is there.
    AddsWithoutSayingSo,
    RefusesTheRequest,
    RejectsTheItem,
    IgnoresTheItem,
    SaysYesAndAddsNothing,
    AddsItWithoutTheViaFlag,
    AddsItTwice,
    AddsAndSendsNoText,
    AddsAndSendsAnotherText,
}

struct Live {
    created: Arc<Mutex<Vec<Zone>>>,
    ctx: Arc<ToolContext>,
    _server: MockIpcServer,
}

/// The zone as KiCad would save it, from nothing but the message it got.
fn saved_form(zone: &Zone, uuid: &str) -> String {
    let Some(Settings::RuleAreaSettings(keepout)) = &zone.settings else {
        panic!("not a rule area: {zone:?}");
    };
    let flag = |forbidden| if forbidden { "not_allowed" } else { "allowed" };
    let layers: Vec<String> = zone
        .layers
        .iter()
        .map(|layer| {
            let layer = BoardLayer::try_from(*layer).unwrap();
            format!("\"{}\"", layer_name(layer).unwrap())
        })
        .collect();
    let line = zone.outline.as_ref().unwrap().polygons[0].outline.as_ref();
    let points: Vec<String> = line
        .unwrap()
        .nodes
        .iter()
        .map(|node| match node.geometry.as_ref().unwrap() {
            kiapi::common::types::poly_line_node::Geometry::Point(at) => {
                format!("(xy {} {})", at.x_nm as f64 / 1e6, at.y_nm as f64 / 1e6)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    format!(
        "\t(zone\n\t\t(layers {})\n\t\t(uuid \"{uuid}\")\n\t\t(name {})\n\t\t(keepout (tracks {}) (vias {}) (pads {}) (copperpour {}) (footprints {}))\n\t\t(polygon (pts {}))\n\t)\n",
        layers.join(" "),
        konnect_sexp::quoted(&zone.name),
        flag(keepout.keepout_tracks),
        flag(keepout.keepout_vias),
        flag(keepout.keepout_pads),
        flag(keepout.keepout_copper),
        flag(keepout.keepout_footprints),
        points.join(" "),
    )
}

/// A KiCad holding `path` open with `text` as its unsaved state.
fn live(path: &Path, text: &str, then: Then) -> Live {
    let document = board_document(&path.to_string_lossy());
    let created = Arc::new(Mutex::new(Vec::new()));
    let log = created.clone();
    let held = Mutex::new(text.to_string());
    let busy = Mutex::new(0);
    let server = MockIpcServer::spawn("rule-areas", move |request| {
        let command = request.message.expect("a command");
        let mut created = log.lock().unwrap();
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
            "SaveDocumentToString" if then == Then::AddsAndSendsNoText && !created.is_empty() => {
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
            "CreateItems" => {
                let request =
                    kiapi::common::commands::CreateItems::decode(command.value.as_slice()).unwrap();
                assert_eq!(
                    request.header.unwrap().document.as_ref(),
                    Some(&document),
                    "the bound document"
                );
                let mut area = Zone::decode(request.items[0].value.as_slice()).unwrap();
                created.push(area.clone());
                if then == Then::AddsItWithoutTheViaFlag {
                    let Some(Settings::RuleAreaSettings(keepout)) = &mut area.settings else {
                        panic!("a rule area");
                    };
                    keepout.keepout_vias = false;
                }
                let copies = match then {
                    Then::RefusesTheRequest
                    | Then::RejectsTheItem
                    | Then::IgnoresTheItem
                    | Then::SaysYesAndAddsNothing => 0,
                    Then::AddsItTwice => 2,
                    _ => 1,
                };
                let mut text = held.lock().unwrap();
                for copy in 0..copies {
                    let at = text.rfind(')').unwrap();
                    text.insert_str(at, &saved_form(&area, &id(500 + copy)));
                }
                if then == Then::AddsAndSendsAnotherText {
                    *text = "(kicad_sch (version 1))".to_string();
                }
                if then == Then::AddsAndIsBusyTwice {
                    *busy.lock().unwrap() = 2;
                }
                let status = |code: kiapi::common::commands::ItemStatusCode| {
                    kiapi::common::commands::ItemCreationResult {
                        status: Some(kiapi::common::commands::ItemStatus {
                            code: code as i32,
                            error_message: "mock".to_string(),
                        }),
                        item: None,
                    }
                };
                if then == Then::RefusesTheRequest {
                    (ApiStatusCode::AsBadRequest, None)
                } else {
                    let results = match then {
                        Then::IgnoresTheItem | Then::AddsWithoutSayingSo => vec![],
                        Then::RejectsTheItem => vec![status(
                            kiapi::common::commands::ItemStatusCode::IscInvalidData,
                        )],
                        _ => vec![status(kiapi::common::commands::ItemStatusCode::IscOk)],
                    };
                    (
                        ApiStatusCode::AsOk,
                        Some(pack_any(
                            &kiapi::common::commands::CreateItemsResponse {
                                header: None,
                                status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                                created_items: results,
                            },
                            "kiapi.common.commands.CreateItemsResponse",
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
        created,
        ctx: Arc::new(ctx_talking_to(server.address().to_string())),
        _server: server,
    }
}

#[tokio::test]
async fn a_live_board_gets_the_area_in_kicad_and_the_file_is_left_alone() {
    for then in [
        Then::Adds,
        Then::AddsAndIsBusyTwice,
        Then::AddsWithoutSayingSo,
    ] {
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, FIXTURE, then);
        let added = ok(add(
            &path,
            with("disallow", json!(["pads", "footprints"])),
            &live.ctx,
        )
        .await);
        assert_eq!(added["source"], "ipc");
        assert_eq!(added["already_present"], false);
        assert_eq!(added["uuid"], id(500), "the UUID KiCad gave it");
        assert_eq!(
            added["rule_area"]["disallowed"],
            json!(["pads", "footprints"])
        );
        assert!(added["rule_area"]["revision"]
            .as_str()
            .unwrap()
            .starts_with("live:"));

        let again = ok(add(
            &path,
            with("disallow", json!(["pads", "footprints"])),
            &live.ctx,
        )
        .await);
        assert_eq!(again["already_present"], true);
        assert_eq!(again["uuid"], id(500));
        assert_eq!(live.created.lock().unwrap().len(), 1, "sent once");
        assert_eq!(read(&path), FIXTURE);
    }
}

/// The layers come from the board KiCad holds, not from the saved file.
#[tokio::test]
async fn a_live_board_s_own_layers_decide() {
    let four = four_layers();
    let inner = with("layers", json!(["In1.Cu"]));
    let (_dir, path) = board(FIXTURE);
    ok(add(&path, inner.clone(), &live(&path, &four, Then::Adds).ctx).await);
    let (_dir, path) = board(&four);
    let two = live(&path, FIXTURE, Then::Adds);
    assert_refused(&add(&path, inner, &two.ctx).await, "layers");
    assert!(two.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_area_kicad_refuses_is_reported_as_not_added() {
    for then in [
        Then::RefusesTheRequest,
        Then::RejectsTheItem,
        Then::IgnoresTheItem,
    ] {
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, FIXTURE, then);
        let result = add(&path, request(), &live.ctx).await;
        assert!(result.is_error);
        let text = body(&result).to_string();
        assert!(text.contains("was not modified"), "{then:?}: {text}");
        assert_eq!(live.created.lock().unwrap().len(), 1);
        assert_eq!(read(&path), FIXTURE);
    }
}

#[tokio::test]
async fn an_unproven_live_area_is_uncertain_and_named() {
    for (then, named) in [
        (Then::SaysYesAndAddsNothing, vec![]),
        (Then::AddsItWithoutTheViaFlag, vec![id(500)]),
        (Then::AddsItTwice, vec![id(500), id(501)]),
        (Then::AddsAndSendsNoText, vec![]),
        (Then::AddsAndSendsAnotherText, vec![]),
    ] {
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, FIXTURE, then);
        let result = add(&path, request(), &live.ctx).await;
        assert_kind(&result, "mutation_outcome_uncertain");
        let message = body(&result)["message"].as_str().unwrap().to_string();
        assert!(message.contains("list_zones"), "{message}");
        for uuid in named {
            assert!(message.contains(&uuid), "{then:?}: {message}");
        }
        assert_eq!(live.created.lock().unwrap().len(), 1);
        assert_eq!(read(&path), FIXTURE);
    }
}

// ─── Contract ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn every_advertised_kind_is_accepted_and_written() {
    let definition = definition("add_rule_area");
    assert_eq!(
        definition.board_access,
        BoardAccess::LivePreferredWithFallback
    );
    assert_eq!(
        definition.input_schema["required"],
        json!(["board", "layers", "points", "disallow"])
    );
    let advertised = &definition.input_schema["properties"]["disallow"]["items"]["enum"];
    assert_eq!(
        *advertised,
        json!(["tracks", "vias", "pads", "copper_pour", "footprints"])
    );
    assert_eq!(Forbidden::ALL.len(), 5);
    for (kind, token) in advertised.as_array().unwrap().iter().zip([
        "tracks",
        "vias",
        "pads",
        "copperpour",
        "footprints",
    ]) {
        let (_dir, path) = board(FIXTURE);
        let added = ok(add(&path, with("disallow", json!([kind])), &offline()).await);
        assert_eq!(added["rule_area"]["disallowed"], json!([kind]));
        let tree = konnect_sexp::parse_sexp(&read(&path)).unwrap();
        let zones = tree.find_all("zone");
        let keepout = zones.last().unwrap().find("keepout").unwrap();
        for other in ["tracks", "vias", "pads", "copperpour", "footprints"] {
            let expected = if other == token {
                "not_allowed"
            } else {
                "allowed"
            };
            assert_eq!(keepout.find_str(other), Some(expected), "{kind} {other}");
        }
    }
}
