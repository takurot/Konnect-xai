//! A11 with kicad-cli as the oracle: labels added in the child sheet, sheet
//! pins imported on the parent, and KiCad's netlist joining the two sides.

use super::*;

async fn served(tool: &str, args: Value) -> Value {
    let definition = [
        sch_hierarchy::tools(),
        sch_wiring::tools(),
        sch_batch::tools(),
    ]
    .into_iter()
    .flatten()
    .find(|definition| definition.name == tool)
    .unwrap_or_else(|| panic!("{tool} is served"));
    let context = Arc::new(ToolContext::new(
        ServerConfig::default(),
        Arc::new(crate::router::ToolRouter::new()),
    ));
    let result = (definition.handler)(&args, context).await.unwrap();
    let response = body(&result);
    assert!(!result.is_error, "{tool} {args}: {response}");
    response
}

/// Each net of the kicad-cli netlist as (name, sorted "REF:PIN" nodes).
async fn kicad_nets(path: &Path) -> Vec<(String, Vec<String>)> {
    let output = path.with_extension("net");
    let cli = crate::kicad_install::find_cli("").expect("installed kicad-cli");
    crate::tools::cli::export_netlist(&cli.display().to_string(), path, &output, "kicadsexpr")
        .await
        .unwrap();
    let netlist = konnect_sexp::parse_sexp(&read(&output)).unwrap();
    netlist
        .find("nets")
        .expect("nets section")
        .find_all("net")
        .into_iter()
        .map(|net| {
            let mut nodes: Vec<String> = net
                .find_all("node")
                .into_iter()
                .map(|node| {
                    format!(
                        "{}:{}",
                        node.find_str("ref").unwrap_or_default(),
                        node.find_str("pin").unwrap_or_default()
                    )
                })
                .collect();
            nodes.sort();
            (net.find_str("name").unwrap_or_default().to_owned(), nodes)
        })
        .collect()
}

fn pins_with(nets: &[(String, Vec<String>)], node: &str) -> Vec<String> {
    nets.iter()
        .find(|(_, nodes)| nodes.iter().any(|n| n == node))
        .unwrap_or_else(|| panic!("{node} in {nets:?}"))
        .1
        .clone()
}

fn sheet_pin_at(parent: &Path, name: &str) -> (f64, f64) {
    let tree = konnect_sexp::parse_sexp(&read(parent)).unwrap();
    tree.find_all("sheet")
        .into_iter()
        .flat_map(|sheet| sheet.find_all("pin"))
        .find(|pin| pin.get(1).and_then(|n| n.as_str()) == Some(name))
        .and_then(konnect_sexp::schematic::parse_at)
        .map(|(x, y, _)| (x, y))
        .unwrap_or_else(|| panic!("sheet pin {name}"))
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_joins_parent_nets_through_the_new_labels() {
    let (dir, parent) = kicad_fixture("single_pin_nets.kicad_sch");
    let child = dir.path().join("single_pin_nets_child.kicad_sch");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/single_pin_nets_child.kicad_sch"),
        &child,
    )
    .unwrap();
    std::fs::write(dir.path().join("single_pin_nets.kicad_pro"), "{}").unwrap();
    let path = |p: &Path| p.display().to_string();

    let response = added(
        &child,
        json!({ "labels": [
            { "name": "IF_A", "shape": "output", "reference": "R12", "pin_number": "2" },
            { "name": "CHILD_LOCAL", "reference": "R11", "pin_number": "2" },
            { "name": "IF_DANGLING", "x": 203.2, "y": 25.4 },
        ]}),
    )
    .await;
    assert_eq!(response["added_count"], 3, "{response}");
    served(
        "import_sheet_pins",
        json!({ "schematic": path(&parent), "sheet_name": "Child" }),
    )
    .await;
    for (pin, net, part) in [("IF_A", "P_IF_A", "R2"), ("CHILD_LOCAL", "P_CL", "R5")] {
        let (x, y) = sheet_pin_at(&parent, pin);
        served(
            "add_schematic_net_label",
            json!({ "schematic": path(&parent), "net": net, "x": x, "y": y }),
        )
        .await;
        served(
            "batch_connect_to_net",
            json!({ "schematic": path(&parent), "net_name": net,
                    "pins": [{ "reference": part, "pin_number": "2" }] }),
        )
        .await;
    }

    let nets = kicad_nets(&parent).await;
    assert_eq!(pins_with(&nets, "R12:2"), ["R12:2", "R2:2"], "{nets:?}");
    assert_eq!(
        pins_with(&nets, "R11:2"),
        ["R11:2", "R12:1", "R5:2"],
        "{nets:?}"
    );
    if let Ok(evidence) = std::env::var("KONNECT_EVIDENCE_DIR") {
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap().path();
            std::fs::copy(
                &entry,
                Path::new(&evidence).join(entry.file_name().unwrap()),
            )
            .unwrap();
        }
    }
}
