//! Real kicad-cli netlists as the oracle for `rename_schematic_net_label`
//! (R4, R5, R6, R13, R14 in `docs/plans/issue-37-rename-net-label.md`).

use super::*;

/// Each net of the kicad-cli netlist as (name, sorted "REF:PIN" nodes).
async fn kicad_nets(path: &Path) -> Vec<(String, Vec<String>)> {
    let output = path.with_extension("net");
    let cli = crate::kicad_install::find_cli("").expect("installed kicad-cli");
    crate::tools::cli::export_netlist(&cli.display().to_string(), path, &output, "kicadsexpr")
        .await
        .unwrap();
    let netlist = konnect_sexp::parse_sexp(&std::fs::read_to_string(output).unwrap()).unwrap();
    let mut nets: Vec<(String, Vec<String>)> = netlist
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
        .collect();
    nets.sort();
    nets
}

fn net_of<'n>(nets: &'n [(String, Vec<String>)], node: &str) -> &'n (String, Vec<String>) {
    nets.iter()
        .find(|(_, nodes)| nodes.iter().any(|n| n == node))
        .unwrap_or_else(|| panic!("{node} in {nets:?}"))
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_follows_a_plain_rename_a_scope_net_rename_and_an_allowed_split() {
    // R14: same partition, the net renamed.
    let (_dir, path) = fixture(&sheet(&labelled_resistor("R1", 101.6, "SIG", "l-1")));
    renamed(&path, json!({ "uuid": "l-1", "new_name": "DATA" })).await;
    assert_eq!(net_of(&kicad_nets(&path).await, "R1:1").0, "/DATA");

    // R5: both labels renamed, the two pins stay on one net.
    let (_dir, path) = fixture(&split_sheet());
    let before = kicad_nets(&path).await;
    assert_eq!(net_of(&before, "R1:1").1, ["R1:1", "R2:1"]);
    renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "scope": "net" }),
    )
    .await;
    let after = kicad_nets(&path).await;
    assert_eq!(net_of(&after, "R1:1").0, "/DATA");
    assert_eq!(net_of(&after, "R1:1").1, ["R1:1", "R2:1"]);

    // R4: the allowed split leaves two nets.
    let (_dir, path) = fixture(&split_sheet());
    renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "allow_connectivity_change": true }),
    )
    .await;
    let after = kicad_nets(&path).await;
    assert_eq!(net_of(&after, "R1:1").1, ["R1:1"]);
    assert_eq!(net_of(&after, "R2:1").1, ["R2:1"]);
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_netlist_confirms_every_merge_the_guard_refuses() {
    // R6 and R13: what the guard calls a merge, KiCad merges when written.
    let others = [
        label("VBUS", 127.0, 88.9, "l-2"),
        global("VBUS", 127.0, 88.9, "g-1"),
        hierarchical("VBUS", 127.0, 88.9, "h-1"),
        power("#PWR01", "VBUS", 127.0, 88.9),
    ];
    for other in others {
        let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
        items.extend([
            resistor("R2", 127.0),
            wire(127.0, 97.79, 127.0, 88.9, "w-R2"),
            other.clone(),
        ]);
        let (_dir, path) = fixture(&sheet(&items));
        let before = kicad_nets(&path).await;
        assert_eq!(net_of(&before, "R1:1").1, ["R1:1"], "{other}");
        assert_refused(
            &path,
            json!({ "uuid": "l-1", "new_name": "VBUS" }),
            "plan_blocked",
            None,
        )
        .await;
        renamed(
            &path,
            json!({ "uuid": "l-1", "new_name": "VBUS", "allow_connectivity_change": true }),
        )
        .await;
        let after = kicad_nets(&path).await;
        assert_eq!(net_of(&after, "R1:1").1, ["R1:1", "R2:1"], "{other}");
    }
}
