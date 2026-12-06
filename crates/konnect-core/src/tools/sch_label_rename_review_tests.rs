//! Cases for `rename_schematic_net_label` added after code review: unknown
//! pins, stale repeats, old-name holders and shared uuids.

use super::*;

/// Pins of a symbol without library geometry are unknown, never "no pins".
#[tokio::test]
async fn symbols_without_pin_geometry_are_reported_not_hidden() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(label("SIG", 150.0, 50.0, "l-2"));
    items.push(resistor("U9", 150.0).replace("Device:R", "Missing:Part"));
    let (_dir, path) = fixture(&sheet(&items));
    let args = json!({ "uuid": "l-1", "new_name": "DATA" });
    let error = assert_refused(&path, args.clone(), "plan_blocked", None).await;
    let reasons = error["reasons"].to_string();
    assert!(reasons.contains("no listed pins"), "{reasons}");
    assert!(!reasons.contains("no pins on this sheet"), "{reasons}");

    let mut allowed = args;
    allowed["allow_connectivity_change"] = json!(true);
    let response = renamed(&path, allowed).await;
    assert_eq!(response["unlisted_symbols"], json!(["U9"]), "{response}");
    assert!(
        response["warnings"].to_string().contains("U9"),
        "{response}"
    );
}

#[tokio::test]
async fn a_stale_position_is_a_no_op_only_when_nothing_of_that_name_is_left() {
    let mut items = labelled_resistor("R1", 101.6, "DATA", "l-1");
    items.extend(labelled_resistor("R2", 127.0, "SIG", "l-2"));
    let (_dir, path) = fixture(&sheet(&items));
    let at = json!({ "net": "SIG", "x": 101.6, "y": 88.9, "new_name": "DATA" });
    let mut whole = at.clone();
    whole["scope"] = json!("net");
    assert_refused(&path, whole, "stale_target", None).await;
    assert_eq!(renamed(&path, at).await["already_named"], true);
}

#[tokio::test]
async fn an_old_name_held_by_a_hierarchical_label_is_not_offered_scope_net() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(wire(101.6, 88.9, 114.3, 88.9, "w-ext"));
    items.push(hierarchical("SIG", 114.3, 88.9, "h-1"));
    let (_dir, path) = fixture(&sheet(&items));
    let error = assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "scope": "net" }),
        "plan_blocked",
        None,
    )
    .await;
    let reasons = error["reasons"].to_string();
    assert!(reasons.contains("h-1"), "{reasons}");
    assert!(reasons.contains("does not rename"), "{reasons}");
    assert!(!reasons.contains("rename them too"), "{reasons}");
}

#[tokio::test]
async fn local_and_non_local_old_name_holders_get_one_reason_each() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(wire(101.6, 88.9, 114.3, 88.9, "w-ext"));
    items.push(label("SIG", 114.3, 88.9, "l-1b"));
    items.push(wire(114.3, 88.9, 127.0, 88.9, "w-ext2"));
    items.push(hierarchical("SIG", 127.0, 88.9, "h-1"));
    let (_dir, path) = fixture(&sheet(&items));
    let error = assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA" }),
        "plan_blocked",
        None,
    )
    .await;
    let reasons: Vec<String> = error["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reason| reason.as_str().unwrap().to_owned())
        .collect();
    let local = reasons
        .iter()
        .find(|r| r.contains("l-1b"))
        .expect("local reason");
    assert!(
        local.contains("rename them too") && !local.contains("h-1"),
        "{local}"
    );
    let other = reasons
        .iter()
        .find(|r| r.contains("h-1"))
        .expect("non-local reason");
    assert!(
        other.contains("does not rename") && !other.contains("l-1b"),
        "{other}"
    );
}

/// Two non-target labels sharing a uuid stay two items in the guard, so a
/// split that strands one of them is still seen.
#[tokio::test]
async fn labels_sharing_a_uuid_off_target_do_not_hide_a_split() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(label("SIG", 150.0, 50.0, "dup"));
    items.push(label("X", 200.0, 50.0, "dup"));
    let (_dir, path) = fixture(&sheet(&items));
    let error = assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA" }),
        "plan_blocked",
        None,
    )
    .await;
    assert!(error["reasons"].to_string().contains("split"), "{error}");
}

/// A uuid-less resolved symbol does not hide a uuid-less unresolved one.
#[tokio::test]
async fn uuid_less_unresolved_symbols_are_still_unlisted() {
    let mut items = labelled_resistor("R1", 101.6, "SIG", "l-1");
    items.push(label("SIG", 150.0, 50.0, "l-2"));
    items.push(resistor("R5", 175.0).replace("(uuid \"u-R5\")", ""));
    items.push(
        resistor("U9", 200.0)
            .replace("Device:R", "Missing:Part")
            .replace("(uuid \"u-U9\")", ""),
    );
    let (_dir, path) = fixture(&sheet(&items));
    let response = renamed(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA", "allow_connectivity_change": true }),
    )
    .await;
    assert_eq!(response["unlisted_symbols"], json!(["U9"]), "{response}");
}

#[tokio::test]
async fn a_target_whose_uuid_is_shared_is_refused_before_planning() {
    let (_dir, path) = fixture(&sheet(&[
        label("A", 10.0, 10.0, "dup"),
        label("B", 20.0, 10.0, "dup"),
    ]));
    let error = assert_refused(
        &path,
        json!({ "net": "A", "x": 10.0, "y": 10.0, "new_name": "C" }),
        "plan_blocked",
        None,
    )
    .await;
    assert!(error["reasons"].to_string().contains("dup"), "{error}");
}

/// Two uuid-less placements sharing a reference keep separate pin items, so
/// both appear in a reason.
#[tokio::test]
async fn placements_sharing_a_reference_without_uuids_are_both_listed() {
    let strip = |items: Vec<String>, reference: &str| -> Vec<String> {
        items
            .into_iter()
            .map(|item| {
                item.replace(&format!("(uuid \"u-{reference}\")"), "")
                    .replace(&format!("\"{reference}\""), "\"R?\"")
            })
            .collect()
    };
    let mut items = strip(labelled_resistor("R1", 101.6, "SIG", "l-1"), "R1");
    items.extend(strip(labelled_resistor("R2", 127.0, "SIG", "l-2"), "R2"));
    let (_dir, path) = fixture(&sheet(&items));
    let error = assert_refused(
        &path,
        json!({ "uuid": "l-1", "new_name": "DATA" }),
        "plan_blocked",
        None,
    )
    .await;
    let reasons = error["reasons"].to_string();
    let split = reasons
        .split("; ")
        .find(|r| r.contains("split"))
        .unwrap_or(&reasons);
    assert_eq!(split.matches("R? pin 1").count(), 4, "{split}");
}
