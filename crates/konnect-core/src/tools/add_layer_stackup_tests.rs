//! `add_layer` on a board that has a stackup (#178). The board is a KiCad demo
//! with two copper layers; what KiCad makes of the result is checked by
//! `added_inner_copper_keeps_the_stackup_whole` in `konnect/tests/e2e_kicad.rs`.

use super::add_layer_tests::{add, board_with, body, table};
use super::*;

const TWO_LAYER: &str = include_str!("../../../konnect-sexp/tests/fixtures/ecc83-pp.kicad_pcb");

fn ply(kind: &str, thickness: f64, material: &str) -> serde_json::Value {
    json!({
        "type": kind, "thickness_mm": thickness, "material": material,
        "epsilon_r": 4.4, "loss_tangent": 0.02
    })
}

fn values() -> serde_json::Value {
    json!({
        "dielectrics": [
            ply("prepreg", 0.2104, "7628"),
            ply("core", 1.065, "FR4"),
            ply("prepreg", 0.2104, "say \"7628\"")
        ],
        "copper_thickness_mm": [0.0152, 0.0175]
    })
}

fn request() -> serde_json::Value {
    json!({"layer_name": "In1.Cu", "stackup": values()})
}

/// The names the stackup lists, from the top.
fn stackup_entries(content: &str) -> Vec<String> {
    let tree = parse_sexp(content).unwrap();
    let stackup = tree.find("setup").unwrap().find("stackup").unwrap();
    stackup
        .find_all("layer")
        .iter()
        .map(|e| e.get(1).unwrap().as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn a_two_layer_board_becomes_four_layers_in_the_table_and_the_stackup() {
    let (_dir, path) = board_with(TWO_LAYER);
    let result = add(&path, request()).await;
    assert!(!result.is_error, "{}", body(&result));
    let answer = body(&result);
    assert_eq!(answer["copper_layer_count"], 4);
    assert_eq!(
        answer["board_thickness_mm"],
        json!({"old": 1.6, "new": 1.6085})
    );
    assert_eq!(
        answer["inserted_stackup"],
        json!([
            {"name": "dielectric 1", "type": "prepreg", "thickness_mm": 0.2104,
             "material": "7628", "epsilon_r": 4.4, "loss_tangent": 0.02},
            {"name": "In1.Cu", "type": "copper", "thickness_mm": 0.0152},
            {"name": "dielectric 2", "type": "core", "thickness_mm": 1.065,
             "material": "FR4", "epsilon_r": 4.4, "loss_tangent": 0.02},
            {"name": "In2.Cu", "type": "copper", "thickness_mm": 0.0175},
            {"name": "dielectric 3", "type": "prepreg", "thickness_mm": 0.2104,
             "material": "say \"7628\"", "epsilon_r": 4.4, "loss_tangent": 0.02},
        ])
    );
    let replaced = answer["replaced_dielectric"].as_str().unwrap();
    assert!(replaced.contains("(thickness 1.51)"), "{replaced}");

    // Undoing the three edits by hand must give the original back, so nothing
    // else on the board moved.
    let written = std::fs::read_to_string(&path).unwrap();
    let inserted = "(layer \"dielectric 1\" (type \"prepreg\") (thickness 0.2104) (material \"7628\") (epsilon_r 4.4) (loss_tangent 0.02))\r\n\t\t\t\
         (layer \"In1.Cu\" (type \"copper\") (thickness 0.0152))\r\n\t\t\t\
         (layer \"dielectric 2\" (type \"core\") (thickness 1.065) (material \"FR4\") (epsilon_r 4.4) (loss_tangent 0.02))\r\n\t\t\t\
         (layer \"In2.Cu\" (type \"copper\") (thickness 0.0175))\r\n\t\t\t\
         (layer \"dielectric 3\" (type \"prepreg\") (thickness 0.2104) (material \"say \\\"7628\\\"\") (epsilon_r 4.4) (loss_tangent 0.02))";
    assert!(written.contains(inserted), "{}", &written[..4000]);
    let restored = written
        .replacen(inserted, replaced, 1)
        .replacen("(thickness 1.6085)", "(thickness 1.6)", 1)
        .replacen(
            "(4 \"In1.Cu\" signal)\n\t\t(6 \"In2.Cu\" signal)\n\t\t",
            "",
            1,
        );
    assert!(restored == TWO_LAYER, "another part of the board changed");
}

#[tokio::test]
async fn a_second_pair_goes_below_the_first_and_leaves_its_entries_alone() {
    let (_dir, path) = board_with(TWO_LAYER);
    assert!(!add(&path, request()).await.is_error);
    let four = std::fs::read_to_string(&path).unwrap();
    let result = add(&path, json!({"layer_name": "In4.Cu", "stackup": values()})).await;
    assert!(!result.is_error, "{}", body(&result));
    let six = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        stackup_entries(&six),
        [
            "F.SilkS",
            "F.Paste",
            "F.Mask",
            "F.Cu",
            "dielectric 1",
            "In1.Cu",
            "dielectric 2",
            "In2.Cu",
            "dielectric 3",
            "In3.Cu",
            "dielectric 4",
            "In4.Cu",
            "dielectric 5",
            "B.Cu",
            "B.Mask",
            "B.Paste",
            "B.SilkS",
        ]
    );
    let upper = four.find("(layer \"dielectric 1\"").unwrap()
        ..four.find("(layer \"dielectric 3\"").unwrap();
    assert!(six.contains(&four[upper]), "the first pair changed");
    // 1.6085 - 0.2104 + 0.2104 + 0.0152 + 1.065 + 0.0175 + 0.2104
    assert_eq!(
        body(&result)["board_thickness_mm"],
        json!({"old": 1.6085, "new": 2.9166})
    );
    assert_eq!(table(&path).len(), 24);
}

#[tokio::test]
async fn each_missing_or_malformed_value_is_refused_by_name_without_writing() {
    let (_dir, path) = board_with(TWO_LAYER);
    let missing = add(&path, json!({"layer_name": "In1.Cu"})).await;
    assert!(missing.is_error);
    assert_eq!(body(&missing)["error"]["field"], "stackup");

    let without = |pointer: &str, key: &str| {
        let mut v = values();
        let parent = v.pointer_mut(pointer).unwrap().as_object_mut().unwrap();
        assert!(parent.remove(key).is_some());
        v
    };
    let with = |pointer: &str, value: serde_json::Value| {
        let mut v = values();
        *v.pointer_mut(pointer).unwrap() = value;
        v
    };
    let mut extra = values();
    extra["dielectrics"][0]["colour"] = json!("red");
    let mut extra_top = values();
    extra_top["finish"] = json!("ENIG");
    let short = with("/dielectrics", json!([ply("core", 1.0, "FR4")]));
    for (field, stackup) in [
        ("stackup", json!(null)),
        ("stackup.finish", extra_top),
        ("stackup.dielectrics", without("", "dielectrics")),
        ("stackup.dielectrics", short),
        (
            "stackup.copper_thickness_mm",
            without("", "copper_thickness_mm"),
        ),
        (
            "stackup.copper_thickness_mm",
            with("/copper_thickness_mm", json!([0.035])),
        ),
        (
            "stackup.copper_thickness_mm[1]",
            with("/copper_thickness_mm/1", json!("0.035")),
        ),
        (
            "stackup.copper_thickness_mm[0]",
            with("/copper_thickness_mm/0", json!(0.0000001)),
        ),
        ("stackup.dielectrics[0].colour", extra),
        (
            "stackup.dielectrics[1]",
            with("/dielectrics/1", json!("core")),
        ),
        (
            "stackup.dielectrics[1].type",
            without("/dielectrics/1", "type"),
        ),
        (
            "stackup.dielectrics[1].type",
            with("/dielectrics/1/type", json!("copper")),
        ),
        (
            "stackup.dielectrics[1].thickness_mm",
            without("/dielectrics/1", "thickness_mm"),
        ),
        (
            "stackup.dielectrics[1].thickness_mm",
            with("/dielectrics/1/thickness_mm", json!(-1)),
        ),
        (
            "stackup.dielectrics[1].thickness_mm",
            with("/dielectrics/1/thickness_mm", json!(3000)),
        ),
        (
            "stackup.dielectrics[1].material",
            without("/dielectrics/1", "material"),
        ),
        (
            "stackup.dielectrics[1].material",
            with("/dielectrics/1/material", json!(" ")),
        ),
        (
            "stackup.dielectrics[1].material",
            with("/dielectrics/1/material", json!("not specified")),
        ),
        (
            "stackup.dielectrics[1].material",
            with("/dielectrics/1/material", json!("a\nb")),
        ),
        (
            "stackup.dielectrics[1].epsilon_r",
            without("/dielectrics/1", "epsilon_r"),
        ),
        (
            "stackup.dielectrics[1].epsilon_r",
            with("/dielectrics/1/epsilon_r", json!(0.5)),
        ),
        (
            "stackup.dielectrics[1].loss_tangent",
            without("/dielectrics/1", "loss_tangent"),
        ),
        (
            "stackup.dielectrics[1].loss_tangent",
            with("/dielectrics/1/loss_tangent", json!(-0.1)),
        ),
    ] {
        let result = add(&path, json!({"layer_name": "In1.Cu", "stackup": stackup})).await;
        assert!(result.is_error, "{field}");
        assert_eq!(body(&result)["error"]["field"], field);
    }
    assert!(std::fs::read_to_string(&path).unwrap() == TWO_LAYER);
}

#[tokio::test]
async fn stackup_values_that_would_be_ignored_are_refused() {
    let bare =
        "(kicad_pcb (general (thickness 1.6)) (layers (0 \"F.Cu\" signal) (2 \"B.Cu\" signal)))";
    for (content, name) in [(bare, "In1.Cu"), (TWO_LAYER, "User.1")] {
        let (_dir, path) = board_with(content);
        let result = add(&path, json!({"layer_name": name, "stackup": values()})).await;
        assert!(result.is_error, "{name}");
        assert_eq!(body(&result)["error"]["field"], "stackup");
        assert!(std::fs::read_to_string(&path).unwrap() == content);
    }
}

#[tokio::test]
async fn a_board_whose_stackup_cannot_be_trusted_is_refused_without_writing() {
    let swap = |from: &str, to: &str| {
        assert!(TWO_LAYER.contains(from), "{from}");
        TWO_LAYER.replacen(from, to, 1)
    };
    let dielectric = "(layer \"dielectric 1\"";
    for (case, content, says) in [
        (
            "a stackup entry the layer table lacks",
            swap("\t\t(5 \"F.SilkS\" user \"F.Silkscreen\")\r\n", ""),
            "F.SilkS",
        ),
        (
            "a stackup for four layers on a two-layer board",
            swap(dielectric, "(layer \"dielectric 1\" (type \"core\") (thickness 1))\r\n\t\t\t(layer \"In1.Cu\" (type \"copper\") (thickness 0.035))\r\n\t\t\t(layer \"dielectric 2\""),
            "In1.Cu",
        ),
        (
            "an unnamed thickness",
            swap("(color \"Green\")\r\n\t\t\t\t(thickness 0.01)", "(color \"Green\")"),
            "F.Mask",
        ),
        (
            "a locked dielectric",
            swap("(thickness 1.51)", "(thickness 1.51 locked)"),
            "locked",
        ),
        (
            "a locked ply below the first",
            swap("(loss_tangent 0.02)", "(loss_tangent 0.02) addsublayer (thickness 0.2 locked) (material \"PI\") (epsilon_r 3) (loss_tangent 0)"),
            "locked",
        ),
        (
            "a mask of no thickness",
            swap("(thickness 0.01)", "(thickness 0)"),
            "F.Mask",
        ),
        (
            "thicknesses past any sum",
            TWO_LAYER.replace("(thickness 0.035)", "(thickness 10000000000000)"),
            "F.Cu",
        ),
        (
            "a second stackup",
            swap("(pad_to_mask_clearance", "(stackup)\r\n\t\t(pad_to_mask_clearance"),
            "exactly one",
        ),
        (
            "no board thickness",
            swap("\t\t(thickness 1.6)\r\n", ""),
            "general",
        ),
    ] {
        let (_dir, path) = board_with(&content);
        let result = add(&path, request()).await;
        assert!(result.is_error, "{case}");
        let text = body(&result).to_string();
        assert!(text.contains(says), "{case}: {text}");
        assert!(std::fs::read_to_string(&path).unwrap() == content, "{case}");
    }
}

#[tokio::test]
async fn a_dielectric_with_sublayers_counts_in_full() {
    let plies = TWO_LAYER.replacen(
        "(loss_tangent 0.02)",
        "(loss_tangent 0.02) addsublayer (thickness 0.2) (material \"PI\") (epsilon_r 3.2) (loss_tangent 0.001)",
        1,
    );
    let (_dir, path) = board_with(&plies);
    let result = add(&path, request()).await;
    assert!(!result.is_error, "{}", body(&result));
    assert!(body(&result)["replaced_dielectric"]
        .as_str()
        .unwrap()
        .contains("addsublayer"));

    // The same slot kept: make the four-layer board's first dielectric two
    // plies, then add a pair below it.
    let four = std::fs::read_to_string(&path).unwrap().replacen(
        "(loss_tangent 0.02)",
        "(loss_tangent 0.02) addsublayer (thickness 0.2) (material \"PI\") (epsilon_r 3.2) (loss_tangent 0.001)",
        1,
    );
    std::fs::write(&path, four).unwrap();
    let result = add(&path, json!({"layer_name": "In3.Cu", "stackup": values()})).await;
    assert!(!result.is_error, "{}", body(&result));
    assert_eq!(body(&result)["board_thickness_mm"]["new"], 3.1166);
}

#[tokio::test]
async fn a_stackup_that_does_not_read_back_as_planned_is_refused() {
    let tree = parse_sexp(TWO_LAYER).unwrap();
    let plan = plan_add_layer(&tree, "In1.Cu", "signal").unwrap();
    let values = PairStackup::from_args(&request()).unwrap();
    let stackup = plan_pair_stackup(TWO_LAYER, &tree, &plan, values)
        .unwrap()
        .unwrap();
    let (_dir, path) = board_with(TWO_LAYER);
    assert!(!add(&path, request()).await.is_error);
    let good = std::fs::read_to_string(&path).unwrap();
    let check = |content: &str| edit_reads_back(content, &plan.table, Some(&stackup));
    assert_eq!(check(&good), Ok(()));
    for (from, to) in [
        ("(layer \"In1.Cu\"", "(layer \"In2.Cu\""),
        ("(thickness 0.0152)", "(thickness 0.0151)"),
        ("(thickness 1.6085)", "(thickness 1.6)"),
        ("(color \"Green\")", "(color \"Red\")"),
        ("(stackup", "(stackdown"),
        ("(4 \"In1.Cu\" signal)", ""),
    ] {
        assert!(good.contains(from), "{from}");
        assert!(check(&good.replacen(from, to, 1)).is_err(), "{from}");
    }
}

#[test]
fn the_advertised_dielectric_types_are_the_accepted_ones() {
    let tool = tools().into_iter().find(|t| t.name == "add_layer").unwrap();
    let advertised = tool.input_schema["properties"]["stackup"]["properties"]["dielectrics"]
        ["items"]["properties"]["type"]["enum"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(advertised, [json!("core"), json!("prepreg")]);
    for kind in advertised {
        let mut call = request();
        call["stackup"]["dielectrics"][0]["type"] = kind;
        assert!(PairStackup::from_args(&call).is_ok());
    }
}

#[tokio::test]
async fn text_that_looks_like_a_layer_table_is_left_alone() {
    let titled = TWO_LAYER.replacen(
        "(paper \"A4\")",
        "(paper \"A4\")\r\n\t(title_block\r\n\t\t(title \"a (layers b\")\r\n\t)",
        1,
    );
    let (_dir, path) = board_with(&titled);
    let result = add(&path, request()).await;
    assert!(!result.is_error, "{}", body(&result));
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("(title \"a (layers b\")"));
}

#[tokio::test]
async fn a_ply_without_a_thickness_is_refused_even_if_another_has_two() {
    let (_dir, path) = board_with(TWO_LAYER);
    assert!(!add(&path, request()).await.is_error);
    let uneven = std::fs::read_to_string(&path).unwrap().replacen(
        "(thickness 0.2104)",
        "(thickness 0.1) (thickness 0.2) addsublayer (material \"PI\")",
        1,
    );
    std::fs::write(&path, &uneven).unwrap();
    let result = add(&path, json!({"layer_name": "In3.Cu", "stackup": values()})).await;
    assert!(body(&result).to_string().contains("dielectric 1"));
    assert!(std::fs::read_to_string(&path).unwrap() == uneven);
}

#[tokio::test]
async fn a_setting_between_two_entries_is_not_repeated() {
    let finish = "(copper_finish \"None\")";
    let moved = TWO_LAYER.replacen(finish, "", 1).replacen(
        "(layer \"dielectric 1\"",
        &format!("{finish}\r\n\t\t\t(layer \"dielectric 1\""),
        1,
    );
    let (_dir, path) = board_with(&moved);
    let result = add(&path, request()).await;
    assert!(!result.is_error, "{}", body(&result));
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(written.matches(finish).count(), 1);
}

#[tokio::test]
async fn a_board_thicker_than_kicad_can_store_is_refused() {
    let (_dir, path) = board_with(TWO_LAYER);
    let mut call = request();
    for index in 0..3 {
        call["stackup"]["dielectrics"][index]["thickness_mm"] = json!(1000);
    }
    let result = add(&path, call).await;
    assert!(result.is_error);
    assert!(body(&result).to_string().contains("mm thick"));
    assert!(std::fs::read_to_string(&path).unwrap() == TWO_LAYER);
}
