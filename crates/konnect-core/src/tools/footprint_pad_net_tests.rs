//! Tests for `edit_component`'s `pad` and `net` on a board KiCad holds
//! (docs/plans/issue-37-pad-net.md).

use super::*;
use crate::tools::footprint_fields::lock::PAD_TYPE;
use crate::tools::footprint_fields::pad_net::with_pad_net;

/// A field that KiCad sends and our bindings do not know.
const UNKNOWN_FIELD: &[u8] = &[0xf2, 0x01, 0x03, b'n', b'e', b'w'];

fn pad(number: &str, kind: bt::PadType, layer: BoardLayer, net: Option<&str>) -> bt::Pad {
    bt::Pad {
        number: number.into(),
        locked: ct::LockedState::LsUnlocked as i32,
        r#type: kind as i32,
        pad_stack: Some(bt::PadStack {
            layers: vec![layer as i32],
            ..Default::default()
        }),
        net: net.map(|name| bt::Net {
            code: Some(bt::NetCode { value: 7 }),
            name: name.into(),
        }),
        ..Default::default()
    }
}

fn item(pad: &bt::Pad) -> prost_types::Any {
    let mut item = konnect_ipc::builders::pack_any(pad, PAD_TYPE);
    item.value.extend(UNKNOWN_FIELD);
    item
}

/// Pads 1, 2 and 1 again on copper, and a paste opening with number 1.
fn pads() -> Vec<prost_types::Any> {
    use bt::PadType::PtSmd;
    [
        pad("1", PtSmd, BoardLayer::BlFCu, Some("A")),
        pad("2", PtSmd, BoardLayer::BlFCu, Some("B")),
        pad("1", PtSmd, BoardLayer::BlFCu, None),
        pad("1", PtSmd, BoardLayer::BlFPaste, None),
    ]
    .iter()
    .map(item)
    .collect()
}

pub(super) fn pads_text(footprint: &FootprintInstance) -> String {
    let items = &footprint.definition.as_ref().unwrap().items;
    items
        .iter()
        .map(|item| {
            let pad = bt::Pad::decode(item.value.as_slice()).unwrap();
            let layer = pad.pad_stack.as_ref().unwrap().layers[0];
            let layer = BoardLayer::try_from(layer).unwrap();
            let layer = konnect_ipc::builders::layer_name(layer).unwrap();
            let net = pad.net.filter(|net| !net.name.is_empty());
            let net = net.map_or(String::new(), |net| format!(" (net \"{}\")", net.name));
            format!(
                "(pad \"{}\" smd rect (layers \"{layer}\"){net} (teardrops))",
                pad.number
            )
        })
        .collect()
}

/// R1 with [`pads`], on a board with the nets A and B.
fn held() -> Held {
    let mut r1 = footprint("R1", false, 10);
    r1.definition.as_mut().unwrap().items = pads();
    let mut held = Held::new(vec![r1]);
    held.nets = vec!["".into(), "A".into(), "B".into()];
    held.text_with_pads = true;
    held
}

async fn edit_net(scene: &Scene, extra: Value) -> CallToolResult {
    let mut arguments = json!({
        "board": scene.board.to_string_lossy(), "reference": "R1", "pad": "1", "net": "B"
    });
    for (key, value) in extra.as_object().unwrap() {
        arguments[key] = value.clone();
    }
    crate::tools::pcb_components::handle_edit_component(&arguments, &scene.ctx)
        .await
        .unwrap()
}

fn nets(scene: &Scene) -> Vec<String> {
    let footprint = scene.footprint("R1");
    let items = footprint.definition.unwrap().items;
    items
        .iter()
        .map(|item| {
            assert!(item.value.windows(6).any(|w| w == UNKNOWN_FIELD));
            let pad = bt::Pad::decode(item.value.as_slice()).unwrap();
            pad.net.map(|net| net.name).unwrap_or_default()
        })
        .collect()
}

fn assert_kind(result: &CallToolResult, kind: &str) {
    assert_eq!(
        extract_error_kind(result).as_deref(),
        Some(kind),
        "{:?}",
        result.content
    );
}

#[tokio::test]
async fn a_live_net_goes_to_every_copper_pad_with_the_number_in_one_commit() {
    let scene = scene(held());
    let result = edit_net(&scene, json!({})).await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["source"], "ipc", "{body}");
    assert_eq!(body["net"], "B");
    assert_eq!(body["previous_nets"], json!(["", "A"]));
    assert_eq!(body["pads_changed"], 2);
    assert_eq!(body["net_created"], false);
    assert_eq!(body["changed"], true);
    assert!(body["warning"].as_str().unwrap().contains("DRC"));
    assert_eq!(nets(&scene), ["B", "B", "B", ""]);

    let again = edit_net(&scene, json!({})).await;
    assert_eq!(super::body(&again)["changed"], false);
    let held = scene.held();
    assert_eq!(held.updated, [1]);
    assert_eq!(held.end_actions, [cc::CommitAction::CmaCommit as i32]);
}

/// KiCad sends "no net" as no field, as an empty name or with code 0.
#[tokio::test]
async fn a_live_disconnect_accepts_an_empty_net_as_none() {
    let mut held = held();
    held.on_update = Some(Box::new(|footprint| {
        for item in &mut footprint.definition.as_mut().unwrap().items {
            let mut pad = bt::Pad::decode(item.value.as_slice()).unwrap();
            pad.net.get_or_insert(bt::Net {
                code: Some(bt::NetCode { value: 0 }),
                name: String::new(),
            });
            *item = self::item(&pad);
        }
    }));
    let scene = scene(held);
    for changed in [true, false] {
        let result = edit_net(&scene, json!({ "net": "" })).await;
        assert!(!result.is_error, "{:?}", result.content);
        assert_eq!(body(&result)["changed"], changed);
    }
    assert_eq!(nets(&scene), ["", "B", "", ""]);
}

#[tokio::test]
async fn a_new_live_net_needs_create_net() {
    let scene = scene(held());
    let refused = edit_net(&scene, json!({ "net": "NEW" })).await;
    assert_kind(&refused, "invalid_argument");
    assert_eq!(scene.held().count("BeginCommit"), 0);

    let created = edit_net(&scene, json!({ "net": "NEW", "create_net": true })).await;
    assert!(!created.is_error, "{:?}", created.content);
    assert_eq!(body(&created)["net_created"], true);
    assert_eq!(nets(&scene)[0], "NEW");
}

#[tokio::test]
async fn live_requests_that_cannot_be_done_make_no_commit() {
    let locked = |state: ct::LockedState| {
        let mut held = held();
        held.footprints[0].locked = state as i32;
        held
    };
    let with_class = {
        let mut held = held();
        held.saved = board_text(&[("R1-id", "(component_classes (class \"HS\"))")]);
        held
    };
    let old = {
        let mut held = held();
        held.version = (10, 0, 7);
        held
    };
    let twice = {
        let mut held = held();
        let mut twin = held.footprints[0].clone();
        twin.id = Some(ct::Kiid {
            value: "twin".into(),
        });
        held.footprints.push(twin);
        held.text_with_pads = false;
        held
    };
    for (name, held, extra, kind) in [
        (
            "locked",
            locked(ct::LockedState::LsLocked),
            json!({}),
            "plan_blocked",
        ),
        (
            "no lock state",
            locked(ct::LockedState::LsUnknown),
            json!({}),
            "unsupported_capability",
        ),
        ("class", with_class, json!({}), "plan_blocked"),
        ("old KiCad", old, json!({}), "unsupported_capability"),
        ("twice", twice, json!({}), "invalid_argument"),
        ("no pad", held(), json!({ "pad": "9" }), "invalid_argument"),
        (
            "no part",
            held(),
            json!({ "reference": "R9" }),
            "invalid_argument",
        ),
        (
            "wrong type",
            held(),
            json!({ "create_net": "yes" }),
            "invalid_argument",
        ),
        (
            "pad number",
            held(),
            json!({ "pad": 1 }),
            "invalid_argument",
        ),
    ] {
        let scene = scene(held);
        let result = edit_net(&scene, extra).await;
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some(kind),
            "{name}: {:?}",
            result.content
        );
        assert_eq!(scene.held().count("BeginCommit"), 0, "{name}");
    }
}

#[tokio::test]
async fn a_live_footprint_changed_before_the_commit_is_stale() {
    let mut held = held();
    held.on_get_items = Some(Box::new(|n, footprints| {
        if n == 2 {
            let items = &mut footprints[0].definition.as_mut().unwrap().items;
            items.pop();
        }
    }));
    let scene = scene(held);
    assert_kind(&edit_net(&scene, json!({})).await, "stale_target");
    assert!(scene.held().updated.is_empty());
}

/// Sent by name, a net that is gone would be created again.
#[tokio::test]
async fn a_net_that_disappears_before_the_commit_is_not_created() {
    let mut held = held();
    held.nets_later = Some(vec!["A".into()]);
    let scene = scene(held);
    assert_kind(&edit_net(&scene, json!({})).await, "stale_target");
    assert!(scene.held().updated.is_empty());
}

/// Each way KiCad can hold something else after it took the commit.
#[tokio::test]
async fn a_live_readback_that_does_not_match_is_an_unknown_outcome() {
    fn stored(change: fn(&mut bt::Pad)) -> Held {
        let mut held = held();
        held.on_update = Some(Box::new(move |footprint| {
            for item in &mut footprint.definition.as_mut().unwrap().items {
                let mut pad = bt::Pad::decode(item.value.as_slice()).unwrap();
                change(&mut pad);
                *item = self::item(&pad);
            }
        }));
        held
    }
    let clause_lost = {
        let mut held = held();
        let text = held.board_text().replace("(net \"A\")", "(net \"B\")");
        held.text_with_pads = false;
        held.saved = held.board_text();
        held.saved_after_commit = Some(text.replacen(" (teardrops)", "", 1));
        held
    };
    for (name, held) in [
        ("net not stored", stored(|pad| pad.net = None)),
        (
            "other pad moved to the net",
            stored(|pad| {
                if pad.number == "2" {
                    pad.net = None;
                }
            }),
        ),
        (
            "pad position",
            stored(|pad| pad.position = Some(ct::Vector2 { x_nm: 1, y_nm: 1 })),
        ),
        ("clause of the pad lost", clause_lost),
    ] {
        let scene = scene(held);
        let result = edit_net(&scene, json!({})).await;
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("ipc_outcome_unknown"),
            "{name}: {:?}",
            result.content
        );
        assert_eq!(scene.held().updated, [1], "{name}");
    }
}

#[test]
fn only_the_net_bytes_of_the_target_pads_change() {
    let message = |items: Vec<prost_types::Any>| {
        use prost::encoding::{encode_key, encode_varint, WireType};
        let mut r1 = footprint("R1", false, 10);
        let mut definition = r1.definition.take().unwrap();
        definition.items = items;
        let mut definition = definition.encode_to_vec();
        definition.extend(UNKNOWN_FIELD);
        let mut bytes = r1.encode_to_vec();
        encode_key(6, WireType::LengthDelimited, &mut bytes);
        encode_varint(definition.len() as u64, &mut bytes);
        bytes.extend(definition);
        bytes.extend(UNKNOWN_FIELD);
        bytes
    };
    let before = pads();
    let mut after = before.clone();
    let mut first = bt::Pad::decode(before[0].value.as_slice()).unwrap();
    first.net = Some(bt::Net {
        code: None,
        name: "B".into(),
    });
    after[0] = item(&first);
    // A pad without a net gets the field at the end.
    after[2].value.extend([0x22, 0x03, 0x12, 0x01, b'B']);
    assert_eq!(
        with_pad_net(&message(before.clone()), "1", "B").unwrap(),
        message(after)
    );

    let mut after = before.clone();
    first.net = None;
    after[0] = item(&first);
    assert_eq!(
        with_pad_net(&message(before), "1", "").unwrap(),
        message(after)
    );
}
