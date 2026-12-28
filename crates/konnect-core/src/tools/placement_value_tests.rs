use super::cli::test_support::write_script;
use super::placement_value::{resolve, PlacementValue};
use super::{ServerConfig, ToolContext, ToolDef};
use crate::mcp::protocol::{CallToolResult, ToolContent};
use crate::router::ToolRouter;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CHILD_SHEET_NETLIST: &str = include_str!("../../tests/fixtures/sheet_pin_edges/r1_10k.net");
const UNASSIGNED_NETLIST: &str = include_str!("../../tests/fixtures/unassigned_footprint.net");
const LIBRARY_NAME: &str = "R_0805_2012Metric";

fn library_footprint() -> String {
    format!(
        "(footprint \"{LIBRARY_NAME}\"
\t(layer \"F.Cu\")
\t(property \"Reference\" \"REF**\" (at 0 -1.65 0) (layer \"F.SilkS\"))
\t(property \"Value\" \"{LIBRARY_NAME}\" (at 0 1.65 0) (layer \"F.Fab\"))
\t(pad \"1\" smd roundrect (at -0.9125 0) (size 1.025 1.4) (layers \"F.Cu\" \"F.Paste\" \"F.Mask\") (roundrect_rratio 0.25))
\t(pad \"2\" smd roundrect (at 0.9125 0) (size 1.025 1.4) (layers \"F.Cu\" \"F.Paste\" \"F.Mask\") (roundrect_rratio 0.25))
)
"
    )
}

/// A project named `stem`: a `Resistor_SMD` project library, an empty board
/// and, when `schematic` is set, a root schematic of that content beside it.
fn project(dir: &Path, stem: &str, schematic: Option<&str>) -> PathBuf {
    let pretty = dir.join("Resistor_SMD.pretty");
    std::fs::create_dir_all(&pretty).unwrap();
    std::fs::write(
        pretty.join(format!("{LIBRARY_NAME}.kicad_mod")),
        library_footprint(),
    )
    .unwrap();
    std::fs::write(
        dir.join("fp-lib-table"),
        "(fp_lib_table (version 7) (lib (name \"Resistor_SMD\") (type \"KiCad\") (uri \"${KIPRJMOD}/Resistor_SMD.pretty\") (options \"\") (descr \"\")))",
    )
    .unwrap();
    let board = dir.join(format!("{stem}.kicad_pcb"));
    std::fs::write(
        &board,
        "(kicad_pcb\n\t(version 20260206)\n\t(generator \"pcbnew\")\n\t(net 0 \"\")\n)\n",
    )
    .unwrap();
    if let Some(schematic) = schematic {
        std::fs::write(dir.join(format!("{stem}.kicad_sch")), schematic).unwrap();
    }
    board
}

/// A kicad-cli double that appends its arguments to `calls` and writes
/// `netlist` to the `--output` path.
fn netlist_cli(dir: &Path, netlist: &str) -> (PathBuf, PathBuf) {
    let source = dir.join("canned.net");
    std::fs::write(&source, netlist).unwrap();
    let calls = dir.join("calls");
    let unix_source = source.to_string_lossy().replace('\'', "'\\''");
    let unix_calls = calls.to_string_lossy().replace('\'', "'\\''");
    let cli = write_script(
        dir,
        "fake-kicad-cli",
        &format!(
            "#!/bin/sh\necho \"$@\" >> '{unix_calls}'\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--output\" ]; then\n    shift\n    cp '{unix_source}' \"$1\"\n    exit $?\n  fi\n  shift\ndone\nexit 2\n"
        ),
        &format!(
            "@echo off\r\necho %* >> \"{}\"\r\n:loop\r\nif \"%~1\"==\"\" exit /b 2\r\nif \"%~1\"==\"--output\" goto found\r\nshift\r\ngoto loop\r\n:found\r\nshift\r\ncopy /Y \"{}\" \"%~1\" >nul\r\nexit /b %ERRORLEVEL%\r\n",
            calls.display(),
            source.display()
        ),
    );
    (cli, calls)
}

fn context(cli: &Path, ipc_address: String) -> Arc<ToolContext> {
    Arc::new(ToolContext::new(
        ServerConfig {
            kicad_cli: cli.to_string_lossy().to_string(),
            kicad_binary: String::new(),
            ipc_address,
            project_dir: None,
            jlcpcb_db_path: None,
            auto_load_toolsets: false,
            eager_toolsets: false,
        },
        Arc::new(ToolRouter::new()),
    ))
}

fn tool(tools: Vec<ToolDef>, name: &str) -> ToolDef {
    tools
        .into_iter()
        .find(|tool| tool.name == name)
        .expect("registered tool")
}

fn body(result: &CallToolResult) -> serde_json::Value {
    let ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text content");
    };
    assert!(!result.is_error, "{text}");
    serde_json::from_str(text).expect("json result")
}

async fn place(ctx: Arc<ToolContext>, board: &Path, reference: &str) -> serde_json::Value {
    place_with(ctx, board, reference, None).await
}

async fn place_with(
    ctx: Arc<ToolContext>,
    board: &Path,
    reference: &str,
    value: Option<&str>,
) -> serde_json::Value {
    let mut args = json!({
        "board": board,
        "footprint": format!("Resistor_SMD:{LIBRARY_NAME}"),
        "reference": reference,
        "x": 10.0,
        "y": 20.0,
    });
    if let Some(value) = value {
        args["value"] = json!(value);
    }
    let place = tool(super::pcb_components::tools(), "place_component");
    body(&(place.handler)(&args, ctx).await.unwrap())
}

fn saved_value(board: &Path, reference: &str) -> Option<String> {
    let saved = std::fs::read_to_string(board).unwrap();
    super::pcb_saved_reads::saved_footprints(&saved)
        .unwrap()
        .into_iter()
        .find(|footprint| footprint.reference == reference)
        .and_then(|footprint| footprint.value)
}

#[tokio::test]
async fn closed_board_placement_takes_the_value_of_a_child_sheet_reference() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let (cli, calls) = netlist_cli(dir.path(), CHILD_SHEET_NETLIST);

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["source"], "file");
    assert_eq!(placed["value_source"], "schematic", "{placed}");
    assert!(placed.get("value_warning").is_none(), "{placed}");
    assert_eq!(saved_value(&board, "R1").as_deref(), Some("10k"));
    let calls = std::fs::read_to_string(calls).unwrap();
    let schematic = dir.path().join("sheet_pin_edges.kicad_sch");
    assert!(
        calls.contains("sch export netlist") && calls.contains(&*schematic.to_string_lossy()),
        "{calls}"
    );
}

#[tokio::test]
async fn an_explicit_value_wins_and_the_schematic_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let (cli, calls) = netlist_cli(dir.path(), CHILD_SHEET_NETLIST);

    let placed = place_with(context(&cli, String::new()), &board, "R1", Some("22k")).await;

    assert_eq!(placed["value_source"], "argument", "{placed}");
    assert_eq!(saved_value(&board, "R1").as_deref(), Some("22k"));
    assert!(!calls.exists());
}

#[tokio::test]
async fn a_reference_the_schematic_lacks_keeps_the_library_name_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let (cli, _) = netlist_cli(dir.path(), CHILD_SHEET_NETLIST);

    let placed = place(context(&cli, String::new()), &board, "R9").await;

    assert_eq!(placed["value_source"], "library", "{placed}");
    assert!(
        placed["value_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("R9")),
        "{placed}"
    );
    assert_eq!(saved_value(&board, "R9").as_deref(), Some(LIBRARY_NAME));
}

#[tokio::test]
async fn a_symbol_without_a_footprint_still_supplies_its_value() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "unassigned", Some("(kicad_sch)"));
    let (cli, _) = netlist_cli(dir.path(), UNASSIGNED_NETLIST);

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "schematic", "{placed}");
    assert_eq!(saved_value(&board, "R1").as_deref(), Some("R"));
}

#[tokio::test]
async fn a_duplicate_schematic_reference_falls_back_with_the_parse_error() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let duplicate = CHILD_SHEET_NETLIST.replace("(ref \"R2\")", "(ref \"R1\")");
    let (cli, _) = netlist_cli(dir.path(), &duplicate);

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "library", "{placed}");
    assert!(
        placed["value_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("duplicate component reference R1")),
        "{placed}"
    );
    assert_eq!(saved_value(&board, "R1").as_deref(), Some(LIBRARY_NAME));
}

#[tokio::test]
async fn a_schematic_value_with_a_control_character_keeps_the_library_name() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let unwritable = CHILD_SHEET_NETLIST.replace("(value \"10k\")", "(value \"10k\t1%\")");
    let (cli, _) = netlist_cli(dir.path(), &unwritable);

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "library", "{placed}");
    assert!(
        placed["value_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("schematic Value of R1 cannot be written")),
        "{placed}"
    );
    assert_eq!(saved_value(&board, "R1").as_deref(), Some(LIBRARY_NAME));
}

#[tokio::test]
async fn an_empty_schematic_value_keeps_the_library_name() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let empty = CHILD_SHEET_NETLIST.replace("(value \"10k\")", "(value \"\")");
    let (cli, _) = netlist_cli(dir.path(), &empty);

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "library", "{placed}");
    assert!(
        placed["value_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("schematic Value of R1 is empty")),
        "{placed}"
    );
    assert_eq!(saved_value(&board, "R1").as_deref(), Some(LIBRARY_NAME));
}

/// macOS file systems refuse non-UTF-8 names, so the board and its
/// schematic cannot exist; the guard must therefore run before the
/// schematic lookup for this to reach it.
#[cfg(unix)]
#[tokio::test]
async fn a_non_utf8_board_path_falls_back_without_running_kicad_cli() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let (cli, calls) = netlist_cli(dir.path(), CHILD_SHEET_NETLIST);
    let board = dir
        .path()
        .join(std::ffi::OsStr::from_bytes(b"board-\xff.kicad_pcb"));

    let resolved = resolve(
        &cli.to_string_lossy(),
        &board,
        "R1",
        None,
        Duration::from_secs(10),
    )
    .await;

    let PlacementValue::Library { warning } = resolved else {
        panic!("expected the library fallback, got {resolved:?}");
    };
    assert!(warning.contains("not valid UTF-8"), "{warning}");
    assert!(!calls.exists());
}

#[tokio::test]
async fn a_missing_kicad_cli_falls_back_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let missing = dir.path().join("no-such-kicad-cli");

    let placed = place(context(&missing, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "library", "{placed}");
    assert!(
        placed["value_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("netlist export failed")
                && warning.contains("no-such-kicad-cli")),
        "{placed}"
    );
    assert_eq!(saved_value(&board, "R1").as_deref(), Some(LIBRARY_NAME));
}

#[tokio::test]
async fn a_board_without_a_schematic_keeps_the_library_name_without_running_kicad_cli() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "board_only", None);
    let (cli, calls) = netlist_cli(dir.path(), CHILD_SHEET_NETLIST);

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "library", "{placed}");
    assert!(
        placed["value_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("board_only.kicad_sch")),
        "{placed}"
    );
    assert_eq!(saved_value(&board, "R1").as_deref(), Some(LIBRARY_NAME));
    assert!(!calls.exists());
}

#[tokio::test]
async fn a_netlist_export_past_its_limit_falls_back_and_returns_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let cli = write_script(
        dir.path(),
        "slow-kicad-cli",
        "#!/bin/sh\nexec sleep 30\n",
        "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n",
    );

    let started = Instant::now();
    let resolved = resolve(
        &cli.to_string_lossy(),
        &board,
        "R1",
        None,
        Duration::from_millis(300),
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(10));
    let PlacementValue::Library { warning } = resolved else {
        panic!("expected the library fallback, got {resolved:?}");
    };
    assert!(warning.contains("timed out"), "{warning}");
}

#[tokio::test]
async fn live_placement_sends_the_schematic_value() {
    use konnect_ipc::gen::kiapi;
    use prost::Message;
    use std::sync::Mutex;

    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let (cli, _) = netlist_cli(dir.path(), CHILD_SHEET_NETLIST);
    let before = std::fs::read_to_string(&board).unwrap();
    let captured = Arc::new(Mutex::new(Vec::<prost_types::Any>::new()));
    let placed_items = captured.clone();
    let server = super::pcb_board::board_mock::spawn_kicad_holding_board(&board, move |command| {
        if command.type_url.ends_with("GetItems") {
            Some(konnect_ipc::builders::pack_any(
                &kiapi::common::commands::GetItemsResponse {
                    status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                    items: placed_items.lock().unwrap().clone(),
                    ..Default::default()
                },
                "kiapi.common.commands.GetItemsResponse",
            ))
        } else if command.type_url.ends_with("CreateItems") {
            let create =
                kiapi::common::commands::CreateItems::decode(command.value.as_slice()).unwrap();
            let created_items = create
                .items
                .iter()
                .cloned()
                .map(|item| kiapi::common::commands::ItemCreationResult {
                    status: Some(kiapi::common::commands::ItemStatus {
                        code: kiapi::common::commands::ItemStatusCode::IscOk as i32,
                        error_message: String::new(),
                    }),
                    item: Some(item),
                })
                .collect();
            *placed_items.lock().unwrap() = create.items;
            Some(konnect_ipc::builders::pack_any(
                &kiapi::common::commands::CreateItemsResponse {
                    status: kiapi::common::types::ItemRequestStatus::IrsOk as i32,
                    created_items,
                    ..Default::default()
                },
                "kiapi.common.commands.CreateItemsResponse",
            ))
        } else {
            None
        }
    });

    let placed = place(context(&cli, server.address().to_string()), &board, "R1").await;

    assert_eq!(placed["source"], "ipc", "{placed}");
    assert_eq!(placed["value_source"], "schematic", "{placed}");
    assert_eq!(std::fs::read_to_string(&board).unwrap(), before);
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let footprint =
        kiapi::board::types::FootprintInstance::decode(captured[0].value.as_slice()).unwrap();
    let value = footprint
        .value_field
        .and_then(|field| field.text)
        .and_then(|text| text.text)
        .map(|text| text.text);
    assert_eq!(value.as_deref(), Some("10k"));
}

#[tokio::test]
async fn add_mounting_hole_does_not_read_the_schematic() {
    let dir = tempfile::tempdir().unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some("(kicad_sch)"));
    let pretty = dir.path().join("MountingHole.pretty");
    std::fs::create_dir(&pretty).unwrap();
    std::fs::write(
        pretty.join("MountingHole_3.2mm_M3.kicad_mod"),
        r#"(footprint "MountingHole_3.2mm_M3" (layer "F.Cu")
            (property "Reference" "REF**" (at 0 -3) (layer "F.SilkS"))
            (property "Value" "MountingHole_3.2mm_M3" (at 0 3) (layer "F.Fab"))
            (pad "" np_thru_hole circle (at 0 0) (size 3.2 3.2) (drill 3.2) (layers "*.Cu" "*.Mask")))"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fp-lib-table"),
        "(fp_lib_table (version 7) (lib (name \"MountingHole\") (type \"KiCad\") (uri \"${KIPRJMOD}/MountingHole.pretty\") (options \"\") (descr \"\")))",
    )
    .unwrap();
    let netlist = CHILD_SHEET_NETLIST.replace("(ref \"R1\")", "(ref \"H1\")");
    let (cli, calls) = netlist_cli(dir.path(), &netlist);
    let hole = tool(super::pcb_board::tools(), "add_mounting_hole");

    let result = body(
        &(hole.handler)(
            &json!({ "board": board, "x": 5.0, "y": 6.0, "reference": "H1" }),
            context(&cli, String::new()),
        )
        .await
        .unwrap(),
    );

    assert_eq!(result["geometry"], "library", "{result}");
    assert!(result.get("value_source").is_none(), "{result}");
    assert_eq!(
        saved_value(&board, "H1").as_deref(),
        Some("MountingHole_3.2mm_M3")
    );
    assert!(!calls.exists());
}

/// The child sheet's `R1` gets Value `10k` and a Footprint, as in
/// `sheet_pin_edges/r1_10k.net`.
fn child_with_r1_10k(child: &str) -> String {
    let at = child
        .find("(property \"Reference\" \"R1\"")
        .expect("R1 instance");
    let (head, tail) = child.split_at(at);
    let tail = tail
        .replacen(
            "(property \"Value\" \"R\"",
            "(property \"Value\" \"10k\"",
            1,
        )
        .replacen(
            "(property \"Footprint\" \"\"",
            "(property \"Footprint\" \"Resistor_SMD:R_0805_2012Metric\"",
            1,
        );
    format!("{head}{tail}")
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn real_kicad_cli_resolves_a_child_sheet_value_for_a_closed_board() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sheet_pin_edges");
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::read_to_string(fixtures.join("sheet_pin_edges.kicad_sch")).unwrap();
    let board = project(dir.path(), "sheet_pin_edges", Some(&root));
    let child = std::fs::read_to_string(fixtures.join("child.kicad_sch")).unwrap();
    std::fs::write(
        dir.path().join("child.kicad_sch"),
        child_with_r1_10k(&child),
    )
    .unwrap();
    let cli = crate::kicad_install::find_cli("").expect("installed kicad-cli");

    let placed = place(context(&cli, String::new()), &board, "R1").await;

    assert_eq!(placed["value_source"], "schematic", "{placed}");
    let positions = dir.path().join("pos.csv");
    let status = std::process::Command::new(&cli)
        .args([
            "pcb", "export", "pos", "--format", "csv", "--units", "mm", "--output",
        ])
        .arg(&positions)
        .arg(&board)
        .env("KICAD_CONFIG_HOME", dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let positions = std::fs::read_to_string(positions).unwrap();
    assert!(positions.contains("\"R1\",\"10k\""), "{positions}");
}
