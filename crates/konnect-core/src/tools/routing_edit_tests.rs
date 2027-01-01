//! #37: `list_tracks_and_vias` and `edit_tracks_and_vias` on a closed board.
//! See `docs/plans/issue-37-bulk-tracks-vias.md`.

use super::pcb_zones_tests::{assert_kind, board, body, id, offline, ok, read};
use super::*;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub(super) const FIXTURE: &str = include_str!("../../tests/fixtures/routing_kicad10.kicad_pcb");
/// The fixture without its tuning pattern: the writer refuses every board that
/// has one (https://github.com/takurot/Konnect-xai/issues/320).
pub(super) fn writable() -> String {
    let start = FIXTURE.find("\t(generated\n").unwrap();
    let end = FIXTURE.rfind("\t(embedded_fonts").unwrap();
    format!("{}{}", &FIXTURE[..start], &FIXTURE[end..])
}

pub(super) const ODD_NET: &str = "A\"(net \\é";

pub(super) async fn call(
    tool: &str,
    path: &Path,
    mut args: Value,
    ctx: &Arc<ToolContext>,
) -> CallToolResult {
    args["board"] = json!(path);
    let definition = pcb_routing::tools()
        .into_iter()
        .find(|definition| definition.name == tool)
        .unwrap_or_else(|| panic!("{tool} is registered"));
    match (definition.handler)(&args, ctx.clone()).await {
        Ok(result) => result,
        Err(error) => CallToolResult::error(format!("{error:#}")),
    }
}

pub(super) async fn list(path: &Path, args: Value, ctx: &Arc<ToolContext>) -> Value {
    ok(call("list_tracks_and_vias", path, args, ctx).await)
}

/// Edit with the revision that the list reports now.
pub(super) async fn edit(path: &Path, mut args: Value, ctx: &Arc<ToolContext>) -> CallToolResult {
    let listed = list(path, json!({}), ctx).await;
    args["expected_routing_revision"] = listed["routing_revision"].clone();
    call("edit_tracks_and_vias", path, args, ctx).await
}

fn item<'a>(listed: &'a Value, uuid: &str) -> &'a Value {
    let items = listed["items"].as_array().expect("items");
    items
        .iter()
        .find(|item| item["uuid"] == uuid)
        .unwrap_or_else(|| panic!("no {uuid} in {listed}"))
}

/// The lines of the top-level block that carries `uuid`.
pub(super) fn block(content: &str, uuid: &str) -> String {
    let mut block = String::new();
    for line in content.split_inclusive('\n') {
        if line.starts_with("\t(") {
            block.clear();
        }
        block.push_str(line);
        if line.trim_end() == "\t)" && block.contains(&format!("\t\t(uuid \"{uuid}\")")) {
            return block;
        }
    }
    panic!("no block {uuid}")
}

fn without(content: &str, uuid: &str) -> String {
    content.replacen(&block(content, uuid), "", 1)
}

fn with_net(content: &str, uuid: &str, from: &str, to: &str) -> String {
    let old = block(content, uuid);
    let new = old.replacen(from, to, 1);
    assert_ne!(old, new);
    content.replacen(&old, &new, 1)
}

fn track(net: &str, y: f64) -> Value {
    json!({ "net_name": net, "layer": "B.Cu", "width": 0.3, "x1": 105, "y1": y, "x2": 110.5, "y2": y })
}

fn via(net: &str, x: f64, y: f64) -> Value {
    json!({ "net_name": net, "x": x, "y": y, "pad_size": 0.6, "drill": 0.3 })
}

#[tokio::test]
async fn the_list_describes_segments_arcs_and_vias() {
    let (_dir, path) = board(FIXTURE);
    let listed = list(&path, json!({}), &offline()).await;
    assert_eq!(listed["source"], "file");
    assert_eq!(listed["sources"]["items"], "saved_board");
    assert_eq!(listed["matched"], 15);
    assert_eq!(listed["count"], 15);
    assert_eq!(listed["truncated"], false);
    let revision = listed["routing_revision"].as_str().unwrap();
    assert!(revision.starts_with("saved:"), "{revision}");

    assert_eq!(
        *item(&listed, &id(2)),
        json!({
            "uuid": id(2), "type": "segment", "net": "GND", "layer": "F.Cu", "width": 0.3,
            "x1": 114.0, "y1": 110.0, "x2": 114.0, "y2": 116.0,
            "locked": false, "edit_blocked": null
        })
    );
    let arc = item(&listed, &id(5));
    assert_eq!(arc["type"], "arc");
    assert_eq!(arc["mid"], json!({ "x": 128.1213, "y": 120.8787 }));
    assert_eq!(
        *item(&listed, &id(8)),
        json!({
            "uuid": id(8), "type": "via", "via_type": "blind", "net": "VCC",
            "layers": ["F.Cu", "In1.Cu"], "x": 150.0, "y": 110.0, "pad_size": 0.8, "drill": 0.4,
            "locked": false, "edit_blocked": null
        })
    );
    assert_eq!(item(&listed, &id(7))["via_type"], "through");
    assert_eq!(item(&listed, &id(10))["net"], ODD_NET);
    for (n, locked, reason) in [
        (9, true, "locked"),
        (13, true, "group"),
        (15, false, "tuning"),
    ] {
        let item = item(&listed, &id(n));
        assert_eq!(item["locked"], locked, "{item}");
        assert!(
            item["edit_blocked"].as_str().unwrap().contains(reason),
            "{item}"
        );
    }
}

#[tokio::test]
async fn the_list_filters_and_says_when_it_is_cut() {
    let (_dir, path) = board(FIXTURE);
    for (args, matched, count) in [
        (json!({ "net_name": "VCC" }), 2, 2),
        (json!({ "type": "via" }), 3, 3),
        (json!({ "type": "arc", "net_name": "SIG" }), 1, 1),
        (json!({ "layer": "In1.Cu" }), 2, 2),
        (json!({ "limit": 4 }), 15, 4),
        (json!({ "net_name": "NONE" }), 0, 0),
    ] {
        let listed = list(&path, args.clone(), &offline()).await;
        assert_eq!(listed["matched"], matched, "{args}");
        assert_eq!(listed["count"], count, "{args}");
        assert_eq!(listed["items"].as_array().unwrap().len(), count, "{args}");
        assert_eq!(listed["truncated"], matched > count, "{args}");
    }
    for (args, field) in [
        (json!({ "type": "track" }), "type"),
        (json!({ "limit": 0 }), "limit"),
        (json!({ "limit": 5001 }), "limit"),
        (json!({ "limit": 1.5 }), "limit"),
        (json!({ "net_name": 3 }), "net_name"),
        (json!({ "layer": 3 }), "layer"),
    ] {
        let result = call("list_tracks_and_vias", &path, args, &offline()).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], field);
    }
}

#[tokio::test]
async fn deleting_a_via_and_tracks_removes_them_and_no_other_byte() {
    for newline in ["\n", "\r\n"] {
        let content = writable().replace('\n', newline);
        let (_dir, path) = board(&content);
        let result = ok(edit(
            &path,
            json!({ "delete": [id(6), id(4), id(5)] }),
            &offline(),
        )
        .await);
        let expected = [6, 4, 5]
            .iter()
            .fold(content.clone(), |text, n| without(&text, &id(*n)));
        assert_eq!(read(&path), expected);
        assert_eq!(result["changed"], true);
        assert_eq!(result["deleted_count"], 3);
        assert_eq!(result["source"], "file");
        assert!(result["fallback_reason"]["kind"].is_string());
        assert!(result["warning"].as_str().unwrap().contains("Reload"));
        assert!(result["note"].as_str().unwrap().contains("DRC"));
    }
}

#[tokio::test]
async fn a_net_change_replaces_only_the_net_clause() {
    for newline in ["\n", "\r\n"] {
        let content = writable().replace('\n', newline);
        let (_dir, path) = board(&content);
        let args = json!({ "set_net": [
            { "net_name": ODD_NET, "uuids": [id(14), id(8)] },
            { "net_name": "GND", "uuids": [id(10), id(1)] }
        ]});
        let result = ok(edit(&path, args, &offline()).await);
        let odd = "(net \"A\\\"(net \\\\é\")";
        let expected = with_net(&content, &id(14), "(net \"SIG\")", odd);
        let expected = with_net(&expected, &id(8), "(net \"VCC\")", odd);
        let expected = with_net(&expected, &id(10), odd, "(net \"GND\")");
        assert_eq!(read(&path), expected);
        assert_eq!(result["net_changed_count"], 3);
        assert_eq!(result["net_unchanged_count"], 1);
        let warning = result["warning"].as_str().unwrap();
        assert!(warning.contains("pad"), "{warning}");
        assert!(warning.contains("teardrop"), "{warning}");
    }
}

#[tokio::test]
async fn added_items_have_kicads_own_form() {
    for newline in ["\n", "\r\n"] {
        let content = writable().replace('\n', newline);
        let (_dir, path) = board(&content);
        let args = json!({
            "add_tracks": [track(ODD_NET, 130.00000049)],
            "add_vias": [via("VCC", -1.5, 131.25)]
        });
        let result = ok(edit(&path, args, &offline()).await);
        let track = result["added_tracks"][0]["uuid"].as_str().unwrap();
        let via = result["added_vias"][0]["uuid"].as_str().unwrap();
        let added = format!(
            "\t(segment\n\t\t(start 105 130)\n\t\t(end 110.5 130)\n\t\t(width 0.3)\n\t\t\
             (layer \"B.Cu\")\n\t\t(net \"A\\\"(net \\\\é\")\n\t\t(uuid \"{track}\")\n\t)\n\t\
             (via\n\t\t(at -1.5 131.25)\n\t\t(size 0.6)\n\t\t(drill 0.3)\n\t\t\
             (layers \"F.Cu\" \"B.Cu\")\n\t\t(net \"VCC\")\n\t\t(uuid \"{via}\")\n\t)\n"
        )
        .replace('\n', newline);
        let end = content.len() - ")\n".replace('\n', newline).len();
        assert_eq!(
            read(&path),
            format!("{}{added}{}", &content[..end], &content[end..])
        );
        assert_eq!(result["added_tracks"][0]["already_present"], false);
        assert!(result["warning"].as_str().unwrap().contains("pad"));
    }
}

#[tokio::test]
async fn all_operations_go_in_one_write_and_calls_can_follow_each_other() {
    let (_dir, path) = board(&writable());
    let ctx = offline();
    let args = json!({
        "add_tracks": [track("SIG", 130.0), track("SIG", 131.0)],
        "add_vias": [via("SIG", 105.0, 130.0)],
        "delete": [id(4), id(6)],
        "set_net": [{ "net_name": "VCC", "uuids": [id(14)] }]
    });
    let first = ok(edit(&path, args.clone(), &ctx).await);
    assert_eq!(first["deleted_count"], 2);
    assert_eq!(first["net_changed_count"], 1);
    let listed = list(&path, json!({}), &ctx).await;
    assert_eq!(listed["matched"], 16);
    assert_eq!(listed["routing_revision"], first["routing_revision"]);
    assert_eq!(item(&listed, &id(14))["net"], "VCC");

    let new = first["added_tracks"][1]["uuid"].clone();
    let second = json!({ "expected_routing_revision": first["routing_revision"], "delete": [new] });
    ok(call("edit_tracks_and_vias", &path, second, &ctx).await);
    assert_eq!(list(&path, json!({}), &ctx).await["matched"], 15);
}

#[tokio::test]
async fn a_repeated_call_is_stale_and_writes_nothing() {
    let (_dir, path) = board(&writable());
    let ctx = offline();
    let revision = list(&path, json!({}), &ctx).await["routing_revision"].clone();
    let args = json!({
        "expected_routing_revision": revision, "add_tracks": [track("SIG", 130.0)]
    });
    ok(call("edit_tracks_and_vias", &path, args.clone(), &ctx).await);
    let after = read(&path);
    let repeated = call("edit_tracks_and_vias", &path, args, &ctx).await;
    assert_kind(&repeated, "stale_target");
    assert!(body(&repeated)["message"]
        .as_str()
        .unwrap()
        .contains("board_source='saved'"));
    assert_eq!(read(&path), after);
}

#[tokio::test]
async fn an_item_the_board_already_has_is_not_added_again() {
    let (_dir, path) = board(&writable());
    let ctx = offline();
    // Segment 2 from its other end, and via 6.
    let same = json!({
        "add_tracks": [{ "net_name": "GND", "layer": "F.Cu", "width": 0.3, "x1": 114, "y1": 116, "x2": 114, "y2": 110 }],
        "add_vias": [{ "net_name": "SIG", "x": 120, "y": 120, "pad_size": 0.8, "drill": 0.4 }]
    });
    let result = ok(edit(&path, same.clone(), &ctx).await);
    assert_eq!(result["changed"], false);
    assert_eq!(
        result["added_tracks"],
        json!([{ "uuid": id(2), "already_present": true }])
    );
    assert_eq!(
        result["added_vias"],
        json!([{ "uuid": id(6), "already_present": true }])
    );
    assert_eq!(read(&path), writable());

    // An item that this call deletes or moves to another net does not count.
    let mut replaced = same;
    replaced["delete"] = json!([id(6)]);
    replaced["set_net"] = json!([{ "net_name": "SIG", "uuids": [id(2)] }]);
    let result = ok(edit(&path, replaced, &ctx).await);
    assert_eq!(result["added_tracks"][0]["already_present"], false);
    assert_eq!(result["added_vias"][0]["already_present"], false);
}

#[tokio::test]
async fn deleted_items_leave_their_groups() {
    let (_dir, path) = board(&writable());
    let result = ok(edit(&path, json!({ "delete": [id(11), id(12)] }), &offline()).await);
    assert_eq!(
        result["removed_from_groups"],
        json!([
            { "name": "solo", "uuid": id(31), "now_empty": true },
            { "name": "mixed", "uuid": id(30), "now_empty": false }
        ])
    );
    let text = read(&path);
    assert!(
        text.contains(&format!("(members \"{}\")", id(951))),
        "{text}"
    );
    assert!(text.contains("(members)"), "{text}");
}

#[tokio::test]
async fn blocked_items_refuse_the_whole_call() {
    let (_dir, path) = board(FIXTURE);
    for n in [9, 13, 15] {
        for args in [
            json!({ "delete": [id(1), id(n)] }),
            json!({ "delete": [id(1)], "set_net": [{ "net_name": "GND", "uuids": [id(n)] }] }),
        ] {
            let result = edit(&path, args, &offline()).await;
            assert_kind(&result, "plan_blocked");
            let reasons = body(&result)["error"]["reasons"].to_string();
            assert!(
                reasons.contains(&id(n)) && !reasons.contains(&id(1)),
                "{reasons}"
            );
            assert_eq!(read(&path), FIXTURE);
        }
    }
}

#[tokio::test]
async fn targets_that_are_not_one_routing_item_are_refused() {
    let doubled = FIXTURE.replace(&id(4), &id(3));
    let cases = [
        (FIXTURE, id(99), "stale_target"),
        (FIXTURE, id(20), "stale_target"),
        (FIXTURE, id(900), "stale_target"),
        (doubled.as_str(), id(3), "ambiguous_target"),
    ];
    for (content, uuid, kind) in cases {
        let (_dir, path) = board(content);
        let result = edit(&path, json!({ "delete": [id(1), uuid] }), &offline()).await;
        assert_kind(&result, kind);
        assert_eq!(read(&path), content);
    }
}

#[tokio::test]
async fn bad_arguments_name_their_place_and_write_nothing() {
    let (_dir, path) = board(FIXTURE);
    let changed = |mut item: Value, key: &str, value: Value| {
        item[key] = value;
        json!([track("SIG", 130.0), item])
    };
    let t = || track("SIG", 131.0);
    let v = |key: &str, value: Value| {
        let mut item = via("SIG", 1.0, 1.0);
        item[key] = value;
        json!({ "add_vias": [item] })
    };
    for (args, field) in [
        (json!({}), "add_tracks"),
        (json!({ "delete": [] }), "add_tracks"),
        (json!({ "deletes": [id(1)], "delete": [id(1)] }), "deletes"),
        (json!({ "delete": id(1) }), "delete"),
        (json!({ "delete": [id(1), 7] }), "delete[1]"),
        (json!({ "delete": [id(1), id(1)] }), "delete[1]"),
        (
            json!({ "delete": [id(1)], "set_net": [{ "net_name": "SIG", "uuids": [id(1)] }] }),
            "set_net[0].uuids[0]",
        ),
        (
            json!({ "set_net": [{ "net_name": "SIG", "uuids": [] }] }),
            "set_net[0].uuids",
        ),
        (
            json!({ "set_net": [{ "net_name": "NEW", "uuids": [id(1)] }] }),
            "set_net[0].net_name",
        ),
        (
            json!({ "set_net": [{ "net_name": "", "uuids": [id(1)] }] }),
            "set_net[0].net_name",
        ),
        (json!({ "add_tracks": [7] }), "add_tracks[0]"),
        (
            json!({ "add_tracks": changed(t(), "net_name", json!("NEW")) }),
            "add_tracks[1].net_name",
        ),
        (
            json!({ "add_tracks": changed(t(), "layer", json!("In9.Cu")) }),
            "add_tracks[1].layer",
        ),
        (
            json!({ "add_tracks": changed(t(), "layer", json!("F.SilkS")) }),
            "add_tracks[1].layer",
        ),
        (
            json!({ "add_tracks": changed(t(), "width", json!(0.0000004)) }),
            "add_tracks[1].width",
        ),
        (
            json!({ "add_tracks": changed(t(), "width", json!("1")) }),
            "add_tracks[1].width",
        ),
        (
            json!({ "add_tracks": changed(t(), "width", Value::Null) }),
            "add_tracks[1].width",
        ),
        (
            json!({ "add_tracks": changed(t(), "x1", json!(3000)) }),
            "add_tracks[1].x1",
        ),
        (
            json!({ "add_tracks": changed(t(), "x1", json!(110.5000001)) }),
            "add_tracks[1]",
        ),
        (
            json!({ "add_tracks": changed(t(), "colour", json!(1)) }),
            "add_tracks[1].colour",
        ),
        (
            json!({ "add_tracks": changed(t(), "y1", json!(130)) .as_array().map(|items| json!([items[0], items[0]])) }),
            "add_tracks[1]",
        ),
        (v("drill", json!(0.6)), "add_vias[0].drill"),
        (v("drill", json!(0)), "add_vias[0].drill"),
        (v("pad_size", json!(-1)), "add_vias[0].pad_size"),
    ] {
        let result = edit(&path, args.clone(), &offline()).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], field, "{args}");
        assert_eq!(read(&path), FIXTURE);
    }
    let many: Vec<Value> = (0..2001).map(|n| json!(id(n))).collect();
    let result = edit(&path, json!({ "delete": many }), &offline()).await;
    assert_eq!(body(&result)["error"]["field"], "delete");

    for revision in [Value::Null, json!(""), json!(7)] {
        let args = json!({ "expected_routing_revision": revision, "delete": [id(1)] });
        let result = call("edit_tracks_and_vias", &path, args, &offline()).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], "expected_routing_revision");
    }
}

const OLD_BOARD: &str = "(kicad_pcb (version 20221018) (generator pcbnew)\n  \
    (layers\n    (0 \"F.Cu\" signal)\n    (31 \"B.Cu\" signal)\n  )\n  \
    (net 0 \"\")\n  (net 1 \"GND\")\n  (net 2 \"/S G\")\n\n  \
    (segment (start 1 1) (end 2 1) (width 0.25) (layer \"F.Cu\") (net 1) (tstamp aa-1))\n  \
    (segment (start 3 1) (end 4 1) (width 0.25) (layer \"F.Cu\") (net 0) (tstamp aa-2))\n)\n";

/// The form of KiCad 9 and older: nets by number, `tstamp` before KiCad 8.
#[tokio::test]
async fn older_boards_keep_their_own_form() {
    let content = OLD_BOARD;
    let (_dir, path) = board(content);
    let ctx = offline();
    let listed = list(&path, json!({}), &ctx).await;
    assert_eq!(item(&listed, "aa-1")["net"], "GND");
    assert_eq!(item(&listed, "aa-2")["net"], "");

    let args = json!({
        "set_net": [{ "net_name": "/S G", "uuids": ["aa-1", "aa-2"] }],
        "add_vias": [via("GND", 9.0, 9.0)]
    });
    let result = ok(edit(&path, args, &ctx).await);
    let text = read(&path);
    let new = result["added_vias"][0]["uuid"].as_str().unwrap();
    assert!(text.contains("(net 2) (tstamp aa-1)"), "{text}");
    assert!(text.contains("(net 2) (tstamp aa-2)"), "{text}");
    assert!(
        text.contains(&format!("\t\t(net 1)\n\t\t(tstamp \"{new}\")\n\t)")),
        "{text}"
    );

    let ancient = content.replace("20221018", "20171130");
    std::fs::write(&path, &ancient).unwrap();
    let result = edit(&path, json!({ "add_vias": [via("GND", 9.0, 9.0)] }), &ctx).await;
    assert_kind(&result, "invalid_argument");
    assert_eq!(body(&result)["error"]["field"], "board");
    assert_eq!(read(&path), ancient);
}

#[tokio::test]
async fn a_zone_refill_keeps_the_revision_and_a_track_edit_does_not() {
    let (_dir, path) = board(FIXTURE);
    let ctx = offline();
    let revision = list(&path, json!({}), &ctx).await["routing_revision"].clone();
    std::fs::write(&path, FIXTURE.replace("(xy 118 110)", "(xy 118 111)")).unwrap();
    assert_eq!(
        list(&path, json!({}), &ctx).await["routing_revision"],
        revision
    );
    std::fs::write(&path, FIXTURE.replace("(end 155 125)", "(end 155 126)")).unwrap();
    assert_ne!(
        list(&path, json!({}), &ctx).await["routing_revision"],
        revision
    );
}

/// The list names nets through the net table of an older board.
#[tokio::test]
async fn a_renamed_net_of_an_older_board_changes_the_revision() {
    let (_dir, path) = board(OLD_BOARD);
    let ctx = offline();
    let revision = list(&path, json!({}), &ctx).await["routing_revision"].clone();
    let renamed = OLD_BOARD.replace("(net 1 \"GND\")", "(net 1 \"VCC\")");
    std::fs::write(&path, &renamed).unwrap();
    let args = json!({ "expected_routing_revision": revision, "delete": ["aa-1"] });
    let result = call("edit_tracks_and_vias", &path, args, &ctx).await;
    assert_kind(&result, "stale_target");
    assert_eq!(read(&path), renamed);
}

#[tokio::test]
async fn an_older_item_that_shares_its_id_with_another_kind_is_refused() {
    let text = "  (gr_line (start 0 0) (end 1 0) (layer \"F.Cu\") (tstamp aa-1))\n)\n";
    let content = OLD_BOARD.replace("\n)\n", &format!("\n{text}"));
    let (_dir, path) = board(&content);
    let result = edit(&path, json!({ "delete": ["aa-1"] }), &offline()).await;
    assert_kind(&result, "ambiguous_target");
    assert_eq!(read(&path), content);
}

#[tokio::test]
async fn a_track_with_a_solder_mask_opening_is_already_present() {
    let content = writable().replacen(
        "(layer \"F.Cu\")\n\t\t(net \"GND\")",
        "(layers \"F.Cu\" \"F.Mask\")\n\t\t(net \"GND\")",
        1,
    );
    assert_ne!(content, writable());
    let (_dir, path) = board(&content);
    let same = json!({ "add_tracks": [{ "net_name": "GND", "layer": "F.Cu", "width": 0.25, "x1": 110, "y1": 110, "x2": 114, "y2": 110 }] });
    let result = ok(edit(&path, same, &offline()).await);
    assert_eq!(result["added_tracks"][0]["already_present"], true);
    assert_eq!(read(&path), content);
}

#[tokio::test]
async fn files_that_are_not_an_idle_board_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("a.kicad_sch", FIXTURE),
        ("a.kicad_pcb", "(kicad_sch (version 1))"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        let args = json!({ "expected_routing_revision": "saved:x", "delete": [id(1)] });
        let result = call("edit_tracks_and_vias", &path, args, &offline()).await;
        assert_kind(&result, "invalid_argument");
        assert_eq!(body(&result)["error"]["field"], "board");
        assert_eq!(read(&path), content);
    }
    let (_dir, path) = board(FIXTURE);
    std::fs::write(
        konnect_sexp::writer::kicad_editor_lock_path(&path).unwrap(),
        "{}",
    )
    .unwrap();
    let result = edit(&path, json!({ "delete": [id(1)] }), &offline()).await;
    assert_kind(&result, "unsafe_file_fallback");
    assert_eq!(read(&path), FIXTURE);
}

#[test]
fn the_schemas_are_closed_and_name_what_they_need() {
    let tools = pcb_routing::tools();
    let find = |name: &str| tools.iter().find(|tool| tool.name == name).unwrap();
    for name in ["list_tracks_and_vias", "edit_tracks_and_vias"] {
        assert_eq!(
            find(name).board_access,
            BoardAccess::LivePreferredWithFallback
        );
    }
    let schema = &find("edit_tracks_and_vias").input_schema;
    assert_eq!(
        schema["required"],
        json!(["board", "expected_routing_revision"])
    );
    assert_eq!(schema["additionalProperties"], false);
    for list in ["add_tracks", "add_vias", "set_net"] {
        let item = &schema["properties"][list]["items"];
        assert_eq!(item["additionalProperties"], false, "{list}");
        let mut required: Vec<&str> = item["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| key.as_str().unwrap())
            .collect();
        let mut known: Vec<&str> = item["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        required.sort_unstable();
        known.sort_unstable();
        assert_eq!(required, known, "{list}");
    }
}
