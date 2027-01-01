//! Tests for `edit_component`'s `pad` and `net` on a closed board
//! (docs/plans/issue-37-pad-net.md).

use super::*;

const PAD_1: &str = "\n\t\t\t(net \"SAVED_ONLY_A\")\n\t\t\t(uuid \"fb481b08";

async fn set_net(scene: &Scene, pad: &str, net: &str) -> Value {
    let arguments = json!({ "reference": "R1", "pad": pad, "net": net });
    scene.body("edit_component", arguments).await
}

/// The saved board with the net clause of R1's pad 1 replaced by `clause`.
fn with_pad_1(board: &str, clause: &str) -> String {
    assert_eq!(board.matches(PAD_1).count(), 1);
    board.replacen(PAD_1, &format!("{clause}\n\t\t\t(uuid \"fb481b08"), 1)
}

async fn assert_refused(scene: &Scene, arguments: Value, kind: &str, mention: &str) {
    let before = scene.saved();
    let result = scene.call("edit_component", arguments.clone()).await;
    assert!(result.is_error, "{arguments}: {}", text(&result));
    assert_eq!(error_kind(&result).as_deref(), Some(kind), "{arguments}");
    assert!(text(&result).contains(mention), "{}", text(&result));
    assert_eq!(scene.saved(), before, "{arguments}");
}

#[tokio::test]
async fn a_pad_net_is_replaced_removed_and_set_again_in_place() {
    for eol in ["\n", "\r\n"] {
        let scene = Scene::closed().await;
        let plain = scene.saved().replace("\r\n", "\n");
        let save = |board: &str| board.replace('\n', eol);
        std::fs::write(&scene.board, save(&plain)).unwrap();

        let body = set_net(&scene, "1", "SAVED_ONLY_B").await;
        assert_eq!(body["source"], "file", "{body}");
        assert_eq!(body["reference"], "R1");
        assert_eq!(body["pad"], "1");
        assert_eq!(body["net"], "SAVED_ONLY_B");
        assert_eq!(body["previous_nets"], json!(["SAVED_ONLY_A"]));
        assert_eq!(body["pads_changed"], 1);
        assert_eq!(body["net_created"], false);
        assert_eq!(body["changed"], true);
        let warning = body["warning"].as_str().unwrap();
        for part in ["Update PCB from Schematic", "refill", "DRC"] {
            assert!(warning.contains(part), "{warning}");
        }
        assert_eq!(
            scene.saved(),
            save(&with_pad_1(&plain, "\n\t\t\t(net \"SAVED_ONLY_B\")"))
        );

        let body = set_net(&scene, "1", "").await;
        assert_eq!(body["net"], "", "{body}");
        assert_eq!(body["previous_nets"], json!(["SAVED_ONLY_B"]));
        assert_eq!(scene.saved(), save(&with_pad_1(&plain, "")));

        let body = set_net(&scene, "1", "SAVED_ONLY_A").await;
        assert_eq!(body["previous_nets"], json!([""]), "{body}");
        assert_eq!(scene.saved(), save(&plain));
    }
}

#[tokio::test]
async fn the_pad_reader_reports_the_new_net() {
    let scene = Scene::closed().await;
    set_net(&scene, "1", "SAVED_ONLY_B").await;
    let pads = scene
        .body("get_component_pads", json!({ "reference": "R1" }))
        .await;
    assert_eq!(pads["pads"][0]["net"], "SAVED_ONLY_B", "{pads}");
}

#[tokio::test]
async fn a_pad_that_already_has_the_net_is_not_written() {
    let scene = Scene::closed().await;
    for net in ["SAVED_ONLY_A", ""] {
        set_net(&scene, "1", net).await;
        let once = std::fs::metadata(&scene.board).unwrap().modified().unwrap();
        let again = set_net(&scene, "1", net).await;
        assert_eq!(again["changed"], false, "{again}");
        assert_eq!(again["pads_changed"], 0);
        assert_eq!(
            std::fs::metadata(&scene.board).unwrap().modified().unwrap(),
            once
        );
    }
}

#[tokio::test]
async fn a_new_net_needs_create_net() {
    let scene = Scene::closed().await;
    let before = scene.saved();
    let name = r#"N "1"\é (net "X")"#;
    let mut arguments = json!({ "reference": "R1", "pad": "1", "net": name });
    assert_refused(&scene, arguments.clone(), "invalid_argument", "create_net").await;

    arguments["create_net"] = json!(true);
    let body = scene.body("edit_component", arguments).await;
    assert_eq!(body["net_created"], true, "{body}");
    assert_eq!(
        scene.saved(),
        with_pad_1(
            &before,
            "\n\t\t\t(net \"N \\\"1\\\"\\\\é (net \\\"X\\\")\")"
        )
    );
}

/// KiCad treats pads with one number as one pin. Paste openings and
/// unplated holes never carry a net.
#[tokio::test]
async fn every_copper_pad_with_the_number_gets_the_net() {
    let scene = Scene::closed().await;
    let pad = |kind: &str, layers: &str, net: &str| {
        format!("\n\t\t(pad \"1\" {kind} (at 0 0) (size 1 1) (layers {layers}){net})")
    };
    let add = |net: &str| {
        [
            pad("thru_hole circle", "\"*.Cu\"", net),
            pad("smd rect", "\"F.Paste\"", ""),
            pad("np_thru_hole circle", "\"*.Cu\"", ""),
        ]
        .concat()
    };
    let plain = scene.saved();
    let at = "\n\t\t(pad \"2\" smd rect";
    std::fs::write(
        &scene.board,
        plain.replacen(at, &format!("{}{at}", add("")), 1),
    )
    .unwrap();

    let body = set_net(&scene, "1", "SAVED_ONLY_B").await;
    assert_eq!(body["pads_changed"], 2, "{body}");
    assert_eq!(body["previous_nets"], json!(["", "SAVED_ONLY_A"]));
    let expected = with_pad_1(&plain, "\n\t\t\t(net \"SAVED_ONLY_B\")").replacen(
        at,
        &format!("{}{at}", add(" (net \"SAVED_ONLY_B\")")),
        1,
    );
    assert_eq!(scene.saved(), expected);
}

/// A client may fill in the default that the schema names.
#[tokio::test]
async fn an_explicit_default_of_create_net_changes_nothing() {
    let scene = Scene::closed().await;
    for extra in [
        json!({}),
        json!({ "value": "1k" }),
        json!({ "locked": true }),
    ] {
        let mut arguments = extra;
        arguments["reference"] = json!("R1");
        arguments["create_net"] = json!(false);
        let body = scene.body("edit_component", arguments).await;
        assert_eq!(body["reference"], "R1", "{body}");
    }
}

/// A net clause without a readable name, or two of them, is no known net.
#[tokio::test]
async fn an_unreadable_or_doubled_net_is_replaced_by_the_requested_one() {
    let scene = Scene::closed().await;
    let plain = scene.saved();
    for clause in [
        "\n\t\t\t(net)",
        "\n\t\t\t(net 1)",
        "\n\t\t\t(net \"SAVED_ONLY_A\")\n\t\t\t(net \"SAVED_ONLY_B\")",
    ] {
        for (net, expected) in [("", ""), ("SAVED_ONLY_A", "\n\t\t\t(net \"SAVED_ONLY_A\")")] {
            std::fs::write(&scene.board, with_pad_1(&plain, clause)).unwrap();
            let body = set_net(&scene, "1", net).await;
            assert_eq!(body["changed"], true, "{clause}: {body}");
            assert_eq!(body["previous_nets"], json!([null]), "{clause}");
            assert_eq!(scene.saved(), with_pad_1(&plain, expected), "{clause}");
        }
    }
}

const KICAD_9: &str = r#"(kicad_pcb (version 20241229)
  (net 0 "")
  (net 1 "GND")
  (net 2 "VCC")
  (footprint "R:R" (layer "F.Cu") (at 1 2)
    (property "Reference" "R1" (at 0 0) (layer "F.SilkS"))
    (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "GND") (pintype "passive"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu")))
)"#;

#[tokio::test]
async fn a_kicad_9_board_keeps_numbered_nets_and_needs_a_declared_one() {
    let scene = Scene::closed().await;
    std::fs::write(&scene.board, KICAD_9).unwrap();
    set_net(&scene, "1", "VCC").await;
    set_net(&scene, "2", "GND").await;
    let expected = KICAD_9
        .replace("(net 1 \"GND\") (pintype", "(net 2 \"VCC\") (pintype")
        .replace("(layers \"F.Cu\")))", "(layers \"F.Cu\") (net 1 \"GND\")))");
    assert_eq!(scene.saved(), expected);

    let new = json!({ "reference": "R1", "pad": "1", "net": "NEW", "create_net": true });
    assert_refused(&scene, new, "invalid_argument", "add_net").await;
}

#[tokio::test]
async fn bad_pad_net_requests_are_refused_without_writing() {
    let scene = Scene::closed().await;
    for (arguments, mention) in [
        (json!({ "pad": "1" }), "net"),
        (json!({ "net": "SAVED_ONLY_B" }), "pad"),
        (json!({ "create_net": true }), "create_net"),
        (
            json!({ "pad": "1", "net": "", "create_net": true }),
            "create_net",
        ),
        (json!({ "pad": "", "net": "SAVED_ONLY_B" }), "pad"),
        (json!({ "pad": "9", "net": "SAVED_ONLY_B" }), "'9'"),
        (json!({ "pad": "1", "net": "a\nb" }), "control"),
        (
            json!({ "pad": "1", "net": "SAVED_ONLY_B", "value": "1k" }),
            "pad",
        ),
        (
            json!({ "pad": "1", "net": "SAVED_ONLY_B", "locked": true }),
            "pad",
        ),
        (
            json!({ "reference": "R9", "pad": "1", "net": "SAVED_ONLY_B" }),
            "R9",
        ),
    ] {
        let mut arguments = arguments;
        if arguments.get("reference").is_none() {
            arguments["reference"] = json!("R1");
        }
        assert_refused(&scene, arguments, "invalid_argument", mention).await;
    }
    let plain = scene.saved();
    std::fs::write(&scene.board, duplicate_r1(&plain)).unwrap();
    let twice = json!({ "reference": "R1", "pad": "1", "net": "SAVED_ONLY_B" });
    assert_refused(&scene, twice.clone(), "invalid_argument", "more than once").await;

    std::fs::write(&scene.board, &plain).unwrap();
    let lock = konnect_sexp::writer::kicad_editor_lock_path(&scene.board).unwrap();
    std::fs::write(&lock, "{}").unwrap();
    assert_refused(&scene, twice, "unsafe_file_fallback", "").await;
}

#[tokio::test]
async fn a_pad_without_copper_takes_no_net() {
    let scene = Scene::closed().await;
    for (from, to) in [
        ("(pad \"1\" smd rect", "(pad \"1\" np_thru_hole rect"),
        (
            "(layers \"F.Cu\" \"F.Mask\" \"F.Paste\")\n\t\t\t(net \"SAVED_ONLY_A\")",
            "(layers \"F.Paste\")\n\t\t\t(net \"SAVED_ONLY_A\")",
        ),
    ] {
        let plain = scene.saved();
        assert!(plain.contains(from), "{from}");
        std::fs::write(&scene.board, plain.replace(from, to)).unwrap();
        let arguments = json!({ "reference": "R1", "pad": "1", "net": "SAVED_ONLY_B" });
        assert_refused(&scene, arguments, "invalid_argument", "copper").await;
        std::fs::write(&scene.board, plain).unwrap();
    }
}

#[tokio::test]
async fn a_locked_footprint_keeps_its_nets_but_a_repeat_is_no_error() {
    let scene = Scene::closed().await;
    set_lock(&scene, "R1", true).await;
    let arguments = json!({ "reference": "R1", "pad": "1", "net": "SAVED_ONLY_B" });
    assert_refused(&scene, arguments, "plan_blocked", "locked").await;
    let same = set_net(&scene, "1", "SAVED_ONLY_A").await;
    assert_eq!(same["changed"], false, "{same}");
}

/// The readback of the planned text refuses anything but the requested net.
#[test]
fn a_pad_net_readback_refuses_any_other_change() {
    use crate::tools::pad_net::verify_pad_net_edit;
    let before = konnect_sexp::parse_sexp(KICAD_9).unwrap();
    let verify = |updated: &str| verify_pad_net_edit(&before, updated, "R1", "1", "VCC");
    let edited = KICAD_9.replace("(net 1 \"GND\") (pintype", "(net 2 \"VCC\") (pintype");
    assert_eq!(verify(&edited), Ok(()));
    for (updated, reason) in [
        (KICAD_9.to_string(), "does not show the requested net"),
        (edited.replace("\"passive\"", "\"input\""), "pad '1'"),
        (edited.replace("(at 1 0)", "(at 2 0)"), "another clause"),
        (edited.replace("(at 1 2)", "(at 1 3)"), "another clause"),
        (
            edited.replace("(net 0 \"\")", "(net 9 \"\")"),
            "another board item",
        ),
        (
            edited.replace("  (net 0 \"\")\n", ""),
            "number of board items",
        ),
    ] {
        let error = verify(&updated).unwrap_err();
        assert!(error.contains(reason), "{reason}: {error}");
    }
}
