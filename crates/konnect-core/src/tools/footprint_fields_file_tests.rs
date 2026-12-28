//! Tests for the closed-board path of `edit_footprint_fields`
//! (`docs/plans/footprint-field-text-ext.md` §2, §5).
//!
//! The fixture is six footprints of a two-sided board as KiCad 10.0.8 saved
//! it (CRLF line ends included). The expected board positions below are what
//! KiCad reported for the same footprints over IPC right after that save, so
//! they do not come from the transform under test.

use super::*;
use crate::mcp::error::extract_error_kind;
use crate::tools::pcb_board::board_mock;

const FIXTURE: &str = include_str!("../../tests/fixtures/footprint_fields_kicad10_0_8.kicad_pcb");

fn edit(index: usize, reference: &str, field: &str) -> FieldEdit {
    FieldEdit {
        index,
        reference: reference.into(),
        kind: FieldKind::parse(field),
        x: None,
        y: None,
        dx: None,
        dy: None,
        rotation: None,
        visible: None,
        height_mm: None,
        width_mm: None,
        thickness_mm: None,
        layer: None,
        text: None,
    }
}

/// The saved field as the file path reads it.
fn read(content: &str, reference: &str, field: &str) -> Field {
    let blocks = footprint_blocks(content).unwrap();
    let block = blocks
        .iter()
        .find(|b| footprint_reference(&b.node).as_deref() == Some(reference))
        .unwrap();
    let spans = property_spans(&content[block.start..block.end], field);
    let [(_, _, property)] = spans.as_slice() else {
        panic!("{reference} {field}: {} properties", spans.len());
    };
    property_field(property, footprint_at(&block.node).unwrap()).unwrap()
}

fn layer_of(field: &Field) -> String {
    layer_text(field.text.as_ref().unwrap().layer)
}

fn stroke_of(field: &Field) -> i64 {
    attributes_of(field).stroke_width.map_or(0, |d| d.value_nm)
}

fn size_of(field: &Field) -> (i64, i64) {
    let size = attributes_of(field).size.unwrap();
    (size.x_nm, size.y_nm)
}

fn angle_of(field: &Field) -> f64 {
    normalize_angle(attributes_of(field).angle.unwrap().value_degrees)
}

fn plan(content: &str, edits: &[FieldEdit]) -> (String, Vec<Planned>) {
    match plan_file(content, edits) {
        Ok(plan) => plan,
        Err(e) => panic!("{e:?}"),
    }
}

fn changed_lines(before: &str, after: &str) -> Vec<(String, String)> {
    let (a, b): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    assert_eq!(a.len(), b.len(), "line count changed");
    a.iter()
        .zip(&b)
        .filter(|(x, y)| x != y)
        .map(|(x, y)| (x.to_string(), y.to_string()))
        .collect()
}

// ─── Reading ──────────────────────────────────────────────────────────────────

#[test]
fn saved_fields_read_as_kicad_reports_them_over_ipc() {
    // (reference, field, x nm, y nm, angle, width nm, height nm, stroke nm, visible, layer)
    let cases = [
        (
            "R5",
            "Reference",
            140_500_000,
            84_120_000,
            180.0,
            800_000,
            800_000,
            150_000,
            true,
            "B.SilkS",
        ),
        (
            "R5",
            "MPN",
            141_500_000,
            79_970_000,
            0.0,
            500_000,
            900_000,
            120_000,
            true,
            "B.SilkS",
        ),
        (
            "R5",
            "Description",
            141_500_000,
            82_470_000,
            180.0,
            1_270_000,
            1_270_000,
            0,
            true,
            "B.Fab",
        ),
        (
            "D15", "MPN", 87_000_000, 68_500_000, 0.0, 1_000_000, 1_000_000, 150_000, false,
            "F.Fab",
        ),
        (
            "D1",
            "Reference",
            168_000_000,
            57_000_000,
            0.0,
            1_000_000,
            1_000_000,
            0,
            true,
            "F.SilkS",
        ),
        (
            "C10",
            "Reference",
            144_880_000,
            81_400_000,
            270.0,
            800_000,
            800_000,
            150_000,
            true,
            "B.SilkS",
        ),
        (
            "C10",
            "Value",
            141_520_000,
            81_400_000,
            270.0,
            1_000_000,
            1_000_000,
            0,
            false,
            "B.SilkS",
        ),
        (
            "C13",
            "Value",
            142_500_000,
            88_180_000,
            0.0,
            1_000_000,
            1_000_000,
            0,
            false,
            "B.SilkS",
        ),
        (
            "C1",
            "Reference",
            173_920_000,
            78_000_000,
            90.0,
            800_000,
            800_000,
            150_000,
            true,
            "B.SilkS",
        ),
        (
            "C1",
            "Value",
            177_280_000,
            78_000_000,
            90.0,
            1_000_000,
            1_000_000,
            0,
            false,
            "B.SilkS",
        ),
    ];
    for (reference, field, x, y, angle, width, height, stroke, visible, layer) in cases {
        let read = read(FIXTURE, reference, field);
        let at = format!("{reference} {field}");
        assert_eq!(position_of(&read), (x, y), "{at}");
        assert_eq!(angle_of(&read), angle, "{at}");
        assert_eq!(size_of(&read), (width, height), "{at}");
        assert_eq!(stroke_of(&read), stroke, "{at}");
        assert_eq!(read.visible, visible, "{at}");
        assert_eq!(layer_of(&read), layer, "{at}");
        // Measured over IPC on 10.0.8: without a token, only Reference and
        // Value are not kept upright.
        let keep_upright = read
            .text
            .as_ref()
            .and_then(|t| t.text.as_ref())
            .and_then(|t| t.attributes.as_ref())
            .is_some_and(|a| a.keep_upright);
        assert_eq!(
            keep_upright,
            !matches!(field, "Reference" | "Value"),
            "{at}"
        );
    }
}

// ─── Planning and rewriting ───────────────────────────────────────────────────

#[test]
fn moving_a_field_of_a_turned_back_side_footprint_rewrites_only_its_at() {
    // C10 sits on B.Cu turned 90°; its Reference reads back at 144.88/81.4.
    let mut moved = edit(0, "C10", "Reference");
    moved.dx = Some(-1.0);
    let (updated, planned) = plan(FIXTURE, &[moved]);
    assert!(planned[0].changed);
    assert_eq!(
        changed_lines(FIXTURE, &updated),
        [(
            "\t\t\t(at 0 1.68 270)".to_string(),
            "\t\t\t(at 0 0.68 270)".to_string()
        )]
    );
    assert_eq!(
        position_of(&read(&updated, "C10", "Reference")),
        (143_880_000, 81_400_000)
    );
}

#[test]
fn absolute_positions_and_angles_land_on_both_sides() {
    let mut front = edit(0, "D15", "Reference"); // F.Cu, turned 180°
    front.x = Some(88.25);
    front.y = Some(66.5);
    front.rotation = Some(-90.0);
    let mut back = edit(1, "C1", "Value"); // B.Cu, turned -90°
    back.y = Some(79.0);
    let (updated, _) = plan(FIXTURE, &[front, back]);
    let d15 = read(&updated, "D15", "Reference");
    assert_eq!(position_of(&d15), (88_250_000, 66_500_000));
    assert_eq!(angle_of(&d15), 270.0);
    assert_eq!(
        position_of(&read(&updated, "C1", "Value")),
        (177_280_000, 79_000_000)
    );
}

#[test]
fn every_property_is_written_where_kicad_writes_it() {
    let mut hide = edit(0, "R5", "Reference");
    hide.visible = Some(false);
    let mut stroke = edit(1, "R5", "Value"); // saved without a thickness clause
    stroke.thickness_mm = Some(0.12);
    let mut user = edit(2, "R5", "MPN");
    user.width_mm = Some(0.6);
    user.height_mm = Some(1.0);
    user.layer = Some("B.Fab".into());
    user.rotation = Some(90.0);
    let mut show = edit(3, "D15", "MPN");
    show.visible = Some(true);
    let (updated, planned) = plan(FIXTURE, &[hide, stroke, user, show]);
    assert!(planned.iter().all(|p| p.changed));

    assert!(updated.contains(
        "(property \"Reference\" \"R5\"\r\n\t\t\t(at 0 1.65 180)\r\n\t\t\t(unlocked yes)\r\n\t\t\t(layer \"B.SilkS\")\r\n\t\t\t(hide yes)\r\n\t\t\t(uuid"
    ));
    assert!(updated.contains("(size 1 1)\r\n\t\t\t\t\t(thickness 0.12)"));
    assert!(updated.contains("(at 1 -2.5 90)\r\n\t\t\t(layer \"B.Fab\")"));
    assert!(updated.contains("(size 1 0.6)"));
    assert!(!updated.contains("(property \"MPN\" \"TEST-D15\"\r\n\t\t\t(at 0 -2.5 0)\r\n\t\t\t(layer \"F.Fab\")\r\n\t\t\t(hide yes)"));

    assert!(!read(&updated, "R5", "Reference").visible);
    assert_eq!(stroke_of(&read(&updated, "R5", "Value")), 120_000);
    let mpn = read(&updated, "R5", "MPN");
    assert_eq!(size_of(&mpn), (600_000, 1_000_000));
    assert_eq!(layer_of(&mpn), "B.Fab");
    assert_eq!(angle_of(&mpn), 90.0);
    assert!(read(&updated, "D15", "MPN").visible);
    assert!(konnect_sexp::parse_sexp(&updated).is_ok());
}

#[test]
fn an_edit_that_changes_nothing_rewrites_nothing() {
    let mut same = edit(0, "R5", "Reference");
    same.x = Some(140.5);
    same.visible = Some(true);
    let (updated, planned) = plan(FIXTURE, &[same]);
    assert!(!planned[0].changed);
    assert_eq!(updated, FIXTURE);
}

#[test]
fn refusals_are_collected_and_nothing_is_written() {
    let locked = FIXTURE.replacen(
        "(footprint \"Capacitor_SMD:C_0805_2012Metric\"\r\n\t\t(layer \"B.Cu\")",
        "(footprint \"Capacitor_SMD:C_0805_2012Metric\"\r\n\t\t(locked yes)\r\n\t\t(layer \"B.Cu\")",
        1,
    );
    assert_ne!(locked, FIXTURE, "fixture must contain the locked footprint");
    let first_locked = footprint_blocks(&locked)
        .unwrap()
        .into_iter()
        .find(|b| konnect_sexp::board::footprint_locked(&b.node))
        .map(|b| footprint_reference(&b.node).unwrap())
        .unwrap();
    let mpn = "\t\t(property \"MPN\" \"TEST-R5\"";
    let i = locked.find(mpn).unwrap();
    let end = i + locked[i..].find("\r\n\t\t)\r\n").unwrap() + "\r\n\t\t)\r\n".len();
    let doubled = format!("{}{}{}", &locked[..end], &locked[i..end], &locked[end..]);
    let ghost = doubled.replacen(
        "\t\t(property \"Reference\" \"D1\"",
        "\t\t(property \"Ghost\" \"x\")\r\n\t\t(property \"Reference\" \"D1\"",
        1,
    );

    let mut edits = vec![
        edit(0, &first_locked, "Reference"),
        edit(1, "R5", "MPN"),
        edit(2, "C13", "MPN"),
        edit(3, "D1", "Reference"),
        edit(4, "U9", "Reference"),
        edit(5, "D1", "Ghost"),
    ];
    for e in &mut edits {
        e.dx = Some(1.0);
    }
    edits[3].layer = Some("B.SilkS".into());
    let Err(FilePlanError::Refused(refusals)) = plan_file(&ghost, &edits) else {
        panic!("expected refusals");
    };
    let codes: Vec<_> = refusals.iter().map(|r| r.code).collect();
    for code in [
        "locked",
        "ambiguous_field",
        "missing_field",
        "wrong_side",
        "missing_footprint",
        "unsupported_field",
    ] {
        assert!(codes.contains(&code), "{code} missing from {codes:?}");
    }
}

#[test]
fn a_legacy_fp_text_field_is_refused_not_rewritten() {
    let start = FIXTURE
        .find("\t\t(property \"Value\" \"WS2812B-V6\"")
        .unwrap();
    let end = start + FIXTURE[start..].find("\r\n\t\t)\r\n").unwrap() + "\r\n\t\t)\r\n".len();
    let legacy = format!(
        "{}\t\t(fp_text value \"WS2812B-V6\" (at 0 2.5 180) (layer \"F.Fab\"))\r\n{}",
        &FIXTURE[..start],
        &FIXTURE[end..]
    );
    let reference = footprint_blocks(&legacy)
        .unwrap()
        .into_iter()
        .find(|b| legacy_field_text(&b.node, &FieldKind::Value))
        .map(|b| footprint_reference(&b.node).unwrap())
        .unwrap();
    let mut moved = edit(0, &reference, "Value");
    moved.dx = Some(1.0);
    let Err(FilePlanError::Refused(refusals)) = plan_file(&legacy, &[moved]) else {
        panic!("expected a refusal");
    };
    assert_eq!(refusals[0].code, "unsupported_field");
}

#[test]
fn the_prepared_text_is_checked_before_anything_is_written() {
    // A rewrite that also touched another footprint must never reach disk.
    let stray = FIXTURE.replacen("(at 0 1.68 0)", "(at 0 1.7 0)", 1);
    assert_ne!(stray, FIXTURE);
    let error = check_prepared(FIXTURE, &stray, &[], &HashSet::new()).unwrap_err();
    assert!(error.contains("untouched footprint"), "{error}");

    // And the edited field must hold exactly what was planned.
    let mut moved = edit(0, "C10", "Reference");
    moved.dx = Some(-1.0);
    let (updated, mut planned) = plan(FIXTURE, &[moved]);
    let touched: HashSet<usize> = [3].into();
    assert_eq!(
        check_prepared(FIXTURE, &updated, &planned, &touched),
        Ok(())
    );
    planned[0]
        .after
        .text
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .position
        .as_mut()
        .unwrap()
        .x_nm += 5;
    let error = check_prepared(FIXTURE, &updated, &planned, &touched).unwrap_err();
    assert!(error.contains("would be written at"), "{error}");
}

// ─── Handler ──────────────────────────────────────────────────────────────────

fn body(result: &CallToolResult) -> Value {
    let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
        panic!("text response required");
    };
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

#[tokio::test]
async fn a_board_kicad_does_not_hold_is_edited_in_the_saved_file() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("closed.kicad_pcb");
    std::fs::write(&board, FIXTURE).unwrap();
    let other = dir.path().join("other.kicad_pcb");
    let server = board_mock::spawn_kicad_holding_board(&other, |_| None);
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    let call = |edits: Value, dry_run: bool| {
        let args = json!({ "board": board.to_string_lossy(), "edits": edits, "dry_run": dry_run });
        let ctx = &ctx;
        async move { handle_edit_footprint_fields(&args, ctx).await.unwrap() }
    };

    let preview = call(
        json!([{ "reference": "C10", "field": "Reference", "dx": -1 }]),
        true,
    )
    .await;
    assert!(!preview.is_error, "{:?}", preview.content);
    assert_eq!(body(&preview)["dry_run"], true);
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);

    let refused = call(
        json!([{ "reference": "C10", "field": "Reference", "layer": "F.SilkS" }]),
        false,
    )
    .await;
    assert_eq!(
        extract_error_kind(&refused).as_deref(),
        Some("plan_blocked")
    );
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);

    let unchanged = call(
        json!([{ "reference": "R5", "field": "Reference", "x": 140.5 }]),
        false,
    )
    .await;
    assert_eq!(body(&unchanged)["changed"], 0);
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);

    let result = call(
        json!([
            { "reference": "C10", "field": "Reference", "dx": -1 },
            { "reference": "R5", "field": "MPN", "visible": false }
        ]),
        false,
    )
    .await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["source"], "file");
    assert_eq!(body["changed"], 2);
    assert_eq!(body["fallback_reason"]["kind"], "board_not_open");
    assert_eq!(body["edits"][0]["after"]["x"], 143.88);
    let written = std::fs::read_to_string(&board).unwrap();
    assert_eq!(
        position_of(&read(&written, "C10", "Reference")),
        (143_880_000, 81_400_000)
    );
    assert!(!read(&written, "R5", "MPN").visible);
}

#[tokio::test]
async fn unreachable_kicad_with_a_board_lock_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("locked.kicad_pcb");
    std::fs::write(&board, FIXTURE).unwrap();
    std::fs::write(dir.path().join("~locked.kicad_pcb.lck"), "lock").unwrap();
    let ctx = board_mock::ctx_talking_to(String::new());
    let result = handle_edit_footprint_fields(
        &json!({ "board": board.to_string_lossy(),
                 "edits": [{ "reference": "C10", "field": "Reference", "dx": 1 }] }),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("unsafe_file_fallback"),
        "{:?}",
        result.content
    );
    assert!(format!("{:?}", result.content).contains("kicad_lock_present"));
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);
}

#[tokio::test]
async fn a_lock_found_at_write_time_goes_to_the_dispatcher_as_an_error() {
    // KiCad answers without this board, so the gate allows the file; the
    // writer still finds the lock and refuses. The dispatcher types it.
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("late.kicad_pcb");
    std::fs::write(&board, FIXTURE).unwrap();
    std::fs::write(dir.path().join("~late.kicad_pcb.lck"), "lock").unwrap();
    let other = dir.path().join("other.kicad_pcb");
    let server = board_mock::spawn_kicad_holding_board(&other, |_| None);
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    let error = handle_edit_footprint_fields(
        &json!({ "board": board.to_string_lossy(),
                 "edits": [{ "reference": "C10", "field": "Reference", "dx": 1 }] }),
        &ctx,
    )
    .await
    .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<konnect_sexp::SexpError>(),
            Some(konnect_sexp::SexpError::KiCadEditorLocked { .. })
        )),
        "{error:#}"
    );
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);
}

// ─── Saved forms found in review ──────────────────────────────────────────────

const C1_VALUE_HIDE: &str = "(layer \"B.SilkS\")\r\n\t\t\t(hide yes)\r\n\t\t\t(uuid \"6dd49f05";

fn variant(old: &str, new: &str) -> String {
    assert_eq!(FIXTURE.matches(old).count(), 1, "{old}");
    FIXTURE.replace(old, new)
}

fn refusal_codes(content: &str, edits: &[FieldEdit]) -> Vec<&'static str> {
    match plan_file(content, edits) {
        Err(FilePlanError::Refused(refusals)) => refusals.iter().map(|r| r.code).collect(),
        other => panic!("refusal expected, got {other:?}"),
    }
}

#[test]
fn an_angle_finer_than_the_file_stores_is_planned_as_written() {
    let mut turned = edit(0, "C1", "Value");
    turned.rotation = Some(33.333_333_333);
    let (updated, planned) = plan(FIXTURE, &[turned]);
    assert_eq!(
        changed_lines(FIXTURE, &updated),
        [(
            "\t\t\t(at 0 -1.68 90)".to_string(),
            "\t\t\t(at 0 -1.68 33.333333)".to_string()
        )]
    );
    assert_eq!(angle_of(&planned[0].after), 33.333_333);
}

#[test]
fn hiding_a_field_saved_as_hide_no_rewrites_that_clause() {
    let content = variant(
        C1_VALUE_HIDE,
        "(layer \"B.SilkS\")\r\n\t\t\t(hide no)\r\n\t\t\t(uuid \"6dd49f05",
    );
    assert!(read(&content, "C1", "Value").visible);
    let mut hidden = edit(0, "C1", "Value");
    hidden.visible = Some(false);
    let (updated, _) = plan(&content, &[hidden]);
    assert_eq!(
        changed_lines(&content, &updated),
        [(
            "\t\t\t(hide no)".to_string(),
            "\t\t\t(hide yes)".to_string()
        )]
    );
}

#[test]
fn a_bare_hide_atom_in_the_property_is_refused_not_rewritten() {
    let content = variant(
        "(property \"Value\" \"100n\"\r\n\t\t\t(at 0 -1.68 90)",
        "(property \"Value\" \"100n\" hide\r\n\t\t\t(at 0 -1.68 90)",
    );
    let mut shown = edit(0, "C1", "Value");
    shown.visible = Some(true);
    assert_eq!(refusal_codes(&content, &[shown]), ["unsupported_field"]);
}

#[test]
fn a_value_that_reads_hide_is_not_mistaken_for_the_legacy_flag() {
    let content = variant(
        "(property \"Value\" \"100n\"\r\n\t\t\t(at 0 -1.68 90)",
        "(property \"Value\" \"hide\"\r\n\t\t\t(at 0 -1.68 90)",
    );
    let mut shown = edit(0, "C1", "Value");
    shown.visible = Some(true);
    let (_, planned) = plan(&content, &[shown]);
    assert!(planned[0].after.visible);
}

#[test]
fn resizing_a_field_without_a_size_clause_is_refused() {
    let content = variant(
        "(uuid \"6dd49f05-c0b1-4f0a-97ec-e65878c2de42\")\r\n\t\t\t(effects\r\n\t\t\t\t(font\r\n\t\t\t\t\t(size 1 1)\r\n",
        "(uuid \"6dd49f05-c0b1-4f0a-97ec-e65878c2de42\")\r\n\t\t\t(effects\r\n\t\t\t\t(font\r\n",
    );
    let mut smaller = edit(0, "C1", "Value");
    smaller.height_mm = Some(0.8);
    assert_eq!(refusal_codes(&content, &[smaller]), ["unsupported_field"]);
}

// ─── Field text (issue-134-closed-board-tools.md, slice 2) ────────────────────

fn with_text(index: usize, reference: &str, field: &str, text: &str) -> FieldEdit {
    let mut edit = edit(index, reference, field);
    edit.text = Some(text.into());
    edit
}

#[test]
fn text_rewrites_only_that_property_token() {
    for (reference, field, old, new) in [
        ("R5", "Reference", "R5", "R50"),
        ("C10", "Value", "1u", "2u2"),
        ("R5", "MPN", "TEST-R5", "RC0805-NEW"),
    ] {
        let (updated, planned) = plan(FIXTURE, &[with_text(0, reference, field, new)]);
        assert!(planned[0].changed, "{reference} {field}");
        let token = format!("(property \"{field}\" \"{old}\"");
        assert_eq!(FIXTURE.matches(&token).count(), 1, "{token}");
        assert_eq!(
            updated,
            FIXTURE.replacen(&token, &format!("(property \"{field}\" \"{new}\""), 1),
            "{reference} {field}: only the text token may change"
        );
        let addressed = if field == "Reference" { new } else { reference };
        assert_eq!(field_text(&read(&updated, addressed, field)), new);
    }
}

#[test]
fn text_with_quotes_and_backslashes_round_trips() {
    let tricky = "a\"b\\c (at 1 2)";
    let (updated, _) = plan(FIXTURE, &[with_text(0, "R5", "MPN", tricky)]);
    assert_eq!(field_text(&read(&updated, "R5", "MPN")), tricky);
}

#[test]
fn text_and_geometry_of_one_field_are_both_written() {
    let mut both = with_text(0, "C10", "Reference", "C11");
    both.dx = Some(-1.0);
    let (updated, _) = plan(FIXTURE, &[both]);
    assert_eq!(
        changed_lines(FIXTURE, &updated),
        [
            (
                "\t\t(property \"Reference\" \"C10\"".to_string(),
                "\t\t(property \"Reference\" \"C11\"".to_string()
            ),
            (
                "\t\t\t(at 0 1.68 270)".to_string(),
                "\t\t\t(at 0 0.68 270)".to_string()
            ),
        ]
    );
    let written = read(&updated, "C11", "Reference");
    assert_eq!(position_of(&written), (143_880_000, 81_400_000));
}

#[test]
fn repeating_the_current_text_rewrites_nothing() {
    let (updated, planned) = plan(
        FIXTURE,
        &[
            with_text(0, "R5", "Reference", "R5"),
            with_text(1, "C10", "Value", "1u"),
            with_text(2, "R5", "MPN", "TEST-R5"),
        ],
    );
    assert!(planned.iter().all(|p| !p.changed));
    assert_eq!(updated, FIXTURE);
}

#[test]
fn file_text_refusals_write_nothing() {
    assert_eq!(
        refusal_codes(FIXTURE, &[with_text(0, "R5", "Reference", "C10")]),
        ["reference_conflict"]
    );
    assert_eq!(
        refusal_codes(
            FIXTURE,
            &[
                with_text(0, "R5", "Reference", "X1"),
                with_text(1, "C10", "Reference", "X1")
            ]
        ),
        ["reference_conflict", "reference_conflict"]
    );
    for (reference, field, text) in [
        ("R5", "Reference", ""),
        ("R5", "Reference", "R5\tX"),
        ("R5", "Reference", "R5\nX"),
        ("C10", "Value", "\u{1}"),
    ] {
        assert_eq!(
            refusal_codes(FIXTURE, &[with_text(0, reference, field, text)]),
            ["invalid_value"],
            "{reference} {field} {text:?}"
        );
    }
    assert_eq!(
        refusal_codes(FIXTURE, &[with_text(0, "D1", "Ghost", "x")]),
        ["missing_field"]
    );

    let (swapped, _) = plan(
        FIXTURE,
        &[
            with_text(0, "R5", "Reference", "C10"),
            with_text(1, "C10", "Reference", "R5"),
        ],
    );
    let references: Vec<String> = footprint_blocks(&swapped)
        .unwrap()
        .iter()
        .map(|b| footprint_reference(&b.node).unwrap())
        .collect();
    assert_eq!(references, ["C10", "D15", "D1", "R5", "C13", "C1"]);
}

#[test]
fn a_legacy_fp_text_reference_refuses_text_too() {
    let start = FIXTURE.find("\t\t(property \"Reference\" \"D1\"").unwrap();
    let end = start + FIXTURE[start..].find("\r\n\t\t)\r\n").unwrap() + "\r\n\t\t)\r\n".len();
    let legacy = format!(
        "{}\t\t(fp_text reference \"D1\" (at 0 -2.5) (layer \"F.SilkS\"))\r\n{}",
        &FIXTURE[..start],
        &FIXTURE[end..]
    );
    assert_eq!(
        refusal_codes(&legacy, &[with_text(0, "D1", "Reference", "D2")]),
        ["unsupported_field"]
    );
}

#[tokio::test]
async fn a_text_edit_on_a_closed_board_warns_that_it_is_board_only() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("closed.kicad_pcb");
    std::fs::write(&board, FIXTURE).unwrap();
    let other = dir.path().join("other.kicad_pcb");
    let server = board_mock::spawn_kicad_holding_board(&other, |_| None);
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    let call = |edits: Value| {
        let args = json!({ "board": board.to_string_lossy(), "edits": edits });
        let ctx = &ctx;
        async move { handle_edit_footprint_fields(&args, ctx).await.unwrap() }
    };

    let refused = call(json!([{ "reference": "R5", "field": "Reference", "text": "C10" }])).await;
    assert_eq!(
        extract_error_kind(&refused).as_deref(),
        Some("plan_blocked")
    );
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);

    let user = call(json!([{ "reference": "R5", "field": "MPN", "text": "RC0805" }])).await;
    assert!(!user.is_error, "{:?}", user.content);
    assert!(body(&user).get("board_only_warning").is_none());

    let result = call(json!([{ "reference": "C10", "field": "Value", "text": "2u2" }])).await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["source"], "file");
    assert_eq!(body["edits"][0]["after"]["text"], "2u2");
    assert!(body["board_only_warning"]
        .as_str()
        .is_some_and(|w| w.contains("Update PCB from Schematic") && w.contains("not verified")));
    let written = std::fs::read_to_string(&board).unwrap();
    assert_eq!(field_text(&read(&written, "C10", "Value")), "2u2");
}

// ─── Parity: one request, live and closed ────────────────────────────────────

/// The fixture's footprints as the KiCad double serves them, each field read
/// by the file path's own reader so both paths start from the same state.
fn live_footprints(content: &str) -> Vec<FootprintInstance> {
    use kiapi::common::types as ct;
    footprint_blocks(content)
        .unwrap()
        .iter()
        .map(|block| {
            let at = footprint_at(&block.node).unwrap();
            let mut footprint = FootprintInstance {
                id: Some(ct::Kiid {
                    value: block.node.find_str("uuid").unwrap().to_string(),
                }),
                position: Some(ct::Vector2 {
                    x_nm: mm_to_nm(at.0).unwrap(),
                    y_nm: mm_to_nm(at.1).unwrap(),
                }),
                orientation: Some(ct::Angle {
                    value_degrees: at.2,
                }),
                layer: konnect_ipc::builders::layer_from_name(block.node.find_str("layer").unwrap())
                    as i32,
                locked: ct::LockedState::LsUnlocked as i32,
                definition: Some(Default::default()),
                ..Default::default()
            };
            let source = &content[block.start..block.end];
            for (start, end) in find_direct_child_blocks(source, "footprint") {
                let node = konnect_sexp::parse_sexp(&source[start..end]).unwrap();
                if node.head() != Some("property") {
                    continue;
                }
                let Ok(field) = property_field(&node, at) else {
                    continue;
                };
                let kind = FieldKind::parse(&field.name);
                match kind.mandatory_slot(&mut footprint) {
                    Some(slot) => *slot = Some(field),
                    None => footprint
                        .definition
                        .as_mut()
                        .unwrap()
                        .items
                        .push(konnect_ipc::builders::pack_any(&field, FIELD_TYPE)),
                }
            }
            footprint
        })
        .collect()
}

#[tokio::test]
async fn one_request_gives_the_same_fields_live_and_closed() {
    use super::super::tests::{scene, Held};
    let live = scene(Held::new(live_footprints(FIXTURE)));
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("closed.kicad_pcb");
    std::fs::write(&board, FIXTURE).unwrap();
    let other = dir.path().join("other.kicad_pcb");
    let server = board_mock::spawn_kicad_holding_board(&other, |_| None);
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    let closed = |edits: Value| {
        let args = json!({ "board": board.to_string_lossy(), "edits": edits });
        let ctx = &ctx;
        async move { handle_edit_footprint_fields(&args, ctx).await.unwrap() }
    };

    let request = json!([
        { "reference": "R5", "field": "Reference", "text": "R50", "dx": 1 },
        { "reference": "C10", "field": "Value", "text": "2u2" },
        { "reference": "R5", "field": "MPN", "text": "NEW-MPN", "visible": false },
        { "reference": "R5", "field": "Description", "text": "Probe description 134" }
    ]);
    let ipc = live.call(request.clone(), false).await;
    let file = closed(request).await;
    assert!(!ipc.is_error, "{:?}", ipc.content);
    assert!(!file.is_error, "{:?}", file.content);
    let (ipc, file) = (body(&ipc), body(&file));
    assert_eq!(ipc["source"], "ipc");
    assert_eq!(file["source"], "file");
    assert_eq!(ipc["changed"], 4);
    for key in ["changed", "edits", "board_only_warning"] {
        assert_eq!(ipc[key], file[key], "{key}");
    }

    let refused = json!([
        { "reference": "D1", "field": "Reference", "text": "" },
        { "reference": "C13", "field": "Reference", "text": "C1" }
    ]);
    let ipc = live.call(refused.clone(), false).await;
    let file = closed(refused).await;
    assert_eq!(extract_error_kind(&ipc).as_deref(), Some("plan_blocked"));
    assert_eq!(format!("{:?}", ipc.content), format!("{:?}", file.content));
}

#[test]
fn an_unaddressable_or_padded_reference_is_refused_in_the_file() {
    for text in ["REF**", " R50", "R50 "] {
        assert_eq!(
            refusal_codes(FIXTURE, &[with_text(0, "R5", "Reference", text)]),
            ["invalid_value"],
            "{text:?}"
        );
    }
    let (updated, _) = plan(FIXTURE, &[with_text(0, "C10", "Value", " 2u2 ")]);
    assert_eq!(field_text(&read(&updated, "C10", "Value")), " 2u2 ");
}

#[tokio::test]
async fn unaddressable_references_write_nothing_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("closed.kicad_pcb");
    std::fs::write(&board, FIXTURE).unwrap();
    let other = dir.path().join("other.kicad_pcb");
    let server = board_mock::spawn_kicad_holding_board(&other, |_| None);
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    let args = json!({ "board": board.to_string_lossy(), "edits": [
        { "reference": "R5", "field": "Reference", "text": "REF**" },
        { "reference": "C10", "field": "Reference", "text": " C11" }
    ]});
    let result = handle_edit_footprint_fields(&args, &ctx).await.unwrap();
    assert_eq!(extract_error_kind(&result).as_deref(), Some("plan_blocked"));
    let text = format!("{:?}", result.content);
    for reason in [
        "edits[0] (R5): invalid_value",
        "edits[1] (C10): invalid_value",
    ] {
        assert!(text.contains(reason), "{reason} missing from {text}");
    }
    assert_eq!(std::fs::read_to_string(&board).unwrap(), FIXTURE);
}

#[test]
fn a_chain_in_the_file_names_each_footprint_by_its_reference_before_the_batch() {
    let (updated, _) = plan(
        FIXTURE,
        &[
            with_text(0, "R5", "Reference", "C10"),
            with_text(1, "C10", "Reference", "C11"),
        ],
    );
    let references: Vec<String> = footprint_blocks(&updated)
        .unwrap()
        .iter()
        .map(|b| footprint_reference(&b.node).unwrap())
        .collect();
    assert_eq!(references, ["C10", "D15", "D1", "C11", "C13", "C1"]);
}

#[test]
fn references_differing_only_in_case_do_not_conflict_in_the_file() {
    let (updated, _) = plan(FIXTURE, &[with_text(0, "R5", "Reference", "c10")]);
    assert_eq!(field_text(&read(&updated, "c10", "Reference")), "c10");
}
