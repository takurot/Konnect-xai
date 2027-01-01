//! End-to-end test against a real KiCAD installation (kicad-cli).
//!
//! Drives the shipped binary over stdio through a full design loop:
//! create project → place components → wire → ERC → export Gerbers → DRC.
//! Also checks KiCad-backed PCB and schematic export tools through MCP.
//!
//! Requires kicad-cli and the standard symbol libraries, so it is `#[ignore]`
//! by default and run explicitly by the e2e-kicad workflow (and locally):
//!
//!     cargo test -p konnect --test e2e_kicad -- --ignored --nocapture

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    _state: tempfile::TempDir,
    next_id: i64,
}

/// Locate kicad-cli: KICAD_CLI env override, PATH, then platform defaults.
fn find_kicad_cli() -> Option<String> {
    if let Ok(p) = std::env::var("KICAD_CLI") {
        if std::path::Path::new(&p).exists() {
            return Some(p);
        }
    }
    let name = if cfg!(windows) {
        "kicad-cli.exe"
    } else {
        "kicad-cli"
    };
    if Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
    {
        return Some(name.to_string());
    }
    let candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\KiCad\10.0\bin\kicad-cli.exe",
            r"C:\Program Files\KiCad\10.0\bin\kicad-cli.exe",
        ]
    } else if cfg!(target_os = "macos") {
        &["/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli"]
    } else {
        &["/usr/bin/kicad-cli", "/usr/local/bin/kicad-cli"]
    };
    candidates
        .iter()
        .find(|c| std::path::Path::new(c).exists())
        .map(|c| c.to_string())
}

impl Mcp {
    fn spawn(kicad_cli: &str) -> Self {
        Self::spawn_with_home(kicad_cli, None)
    }

    fn spawn_with_home(kicad_cli: &str, home: Option<&std::path::Path>) -> Self {
        let state = tempfile::tempdir().unwrap();
        let config_path = state.path().join("server.json");
        std::fs::write(&config_path, json!({"kicad_cli": kicad_cli}).to_string()).unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_konnect"));
        if let Some(home) = home {
            command
                .env("HOME", home)
                .env("APPDATA", home)
                .env("KICAD_CONFIG_HOME", home.join("kicad-config"));
        }
        let mut child = command
            .arg("--config")
            .arg(&config_path)
            .env("KONNECT_STATE_DIR", state.path().join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut p = Mcp {
            child,
            stdin,
            reader,
            _state: state,
            next_id: 1,
        };
        p.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "e2e", "version": "0"}
            }),
        );
        p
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
            assert!(self.reader.read_line(&mut line).unwrap() > 0, "server died");
            let v: Value = serde_json::from_str(line.trim()).unwrap();
            if v.get("id").and_then(Value::as_i64) == Some(id) {
                return v;
            }
        }
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}));
        let result = r["result"].clone();
        assert_ne!(
            result["isError"],
            json!(true),
            "tool {name} failed: {}",
            result["content"][0]["text"].as_str().unwrap_or("?")
        );
        result
    }

    fn load(&mut self, toolset: &str) {
        self.tool("load_toolset", json!({"name": toolset}));
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn body(result: &Value) -> Value {
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap_or("{}"))
        .unwrap_or(Value::Null)
}

#[test]
#[ignore = "requires kicad-cli and stock libraries; run via e2e workflow"]
fn pcbway_package_excludes_schematic_dnp_from_bom_and_positions() {
    let cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    let schematic = project.join("assembly.kicad_sch");
    let board = project.join("assembly.kicad_pcb");
    let output = directory.path().join("package");
    let footprint = "Resistor_SMD:R_0603_1608Metric";
    let mut mcp = Mcp::spawn(&cli);
    mcp.tool(
        "create_project",
        json!({"name": "assembly", "path": project}),
    );
    mcp.load("sch_components");
    mcp.load("pcb_components");
    mcp.load("manufacturing");
    for (reference, x, dnp) in [("R1", 55.88, false), ("R2", 68.58, true)] {
        mcp.tool(
            "add_schematic_component",
            json!({
                "schematic": schematic, "lib_id": "Device:R", "reference": reference,
                "footprint": footprint, "x": x, "y": 50.8, "dnp": dnp
            }),
        );
        mcp.tool(
            "place_component",
            json!({
                "board": board, "footprint": footprint, "reference": reference, "x": x, "y": 50.8
            }),
        );
    }
    let saved = std::fs::read(&board).unwrap();
    let package = body(&mcp.tool(
        "export_manufacturing_package",
        json!({
            "board": board, "schematic": schematic, "output_dir": output, "fab_house": "pcbway",
            "bom_fields": "Reference,Value,Footprint,${QUANTITY}"
        }),
    ));
    assert_eq!(package["complete"], true, "{package}");
    for file in ["bom.csv", "positions.csv"] {
        let contents = std::fs::read_to_string(output.join(file)).unwrap();
        assert!(
            contents
                .lines()
                .any(|line| line.starts_with("R1,") || line.starts_with("\"R1\",")),
            "populated control R1 missing from {file}: {contents}"
        );
        assert!(
            !contents.contains("R2"),
            "unfitted R2 included in {file}: {contents}"
        );
    }
    assert_eq!(std::fs::read(board).unwrap(), saved);
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn schematic_calls_preserve_the_board_and_project_when_passed_the_wrong_file() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("document_types");
    let board = project.join("document_types.kicad_pcb");
    let settings = project.join("document_types.kicad_pro");
    let schematic = project.join("document_types.kicad_sch");

    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.tool(
        "create_project",
        json!({"name": "document_types", "path": project}),
    );
    mcp.load("sch_wiring");
    mcp.load("sch_hierarchy");
    mcp.load("sch_analysis");

    for (tool, args, original) in [
        (
            "add_junction",
            json!({"schematic": board, "x": 50.8, "y": 50.8}),
            &board,
        ),
        (
            "set_schematic_page",
            json!({"schematic": board, "size": "A3"}),
            &board,
        ),
        (
            "list_schematic_nets",
            json!({"schematic": settings}),
            &settings,
        ),
    ] {
        let before = std::fs::read(original).unwrap();
        let response = mcp.request("tools/call", json!({"name": tool, "arguments": args}));
        let result = &response["result"];
        assert_eq!(result["isError"], true, "{response}");
        let refusal = body(result);
        assert_eq!(refusal["error"]["kind"], "invalid_argument", "{response}");
        assert_eq!(refusal["error"]["field"], "schematic", "{response}");
        assert_eq!(refusal["error"]["reason"], "not_a_schematic", "{response}");
        assert_eq!(std::fs::read(original).unwrap(), before);
    }

    mcp.tool(
        "set_schematic_page",
        json!({"schematic": schematic, "size": "A3"}),
    );
    let saved = std::fs::read_to_string(&schematic).unwrap();
    let document = konnect_sexp::parse_sexp(&saved).unwrap();
    assert_eq!(document.find_str("paper"), Some("A3"));

    for (domain, operation, input) in [("pcb", "drc", &board), ("sch", "erc", &schematic)] {
        let report = dir.path().join(format!("{domain}-report.txt"));
        let result = Command::new(&kicad_cli)
            .args([domain, operation, "--output"])
            .arg(&report)
            .arg(input)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(report.is_file(), "{report:?}");
    }
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn native_library_loading_survives_rejected_symbol_and_footprint_edits() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let symbols = area.path().join("Parts.kicad_sym");
    let pads = area.path().join("Pads.pretty");
    let footprint = pads.join("Fixture.kicad_mod");
    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.load("library");

    mcp.tool(
        "create_symbol",
        json!({
            "library_path": symbols, "name": "Parent", "reference_prefix": "U",
            "pins": [{"number": "1", "name": "IN", "type": "input", "x": -5.08, "y": 0, "angle": 0}]
        }),
    );
    let mut source = std::fs::read_to_string(&symbols).unwrap();
    let close = source.rfind(')').unwrap();
    source.insert_str(
        close,
        r#"(symbol "Dependent"
            (extends "Parent")
            (property "Value" "Dependent" (at 0 -2.54 0) (effects (font (size 1.27 1.27)))))
        "#,
    );
    std::fs::write(&symbols, &source).unwrap();

    let response = mcp.request(
        "tools/call",
        json!({
            "name": "delete_symbol",
            "arguments": {"library_path": symbols, "symbol_name": "Parent"}
        }),
    );
    assert_eq!(response["result"]["isError"], true, "{response}");
    let error = body(&response["result"]);
    assert!(
        error["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("Dependent"),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(&symbols).unwrap(), source);

    mcp.tool(
        "create_footprint",
        json!({
            "output": footprint, "name": "Fixture",
            "pads": [{"number":"1","type":"smd","shape":"rect","x":0,"y":0,"width":2,"height":2}]
        }),
    );
    let original = std::fs::read(&footprint).unwrap();
    let response = mcp.request(
        "tools/call",
        json!({
            "name": "edit_footprint_pad",
            "arguments": {"footprint_path": footprint, "pad_number": "1", "width": -2}
        }),
    );
    assert_eq!(response["result"]["isError"], true, "{response}");
    assert_eq!(
        body(&response["result"])["error"]["kind"],
        "invalid_argument"
    );
    assert_eq!(std::fs::read(&footprint).unwrap(), original);

    let upgraded_symbols = area.path().join("Upgraded.kicad_sym");
    let upgraded_pads = area.path().join("Upgraded.pretty");
    for (mode, source, target) in [
        ("sym", &symbols, &upgraded_symbols),
        ("fp", &pads, &upgraded_pads),
    ] {
        let result = Command::new(&kicad_cli)
            .args([mode, "upgrade", "--force", "--output"])
            .arg(target)
            .arg(source)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    assert!(upgraded_symbols.is_file());
    assert!(upgraded_pads.join("Fixture.kicad_mod").is_file());
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn edited_drill_pads_survive_kicad_upgrade_unchanged() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let library = area.path().join("Lib.pretty");
    std::fs::create_dir(&library).unwrap();
    let footprint = library.join("PadDrills.kicad_mod");
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    std::fs::copy(
        fixtures.join("pad_drill_shapes_kicad10.kicad_mod"),
        &footprint,
    )
    .unwrap();
    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.load("library");
    for edit in [
        json!({"pad_number": "1", "drill": 1.2}),
        json!({"pad_number": "3", "x": 9}),
        json!({"pad_number": "4", "shape": "roundrect"}),
    ] {
        let mut args = edit;
        args["footprint_path"] = json!(footprint);
        mcp.tool("edit_footprint_pad", args);
    }
    let written = std::fs::read_to_string(&footprint).unwrap();

    let upgraded = area.path().join("Upgraded.pretty");
    let kicad = upgraded_footprint(&kicad_cli, &library, &upgraded, "PadDrills.kicad_mod");
    assert_eq!(kicad, written, "KiCad rewrote a clause Konnect edited");
    assert_eq!(
        kicad,
        std::fs::read_to_string(fixtures.join("pad_drill_shapes_edited_kicad10.kicad_mod"))
            .unwrap()
    );
}

/// `library` rewritten by `kicad-cli fp upgrade` into `upgraded`.
fn upgraded_footprint(
    kicad_cli: &str,
    library: &std::path::Path,
    upgraded: &std::path::Path,
    file: &str,
) -> String {
    let result = Command::new(kicad_cli)
        .args(["fp", "upgrade", "--force", "--output"])
        .arg(upgraded)
        .arg(library)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    kicad_text(&upgraded.join(file))
}

/// A file KiCad wrote, with the CRLF endings it uses on Windows read as LF.
fn kicad_text(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

#[test]
fn crlf_kicad_output_matches_its_lf_fixture() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../konnect-core/tests/fixtures/pad_drill_shapes_edited_kicad10.kicad_mod");
    let frozen = std::fs::read_to_string(fixture).unwrap();
    assert!(!frozen.contains('\r'));
    let directory = tempfile::tempdir().unwrap();
    let windows = directory.path().join("PadDrills.kicad_mod");
    std::fs::write(&windows, frozen.replace('\n', "\r\n")).unwrap();
    assert_eq!(kicad_text(&windows), frozen);
}

/// KiCad gives every item a new uuid on each upgrade.
fn without_uuids(source: &str) -> Vec<&str> {
    let lines = source.lines();
    lines.filter(|line| !line.contains("(uuid ")).collect()
}

/// Chamfers, fabrication properties and margins keep their KiCad meaning, and
/// closed-board placement keeps them on the board KiCad then checks.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn a_castellated_module_survives_kicad_upgrade_and_closed_board_placement() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let frozen = |name: &str| std::fs::read_to_string(fixtures.join(name)).unwrap();
    let project = area.path().join("module");
    let board = empty_board_project(&project);
    let library = project.join("Conn.pretty");
    let file = "Castellated_Module.kicad_mod";
    let mut args: Value = serde_json::from_str(&frozen("castellated_module.args.json")).unwrap();
    args["output"] = json!(library.join(file));
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("pcb_components");
    mcp.tool("create_footprint", args);

    let kicad = upgraded_footprint(&kicad_cli, &library, &area.path().join("Up.pretty"), file);
    let expected = frozen("castellated_module_kicad10.kicad_mod");
    assert_eq!(without_uuids(&kicad), without_uuids(&expected));
    // Negative control: a clause lost before the upgrade shows.
    let lost = area.path().join("Lost.pretty");
    std::fs::create_dir(&lost).unwrap();
    let written = std::fs::read_to_string(library.join(file)).unwrap();
    let without = written.replacen(" (property pad_prop_heatsink)", "", 1);
    assert_ne!(without, written);
    std::fs::write(lost.join(file), without).unwrap();
    let kicad = upgraded_footprint(&kicad_cli, &lost, &area.path().join("LostUp.pretty"), file);
    assert_ne!(without_uuids(&kicad), without_uuids(&expected));

    mcp.tool(
        "place_component",
        json!({"board": board, "footprint": "Conn:Castellated_Module", "reference": "U1", "x": 15, "y": 15}),
    );
    let placed = std::fs::read_to_string(&board).unwrap();
    for (clause, count) in [
        ("pad_prop_castellated", 6),
        ("pad_prop_heatsink", 1),
        ("(chamfer top_left)", 1),
        ("(solder_mask_margin 0.05)", 1),
        ("(solder_paste_margin -0.1)", 1),
        ("(solder_paste_margin_ratio -0.05)", 1),
    ] {
        assert_eq!(placed.matches(clause).count(), count, "{clause}: {placed}");
    }
    let report = project.join("drc.json");
    let drc = |board: &std::path::Path| {
        let result = Command::new(&kicad_cli)
            .args(["pcb", "drc", "--format", "json", "--severity-all", "-o"])
            .arg(&report)
            .arg(board)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        drc_rules(&serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap())
    };
    let rules = drc(&board);
    assert!(!rules.contains_key("padstack"), "{rules:?}");
    // Control: KiCad reads the property, and warns when a pad should not have it.
    let wrong = placed.replacen("pad_prop_heatsink", "pad_prop_castellated", 1);
    std::fs::write(&board, wrong).unwrap();
    assert_eq!(drc(&board).get("padstack"), Some(&1));
}

/// A board with an outline and nothing else, whose project library table
/// finds `Conn.pretty` next to it.
fn empty_board_project(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir(dir).unwrap();
    std::fs::write(
        dir.join("fp-lib-table"),
        r#"(fp_lib_table (version 7)
  (lib (name "Conn") (type "KiCad") (uri "${KIPRJMOD}/Conn.pretty") (options "") (descr "")))
"#,
    )
    .unwrap();
    std::fs::write(dir.join("usb_c.kicad_pro"), "{}\n").unwrap();
    let board = dir.join("usb_c.kicad_pcb");
    std::fs::write(
        &board,
        r#"(kicad_pcb (version 20260206) (generator "pcbnew") (general (thickness 1.6))
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user)
    (13 "F.Paste" user) (15 "B.Paste" user) (5 "F.SilkS" user) (7 "B.SilkS" user)
    (35 "F.Fab" user) (33 "B.Fab" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user)
    (25 "Edge.Cuts" user))
  (net 0 "")
  (gr_rect (start 0 0) (end 30 30) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts"))
)
"#,
    )
    .unwrap();
    board
}

/// How many times each rule appears in a kicad-cli DRC report.
fn drc_rules(report: &Value) -> std::collections::BTreeMap<String, usize> {
    let mut rules = std::collections::BTreeMap::new();
    for violation in report["violations"].as_array().unwrap() {
        let rule = violation["type"].as_str().unwrap().to_string();
        *rules.entry(rule).or_insert(0) += 1;
    }
    rules
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn usb_c_slots_survive_kicad_upgrade_and_drc() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let frozen = |name: &str| std::fs::read_to_string(fixtures.join(name)).unwrap();
    let args: Value = serde_json::from_str(&frozen("usb_c_oval_drills.args.json")).unwrap();

    // `offset` replaces each slot's outward copper offset.
    let drc = |name: &str, offset: Option<f64>| {
        let project = area.path().join(name);
        let board = empty_board_project(&project);
        let library = project.join("Conn.pretty");
        let mut args = args.clone();
        args["output"] = json!(library.join("USB_C_Receptacle_Slots.kicad_mod"));
        for pad in args["pads"].as_array_mut().unwrap() {
            if let (Some(offset), Some(x)) = (offset, pad["drill"]["offset"]["x"].as_f64()) {
                pad["drill"]["offset"]["x"] = json!(offset * x.signum());
            }
        }
        // An isolated home and no API socket: the placement takes the file path.
        let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
        mcp.load("library");
        mcp.load("pcb_components");
        mcp.tool("create_footprint", args);
        mcp.tool(
            "place_component",
            json!({"board": board, "footprint": "Conn:USB_C_Receptacle_Slots", "reference": "J1", "x": 15, "y": 15}),
        );
        let report = project.join("drc.json");
        let result = Command::new(&kicad_cli)
            .args(["pcb", "drc", "--format", "json", "--severity-all", "-o"])
            .arg(&report)
            .arg(&board)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let report: Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        (library, drc_rules(&report))
    };

    let (library, rules) = drc("slots", None);
    let frozen_report = serde_json::from_str(&frozen("usb_c_oval_drills_drc_kicad10.json"));
    assert_eq!(rules, drc_rules(&frozen_report.unwrap()));

    let upgraded = area.path().join("Upgraded.pretty");
    let file = "USB_C_Receptacle_Slots.kicad_mod";
    let kicad = upgraded_footprint(&kicad_cli, &library, &upgraded, file);
    assert_eq!(
        without_uuids(&kicad),
        without_uuids(&frozen("usb_c_oval_drills_kicad10.kicad_mod"))
    );

    // Control: KiCad measures the copper where the offset puts it.
    let (_, rules) = drc("thin", Some(0.28));
    assert_eq!(
        rules,
        std::collections::BTreeMap::from([("annular_width".to_string(), 4)])
    );
}

/// KiCad keeps the two sides' courtyards apart: back-only parts collide with
/// each other, and a back-only part fits under a front-only one.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn back_side_courtyards_collide_only_on_the_back() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let project = area.path().join("sides");
    let board = empty_board_project(&project);
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("pcb_components");
    for (name, side) in [("Front", "F"), ("Back", "B")] {
        let layers = ["Cu", "Paste", "Mask"].map(|layer| format!("{side}.{layer}"));
        let created = body(&mcp.tool(
            "create_footprint",
            json!({
                "output": project.join(format!("Conn.pretty/{name}.kicad_mod")),
                "name": name,
                "silkscreen": "none",
                "pads": [{
                    "number": "1", "type": "smd", "shape": "rect",
                    "x": 0, "y": 0, "width": 1, "height": 1, "layers": layers
                }]
            }),
        ));
        assert_eq!(
            created["courtyard_layers"],
            json!([format!("{side}.CrtYd")])
        );
    }
    // Courtyards are 1.5 mm wide and pads 1 mm, so U1 and U2 share courtyard
    // area without touching copper.
    for (reference, footprint, x, y) in [
        ("U1", "Back", 8.0, 8.0),
        ("U2", "Back", 9.3, 8.0),
        ("U3", "Front", 20.0, 20.0),
        ("U4", "Back", 20.0, 20.0),
    ] {
        mcp.tool(
            "place_component",
            json!({"board": board, "footprint": format!("Conn:{footprint}"), "reference": reference, "x": x, "y": y}),
        );
    }
    let path = project.join("drc.json");
    let result = Command::new(&kicad_cli)
        .args(["pcb", "drc", "--format", "json", "--severity-all", "-o"])
        .arg(&path)
        .arg(&board)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let report: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let back_pair = vec!["8,8".to_string(), "9.3,8".to_string()];
    assert_eq!(
        drc_places(&report),
        [("courtyards_overlap".to_string(), back_pair)]
    );
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let frozen = std::fs::read(fixtures.join("courtyard_sides_drc_kicad10.json")).unwrap();
    let frozen: Value = serde_json::from_slice(&frozen).unwrap();
    assert_eq!(drc_places(&report), drc_places(&frozen));
}

/// Every text item survives KiCad's rewrite as user text, and KiCad finds the
/// back-layer text mirrored on a closed board.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn footprint_texts_survive_kicad_upgrade_and_read_right_on_the_back() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let frozen = |name: &str| std::fs::read_to_string(fixtures.join(name)).unwrap();
    let project = area.path().join("texts");
    let board = empty_board_project(&project);
    let library = project.join("Conn.pretty");
    let file = "Labelled_Jumper.kicad_mod";
    let mut args: Value = serde_json::from_str(&frozen("footprint_texts.args.json")).unwrap();
    args["output"] = json!(library.join(file));
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("pcb_components");
    mcp.tool("create_footprint", args);

    let kicad = upgraded_footprint(&kicad_cli, &library, &area.path().join("Up.pretty"), file);
    let expected = frozen("footprint_texts_kicad10.kicad_mod");
    assert_eq!(without_uuids(&kicad), without_uuids(&expected));
    // Negative control: a token lost before the upgrade shows.
    let lost = area.path().join("Lost.pretty");
    std::fs::create_dir(&lost).unwrap();
    let written = std::fs::read_to_string(library.join(file)).unwrap();
    let without = written.replacen(" knockout", "", 1);
    assert_ne!(without, written);
    std::fs::write(lost.join(file), without).unwrap();
    let kicad = upgraded_footprint(&kicad_cli, &lost, &area.path().join("LostUp.pretty"), file);
    assert_ne!(without_uuids(&kicad), without_uuids(&expected));

    mcp.tool(
        "place_component",
        json!({"board": board, "footprint": "Conn:Labelled_Jumper", "reference": "JP1", "x": 15, "y": 15}),
    );
    let placed = std::fs::read_to_string(&board).unwrap();
    assert_eq!(placed.matches("(fp_text user").count(), 5, "{placed}");
    let report = project.join("drc.json");
    let drc = || {
        let result = Command::new(&kicad_cli)
            .args(["pcb", "drc", "--format", "json", "--severity-all", "-o"])
            .arg(&report)
            .arg(&board)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        drc_rules(&serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap())
    };
    let backwards = "nonmirrored_text_on_back_layer";
    let rules = drc();
    assert!(!rules.contains_key(backwards), "{rules:?}");
    // Control: KiCad reports the same text when it is not mirrored.
    std::fs::write(&board, placed.replacen(" (justify mirror)", "", 1)).unwrap();
    assert_eq!(drc().get(backwards), Some(&1));
}

/// Every keepout survives KiCad's rewrite, and KiCad enforces it where the
/// footprint is: placed turned on a closed board, and after a move.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn footprint_keepouts_survive_kicad_upgrade_and_follow_the_footprint() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let project = area.path().join("keepouts");
    let board = empty_board_project(&project);
    // Crosses where the antenna keepout of U1 will be.
    let track = r#"  (segment (start 10 5) (end 20 5) (width 0.2) (layer "B.Cu") (net 0))"#;
    let empty = std::fs::read_to_string(&board).unwrap();
    let close = empty.rfind(')').unwrap();
    std::fs::write(&board, format!("{}{track}\n)\n", &empty[..close])).unwrap();
    let library = project.join("Conn.pretty");
    let file = "Antenna_Module.kicad_mod";
    let args = std::fs::read(fixtures.join("footprint_keepouts.args.json")).unwrap();
    let mut args: Value = serde_json::from_slice(&args).unwrap();
    args["output"] = json!(library.join(file));
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("pcb_components");
    let created = body(&mcp.tool("create_footprint", args));
    assert_eq!(created["keepout_count"], 3);

    let kicad = upgraded_footprint(&kicad_cli, &library, &area.path().join("Up.pretty"), file);
    let expected = kicad_text(&fixtures.join("footprint_keepouts_kicad10.kicad_mod"));
    assert_eq!(without_uuids(&kicad), without_uuids(&expected));
    // Negative control: a restriction lost before the upgrade shows.
    let lost = area.path().join("Lost.pretty");
    std::fs::create_dir(&lost).unwrap();
    let written = std::fs::read_to_string(library.join(file)).unwrap();
    let without = written.replacen("(vias not_allowed)", "(vias allowed)", 1);
    assert_ne!(without, written);
    std::fs::write(lost.join(file), without).unwrap();
    let kicad = upgraded_footprint(&kicad_cli, &lost, &area.path().join("LostUp.pretty"), file);
    assert_ne!(without_uuids(&kicad), without_uuids(&expected));

    let report = project.join("drc.json");
    let drc = || {
        let result = Command::new(&kicad_cli)
            .args(["pcb", "drc", "--format", "json", "--severity-all", "-o"])
            .arg(&report)
            .arg(&board)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        drc_places(&serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap())
    };
    mcp.tool(
        "place_component",
        json!({
            "board": board, "footprint": "Conn:Antenna_Module", "reference": "U1",
            "x": 15, "y": 15, "rotation": 90
        }),
    );
    let frozen = std::fs::read(fixtures.join("footprint_keepouts_drc_kicad10.json")).unwrap();
    let frozen = drc_places(&serde_json::from_slice(&frozen).unwrap());
    let rule = |rule: &str, places: &[(String, Vec<String>)]| {
        places.iter().filter(|(name, _)| name == rule).count()
    };
    assert_eq!(rule("items_not_allowed", &frozen), 1);
    // KiCad compares the placed zones with the library's as well.
    assert_eq!(rule("lib_footprint_mismatch", &frozen), 0);
    assert_eq!(drc(), frozen);
    // Control: the keepout leaves the track with the footprint, and returns.
    for (y, findings) in [(25, 0), (15, 1)] {
        mcp.tool(
            "move_component",
            json!({"board": board, "reference": "U1", "x": 15, "y": y}),
        );
        let places = drc();
        assert_eq!(rule("items_not_allowed", &places), findings, "{places:?}");
        assert_eq!(rule("lib_footprint_mismatch", &places), 0, "{places:?}");
    }
}

/// KiCad takes the outlines `add_board_outline_path` writes as valid boards, and
/// the tool recognises them after KiCad has saved them in its own way.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn outlines_of_any_shape_are_valid_boards_and_survive_kicad_upgrade() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("pcb_board");
    let run = |args: &[&str], board: &std::path::Path| {
        let result = Command::new(&kicad_cli).args(args).arg(board).output();
        let result = result.unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    let invalid_outlines = |board: &std::path::Path| {
        let report = board.with_extension("json");
        let output = report.to_str().unwrap();
        run(
            &[
                "pcb",
                "drc",
                "--format",
                "json",
                "--severity-all",
                "-o",
                output,
            ],
            board,
        );
        let report = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        drc_rules(&report).remove("invalid_outline").unwrap_or(0)
    };

    // A card with round corners and a round notch, given by points that are not
    // the middle of their arcs, and a round board.
    let card = json!([
        {"x": 0, "y": 2, "arc_through": {"x": 0.267949, "y": 1}}, {"x": 2, "y": 0},
        {"x": 58, "y": 0, "arc_through": {"x": 59.414214, "y": 0.585786}}, {"x": 60, "y": 2},
        {"x": 60, "y": 40}, {"x": 50, "y": 40}, {"x": 50, "y": 48}, {"x": 31.9, "y": 48},
        {"x": 31.9, "y": 41, "arc_through": {"x": 30.95, "y": 40.05}}, {"x": 30, "y": 41},
        {"x": 30, "y": 48}, {"x": 20, "y": 48}, {"x": 20, "y": 40}, {"x": 0, "y": 40}
    ]);
    let round = json!([
        {"x": 80, "y": 33.333333, "arc_through": {"x": 100, "y": 13.333333}},
        {"x": 120, "y": 33.333333, "arc_through": {"x": 100, "y": 53.333333}}
    ]);
    for (name, points, lines, arcs) in [("card", card, 11, 3), ("round", round, 0, 2)] {
        let board = empty_board_project(&area.path().join(name));
        let drawn = std::fs::read_to_string(&board).unwrap();
        let bare: Vec<&str> = drawn.lines().filter(|l| !l.contains("gr_rect")).collect();
        std::fs::write(&board, bare.join("\n")).unwrap();
        assert_eq!(invalid_outlines(&board), 1, "{name}: no outline yet");

        let request = json!({"board": board, "points": points});
        let added = body(&mcp.tool("add_board_outline_path", request.clone()));
        assert_eq!(added["line_count"], lines, "{added}");
        assert_eq!(added["arc_count"], arcs, "{added}");
        assert_eq!(invalid_outlines(&board), 0, "{name}");

        let written = std::fs::read_to_string(&board).unwrap();
        run(&["pcb", "upgrade", "--force"], &board);
        let saved = std::fs::read_to_string(&board).unwrap();
        assert_ne!(saved, written, "KiCad saved the board");
        let again = body(&mcp.tool("add_board_outline_path", request));
        assert_eq!(again["already_present"], true, "{again}");
        assert_eq!(std::fs::read_to_string(&board).unwrap(), saved);

        // Control: KiCad does report a second outline.
        mcp.tool(
            "add_board_outline",
            json!({"board": board, "x1": 10, "y1": 30, "x2": 110, "y2": 35}),
        );
        assert_ne!(invalid_outlines(&board), 0, "{name}: stacked");
    }
}

/// Inner copper added to a board with a stackup (#178) is still one stack once
/// KiCad has saved it: as many layers in the stackup as in the layer table, the
/// values as given, and each thickness in the Gerber job file.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn added_inner_copper_keeps_the_stackup_whole() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let board = area.path().join("board.kicad_pcb");
    let original = include_str!("../../konnect-sexp/tests/fixtures/ecc83-pp.kicad_pcb");
    std::fs::write(&board, original).unwrap();
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("pcb_board");

    let dielectric = |kind: &str, mm: f64, material: &str, er: f64, tan: f64| {
        json!({"type": kind, "thickness_mm": mm, "material": material,
               "epsilon_r": er, "loss_tangent": tan})
    };
    let four = json!({"board": board, "layer_name": "In1.Cu", "stackup": {
        "dielectrics": [
            dielectric("prepreg", 0.2104, "7628", 4.4, 0.02),
            dielectric("core", 1.065, "FR4 \"TG155\"", 4.6, 0.015),
            dielectric("prepreg", 0.2104, "7628", 4.4, 0.0),
        ],
        "copper_thickness_mm": [0.0152, 0.0175],
    }});
    let answer = body(&mcp.tool("add_layer", four));
    assert_eq!(
        answer["board_thickness_mm"],
        json!({"old": 1.6, "new": 1.6085})
    );
    kicad_saves(&kicad_cli, &board);
    let expected = [
        ("F.Mask", 0.01),
        ("F.Cu", 0.035),
        ("dielectric 1", 0.2104),
        ("In1.Cu", 0.0152),
        ("dielectric 2", 1.065),
        ("In2.Cu", 0.0175),
        ("dielectric 3", 0.2104),
        ("B.Cu", 0.035),
        ("B.Mask", 0.01),
    ]
    .map(|(name, mm)| (name.to_string(), mm));
    assert_eq!(saved_stack(&board), (4, 1.6085, expected.to_vec()));
    assert_eq!(
        job_file_stack(&kicad_cli, &board),
        (4, 1.6085, expected.map(|(_, mm)| Some(mm)).to_vec())
    );
    let saved = std::fs::read_to_string(&board).unwrap();
    for value in [
        "(material \"FR4 \\\"TG155\\\"\")",
        "(epsilon_r 4.6)",
        "(loss_tangent 0.015)",
        "(loss_tangent 0)",
    ] {
        assert!(saved.contains(value), "{value}");
    }

    // 4 -> 6 layers, with a second ply in a dielectric that stays.
    let two_plies = saved.replacen(
        "(loss_tangent 0.02)",
        "(loss_tangent 0.02) addsublayer (thickness 0.1) (material \"1080\") (epsilon_r 4.2) (loss_tangent 0.02)",
        1,
    );
    std::fs::write(&board, two_plies).unwrap();
    let six = json!({"board": board, "layer_name": "In4.Cu", "stackup": {
        "dielectrics": [
            dielectric("prepreg", 0.1, "2116", 4.16, 0.02),
            dielectric("core", 0.3, "FR4", 4.6, 0.02),
            dielectric("prepreg", 0.1, "2116", 4.16, 0.02),
        ],
        "copper_thickness_mm": [0.0152, 0.0152],
    }});
    // 1.6085, plus the ply of 0.1, less 0.2104, plus 0.5 and 0.0304.
    let answer = body(&mcp.tool("add_layer", six));
    assert_eq!(answer["board_thickness_mm"]["new"], 2.0285);
    kicad_saves(&kicad_cli, &board);
    let (copper, total, stack) = saved_stack(&board);
    assert_eq!((copper, total, stack.len()), (6, 2.0285, 13));
    assert_eq!(stack[2], ("dielectric 1".to_string(), 0.3104));
    let (copper, total, thicknesses) = job_file_stack(&kicad_cli, &board);
    assert_eq!((copper, total), (6, 2.0285));
    assert_eq!(thicknesses.len(), 14, "one for each ply: {thicknesses:?}");
    assert!(thicknesses.iter().all(Option::is_some), "{thicknesses:?}");

    // Control: the layer table alone. KiCad loads it and loses the stack.
    let table_only = original.replacen(
        "(2 \"B.Cu\"",
        "(4 \"In1.Cu\" signal)\n\t\t(6 \"In2.Cu\" signal)\n\t\t(2 \"B.Cu\"",
        1,
    );
    std::fs::write(&board, table_only).unwrap();
    kicad_saves(&kicad_cli, &board);
    let (copper, _, thicknesses) = job_file_stack(&kicad_cli, &board);
    assert_eq!(copper, 4);
    assert!(thicknesses.iter().all(Option::is_none), "{thicknesses:?}");
}

fn kicad_saves(kicad_cli: &str, board: &std::path::Path) {
    let before = std::fs::read(board).unwrap();
    let result = Command::new(kicad_cli)
        .args(["pcb", "upgrade", "--force"])
        .arg(board)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_ne!(std::fs::read(board).unwrap(), before, "KiCad saved it");
}

/// Copper count, board thickness, and the thickness of each stackup entry that
/// has one, a dielectric with all its plies.
fn saved_stack(board: &std::path::Path) -> (usize, f64, Vec<(String, f64)>) {
    let tree = konnect_sexp::parse_sexp(&std::fs::read_to_string(board).unwrap()).unwrap();
    let stackup = tree.find("setup").unwrap().find("stackup").unwrap();
    let stack = stackup
        .find_all("layer")
        .iter()
        .filter(|entry| entry.find("thickness").is_some())
        .map(|entry| {
            let plies = entry.find_all("thickness");
            let total = plies.iter().map(|ply| ply.get_f64(1).unwrap()).sum();
            let name = entry.get(1).unwrap().as_str().unwrap();
            (name.to_string(), konnect_sexp::geometry::round6(total))
        })
        .collect();
    (
        konnect_sexp::layers::copper_layer_count(&tree),
        tree.find("general").unwrap().find_f64("thickness").unwrap(),
        stack,
    )
}

/// The same from the Gerber job file KiCad writes for the board, one thickness
/// for each copper, mask and dielectric ply.
fn job_file_stack(kicad_cli: &str, board: &std::path::Path) -> (u64, f64, Vec<Option<f64>>) {
    let out = tempfile::tempdir().unwrap();
    let result = Command::new(kicad_cli)
        .args(["pcb", "export", "gerbers", "-o"])
        .arg(out.path())
        .arg(board)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let job = std::fs::read_dir(out.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "gbrjob"))
        .expect("a Gerber job file");
    let job: Value = serde_json::from_slice(&std::fs::read(job).unwrap()).unwrap();
    (
        job["GeneralSpecs"]["LayerNumber"].as_u64().unwrap(),
        job["GeneralSpecs"]["BoardThickness"].as_f64().unwrap(),
        job["MaterialStackup"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| {
                let kind = entry["Type"].as_str();
                matches!(kind, Some("Copper" | "Dielectric" | "SolderMask"))
            })
            .map(|entry| entry["Thickness"].as_f64())
            .collect(),
    )
}

/// The properties and hidden pins `create_symbol` writes keep their KiCad
/// meaning, and a placed copy agrees with its library.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn symbol_properties_and_hidden_pins_survive_kicad_upgrade_and_erc() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let project = area.path().join("p");
    let library = project.join("Parts.kicad_sym");
    let schematic = project.join("p.kicad_sch");
    let args = std::fs::read(fixtures.join("symbol_properties.args.json")).unwrap();
    let mut args: Value = serde_json::from_slice(&args).unwrap();
    args["library_path"] = json!(library);
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("sch_components");
    mcp.tool("create_project", json!({"name": "p", "path": project}));
    mcp.tool("create_symbol", args);

    let upgraded = |name: &str| {
        let output = area.path().join(name);
        let result = Command::new(&kicad_cli)
            .args(["sym", "upgrade", "--force", "--output"])
            .arg(&output)
            .arg(&library)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        kicad_text(&output)
    };
    let frozen = kicad_text(&fixtures.join("symbol_properties_kicad10.kicad_sym"));
    assert_eq!(upgraded("Up.kicad_sym"), frozen);
    // Negative control: a pin shown before the upgrade shows after it.
    let written = std::fs::read_to_string(&library).unwrap();
    let shown = written.replacen("\n      (hide yes)", "", 1);
    assert_ne!(shown, written);
    std::fs::write(&library, shown).unwrap();
    assert_ne!(upgraded("Shown.kicad_sym"), frozen);
    std::fs::write(&library, &written).unwrap();

    mcp.tool(
        "register_symbol_library",
        json!({"library_path": library, "nickname": "Parts", "scope": "project", "project": project}),
    );
    for (reference, x) in [("U1", 50.8), ("U2", 101.6)] {
        let placed = body(&mcp.tool(
            "add_schematic_component",
            json!({"schematic": schematic, "lib_id": "Parts:Sensor", "reference": reference, "x": x, "y": 50.8}),
        ));
        assert_eq!(placed["footprint"], "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm");
    }
    let erc = || {
        let path = area.path().join("erc.json");
        let result = Command::new(&kicad_cli)
            .args(["sch", "erc", "--format", "json", "--severity-all", "-o"])
            .arg(&path)
            .arg(&schematic)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        erc_places(&serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
    };
    let frozen = std::fs::read(fixtures.join("symbol_properties_erc_kicad10.json")).unwrap();
    let frozen = erc_places(&serde_json::from_slice(&frozen).unwrap());
    assert!(!frozen.iter().any(|(rule, _)| rule == "lib_symbol_mismatch"));
    assert_eq!(erc(), frozen);
    // Control: KiCad compares the field, and reports both placed copies.
    std::fs::write(&library, written.replace("SENS-1", "SENS-2")).unwrap();
    let changed = erc();
    let mismatches = changed
        .iter()
        .filter(|(rule, _)| rule == "lib_symbol_mismatch");
    assert_eq!(mismatches.count(), 2, "{changed:?}");

    // The hidden `power_in` pins join one net by name; the stacked ground
    // joins the pin it sits on.
    let netlist = area.path().join("p.net");
    let result = Command::new(&kicad_cli)
        .args(["sch", "export", "netlist", "-o"])
        .arg(&netlist)
        .arg(&schematic)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let netlist = konnect_sexp::parse_sexp(&kicad_text(&netlist)).unwrap();
    let net_of = |pin: [&str; 2]| {
        let nets = netlist.find("nets").unwrap().find_all("net").into_iter();
        let mut nets = nets.filter(|net| {
            let mut nodes = net.find_all("node").into_iter();
            nodes.any(|node| ["ref", "pin"].map(|tag| node.find_str(tag).unwrap()) == pin)
        });
        nets.next().unwrap().find_str("name").unwrap().to_string()
    };
    assert_eq!(net_of(["U1", "5"]), "VDDIO");
    assert_eq!(net_of(["U2", "5"]), "VDDIO");
    assert_eq!(net_of(["U1", "3"]), net_of(["U1", "2"]));
}

/// What `edit_library_symbol` writes keeps its KiCad meaning, and KiCad shows a
/// parent's value where a derived symbol has none of its own.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn edited_symbol_properties_survive_kicad_upgrade_and_erc() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let project = area.path().join("p");
    let library = project.join("Parts.kicad_sym");
    let schematic = project.join("p.kicad_sch");
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("sch_components");
    mcp.tool("create_project", json!({"name": "p", "path": project}));
    std::fs::copy(fixtures.join("symbol_edit_source.kicad_sym"), &library).unwrap();
    let edit = |mcp: &mut Mcp, mut args: Value| {
        args["library_path"] = json!(library);
        let response = body(&mcp.tool("edit_library_symbol", args));
        assert_eq!(response["changed"], true, "{response}");
        response
    };
    let edits = std::fs::read(fixtures.join("symbol_edit.args.json")).unwrap();
    for args in serde_json::from_slice::<Vec<Value>>(&edits).unwrap() {
        edit(&mut mcp, args);
    }

    let output = area.path().join("Up.kicad_sym");
    let result = Command::new(&kicad_cli)
        .args(["sym", "upgrade", "--force", "--output"])
        .arg(&output)
        .arg(&library)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        kicad_text(&output),
        kicad_text(&fixtures.join("symbol_edit_kicad10.kicad_sym"))
    );

    mcp.tool(
        "register_symbol_library",
        json!({"library_path": library, "nickname": "Parts", "scope": "project", "project": project}),
    );
    for (reference, symbol, x) in [("U1", "Base", 50.8), ("U2", "Derived", 101.6)] {
        mcp.tool(
            "add_schematic_component",
            json!({"schematic": schematic, "lib_id": format!("Parts:{symbol}"), "reference": reference, "x": x, "y": 50.8}),
        );
    }
    let erc = || {
        let path = area.path().join("erc.json");
        let result = Command::new(&kicad_cli)
            .args(["sch", "erc", "--format", "json", "--severity-all", "-o"])
            .arg(&path)
            .arg(&schematic)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        erc_places(&serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
    };
    let mismatches = |places: &[(String, Vec<String>)]| {
        let rules = places.iter().map(|(rule, _)| rule);
        rules.filter(|rule| *rule == "lib_symbol_mismatch").count()
    };
    let frozen = std::fs::read(fixtures.join("symbol_edit_erc_kicad10.json")).unwrap();
    let frozen = erc_places(&serde_json::from_slice(&frozen).unwrap());
    assert!(!frozen.is_empty());
    assert_eq!(mismatches(&frozen), 0);
    assert_eq!(erc(), frozen);

    // `Derived` has no `Manufacturer`, yet KiCad finds both copies out of date,
    // until they are refreshed as the response says.
    edit(
        &mut mcp,
        json!({"symbol_name": "Base", "properties": {"fields": {"Manufacturer": "Other"}}}),
    );
    assert_eq!(mismatches(&erc()), 2);
    mcp.tool(
        "update_symbols_from_library",
        json!({"schematic": schematic}),
    );
    assert_eq!(erc(), frozen);
    // Without its own copies `Derived` shows the same values from `Base`.
    let response = edit(
        &mut mcp,
        json!({"symbol_name": "Derived", "properties": {"footprint": ""}, "remove_fields": ["MPN"]}),
    );
    assert_eq!(
        response["inherited_fields"],
        json!([
            {"name": "Footprint", "value": "Package_DIP:DIP-8_W7.62mm", "from": "Base"},
            {"name": "MPN", "value": "B-2", "from": "Base"}
        ])
    );
    assert_eq!(erc(), frozen);
    // An empty user field hides the parent's.
    edit(
        &mut mcp,
        json!({"symbol_name": "Derived", "properties": {"fields": {"MPN": ""}}}),
    );
    assert_eq!(mismatches(&erc()), 1);
}

/// What `edit_library_symbol` does to pins keeps its KiCad meaning, and the
/// placed parts agree with the library once they are refreshed.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn edited_symbol_pins_survive_kicad_upgrade_and_erc() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let area = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let project = area.path().join("p");
    let library = project.join("Parts.kicad_sym");
    let schematic = project.join("p.kicad_sch");
    let mut mcp = Mcp::spawn_with_home(&kicad_cli, Some(&area.path().join("home")));
    mcp.load("library");
    mcp.load("sch_components");
    mcp.tool("create_project", json!({"name": "p", "path": project}));
    std::fs::copy(fixtures.join("symbol_pin_edit_source.kicad_sym"), &library).unwrap();
    mcp.tool(
        "register_symbol_library",
        json!({"library_path": library, "nickname": "Parts", "scope": "project", "project": project}),
    );
    for (reference, symbol, unit, x) in [
        ("U1", "Dual", 1, 50.8),
        ("U1", "Dual", 2, 88.9),
        ("U2", "DualX", 1, 127.0),
        ("U3", "Solo", 1, 165.1),
        ("U4", "SoloX", 1, 203.2),
    ] {
        mcp.tool(
            "add_schematic_component",
            json!({"schematic": schematic, "lib_id": format!("Parts:{symbol}"), "reference": reference, "unit": unit, "x": x, "y": 50.8}),
        );
    }
    let erc = || {
        let path = area.path().join("erc.json");
        let result = Command::new(&kicad_cli)
            .args(["sch", "erc", "--format", "json", "--severity-all", "-o"])
            .arg(&path)
            .arg(&schematic)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        erc_places(&serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
    };
    let mismatches = |places: &[(String, Vec<String>)]| {
        let rules = places.iter().map(|(rule, _)| rule);
        rules.filter(|rule| *rule == "lib_symbol_mismatch").count()
    };
    assert_eq!(mismatches(&erc()), 0);

    let edits = std::fs::read(fixtures.join("symbol_pin_edit.args.json")).unwrap();
    for mut args in serde_json::from_slice::<Vec<Value>>(&edits).unwrap() {
        args["library_path"] = json!(library);
        let response = body(&mcp.tool("edit_library_symbol", args));
        let moved = response["moved_pins"].as_array().unwrap();
        assert!(!moved.is_empty(), "{response}");
    }
    let output = area.path().join("Up.kicad_sym");
    let result = Command::new(&kicad_cli)
        .args(["sym", "upgrade", "--force", "--output"])
        .arg(&output)
        .arg(&library)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        kicad_text(&output),
        kicad_text(&fixtures.join("symbol_pin_edit_kicad10.kicad_sym"))
    );

    // KiCad compares pin positions and numbers of the two one-unit parts.
    assert_eq!(mismatches(&erc()), 2);
    let update = |mcp: &mut Mcp, allow: bool| {
        body(&mcp.tool(
            "update_symbols_from_library",
            json!({"schematic": schematic, "allow_pin_moves": allow}),
        ))
    };
    let refused = update(&mut mcp, false);
    assert_eq!(refused["updated_count"], 0, "{refused}");
    assert_eq!(refused["pins_moved"].as_array().unwrap().len(), 4);
    assert_eq!(update(&mut mcp, true)["updated_count"], 4);
    let frozen = std::fs::read(fixtures.join("symbol_pin_edit_erc_kicad10.json")).unwrap();
    let frozen = erc_places(&serde_json::from_slice(&frozen).unwrap());
    assert_eq!(mismatches(&frozen), 0);
    assert!(!frozen.is_empty());
    assert_eq!(erc(), frozen);
}

/// Each ERC violation's rule and places. Whether the footprint's library is
/// installed depends on the host, so that rule is left out. Before 10.0.7 KiCad
/// wrote these positions 100 times too small (`erc_coordinate_scale.README.md`).
fn erc_places(report: &Value) -> Vec<(String, Vec<String>)> {
    let sheets = report["sheets"].as_array().unwrap();
    let version = report["kicad_version"].as_str().unwrap();
    let version: Vec<u32> = version
        .split('.')
        .map(|part| part.parse().unwrap())
        .collect();
    let scale = if version < vec![10, 0, 7] { 100.0 } else { 1.0 };
    let mut violations: Vec<Value> = sheets
        .iter()
        .flat_map(|sheet| sheet["violations"].as_array().unwrap())
        .filter(|violation| violation["type"] != "footprint_link_issues")
        .cloned()
        .collect();
    for violation in &mut violations {
        for item in violation["items"].as_array_mut().unwrap() {
            for axis in ["x", "y"] {
                let position = item["pos"][axis].as_f64().unwrap() * scale;
                item["pos"][axis] = json!((position * 1e4).round() / 1e4);
            }
        }
    }
    drc_places(&json!({ "violations": violations }))
}

#[test]
fn erc_places_agree_across_the_kicad_10_0_7_coordinate_fix() {
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let places = |name: &str| {
        let report = std::fs::read(fixtures.join(name)).unwrap();
        erc_places(&serde_json::from_slice(&report).unwrap())
    };
    let fixed = places("erc_coordinate_scale_kicad10_0_7.json");
    assert!(!fixed.is_empty());
    assert_eq!(places("erc_coordinate_scale_kicad10_0_6.json"), fixed);
}

/// Each violation's rule and where its items are. KiCad translates the item
/// descriptions, so those cannot name the parts.
fn drc_places(report: &Value) -> Vec<(String, Vec<String>)> {
    let violations = report["violations"].as_array().unwrap();
    let mut places: Vec<_> = violations
        .iter()
        .map(|violation| {
            let items = violation["items"].as_array().unwrap();
            let at = |item: &Value, axis: &str| item["pos"][axis].as_f64().unwrap();
            let mut positions: Vec<_> = items
                .iter()
                .map(|item| format!("{},{}", at(item, "x"), at(item, "y")))
                .collect();
            positions.sort_unstable();
            (violation["type"].as_str().unwrap().to_string(), positions)
        })
        .collect();
    places.sort();
    places
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn placement_courtyards_agree_with_real_kicad_on_rotated_demo_board() {
    let cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("ecc83-pp.kicad_pcb");
    let original = include_bytes!("../../konnect-sexp/tests/fixtures/ecc83-pp.kicad_pcb");
    std::fs::write(&board, original).unwrap();
    let report = dir.path().join("drc.json");
    let native = Command::new(&cli)
        .args(["pcb", "drc", "--format", "json", "-o"])
        .arg(&report)
        .arg(&board)
        .output()
        .unwrap();
    assert!(native.status.success(), "{native:?}");
    let drc: Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert!(drc["violations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|violation| violation["type"] != "courtyards_overlap"));

    let mut mcp = Mcp::spawn(&cli);
    mcp.load("placement");
    let score = body(&mcp.tool("score_placement", json!({"board": board})));
    assert!(
        score["hard_failures"]
            .as_array()
            .unwrap()
            .iter()
            .all(|failure| failure["kind"] != "courtyard_overlap"),
        "{score}"
    );
    assert_eq!(std::fs::read(&board).unwrap(), original);
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn numbered_component_conflicts_preserve_real_kicad_netlist() {
    let cli = find_kicad_cli().expect("KiCad CLI required for reference collision workflow");
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("references");
    let schematic = project.join("references.kicad_sch");
    let mut mcp = Mcp::spawn(&cli);
    mcp.tool(
        "create_project",
        json!({"name": "references", "path": project}),
    );
    mcp.load("sch_components");
    mcp.load("sch_batch");
    mcp.load("templates");

    for (lib_id, reference, x) in [("Device:R", "R1", 75.0), ("Device:C", "C1", 90.0)] {
        mcp.tool(
            "add_schematic_component",
            json!({
                "schematic": schematic, "lib_id": lib_id, "reference": reference, "x": x, "y": 100.0
            }),
        );
    }
    let references = |name: &str| {
        let destination = root.path().join(name);
        let output = Command::new(&cli)
            .args(["sch", "export", "netlist", "--format", "kicadsexpr", "-o"])
            .arg(&destination)
            .arg(&schematic)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let source = std::fs::read_to_string(destination).unwrap();
        let tree = konnect_sexp::parse_sexp(&source).unwrap();
        let mut references = tree
            .find("components")
            .unwrap()
            .find_all("comp")
            .iter()
            .map(|part| part.find_str("ref").unwrap().to_owned())
            .collect::<Vec<_>>();
        references.sort_unstable();
        references
    };

    assert_eq!(references("before.net"), ["C1", "R1"]);
    let before = std::fs::read(&schematic).unwrap();
    let rejected = mcp.request("tools/call", json!({
        "name": "edit_schematic_component",
        "arguments": {"schematic": schematic, "reference": "C1", "new_reference": "R1", "value": "22u"}
    }));
    assert_eq!(rejected["result"]["isError"], true, "{rejected}");
    assert_eq!(
        body(&rejected["result"])["error"]["kind"],
        "reference_conflict"
    );
    assert_eq!(std::fs::read(&schematic).unwrap(), before);
    assert_eq!(references("after_refusal.net"), ["C1", "R1"]);

    let batch = body(&mcp.tool(
        "batch_place_components",
        json!({
            "schematic": schematic, "components": [
                {"lib_id": "Device:R", "reference": "R2", "x": 105.0, "y": 100.0},
                {"lib_id": "Device:R", "reference": "R2", "x": 120.0, "y": 100.0}
            ]
        }),
    ));
    assert_eq!(batch["placed_count"], 1, "{batch}");
    assert_eq!(
        batch["failures"][0]["kind"], "reference_conflict",
        "{batch}"
    );

    for x in [135.0, 150.0] {
        mcp.tool(
            "apply_template",
            json!({
                "schematic": schematic, "template_id": "led_indicator",
                "ref_start": 1, "position_x": x, "position_y": 100.0
            }),
        );
    }
    assert_eq!(
        references("after_placements.net"),
        ["C1", "D1", "D2", "R1", "R2", "R3", "R4"]
    );
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn repeated_project_snapshots_publish_distinct_native_pdfs() {
    let cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let directory = tempfile::tempdir().unwrap();
    let fixture_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let schematic = directory.path().join("snapshot.kicad_sch");
    let board = directory.path().join("snapshot.kicad_pcb");
    std::fs::copy(fixture_dir.join("ecc83_multiunit.kicad_sch"), &schematic).unwrap();
    std::fs::copy(
        fixture_dir.join("specctra_soic8_roundrect.kicad_pcb"),
        &board,
    )
    .unwrap();
    let output = directory.path().join("checkpoints");
    let mut mcp = Mcp::spawn(&cli);
    let mut artifacts = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let result = body(&mcp.tool(
            "snapshot_project",
            json!({
                "schematic": schematic, "pcb": board, "output_dir": output, "label": "board-v1"
            }),
        ));
        for field in ["snapshot", "pcb_snapshot"] {
            let pdf = std::path::PathBuf::from(result[field].as_str().expect(field));
            assert_eq!(
                pdf.parent().unwrap().canonicalize().unwrap(),
                output.canonicalize().unwrap()
            );
            assert!(
                std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"),
                "{pdf:?}"
            );
            assert!(artifacts.insert(pdf));
        }
    }
    let partial = mcp.request(
        "tools/call",
        json!({"name": "snapshot_project", "arguments": {
            "schematic": schematic, "pcb": directory.path().join("missing.kicad_pcb"),
            "output_dir": output, "label": "board-v1"
        }}),
    );
    assert_eq!(partial["result"]["isError"], true, "{partial}");
    let report = body(&partial["result"]);
    assert_eq!(report["artifacts_written"], json!([report["snapshot"]]));
    let pdf = std::path::PathBuf::from(report["snapshot"].as_str().unwrap());
    assert!(std::fs::read(pdf).unwrap().starts_with(b"%PDF-"));
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn fabrication_and_document_exports_through_mcp() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let dir = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let board = dir.path().join("fabrication.kicad_pcb");
    let schematic = dir.path().join("document.kicad_sch");
    std::fs::copy(fixtures.join("specctra_soic8_roundrect.kicad_pcb"), &board).unwrap();
    std::fs::copy(fixtures.join("ecc83_multiunit.kicad_sch"), &schematic).unwrap();

    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.load("pcb_export");
    mcp.load("sch_export");

    let placement = dir.path().join("placement.csv");
    let response = body(&mcp.tool(
        "export_position_file",
        json!({"board":board,"output":placement,"side":"front","format":"csv"}),
    ));
    assert_eq!(response["output"], json!(placement));
    let csv = std::fs::read_to_string(placement).unwrap();
    let mut references: Vec<_> = csv
        .lines()
        .skip(1)
        .map(|line| line.split(',').next().unwrap().trim_matches('"'))
        .collect();
    references.sort_unstable();
    assert_eq!(references, ["U1", "U2"]);

    for (tool, filename, format, signature, payload) in [
        (
            "export_3d",
            "board.step",
            Some("step"),
            b"ISO-10303-21;".as_slice(),
            b"MANIFOLD_SOLID_BREP".as_slice(),
        ),
        (
            "export_3d",
            "board.wrl",
            Some("vrml"),
            b"#VRML V2.0".as_slice(),
            b"coordIndex".as_slice(),
        ),
        (
            "export_gencad",
            "board.cad",
            None,
            b"$HEADER".as_slice(),
            b"COMPONENT \"U1\"".as_slice(),
        ),
        (
            "export_ipc2581",
            "board.xml",
            None,
            b"<IPC-2581 ".as_slice(),
            b"refDes=\"U1\"".as_slice(),
        ),
        (
            "export_odb",
            "board.zip",
            None,
            b"PK\x03\x04".as_slice(),
            b"steps/pcb/profile".as_slice(),
        ),
    ] {
        let output = dir.path().join(filename);
        std::fs::write(&output, b"previous ordinary export").unwrap();
        let mut args = json!({"board":board,"output":output});
        if let Some(format) = format {
            args["format"] = json!(format);
        }
        let response = body(&mcp.tool(tool, args));
        assert_eq!(response["output"], json!(output), "{tool} {filename}");
        let contents = std::fs::read(&output).unwrap_or_else(|error| panic!("{filename}: {error}"));
        for expected in [signature, payload] {
            assert!(
                contents
                    .windows(expected.len())
                    .any(|bytes| bytes == expected),
                "missing {} in {filename}",
                String::from_utf8_lossy(expected)
            );
        }
    }

    let compressed_ipc = dir.path().join("packed-ipc.xml");
    mcp.tool(
        "export_ipc2581",
        json!({"board":board,"output":compressed_ipc,"compress":true}),
    );
    assert!(std::fs::read(compressed_ipc)
        .unwrap()
        .starts_with(b"PK\x03\x04"));

    let odb_dir = dir.path().join("odb-directory");
    std::fs::create_dir(&odb_dir).unwrap();
    mcp.tool(
        "export_odb",
        json!({"board":board,"output":odb_dir,"compression":"none"}),
    );
    assert!(odb_dir.join("steps/pcb/profile").is_file());

    let dxf_dir = dir.path().join("dxf");
    std::fs::create_dir(&dxf_dir).unwrap();
    let keep = dxf_dir.join("keep.txt");
    std::fs::write(&keep, b"unrelated output directory contents").unwrap();
    let response = body(&mcp.tool(
        "export_dxf",
        json!({"board":board,"output_dir":dxf_dir,"layers":["Edge.Cuts"]}),
    ));
    let files = response["files"].as_array().expect("DXF file inventory");
    assert_eq!(files.len(), 2);
    assert_eq!(
        std::fs::read(&keep).unwrap(),
        b"unrelated output directory contents"
    );
    let dxf_name = files
        .iter()
        .filter_map(Value::as_str)
        .find(|name| name.ends_with(".dxf"))
        .expect("DXF layer file");
    let dxf = std::fs::read_to_string(dxf_dir.join(dxf_name)).unwrap();
    assert!(dxf.lines().any(|line| line.trim() == "ENTITIES"));
    assert_eq!(dxf.lines().filter(|line| line.trim() == "LINE").count(), 4);

    let pdf = dir.path().join("schematic.pdf");
    let response = body(&mcp.tool(
        "export_schematic_pdf",
        json!({"schematic":schematic,"output":pdf}),
    ));
    assert_eq!(response["exported"], json!(pdf));
    assert!(std::fs::read(pdf).unwrap().starts_with(b"%PDF-"));
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn schematic_audits_agree_with_native_bom_references_and_counts() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let dir = tempfile::tempdir().unwrap();
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    for name in [
        "complex_hierarchy.kicad_pro",
        "complex_hierarchy.kicad_sch",
        "ampli_ht.kicad_sch",
    ] {
        std::fs::copy(
            fixtures.join("project_ownership").join(name),
            dir.path().join(name),
        )
        .unwrap();
    }
    let ecc_dir = dir.path().join("ecc83");
    std::fs::create_dir(&ecc_dir).unwrap();
    let ecc = ecc_dir.join("ecc83-pp.kicad_sch");
    std::fs::copy(fixtures.join("ecc83_multiunit.kicad_sch"), &ecc).unwrap();
    let complex = dir.path().join("complex_hierarchy.kicad_sch");
    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.load("design_review");
    for (schematic, scope, expected_count) in [(&complex, "hierarchy", 68), (&ecc, "file", 11)] {
        let output = schematic.with_extension("csv");
        let native = Command::new(&kicad_cli)
            .args(["sch", "export", "bom", "--output"])
            .arg(&output)
            .args(["--fields", "Reference", "--labels", "Refs"])
            .arg(schematic)
            .output()
            .unwrap();
        assert!(
            native.status.success(),
            "{}",
            String::from_utf8_lossy(&native.stderr)
        );
        let csv = std::fs::read_to_string(output).unwrap();
        let references: Vec<_> = csv.lines().skip(1).collect();
        assert_eq!(references.len(), expected_count, "{csv}");
        let report = body(&mcp.tool(
            "check_bom_health",
            json!({"schematic": schematic, "schematic_scope": scope}),
        ));
        assert_eq!(report["total_components"], references.len(), "{report}");
        if scope == "hierarchy" {
            assert!(references
                .iter()
                .any(|entry| entry.trim_matches('"') == "U301"));
            let decoupling = body(&mcp.tool(
                "audit_decoupling",
                json!({"schematic": schematic, "schematic_scope": scope}),
            ));
            assert!(
                decoupling["findings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|finding| {
                        finding["component"] == "U301"
                            && finding["sheet_instance_path"]
                                .as_str()
                                .unwrap()
                                .ends_with("4b3a13a4/")
                    }),
                "{decoupling}"
            );
        }
    }
}

#[test]
#[ignore = "requires kicad-cli and standard symbol libraries; run via e2e workflow"]
fn native_assembly_attributes_survive_real_kicad_bom_export() {
    let kicad_cli = find_kicad_cli().expect("kicad-cli not found; set KICAD_CLI or install KiCad");
    let dir = tempfile::tempdir().unwrap();
    let sch = dir.path().join("ecc83-pp.kicad_sch");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../konnect-core/tests/fixtures/ecc83_multiunit.kicad_sch"),
        &sch,
    )
    .unwrap();
    let export_references = |name: &str| {
        let output_path = dir.path().join(name);
        let output = Command::new(&kicad_cli)
            .args(["sch", "export", "bom", "--output"])
            .arg(&output_path)
            .args([
                "--fields",
                "Reference",
                "--labels",
                "Reference",
                "--group-by",
                "Reference",
                "--string-delimiter",
                "\"",
                "--exclude-dnp",
            ])
            .arg(&sch)
            .output()
            .expect("failed to run KiCad BOM exporter");
        assert!(
            output.status.success(),
            "KiCad BOM export failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read_to_string(output_path)
            .unwrap()
            .lines()
            .skip(1)
            .map(|line| line.trim_matches('"').to_string())
            .collect::<Vec<_>>()
    };
    let resistor_control = "R1-R4";
    let before = export_references("before.csv");
    assert!(
        before.iter().any(|reference| reference == "U1"),
        "{before:?}"
    );
    assert!(
        before.iter().any(|reference| reference == resistor_control),
        "{before:?}"
    );

    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.load("sch_components");
    mcp.tool(
        "edit_schematic_component",
        json!({"schematic": sch.to_string_lossy(), "reference": "U1", "dnp": true}),
    );
    let saved = std::fs::read_to_string(&sch).unwrap();
    let tree = konnect_sexp::parse_sexp(&saved).unwrap();
    let units: Vec<_> = tree
        .find_all("symbol")
        .into_iter()
        .filter(|symbol| {
            symbol.find_all("property").iter().any(|property| {
                property.get(1).and_then(|value| value.as_str()) == Some("Reference")
                    && property.get(2).and_then(|value| value.as_str()) == Some("U1")
            })
        })
        .collect();
    assert_eq!(units.len(), 3, "all three U1 units must remain placed");
    for unit in units {
        assert_eq!(unit.find_str("dnp"), Some("yes"));
    }
    let after = export_references("after.csv");
    assert!(
        !after.iter().any(|reference| reference == "U1"),
        "{after:?}"
    );
    assert!(
        after.iter().any(|reference| reference == resistor_control),
        "{after:?}"
    );

    let project = dir.path().join("mounting-hole");
    mcp.tool(
        "create_project",
        json!({"name": "mounting-hole", "path": project.to_string_lossy()}),
    );
    let hole_sch = project.join("mounting-hole.kicad_sch");
    mcp.tool(
        "add_schematic_component",
        json!({"schematic": hole_sch.to_string_lossy(), "lib_id": "Mechanical:MountingHole",
            "reference": "H1", "x": 100.0, "y": 100.0}),
    );
    let saved = std::fs::read_to_string(hole_sch).unwrap();
    let tree = konnect_sexp::parse_sexp(&saved).unwrap();
    let placed = tree.find_all("symbol");
    assert_eq!(placed.len(), 1);
    let library = tree
        .find("lib_symbols")
        .unwrap()
        .find_all("symbol")
        .into_iter()
        .find(|symbol| {
            symbol.get(1).and_then(|value| value.as_str()) == Some("Mechanical:MountingHole")
        })
        .expect("the real installed MountingHole definition must be embedded");
    for symbol in [library, placed[0]] {
        assert_eq!(symbol.find_str("in_bom"), Some("no"));
        assert_eq!(symbol.find_str("on_board"), Some("yes"));
    }
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn selected_layer_pcb_svg_export_through_mcp() {
    let Some(kicad_cli) = find_kicad_cli() else {
        panic!("kicad-cli not found — set KICAD_CLI or install KiCAD (this test is e2e-only)");
    };
    // KiCad 10-reserialized fixture with a board-owned F.SilkS line and an
    // Edge.Cuts outline; see its README for the source and geometry.
    let board = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../konnect-core/tests/fixtures/drc_ownership_j1.kicad_pcb");
    let dir = tempfile::tempdir().unwrap();
    let both_path = dir.path().join("silk-and-edge.svg");
    let silk_path = dir.path().join("silk-only.svg");
    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.load("pcb_export");

    let both = body(&mcp.tool(
        "export_svg",
        json!({
            "board": board.to_string_lossy(),
            "output": both_path.to_string_lossy(),
            "layers": ["F.SilkS", "Edge.Cuts"]
        }),
    ));
    assert_eq!(both["success"], true, "{both}");
    let both_svg = std::fs::read_to_string(&both_path)
        .expect("selected-layer SVG was not written")
        .replace("\r\n", "\n");
    assert!(both_svg.contains("<svg") && both_svg.contains("</svg>"));
    assert!(both_svg.contains("M125.0000 60.0000\nL135.0000 60.0000"));
    assert!(both_svg.contains("M120.0000 56.5000\nL160.0000 56.5000"));

    let silk = body(&mcp.tool(
        "export_svg",
        json!({
            "board": board.to_string_lossy(),
            "output": silk_path.to_string_lossy(),
            "layers": ["F.SilkS"]
        }),
    ));
    assert_eq!(silk["success"], true, "{silk}");
    let silk_svg = std::fs::read_to_string(&silk_path)
        .expect("silkscreen SVG was not written")
        .replace("\r\n", "\n");
    assert!(silk_svg.contains("<svg") && silk_svg.contains("</svg>"));
    assert!(silk_svg.contains("M125.0000 60.0000\nL135.0000 60.0000"));
    assert!(!silk_svg.contains("M120.0000 56.5000\nL160.0000 56.5000"));
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn default_front_view_pcb_exports_through_mcp() {
    let cli = find_kicad_cli().expect("KiCad CLI required");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../konnect-core/tests/fixtures/drc_ownership_j1.kicad_pcb");
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("source.kicad_pcb");
    let original_board = std::fs::read_to_string(fixture)
        .unwrap()
        .replace(r#""F.Silkscreen""#, r#""Front legend custom""#);
    std::fs::write(&board, &original_board).unwrap();
    let library = dir.path().join("sibling.kicad_mod");
    std::fs::write(&library, r#"(footprint "existing")"#).unwrap();
    let mut mcp = Mcp::spawn(&cli);
    mcp.load("pcb_export");
    for (tool, name, magic) in [
        ("export_svg", "front.svg", b"<?xml".as_slice()),
        ("export_pdf", "front.pdf", b"%PDF-".as_slice()),
    ] {
        let output = dir.path().join(name);
        let response = body(&mcp.tool(tool, json!({"board":board,"output":output})));
        assert_eq!(response["success"], true, "{response}");
        assert_eq!(
            response["layers_used"],
            json!(["F.Cu", "F.Paste", "F.SilkS", "F.Mask", "Edge.Cuts"])
        );
        assert!(std::fs::read(&output).unwrap().starts_with(magic));

        let refused = mcp.request(
            "tools/call",
            json!({"name":tool,"arguments":{"board":board,"output":board}}),
        );
        assert_eq!(refused["result"]["isError"], true, "{refused}");
        assert_eq!(std::fs::read_to_string(&board).unwrap(), original_board);

        for args in [
            json!({"board":board,"output":library}),
            json!({"board":board,"output":output,"layers":["F.Cu", "not-a-layer"]}),
            json!({"board":board,"output":output,"layers":["F.Cu", "In1.Cu"]}),
        ] {
            let refused = mcp.request("tools/call", json!({"name":tool,"arguments":args}));
            assert_eq!(refused["result"]["isError"], true, "{refused}");
        }
        assert_eq!(
            std::fs::read_to_string(&library).unwrap(),
            r#"(footprint "existing")"#
        );
    }
    let alias = dir.path().join("alias.svg");
    let response = body(&mcp.tool(
        "export_svg",
        json!({
            "board":board,"output":alias,"layers":["Front legend custom"],
        }),
    ));
    assert_eq!(response["layers_used"], json!(["F.SilkS"]));
    let source = std::fs::read_to_string(alias)
        .unwrap()
        .replace("\r\n", "\n");
    assert!(source.contains("M125.0000 60.0000\nL135.0000 60.0000"));
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn named_schematic_svg_reports_root_and_hierarchy_outputs() {
    let cli = find_kicad_cli().expect("KiCad CLI required");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../konnect-core/tests/fixtures/sheet_pin_edges/sheet_pin_edges.kicad_sch");
    let dir = tempfile::tempdir().unwrap();
    let root_output = dir.path().join("custom.svg");
    let mut mcp = Mcp::spawn(&cli);
    mcp.load("sch_export");
    let response = body(&mcp.tool(
        "export_schematic_svg",
        json!({"schematic":fixture,"output":root_output}),
    ));
    assert_eq!(response["exported"], json!(root_output));
    let files = response["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{response}");
    assert_eq!(files[0], json!(root_output));
    for output in files {
        let source = std::fs::read_to_string(output.as_str().unwrap()).unwrap();
        assert!(source.contains("<svg") && source.contains("</svg>"));
    }
    assert!(!dir.path().join("sheet_pin_edges.svg").exists());

    let child = std::path::Path::new(files[1].as_str().unwrap());
    assert_eq!(child.parent(), Some(dir.path()));
    std::fs::write(child, "existing child contents").unwrap();
    let original_root = std::fs::read(&root_output).unwrap();
    let refused = mcp.request(
        "tools/call",
        json!({
            "name":"export_schematic_svg",
            "arguments":{"schematic":fixture,"output":root_output}
        }),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(
        std::fs::read_to_string(child).unwrap(),
        "existing child contents"
    );
    assert_eq!(std::fs::read(root_output).unwrap(), original_root);
    let alias = tempfile::tempdir().unwrap();
    let child_name = child.file_name().unwrap();
    let refused = mcp.request(
        "tools/call",
        json!({
            "name":"export_schematic_svg",
            "arguments":{"schematic":fixture,"output":alias.path().join(child_name)}
        }),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(std::fs::read_dir(alias.path()).unwrap().count(), 0);
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn native_pcb_netlist_and_sibling_schematic_netlist_through_mcp() {
    let cli = find_kicad_cli().expect("KiCad CLI required");
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../konnect-core/tests/fixtures");
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("ecc83-pp.kicad_pcb");
    let schematic = board.with_extension("kicad_sch");
    std::fs::copy(fixtures.join("drc_ownership_j1.kicad_pcb"), &board).unwrap();
    std::fs::copy(fixtures.join("ecc83_multiunit.kicad_sch"), &schematic).unwrap();
    let mut mcp = Mcp::spawn(&cli);
    mcp.load("pcb_export");

    let ipc = dir.path().join("board.d356");
    let response = body(&mcp.tool(
        "export_netlist",
        json!({"board":board,"output":ipc,"format":"ipc"}),
    ));
    assert_eq!(response["source"], json!(board));
    let ipc = std::fs::read_to_string(ipc).unwrap();
    // KiCad 10.0.5 writes CODE and UNITS, while 10.0.8 adds JOB and
    // pads its records to 80 columns. Both versions carry the same pins.
    assert!(ipc
        .lines()
        .any(|line| line.split_ascii_whitespace().eq(["P", "CODE", "00"])));
    assert!(ipc.lines().any(|line| line
        .split_ascii_whitespace()
        .eq(["P", "UNITS", "CUST", "0"])));
    for (record, pin) in [
        ("327GND", "-1"),
        ("327VCC", "-2"),
        ("327SCL", "-3"),
        ("327SDA", "-4"),
    ] {
        assert!(
            ipc.lines().any(|line| line
                .split_ascii_whitespace()
                .take(3)
                .eq([record, "J1", pin])),
            "missing IPC-D-356 pad J1{pin} on {record}",
        );
    }
    assert_eq!(ipc.lines().last().map(str::trim_end), Some("999"));

    let output = dir.path().join("design.net");
    let response = body(&mcp.tool("export_netlist", json!({"board":board,"output":output})));
    assert_eq!(response["source"], json!(schematic));
    let netlist = std::fs::read_to_string(output).unwrap();
    assert!(netlist.contains("(export") && netlist.contains("(components"));
    let rules = dir.path().join("sample.kicad_dru");
    std::fs::write(&rules, "(version 1)").unwrap();
    let refused = mcp.request(
        "tools/call",
        json!({
            "name":"export_netlist",
            "arguments":{"board":board,"output":rules,"format":"ipc"}
        }),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(std::fs::read_to_string(rules).unwrap(), "(version 1)");
}

#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn structural_scan_fixture_reloads_through_real_kicad() {
    let Some(kicad_cli) = find_kicad_cli() else {
        panic!("kicad-cli not found — set KICAD_CLI or install KiCAD (this test is e2e-only)");
    };
    let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../konnect-core/tests/fixtures/structural_scans_kicad10.kicad_sch");
    let directory = tempfile::tempdir().unwrap();
    let schematic = directory.path().join("structural_scans.kicad_sch");
    std::fs::copy(&source, &schematic).unwrap();

    let upgrade = Command::new(&kicad_cli)
        .args(["sch", "upgrade", "--force"])
        .arg(&schematic)
        .output()
        .expect("failed to run KiCad schematic upgrade");
    assert!(
        upgrade.status.success(),
        "KiCad could not reload and save the structural fixture: {}",
        String::from_utf8_lossy(&upgrade.stderr)
    );

    let netlist = directory.path().join("structural_scans.net");
    let export = Command::new(&kicad_cli)
        .args(["sch", "export", "netlist", "--output"])
        .arg(&netlist)
        .arg(&schematic)
        .output()
        .expect("failed to run KiCad netlist export");
    assert!(
        export.status.success(),
        "KiCad could not export the reloaded structural fixture: {}",
        String::from_utf8_lossy(&export.stderr)
    );
    let netlist = std::fs::read_to_string(netlist).expect("KiCad wrote no netlist");
    assert!(netlist.contains("R1") && netlist.contains("R3"));
}

#[test]
#[ignore = "requires kicad-cli and symbol libraries; run via e2e workflow"]
fn normalized_schematic_rotations_load_in_real_kicad() {
    use konnect_sexp::schematic::{extract_labels, extract_symbol_instances, read_schematic};

    let kicad_cli = find_kicad_cli().expect("kicad-cli is required");
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("rotation");
    let path = project.join("rotation.kicad_sch");
    let mut mcp = Mcp::spawn(&kicad_cli);
    mcp.tool(
        "create_project",
        json!({"name": "rotation", "path": project}),
    );
    mcp.load("sch_components");
    mcp.load("sch_wiring");
    mcp.tool(
        "add_schematic_component",
        json!({"schematic": path, "lib_id": "Device:R", "reference": "R1", "x": 50.8, "y": 50.8}),
    );
    for rotation in [-90, 270] {
        let rotated = body(&mcp.tool(
            "rotate_schematic_component",
            json!({"schematic": path, "reference": "R1", "rotation": rotation}),
        ));
        assert_eq!(rotated["rotation"], 270.0, "{rotated}");
    }
    mcp.tool(
        "add_power_symbol",
        json!({"schematic": path, "power_net": "GND", "x": 55.88, "y": 55.88, "rotation": -90}),
    );
    mcp.tool(
        "add_schematic_net_label",
        json!({"schematic": path, "net": "SIGNAL", "label_type": "global_label",
            "x": 76.2, "y": 76.2, "rotation": 630}),
    );
    let (_, tree) = read_schematic(&path).unwrap();
    let symbols = extract_symbol_instances(&tree);
    assert_eq!(symbols.len(), 2);
    assert!(symbols.iter().all(|symbol| symbol.rotation == 270.0));
    let labels = extract_labels(&tree);
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0].rotation, 270.0);

    let report = tmp.path().join("erc.json");
    let output = Command::new(&kicad_cli)
        .args(["sch", "erc", "--format", "json", "--output"])
        .arg(&report)
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "KiCad ERC rejected the schematic: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert!(report["sheets"].is_array(), "{report}");
}

#[test]
#[ignore = "requires kicad-cli + symbol libraries; run via e2e workflow"]
fn full_design_loop_with_real_kicad() {
    let Some(kicad_cli) = find_kicad_cli() else {
        panic!("kicad-cli not found — set KICAD_CLI or install KiCAD (this test is e2e-only)");
    };
    // KONNECT_E2E_KEEP_DIR: persist the generated project there (CI uploads
    // it as a failure artifact so file-format rejections can be diagnosed).
    let tmp = tempfile::tempdir().unwrap();
    let base: std::path::PathBuf = match std::env::var("KONNECT_E2E_KEEP_DIR") {
        Ok(d) => {
            std::fs::create_dir_all(&d).unwrap();
            d.into()
        }
        Err(_) => tmp.path().to_path_buf(),
    };
    let proj = base.join("e2e");
    let proj_s = proj.to_string_lossy().to_string();
    let sch = proj.join("e2e.kicad_sch");
    let pcb = proj.join("e2e.kicad_pcb");
    let mut p = Mcp::spawn(&kicad_cli);

    // ── Create ───────────────────────────────────────────────────────────
    p.tool("create_project", json!({"name": "e2e", "path": proj_s}));
    assert!(sch.exists() && pcb.exists());

    // ── Schematic: RC divider ────────────────────────────────────────────
    p.load("sch_components");
    p.load("sch_wiring");
    p.tool(
        "add_schematic_component",
        json!({
            "schematic": sch.to_string_lossy(), "lib_id": "Device:R",
            "reference": "R1", "value": "10k", "x": 100.0, "y": 100.0
        }),
    );
    p.tool(
        "add_schematic_component",
        json!({
            "schematic": sch.to_string_lossy(), "lib_id": "Device:C",
            // Pin 1 faces the incoming R1.2 route; the opposite orientation
            // passes over C1.2 first and would short the capacitor (#22).
            "reference": "C1", "value": "100n", "x": 120.0, "y": 100.0,
            "rotation": 180.0
        }),
    );
    p.tool(
        "add_schematic_component",
        json!({
            "schematic": sch.to_string_lossy(), "lib_id": "Regulator_Linear:LM7805_TO220",
            "reference": "U1", "x": 140.0, "y": 100.0
        }),
    );
    p.tool(
        "connect_pins",
        json!({
            "schematic": sch.to_string_lossy(),
            "ref1": "R1", "pin1": "2",
            "ref2": "C1", "pin2": "1"
        }),
    );

    // Labels are placed at the pin endpoint and oriented away from the symbol
    // body, so a rotated label must still bind its pin to the net. eeschema is
    // the only thing that can confirm that, hence here rather than a unit test.
    p.load("sch_batch");
    p.tool(
        "batch_connect_to_net",
        json!({
            "schematic": sch.to_string_lossy(), "net_name": "VIN",
            "pins": [{ "reference": "R1", "pin_number": "1" }]
        }),
    );

    // The written schematic must still parse and contain both parts.
    let content = std::fs::read_to_string(&sch).unwrap();
    let tree = konnect_sexp::parse_sexp(&content).expect("tool output must reparse");
    let refs: Vec<_> = konnect_sexp::schematic::extract_symbol_instances(&tree)
        .into_iter()
        .map(|s| s.reference)
        .collect();
    assert!(
        refs.contains(&"R1".to_string())
            && refs.contains(&"C1".to_string())
            && refs.contains(&"U1".to_string())
    );

    // KiCad's BOM exporter reads Datasheet and Description from the placed
    // instance, not the embedded lib_symbols fallback. Both rows must retain
    // the descriptions copied from the real Device library (#226).
    let bom_file = proj.join("metadata.csv");
    let bom_output = Command::new(&kicad_cli)
        .args(["sch", "export", "bom", "--output"])
        .arg(&bom_file)
        .args([
            "--fields",
            "Reference,Datasheet,Description",
            "--labels",
            "Reference,Datasheet,Description",
        ])
        .arg(&sch)
        .output()
        .expect("failed to run KiCad BOM exporter");
    assert!(
        bom_output.status.success(),
        "KiCad BOM export failed: {}",
        String::from_utf8_lossy(&bom_output.stderr)
    );
    let bom = std::fs::read_to_string(&bom_file).expect("KiCad wrote no BOM");
    for reference in ["R1", "C1", "U1"] {
        let prefix = format!("\"{reference}\",");
        let row = bom
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("BOM has no {reference} row:\n{bom}"));
        assert!(
            !row.ends_with(",\"\""),
            "{reference} lost its library Description in KiCad's BOM:\n{bom}"
        );
    }
    assert!(
        !bom.lines().any(|line| line.starts_with("\"U1\",\"\",\"")),
        "U1 lost the regulator library Datasheet in KiCad's BOM:\n{bom}"
    );

    // ── ERC through real eeschema ────────────────────────────────────────
    p.load("sch_export");
    p.load("verification");
    let erc = body(&p.tool("run_erc", json!({"schematic": sch.to_string_lossy()})));
    // A 2-part net has floating-pin warnings; what matters is that eeschema
    // parsed OUR file and produced a structured report at all.
    assert!(
        erc.get("errors").is_some()
            || erc.get("violations").is_some()
            || erc.get("summary").is_some(),
        "unexpected ERC shape: {erc}"
    );
    // Every part on this sheet sits at x >= 100 mm, y = 100 mm, so a violation
    // on one of their pins cannot be at single-digit millimetres. That is what
    // KiCad's ERC JSON writer reported up to 10.0.6 — the whole sheet at 1/100
    // scale (#541, kicad#25582) — and this installation's version decides
    // which side of it the response is on.
    let coordinates = &erc["coordinates"];
    let status = coordinates["status"]
        .as_str()
        .unwrap_or_else(|| panic!("ERC response must state what its coordinates are worth: {erc}"));
    for violation in erc["violations"].as_array().into_iter().flatten() {
        for item in violation["items"].as_array().into_iter().flatten() {
            if status == "withheld" {
                assert!(
                    item["x"].is_null(),
                    "an unclassifiable version must offer no location: {item}"
                );
                continue;
            }
            let Some(x) = item["x"].as_f64() else {
                continue;
            };
            let y = item["y"].as_f64().expect("y rides with x");
            assert!(
                x > 10.0 && y > 10.0,
                "ERC placed a violation off the sheet at ({x}, {y}) — \
                 {status} against KiCad {:?}: {item}",
                coordinates["kicad_version"]
            );
        }
    }

    // eeschema's own netlist is the only proof that an oriented label still
    // binds its pin: rotating a label off 0° must not detach it.
    let net_file = proj.join("e2e.net");
    p.tool(
        "generate_netlist",
        json!({"schematic": sch.to_string_lossy(), "output": net_file.to_string_lossy()}),
    );
    let netlist = std::fs::read_to_string(&net_file).expect("kicad-cli wrote no netlist");
    // Not `netlist.contains("VIN")`: a label a millimetre off the pin still
    // names a net somewhere in the file. Only R1 pin 1 appearing as a node OF
    // that net proves the label bound the pin. eeschema may prefix the sheet
    // path to the name, so match it loosely.
    let vin = netlist
        .split("(net")
        .find(|block| {
            block
                .split_once("(name ")
                .and_then(|(_, rest)| rest.split_once(')'))
                .is_some_and(|(name, _)| name.contains("VIN"))
        })
        .unwrap_or_else(|| panic!("eeschema's netlist has no VIN net:\n{netlist}"));
    assert!(
        vin.split("(node")
            .any(|n| n.contains(r#"(ref "R1")"#) && n.contains(r#"(pin "1")"#)),
        "R1 pin 1 is not a node of VIN — the label did not bind its pin:\n{vin}"
    );

    // The review counts schematic placements using Konnect's parser.
    // Cross-check that count here against KiCad's
    // own netlist so parser drift cannot turn incomplete extraction into a
    // clean verdict (#184).
    let netlist_tree = konnect_sexp::parse_sexp(&netlist).expect("KiCad netlist must parse");
    let kicad_component_count = netlist_tree
        .find("components")
        .map(|components| components.find_all("comp").len())
        .unwrap_or(0);
    p.load("design_review");
    let review = body(&p.tool(
        "run_design_review",
        json!({"schematic": sch.to_string_lossy()}),
    ));
    assert_eq!(review["design_review"]["status"], "complete", "{review}");
    assert_eq!(
        review["design_review"]["coverage"]["schematic"]["symbol_instances"],
        json!(kicad_component_count),
        "Konnect and KiCad disagree on schematic component coverage: {review}"
    );

    // ── PCB: export Gerbers + DRC through real kicad-cli ─────────────────
    p.load("pcb_export");
    let out_dir = proj.join("gerbers");
    p.tool(
        "export_gerber",
        json!({
            "board": pcb.to_string_lossy(),
            "output_dir": out_dir.to_string_lossy()
        }),
    );
    let produced = std::fs::read_dir(&out_dir).map(|d| d.count()).unwrap_or(0);
    assert!(
        produced > 0,
        "no gerber files produced in {}",
        out_dir.display()
    );

    let drc = body(&p.tool("run_drc", json!({"board": pcb.to_string_lossy()})));
    assert!(
        drc.get("errors").is_some()
            || drc.get("violations").is_some()
            || drc.get("summary").is_some(),
        "unexpected DRC shape: {drc}"
    );

    eprintln!("E2E OK: project created, wired, ERC'd, {produced} gerber files, DRC'd");
}

/// #326 in plotted form: wire groups drawn with no stroke, and the junction
/// dot's radius, which collapses from 0.4572 mm to 0.0001 mm when the Default
/// has no `wire_width`. Neither shows up in ERC, so plotting is the only
/// headless way to see it.
fn plotted_wires_and_junction(kicad_cli: &str, sch: &std::path::Path) -> (usize, f64) {
    let out = sch.parent().unwrap().join("svg");
    let _ = std::fs::remove_dir_all(&out);
    let status = Command::new(kicad_cli)
        .args([
            "sch",
            "export",
            "svg",
            "--exclude-drawing-sheet",
            "--output",
        ])
        .arg(&out)
        .arg(sch)
        .status()
        .expect("kicad-cli sch export svg failed to run");
    assert!(status.success(), "kicad-cli sch export svg exited {status}");

    let svg_path = std::fs::read_dir(&out)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "svg"))
        .expect("kicad-cli wrote no SVG");
    let svg = std::fs::read_to_string(svg_path).unwrap();

    // Groups containing wires only. A healthy junction dot is filled rather
    // than stroked, so it carries `stroke:none` too.
    let mut strokeless = 0;
    let chunks: Vec<&str> = svg.split("style=\"").collect();
    for chunk in chunks.iter().skip(1) {
        let Some((style, body)) = chunk.split_once('"') else {
            continue;
        };
        if body.contains("<path d=") && style.contains("stroke:none") {
            strokeless += 1;
        }
    }

    // With two bare wires the only circle is the junction dot.
    let radius = svg
        .split("<circle")
        .skip(1)
        .filter_map(|c| c.split_once("r=\""))
        .filter_map(|(_, rest)| rest.split_once('"'))
        .filter_map(|(r, _)| r.parse::<f64>().ok())
        .fold(0.0_f64, f64::max);

    (strokeless, radius)
}

/// #326: a Default written with only the four PCB fields left eeschema unable
/// to place a junction anywhere in the project. The failure is in how KiCad
/// resolves the class rather than in the JSON, so only real eeschema can
/// confirm the fix.
#[test]
#[ignore = "requires kicad-cli; run via e2e workflow"]
fn a_written_default_netclass_still_plots_wires() {
    let Some(kicad_cli) = find_kicad_cli() else {
        panic!("kicad-cli not found — set KICAD_CLI or install KiCAD (this test is e2e-only)");
    };
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("nc");
    let sch = proj.join("nc.kicad_sch");
    let pcb = proj.join("nc.kicad_pcb");
    let mut p = Mcp::spawn(&kicad_cli);

    p.tool(
        "create_project",
        json!({"name": "nc", "path": proj.to_string_lossy()}),
    );
    p.load("sch_wiring");
    // A T at (120, 100), where the junction dot belongs.
    p.tool(
        "batch_add_wire",
        json!({
            "schematic": sch.to_string_lossy(),
            "wires": [
                { "x1": 100.0, "y1": 100.0, "x2": 140.0, "y2": 100.0 },
                { "x1": 120.0, "y1": 100.0, "x2": 120.0, "y2": 120.0 }
            ]
        }),
    );
    // Baseline: no net_settings, so KiCad's seeded Default applies. The
    // radius comes from the wire width, which is what the assertions below
    // compare against.
    let (strokeless, radius) = plotted_wires_and_junction(&kicad_cli, &sch);
    assert_eq!(
        strokeless, 0,
        "a project with no net_settings must plot normally — the fixture is wrong, not the fix"
    );
    assert!(
        radius > 0.1,
        "no junction dot on the baseline plot (r={radius}) — the fixture is wrong, not the fix"
    );

    // The reported repro, exactly: name the Default and change nothing else.
    p.load("pcb_routing");
    p.tool(
        "create_netclass",
        json!({"board": pcb.to_string_lossy(), "name": "Default"}),
    );
    let (strokeless, after) = plotted_wires_and_junction(&kicad_cli, &sch);
    assert_eq!(
        strokeless, 0,
        "a Default written by create_netclass left eeschema with no wire width (#326)"
    );
    // Before the fix this collapsed to 0.0001 mm. Compared against the
    // baseline rather than a literal in case KiCad changes the ratio.
    assert!(
        (after - radius).abs() < 1e-6,
        "junction dot changed size after writing the Default: {radius} -> {after} (#326)"
    );

    // KiCad picks the default by name, not position, so a sparse named class
    // must not disturb it. Guards against "fixing" #326 by completing
    // whichever class comes first.
    p.tool(
        "create_netclass",
        json!({"board": pcb.to_string_lossy(), "name": "HV", "clearance": 0.5}),
    );
    let classes: Value =
        serde_json::from_str(&std::fs::read_to_string(proj.join("nc.kicad_pro")).unwrap()).unwrap();
    let names: Vec<&str> = classes["net_settings"]["classes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, vec!["Default", "HV"], "unexpected class order");
    let (strokeless, after) = plotted_wires_and_junction(&kicad_cli, &sch);
    assert_eq!(
        strokeless, 0,
        "a sparse named class must not disturb the Default"
    );
    assert!(
        (after - radius).abs() < 1e-6,
        "a sparse named class changed the junction dot: {radius} -> {after}"
    );
}

#[test]
#[ignore = "requires KiCad and its stock library templates"]
fn library_search_works_without_global_tables_and_includes_project_footprints() {
    let cli = find_kicad_cli().expect("stock KiCad required for library search");
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let project = workspace.path().join("fixture.kicad_pro");
    let footprint_table = workspace.path().join("fp-lib-table");
    let library = workspace.path().join("Custom.pretty");
    let footprint = library.join("MySOT.kicad_mod");
    std::fs::write(&project, "{}").unwrap();
    std::fs::create_dir(&library).unwrap();
    std::fs::write(
        &footprint,
        r#"(footprint "MySOT" (version 20241229) (generator "pcbnew") (layer "F.Cu"))"#,
    )
    .unwrap();
    let table = r#"(fp_lib_table (version 7) (lib (name "Custom") (type "KiCad") (uri "${KIPRJMOD}/Custom.pretty") (options "") (descr "")))"#;
    std::fs::write(&footprint_table, table).unwrap();

    let mut mcp = Mcp::spawn_with_home(&cli, Some(home.path()));
    mcp.load("library");
    for (tool, query, expected) in [
        ("search_symbols", "LM358", "Amplifier_Operational:LM358"),
        (
            "search_footprints",
            "R_0603_1608",
            "Resistor_SMD:R_0603_1608Metric",
        ),
    ] {
        let search = body(&mcp.tool(tool, json!({"query":query})));
        assert_eq!(search["table_source"], "template", "{search}");
        assert!(
            search["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["id"] == expected),
            "{tool} should find {expected}: {search}"
        );
    }
    for tool in ["list_symbol_libraries", "list_footprint_libraries"] {
        let found = body(&mcp.tool(tool, json!({"scope":"global"})));
        assert_eq!(found["table_source"], "template", "{found}");
        assert!(found["count"].as_u64().unwrap() > 0, "{found}");
    }
    let found = body(&mcp.tool(
        "search_footprints",
        json!({"query":"MySOT","project":project,"limit":1}),
    ));
    assert_eq!(found["results"][0]["id"], "Custom:MySOT", "{found}");
    let info = body(&mcp.tool(
        "get_footprint_info",
        json!({"footprint_path":"Custom:MySOT","project":project}),
    ));
    assert_eq!(info["name"], "MySOT");
    assert_eq!(std::fs::read_to_string(&footprint_table).unwrap(), table);
}

#[test]
#[ignore = "requires KiCad 10 and its stock symbol and footprint libraries"]
fn design_review_and_readiness_use_native_evidence() {
    let cli = find_kicad_cli().expect("KiCad 10 required for design review");
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::spawn(&cli);
    for toolset in [
        "sch_components",
        "sch_wiring",
        "design_review",
        "verification",
        "pcb_board",
        "pcb_components",
        "manufacturing",
    ] {
        mcp.load(toolset);
    }
    let gates = dir.path().join("gates");
    mcp.tool("create_project", json!({"name": "gates", "path": gates}));
    let schematic = gates.join("gates.kicad_sch");
    let board = gates.join("gates.kicad_pcb");
    for (reference, x, y) in [("U1", 50.8, 50.8), ("U2", 76.2, 76.2)] {
        mcp.tool(
            "add_schematic_component",
            json!({
                "schematic": schematic, "lib_id": "74xGxx:74LVC1G04", "reference": reference,
                "footprint": "Package_TO_SOT_SMD:SOT-23-5", "x": x, "y": y
            }),
        );
        mcp.tool(
            "edit_schematic_component",
            json!({
                "schematic": schematic, "reference": reference, "fields": {"MPN": "SN74LVC1G04DBV"}
            }),
        );
    }
    mcp.tool(
        "connect_pins",
        json!({
            "schematic": schematic, "ref1": "U1", "pin1": "4", "ref2": "U2", "pin2": "4"
        }),
    );
    for (cap, gate, x, y) in [("C1", "U1", 45.72, 31.75), ("C2", "U2", 71.12, 57.15)] {
        mcp.tool(
            "add_schematic_component",
            json!({
                "schematic": schematic, "lib_id": "Device:C", "reference": cap,
                "footprint": "Capacitor_SMD:C_0603_1608Metric", "value": "100n", "x": x, "y": y
            }),
        );
        mcp.tool(
            "connect_pins",
            json!({
                "schematic": schematic, "ref1": cap, "pin1": "2", "ref2": gate, "pin2": "5"
            }),
        );
    }
    mcp.tool(
        "add_schematic_net_label",
        json!({
            "schematic": schematic, "net": "OUTPUTS", "x": 63.5, "y": 50.8
        }),
    );
    let standalone = body(&mcp.tool("audit_connections", json!({"schematic": schematic})));
    assert!(standalone["coverage"]["not_checked"]
        .as_array()
        .unwrap()
        .contains(&json!("shorted_outputs")));
    let unified = body(&mcp.tool("run_design_review", json!({"schematic": schematic})));
    let review = &unified["design_review"];
    assert_eq!(review["status"], "complete", "{review}");
    assert!(
        review["verdict"].as_str().unwrap().starts_with("NOT READY"),
        "{review}"
    );
    assert!(
        review["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["audit"] == "erc"
                && finding["rule"] == "pin_to_pin"
                && finding["severity"] == "error"),
        "{review}"
    );

    let dfm = body(&mcp.tool("audit_manufacturing", json!({"board": board})));
    assert!(
        dfm["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["issue"]
                .as_str()
                .unwrap()
                .contains("No board outline")),
        "{dfm}"
    );
    mcp.tool(
        "set_design_rules",
        json!({"board": board, "min_trace_width": 0.08}),
    );
    let dfm = body(&mcp.tool("audit_manufacturing", json!({"board": board})));
    assert!(
        dfm["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["issue"]
                .as_str()
                .unwrap()
                .contains("Minimum trace width (0.080mm)")),
        "{dfm}"
    );

    let pairs = dir.path().join("pairs");
    mcp.tool("create_project", json!({"name": "pairs", "path": pairs}));
    let schematic = pairs.join("pairs.kicad_sch");
    let board = pairs.join("pairs.kicad_pcb");
    let footprint = "Resistor_SMD:R_0603_1608Metric";
    for (reference, x) in [("R1", 50.8), ("R2", 76.2)] {
        mcp.tool(
            "add_schematic_component",
            json!({
                "schematic": schematic, "lib_id": "Device:R", "reference": reference,
                "footprint": footprint, "x": x, "y": 50.8
            }),
        );
    }
    for (pin, net, y) in [("1", "SUPPLY", 46.99), ("2", "RETURN", 54.61)] {
        mcp.tool(
            "connect_pins",
            json!({
                "schematic": schematic, "ref1": "R1", "pin1": pin, "ref2": "R2", "pin2": pin
            }),
        );
        mcp.tool(
            "add_schematic_net_label",
            json!({"schematic": schematic, "net": net, "x": 50.8, "y": y}),
        );
    }
    mcp.tool(
        "add_board_outline",
        json!({"board": board, "x1": 20.0, "y1": 20.0, "x2": 70.0, "y2": 70.0}),
    );
    for (reference, x) in [("R1", 30.0), ("R2", 50.0)] {
        mcp.tool(
            "place_component",
            json!({
                "board": board, "footprint": footprint, "reference": reference, "x": x, "y": 35.0
            }),
        );
    }
    mcp.tool(
        "set_design_rules",
        json!({"board": board, "min_trace_width": 0.20}),
    );
    let readiness = body(&mcp.tool("validate_for_manufacturing", json!({"board": board})));
    assert_eq!(readiness["board_info"]["net_count"], 0, "{readiness}");
    assert!(
        readiness["drc"]["schematic_parity"]
            .as_u64()
            .is_some_and(|count| count > 0),
        "{readiness}"
    );
    assert_ne!(readiness["verdict"], "READY", "{readiness}");
    assert!(
        readiness["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["issue"]
                .as_str()
                .unwrap()
                .starts_with("DRC schematic parity")),
        "{readiness}"
    );
}

#[test]
#[ignore = "requires KiCad 10 and its stock symbol libraries"]
fn builtin_templates_place_with_complete_guides_on_stock_kicad() {
    use std::collections::{HashMap, HashSet};

    let cli = find_kicad_cli().expect("stock KiCad 10 required for template placement test");
    let dir = tempfile::tempdir().unwrap();
    let mut mcp = Mcp::spawn_with_home(&cli, Some(dir.path()));
    mcp.load("templates");
    mcp.load("sch_components");
    let tools = mcp.request("tools/list", json!({}));
    let description = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "apply_template")
        .unwrap()["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("places components"), "{description}");
    assert!(description.contains("does not wire"), "{description}");

    let found = body(&mcp.tool("search_templates", json!({"query": ""})));
    let templates = found["templates"].as_array().unwrap();
    assert!(templates.len() >= 6, "{found}");
    for entry in templates {
        let id = entry["id"].as_str().unwrap();
        let project = dir.path().join(id);
        mcp.tool("create_project", json!({"name":id,"path":project}));
        let path = project.join(format!("{id}.kicad_sch"));
        let result = body(&mcp.tool(
            "apply_template",
            json!({"template_id":id,"schematic":path,"ref_start":100,"net_mappings":{"GND":"PROJECT_GND"}}),
        ));
        assert_eq!(result["template"], id);
        assert_eq!(result["wired"], false, "{result}");
        assert!(result["next_steps"]
            .as_str()
            .unwrap()
            .contains("No wires or labels were added"));

        let source = std::fs::read_to_string(&path).unwrap();
        let saved = konnect_sexp::parse_sexp(&source).unwrap();
        let symbols = saved.find_all("symbol");
        let placed = result["components_placed"].as_array().unwrap();
        let template = body(&mcp.tool("get_template", json!({"template_id":id})));
        let expected_count: u64 = template["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["quantity"].as_u64().unwrap_or(1))
            .sum();
        assert_eq!(placed.len(), expected_count as usize, "{id}");
        assert_eq!(symbols.len(), placed.len(), "{id}");
        for tag in [
            "wire",
            "junction",
            "label",
            "global_label",
            "hierarchical_label",
        ] {
            assert!(
                saved.find_all(tag).is_empty(),
                "{id} unexpectedly added {tag}"
            );
        }

        let netlist = project.join(format!("{id}.net"));
        let exported = Command::new(&cli)
            .args(["sch", "export", "netlist", "--output"])
            .arg(&netlist)
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            exported.status.success() && netlist.is_file(),
            "{id}: native KiCad could not read the saved placement: {}",
            String::from_utf8_lossy(&exported.stderr)
        );

        let mut pins = HashSet::new();
        let mut passive_pins = HashSet::new();
        for item in placed {
            let reference = item["reference"].as_str().unwrap();
            assert!(
                symbols.iter().any(|symbol| {
                    symbol.find_all("property").iter().any(|property| {
                        property.get(1).and_then(|value| value.as_str()) == Some("Reference")
                            && property.get(2).and_then(|value| value.as_str()) == Some(reference)
                    })
                }),
                "{id}: missing saved symbol {reference}"
            );
            let locations = body(&mcp.tool(
                "get_schematic_pin_locations",
                json!({"schematic":path,"reference":reference}),
            ));
            let numbers = locations["pins"].as_array().unwrap();
            assert!(!numbers.is_empty(), "{id}: {reference} has no pins");
            for pin in numbers {
                let endpoint = format!("{reference}.{}", pin["number"].as_str().unwrap());
                if numbers.len() == 2 {
                    passive_pins.insert(endpoint.clone());
                }
                pins.insert(endpoint);
            }
        }

        let mut covered = HashSet::new();
        let mut nets = HashMap::new();
        for row in result["connections_to_wire"].as_array().unwrap() {
            let from = row["from"].as_str().unwrap();
            assert!(pins.contains(from), "{id}: unknown source pin {from}");
            covered.insert(from.to_string());
            if let Some(to) = row["to"].as_str() {
                assert!(pins.contains(to), "{id}: unknown target pin {to}");
                covered.insert(to.to_string());
            } else {
                let net = row["to_net"].as_str().unwrap();
                assert!(
                    nets.insert(from, net).is_none(),
                    "{id}: repeated assignment for {from}"
                );
                assert_ne!(net, "GND", "{id}: ground alias was not applied");
                if net == "PROJECT_GND" {
                    assert_eq!(row["mapped_from"], "GND", "{id}: {row}");
                }
            }
        }
        if id != "i2c_pullups" {
            assert!(
                nets.values().any(|net| *net == "PROJECT_GND"),
                "{id}: no mapped ground"
            );
        }
        assert!(
            passive_pins.is_subset(&covered),
            "{id}: unwired guide pins {:?}",
            passive_pins.difference(&covered).collect::<Vec<_>>()
        );

        let required: &[(&str, &str)] = match id {
            "usb_c_5v_sink" => &[
                ("J100.A4", "VUSB"),
                ("J100.A9", "VUSB"),
                ("J100.B4", "VUSB"),
                ("J100.B9", "VUSB"),
                ("J100.A1", "PROJECT_GND"),
                ("J100.A12", "PROJECT_GND"),
                ("J100.B1", "PROJECT_GND"),
                ("J100.B12", "PROJECT_GND"),
                ("J100.A6", "USB_DP"),
                ("J100.B6", "USB_DP"),
                ("J100.A7", "USB_DN"),
                ("J100.B7", "USB_DN"),
                ("D100.1", "PROJECT_GND"),
                ("D100.2", "USB_DP"),
                ("D100.3", "USB_DN"),
                ("D100.4", "VUSB"),
            ],
            "stm32_minimal" => &[
                ("U100.24", "VCC_3V3"),
                ("U100.36", "VCC_3V3"),
                ("U100.48", "VCC_3V3"),
                ("U100.23", "PROJECT_GND"),
                ("U100.35", "PROJECT_GND"),
                ("U100.47", "PROJECT_GND"),
                ("U100.49", "PROJECT_GND"),
                ("U100.22", "VCAP"),
                ("U100.34", "SWDIO"),
                ("U100.37", "SWCLK"),
                ("J100.2", "SWDIO"),
                ("J100.4", "SWCLK"),
                ("J100.10", "NRST"),
            ],
            "ldo_3v3" => &[("U100.1", "VIN"), ("U100.3", "VIN"), ("U100.5", "VCC_3V3")],
            "buck_converter" => &[
                ("U100.4", "FB"),
                ("U100.6", "BOOT"),
                ("C104.1", "BOOT"),
                ("C104.2", "SW"),
            ],
            "i2c_pullups" => &[("R100.1", "SDA"), ("R101.1", "SCL")],
            "led_indicator" => &[("R100.1", "GPIO"), ("D100.1", "PROJECT_GND")],
            _ => &[],
        };
        for &(pin, net) in required {
            assert_eq!(nets.get(pin), Some(&net), "{id}: {pin}");
        }
    }
}
