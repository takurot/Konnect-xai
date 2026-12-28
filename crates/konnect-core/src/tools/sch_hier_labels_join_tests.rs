//! #37 joins (A5): a label that joins nets is refused unless `allow_join`.

use super::*;

// ─── A5: joins ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_name_already_used_by_a_local_label_on_another_net_is_a_join() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let args = json!({ "labels": [{ "name": "SIG", "reference": "R2", "pin_number": "1" }] });
    let response = refused(
        &path,
        args.clone(),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    assert!(
        response["error"]["nets"].to_string().contains("SIG"),
        "{response}"
    );
    let message = response["outcome"]["failures"][0]["message"].to_string();
    assert!(
        message.contains("R1 pin 1") && message.contains("R2 pin 1"),
        "{message}"
    );

    let mut allowed = args;
    allowed["allow_join"] = json!(true);
    let response = added(&path, allowed).await;
    assert_eq!(response["added_count"], 1);
    assert_eq!(response["joins"].as_array().unwrap().len(), 1, "{response}");
}

#[tokio::test]
async fn a_pin_whose_net_already_carries_another_name_is_a_join() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = refused(
        &path,
        json!({ "labels": [{ "name": "DATA", "reference": "R1", "pin_number": "1" }] }),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    let nets = response["error"]["nets"].to_string();
    assert!(nets.contains("SIG") && nets.contains("DATA"), "{nets}");
    let response = added(
        &path,
        json!({ "labels": [{ "name": "DATA", "reference": "R1", "pin_number": "1" }], "allow_join": true }),
    )
    .await;
    assert!(
        !response["joins"].as_array().unwrap().is_empty(),
        "{response}"
    );
}

#[tokio::test]
async fn the_same_name_already_on_the_anchor_net_is_not_a_join() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = added(
        &path,
        json!({ "labels": [{ "name": "SIG", "reference": "R1", "pin_number": "1" }] }),
    )
    .await;
    assert_eq!(response["joins"], json!([]), "{response}");
    assert_eq!(response["added_count"], 1);
}

#[tokio::test]
async fn a_point_on_a_wire_joins_that_wire_net() {
    // Mid-span of R1's wire, which carries SIG.
    let (_dir, path) = fixture(&sheet(&base_items()));
    refused(
        &path,
        json!({ "labels": [{ "name": "DATA", "x": 101.6, "y": 93.98 }] }),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    added(
        &path,
        json!({ "labels": [{ "name": "DATA", "x": 101.6, "y": 93.98 }], "allow_join": true }),
    )
    .await;

    // An unnamed wire: the label names it, so the wire's pin is now on it.
    let mut items = base_items();
    items.push(wire(127.0, 97.79, 127.0, 88.9, "w-R2"));
    let (_dir, path) = fixture(&sheet(&items));
    let response = added(
        &path,
        json!({ "labels": [{ "name": "NEW", "x": 127.0, "y": 93.98 }] }),
    )
    .await;
    assert!(!warnings(&response).contains("dangling"), "{response}");
    refused(
        &path,
        json!({ "labels": [{ "name": "OTHER", "reference": "R2", "pin_number": "1" }] }),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
}

#[tokio::test]
async fn two_new_names_on_one_unnamed_net_are_a_join() {
    // R2 pin 1 and R3 pin 1 on one wire, and a wire end above R2.
    let mut items = base_items();
    items.push(wire(127.0, 97.79, 152.4, 97.79, "w-R2-R3"));
    items.push(wire(127.0, 97.79, 127.0, 88.9, "w-R2-up"));
    let (_dir, path) = fixture(&sheet(&items));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "B", "reference": "R3", "pin_number": "1" },
        ]}),
        "would_join_nets",
        &[(0, "would_join_nets"), (1, "would_join_nets")],
    )
    .await;
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "x": 127.0, "y": 88.9 },
            { "name": "B", "reference": "R3", "pin_number": "1" },
        ]}),
        "would_join_nets",
        &[(0, "would_join_nets"), (1, "would_join_nets")],
    )
    .await;
}

#[tokio::test]
async fn a_power_symbol_name_on_another_net_is_a_join_and_a_warning_when_allowed() {
    let mut items = base_items();
    items.push(power("#PWR01", "GND", 76.2, 120.0));
    let (_dir, path) = fixture(&sheet(&items));
    let args = json!({ "labels": [{ "name": "GND", "reference": "R2", "pin_number": "2" }] });
    refused(
        &path,
        args.clone(),
        "would_join_nets",
        &[(0, "would_join_nets")],
    )
    .await;
    let mut allowed = args;
    allowed["allow_join"] = json!(true);
    let response = added(&path, allowed).await;
    assert!(warnings(&response).contains("power symbol"), "{response}");
}
