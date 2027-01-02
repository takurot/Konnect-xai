//! Full MCP-tool regression against a running KiCad PCB Editor.
//!
//! The workflow opens a disposable board under Xvfb and supplies its socket.
//! This test intentionally crosses every layer: JSON-RPC stdio, tool routing,
//! platform footprint-library discovery, `.kicad_mod` preparation, and live IPC.

use konnect_ipc::client::KiCadIpcClient;
use konnect_ipc::gen::kiapi;
use konnect_sexp::{parse_sexp, SexpNode};
use prost::Message;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

struct McpProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    _state: tempfile::TempDir,
    next_id: u64,
}

impl McpProcess {
    fn spawn(socket: &str) -> Self {
        let state = tempfile::tempdir().unwrap();
        let config_path = state.path().join("server.json");
        let kicad_cli = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".to_string());
        std::fs::write(
            &config_path,
            serde_json::to_vec(&json!({"ipc_address": socket, "kicad_cli": kicad_cli})).unwrap(),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_konnect"))
            .arg("--config")
            .arg(config_path)
            .env("KONNECT_STATE_DIR", state.path().join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to start Konnect MCP server");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut process = Self {
            child,
            stdin,
            stdout,
            _state: state,
            next_id: 1,
        };
        process.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "live-kicad-tools", "version": "0"}
            }),
        );
        process
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .unwrap();
        self.stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "Konnect exited before replying"
            );
            let response: Value = serde_json::from_str(line.trim()).unwrap();
            if response["id"] == id {
                return response;
            }
        }
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &response["result"];
        assert_ne!(
            result["isError"], true,
            "tool {name} failed: {}",
            result["content"][0]["text"]
        );
        result.clone()
    }
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn footprint<'a>(tree: &'a SexpNode, reference: &str) -> &'a SexpNode {
    tree.find_all("footprint")
        .into_iter()
        .find(|node| {
            node.find_all("property").into_iter().any(|property| {
                property.get(1).and_then(SexpNode::as_str) == Some("Reference")
                    && property.get(2).and_then(SexpNode::as_str) == Some(reference)
            })
        })
        .unwrap_or_else(|| panic!("placed footprint {reference} is missing from saved board"))
}

fn live_footprint(
    ipc: &KiCadIpcClient,
    board: &std::path::Path,
    reference: &str,
) -> kiapi::board::types::FootprintInstance {
    let document = ipc.find_open_board(board).unwrap();
    ipc.get_items_in(
        document,
        kiapi::common::types::KiCadObjectType::KotPcbFootprint,
    )
    .unwrap()
    .into_iter()
    .filter_map(|item| kiapi::board::types::FootprintInstance::decode(item.value.as_slice()).ok())
    .find(|footprint| {
        footprint
            .reference_field
            .as_ref()
            .and_then(|field| field.text.as_ref())
            .and_then(|text| text.text.as_ref())
            .map(|text| text.text.as_str())
            == Some(reference)
    })
    .unwrap_or_else(|| panic!("live footprint {reference} is missing"))
}

fn footprint_pad_size(
    footprint: &kiapi::board::types::FootprintInstance,
    number: &str,
) -> (i64, i64) {
    footprint
        .definition
        .as_ref()
        .unwrap()
        .items
        .iter()
        .filter(|item| item.type_url.ends_with("kiapi.board.types.Pad"))
        .filter_map(|item| kiapi::board::types::Pad::decode(item.value.as_slice()).ok())
        .find(|pad| pad.number == number)
        .and_then(|pad| pad.pad_stack)
        .and_then(|stack| stack.copper_layers.into_iter().next())
        .and_then(|layer| layer.size)
        .map(|size| (size.x_nm, size.y_nm))
        .unwrap_or_else(|| panic!("pad {number} is missing its copper size"))
}

fn footprint_models(
    footprint: &kiapi::board::types::FootprintInstance,
) -> Vec<kiapi::board::types::Footprint3DModel> {
    footprint
        .definition
        .as_ref()
        .unwrap()
        .items
        .iter()
        .filter(|item| {
            item.type_url
                .ends_with("kiapi.board.types.Footprint3DModel")
        })
        .map(|item| kiapi::board::types::Footprint3DModel::decode(item.value.as_slice()).unwrap())
        .collect()
}

fn footprint_text_stroke_widths(footprint: &kiapi::board::types::FootprintInstance) -> Vec<i64> {
    footprint
        .definition
        .as_ref()
        .unwrap()
        .items
        .iter()
        .filter(|item| item.type_url.ends_with("kiapi.board.types.BoardText"))
        .map(|item| kiapi::board::types::BoardText::decode(item.value.as_slice()).unwrap())
        .filter_map(|text| {
            text.text
                .and_then(|text| text.attributes)
                .and_then(|attributes| attributes.stroke_width)
                .map(|width| width.value_nm)
        })
        .collect()
}

#[test]
#[ignore = "requires a running KiCad GUI, API socket, and standard footprint libraries"]
fn place_component_loads_real_library_geometry() {
    let board = std::env::var("KONNECT_LIVE_KICAD_BOARD")
        .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board");
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let lib_id = std::env::var("KONNECT_LIVE_KICAD_FOOTPRINT")
        .unwrap_or_else(|_| "Resistor_SMD:R_0402_1005Metric".into());
    let reference =
        std::env::var("KONNECT_LIVE_KICAD_PLACE_REFERENCE").unwrap_or_else(|_| "R900".into());

    let ipc = KiCadIpcClient::new(&socket);
    let ready = (0..100).any(|_| {
        if ipc.ping().unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
        false
    });
    assert!(ready, "KiCad IPC socket never became ready");

    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_components"}));
    let placed = mcp.tool(
        "place_component",
        json!({
            "board": board,
            "footprint": lib_id,
            "reference": reference,
            "x": 42.0,
            "y": 37.0,
            "rotation": 90.0,
            "layer": "F.Cu"
        }),
    );
    let body: Value = serde_json::from_str(placed["content"][0]["text"].as_str().unwrap())
        .expect("place_component did not return JSON");
    assert_eq!(body["placed"], reference);
    assert_eq!(body["footprint"], lib_id);

    let wrong_board = std::path::Path::new(&board)
        .with_file_name("not-the-active-board.kicad_pcb")
        .to_string_lossy()
        .into_owned();
    let rejected = mcp.request(
        "tools/call",
        json!({
            "name": "move_component",
            "arguments": {
                "board": wrong_board,
                "reference": reference,
                "x": 99.0,
                "y": 99.0
            }
        }),
    );
    assert_eq!(
        rejected["result"]["isError"], true,
        "wrong-board mutation was not rejected: {rejected}"
    );

    let edited = mcp.tool(
        "edit_component",
        json!({"board": board, "reference": reference, "value": "10k"}),
    );
    let edited: Value = serde_json::from_str(edited["content"][0]["text"].as_str().unwrap())
        .expect("edit_component did not return JSON");
    assert_eq!(edited["value"], "10k");

    let array = mcp.tool(
        "place_component_array",
        json!({
            "board": board,
            "footprint": lib_id,
            "start_x": 30.0,
            "start_y": 50.0,
            "count_x": 2,
            "count_y": 1,
            "spacing_x": 5.0,
            "ref_prefix": "R",
            "ref_start": 910
        }),
    );
    let array: Value = serde_json::from_str(array["content"][0]["text"].as_str().unwrap())
        .expect("place_component_array did not return JSON");
    assert_eq!(array["placed_count"], 2);

    let aligned = mcp.tool(
        "align_components",
        json!({
            "board": board,
            "references": ["R910", "R911"],
            "axis": "y",
            "value": 55.0
        }),
    );
    let aligned: Value = serde_json::from_str(aligned["content"][0]["text"].as_str().unwrap())
        .expect("align_components did not return JSON");
    assert_eq!(aligned["aligned_count"], 2);

    KiCadIpcClient::new(&socket)
        .save_board()
        .expect("failed to save board after placement");
    let tree = parse_sexp(&std::fs::read_to_string(&board).unwrap()).unwrap();
    let placed = footprint(&tree, &reference);
    assert!(
        placed.find_all("pad").len() >= 2,
        "placed library footprint lost its pads"
    );
    assert!(placed.find_all("property").into_iter().any(|property| {
        property.get(1).and_then(SexpNode::as_str) == Some("Value")
            && property.get(2).and_then(SexpNode::as_str) == Some("10k")
    }));
    let at = placed
        .find("at")
        .expect("placed footprint has no board position");
    assert!((at.get_f64(1).unwrap() - 42.0).abs() < 1e-6);
    assert!((at.get_f64(2).unwrap() - 37.0).abs() < 1e-6);
    assert!((at.get_f64(3).unwrap() - 90.0).abs() < 1e-6);

    for array_reference in ["R910", "R911"] {
        let array_footprint = footprint(&tree, array_reference);
        let at = array_footprint
            .find("at")
            .expect("array footprint has no board position");
        assert!((at.get_f64(2).unwrap() - 55.0).abs() < 1e-6);
    }
}

/// Issue #30 P2: a pad's copper offset through `place_component`, KiCad's live
/// readback and a KiCad save. `KONNECT_LIVE_KICAD_BOARD` is the open board; the
/// test writes its library and library table next to it.
#[test]
#[ignore = "requires a running KiCad GUI, API socket, and a disposable open board"]
fn a_drill_offset_survives_live_placement_and_a_kicad_save() {
    let board = std::env::var("KONNECT_LIVE_KICAD_BOARD")
        .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board");
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let project = std::path::Path::new(&board).parent().unwrap();
    let library = project.join("Live.pretty");
    std::fs::write(
        project.join("fp-lib-table"),
        r#"(fp_lib_table (version 7)
  (lib (name "Live") (type "KiCad") (uri "${KIPRJMOD}/Live.pretty") (options "") (descr "")))
"#,
    )
    .unwrap();

    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "library"}));
    mcp.tool("load_toolset", json!({"name": "pcb_components"}));
    mcp.tool(
        "create_footprint",
        json!({
            "output": library.join("Slot.kicad_mod"), "name": "Slot", "overwrite": true,
            "pads": [{
                "number": "1", "type": "thru_hole", "shape": "oval",
                "x": 1, "y": 2, "width": 1.4, "height": 2.4,
                "drill": {"shape": "oval", "width": 0.6, "height": 1.2, "offset": {"x": 0.1, "y": -0.2}}
            }]
        }),
    );
    let body = |result: Value| -> Value {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let placed = body(mcp.tool(
        "place_component",
        json!({"board": board, "footprint": "Live:Slot", "reference": "J930", "x": 42.0, "y": 37.0, "rotation": 30.0}),
    ));
    assert_eq!(placed["source"], "ipc", "{placed}");

    let pads = body(mcp.tool(
        "get_component_pads",
        json!({"board": board, "reference": "J930"}),
    ));
    assert_eq!(pads["source"], "ipc", "{pads}");
    assert_eq!(
        pads["pads"][0]["copper_layers"][0]["offset"],
        json!({"x": 0.1, "y": -0.2}),
        "{pads}"
    );

    KiCadIpcClient::new(&socket)
        .save_board()
        .expect("failed to save board after placement");
    let tree = parse_sexp(&std::fs::read_to_string(&board).unwrap()).unwrap();
    let drill = footprint(&tree, "J930")
        .find("pad")
        .and_then(|pad| pad.find("drill"))
        .expect("the saved pad has no drill");
    assert_eq!(drill.get(1).and_then(SexpNode::as_str), Some("oval"));
    let offset = drill.find("offset").expect("the saved drill has no offset");
    assert_eq!(
        (offset.get_f64(1), offset.get_f64(2)),
        (Some(0.1), Some(-0.2))
    );
}

/// Issue #462 through the public MCP boundary and a real KiCad PCB Editor.
///
/// This proves more than a successful tool response: the tool must select IPC,
/// KiCad must expose the new footprint through live readback, and a KiCad save
/// must persist the exact shipped library id and NPTH drill geometry.
#[test]
#[ignore = "requires a running KiCad GUI, API socket, disposable open board, and standard footprint libraries"]
fn add_mounting_hole_round_trips_through_live_kicad() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let reference =
        std::env::var("KONNECT_LIVE_KICAD_HOLE_REFERENCE").unwrap_or_else(|_| "H900".to_string());
    let expected_lib_id = "MountingHole:MountingHole_3.2mm_M3";

    let ipc = KiCadIpcClient::new(&socket);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match ipc.find_open_board(&board) {
            Ok(_) => break,
            Err(error)
                if error.to_string().contains("AS_NOT_READY")
                    && std::time::Instant::now() < deadline => {}
            Err(error) => panic!("KiCad did not open the disposable board: {error:#}"),
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_board"}));
    let result = mcp.tool(
        "add_mounting_hole",
        json!({
            "board": board,
            "x": 42.0,
            "y": 37.0,
            "drill_diameter": 3.2,
            "reference": reference
        }),
    );
    let body: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())
        .expect("add_mounting_hole did not return JSON");
    assert_eq!(body["source"], "ipc", "{body}");
    assert_eq!(body["reference"], reference, "{body}");
    assert_eq!(body["footprint"], expected_lib_id, "{body}");

    let live = live_footprint(&ipc, &board, &reference);
    assert_eq!(
        live.definition
            .as_ref()
            .and_then(|definition| definition.id.as_ref())
            .map(|id| format!("{}:{}", id.library_nickname, id.entry_name)),
        Some(expected_lib_id.to_string()),
        "live KiCad readback did not preserve the shipped library identity"
    );

    ipc.save_board().expect("failed to save live board");
    let tree = parse_sexp(&std::fs::read_to_string(&board).unwrap()).unwrap();
    let saved = footprint(&tree, &reference);
    assert_eq!(
        saved.get(1).and_then(SexpNode::as_str),
        Some(expected_lib_id)
    );
    let pad = saved
        .find_all("pad")
        .into_iter()
        .next()
        .expect("saved mounting hole has no pad");
    assert_eq!(pad.get(2).and_then(SexpNode::as_str), Some("np_thru_hole"));
    assert!((pad.find("drill").unwrap().get_f64(1).unwrap() - 3.2).abs() < 1e-6);
}

#[test]
#[ignore = "requires a running KiCad GUI, API socket, saved schematic, and matching open board"]
fn schematic_sync_apply_then_dry_run_is_noop() {
    let board = std::env::var("KONNECT_LIVE_KICAD_BOARD")
        .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board");
    let schematic = std::env::var("KONNECT_LIVE_KICAD_SCHEMATIC")
        .expect("KONNECT_LIVE_KICAD_SCHEMATIC must name the saved, closed root schematic");
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "sch_export"}));

    let dry_run = mcp.tool(
        "update_pcb_from_schematic",
        json!({"schematic": schematic, "board": board, "dry_run": true}),
    );
    let dry_run: Value =
        serde_json::from_str(dry_run["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        dry_run["status"], "ready",
        "fixture must require a sync: {dry_run}"
    );
    let revision = dry_run["plan_revision"]
        .as_str()
        .expect("dry run returned no plan revision");

    let applied = mcp.tool(
        "update_pcb_from_schematic",
        json!({
            "schematic": schematic,
            "board": board,
            "dry_run": false,
            "expected_plan_revision": revision
        }),
    );
    let applied: Value =
        serde_json::from_str(applied["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(applied["status"], "applied", "{applied}");

    let after = mcp.tool(
        "update_pcb_from_schematic",
        json!({"schematic": schematic, "board": board, "dry_run": true}),
    );
    let after: Value = serde_json::from_str(after["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(after["status"], "noop", "apply did not converge: {after}");
}

#[test]
#[ignore = "requires a running KiCad GUI and a disposable open board"]
fn footprint_library_update_apply_then_dry_run_is_noop() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board"),
    );
    let project = board.with_extension("kicad_pro");
    assert!(
        project.is_file(),
        "the disposable board needs a sibling .kicad_pro"
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let project_dir = board.parent().unwrap();
    let library_dir = project_dir.join("konnect-update-fixture.pretty");
    let footprint_path = library_dir.join("RefreshFixture.kicad_mod");
    let reference = "REFRESH900";
    let library_id = "konnect-update-fixture:RefreshFixture";

    let ipc = KiCadIpcClient::new(&socket);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match ipc.find_open_board(&board) {
            Ok(_) => break,
            Err(error)
                if error.to_string().contains("AS_NOT_READY")
                    && std::time::Instant::now() < deadline => {}
            Err(error) => panic!("KiCad did not open the disposable board: {error:#}"),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool(
        "load_toolset",
        json!({"name": ["library", "pcb_components"]}),
    );
    mcp.tool(
        "create_footprint",
        json!({
            "output": footprint_path,
            "name": "RefreshFixture",
            "description": "revision A",
            "pads": [
                {
                    "number": "1",
                    "type": "smd",
                    "shape": "rect",
                    "x": -1.0,
                    "y": 0.0,
                    "width": 1.0,
                    "height": 1.0
                },
                {
                    "number": "2",
                    "type": "smd",
                    "shape": "rect",
                    "x": 1.0,
                    "y": 0.0,
                    "width": 1.0,
                    "height": 1.0
                }
            ],
            "body_width": 3.0,
            "body_height": 2.0,
            "model": {
                "path": "../models/revision-a.step",
                "offset": {"x": 0.0, "y": 0.0, "z": 0.0},
                "scale": {"x": 1.0, "y": 1.0, "z": 1.0},
                "rotate": {"x": 0.0, "y": 0.0, "z": 0.0}
            }
        }),
    );
    let mut footprint_source = std::fs::read_to_string(&footprint_path).unwrap();
    let root_end = footprint_source
        .rfind("\n)")
        .expect("created footprint must have a closing root");
    footprint_source.insert_str(
        root_end,
        r#"
  (fp_text user "${REFERENCE}" (at 0 1.5 0) (layer "F.Fab")
    (uuid "f96c2efe-5925-4f74-81d2-f89a56f57e13")
    (effects (font (size 0.8 0.8) (thickness 0.11))))"#,
    );
    std::fs::write(&footprint_path, footprint_source).unwrap();
    mcp.tool(
        "register_footprint_library",
        json!({
            "library_path": library_dir,
            "nickname": "konnect-update-fixture",
            "scope": "project",
            "project": project
        }),
    );
    mcp.tool(
        "place_component",
        json!({
            "board": board,
            "footprint": library_id,
            "reference": reference,
            "x": 42.0,
            "y": 37.0,
            "rotation": 37.0,
            "layer": "F.Cu"
        }),
    );

    let before = live_footprint(&ipc, &board, reference);
    let before_id = before.id.clone();
    let before_position = before.position;
    let before_orientation = before.orientation;
    let before_layer = before.layer;
    let before_pad_one = footprint_pad_size(&before, "1");
    let before_models = footprint_models(&before);

    mcp.tool(
        "edit_footprint_pad",
        json!({
            "footprint_path": footprint_path,
            "pad_number": "1",
            "width": 2.0,
            "height": 1.5
        }),
    );
    mcp.tool(
        "set_footprint_graphics",
        json!({
            "footprint_path": footprint_path,
            "selector": {"layer": "F.CrtYd"},
            "mode": "replace",
            "graphics": [{
                "type": "rect",
                "start": {"x": -2.5, "y": -1.5},
                "end": {"x": 2.5, "y": 1.5},
                "stroke_width_mm": 0.05,
                "fill": "none"
            }]
        }),
    );
    mcp.tool(
        "set_footprint_metadata",
        json!({
            "footprint_path": footprint_path,
            "description": "revision B",
            "tags": ["konnect", "refresh"]
        }),
    );
    mcp.tool(
        "set_footprint_models",
        json!({
            "footprint_path": footprint_path,
            "mode": "replace",
            "models": [{
                "path": "../models/revision-b.step",
                "offset": {"x": 1.0, "y": 2.0, "z": 3.0},
                "scale": {"x": 1.0, "y": 1.0, "z": 1.0},
                "rotate": {"x": 90.0, "y": 0.0, "z": 45.0}
            }]
        }),
    );

    let dry_run = mcp.tool(
        "update_footprints_from_library",
        json!({
            "board": board,
            "references": [reference],
            "dry_run": true
        }),
    );
    let dry_run: Value =
        serde_json::from_str(dry_run["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(dry_run["status"], "ready", "{dry_run}");
    assert_eq!(dry_run["coverage"]["selected"]["planned"], 1);
    assert_eq!(dry_run["coverage"]["changed"]["planned"], 1);
    let revision = dry_run["plan_revision"].as_str().unwrap();

    let applied = mcp.tool(
        "update_footprints_from_library",
        json!({
            "board": board,
            "references": [reference],
            "dry_run": false,
            "expected_plan_revision": revision
        }),
    );
    let applied: Value =
        serde_json::from_str(applied["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(applied["status"], "applied", "{applied}");

    let after = live_footprint(&ipc, &board, reference);
    assert_eq!(after.id, before_id);
    assert_eq!(after.position, before_position);
    assert_eq!(after.orientation, before_orientation);
    assert_eq!(after.layer, before_layer);
    assert_ne!(footprint_pad_size(&after, "1"), before_pad_one);
    assert_eq!(footprint_pad_size(&after, "1"), (2_000_000, 1_500_000));
    assert_ne!(footprint_models(&after), before_models);
    assert_eq!(
        footprint_models(&after)[0].filename,
        "../models/revision-b.step"
    );
    assert!(
        footprint_text_stroke_widths(&after).contains(&110_000),
        "explicit fab text thickness was not preserved"
    );

    let converged = mcp.tool(
        "update_footprints_from_library",
        json!({
            "board": board,
            "references": [reference],
            "dry_run": true
        }),
    );
    let converged: Value =
        serde_json::from_str(converged["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(converged["status"], "noop", "{converged}");

    ipc.save_board().unwrap();
    let saved_converged = mcp.tool(
        "update_footprints_from_library",
        json!({
            "board": board,
            "references": [reference],
            "dry_run": true
        }),
    );
    let saved_converged: Value =
        serde_json::from_str(saved_converged["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        saved_converged["status"], "noop",
        "KiCad save changed the rebuilt fab text: {saved_converged}"
    );
    mcp.tool("load_toolset", json!({"name": "verification"}));
    let drc = mcp.tool(
        "run_drc",
        json!({
            "board": board,
            "severity": "info",
            "limit": 100
        }),
    );
    let drc: Value = serde_json::from_str(drc["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(drc["truncated"], false, "{drc}");
    assert!(
        drc["violations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|violation| violation["rule"] != "lib_footprint_mismatch"),
        "{drc}"
    );
}

/// What a real KiCad puts in `DocumentSpecifier`, recorded rather than assumed.
///
/// The ambiguity gate in `find_open_board` refuses whenever an open PCB
/// document cannot be placed on disk, and the shapes it refuses were derived
/// from the vendored proto's own contract — `board_filename` is documented as
/// "a PCB with a given filename, e.g. `board.kicad_pcb`", with
/// `ProjectSpecifier.path` supplying the directory. A gate built on that
/// reading is only as good as the reading, so this prints every field of every
/// open document and then asserts the property the gate depends on: a live
/// KiCad's open-document list is one Konnect can resolve in full.
///
/// Run it against a KiCad holding the disposable board:
///
/// ```text
/// KICAD_API_SOCKET=… KONNECT_LIVE_KICAD_BOARD=… \
///   cargo test -p konnect --test live_kicad_tools -- --ignored --nocapture \
///   real_kicad_open_documents_resolve_to_comparable_paths
/// ```
#[test]
#[ignore = "requires a running KiCad GUI with a board open and its API socket"]
fn real_kicad_open_documents_resolve_to_comparable_paths() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let ipc = KiCadIpcClient::new(&socket);

    let documents = ipc.get_open_documents().expect("KiCad answered");
    assert!(
        !documents.is_empty(),
        "open the disposable board in KiCad before running this"
    );
    for document in &documents {
        println!(
            "open PCB document: type={} identifier={:?} project={:?}",
            document.r#type, document.identifier, document.project
        );
    }

    // The property the gate rests on: against a real KiCad, the requested
    // board is positively identified rather than refused as ambiguous.
    ipc.find_open_board(&board)
        .unwrap_or_else(|error| panic!("KiCad's open-document list was not resolvable: {error:#}"));

    // And a board that is genuinely not open is reported as such, not as an
    // ambiguity — the distinction that decides whether a file write may run.
    let absent = board.with_file_name("konnect-not-open-probe.kicad_pcb");
    let error = ipc
        .find_open_board(&absent)
        .expect_err("that board is not open");
    assert!(
        matches!(
            konnect_ipc::IpcFailure::from_error(error),
            konnect_ipc::IpcFailure::Target {
                error: konnect_ipc::BoardTargetError::WrongDocument { .. },
                ..
            }
        ),
        "a complete open-document list must prove absence, not merely fail to confirm it"
    );
}

/// `get_board_extents` against a real KiCad (#688): the live answer comes from
/// KiCad, not silently from the file, and on an unedited board it agrees with
/// the saved file measured the way KiCad measures it.
///
/// The saved read cannot measure text or dimensions, so its box lies inside the
/// live one, and equals it when nothing went unmeasured.
#[test]
#[ignore = "requires a running KiCad GUI with an unedited board open and its API socket"]
fn board_extents_live_and_saved_agree_on_an_unedited_board() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let ipc = KiCadIpcClient::new(&socket);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let document = loop {
        match ipc.find_open_board(&board) {
            Ok(document) => break document,
            Err(error)
                if error.to_string().contains("AS_NOT_READY")
                    && std::time::Instant::now() < deadline => {}
            Err(error) => panic!("KiCad did not open the board: {error:#}"),
        }
        std::thread::sleep(Duration::from_millis(250));
    };

    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_board"}));
    let mut extents = |source: &str| -> Value {
        let result = mcp.tool(
            "get_board_extents",
            json!({"board": board, "board_source": source}),
        );
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap())
            .expect("get_board_extents did not return JSON")
    };
    let live = extents("live");
    let saved = extents("saved");
    println!("live:  {live}\nsaved: {saved}");

    assert_eq!(live["sources"]["bounds"], "ipc", "{live}");
    assert_eq!(saved["sources"]["bounds"], "saved_board", "{saved}");
    assert!(
        live["item_count"].as_u64().unwrap() > 0,
        "KiCad measured nothing: {live}"
    );
    assert_eq!(saved["skipped_item_count"], 0, "{saved}");
    // Ask the same exact open document directly. A successful empty listing,
    // a refusal, and a nonempty listing without a bundled decoder carry
    // different evidence, even within the same KiCad minor version.
    use kiapi::common::types::KiCadObjectType as Kind;
    let unavailable = live["unavailable_item_classes"]
        .as_array()
        .expect("the live answer reports classes it could not measure");
    for (class, kind) in [
        ("tables", Kind::KotPcbTable),
        ("generators", Kind::KotPcbGenerator),
    ] {
        let expected = match ipc.get_items_in(document.clone(), kind) {
            Ok(items) if items.is_empty() => None,
            Ok(items) => Some(json!({
                "class": class, "reason": "undecodable", "listed_count": items.len()
            })),
            Err(error) => {
                let status = konnect_ipc::ApiStatusError::from_error(&error)
                    .unwrap_or_else(|| panic!("unable to probe {class} listing: {error:#}"));
                assert_eq!(
                    status.code,
                    kiapi::common::ApiStatusCode::AsBadRequest as i32,
                    "unexpected failure probing {class}: {error:#}"
                );
                Some(json!({
                    "class": class, "reason": "refused", "kiapi_status": "AS_BAD_REQUEST",
                    "message": status.message
                }))
            }
        };
        let mut named = unavailable.iter().filter(|entry| entry["class"] == class);
        assert_eq!(named.next(), expected.as_ref(), "{class}: {live}");
        assert!(named.next().is_none(), "duplicate {class} evidence: {live}");
    }
    assert_eq!(saved["unavailable_item_classes"], json!([]), "{saved}");
    let unmeasured = saved["unmeasured_item_counts"]
        .as_object()
        .expect("the saved answer reports unmeasured item counts");
    let saved_source = std::fs::read_to_string(&board).unwrap();
    let saved_board = parse_sexp(&saved_source).unwrap();
    let text_count = saved_board.find_all("gr_text").len();
    if text_count > 0 {
        assert_eq!(unmeasured["text"], json!(text_count), "{saved}");
    }

    let coordinate = |body: &Value, key: &str| body[key].as_f64().unwrap();
    let tolerance = 1e-4;
    assert!(coordinate(&saved, "x_min") >= coordinate(&live, "x_min") - tolerance);
    assert!(coordinate(&saved, "y_min") >= coordinate(&live, "y_min") - tolerance);
    assert!(coordinate(&saved, "x_max") <= coordinate(&live, "x_max") + tolerance);
    assert!(coordinate(&saved, "y_max") <= coordinate(&live, "y_max") + tolerance);
    if unmeasured.is_empty() {
        for key in ["x_min", "y_min", "x_max", "y_max"] {
            let off = (coordinate(&saved, key) - coordinate(&live, key)).abs();
            assert!(
                off <= tolerance,
                "{key} differs by {off} mm\n{live}\n{saved}"
            );
        }
    }
}

/// #37: a rule area added through the tool is on the live board as requested,
/// a second call adds nothing, and the saved file is untouched. The open board
/// must have F.Cu and B.Cu and no rule area named `konnect live keepout`.
#[test]
#[ignore = "requires a running KiCad GUI, API socket, and a disposable open board"]
fn a_rule_area_is_added_once_on_the_live_board() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let before_file = std::fs::read(&board).unwrap();
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_board"}));
    let mut call = |tool: &str, args: Value| -> Value {
        let result = mcp.tool(tool, args);
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    for disallow in [
        json!(["tracks", "vias", "pads", "copper_pour", "footprints"]),
        json!(["tracks"]),
        json!(["vias"]),
        json!(["pads"]),
        json!(["copper_pour"]),
        json!(["footprints"]),
    ] {
        let request = json!({
            "board": board, "layers": ["F.Cu", "B.Cu"], "disallow": disallow,
            "name": "konnect live keepout",
            "points": [{"x": 130, "y": 110.000001}, {"x": 120, "y": 110}, {"x": 120, "y": 100}, {"x": 125, "y": 104}, {"x": 130, "y": 100}]
        });
        let added = call("add_rule_area", request.clone());
        println!("LIVE_RULE_AREA {added}");
        assert_eq!(added["source"], "ipc", "{added}");
        assert_eq!(added["already_present"], false);
        assert_eq!(added["rule_area"]["disallowed"], disallow);
        assert_eq!(added["rule_area"]["locked"], false);

        let again = call("add_rule_area", request);
        assert_eq!(again["already_present"], true, "{again}");
        assert_eq!(again["uuid"], added["uuid"]);
        let listed = call(
            "list_zones",
            json!({"board": board, "board_source": "live"}),
        );
        let found = listed["zones"].as_array().unwrap().iter();
        assert_eq!(
            found.filter(|zone| zone["uuid"] == added["uuid"]).count(),
            1
        );
    }
    assert_eq!(std::fs::read(&board).unwrap(), before_file);
}

/// #37: a zone deleted through the tool is gone from the live board, an edited
/// zone is refused, and a locked one stays. The open board must hold at least
/// one unlocked rule area; `KONNECT_LIVE_KICAD_LOCKED_ZONES` may name zones
/// (comma-separated UUIDs) that are locked themselves or through a group.
#[test]
#[ignore = "requires a running KiCad GUI, API socket, and a disposable open board"]
fn a_zone_is_listed_and_deleted_on_the_live_board() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let before_file = std::fs::read(&board).unwrap();
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_board"}));
    let body = |result: &Value| -> Value {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let list = |mcp: &mut McpProcess| {
        body(&mcp.tool(
            "list_zones",
            json!({"board": board, "board_source": "live"}),
        ))
    };
    let find = |listed: &Value, uuid: &str| {
        listed["zones"]
            .as_array()
            .unwrap()
            .iter()
            .find(|zone| zone["uuid"] == uuid)
            .cloned()
    };
    let delete = |mcp: &mut McpProcess, uuid: &str, revision: &Value| {
        mcp.request(
            "tools/call",
            json!({"name": "delete_zone", "arguments": {
                "board": board, "uuid": uuid, "expected_zone_revision": revision
            }}),
        )["result"]
            .clone()
    };

    let listed = list(&mut mcp);
    println!("LIVE_ZONES {listed}");
    assert_eq!(listed["source"], "ipc");
    let target = listed["zones"]
        .as_array()
        .unwrap()
        .iter()
        .find(|zone| zone["kind"] == "rule_area" && zone["delete_blocked"].is_null())
        .expect("an unlocked rule area")
        .clone();
    let uuid = target["uuid"].as_str().unwrap();

    for locked in std::env::var("KONNECT_LIVE_KICAD_LOCKED_ZONES")
        .unwrap_or_default()
        .split(',')
        .filter(|uuid| !uuid.is_empty())
    {
        let zone = find(&listed, locked).expect("the locked zone is listed");
        assert_eq!(zone["locked"], true, "{zone}");
        let refused = body(&delete(&mut mcp, locked, &zone["revision"]));
        assert_eq!(refused["error"]["kind"], "plan_blocked", "{refused}");
    }
    let stale = body(&delete(&mut mcp, uuid, &json!("live:stale")));
    assert_eq!(stale["error"]["kind"], "stale_target", "{stale}");
    assert_eq!(list(&mut mcp), listed, "a refusal changed the live board");

    let deleted = body(&delete(&mut mcp, uuid, &target["revision"]));
    println!("LIVE_DELETED {deleted}");
    assert_eq!(deleted["deleted_uuid"], uuid, "{deleted}");
    assert_eq!(deleted["source"], "ipc");
    let after = list(&mut mcp);
    assert!(find(&after, uuid).is_none());
    assert_eq!(
        after["count"].as_u64().unwrap() + 1,
        listed["count"].as_u64().unwrap()
    );
    assert_eq!(std::fs::read(&board).unwrap(), before_file);
}

/// #37: an outline of lines and arcs is created once, read back and removed. The
/// open board must have no shape on Edge.Cuts.
#[test]
#[ignore = "requires KiCad's PCB Editor holding KONNECT_LIVE_KICAD_BOARD"]
fn a_board_outline_path_is_added_once_on_the_live_board() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let before_file = std::fs::read(&board).unwrap();
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_board"}));
    let mut call = |tool: &str, args: Value| -> Value {
        let result = mcp.tool(tool, args);
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let card = json!([
        {"x": 100, "y": 102, "arc_through": {"x": 100.267949, "y": 101}}, {"x": 102, "y": 100},
        {"x": 158, "y": 100, "arc_through": {"x": 159.414214, "y": 100.585786}},
        {"x": 160, "y": 102}, {"x": 160, "y": 140}, {"x": 131.9, "y": 140},
        {"x": 131.9, "y": 131, "arc_through": {"x": 130.95, "y": 130.05}},
        {"x": 130, "y": 131}, {"x": 130, "y": 140}, {"x": 100, "y": 140}
    ]);
    let round = json!([
        {"x": 80, "y": 33.333333, "arc_through": {"x": 100, "y": 13.333333}},
        {"x": 120, "y": 33.333333, "arc_through": {"x": 100, "y": 53.333333}}
    ]);
    for (points, lines, arcs) in [(card, 7, 3), (round, 0, 2)] {
        let request = json!({"board": board, "points": points});
        let added = call("add_board_outline_path", request.clone());
        println!("LIVE_OUTLINE {added}");
        assert_eq!(added["source"], "ipc", "{added}");
        assert_eq!(added["already_present"], false);
        assert_eq!(added["line_count"], lines);
        assert_eq!(added["arc_count"], arcs);
        let again = call("add_board_outline_path", request);
        assert_eq!(again["already_present"], true, "{again}");
        assert_eq!(again["uuids"], added["uuids"]);
        let gone = call(
            "delete_graphics",
            json!({"board": board, "uuids": added["uuids"]}),
        );
        assert_eq!(gone["deleted"], lines + arcs, "{gone}");
    }
    assert_eq!(std::fs::read(&board).unwrap(), before_file);
}

/// Turn the lock of every footprint of the open board over and back. Nothing
/// else of the board may change, pads included.
#[test]
#[ignore = "requires KiCad's PCB Editor holding KONNECT_LIVE_KICAD_BOARD"]
fn footprint_locks_round_trip_on_the_open_board() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let before_file = std::fs::read(&board).unwrap();
    let text = || {
        KiCadIpcClient::new(&socket)
            .save_document_to_string()
            .unwrap()
    };
    let before = text();
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_components"}));
    let mut call = |tool: &str, args: Value| -> Value {
        let response = mcp.request("tools/call", json!({"name": tool, "arguments": args}));
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    };
    let listed = call("get_component_list", json!({"board": board}));
    let components = listed["components"].as_array().unwrap();
    let unique = |component: &&Value| {
        let same = |other: &&Value| other["reference"] == component["reference"];
        components.iter().filter(same).count() == 1
    };
    let (mut turned, mut refused) = (0, 0);
    for component in components.iter().filter(unique) {
        let (reference, was) = (&component["reference"], component["locked"] == true);
        let target = json!({"board": board, "reference": reference});
        let mut request = target.clone();
        request["locked"] = json!(!was);
        let edited = call("edit_component", request.clone());
        if edited["error"]["kind"] == "plan_blocked" {
            println!("LIVE_FOOTPRINT_LOCK_REFUSED {}", edited["message"]);
            assert_eq!(call("find_component", target)["locked"], was);
            refused += 1;
            continue;
        }
        assert_eq!(edited["source"], "ipc", "{edited}");
        assert_eq!(edited["changed"], true, "{edited}");
        assert_eq!(edited["locked"], !was, "{edited}");
        assert_eq!(call("edit_component", request.clone())["changed"], false);
        assert_eq!(call("find_component", target)["locked"], !was);

        request["locked"] = json!(was);
        let restored = call("edit_component", request);
        assert_eq!(restored["changed"], true, "{restored}");
        assert_eq!(restored["locked"], was, "{restored}");
        turned += 1;
    }
    println!("LIVE_FOOTPRINT_LOCKS turned over and back: {turned}, refused: {refused}");
    assert!(turned > 0);
    // KiCad builds the teardrops of an edited pad anew, and they are zones.
    let items = |text: &str| -> Vec<SexpNode> {
        let board = parse_sexp(text).unwrap();
        let items = board.children().unwrap().iter();
        items
            .filter(|i| i.head() != Some("zone"))
            .cloned()
            .collect()
    };
    assert!(items(&before) == items(&text()), "more than a lock changed");
    assert_eq!(std::fs::read(&board).unwrap(), before_file);
}

/// Move one pad of each footprint of the open board to another net, to a new
/// net, to none and back. No footprint may end up different.
#[test]
#[ignore = "requires KiCad's PCB Editor holding KONNECT_LIVE_KICAD_BOARD"]
fn pad_nets_round_trip_on_the_open_board() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let before_file = std::fs::read(&board).unwrap();
    // KiCad builds the teardrops of an edited pad anew, and they are zones.
    let items = |kinds: &[&str]| -> Vec<SexpNode> {
        let text = KiCadIpcClient::new(&socket)
            .save_document_to_string()
            .unwrap();
        let board = parse_sexp(&text).unwrap();
        let items = board.children().unwrap().iter();
        items
            .filter(|item| item.head().is_some_and(|head| kinds.contains(&head)))
            .cloned()
            .collect()
    };
    let copper = ["segment", "arc", "via"];
    let (footprints, tracks) = (items(&["footprint"]), items(&copper));
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_components"}));
    let mut call = |tool: &str, mut args: Value| -> Value {
        args["board"] = json!(board);
        let response = mcp.request("tools/call", json!({"name": tool, "arguments": args}));
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    };
    let listed = call("get_component_list", json!({}));
    let components = listed["components"].as_array().unwrap().clone();
    let unique = |component: &&Value| {
        let same = |other: &&Value| other["reference"] == component["reference"];
        components.iter().filter(same).count() == 1 && component["locked"] == false
    };
    let (mut turned, mut refused) = (0, 0);
    let mut last_net = json!("KONNECT_LIVE_NET");
    for component in components.iter().filter(unique) {
        let reference = &component["reference"];
        let pads = call("get_component_pads", json!({"reference": reference}));
        let Some(pad) = pads["pads"].as_array().unwrap().iter().find(|pad| {
            pad["net"].as_str().is_some_and(|net| !net.is_empty()) && pad["net"] != last_net
        }) else {
            continue;
        };
        let (number, was) = (&pad["number"], &pad["net"]);
        for (net, new) in [
            (&last_net, turned == 0),
            (&json!(format!("KONNECT {reference}")), true),
            (&json!(""), false),
            (was, false),
        ] {
            let request =
                json!({"reference": reference, "pad": number, "net": net, "create_net": new});
            let edited = call("edit_component", request.clone());
            if edited["error"]["kind"] == "plan_blocked" {
                println!("LIVE_PAD_NET_REFUSED {}", edited["message"]);
                refused += 1;
                break;
            }
            assert_eq!(edited["source"], "ipc", "{request}: {edited}");
            assert_eq!(edited["changed"], true, "{request}: {edited}");
            assert_eq!(edited["net_created"], new, "{request}: {edited}");
            assert_eq!(call("edit_component", request.clone())["changed"], false);
            assert!(tracks == items(&copper), "{request}: a track changed");
            turned += usize::from(net == was);
        }
        last_net = was.clone();
    }
    println!("LIVE_PAD_NETS round trips: {turned}, refused: {refused}");
    assert!(turned > 0);
    assert!(footprints == items(&["footprint"]), "a footprint changed");
    assert_eq!(std::fs::read(&board).unwrap(), before_file);
}

/// Add, re-net and delete copper on the open board, and ask for a net that
/// KiCad does not accept on a pad. The board must come back to what it was.
#[test]
#[ignore = "requires KiCad's PCB Editor holding KONNECT_LIVE_KICAD_BOARD"]
fn bulk_track_and_via_edits_are_one_step_in_kicad() {
    let board = std::path::PathBuf::from(
        std::env::var("KONNECT_LIVE_KICAD_BOARD")
            .expect("KONNECT_LIVE_KICAD_BOARD must name the open board"),
    );
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let before_file = std::fs::read(&board).unwrap();
    // KiCad orders the items itself, and builds teardrops anew. They are zones.
    let items = || -> Vec<String> {
        let text = KiCadIpcClient::new(&socket)
            .save_document_to_string()
            .unwrap();
        let board = parse_sexp(&text).unwrap();
        let items = board.children().unwrap().iter();
        let mut items: Vec<String> = items
            .filter(|item| item.head() != Some("zone"))
            .map(|item| format!("{item:?}"))
            .collect();
        items.sort_unstable();
        items
    };
    let mut mcp = McpProcess::spawn(&socket);
    mcp.tool("load_toolset", json!({"name": "pcb_routing"}));
    let mut call = |tool: &str, mut args: Value| -> Value {
        args["board"] = json!(board);
        let response = mcp.request("tools/call", json!({"name": tool, "arguments": args}));
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap_or_else(|_| panic!("{tool}: {text}"))
    };
    let mut edit = |mut args: Value| -> Value {
        let listed = call("list_tracks_and_vias", json!({"limit": 1}));
        assert_eq!(listed["source"], "ipc", "{listed}");
        args["expected_routing_revision"] = listed["routing_revision"].clone();
        call("edit_tracks_and_vias", args)
    };

    let before = items();
    let text = KiCadIpcClient::new(&socket)
        .save_document_to_string()
        .unwrap();
    let tree = parse_sexp(&text).unwrap();
    let net_of = |item: &SexpNode| item.find_str("net").map(str::to_string);
    let point = |item: &SexpNode, tag: &str| -> Option<(f64, f64)> {
        let point = item.find(tag)?;
        Some((point.get_f64(1)?, point.get_f64(2)?))
    };
    let segments = tree.find_all("segment");
    let net = net_of(segments[0]).unwrap();
    let other = segments
        .iter()
        .filter_map(|item| net_of(item))
        .find(|name| *name != net)
        .expect("two routed nets");

    // New copper away from the board: add, move to another net, delete.
    let added = edit(json!({
        "add_tracks": [{"net_name": net, "layer": "F.Cu", "width": 0.25, "x1": 5, "y1": 5, "x2": 9.5, "y2": 5}],
        "add_vias": [{"net_name": net, "x": 9.5, "y": 5, "pad_size": 0.6, "drill": 0.3}]
    }));
    assert_eq!(added["changed"], true, "{added}");
    let new = [
        added["added_tracks"][0]["uuid"].clone(),
        added["added_vias"][0]["uuid"].clone(),
    ];
    let moved = edit(json!({"set_net": [{"net_name": other, "uuids": new}]}));
    assert_eq!(moved["net_changed_count"], 2, "{moved}");
    let deleted = edit(json!({"delete": new}));
    assert_eq!(deleted["deleted_count"], 2, "{deleted}");
    assert!(before == items(), "the board is not as before");

    // Copper that ends on a pad keeps the net of the pad.
    let pads: Vec<(f64, f64)> = tree
        .find_all("footprint")
        .into_iter()
        .filter(|footprint| {
            let at = footprint.find("at").unwrap();
            at.get_f64(3).unwrap_or(0.0) == 0.0
        })
        .flat_map(|footprint| {
            let (x, y) = point(footprint, "at").unwrap();
            let pads = footprint.find_all("pad").into_iter();
            pads.filter(|pad| pad.find("net").is_some())
                .filter_map(|pad| point(pad, "at"))
                .map(move |(dx, dy)| (x + dx, y + dy))
                .collect::<Vec<_>>()
        })
        .collect();
    let touches_a_pad = |item: &&&SexpNode| {
        ["start", "end"].iter().any(|tag| {
            let end = point(item, tag).unwrap();
            let same =
                |pad: &(f64, f64)| (pad.0 - end.0).abs() < 1e-6 && (pad.1 - end.1).abs() < 1e-6;
            pads.iter().any(same)
        })
    };
    let on_pad = segments
        .iter()
        .filter(|item| item.find("locked").is_none())
        .find(touches_a_pad)
        .expect("a segment that ends on a pad");
    let wrong = [&net, &other]
        .into_iter()
        .find(|name| net_of(on_pad).as_ref() != Some(*name))
        .unwrap();
    let on_pad = on_pad.find_str("uuid").unwrap();
    let grouped = |uuid: &str| {
        ["group", "generated"].iter().any(|head| {
            let groups = tree.find_all(head).into_iter();
            groups
                .filter_map(|group| group.find("members"))
                .any(|members| format!("{members:?}").contains(uuid))
        })
    };
    let free = |item: &&&SexpNode| {
        let uuid = item.find_str("uuid").unwrap();
        uuid != on_pad && !grouped(uuid) && item.find("locked").is_none()
    };
    let unrelated = segments.iter().rev().find(free).unwrap();
    let unrelated = unrelated.find_str("uuid").unwrap();
    for delete in [json!([]), json!([unrelated])] {
        let refused = edit(json!({
            "delete": delete,
            "set_net": [{"net_name": wrong, "uuids": [on_pad]}]
        }));
        println!("LIVE_ROUTING_REVERSED {}", refused["message"]);
        assert_eq!(refused["error"]["kind"], "plan_blocked", "{refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains("published and then reversed"), "{message}");
        assert!(before == items(), "the reversal left a difference");
    }

    // A group loses its deleted member. This one stays deleted.
    let member = segments.iter().find(|item| {
        let uuid = item.find_str("uuid").unwrap();
        grouped(uuid) && item.find("locked").is_none()
    });
    if let Some(member) = member {
        let result = edit(json!({"delete": [member.find_str("uuid").unwrap()]}));
        println!("LIVE_ROUTING_GROUP {result}");
        if result["error"]["kind"] != "plan_blocked" {
            assert_eq!(result["deleted_count"], 1, "{result}");
            assert_eq!(result["removed_from_groups"].as_array().unwrap().len(), 1);
        }
    }
    assert_eq!(std::fs::read(&board).unwrap(), before_file);
}

/// Issue #312: each pad margin through live placement, a KiCad save and a
/// library refresh. Zero, absent and each clause alone must stay apart.
/// `KONNECT_LIVE_KICAD_BOARD` is the open board; the test writes its library
/// and library table next to it.
#[test]
#[ignore = "requires a running KiCad GUI, API socket, and a disposable open board"]
fn pad_margins_survive_live_placement_a_save_and_a_refresh() {
    let board = std::env::var("KONNECT_LIVE_KICAD_BOARD")
        .expect("KONNECT_LIVE_KICAD_BOARD must name the disposable open board");
    let socket = std::env::var("KICAD_API_SOCKET").expect("KICAD_API_SOCKET is required");
    let project = std::path::Path::new(&board).parent().unwrap();
    let library = project.join("Live.pretty");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(
        project.join("fp-lib-table"),
        r#"(fp_lib_table (version 7)
  (lib (name "Live") (type "KiCad") (uri "${KIPRJMOD}/Live.pretty") (options "") (descr "")))
"#,
    )
    .unwrap();
    let write_library = |format: &str, pads: &[&str]| {
        let pads: String = pads
            .iter()
            .enumerate()
            .map(|(index, clauses)| {
                format!(
                    "  (pad \"{}\" smd rect (at {} 0) (size 1 1) (layers \"F.Cu\" \"F.Mask\" \"F.Paste\") {clauses})\n",
                    index + 1,
                    index * 3
                )
            })
            .collect();
        std::fs::write(
            library.join("Margins.kicad_mod"),
            format!(
                "(footprint \"Margins\" (version {format}) (generator \"konnect\") (layer \"F.Cu\") (attr smd)\n\
                 \x20 (property \"Reference\" \"REF**\" (at 0 -2 0) (layer \"F.SilkS\") (effects (font (size 1 1) (thickness 0.15))))\n\
                 \x20 (property \"Value\" \"Margins\" (at 0 2 0) (layer \"F.Fab\") (effects (font (size 1 1) (thickness 0.15))))\n{pads})\n"
            ),
        )
        .unwrap();
    };
    let clauses = [
        "",
        "(solder_mask_margin 0.05)",
        "(solder_paste_margin -0.03)",
        "(solder_paste_margin_ratio -0.3333333333333333)",
        "(solder_mask_margin 0)",
        "(solder_paste_margin 0)",
        "(solder_paste_margin_ratio 0)",
        "(solder_mask_margin 0.05) (solder_paste_margin 0) (solder_paste_margin_ratio -0.1)",
    ];
    let saved_margins = |reference: &str| -> Vec<[Option<f64>; 3]> {
        KiCadIpcClient::new(&socket)
            .save_board()
            .expect("failed to save board");
        let tree = parse_sexp(&std::fs::read_to_string(&board).unwrap()).unwrap();
        footprint(&tree, reference)
            .find_all("pad")
            .into_iter()
            .map(|pad| {
                [
                    "solder_mask_margin",
                    "solder_paste_margin",
                    "solder_paste_margin_ratio",
                ]
                .map(|clause| pad.find(clause).and_then(|node| node.get_f64(1)))
            })
            .collect()
    };
    let body = |result: Value| -> Value {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let mut mcp = McpProcess::spawn(&socket);
    for toolset in ["pcb_components", "library"] {
        mcp.tool("load_toolset", json!({"name": toolset}));
    }

    write_library("20260206", &clauses);
    let placed = body(mcp.tool(
        "place_component",
        json!({"board": board, "footprint": "Live:Margins", "reference": "J931", "x": 42.0, "y": 67.0, "rotation": 30.0}),
    ));
    assert_eq!(placed["source"], "ipc", "{placed}");
    assert_eq!(
        saved_margins("J931"),
        [
            [None, None, None],
            [Some(0.05), None, None],
            [None, Some(-0.03), None],
            [None, None, Some(-0.3333333333)],
            [Some(0.0), None, None],
            [None, Some(0.0), None],
            [None, None, Some(0.0)],
            [Some(0.05), Some(0.0), Some(-0.1)],
        ]
    );

    let refresh = |mcp: &mut McpProcess| {
        let plan = body(mcp.tool(
            "update_footprints_from_library",
            json!({"board": board, "references": ["J931"]}),
        ));
        if plan["status"] == "noop" {
            return plan;
        }
        assert_eq!(plan["status"], "ready", "{plan}");
        body(mcp.tool(
            "update_footprints_from_library",
            json!({"board": board, "references": ["J931"], "dry_run": false,
                "expected_plan_revision": plan["plan_revision"]}),
        ))
    };
    refresh(&mut mcp);
    let again = refresh(&mut mcp);
    assert_eq!(again["status"], "noop", "a refresh must settle: {again}");

    // Every margin gives way to its neighbour's, and the last to none.
    let mut moved = clauses;
    moved.rotate_left(1);
    write_library("20260206", &moved);
    let refreshed = refresh(&mut mcp);
    assert_eq!(refreshed["status"], "applied", "{refreshed}");
    let margins = saved_margins("J931");
    assert_eq!(margins[0], [Some(0.05), None, None]);
    assert_eq!(margins[3], [Some(0.0), None, None]);
    assert_eq!(margins[7], [None, None, None]);

    // KiCad reads zero in this older format as no override.
    write_library(
        "20240108",
        &["(solder_mask_margin 0)", "(solder_mask_margin 0.05)"],
    );
    let placed = body(mcp.tool(
        "place_component",
        json!({"board": board, "footprint": "Live:Margins", "reference": "J932", "x": 42.0, "y": 77.0}),
    ));
    assert_eq!(placed["source"], "ipc", "{placed}");
    assert_eq!(
        saved_margins("J932"),
        [[None, None, None], [Some(0.05), None, None]]
    );
}
