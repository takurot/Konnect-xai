//! #37 slice B1: `batch_add_power_symbol` checked with a real kicad-cli 10,
//! which decides what each pin is connected to. Ignored without one.

use super::rail_tests::{kicad_fixture, rail, surviving_bar, wrote};
use super::tests::{
    fixture, kicad_erc_types, kicad_nets, kicad_upgrade_is_stable, part, resistor, sheet,
};

fn on_net(nets: &[(String, Vec<String>)], name: &str) -> Vec<String> {
    nets.iter()
        .find(|(net, _)| net == name)
        .map(|(_, nodes)| nodes.clone())
        .unwrap_or_default()
}

/// Every requested pin on its rail in KiCad's own netlist, with the stacked
/// pins behind one symbol. ERC adds nothing but undriven rails, and a resave
/// by kicad-cli is stable.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_puts_every_requested_pin_on_its_rail() {
    let (_dir, path) = kicad_fixture();
    let erc_before = kicad_erc_types(&path);
    let gnd = [
        ("U1", "23"),
        ("U1", "35"),
        ("U1", "47"),
        ("U1", "8"),
        ("C1", "2"),
        ("C2", "2"),
        ("C3", "2"),
    ];
    wrote(&path, rail("GND", &gnd)).await;
    wrote(&path, rail("VCC", &[("C1", "1"), ("C2", "1")])).await;
    let nets = kicad_nets(&path);
    assert_eq!(
        on_net(&nets, "GND"),
        ["C1:2", "C2:2", "C3:2", "U1:23", "U1:35", "U1:47", "U1:8"],
        "{nets:?}"
    );
    assert_eq!(on_net(&nets, "VCC"), ["C1:1", "C2:1"], "{nets:?}");
    let erc_after = kicad_erc_types(&path);
    let count = |types: &[String], kind: &str| types.iter().filter(|k| *k == kind).count();
    for kind in &erc_after {
        assert!(
            kind == "power_pin_not_driven" || count(&erc_after, kind) <= count(&erc_before, kind),
            "{kind}: before {erc_before:?}, after {erc_after:?}"
        );
    }
    assert_eq!(
        count(&erc_before, "pin_not_connected") - count(&erc_after, "pin_not_connected"),
        7,
        "the stacked pins were reported once: {erc_after:?}"
    );
    kicad_upgrade_is_stable(&path);
}

#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_puts_a_surviving_bar_back_on_its_rail() {
    let (_dir, path) = fixture(&sheet(&surviving_bar()));
    wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2"), ("R3", "2")])).await;
    let nets = kicad_nets(&path);
    assert_eq!(on_net(&nets, "GND"), ["R1:2", "R2:2", "R3:2"], "{nets:?}");
    kicad_upgrade_is_stable(&path);
}

/// The pins 0.005 mm apart: one symbol would have left R2 pin 2 off GND.
#[tokio::test]
#[ignore = "needs an installed KiCad 10 kicad-cli"]
async fn kicad_keeps_pins_a_few_microns_apart_on_separate_points() {
    let items = [
        resistor("R1", 101.6, 101.6),
        resistor("R2", 101.605, 101.6),
        part("power:GND", "#PWR01", "GND", 101.6, 105.41),
    ];
    let (_dir, path) = fixture(&sheet(&items));
    assert_eq!(on_net(&kicad_nets(&path), "GND"), ["R1:2"]);
    wrote(&path, rail("GND", &[("R1", "2"), ("R2", "2")])).await;
    assert_eq!(on_net(&kicad_nets(&path), "GND"), ["R1:2", "R2:2"]);
}
