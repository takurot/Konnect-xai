//! Tests for `edit_component`'s `locked` on a board KiCad holds
//! (docs/plans/issue-37-footprint-lock.md).

use super::*;

const LOCKED: i32 = ct::LockedState::LsLocked as i32;
const UNLOCKED: i32 = ct::LockedState::LsUnlocked as i32;

async fn set_lock(scene: &Scene, reference: &str, locked: bool) -> CallToolResult {
    crate::tools::pcb_components::handle_edit_component(
        &json!({ "board": scene.board.to_string_lossy(), "reference": reference, "locked": locked }),
        &scene.ctx,
    )
    .await
    .unwrap()
}

fn held_with(extra: &str) -> Held {
    let mut held = Held::new(ten_resistors());
    held.saved = board_text(&[("R3-id", extra), ("R4-id", "")]);
    held
}

fn assert_kind(result: &CallToolResult, kind: &str) {
    assert_eq!(
        extract_error_kind(result).as_deref(),
        Some(kind),
        "{:?}",
        result.content
    );
}

fn assert_nothing_sent(scene: &Scene) {
    let held = scene.held();
    assert!(held.updated.is_empty());
    assert!(!held
        .end_actions
        .contains(&(cc::CommitAction::CmaCommit as i32)));
}

#[tokio::test]
async fn a_live_lock_changes_only_the_lock_in_one_commit() {
    let scene = scene(held_with(""));
    for (locked, state) in [(true, LOCKED), (false, UNLOCKED)] {
        let mut expected = scene.footprint("R3");
        expected.locked = state;
        let result = set_lock(&scene, "R3", locked).await;
        assert!(!result.is_error, "{:?}", result.content);
        let body = body(&result);
        assert_eq!(body["reference"], "R3");
        assert_eq!(body["locked"], locked);
        assert_eq!(body["changed"], true);
        assert_eq!(body["source"], "ipc");
        assert_eq!(scene.footprint("R3"), expected);
        assert_eq!(scene.footprint("R4").locked, UNLOCKED);
    }
    let held = scene.held();
    assert_eq!(held.updated, [1, 1]);
    assert_eq!(held.end_actions, [cc::CommitAction::CmaCommit as i32; 2]);
    assert_eq!(
        std::fs::read_to_string(&scene.board).unwrap(),
        "(kicad_pcb)"
    );
}

#[tokio::test]
async fn a_live_lock_that_is_already_set_makes_no_commit() {
    let mut held = held_with("(component_classes (class \"HS\"))");
    held.footprints[2].locked = LOCKED;
    let scene = scene(held);
    let result = set_lock(&scene, "R3", true).await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(body(&result)["changed"], false);
    assert_eq!(body(&result)["locked"], true);
    assert_eq!(scene.held().count("BeginCommit"), 0);
}

#[tokio::test]
async fn a_live_footprint_the_api_would_damage_is_refused() {
    let scene = scene(held_with("(component_classes (class \"HS\"))"));
    let result = set_lock(&scene, "R3", true).await;
    assert_kind(&result, "plan_blocked");
    assert!(format!("{:?}", result.content).contains("component_classes"));
    assert_nothing_sent(&scene);
}

/// KiCad 10.0.8 sends the units of a footprint, so they come back with it.
/// An older KiCad does not, and would delete them.
#[tokio::test]
async fn units_block_a_live_lock_only_if_kicad_did_not_send_them() {
    let units = "(units (unit (name \"A\") (pins \"1\" \"2\")))";
    let scene = scene(held_with(units));
    assert_kind(&set_lock(&scene, "R3", true).await, "plan_blocked");
    assert_nothing_sent(&scene);

    for (extra, refused) in [
        (units.to_string(), false),
        (format!("{units} (component_classes (class \"HS\"))"), true),
    ] {
        let mut held = held_with(&extra);
        held.sends_units = true;
        let scene = super::scene(held);
        let result = set_lock(&scene, "R3", true).await;
        assert_eq!(result.is_error, refused, "{extra}: {:?}", result.content);
    }
}

#[tokio::test]
async fn an_unknown_live_lock_state_is_not_written_or_guessed() {
    let mut held = held_with("");
    held.footprints[2].locked = ct::LockedState::LsUnknown as i32;
    let scene = scene(held);
    for locked in [true, false] {
        assert_kind(
            &set_lock(&scene, "R3", locked).await,
            "unsupported_capability",
        );
    }
    assert_nothing_sent(&scene);
}

#[tokio::test]
async fn an_unknown_or_duplicate_live_reference_is_refused() {
    let mut held = held_with("");
    let mut twin = footprint("R4", true, 200);
    twin.id = Some(ct::Kiid {
        value: "twin-id".into(),
    });
    held.footprints.push(twin);
    let scene = scene(held);
    for reference in ["R99", "R4"] {
        assert_kind(&set_lock(&scene, reference, true).await, "invalid_argument");
    }
    assert_nothing_sent(&scene);
}

#[tokio::test]
async fn a_footprint_changed_before_the_commit_is_stale() {
    let mut held = held_with("");
    held.on_get_items = Some(Box::new(|n, footprints| {
        if n == 2 {
            footprints[2].definition.as_mut().unwrap().items.clear();
        }
    }));
    let scene = scene(held);
    assert_kind(&set_lock(&scene, "R3", true).await, "stale_target");
    assert_nothing_sent(&scene);
}

/// Fields that KiCad 10.0.7 and newer send and our bindings do not know.
const UNKNOWN_FIELD: &[u8] = &[0xf2, 0x01, 0x03, b'n', b'e', b'w'];

/// A locked footprint reports its pads as locked. Sent back as read, each pad
/// would keep a lock of its own.
#[tokio::test]
async fn a_live_unlock_leaves_no_pad_locked_and_keeps_unknown_pad_fields() {
    let mut held = held_with("");
    let pads = &mut held.footprints[2].definition.as_mut().unwrap().items;
    pads[0].value.extend(UNKNOWN_FIELD);
    let unlocked = held.footprints[2].clone();
    held.footprints[2].locked = LOCKED;
    let scene = scene(held);
    let result = set_lock(&scene, "R3", false).await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(scene.footprint("R3"), unlocked);
}

#[test]
fn only_the_lock_bytes_of_a_footprint_message_change() {
    let message = |footprint: &FootprintInstance| {
        let mut bytes = footprint.encode_to_vec();
        bytes.extend(UNKNOWN_FIELD);
        bytes
    };
    let unlocked = footprint("R3", true, 30);
    let mut locked = unlocked.clone();
    locked.locked = LOCKED;
    for (from, to, state) in [
        (&unlocked, &locked, ct::LockedState::LsLocked),
        (&locked, &unlocked, ct::LockedState::LsUnlocked),
    ] {
        let sent = crate::tools::footprint_fields::lock::with_lock(&message(from), state).unwrap();
        assert_eq!(sent, message(to));
    }
}

/// Each way KiCad can hold something else after it took the commit.
#[tokio::test]
async fn a_readback_that_does_not_match_is_an_unknown_outcome() {
    let lock_dropped = {
        let mut held = held_with("");
        held.on_update = Some(Box::new(|fp| fp.locked = UNLOCKED));
        held
    };
    let pad_lost = {
        let mut held = held_with("");
        held.on_update = Some(Box::new(|fp| fp.definition.as_mut().unwrap().items.clear()));
        held
    };
    let clause_lost = {
        let mut held = held_with("(attr smd)");
        held.saved_after_commit = Some(board_text(&[("R3-id", ""), ("R4-id", "")]));
        held
    };
    let text_unlocked = {
        let mut held = held_with("");
        held.text_without_locks = true;
        held
    };
    for (name, held) in [
        ("lock dropped", lock_dropped),
        ("pad lost", pad_lost),
        ("clause lost", clause_lost),
        ("text unlocked", text_unlocked),
    ] {
        let scene = scene(held);
        let result = set_lock(&scene, "R3", true).await;
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("ipc_outcome_unknown"),
            "{name}: {:?}",
            result.content
        );
        assert_eq!(scene.held().updated, [1], "{name}");
    }
}

#[tokio::test]
async fn the_live_readers_report_the_lock() {
    let mut held = held_with("");
    held.footprints[2].locked = LOCKED;
    held.footprints[3].locked = ct::LockedState::LsUnknown as i32;
    let scene = scene(held);
    for (reference, expected) in [
        ("R3", json!(true)),
        ("R4", Value::Null),
        ("R5", json!(false)),
    ] {
        let found = crate::tools::pcb_components::handle_edit_component(
            &json!({ "board": scene.board.to_string_lossy(), "reference": reference }),
            &scene.ctx,
        )
        .await
        .unwrap();
        let found = body(&found);
        assert!(found.as_object().unwrap().contains_key("locked"), "{found}");
        assert_eq!(found["locked"], expected, "{reference}");
    }
}

#[tokio::test]
async fn the_handler_refuses_a_lock_that_is_not_a_boolean() {
    let scene = scene(held_with(""));
    for locked in [json!("yes"), json!(1)] {
        let result = crate::tools::pcb_components::handle_edit_component(
            &json!({ "board": scene.board.to_string_lossy(), "reference": "R3", "locked": locked }),
            &scene.ctx,
        )
        .await
        .unwrap();
        assert_kind(&result, "invalid_argument");
    }
    assert_nothing_sent(&scene);
}
