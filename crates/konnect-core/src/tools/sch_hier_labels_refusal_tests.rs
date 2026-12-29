//! #37 refusals (A4) and mixed batches (A6): every refused item is listed
//! and nothing is written.

use super::*;

// ─── A4: refusals ───────────────────────────────────────────────────────────

#[tokio::test]
async fn every_malformed_item_is_listed_and_nothing_is_written() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = refused(
        &path,
        json!({ "labels": [
            { "name": "BOTH", "x": 1.27, "y": 1.27, "reference": "R2", "pin_number": "1" },
            { "name": "NEITHER" },
            { "name": "HALF", "x": 1.27 },
            { "name": "KEY", "x": 1.27, "y": 1.27, "colour": "red" },
            { "name": "SHAPE", "x": 1.27, "y": 1.27, "shape": "round" },
            { "name": "   ", "x": 1.27, "y": 1.27 },
            { "name": "A\nB", "x": 1.27, "y": 1.27 },
            { "name": "D[0..7]", "x": 1.27, "y": 1.27 },
            { "name": " LEAD", "x": 1.27, "y": 1.27 },
            { "name": "TRAIL ", "x": 1.27, "y": 1.27 },
            { "name": "ROT", "reference": "R2", "pin_number": "1", "rotation": 90 },
            { "name": "DIR", "reference": "R2", "pin_number": "1", "direction": "sideways" },
            { "name": "OK", "x": 2.54, "y": 2.54 },
            "not an object",
        ]}),
        "invalid_argument",
        &[
            (0, "invalid_item"),
            (1, "invalid_item"),
            (2, "invalid_item"),
            (3, "invalid_item"),
            (4, "invalid_item"),
            (5, "invalid_item"),
            (6, "invalid_item"),
            (7, "invalid_item"),
            (8, "invalid_item"),
            (9, "invalid_item"),
            (10, "invalid_item"),
            (11, "invalid_item"),
            (13, "invalid_item"),
        ],
    )
    .await;
    assert!(
        response["error"]["field"]
            .as_str()
            .unwrap()
            .starts_with("labels[0]"),
        "{response}"
    );
    let failures = response["outcome"]["failures"].to_string();
    assert!(
        failures.contains("colour"),
        "the unknown key is named: {failures}"
    );
}

#[tokio::test]
async fn call_level_arguments_are_checked_by_the_handler() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    for (args, field) in [
        (json!({ "labels": [] }), "labels"),
        (json!({ "labels": "x" }), "labels"),
        (json!({}), "labels"),
        (
            json!({ "labels": [{ "name": "A", "x": 1.27, "y": 1.27 }], "allow_join": "yes" }),
            "allow_join",
        ),
    ] {
        let before = read(&path);
        let result = call(&path, args.clone()).await;
        let response = body(&result);
        assert!(result.is_error, "{args}");
        assert_eq!(response["error"]["kind"], "invalid_argument", "{response}");
        assert_eq!(response["error"]["field"], field, "{response}");
        assert_eq!(read(&path), before);
    }
    let (_dir, board) = fixture_named(&sheet(&base_items()), "b.kicad_pcb");
    let result = call(
        &board,
        json!({ "labels": [{ "name": "A", "x": 1.27, "y": 1.27 }] }),
    )
    .await;
    assert_eq!(
        body(&result)["error"]["field"],
        "schematic",
        "{}",
        body(&result)
    );
}

#[tokio::test]
async fn a_missing_reference_or_pin_refuses_the_batch() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "B", "reference": "R99", "pin_number": "1" },
            { "name": "C", "reference": "R3", "pin_number": "9" },
        ]}),
        "plan_blocked",
        &[(1, "not_found"), (2, "not_found")],
    )
    .await;
}

#[tokio::test]
async fn duplicate_names_in_one_batch_are_refused_through_slash_spellings() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let response = refused(
        &path,
        json!({ "labels": [
            { "name": "A/B", "x": 50.8, "y": 50.8 },
            { "name": "OTHER", "x": 50.8, "y": 55.88 },
            { "name": "A{slash}B", "x": 50.8, "y": 60.96 },
        ]}),
        "plan_blocked",
        &[(0, "plan_blocked"), (2, "plan_blocked")],
    )
    .await;
    assert_eq!(response["error"]["operation"], TOOL, "{response}");
}

#[tokio::test]
async fn an_existing_hierarchical_label_of_the_name_blocks_the_item() {
    let mut items = base_items();
    items.push(hierarchical("IFACE", "input", 50.8, 50.8, "h-1"));
    let (_dir, path) = fixture(&sheet(&items));
    let response = refused(
        &path,
        json!({ "labels": [{ "name": "IFACE", "x": 63.5, "y": 50.8 }] }),
        "plan_blocked",
        &[(0, "plan_blocked")],
    )
    .await;
    assert!(response.to_string().contains("h-1"), "{response}");
    refused(
        &path,
        json!({ "labels": [{ "name": "IFACE", "shape": "output", "x": 50.8, "y": 50.8 }] }),
        "plan_blocked",
        &[(0, "plan_blocked")],
    )
    .await;
    let response = added(
        &path,
        json!({ "labels": [{ "name": "IFACE", "x": 50.8, "y": 50.8 }] }),
    )
    .await;
    assert_eq!(response["labels"][0]["status"], "already_present");
    assert_eq!(response["labels"][0]["uuid"], "h-1");
}

#[tokio::test]
async fn two_items_on_one_point_are_refused_including_stacked_pins() {
    // R5 pin 2 and R6 pin 1 share (177.8, 105.41).
    let mut items = base_items();
    items.push(resistor_at("R5", 177.8, 101.6));
    items.push(resistor_at("R6", 177.8, 109.22));
    let (_dir, path) = fixture(&sheet(&items));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "x": 50.8, "y": 50.8 },
            { "name": "B", "x": 50.8, "y": 50.8 },
        ]}),
        "plan_blocked",
        &[(0, "plan_blocked"), (1, "plan_blocked")],
    )
    .await;
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R5", "pin_number": "2" },
            { "name": "B", "reference": "R6", "pin_number": "1" },
        ]}),
        "plan_blocked",
        &[(0, "plan_blocked"), (1, "plan_blocked")],
    )
    .await;
    let response = added(
        &path,
        json!({ "labels": [{ "name": "A", "reference": "R5", "pin_number": "2" }] }),
    )
    .await;
    assert_eq!(response["labels"][0]["x"], 177.8);
    assert_eq!(response["labels"][0]["y"], 105.41);
    assert_eq!(
        hier_labels(&read(&path)).len(),
        1,
        "one label serves both pins"
    );
}

// ─── A6: a mixed batch writes nothing ───────────────────────────────────────

#[tokio::test]
async fn a_valid_item_next_to_a_refused_one_is_not_written() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "DATA", "reference": "R1", "pin_number": "1" },
        ]}),
        "would_join_nets",
        &[(1, "would_join_nets")],
    )
    .await;
    refused(
        &path,
        json!({ "labels": [
            { "name": "A", "reference": "R2", "pin_number": "1" },
            { "name": "B", "reference": "R99", "pin_number": "1" },
        ]}),
        "plan_blocked",
        &[(1, "not_found")],
    )
    .await;
}

#[tokio::test]
async fn a_join_is_listed_next_to_a_plan_failure_of_another_item() {
    let (_dir, path) = fixture(&sheet(&base_items()));
    let args = json!({ "labels": [
        { "name": "A", "reference": "R99", "pin_number": "1" },
        { "name": "DATA", "reference": "R1", "pin_number": "1" },
    ]});
    let response = refused(
        &path,
        args.clone(),
        "plan_blocked",
        &[(0, "not_found"), (1, "would_join_nets")],
    )
    .await;
    let reasons = response["error"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 2, "one reason per failing item: {response}");

    let mut allowed = args;
    allowed["allow_join"] = json!(true);
    refused(&path, allowed, "plan_blocked", &[(0, "not_found")]).await;
}
