//! Tests for `edit_footprint_fields` (docs/plans/footprint-field-text.md §7).

use super::*;
use crate::mcp::error::extract_error_kind;
use crate::tools::pcb_board::board_mock;
use kiapi::board::types as bt;
use kiapi::common::{commands as cc, types as ct};
use std::sync::{Arc, Mutex};

const MM: i64 = 1_000_000;

// ─── Fixtures ─────────────────────────────────────────────────────────────────

fn text_field(id: i32, name: &str, text: &str, layer: BoardLayer, x: i64, y: i64) -> Field {
    Field {
        id: Some(bt::FieldId { id }),
        name: name.into(),
        visible: true,
        text: Some(bt::BoardText {
            id: Some(ct::Kiid {
                value: format!("{text}-{name}-text"),
            }),
            text: Some(ct::Text {
                position: Some(ct::Vector2 { x_nm: x, y_nm: y }),
                attributes: Some(ct::TextAttributes {
                    angle: Some(ct::Angle { value_degrees: 0.0 }),
                    size: Some(ct::Vector2 { x_nm: MM, y_nm: MM }),
                    stroke_width: Some(ct::Distance { value_nm: 150_000 }),
                    ..Default::default()
                }),
                text: text.into(),
                hyperlink: String::new(),
            }),
            layer: layer as i32,
            ..Default::default()
        }),
    }
}

fn footprint(reference: &str, back: bool, x_mm: i64) -> FootprintInstance {
    let (copper, silk) = if back {
        (BoardLayer::BlBCu, BoardLayer::BlBSilkS)
    } else {
        (BoardLayer::BlFCu, BoardLayer::BlFSilkS)
    };
    let x = x_mm * MM;
    let y = 50 * MM;
    let pad = bt::Pad {
        number: "1".into(),
        locked: ct::LockedState::LsUnlocked as i32,
        ..Default::default()
    };
    FootprintInstance {
        id: Some(ct::Kiid {
            value: format!("{reference}-id"),
        }),
        position: Some(ct::Vector2 { x_nm: x, y_nm: y }),
        orientation: Some(ct::Angle { value_degrees: 0.0 }),
        layer: copper as i32,
        locked: ct::LockedState::LsUnlocked as i32,
        definition: Some(bt::Footprint {
            items: vec![konnect_ipc::builders::pack_any(
                &pad,
                "kiapi.board.types.Pad",
            )],
            ..Default::default()
        }),
        reference_field: Some(text_field(
            1,
            "Reference",
            reference,
            silk,
            x,
            y + 1_650_000,
        )),
        value_field: Some({
            let mut value = text_field(2, "Value", "10k", silk, x, y - 1_650_000);
            value.visible = false;
            value
        }),
        ..Default::default()
    }
}

fn edit(reference: &str, kind: FieldKind) -> FieldEdit {
    FieldEdit {
        index: 0,
        reference: reference.into(),
        kind,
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

fn position(field: &Field) -> (i64, i64) {
    let p = field
        .text
        .as_ref()
        .unwrap()
        .text
        .as_ref()
        .unwrap()
        .position
        .unwrap();
    (p.x_nm, p.y_nm)
}

fn attributes(field: &Field) -> &ct::TextAttributes {
    field
        .text
        .as_ref()
        .unwrap()
        .text
        .as_ref()
        .unwrap()
        .attributes
        .as_ref()
        .unwrap()
}

fn codes(refusals: &[Refusal]) -> Vec<&'static str> {
    refusals.iter().map(|r| r.code).collect()
}

// ─── Parsing ──────────────────────────────────────────────────────────────────

fn parse_one(edit: Value) -> Result<FieldEdit, String> {
    parse_edits(&json!({ "edits": [edit] }))
        .map(|mut edits| edits.remove(0))
        .map_err(|result| format!("{:?}", result.content))
}

#[test]
fn parse_accepts_mixed_axes_and_every_property() {
    let edit = parse_one(json!({
        "reference": "R5", "field": "Reference",
        "x": 10.5, "dy": -2, "rotation": 90, "visible": false,
        "height_mm": 0.8, "width_mm": 0.7, "thickness_mm": 0.12, "layer": "B.Fab"
    }))
    .unwrap();
    assert_eq!(edit.x, Some(10.5));
    assert_eq!(edit.dy, Some(-2.0));
    assert_eq!(edit.visible, Some(false));
    assert_eq!(edit.layer.as_deref(), Some("B.Fab"));
}

#[test]
fn parse_refuses_invalid_requests() {
    for (bad, expect) in [
        (
            json!({"reference": "R5", "field": "Reference", "x": 1, "dx": 1}),
            "dx",
        ),
        (
            json!({"reference": "R5", "field": "Reference", "y": 1, "dy": 1}),
            "dy",
        ),
        (
            json!({"reference": "R5", "field": "Reference"}),
            "names no property",
        ),
        (
            json!({"reference": "REF**", "field": "Reference", "dx": 1}),
            "REF**",
        ),
        (
            json!({"reference": "", "field": "Reference", "dx": 1}),
            "reference",
        ),
        (json!({"reference": "R5", "field": "", "dx": 1}), "field"),
        (
            json!({"reference": "R5", "field": " MPN", "dx": 1}),
            "field",
        ),
        (
            json!({"reference": "R5", "field": "Value", "layer": "F.Cu"}),
            "layer",
        ),
        (
            json!({"reference": "R5", "field": "Value", "height_mm": 300}),
            "height_mm",
        ),
        (
            json!({"reference": "R5", "field": "Value", "width_mm": 0}),
            "width_mm",
        ),
        (
            json!({"reference": "R5", "field": "Value", "thickness_mm": 0}),
            "thickness_mm",
        ),
        (
            json!({"reference": "R5", "field": "Value", "thickness_mm": 1e-7}),
            "thickness_mm",
        ),
        (
            json!({"reference": "R5", "field": "Value", "x": 1e12}),
            "edits[0].x",
        ),
        (
            json!({"reference": "R5", "field": "Value", "visible": "no"}),
            "visible",
        ),
        (
            json!({"reference": "R5", "field": "Value", "dx": 1, "font": "X"}),
            "edits[0].font",
        ),
    ] {
        let error = parse_one(bad.clone()).expect_err(&format!("{bad} must be refused"));
        assert!(error.contains(expect), "{bad}: {error}");
    }
    let duplicate = parse_edits(&json!({ "edits": [
        {"reference": "R5", "field": "Reference", "dx": 1},
        {"reference": "R5", "field": "Reference", "dy": 1}
    ]}));
    assert!(duplicate.is_err());
    let both_fields = parse_edits(&json!({ "edits": [
        {"reference": "R5", "field": "Reference", "dx": 1},
        {"reference": "R5", "field": "Value", "dy": 1}
    ]}));
    assert_eq!(both_fields.unwrap().len(), 2);
    assert!(parse_edits(&json!({ "edits": [] })).is_err());
}

// ─── Planning ─────────────────────────────────────────────────────────────────

#[test]
fn plan_computes_positions_angles_sizes_and_layers() {
    let board = vec![footprint("R5", true, 140), footprint("D9", false, 114)];
    let mut relative = edit("R5", FieldKind::Reference);
    relative.dx = Some(-2.0);
    relative.rotation = Some(-90.0);
    relative.height_mm = Some(0.8);
    relative.layer = Some("B.Fab".into());
    let mut absolute = edit("D9", FieldKind::Value);
    absolute.index = 1;
    absolute.x = Some(100.25);
    absolute.dy = Some(0.5);
    absolute.visible = Some(true);

    let planned = plan_edits(&board, &BTreeMap::new(), &[relative, absolute]).unwrap();
    assert_eq!(position(&planned[0].after), (138 * MM, 51_650_000));
    assert_eq!(
        attributes(&planned[0].after)
            .angle
            .as_ref()
            .unwrap()
            .value_degrees,
        270.0
    );
    assert_eq!(attributes(&planned[0].after).size.unwrap().y_nm, 800_000);
    assert_eq!(
        attributes(&planned[0].after).size.unwrap().x_nm,
        MM,
        "width kept"
    );
    assert_eq!(
        planned[0].after.text.as_ref().unwrap().layer,
        BoardLayer::BlBFab as i32
    );
    assert_eq!(position(&planned[1].after), (100_250_000, 48_850_000));
    assert!(planned[1].after.visible);
    assert!(planned.iter().all(|p| p.changed));
    // The text itself and its identity are never touched.
    assert_eq!(
        planned[0].after.text.as_ref().unwrap().id,
        planned[0].before.text.as_ref().unwrap().id
    );
}

#[test]
fn plan_marks_an_edit_that_changes_nothing() {
    let board = vec![footprint("R5", true, 140)];
    let mut same = edit("R5", FieldKind::Reference);
    same.dx = Some(0.0);
    same.visible = Some(true);
    let planned = plan_edits(&board, &BTreeMap::new(), &[same]).unwrap();
    assert!(!planned[0].changed);
}

#[test]
fn plan_treats_a_full_turn_as_no_change() {
    let mut board = vec![footprint("R5", true, 140)];
    let angle = board[0]
        .reference_field
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .attributes
        .as_mut()
        .unwrap()
        .angle
        .as_mut()
        .unwrap();
    angle.value_degrees = -90.0;
    let mut turn = edit("R5", FieldKind::Reference);
    turn.rotation = Some(270.0);
    let planned = plan_edits(&board, &BTreeMap::new(), &[turn]).unwrap();
    assert!(!planned[0].changed, "-90 and 270 are the same angle");
}

#[test]
fn plan_collects_every_refusal_of_the_batch() {
    let mut locked = footprint("R1", true, 10);
    locked.locked = ct::LockedState::LsLocked as i32;
    let mut bold = footprint("R2", true, 20);
    bold.reference_field
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .attributes
        .as_mut()
        .unwrap()
        .bold = true;
    let board = vec![
        locked,
        bold,
        footprint("R3", true, 30),
        footprint("R4", false, 40),
        footprint("R6", true, 60),
        footprint("R6", true, 61),
        footprint("R7", true, 70),
    ];
    let blocked = BTreeMap::from([("R3-id".to_string(), "carries 'units'".to_string())]);
    let mut edits = Vec::new();
    let mut push = |reference: &str, f: &dyn Fn(&mut FieldEdit)| {
        let mut e = edit(reference, FieldKind::Reference);
        e.index = edits.len();
        e.dx = Some(1.0);
        f(&mut e);
        edits.push(e);
    };
    push("R1", &|_| {});
    push("R2", &|e| e.thickness_mm = Some(0.1));
    push("R3", &|_| {});
    push("R4", &|e| e.layer = Some("B.SilkS".into()));
    push("R5", &|_| {});
    push("R6", &|_| {});
    // 0.15 mm stroke on 0.4 mm text exceeds the 0.1 mm KiCad draws.
    push("R7", &|e| e.height_mm = Some(0.4));

    let refusals = plan_edits(&board, &blocked, &edits).unwrap_err();
    assert_eq!(
        codes(&refusals),
        [
            "locked",
            "bold_thickness",
            "unsupported_live_state",
            "wrong_side",
            "missing_footprint",
            "ambiguous_footprint",
            "stroke_too_thick"
        ]
    );
    assert_eq!(refusals[4].index, 4);
    assert!(refusals[0].render().starts_with("edits[0] (R1): locked:"));
}

#[test]
fn plan_refuses_a_position_outside_the_board_range() {
    let board = vec![footprint("R5", true, 140)];
    let mut far = edit("R5", FieldKind::Reference);
    far.x = Some(KICAD_BOARD_MAX_MM);
    far.dx = None;
    let mut further = far.clone();
    further.x = None;
    further.dx = Some(KICAD_BOARD_MAX_MM);
    assert!(plan_edits(&board, &BTreeMap::new(), &[far]).is_ok());
    let refusals = plan_edits(&board, &BTreeMap::new(), &[further]).unwrap_err();
    assert_eq!(codes(&refusals), ["invalid_position"]);
}

// ─── Loss diagnostics ─────────────────────────────────────────────────────────

fn board_text(footprints: &[(&str, &str)]) -> String {
    let mut text = String::from("(kicad_pcb (version 20260206)\n");
    for (kiid, extra) in footprints {
        text.push_str(&format!(
            "  (footprint \"lib:R\" (layer \"B.Cu\") (uuid \"{kiid}\") {extra})\n"
        ));
    }
    text.push_str("  (group \"g\" (uuid \"grp\") (members \"grouped-id\"))\n)\n");
    text
}

#[test]
fn loss_diagnostics_block_only_what_kicad_drops() {
    let source = board_text(&[
        ("plain-id", ""),
        ("grouped-id", ""),
        ("class-id", "(component_classes (class \"HS\"))"),
        ("units-id", "(units (unit (name \"A\") (pins \"1\" \"2\")))"),
        (
            "dimension-id",
            "(dimension (type orthogonal) (format (units 3) (units_format 1)))",
        ),
        ("point-id", "(fp_text user \"x\" (point (at 0 0)))"),
    ]);
    let blocked = field_edit_loss_diagnostics(&source).unwrap();
    let ids: Vec<_> = blocked.keys().map(String::as_str).collect();
    assert_eq!(ids, ["class-id", "point-id", "units-id"]);
    assert!(blocked["class-id"].contains("component_classes"));
    assert!(field_edit_loss_diagnostics("(not_a_board)").is_err());
}

// ─── Readback comparison ──────────────────────────────────────────────────────

#[test]
fn difference_is_exact_except_for_full_turns() {
    let expected = footprint("R5", true, 140);
    assert_eq!(footprint_difference(&expected, &expected), None);

    let mut turned = expected.clone();
    turned
        .reference_field
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .attributes
        .as_mut()
        .unwrap()
        .angle = Some(ct::Angle {
        value_degrees: 360.0,
    });
    assert_eq!(footprint_difference(&expected, &turned), None);

    let mut pad_changed = expected.clone();
    pad_changed.definition.as_mut().unwrap().items[0] = konnect_ipc::builders::pack_any(
        &bt::Pad {
            number: "2".into(),
            ..Default::default()
        },
        "kiapi.board.types.Pad",
    );
    let difference = footprint_difference(&expected, &pad_changed).unwrap();
    assert!(
        difference.contains("child 0") && difference.contains("Pad"),
        "{difference}"
    );

    let mut value_moved = expected.clone();
    value_moved.value_field.as_mut().unwrap().visible = true;
    assert_eq!(
        footprint_difference(&expected, &value_moved).as_deref(),
        Some("Value field differs")
    );

    let mut child_lost = expected.clone();
    child_lost.definition.as_mut().unwrap().items.clear();
    assert!(footprint_difference(&expected, &child_lost)
        .unwrap()
        .contains("1 expected, 0 read back"));
}

#[test]
fn file_difference_ignores_only_the_edited_fields() {
    let fp = |reference_at: &str, value_at: &str, extra: &str| {
        format!(
            "(kicad_pcb (version 20260206)\n  (footprint \"lib:R\" (layer \"B.Cu\") (uuid \"R1-id\")\n    \
             (property \"Reference\" \"R1\" (at {reference_at}))\n    \
             (property \"Value\" \"10k\" (at {value_at})) {extra}))\n"
        )
    };
    let before = fp("0 1.65 180", "0 -1.65 180", "(attr smd)");
    let edited = BTreeMap::from([("R1-id".to_string(), vec!["Reference".to_string()])]);

    let moved = fp("-2 1.65 180", "0 -1.65 180", "(attr smd)");
    assert_eq!(file_difference(&before, &moved, &edited), None);

    let value_moved = fp("-2 1.65 180", "1 -1.65 180", "(attr smd)");
    assert!(file_difference(&before, &value_moved, &edited)
        .unwrap()
        .contains("'property'"));

    let clause_lost = fp("-2 1.65 180", "0 -1.65 180", "");
    assert!(file_difference(&before, &clause_lost, &edited)
        .unwrap()
        .contains("clauses"));

    let gone = "(kicad_pcb (version 20260206))";
    assert!(file_difference(&before, gone, &edited)
        .unwrap()
        .contains("missing"));
}

// ─── Handler against a KiCad double with state ────────────────────────────────

type Hook = Box<dyn FnMut(usize, &mut Vec<FootprintInstance>) + Send>;
type Corrupt = Box<dyn FnMut(&mut FootprintInstance) + Send>;

pub(super) struct Held {
    footprints: Vec<FootprintInstance>,
    snapshot: Option<Vec<FootprintInstance>>,
    commands: Vec<String>,
    end_actions: Vec<i32>,
    updated: Vec<usize>,
    get_items: usize,
    version: (u32, u32, u32),
    saved: String,
    /// Keep the locks out of the board text, as a KiCad that lost them would.
    text_without_locks: bool,
    /// Send `symbol_units` with each footprint, as KiCad 10.0.8 does.
    sends_units: bool,
    /// The nets KiCad lists.
    nets: Vec<String>,
    /// The nets KiCad lists after the first time.
    nets_later: Option<Vec<String>>,
    /// Put the pads of every footprint in the board text.
    text_with_pads: bool,
    /// Becomes `saved` when a commit is pushed.
    saved_after_commit: Option<String>,
    /// Runs before answering the n-th GetItems (1-based).
    on_get_items: Option<Hook>,
    /// Corrupts what KiCad stores from an update.
    on_update: Option<Corrupt>,
}

impl Held {
    pub(super) fn new(footprints: Vec<FootprintInstance>) -> Self {
        let ids: Vec<(String, &str)> = footprints
            .iter()
            .map(|fp| (kiid_of(fp).unwrap().to_string(), ""))
            .collect();
        let pairs: Vec<(&str, &str)> = ids
            .iter()
            .map(|(id, extra)| (id.as_str(), *extra))
            .collect();
        Self {
            saved: board_text(&pairs),
            saved_after_commit: None,
            text_without_locks: false,
            sends_units: false,
            nets: Vec::new(),
            nets_later: None,
            text_with_pads: false,
            footprints,
            snapshot: None,
            commands: Vec::new(),
            end_actions: Vec::new(),
            updated: Vec::new(),
            get_items: 0,
            version: (10, 0, 8),
            on_get_items: None,
            on_update: None,
        }
    }

    /// The footprints as KiCad reports them: `PAD::IsLocked` is also true for
    /// every pad of a locked footprint, whatever the pad's own lock.
    fn reported(&self) -> Vec<FootprintInstance> {
        let locked = ct::LockedState::LsLocked as i32;
        let mut footprints = self.footprints.clone();
        for footprint in footprints.iter_mut().filter(|fp| fp.locked == locked) {
            let items = footprint.definition.iter_mut().flat_map(|d| &mut d.items);
            for item in items {
                let lock = bt::Pad {
                    locked,
                    ..Default::default()
                };
                item.value =
                    super::lock::replace_field(&item.value, 2, &lock.encode_to_vec()).unwrap();
            }
        }
        footprints
    }

    /// The board text with the lock of every footprint KiCad holds.
    fn board_text(&self) -> String {
        let locked = self
            .footprints
            .iter()
            .filter(|fp| !self.text_without_locks && fp.locked == ct::LockedState::LsLocked as i32);
        let text = locked
            .filter_map(kiid_of)
            .fold(self.saved.clone(), |text, id| {
                let uuid = format!("(uuid \"{id}\")");
                text.replacen(&uuid, &format!("(locked yes) {uuid}"), 1)
            });
        if !self.text_with_pads {
            return text;
        }
        self.footprints.iter().fold(text, |text, footprint| {
            let uuid = format!("(uuid \"{}\")", kiid_of(footprint).unwrap());
            text.replacen(
                &uuid,
                &format!("{uuid}{}", pad_net::pads_text(footprint)),
                1,
            )
        })
    }

    fn count(&self, command: &str) -> usize {
        self.commands
            .iter()
            .filter(|c| c.ends_with(command))
            .count()
    }
}

pub(super) struct Scene {
    _dir: tempfile::TempDir,
    board: std::path::PathBuf,
    held: Arc<Mutex<Held>>,
    _server: crate::test_support::MockIpcServer,
    ctx: ToolContext,
}

pub(super) fn scene(held: Held) -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.kicad_pcb");
    std::fs::write(&board, "(kicad_pcb)").unwrap();
    let held = Arc::new(Mutex::new(held));
    let state = held.clone();
    let document = board_mock::board_document(&board.to_string_lossy());
    let server = board_mock::spawn_kicad_holding_board(&board, move |command| {
        let mut state = state.lock().unwrap();
        let name = konnect_ipc::builders::any_type_name(command).to_string();
        state.commands.push(name.clone());
        Some(match name.as_str() {
            "kiapi.common.commands.GetVersion" => {
                let (major, minor, patch) = state.version;
                konnect_ipc::builders::pack_any(
                    &cc::GetVersionResponse {
                        version: Some(ct::KiCadVersion {
                            major,
                            minor,
                            patch,
                            full_version: format!("{major}.{minor}.{patch}"),
                        }),
                    },
                    "kiapi.common.commands.GetVersionResponse",
                )
            }
            "kiapi.board.commands.GetNets" => {
                let nets = state.nets.iter();
                let nets = nets.map(|name| bt::Net {
                    code: None,
                    name: name.clone(),
                });
                let response = kiapi::board::commands::NetsResponse {
                    nets: nets.collect(),
                };
                if let Some(nets) = state.nets_later.take() {
                    state.nets = nets;
                }
                konnect_ipc::builders::pack_any(&response, "kiapi.board.commands.NetsResponse")
            }
            "kiapi.common.commands.GetItems" => {
                state.get_items += 1;
                let n = state.get_items;
                if let Some(mut hook) = state.on_get_items.take() {
                    hook(n, &mut state.footprints);
                    state.on_get_items = Some(hook);
                }
                konnect_ipc::builders::pack_any(
                    &cc::GetItemsResponse {
                        status: ct::ItemRequestStatus::IrsOk as i32,
                        items: state
                            .reported()
                            .iter()
                            .map(|fp| {
                                let mut item = konnect_ipc::builders::pack_any(fp, FOOTPRINT_TYPE);
                                if state.sends_units {
                                    item.value.extend([0xaa, 0x01, 0x00]);
                                }
                                item
                            })
                            .collect(),
                        ..Default::default()
                    },
                    "kiapi.common.commands.GetItemsResponse",
                )
            }
            "kiapi.common.commands.SaveDocumentToString" => konnect_ipc::builders::pack_any(
                &cc::SavedDocumentResponse {
                    document: Some(document.clone()),
                    contents: state.board_text(),
                },
                "kiapi.common.commands.SavedDocumentResponse",
            ),
            "kiapi.common.commands.BeginCommit" => {
                state.snapshot = Some(state.footprints.clone());
                konnect_ipc::builders::pack_any(
                    &cc::BeginCommitResponse {
                        id: Some(ct::Kiid {
                            value: "commit-1".into(),
                        }),
                    },
                    "kiapi.common.commands.BeginCommitResponse",
                )
            }
            "kiapi.common.commands.EndCommit" => {
                let end = cc::EndCommit::decode(command.value.as_slice()).unwrap();
                state.end_actions.push(end.action);
                if end.action == cc::CommitAction::CmaDrop as i32 {
                    if let Some(snapshot) = state.snapshot.take() {
                        state.footprints = snapshot;
                    }
                } else if let Some(saved) = state.saved_after_commit.take() {
                    state.saved = saved;
                }
                konnect_ipc::builders::pack_any(
                    &cc::EndCommitResponse {},
                    "kiapi.common.commands.EndCommitResponse",
                )
            }
            "kiapi.common.commands.UpdateItems" => {
                let update = cc::UpdateItems::decode(command.value.as_slice()).unwrap();
                state.updated.push(update.items.len());
                for item in &update.items {
                    let mut stored = FootprintInstance::decode(item.value.as_slice()).unwrap();
                    if let Some(mut corrupt) = state.on_update.take() {
                        corrupt(&mut stored);
                        state.on_update = Some(corrupt);
                    }
                    let slot = state
                        .footprints
                        .iter_mut()
                        .find(|fp| fp.id == stored.id)
                        .expect("update of a footprint on the board");
                    *slot = stored;
                }
                konnect_ipc::builders::pack_any(
                    &cc::UpdateItemsResponse {
                        status: ct::ItemRequestStatus::IrsOk as i32,
                        updated_items: update
                            .items
                            .into_iter()
                            .map(|item| cc::ItemUpdateResult {
                                status: Some(cc::ItemStatus {
                                    code: cc::ItemStatusCode::IscOk as i32,
                                    error_message: String::new(),
                                }),
                                item: Some(item),
                            })
                            .collect(),
                        ..Default::default()
                    },
                    "kiapi.common.commands.UpdateItemsResponse",
                )
            }
            _ => return None,
        })
    });
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    Scene {
        _dir: dir,
        board,
        held,
        _server: server,
        ctx,
    }
}

impl Scene {
    pub(super) async fn call(&self, edits: Value, dry_run: bool) -> CallToolResult {
        handle_edit_footprint_fields(
            &json!({ "board": self.board.to_string_lossy(), "edits": edits, "dry_run": dry_run }),
            &self.ctx,
        )
        .await
        .unwrap()
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap()
    }

    fn footprint(&self, reference: &str) -> FootprintInstance {
        self.held()
            .footprints
            .iter()
            .find(|fp| reference_of(fp) == reference)
            .unwrap()
            .clone()
    }
}

fn body(result: &CallToolResult) -> Value {
    let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
        panic!("text response required");
    };
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

fn ten_resistors() -> Vec<FootprintInstance> {
    (1..=10)
        .map(|n| footprint(&format!("R{n}"), true, 10 * n))
        .collect()
}

#[tokio::test]
async fn a_batch_of_ten_is_one_commit_and_reports_the_readback() {
    let scene = scene(Held::new(ten_resistors()));
    let edits: Vec<Value> = (1..=10)
        .map(|n| json!({ "reference": format!("R{n}"), "field": "Reference", "dx": -2 }))
        .collect();
    let result = scene.call(json!(edits), false).await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["changed"], 10);
    assert_eq!(body["edits"][4]["before"]["x"], 50.0);
    assert_eq!(body["edits"][4]["after"]["x"], 48.0);

    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 1);
    assert_eq!(held.end_actions, [cc::CommitAction::CmaCommit as i32]);
    assert_eq!(held.updated, [10], "one UpdateItems carrying all ten");
    drop(held);
    let r5 = scene.footprint("R5");
    assert_eq!(position(r5.reference_field.as_ref().unwrap()).0, 48 * MM);
    assert_eq!(
        r5.definition,
        footprint("R5", true, 50).definition,
        "pads untouched"
    );
}

#[tokio::test]
async fn dry_run_and_unchanged_batches_never_commit() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([{ "reference": "R1", "field": "Value", "visible": true }]),
            true,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(body(&result)["dry_run"], true);
    assert_eq!(body(&result)["edits"][0]["after"]["visible"], true);

    let result = scene
        .call(
            json!([{ "reference": "R1", "field": "Value", "visible": false }]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(body(&result)["changed"], 0);
    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 0);
    assert!(held.updated.is_empty());
}

#[tokio::test]
async fn refusals_are_collected_and_write_nothing() {
    let mut board = ten_resistors();
    board[0].locked = ct::LockedState::LsLocked as i32;
    let mut held = Held::new(board);
    held.saved = board_text(&[("R2-id", "(component_classes (class \"HS\"))")]);
    let scene = scene(held);
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "Reference", "dx": 1 },
                { "reference": "R2", "field": "Reference", "dx": 1 },
                { "reference": "R3", "field": "Reference", "layer": "F.SilkS" },
                { "reference": "U9", "field": "Reference", "dx": 1 },
                { "reference": "R4", "field": "Reference", "dx": 1 }
            ]),
            false,
        )
        .await;
    assert_eq!(extract_error_kind(&result).as_deref(), Some("plan_blocked"));
    let text = format!("{:?}", result.content);
    for code in [
        "locked",
        "unsupported_live_state",
        "wrong_side",
        "missing_footprint",
    ] {
        assert!(text.contains(code), "{code} missing from {text}");
    }
    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 0);
    assert!(held.updated.is_empty());
}

#[tokio::test]
async fn a_footprint_changed_before_the_commit_drops_it() {
    let mut held = Held::new(ten_resistors());
    // GetItems #1 is the preflight, #2 the read inside the commit.
    held.on_get_items = Some(Box::new(|n, footprints| {
        if n == 2 {
            footprints[2].position.as_mut().unwrap().x_nm += MM;
        }
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Reference", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("stale_target"),
        "{:?}",
        result.content
    );
    let held = scene.held();
    assert!(held.updated.is_empty(), "nothing was sent");
    assert_eq!(held.end_actions, [cc::CommitAction::CmaDrop as i32]);
}

#[tokio::test]
async fn a_readback_that_differs_is_an_uncertain_committed_outcome() {
    let mut held = Held::new(ten_resistors());
    held.on_update = Some(Box::new(|stored| {
        stored.definition.as_mut().unwrap().items.clear();
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Reference", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("ipc_outcome_unknown"),
        "{:?}",
        result.content
    );
    let text = format!("{:?}", result.content);
    assert!(text.contains("committed") && text.contains("R3"), "{text}");
    assert_eq!(
        scene.held().end_actions,
        [cc::CommitAction::CmaCommit as i32]
    );
}

#[tokio::test]
async fn both_fields_of_one_footprint_go_out_in_one_item() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R3", "field": "Reference", "dx": 1 },
                { "reference": "R3", "field": "Value", "visible": true, "dy": -1 }
            ]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(body(&result)["changed"], 2);
    assert_eq!(scene.held().updated, [1], "one footprint, one item");
    let r3 = scene.footprint("R3");
    assert_eq!(
        position(r3.reference_field.as_ref().unwrap()),
        (31 * MM, 51_650_000)
    );
    let value = r3.value_field.as_ref().unwrap();
    assert!(value.visible);
    assert_eq!(position(value), (30 * MM, 47_350_000));
}

#[tokio::test]
async fn a_field_changed_before_the_commit_drops_it() {
    let mut held = Held::new(ten_resistors());
    held.on_get_items = Some(Box::new(|n, footprints| {
        if n == 2 {
            footprints[2].value_field.as_mut().unwrap().visible = true;
        }
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Value", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(extract_error_kind(&result).as_deref(), Some("stale_target"));
    assert!(format!("{:?}", result.content).contains("Value field was changed"));
    let held = scene.held();
    assert!(held.updated.is_empty(), "nothing was sent");
    assert_eq!(held.end_actions, [cc::CommitAction::CmaDrop as i32]);
}

#[tokio::test]
async fn a_mixed_batch_writes_only_the_changed_entries() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "Reference", "dx": 1 },
                { "reference": "R2", "field": "Value", "visible": false }
            ]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["changed"], 1);
    assert_eq!(body["edits"][0]["changed"], true);
    assert_eq!(body["edits"][1]["changed"], false);
    assert_eq!(body["edits"][1]["after"]["visible"], false);
    assert_eq!(scene.held().updated, [1], "R2 is not sent");
}

#[tokio::test]
async fn a_clause_lost_in_the_saved_board_is_an_uncertain_committed_outcome() {
    let mut held = Held::new(ten_resistors());
    let ids: Vec<String> = (1..=10).map(|n| format!("R{n}-id")).collect();
    let pairs: Vec<(&str, &str)> = ids.iter().map(|id| (id.as_str(), "(attr smd)")).collect();
    held.saved = board_text(&pairs);
    let mut lost = pairs.clone();
    lost[2].1 = "";
    held.saved_after_commit = Some(board_text(&lost));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Reference", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("ipc_outcome_unknown"),
        "{:?}",
        result.content
    );
    let text = format!("{:?}", result.content);
    assert!(
        text.contains("committed") && text.contains("R3-id"),
        "{text}"
    );
}

#[tokio::test]
async fn visibility_needs_kicad_9_0_1() {
    let mut held = Held::new(ten_resistors());
    held.version = (9, 0, 0);
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R1", "field": "Value", "visible": true }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("unsupported_capability")
    );
    let held = scene.held();
    assert_eq!(held.count("GetItems"), 0);
    assert!(held.updated.is_empty());
}

#[tokio::test]
async fn a_board_kicad_does_not_hold_is_planned_against_its_saved_file() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("closed.kicad_pcb");
    std::fs::write(&board, "(kicad_pcb)").unwrap();
    let other = dir.path().join("other.kicad_pcb");
    let server = board_mock::spawn_kicad_holding_board(&other, |_| None);
    let ctx = board_mock::ctx_talking_to(server.address().to_string());
    let result = handle_edit_footprint_fields(
        &json!({ "board": board.to_string_lossy(),
                 "edits": [{ "reference": "R1", "field": "Reference", "dx": 1 }] }),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("plan_blocked"),
        "{:?}",
        result.content
    );
    assert!(
        format!("{:?}", result.content).contains("missing_footprint"),
        "{:?}",
        result.content
    );
    assert_eq!(std::fs::read_to_string(&board).unwrap(), "(kicad_pcb)");
}

// ─── User fields, Datasheet and Description (footprint-field-text-ext.md) ─────

fn with_user_field(mut fp: FootprintInstance, name: &str, text: &str) -> FootprintInstance {
    let (x, y) = position(fp.reference_field.as_ref().unwrap());
    let layer = BoardLayer::try_from(
        fp.reference_field
            .as_ref()
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .layer,
    )
    .unwrap();
    let mut field = text_field(0, name, text, layer, x, y + 2 * MM);
    field.visible = false;
    fp.definition
        .as_mut()
        .unwrap()
        .items
        .push(konnect_ipc::builders::pack_any(&field, FIELD_TYPE));
    fp
}

fn user_field(fp: &FootprintInstance, name: &str) -> Field {
    let found = FieldKind::user_items(fp, name);
    assert_eq!(found.len(), 1, "exactly one {name} field");
    found[0].1.clone()
}

fn board_with_mpn() -> Vec<FootprintInstance> {
    let mut board = ten_resistors();
    board[4] = with_user_field(board[4].clone(), "MPN", "RC0603");
    board
}

#[tokio::test]
async fn a_user_field_is_moved_and_shown_in_place() {
    let scene = scene(Held::new(board_with_mpn()));
    let before = scene.footprint("R5");
    let result = scene
        .call(
            json!([{ "reference": "R5", "field": "MPN", "dx": 1, "visible": true }]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(body(&result)["changed"], 1);
    assert_eq!(scene.held().updated, [1]);
    let after = scene.footprint("R5");
    let mpn = user_field(&after, "MPN");
    assert!(mpn.visible);
    assert_eq!(position(&mpn), (51 * MM, 53_650_000));
    let items = |fp: &FootprintInstance| fp.definition.as_ref().unwrap().items.len();
    assert_eq!(items(&after), items(&before), "no item added or dropped");
    assert_eq!(after.reference_field, before.reference_field);
    assert_eq!(after.value_field, before.value_field);
}

#[tokio::test]
async fn a_reference_edit_keeps_the_user_fields_of_its_footprint() {
    let scene = scene(Held::new(board_with_mpn()));
    let before = user_field(&scene.footprint("R5"), "MPN");
    let result = scene
        .call(
            json!([{ "reference": "R5", "field": "Reference", "dy": 1 }]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(user_field(&scene.footprint("R5"), "MPN"), before);
}

#[tokio::test]
async fn a_missing_or_doubled_user_field_is_refused() {
    let mut board = board_with_mpn();
    board[5] = with_user_field(board[5].clone(), "MPN", "a");
    board[5] = with_user_field(board[5].clone(), "MPN", "b");
    let scene = scene(Held::new(board));
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "MPN", "dx": 1 },
                { "reference": "R6", "field": "MPN", "dx": 1 }
            ]),
            false,
        )
        .await;
    assert_eq!(extract_error_kind(&result).as_deref(), Some("plan_blocked"));
    let text = format!("{:?}", result.content);
    assert!(text.contains("missing_field"), "{text}");
    assert!(text.contains("ambiguous_field"), "{text}");
    assert!(scene.held().updated.is_empty());
}

#[tokio::test]
async fn a_user_field_renamed_before_the_commit_drops_it() {
    let mut held = Held::new(board_with_mpn());
    held.on_get_items = Some(Box::new(|n, footprints| {
        if n == 2 {
            let items = &mut footprints[4].definition.as_mut().unwrap().items;
            let last = items.last_mut().unwrap();
            let mut field = Field::decode(last.value.as_slice()).unwrap();
            field.name = "MPN2".into();
            *last = konnect_ipc::builders::pack_any(&field, FIELD_TYPE);
        }
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R5", "field": "MPN", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("stale_target"),
        "{:?}",
        result.content
    );
    let held = scene.held();
    assert!(held.updated.is_empty(), "nothing was sent");
    assert_eq!(held.end_actions, [cc::CommitAction::CmaDrop as i32]);
}

#[tokio::test]
async fn datasheet_and_description_are_edited_in_their_slots() {
    let mut board = ten_resistors();
    let (x, y) = (20 * MM, 50 * MM);
    let mut datasheet = text_field(3, "Datasheet", "", BoardLayer::BlBFab, x, y);
    datasheet.visible = false;
    let mut description = text_field(4, "Description", "", BoardLayer::BlBFab, x, y);
    description.visible = false;
    board[1].datasheet_field = Some(datasheet);
    board[1].description_field = Some(description);
    let scene = scene(Held::new(board));
    let result = scene
        .call(
            json!([
                { "reference": "R2", "field": "Datasheet", "dx": 2 },
                { "reference": "R2", "field": "Description", "visible": true, "dy": 1 }
            ]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(body(&result)["changed"], 2);
    let r2 = scene.footprint("R2");
    assert_eq!(position(r2.datasheet_field.as_ref().unwrap()), (22 * MM, y));
    let description = r2.description_field.as_ref().unwrap();
    assert!(description.visible);
    assert_eq!(position(description), (x, 51 * MM));
}

#[tokio::test]
async fn user_fields_need_kicad_10_0_8() {
    let mut held = Held::new(board_with_mpn());
    held.version = (10, 0, 7);
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R5", "field": "MPN", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("unsupported_capability"),
        "{:?}",
        result.content
    );
    let text = format!("{:?}", result.content);
    assert!(text.contains("user_fields"), "{text}");
    let held = scene.held();
    assert_eq!(held.count("GetItems"), 0);
    assert!(held.updated.is_empty());
}

#[tokio::test]
async fn a_readback_that_lost_a_user_field_is_an_uncertain_committed_outcome() {
    let mut held = Held::new(board_with_mpn());
    held.on_update = Some(Box::new(|stored| {
        stored
            .definition
            .as_mut()
            .unwrap()
            .items
            .retain(|item| !konnect_ipc::builders::any_is(item, FIELD_TYPE));
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R5", "field": "Reference", "dx": 1 }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("ipc_outcome_unknown"),
        "{:?}",
        result.content
    );
    assert!(format!("{:?}", result.content).contains("committed"));
}

#[tokio::test]
async fn a_kicad_serving_no_board_editor_is_refused_without_touching_the_file() {
    use konnect_ipc::gen::kiapi::common as kc;
    for status in [
        kc::ApiStatusCode::AsUnhandled,
        kc::ApiStatusCode::AsUnimplemented,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("fields.kicad_pcb");
        let saved = include_str!("../../tests/fixtures/footprint_fields_kicad10_0_8.kicad_pcb");
        std::fs::write(&board, saved).unwrap();
        let server = crate::test_support::MockIpcServer::spawn("serving-no-board", move |_| {
            kc::ApiResponse {
                status: Some(kc::ApiResponseStatus {
                    status: status as i32,
                    error_message: "project manager only".into(),
                }),
                header: None,
                message: None,
            }
        });
        let ctx = board_mock::ctx_talking_to(server.address().to_string());
        let result = handle_edit_footprint_fields(
            &json!({ "board": board.to_string_lossy(),
                     "edits": [{ "reference": "R5", "field": "Reference", "dx": 1 }] }),
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("editor_unavailable"),
            "{status:?}: {:?}",
            result.content
        );
        assert_eq!(std::fs::read_to_string(&board).unwrap(), saved);
    }
}

// ─── Field text (issue-134-closed-board-tools.md, slice 2) ────────────────────

fn with_text(index: usize, reference: &str, kind: FieldKind, text: &str) -> FieldEdit {
    let mut edit = edit(reference, kind);
    edit.index = index;
    edit.text = Some(text.into());
    edit
}

fn mpn() -> FieldKind {
    FieldKind::User("MPN".into())
}

#[test]
fn parse_accepts_text_alone_and_refuses_a_non_string() {
    let edit = parse_one(json!({"reference": "R5", "field": "MPN", "text": "RC0603"})).unwrap();
    assert_eq!(edit.text.as_deref(), Some("RC0603"));
    let cleared = parse_one(json!({"reference": "R5", "field": "Datasheet", "text": ""})).unwrap();
    assert_eq!(cleared.text.as_deref(), Some(""));
    for bad in [json!(5), Value::Null, json!(["R6"])] {
        let error = parse_one(json!({"reference": "R5", "field": "Reference", "text": bad}))
            .expect_err("a non-string text must be refused");
        assert!(error.contains("edits[0].text"), "{error}");
    }
}

#[test]
fn the_schema_advertises_exactly_the_accepted_edit_keys() {
    let schema = tool().input_schema;
    let item = &schema["properties"]["edits"]["items"];
    assert_eq!(item["additionalProperties"], false);
    let mut advertised: Vec<&str> = item["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut accepted = EDIT_KEYS.to_vec();
    advertised.sort_unstable();
    accepted.sort_unstable();
    assert_eq!(advertised, accepted);
    assert_eq!(item["properties"]["text"]["type"], "string");
    assert!(CHANGE_KEYS.contains(&"text"));
    assert!(tool().description.contains("'text'"));
    let description = tool().description;
    assert!(description.contains("not verified"), "{description}");
    assert!(description.contains("before the batch"), "{description}");
}

#[test]
fn a_reference_already_on_the_board_is_a_conflict() {
    let refusals = plan_edits(
        &ten_resistors(),
        &BTreeMap::new(),
        &[with_text(0, "R1", FieldKind::Reference, "R2")],
    )
    .unwrap_err();
    assert_eq!(codes(&refusals), ["reference_conflict"]);
    assert!(refusals[0].detail.contains("R2"), "{}", refusals[0].detail);
}

#[test]
fn references_are_judged_on_the_board_after_the_whole_batch() {
    let board = ten_resistors();
    let none = BTreeMap::new();
    let swap = plan_edits(
        &board,
        &none,
        &[
            with_text(0, "R1", FieldKind::Reference, "R2"),
            with_text(1, "R2", FieldKind::Reference, "R1"),
        ],
    )
    .expect("a swap leaves every reference unique");
    assert!(swap.iter().all(|p| p.changed));

    let freed = plan_edits(
        &board,
        &none,
        &[
            with_text(0, "R1", FieldKind::Reference, "R11"),
            with_text(1, "R2", FieldKind::Reference, "R1"),
        ],
    );
    assert!(freed.is_ok(), "R1 is freed by the same batch: {freed:?}");

    let doubled = plan_edits(
        &board,
        &none,
        &[
            with_text(0, "R1", FieldKind::Reference, "R20"),
            with_text(1, "R2", FieldKind::Reference, "R20"),
        ],
    )
    .unwrap_err();
    assert_eq!(
        codes(&doubled),
        ["reference_conflict", "reference_conflict"]
    );

    let own = plan_edits(
        &board,
        &none,
        &[with_text(0, "R3", FieldKind::Reference, "R3")],
    )
    .expect("a footprint's own reference is not a conflict");
    assert!(!own[0].changed);

    plan_edits(
        &board,
        &none,
        &[with_text(0, "R1", FieldKind::Reference, "r2")],
    )
    .expect("references compare case-sensitively, as KiCad does");
}

#[test]
fn an_empty_reference_and_control_characters_are_refused() {
    let board = board_with_mpn();
    let none = BTreeMap::new();
    for (kind, text) in [
        (FieldKind::Reference, ""),
        (FieldKind::Reference, "  "),
        (FieldKind::Reference, "R5\tX"),
        (FieldKind::Reference, "R5\nX"),
        (FieldKind::Reference, "R\u{1}X"),
        (FieldKind::Value, "V\u{7}X"),
        (mpn(), "a\tb"),
    ] {
        let refusals = plan_edits(&board, &none, &[with_text(0, "R5", kind.clone(), text)])
            .expect_err(&format!("{kind:?} {text:?} must be refused"));
        assert_eq!(codes(&refusals), ["invalid_value"], "{kind:?} {text:?}");
    }
    for kind in [FieldKind::Value, mpn()] {
        let planned = plan_edits(&board, &none, &[with_text(0, "R5", kind.clone(), "")])
            .unwrap_or_else(|r| panic!("clearing {kind:?} is a legitimate edit: {r:?}"));
        assert_eq!(field_text(&planned[0].after), "");
    }
}

impl Scene {
    fn by_id(&self, kiid: &str) -> FootprintInstance {
        self.held()
            .footprints
            .iter()
            .find(|fp| kiid_of(fp) == Some(kiid))
            .unwrap()
            .clone()
    }
}

#[tokio::test]
async fn a_reference_text_edit_is_one_commit_read_back_by_kiid() {
    let scene = scene(Held::new(ten_resistors()));
    let request = json!([{ "reference": "R3", "field": "Reference", "text": "R30" }]);
    let preview = scene.call(request.clone(), true).await;
    assert!(!preview.is_error, "{:?}", preview.content);
    assert_eq!(body(&preview)["edits"][0]["after"]["text"], "R30");
    assert!(body(&preview)["board_only_warning"].is_string());
    assert_eq!(scene.held().count("BeginCommit"), 0);

    let result = scene.call(request, false).await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["changed"], 1);
    assert_eq!(body["edits"][0]["before"]["text"], "R3");
    assert_eq!(body["edits"][0]["after"]["text"], "R30");
    assert!(
        body["board_only_warning"]
            .as_str()
            .is_some_and(|w| w.contains("Update PCB from Schematic") && w.contains("not verified")),
        "{body}"
    );
    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 1);
    assert_eq!(held.end_actions, [cc::CommitAction::CmaCommit as i32]);
    assert_eq!(held.updated, [1]);
    drop(held);
    let r3 = scene.by_id("R3-id");
    assert_eq!(reference_of(&r3), "R30");
    assert_eq!(
        position(r3.reference_field.as_ref().unwrap()),
        (30 * MM, 51_650_000)
    );
}

#[tokio::test]
async fn text_and_geometry_of_one_field_go_out_together() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Value", "text": "4k7", "dx": 1 }]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["edits"][0]["after"]["text"], "4k7");
    assert_eq!(body["edits"][0]["after"]["x"], 31.0);
    assert!(body["board_only_warning"].is_string());
    assert_eq!(scene.held().updated, [1]);
    let value = scene.by_id("R3-id").value_field.unwrap();
    assert_eq!(field_text(&value), "4k7");
    assert_eq!(position(&value), (31 * MM, 48_350_000));
}

#[tokio::test]
async fn a_user_field_text_edit_carries_no_board_only_warning() {
    let scene = scene(Held::new(board_with_mpn()));
    let result = scene
        .call(
            json!([{ "reference": "R5", "field": "MPN", "text": "RC0805" }]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["edits"][0]["after"]["text"], "RC0805");
    assert!(body.get("board_only_warning").is_none(), "{body}");
    assert_eq!(
        field_text(&user_field(&scene.by_id("R5-id"), "MPN")),
        "RC0805"
    );
}

#[tokio::test]
async fn a_swap_of_two_references_is_one_commit() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "Reference", "text": "R2" },
                { "reference": "R2", "field": "Reference", "text": "R1" }
            ]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(scene.held().updated, [2]);
    assert_eq!(reference_of(&scene.by_id("R1-id")), "R2");
    assert_eq!(reference_of(&scene.by_id("R2-id")), "R1");
}

#[tokio::test]
async fn text_refusals_write_nothing_live() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "Reference", "text": "R2" },
                { "reference": "R4", "field": "Reference", "text": "" },
                { "reference": "R5", "field": "Value", "text": "a\tb" },
                { "reference": "R6", "field": "Ghost", "text": "x" }
            ]),
            false,
        )
        .await;
    assert_eq!(extract_error_kind(&result).as_deref(), Some("plan_blocked"));
    let text = format!("{:?}", result.content);
    for code in ["reference_conflict", "invalid_value", "missing_field"] {
        assert!(text.contains(code), "{code} missing from {text}");
    }
    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 0);
    assert!(held.updated.is_empty());
}

#[tokio::test]
async fn a_text_readback_that_differs_is_an_uncertain_committed_outcome() {
    let mut held = Held::new(ten_resistors());
    held.on_update = Some(Box::new(|stored| {
        let text = stored
            .reference_field
            .as_mut()
            .and_then(|f| f.text.as_mut())
            .and_then(|t| t.text.as_mut())
            .unwrap();
        text.text = text.text.to_uppercase();
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Reference", "text": "r30" }]),
            false,
        )
        .await;
    assert_eq!(
        extract_error_kind(&result).as_deref(),
        Some("ipc_outcome_unknown"),
        "{:?}",
        result.content
    );
    assert!(format!("{:?}", result.content).contains("Reference field differs"));
    assert_eq!(
        scene.held().end_actions,
        [cc::CommitAction::CmaCommit as i32]
    );
}

#[tokio::test]
async fn a_reference_renamed_before_the_commit_drops_it() {
    let mut held = Held::new(ten_resistors());
    held.on_get_items = Some(Box::new(|n, footprints| {
        if n == 2 {
            let reference = footprints[2].reference_field.as_mut().unwrap();
            reference.text.as_mut().unwrap().text.as_mut().unwrap().text = "R33".into();
        }
    }));
    let scene = scene(held);
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Reference", "text": "R30" }]),
            false,
        )
        .await;
    assert_eq!(extract_error_kind(&result).as_deref(), Some("stale_target"));
    assert!(format!("{:?}", result.content).contains("Reference field was changed"));
    let held = scene.held();
    assert!(held.updated.is_empty(), "nothing was sent");
    assert_eq!(held.end_actions, [cc::CommitAction::CmaDrop as i32]);
}

#[tokio::test]
async fn repeating_the_current_text_commits_nothing() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R3", "field": "Reference", "text": "R3" },
                { "reference": "R3", "field": "Value", "text": "10k" }
            ]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    let body = body(&result);
    assert_eq!(body["changed"], 0);
    assert!(body.get("board_only_warning").is_none(), "{body}");
    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 0);
    assert!(held.updated.is_empty());
}

#[test]
fn an_unaddressable_or_padded_reference_is_refused() {
    let board = board_with_mpn();
    let none = BTreeMap::new();
    for text in ["REF**", " R6", "R6 ", " R6 "] {
        let refusals = plan_edits(
            &board,
            &none,
            &[with_text(0, "R5", FieldKind::Reference, text)],
        )
        .expect_err(&format!("Reference {text:?} must be refused"));
        assert_eq!(codes(&refusals), ["invalid_value"], "{text:?}");
    }
    for kind in [FieldKind::Value, mpn()] {
        let planned = plan_edits(&board, &none, &[with_text(0, "R5", kind.clone(), " 4k7 ")])
            .unwrap_or_else(|r| panic!("a padded {kind:?} is kept as given: {r:?}"));
        assert_eq!(field_text(&planned[0].after), " 4k7 ");
    }
}

#[tokio::test]
async fn unaddressable_references_write_nothing_live() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "Reference", "text": "REF**" },
                { "reference": "R2", "field": "Reference", "text": "R20 " }
            ]),
            false,
        )
        .await;
    assert_eq!(extract_error_kind(&result).as_deref(), Some("plan_blocked"));
    let text = format!("{:?}", result.content);
    for reason in [
        "edits[0] (R1): invalid_value",
        "edits[1] (R2): invalid_value",
    ] {
        assert!(text.contains(reason), "{reason} missing from {text}");
    }
    let held = scene.held();
    assert_eq!(held.count("BeginCommit"), 0);
    assert!(held.updated.is_empty());
}

#[tokio::test]
async fn a_padded_value_is_committed_as_given() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([{ "reference": "R3", "field": "Value", "text": " 4k7 " }]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(
        field_text(&scene.by_id("R3-id").value_field.unwrap()),
        " 4k7 "
    );
}

#[tokio::test]
async fn a_chain_names_each_footprint_by_its_reference_before_the_batch() {
    let scene = scene(Held::new(ten_resistors()));
    let result = scene
        .call(
            json!([
                { "reference": "R1", "field": "Reference", "text": "R2" },
                { "reference": "R2", "field": "Reference", "text": "R11" }
            ]),
            false,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(scene.held().updated, [2]);
    assert_eq!(reference_of(&scene.by_id("R1-id")), "R2");
    assert_eq!(reference_of(&scene.by_id("R2-id")), "R11");
}

#[test]
fn renaming_onto_a_reference_the_board_already_doubles_is_a_conflict() {
    let mut board = ten_resistors();
    let mut second = footprint("R2", true, 200);
    second.id = Some(ct::Kiid {
        value: "R2-second-id".into(),
    });
    board.push(second);
    let refusals = plan_edits(
        &board,
        &BTreeMap::new(),
        &[with_text(0, "R1", FieldKind::Reference, "R2")],
    )
    .unwrap_err();
    assert_eq!(codes(&refusals), ["reference_conflict"]);
    assert!(
        refusals[0].detail.starts_with('3'),
        "{}",
        refusals[0].detail
    );
}

#[path = "footprint_lock_tests.rs"]
mod lock;

#[path = "footprint_pad_net_tests.rs"]
mod pad_net;
