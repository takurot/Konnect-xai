//! Closed-board readers and the file-mode `edit_component` (#134).
//!
//! Driven through served `tools/call`, so the advertised schema, the dispatch
//! gate and the response body are under test together. The saved board is
//! `saved_reads_kicad10.kicad_pcb`, re-serialized by pcbnew; the values below
//! are the `kicad-cli` oracles recorded in its README, restated as literals so
//! the tests hold the code to them rather than to its own readback.

use crate::mcp::handler::McpHandler;
use crate::mcp::protocol::CallToolResult;
use crate::test_support::MockIpcServer;
use crate::tools::ServerConfig;
use konnect_ipc::client::KiCadIpcClient;
use konnect_ipc::gen::kiapi;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// `kicad-cli pcb export pos` on the fixture, Y restored to board coordinates.
const SAVED_PARTS: [(&str, &str, f64, f64); 2] =
    [("R1", "10k", 100.0, 50.0), ("R2", "4.7k", 110.0, 50.0)];
/// `kicad-cli pcb export ipcd356` on the fixture.
const SAVED_NETS: [&str; 2] = ["SAVED_ONLY_A", "SAVED_ONLY_B"];

fn fixture_board(dir: &Path) -> PathBuf {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/saved_reads_kicad10.kicad_pcb");
    let board = dir.join("saved_reads_kicad10.kicad_pcb");
    std::fs::copy(&source, &board).expect("the fixture is committed beside the tests");
    board
}

struct Scene {
    _dir: tempfile::TempDir,
    board: PathBuf,
    _kicad: Option<MockIpcServer>,
    handler: McpHandler,
}

impl Scene {
    async fn build(kicad: impl FnOnce(&Path) -> Option<MockIpcServer>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let board = fixture_board(dir.path());
        let kicad = kicad(&board);
        let handler = McpHandler::new(ServerConfig {
            kicad_cli: String::new(),
            kicad_binary: String::new(),
            ipc_address: kicad.as_ref().map_or("", |k| k.address()).to_string(),
            project_dir: None,
            jlcpcb_db_path: None,
            auto_load_toolsets: true,
            eager_toolsets: true,
        })
        .await
        .expect("handler builds");
        Self {
            _dir: dir,
            board,
            _kicad: kicad,
            handler,
        }
    }

    /// No KiCad at all: the transport is never reached.
    async fn closed() -> Self {
        Self::build(|_| None).await
    }

    /// KiCad holds the board and lists one live-only footprint.
    async fn live() -> Self {
        Self::build(|board| Some(spawn_kicad_with_live_footprint(board))).await
    }

    async fn call(&self, tool: &str, mut arguments: Value) -> CallToolResult {
        arguments["board"] = json!(self.board.to_string_lossy());
        let response = self
            .handler
            .handle_message(json!({
                "jsonrpc": "2.0", "id": 134, "method": "tools/call",
                "params": { "name": tool, "arguments": arguments }
            }))
            .await
            .expect("tools/call receives a response");
        assert!(response.error.is_none(), "tool errors are MCP results");
        serde_json::from_value(response.result.expect("a result")).expect("an MCP result")
    }

    async fn body(&self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments).await;
        assert!(!result.is_error, "{tool}: {}", text(&result));
        serde_json::from_str(&text(&result)).unwrap()
    }

    fn saved(&self) -> String {
        std::fs::read_to_string(&self.board).unwrap()
    }
}

fn text(result: &CallToolResult) -> String {
    match result.content.first() {
        Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    }
}

fn error_kind(result: &CallToolResult) -> Option<String> {
    crate::mcp::error::extract_error_kind(result)
}

fn spawn_kicad_with_live_footprint(board: &Path) -> MockIpcServer {
    use prost::Message;
    let footprint = KiCadIpcClient::build_footprint_item(
        "Live:Only",
        "LIVE1",
        "live-value",
        &[],
        &[],
        &Default::default(),
        7.0,
        8.0,
        0.0,
        "F.Cu",
    )
    .unwrap();
    let track = konnect_ipc::builders::pack_any(
        &kiapi::board::types::Track {
            id: Some(kiapi::common::types::Kiid {
                value: "live-track".into(),
            }),
            start: Some(kiapi::common::types::Vector2 {
                x_nm: 1_000_000,
                y_nm: 2_000_000,
            }),
            end: Some(kiapi::common::types::Vector2 {
                x_nm: 3_000_000,
                y_nm: 2_000_000,
            }),
            width: Some(kiapi::common::types::Distance { value_nm: 150_000 }),
            layer: kiapi::board::types::BoardLayer::BlBCu as i32,
            net: Some(kiapi::board::types::Net {
                code: None,
                name: "LIVE_NET".into(),
            }),
            ..Default::default()
        },
        "kiapi.board.types.Track",
    );
    crate::tools::pcb_board::board_mock::spawn_kicad_holding_board(board, move |command| {
        if command.type_url.ends_with("GetNets") {
            let nets = ["", "LIVE_NET"]
                .iter()
                .enumerate()
                .map(|(code, name)| kiapi::board::types::Net {
                    code: Some(kiapi::board::types::NetCode { value: code as i32 }),
                    name: name.to_string(),
                })
                .collect();
            return Some(konnect_ipc::builders::pack_any(
                &kiapi::board::commands::NetsResponse { nets },
                "kiapi.board.commands.NetsResponse",
            ));
        }
        if !command.type_url.ends_with("GetItems") {
            return None;
        }
        let asked = kiapi::common::commands::GetItems::decode(command.value.as_slice()).unwrap();
        let wants =
            |kind: kiapi::common::types::KiCadObjectType| asked.types.contains(&(kind as i32));
        let mut items = Vec::new();
        if wants(kiapi::common::types::KiCadObjectType::KotPcbFootprint) {
            items.push(footprint.clone());
        }
        if wants(kiapi::common::types::KiCadObjectType::KotPcbTrace) {
            items.push(track.clone());
        }
        Some(konnect_ipc::builders::pack_any(
            &kiapi::common::commands::GetItemsResponse {
                status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                items,
                ..Default::default()
            },
            "kiapi.common.commands.GetItemsResponse",
        ))
    })
}

fn assert_saved_provenance(body: &Value) {
    assert_eq!(body["source"], json!("file"), "{body}");
    assert_eq!(body["source_evidence"]["board_state"], json!("saved_board"));
    assert_eq!(
        body["source_evidence"]["excludes_unsaved_editor_state"],
        json!(true)
    );
}

// ─── get_component_list ──────────────────────────────────────────────────────

#[tokio::test]
async fn component_list_reads_the_saved_board_when_no_kicad_answers() {
    let scene = Scene::closed().await;
    let body = scene.body("get_component_list", json!({})).await;
    assert_saved_provenance(&body);
    assert_eq!(body["count"], json!(2));
    for (component, (reference, value, x, y)) in body["components"]
        .as_array()
        .unwrap()
        .iter()
        .zip(SAVED_PARTS)
    {
        assert_eq!(component["reference"], json!(reference));
        assert_eq!(component["value"], json!(value));
        assert_eq!(component["footprint"], json!("Resistor_SMD:R_0402"));
        assert_eq!(component["x"], json!(x));
        assert_eq!(component["y"], json!(y));
        assert_eq!(component["rotation"], json!(0.0));
        assert_eq!(component["layer"], json!("F.Cu"));
    }
}

#[tokio::test]
async fn component_list_refuses_live_mode_without_kicad() {
    let scene = Scene::closed().await;
    let result = scene
        .call("get_component_list", json!({ "board_source": "live" }))
        .await;
    assert!(result.is_error, "{}", text(&result));
}

#[tokio::test]
async fn component_list_prefers_the_board_kicad_holds() {
    let scene = Scene::live().await;
    let body = scene.body("get_component_list", json!({})).await;
    assert_eq!(body["source"], json!("ipc"), "{body}");
    assert_eq!(body["source_evidence"]["board_state"], json!("ipc"));
    assert_eq!(body["count"], json!(1));
    assert_eq!(body["components"][0]["reference"], json!("LIVE1"));
    assert_eq!(body["components"][0]["value"], json!("live-value"));

    let saved = scene
        .body("get_component_list", json!({ "board_source": "saved" }))
        .await;
    assert_saved_provenance(&saved);
    assert_eq!(saved["count"], json!(2));
}

// ─── find_component ──────────────────────────────────────────────────────────

#[tokio::test]
async fn find_component_reads_the_saved_board() {
    let scene = Scene::closed().await;
    let body = scene
        .body("find_component", json!({ "reference": "R2" }))
        .await;
    assert_saved_provenance(&body);
    assert_eq!(body["reference"], json!("R2"));
    assert_eq!(body["value"], json!("4.7k"));
    assert_eq!(body["x"], json!(110.0));
    assert_eq!(body["y"], json!(50.0));
    assert_eq!(body["layer"], json!("F.Cu"));

    let missing = scene
        .call("find_component", json!({ "reference": "R9" }))
        .await;
    assert!(missing.is_error);
    assert!(text(&missing).contains("R9"), "{}", text(&missing));
}

#[tokio::test]
async fn find_component_uses_the_live_board_when_kicad_holds_it() {
    let scene = Scene::live().await;
    let body = scene
        .body("find_component", json!({ "reference": "LIVE1" }))
        .await;
    assert_eq!(body["source"], json!("ipc"));
    assert_eq!(body["x"], json!(7.0));
    // R1 is only in the saved file; the live board is what KiCad holds.
    let result = scene
        .call("find_component", json!({ "reference": "R1" }))
        .await;
    assert!(result.is_error, "{}", text(&result));
}

// ─── query_traces ────────────────────────────────────────────────────────────

#[tokio::test]
async fn query_traces_reads_saved_segments_and_filters_them() {
    let scene = Scene::closed().await;
    let all = scene.body("query_traces", json!({})).await;
    assert_saved_provenance(&all);
    assert_eq!(all["count"], json!(3), "the via is not a trace: {all}");

    let net_a = scene
        .body("query_traces", json!({ "net_name": "SAVED_ONLY_A" }))
        .await;
    assert_eq!(net_a["count"], json!(2));

    let back = scene.body("query_traces", json!({ "layer": "B.Cu" })).await;
    assert_eq!(back["count"], json!(1));
    let trace = &back["traces"][0];
    assert_eq!(trace["uuid"], json!("44444444-4444-4444-8444-444444444442"));
    assert_eq!(trace["net"], json!("SAVED_ONLY_A"));
    assert_eq!(trace["width"], json!(0.4));
    assert_eq!(
        (&trace["x1"], &trace["y1"], &trace["x2"], &trace["y2"]),
        (&json!(99.49), &json!(60.0), &json!(110.51), &json!(60.0))
    );

    let none = scene
        .body(
            "query_traces",
            json!({ "net_name": "SAVED_ONLY_B", "layer": "B.Cu" }),
        )
        .await;
    assert_eq!(none["count"], json!(0));
}

// ─── get_nets_list ───────────────────────────────────────────────────────────

#[tokio::test]
async fn nets_list_reads_the_saved_nets() {
    let scene = Scene::closed().await;
    let body = scene.body("get_nets_list", json!({})).await;
    assert_saved_provenance(&body);
    let names: Vec<&str> = body["nets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|net| net["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, SAVED_NETS);
    // KiCad 10 files carry no net numbers; unknown is null, never 0.
    assert!(body["nets"]
        .as_array()
        .unwrap()
        .iter()
        .all(|net| net["netcode"].is_null()));
}

// ─── edit_component on a closed board ────────────────────────────────────────

#[tokio::test]
async fn edit_component_changes_only_the_saved_value_token() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    let body = scene
        .body(
            "edit_component",
            json!({ "reference": "R1", "value": "22k" }),
        )
        .await;
    assert_eq!(body["source"], json!("file"), "{body}");
    assert_eq!(body["reference"], json!("R1"));
    assert_eq!(body["value"], json!("22k"));
    assert_eq!(body["changed"], json!(true));
    assert_eq!(body["footprint"], json!("Resistor_SMD:R_0402"));

    let after = scene.saved();
    assert_eq!(
        after,
        before.replacen(
            "(property \"Value\" \"10k\"",
            "(property \"Value\" \"22k\"",
            1
        ),
        "only the Value token may change"
    );
    let listed = scene.body("get_component_list", json!({})).await;
    assert_eq!(listed["components"][0]["value"], json!("22k"));
    assert_eq!(listed["components"][1]["value"], json!("4.7k"));
}

#[tokio::test]
async fn edit_component_twice_writes_once() {
    let scene = Scene::closed().await;
    scene
        .body(
            "edit_component",
            json!({ "reference": "R2", "value": "1k" }),
        )
        .await;
    let once = std::fs::metadata(&scene.board).unwrap().modified().unwrap();
    let written = scene.saved();
    let again = scene
        .body(
            "edit_component",
            json!({ "reference": "R2", "value": "1k" }),
        )
        .await;
    assert_eq!(again["changed"], json!(false));
    assert_eq!(scene.saved(), written);
    assert_eq!(
        std::fs::metadata(&scene.board).unwrap().modified().unwrap(),
        once
    );
}

#[tokio::test]
async fn edit_component_keeps_quotes_and_backslashes() {
    let scene = Scene::closed().await;
    let value = r#"10k "1%" a\b"#;
    let body = scene
        .body(
            "edit_component",
            json!({ "reference": "R1", "value": value }),
        )
        .await;
    assert_eq!(body["value"], json!(value));
    let found = scene
        .body("find_component", json!({ "reference": "R1" }))
        .await;
    assert_eq!(found["value"], json!(value));
}

#[tokio::test]
async fn edit_component_refuses_bad_requests_without_writing() {
    let scene = Scene::closed().await;
    let before = scene.saved();

    let unknown = scene
        .call(
            "edit_component",
            json!({ "reference": "R9", "value": "1k" }),
        )
        .await;
    assert!(unknown.is_error);
    assert_eq!(error_kind(&unknown).as_deref(), Some("invalid_argument"));

    // Rejected by the advertised schema before the handler runs.
    let typed = scene
        .call("edit_component", json!({ "reference": "R1", "value": 5 }))
        .await;
    assert!(typed.is_error);
    assert_eq!(error_kind(&typed).as_deref(), Some("invalid_argument"));

    assert_eq!(scene.saved(), before);
}

#[tokio::test]
async fn edit_component_without_a_value_reports_the_saved_footprint() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    let body = scene
        .body("edit_component", json!({ "reference": "R2" }))
        .await;
    assert_eq!(body["value"], json!("4.7k"));
    assert_eq!(body["changed"], json!(false));
    assert_eq!(body["source"], json!("file"));
    assert_eq!(scene.saved(), before);
}

// ─── Live answers for the routing readers ────────────────────────────────────

#[tokio::test]
async fn routing_readers_prefer_the_board_kicad_holds() {
    let scene = Scene::live().await;
    let traces = scene.body("query_traces", json!({})).await;
    assert_eq!(traces["source"], json!("ipc"), "{traces}");
    assert_eq!(traces["count"], json!(1));
    assert_eq!(traces["traces"][0]["uuid"], json!("live-track"));
    assert_eq!(traces["traces"][0]["layer"], json!("B.Cu"));

    let nets = scene.body("get_nets_list", json!({})).await;
    assert_eq!(nets["source"], json!("ipc"), "{nets}");
    // The unconnected pseudo-net is left out on both paths.
    assert_eq!(nets["nets"], json!([{ "name": "LIVE_NET", "netcode": 1 }]));

    let saved = scene
        .body("get_nets_list", json!({ "board_source": "saved" }))
        .await;
    assert_saved_provenance(&saved);
    assert_eq!(saved["count"], json!(2));
}

// ─── edit_component refusals around the write gate ──────────────────────────

#[tokio::test]
async fn edit_component_refuses_a_control_character_value() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    let result = scene
        .call(
            "edit_component",
            json!({ "reference": "R1", "value": "1k\n2k" }),
        )
        .await;
    assert!(result.is_error);
    assert_eq!(error_kind(&result).as_deref(), Some("invalid_argument"));
    assert_eq!(scene.saved(), before);
}

#[tokio::test]
async fn edit_component_refuses_the_file_while_an_editor_lock_is_present() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    let lock = konnect_sexp::writer::kicad_editor_lock_path(&scene.board).unwrap();
    std::fs::write(&lock, "{}").unwrap();
    let result = scene
        .call(
            "edit_component",
            json!({ "reference": "R1", "value": "1k" }),
        )
        .await;
    assert!(result.is_error, "{}", text(&result));
    assert_eq!(scene.saved(), before);
}

// ─── Handler-level guards ───────────────────────────────────────────────────

fn duplicate_r1(board: &str) -> String {
    let start = board.find("\t(footprint").unwrap();
    let end = start + board[start..].find("\n\t(footprint").unwrap() + 1;
    let block = &board[start..end];
    board.replacen(block, &format!("{block}{block}"), 1)
}

#[tokio::test]
async fn duplicate_references_are_refused_by_find_and_edit() {
    let scene = Scene::closed().await;
    std::fs::write(&scene.board, duplicate_r1(&scene.saved())).unwrap();
    let before = scene.saved();
    for (tool, args) in [
        ("find_component", json!({ "reference": "R1" })),
        (
            "edit_component",
            json!({ "reference": "R1", "value": "1k" }),
        ),
    ] {
        let result = scene.call(tool, args).await;
        assert!(result.is_error, "{tool}: {}", text(&result));
        assert_eq!(
            error_kind(&result).as_deref(),
            Some("invalid_argument"),
            "{tool}"
        );
    }
    assert_eq!(scene.saved(), before);
}

#[tokio::test]
async fn a_footprint_without_a_value_field_is_refused_without_writing() {
    let scene = Scene::closed().await;
    let saved = scene.saved();
    let start = saved.find("\t\t(property \"Value\" \"10k\"").unwrap();
    let end = start + saved[start..].find("\n\t\t(property").unwrap() + 1;
    std::fs::write(
        &scene.board,
        format!("{}{}", &saved[..start], &saved[end..]),
    )
    .unwrap();
    let before = scene.saved();
    let listed = scene.body("get_component_list", json!({})).await;
    assert!(listed["components"][0]["value"].is_null(), "{listed}");
    let result = scene
        .call(
            "edit_component",
            json!({ "reference": "R1", "value": "1k" }),
        )
        .await;
    assert!(result.is_error);
    assert!(
        text(&result).contains("no Value field"),
        "{}",
        text(&result)
    );
    assert_eq!(scene.saved(), before);
}

#[test]
fn trace_filters_of_the_wrong_type_are_invalid_arguments() {
    for (field, value) in [("net_name", json!(3)), ("layer", json!(["F.Cu"]))] {
        let mut args = json!({ "board": "b.kicad_pcb" });
        args[field] = value;
        let refusal = crate::tools::pcb_routing::trace_filters(&args).unwrap_err();
        assert_eq!(error_kind(&refusal).as_deref(), Some("invalid_argument"));
    }
    let (net, layer) =
        crate::tools::pcb_routing::trace_filters(&json!({ "net_name": "A", "layer": null }))
            .unwrap();
    assert_eq!((net.as_deref(), layer), (Some("A"), None));
}

// ─── edit_component `locked` on a closed board ──────────────────────────────

const R1_NAME: &str = "(footprint \"Resistor_SMD:R_0402\"";

/// The board with `clause` right after the library name of R1.
fn with_r1_clause(board: &str, clause: &str) -> String {
    board.replacen(R1_NAME, &format!("{R1_NAME}{clause}"), 1)
}

async fn set_lock(scene: &Scene, reference: &str, locked: bool) -> Value {
    scene
        .body(
            "edit_component",
            json!({ "reference": reference, "locked": locked }),
        )
        .await
}

#[tokio::test]
async fn a_lock_adds_one_clause_and_an_unlock_gives_back_the_bytes() {
    for eol in ["\n", "\r\n"] {
        let scene = Scene::closed().await;
        let before = scene.saved().replace("\r\n", "\n").replace('\n', eol);
        std::fs::write(&scene.board, &before).unwrap();

        let body = set_lock(&scene, "R1", true).await;
        assert_eq!(body["source"], json!("file"), "{body}");
        assert_eq!(
            (&body["reference"], &body["locked"], &body["changed"]),
            (&json!("R1"), &json!(true), &json!(true))
        );
        assert!(body["warning"].is_string() && !body["fallback_reason"].is_null());
        assert_eq!(
            scene.saved(),
            with_r1_clause(&before, &format!("{eol}\t\t(locked yes)"))
        );

        let body = set_lock(&scene, "R1", false).await;
        assert_eq!(
            (&body["locked"], &body["changed"]),
            (&json!(false), &json!(true))
        );
        assert_eq!(scene.saved(), before);
    }
}

#[tokio::test]
async fn a_repeated_lock_or_unlock_writes_nothing() {
    let scene = Scene::closed().await;
    for locked in [false, true] {
        set_lock(&scene, "R2", locked).await;
        let once = std::fs::metadata(&scene.board).unwrap().modified().unwrap();
        let again = set_lock(&scene, "R2", locked).await;
        assert_eq!(
            (&again["locked"], &again["changed"]),
            (&json!(locked), &json!(false))
        );
        assert_eq!(
            std::fs::metadata(&scene.board).unwrap().modified().unwrap(),
            once
        );
    }
}

#[tokio::test]
async fn the_footprint_readers_report_the_saved_lock() {
    let scene = Scene::closed().await;
    set_lock(&scene, "R2", true).await;
    let listed = scene.body("get_component_list", json!({})).await;
    assert_eq!(listed["components"][0]["locked"], json!(false), "{listed}");
    assert_eq!(listed["components"][1]["locked"], json!(true), "{listed}");
    for tool in ["find_component", "edit_component"] {
        let found = scene.body(tool, json!({ "reference": "R2" })).await;
        assert_eq!(found["locked"], json!(true), "{tool}: {found}");
    }
}

/// Every lock form `kicad-cli pcb upgrade` 10.0.8 reads as locked.
#[tokio::test]
async fn an_unlock_removes_every_form_of_the_lock() {
    let scene = Scene::closed().await;
    let unlocked = scene.saved();
    for form in [
        "\n\t\t(locked yes)",
        " locked",
        "\n\t\t(locked)",
        "\n\t\t(locked true)",
        " locked\n\t\t(locked yes)",
    ] {
        std::fs::write(&scene.board, with_r1_clause(&unlocked, form)).unwrap();
        let body = set_lock(&scene, "R1", false).await;
        assert_eq!(body["changed"], json!(true), "{form}: {body}");
        assert_eq!(scene.saved(), unlocked, "{form}");
    }
}

#[tokio::test]
async fn a_lock_replaces_an_explicit_unlock() {
    let scene = Scene::closed().await;
    let plain = scene.saved();
    std::fs::write(&scene.board, with_r1_clause(&plain, "\n\t\t(locked no)")).unwrap();
    set_lock(&scene, "R1", true).await;
    assert_eq!(scene.saved(), with_r1_clause(&plain, "\n\t\t(locked yes)"));
}

/// Footprint locks became `(locked yes)` in format 20231212.
#[tokio::test]
async fn a_lock_takes_the_form_of_the_board_format() {
    for (version, clause) in [
        ("20221018", " locked"),
        ("20231014", " locked"),
        ("20231212", "\n\t\t(locked yes)"),
    ] {
        let scene = Scene::closed().await;
        let saved = scene.saved();
        let start = saved.find("(version ").unwrap() + "(version ".len();
        let end = start + saved[start..].find(')').unwrap();
        let board = format!("{}{version}{}", &saved[..start], &saved[end..]);
        std::fs::write(&scene.board, &board).unwrap();
        set_lock(&scene, "R1", true).await;
        assert_eq!(scene.saved(), with_r1_clause(&board, clause), "{version}");
    }
}

/// The word `locked` in a name, a property or a child is not the footprint's lock.
#[tokio::test]
async fn only_the_footprints_own_lock_is_touched() {
    let scene = Scene::closed().await;
    let name = "(footprint \"Lib:a (locked yes) locked\"";
    let board = scene.saved().replacen(R1_NAME, name, 1).replacen(
        "(property \"Value\" \"10k\"",
        "(property \"Value\" \"locked\" (locked yes)",
        1,
    );
    assert_ne!(board, scene.saved());
    std::fs::write(&scene.board, &board).unwrap();

    let same = set_lock(&scene, "R1", false).await;
    assert_eq!(same["changed"], json!(false), "{same}");
    set_lock(&scene, "R1", true).await;
    assert_eq!(
        scene.saved(),
        board.replacen(name, &format!("{name}\n\t\t(locked yes)"), 1)
    );
    set_lock(&scene, "R1", false).await;
    assert_eq!(scene.saved(), board);
}

#[tokio::test]
async fn bad_lock_requests_are_refused_without_writing() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    for (arguments, field) in [
        (json!({ "reference": "R1", "locked": "yes" }), "locked"),
        (
            json!({ "reference": "R1", "locked": true, "value": "1k" }),
            "locked",
        ),
        (json!({ "reference": "R9", "locked": true }), "R9"),
    ] {
        let result = scene.call("edit_component", arguments.clone()).await;
        assert!(result.is_error, "{arguments}: {}", text(&result));
        assert_eq!(
            error_kind(&result).as_deref(),
            Some("invalid_argument"),
            "{arguments}"
        );
        assert!(text(&result).contains(field), "{}", text(&result));
        assert_eq!(scene.saved(), before);
    }

    std::fs::write(&scene.board, duplicate_r1(&before)).unwrap();
    let doubled = scene.saved();
    let result = scene
        .call(
            "edit_component",
            json!({ "reference": "R1", "locked": true }),
        )
        .await;
    assert_eq!(error_kind(&result).as_deref(), Some("invalid_argument"));
    assert_eq!(scene.saved(), doubled);
}

#[tokio::test]
async fn a_lock_is_refused_while_an_editor_lock_file_is_present() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    let lock = konnect_sexp::writer::kicad_editor_lock_path(&scene.board).unwrap();
    std::fs::write(&lock, "{}").unwrap();
    let result = scene
        .call(
            "edit_component",
            json!({ "reference": "R1", "locked": true }),
        )
        .await;
    assert_eq!(
        error_kind(&result).as_deref(),
        Some("unsafe_file_fallback"),
        "{}",
        text(&result)
    );
    assert_eq!(scene.saved(), before);
}

#[path = "pad_net_tests.rs"]
mod pad_net;
