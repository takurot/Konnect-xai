//! A2 and A10 with kicad-cli as the oracle.

use super::*;
use std::collections::BTreeMap;

const CHILD: &str = include_str!("../../tests/fixtures/region_block_child_kicad10.kicad_sch");

/// The fixture as a project, so each instance path resolves.
fn project() -> (tempfile::TempDir, PathBuf) {
    let (directory, path) = saved(FIXTURE);
    let beside = |name: &str| directory.path().join(name);
    std::fs::write(beside("region_block_child_kicad10.kicad_sch"), CHILD).unwrap();
    std::fs::write(beside("region_block_kicad10.kicad_pro"), "{}").unwrap();
    (directory, path)
}

fn kicad_cli(args: &[&str], output: &Path, path: &Path) {
    let cli = crate::kicad_install::find_cli("").expect("installed kicad-cli");
    let run = std::process::Command::new(cli)
        .args(args)
        .arg("-o")
        .args([output, path])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
}

/// KiCad's components (values, fields, flags) and nets (class and pins).
fn netlist(path: &Path) -> (SexpNode, SexpNode) {
    let output = path.with_extension("net");
    kicad_cli(&["sch", "export", "netlist"], &output, path);
    let tree = parse_sexp(&std::fs::read_to_string(output).unwrap()).unwrap();
    let section = |name: &str| tree.find(name).expect("netlist section").clone();
    (section("components"), section("nets"))
}

fn erc(path: &Path) -> BTreeMap<String, usize> {
    let output = path.with_extension("json");
    kicad_cli(&["sch", "erc", "--format", "json"], &output, path);
    let report: Value = serde_json::from_str(&std::fs::read_to_string(output).unwrap()).unwrap();
    let mut counts = BTreeMap::new();
    for sheet in report["sheets"].as_array().unwrap() {
        for finding in sheet["violations"].as_array().unwrap() {
            *counts
                .entry(finding["type"].as_str().unwrap().to_owned())
                .or_default() += 1;
        }
    }
    counts
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_sees_the_same_components_nets_and_findings_after_the_move() {
    let (_directory, path) = project();
    let before = (netlist(&path), erc(&path));
    assert_eq!(before.0 .1.find_all("net").len(), 8);
    for (dx, dy) in [(0.0, 50.8), (1.27, -2.54)] {
        let result = call(request(&path, [90.0, 57.0, 152.0, 165.0], dx, dy)).await;
        assert!(!result.is_error, "{}", body(&result));
        assert_eq!((netlist(&path), erc(&path)), before);
    }
}

/// The landing the guard refuses joins R1's net to OTHER when it is written
/// anyway, so the refusal protects a real net.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_joins_the_nets_of_a_refused_landing() {
    let (_directory, path) = project();
    let (_, before) = netlist(&path);
    let result = call(request(&path, BLOCK, 101.6, 0.0)).await;
    let response = body(&result);
    assert_eq!(response["error"]["kind"], "plan_blocked", "{response}");

    // R1, its VCC and the wire down from pin 2, drawn where the move would
    // have put them.
    let forced = FIXTURE
        .replace("(xy 101.6 80.01)", "(xy 203.2 80.01)")
        .replace("(xy 101.6 85.09)", "(xy 203.2 85.09)")
        .replace("(at 101.6 85.09)", "(at 203.2 85.09)");
    assert_ne!(forced, FIXTURE);
    std::fs::write(&path, forced).unwrap();
    let (_, after) = netlist(&path);
    assert_ne!(before, after);
}
