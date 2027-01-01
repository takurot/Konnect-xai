//! Edits to the fields of placed footprints (#37): live over IPC, or on the
//! saved board when KiCad does not hold it (`footprint_fields_file.rs`).
//!
//! Design and the KiCad 10.0.8 measurements behind it:
//! `docs/plans/footprint-field-text.md` and
//! `docs/plans/footprint-field-text-ext.md`. In short, live:
//!
//! - Only the instance field of a `FootprintInstance` is written. KiCad 10.0.8
//!   never reports a definition field, and a change there has no effect.
//! - Field positions and angles travel in absolute board coordinates.
//! - Writing a footprint back drops `component_classes` and `units`, which
//!   the API cannot carry, so footprints holding them are refused. Group
//!   membership survives and is not refused.
//! - KiCad accepts a field edit on a locked footprint and a stroke wider than
//!   it will draw; both are refused here instead.
//! - `UpdateItems` echoes the request, so the proof is a fresh read after the
//!   commit, compared against the footprint read inside the commit.

use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tool;
use crate::tools::live_board::{self, LiveBoard};
use crate::tools::pcb_board::{board_write_route, BoardWrite, NoLiveBoard};
use crate::tools::{get_path, invalid_arg, BoardAccess, ToolContext, ToolDef, KICAD_BOARD_MAX_MM};
use kiapi::board::types::{BoardLayer, Field, FootprintInstance};
use konnect_ipc::gen::kiapi;
use prost::Message;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};

const FOOTPRINT_TYPE: &str = "kiapi.board.types.FootprintInstance";
const OPERATION: &str = "edit_footprint_fields";

/// KiCad's text size limits (`TEXT_MIN_SIZE_MM` / `TEXT_MAX_SIZE_MM`,
/// `include/eda_text.h`).
pub(super) const TEXT_MIN_MM: f64 = 0.001;
pub(super) const TEXT_MAX_MM: f64 = 250.0;

/// KiCad draws a stroke at most this fraction of the smaller text dimension
/// (`Clamp_Text_PenSize`, `common/eda_text.cpp`). It stores a wider value
/// without complaint (measured on 10.0.8), so the plot would silently differ
/// from what was asked for. Refused instead.
pub(super) const MAX_STROKE_RATIO: f64 = 0.25;

/// `Field.visible` exists since KiCad 9.0.1; older builds ignore it.
const FIELD_VISIBLE_MIN_KICAD: (u32, u32, u32) = (9, 0, 1);

/// User fields over IPC were measured on KiCad 10.0.8 only
/// (`docs/plans/footprint-field-text-ext.md` §1a); older builds are refused
/// on the live path rather than trusted unmeasured.
const USER_FIELD_MIN_KICAD: (u32, u32, u32) = (10, 0, 8);

const EDIT_KEYS: &[&str] = &[
    "reference",
    "field",
    "x",
    "y",
    "dx",
    "dy",
    "rotation",
    "visible",
    "height_mm",
    "width_mm",
    "thickness_mm",
    "layer",
    "text",
];

const CHANGE_KEYS: &[&str] = &[
    "x",
    "y",
    "dx",
    "dy",
    "rotation",
    "visible",
    "height_mm",
    "width_mm",
    "thickness_mm",
    "layer",
    "text",
];

const BOARD_ONLY_WARNING: &str = "Reference and Value text edits change the board only. KiCad's \
     Update PCB from Schematic is expected to restore the schematic's text; not verified.";

pub(crate) fn tool() -> ToolDef {
    tool!(
        "edit_footprint_fields",
        "Set the 'text' of placed footprints' fields (Reference, Value, Datasheet, Description \
         or an existing user field by name), or move, rotate, resize, hide or re-layer that text \
         without moving the footprints, e.g. to clear silk_overlap / silk_over_copper / \
         silk_edge_clearance DRC warnings. A 'text' with control characters, an empty Reference, \
         a 'REF**' or whitespace-padded Reference, or a Reference another footprint would also \
         carry once the whole batch is applied (reference_conflict; a swap is fine) is refused. \
         Each edit names its footprint by its Reference before the batch, so in a chain A to B, \
         B to C the second entry names B. Reference and Value text edits are board-only: Update \
         PCB from Schematic is expected to restore the schematic's text; not verified \
         ('board_only_warning'). With the board open in KiCad the whole batch is one KiCad undo \
         step and the result comes from a fresh read after the commit ('source': 'ipc'). When \
         KiCad does not hold the board and the saved file is safe to edit, the saved file is \
         edited directly in one atomic write ('source': 'file', with 'fallback_reason'); reload \
         it in KiCad afterwards. Coordinates are absolute board millimetres (within 1 nm on the file path); \
         'rotation' is the absolute text angle as KiCad stores it. 'layer' may only be the \
         silkscreen or fabrication layer of the footprint's own side. Locked footprints and, \
         live, footprints with a component class or a units block (which KiCad's API would \
         drop) are refused, and any refusal leaves the board untouched. Use dry_run to see the \
         computed result first.",
        json!({
            "type": "object",
            "properties": {
                "board": { "type": "string" },
                "dry_run": {
                    "type": "boolean",
                    "default": false,
                    "description": "Check and compute the edits without writing"
                },
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "reference": { "type": "string", "description": "Footprint reference, e.g. 'R5'" },
                            "field": { "type": "string", "minLength": 1, "description": "Reference, Value, Datasheet, Description, or the exact name of a user field" },
                            "x": { "type": "number", "description": "Absolute board X in mm (not with dx)" },
                            "y": { "type": "number", "description": "Absolute board Y in mm (not with dy)" },
                            "dx": { "type": "number", "description": "Move along X by this many mm (not with x)" },
                            "dy": { "type": "number", "description": "Move along Y by this many mm (not with y)" },
                            "rotation": { "type": "number", "description": "Absolute text angle in degrees" },
                            "visible": { "type": "boolean" },
                            "height_mm": { "type": "number", "exclusiveMinimum": 0 },
                            "width_mm": { "type": "number", "exclusiveMinimum": 0 },
                            "thickness_mm": { "type": "number", "exclusiveMinimum": 0, "description": "Stroke width; at most a quarter of the smaller text dimension; not for bold text" },
                            "layer": { "type": "string", "enum": ["F.SilkS", "F.Fab", "B.SilkS", "B.Fab"] },
                            "text": { "type": "string", "description": "New text of the field; no control characters, and a Reference must stay non-empty and unique" }
                        },
                        "required": ["reference", "field"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["board", "edits"]
        }),
        |args, ctx| async move { handle_edit_footprint_fields(args, ctx).await }
    )
    .with_board_access(BoardAccess::LivePreferredWithFallback)
}

// ─── Request ──────────────────────────────────────────────────────────────────

const FIELD_TYPE: &str = "kiapi.board.types.Field";

/// A footprint field by name: one of KiCad's four mandatory fields, carried
/// as instance fields over IPC, or a user field, carried as a `Field` item in
/// `definition.items` and identified by its name (KiCad 10.0.8 reports
/// `FieldId` 0 for every user field).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum FieldKind {
    Reference,
    Value,
    Datasheet,
    Description,
    User(String),
}

/// What [`FieldKind::lookup`] found on a footprint.
#[derive(Clone, Debug, PartialEq)]
enum FieldLookup {
    Found(Box<Field>),
    Missing,
    Ambiguous(usize),
}

impl FieldKind {
    fn parse(name: &str) -> Self {
        match name {
            "Reference" => Self::Reference,
            "Value" => Self::Value,
            "Datasheet" => Self::Datasheet,
            "Description" => Self::Description,
            other => Self::User(other.to_string()),
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Reference => "Reference",
            Self::Value => "Value",
            Self::Datasheet => "Datasheet",
            Self::Description => "Description",
            Self::User(name) => name,
        }
    }

    fn mandatory_slot<'a>(
        &self,
        footprint: &'a mut FootprintInstance,
    ) -> Option<&'a mut Option<Field>> {
        match self {
            Self::Reference => Some(&mut footprint.reference_field),
            Self::Value => Some(&mut footprint.value_field),
            Self::Datasheet => Some(&mut footprint.datasheet_field),
            Self::Description => Some(&mut footprint.description_field),
            Self::User(_) => None,
        }
    }

    /// Decoded user-field items of `footprint` named `name`, with their index.
    fn user_items(footprint: &FootprintInstance, name: &str) -> Vec<(usize, Field)> {
        footprint
            .definition
            .as_ref()
            .map(|d| {
                d.items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| konnect_ipc::builders::any_is(item, FIELD_TYPE))
                    .filter_map(|(index, item)| {
                        Field::decode(item.value.as_slice())
                            .ok()
                            .filter(|f| f.name == name)
                            .map(|f| (index, f))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn lookup(&self, footprint: &FootprintInstance) -> FieldLookup {
        let has_text = |f: &Field| f.text.as_ref().and_then(|t| t.text.as_ref()).is_some();
        let mandatory = match self {
            Self::Reference => footprint.reference_field.as_ref(),
            Self::Value => footprint.value_field.as_ref(),
            Self::Datasheet => footprint.datasheet_field.as_ref(),
            Self::Description => footprint.description_field.as_ref(),
            Self::User(name) => {
                let mut found = Self::user_items(footprint, name);
                return match found.len() {
                    0 => FieldLookup::Missing,
                    1 => {
                        let (_, field) = found.remove(0);
                        if has_text(&field) {
                            FieldLookup::Found(Box::new(field))
                        } else {
                            FieldLookup::Missing
                        }
                    }
                    n => FieldLookup::Ambiguous(n),
                };
            }
        };
        match mandatory {
            Some(field) if has_text(field) => FieldLookup::Found(Box::new(field.clone())),
            _ => FieldLookup::Missing,
        }
    }

    /// Put `field` in place of the field it was planned from: the instance
    /// field, or the one user-field item with the same name and text KIID.
    fn put(&self, footprint: &mut FootprintInstance, field: Field) -> Result<(), String> {
        if let Some(slot) = self.mandatory_slot(footprint) {
            *slot = Some(field);
            return Ok(());
        }
        let text_id = field.text.as_ref().and_then(|t| t.id.clone());
        let matches: Vec<usize> = Self::user_items(footprint, self.name())
            .into_iter()
            .filter(|(_, f)| f.text.as_ref().and_then(|t| t.id.clone()) == text_id)
            .map(|(index, _)| index)
            .collect();
        let [index] = matches.as_slice() else {
            return Err(format!(
                "{} field items match the planned {} field",
                matches.len(),
                self.name()
            ));
        };
        let items = &mut footprint
            .definition
            .as_mut()
            .ok_or("the footprint has no definition")?
            .items;
        items[*index] = konnect_ipc::builders::pack_any(&field, FIELD_TYPE);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
struct FieldEdit {
    index: usize,
    reference: String,
    kind: FieldKind,
    x: Option<f64>,
    y: Option<f64>,
    dx: Option<f64>,
    dy: Option<f64>,
    rotation: Option<f64>,
    visible: Option<bool>,
    height_mm: Option<f64>,
    width_mm: Option<f64>,
    thickness_mm: Option<f64>,
    layer: Option<String>,
    text: Option<String>,
}

fn parse_edits(args: &Value) -> Result<Vec<FieldEdit>, CallToolResult> {
    let Some(values) = args.get("edits").and_then(Value::as_array) else {
        return Err(invalid_arg("edits", "must be an array of edits"));
    };
    if values.is_empty() {
        return Err(invalid_arg("edits", "must contain at least one edit"));
    }
    let mut seen = HashSet::new();
    let mut edits = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let edit = parse_edit(index, value)?;
        if !seen.insert((edit.reference.clone(), edit.kind.clone())) {
            return Err(invalid_arg(
                &format!("edits[{index}]"),
                &format!(
                    "{} {} is edited twice; merge the two entries",
                    edit.reference,
                    edit.kind.name()
                ),
            ));
        }
        edits.push(edit);
    }
    Ok(edits)
}

fn addressable_reference(reference: &str) -> bool {
    !reference.trim().is_empty() && reference != "REF**"
}

fn parse_edit(index: usize, value: &Value) -> Result<FieldEdit, CallToolResult> {
    let key = |name: &str| format!("edits[{index}].{name}");
    let Some(object) = value.as_object() else {
        return Err(invalid_arg(&format!("edits[{index}]"), "must be an object"));
    };
    if let Some(unknown) = object.keys().find(|k| !EDIT_KEYS.contains(&k.as_str())) {
        return Err(invalid_arg(&key(unknown), "is not a supported property"));
    }
    let reference =
        match object.get("reference").and_then(Value::as_str) {
            Some(r) if addressable_reference(r) => r.to_string(),
            Some(_) => return Err(invalid_arg(
                &key("reference"),
                "must name a placed footprint; an empty or 'REF**' reference cannot be addressed",
            )),
            None => return Err(invalid_arg(&key("reference"), "missing or not a string")),
        };
    let kind = match object.get("field").and_then(Value::as_str) {
        Some(name) if !name.trim().is_empty() && name.trim() == name => FieldKind::parse(name),
        _ => {
            return Err(invalid_arg(
                &key("field"),
                "must name a field: Reference, Value, Datasheet, Description or a user field",
            ))
        }
    };
    let number = |name: &str| -> Result<Option<f64>, CallToolResult> {
        match object.get(name) {
            None => Ok(None),
            Some(v) => match v.as_f64() {
                Some(n) if n.is_finite() => Ok(Some(n)),
                _ => Err(invalid_arg(&key(name), "must be a finite number")),
            },
        }
    };
    let coordinate = |name: &str| -> Result<Option<f64>, CallToolResult> {
        number(name)?
            .map(|v| super::checked_board_mm(v, &key(name)))
            .transpose()
    };
    let size = |name: &str| -> Result<Option<f64>, CallToolResult> {
        match number(name)? {
            Some(v) if !(TEXT_MIN_MM..=TEXT_MAX_MM).contains(&v) => Err(invalid_arg(
                &key(name),
                &format!(
                    "must be between {TEXT_MIN_MM} and {TEXT_MAX_MM} mm (KiCad's text limits)"
                ),
            )),
            other => Ok(other),
        }
    };

    let edit = FieldEdit {
        index,
        reference,
        kind,
        x: coordinate("x")?,
        y: coordinate("y")?,
        dx: coordinate("dx")?,
        dy: coordinate("dy")?,
        rotation: number("rotation")?,
        visible: match object.get("visible") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(invalid_arg(&key("visible"), "must be a boolean")),
        },
        height_mm: size("height_mm")?,
        width_mm: size("width_mm")?,
        thickness_mm: match number("thickness_mm")? {
            Some(v) if !(TEXT_MIN_MM..=TEXT_MAX_MM).contains(&v) => {
                return Err(invalid_arg(
                    &key("thickness_mm"),
                    &format!("must be between {TEXT_MIN_MM} and {TEXT_MAX_MM} mm"),
                ))
            }
            other => other,
        },
        layer: match object.get("layer") {
            None => None,
            Some(Value::String(l))
                if matches!(l.as_str(), "F.SilkS" | "F.Fab" | "B.SilkS" | "B.Fab") =>
            {
                Some(l.clone())
            }
            Some(_) => {
                return Err(invalid_arg(
                    &key("layer"),
                    "must be F.SilkS, F.Fab, B.SilkS or B.Fab",
                ))
            }
        },
        text: match object.get("text") {
            None => None,
            Some(Value::String(t)) => Some(t.clone()),
            Some(_) => return Err(invalid_arg(&key("text"), "must be a string")),
        },
    };
    if edit.x.is_some() && edit.dx.is_some() {
        return Err(invalid_arg(
            &key("dx"),
            "cannot be combined with x on the same axis",
        ));
    }
    if edit.y.is_some() && edit.dy.is_some() {
        return Err(invalid_arg(
            &key("dy"),
            "cannot be combined with y on the same axis",
        ));
    }
    if !CHANGE_KEYS.iter().any(|k| object.contains_key(*k)) {
        return Err(invalid_arg(
            &format!("edits[{index}]"),
            "names no property to change",
        ));
    }
    Ok(edit)
}

// ─── Planning (pure) ──────────────────────────────────────────────────────────

/// Why one edit cannot be applied. `code` is stable for callers.
#[derive(Clone, Debug, PartialEq)]
struct Refusal {
    index: usize,
    reference: String,
    code: &'static str,
    detail: String,
}

impl Refusal {
    fn render(&self) -> String {
        format!(
            "edits[{}] ({}): {}: {}",
            self.index, self.reference, self.code, self.detail
        )
    }
}

/// The footprint state an edit was planned against. If any of it differs
/// inside the commit, the commit is dropped rather than applied to a
/// footprint the caller has not seen.
#[derive(Clone, Debug, PartialEq)]
struct Guard {
    locked: i32,
    layer: i32,
    position: Option<kiapi::common::types::Vector2>,
    orientation: Option<f64>,
}

impl Guard {
    /// The file path has no live footprint to guard; its revision is the
    /// bytes it read.
    fn none() -> Self {
        Self {
            locked: 0,
            layer: 0,
            position: None,
            orientation: None,
        }
    }
}

fn guard(footprint: &FootprintInstance) -> Guard {
    Guard {
        locked: footprint.locked,
        layer: footprint.layer,
        position: footprint.position,
        orientation: footprint.orientation.as_ref().map(|a| a.value_degrees),
    }
}

#[derive(Clone, Debug)]
struct Planned {
    index: usize,
    reference: String,
    kind: FieldKind,
    kiid: String,
    guard: Guard,
    before: Field,
    after: Field,
    changed: bool,
}

fn reference_of(footprint: &FootprintInstance) -> &str {
    footprint
        .reference_field
        .as_ref()
        .and_then(|f| f.text.as_ref())
        .and_then(|t| t.text.as_ref())
        .map(|t| t.text.as_str())
        .unwrap_or("")
}

fn field_text(field: &Field) -> &str {
    field
        .text
        .as_ref()
        .and_then(|t| t.text.as_ref())
        .map_or("", |t| t.text.as_str())
}

fn kiid_of(footprint: &FootprintInstance) -> Option<&str> {
    footprint
        .id
        .as_ref()
        .map(|k| k.value.as_str())
        .filter(|v| !v.is_empty())
}

fn layer_text(layer: i32) -> String {
    BoardLayer::try_from(layer)
        .ok()
        .and_then(konnect_ipc::builders::layer_name)
        .map(str::to_string)
        .unwrap_or_else(|| format!("layer {layer}"))
}

fn allowed_layers(footprint_layer: i32) -> Option<[&'static str; 2]> {
    match layer_text(footprint_layer).as_str() {
        "F.Cu" => Some(["F.SilkS", "F.Fab"]),
        "B.Cu" => Some(["B.SilkS", "B.Fab"]),
        _ => None,
    }
}

fn mm_to_nm(mm: f64) -> Option<i64> {
    let nm = (mm * 1_000_000.0).round();
    (nm.is_finite() && nm.abs() <= KICAD_BOARD_MAX_MM * 1_000_000.0).then_some(nm as i64)
}

fn normalize_angle(degrees: f64) -> f64 {
    let angle = degrees.rem_euclid(360.0);
    if angle == 0.0 || angle >= 360.0 {
        0.0
    } else {
        angle
    }
}

fn plan_edits(
    footprints: &[FootprintInstance],
    blocked: &BTreeMap<String, String>,
    edits: &[FieldEdit],
) -> Result<Vec<Planned>, Vec<Refusal>> {
    let mut refusals = Vec::new();
    let mut planned = Vec::new();
    for edit in edits {
        let refuse = |code: &'static str, detail: String| Refusal {
            index: edit.index,
            reference: edit.reference.clone(),
            code,
            detail,
        };
        let matches: Vec<_> = footprints
            .iter()
            .filter(|fp| reference_of(fp) == edit.reference)
            .collect();
        let footprint = match matches.as_slice() {
            [] => {
                refusals.push(refuse(
                    "missing_footprint",
                    "no placed footprint has this exact reference".into(),
                ));
                continue;
            }
            [one] => *one,
            many => {
                refusals.push(refuse(
                    "ambiguous_footprint",
                    format!("{} placed footprints share this reference", many.len()),
                ));
                continue;
            }
        };
        let Some(kiid) = kiid_of(footprint) else {
            refusals.push(refuse(
                "unsupported_live_state",
                "KiCad reported the footprint without a KIID".into(),
            ));
            continue;
        };
        let mut ok = true;
        if footprint.locked == kiapi::common::types::LockedState::LsLocked as i32 {
            refusals.push(refuse(
                "locked",
                "the footprint is locked; unlock it with edit_component 'locked': false first"
                    .into(),
            ));
            ok = false;
        }
        if let Some(reason) = blocked.get(kiid) {
            refusals.push(refuse("unsupported_live_state", reason.clone()));
            ok = false;
        }
        if let Some(layer) = &edit.layer {
            match allowed_layers(footprint.layer) {
                Some(allowed) if allowed.contains(&layer.as_str()) => {}
                Some(allowed) => {
                    refusals.push(refuse(
                        "wrong_side",
                        format!(
                            "the footprint is on {}; its field may only go to {} or {}",
                            layer_text(footprint.layer),
                            allowed[0],
                            allowed[1]
                        ),
                    ));
                    ok = false;
                }
                None => {
                    refusals.push(refuse(
                        "wrong_side",
                        format!(
                            "the footprint is on {}, not F.Cu or B.Cu",
                            layer_text(footprint.layer)
                        ),
                    ));
                    ok = false;
                }
            }
        }
        let before = match edit.kind.lookup(footprint) {
            FieldLookup::Found(field) => *field,
            FieldLookup::Missing => {
                refusals.push(refuse(
                    "missing_field",
                    format!("the footprint has no {} field", edit.kind.name()),
                ));
                continue;
            }
            FieldLookup::Ambiguous(n) => {
                refusals.push(refuse(
                    "ambiguous_field",
                    format!("the footprint has {n} fields named {}", edit.kind.name()),
                ));
                continue;
            }
        };
        let after = match apply_edit(&before, edit) {
            Ok(after) => after,
            Err((code, detail)) => {
                refusals.push(refuse(code, detail));
                continue;
            }
        };
        if ok {
            planned.push(Planned {
                index: edit.index,
                reference: edit.reference.clone(),
                kind: edit.kind.clone(),
                kiid: kiid.to_string(),
                guard: guard(footprint),
                changed: field_with_normalized_angle(&after)
                    != field_with_normalized_angle(&before),
                before,
                after,
            });
        }
    }
    refusals.extend(reference_conflicts(
        footprints
            .iter()
            .map(|fp| (kiid_of(fp).unwrap_or(""), reference_of(fp))),
        &planned,
    ));
    if refusals.is_empty() {
        Ok(planned)
    } else {
        Err(refusals)
    }
}

/// The field as it will be written: `field` with every requested property
/// set and everything else (justification, mirroring, keep-upright, bold,
/// italic, knockout, KIIDs) untouched.
fn apply_edit(field: &Field, edit: &FieldEdit) -> Result<Field, (&'static str, String)> {
    if let Some(text) = &edit.text {
        check_text(&edit.kind, text)?;
    }
    let mut field = field.clone();
    if let Some(visible) = edit.visible {
        field.visible = visible;
    }
    let board_text = field
        .text
        .as_mut()
        .ok_or(("missing_field", "the field carries no text".to_string()))?;
    if let Some(layer) = &edit.layer {
        board_text.layer = konnect_ipc::builders::layer_from_name(layer) as i32;
    }
    let text = board_text
        .text
        .as_mut()
        .ok_or(("missing_field", "the field carries no text".to_string()))?;
    if let Some(new_text) = &edit.text {
        text.text = new_text.clone();
    }

    let out_of_range = || {
        (
            "invalid_position",
            format!("the resulting position leaves KiCad's ±{KICAD_BOARD_MAX_MM} mm board range"),
        )
    };
    let position = text.position.get_or_insert_with(Default::default);
    let axis = |current: i64, absolute: Option<f64>, delta: Option<f64>| {
        let mut value = current;
        if let Some(mm) = absolute {
            value = mm_to_nm(mm).ok_or_else(out_of_range)?;
        }
        if let Some(mm) = delta {
            value = value
                .checked_add(mm_to_nm(mm).ok_or_else(out_of_range)?)
                .filter(|v| (*v as f64).abs() <= KICAD_BOARD_MAX_MM * 1_000_000.0)
                .ok_or_else(out_of_range)?;
        }
        Ok::<i64, (&'static str, String)>(value)
    };
    position.x_nm = axis(position.x_nm, edit.x, edit.dx)?;
    position.y_nm = axis(position.y_nm, edit.y, edit.dy)?;

    let attributes = text.attributes.get_or_insert_with(Default::default);
    if let Some(rotation) = edit.rotation {
        attributes.angle = Some(kiapi::common::types::Angle {
            value_degrees: normalize_angle(rotation),
        });
    }
    if edit.width_mm.is_some() || edit.height_mm.is_some() {
        let current = attributes.size.unwrap_or_default();
        attributes.size = Some(kiapi::common::types::Vector2 {
            x_nm: edit.width_mm.and_then(mm_to_nm).unwrap_or(current.x_nm),
            y_nm: edit.height_mm.and_then(mm_to_nm).unwrap_or(current.y_nm),
        });
    }
    if let Some(thickness) = edit.thickness_mm {
        if attributes.bold {
            return Err((
                "bold_thickness",
                "the text is bold, so KiCad derives its stroke width; thickness_mm cannot be set"
                    .into(),
            ));
        }
        attributes.stroke_width = Some(kiapi::common::types::Distance {
            value_nm: mm_to_nm(thickness).unwrap_or_default(),
        });
    }
    let touches_size =
        edit.width_mm.is_some() || edit.height_mm.is_some() || edit.thickness_mm.is_some();
    let stroke = attributes.stroke_width.as_ref().map_or(0, |d| d.value_nm);
    if touches_size && !attributes.bold && stroke > 0 {
        let size = attributes.size.unwrap_or_default();
        let limit = MAX_STROKE_RATIO * size.x_nm.abs().min(size.y_nm.abs()) as f64;
        if stroke as f64 > limit {
            return Err((
                "stroke_too_thick",
                format!(
                    "a {:.3} mm stroke is wider than KiCad draws on {:.3} × {:.3} mm text \
                     (at most {:.3} mm); pass a smaller thickness_mm",
                    stroke as f64 / 1e6,
                    size.x_nm as f64 / 1e6,
                    size.y_nm as f64 / 1e6,
                    limit / 1e6
                ),
            ));
        }
    }
    Ok(field)
}

/// KiCad stores any text over IPC and in the file, including control
/// characters and an empty Reference (measured on 10.0.8), so this is the only
/// guard on both paths.
fn check_text(kind: &FieldKind, text: &str) -> Result<(), (&'static str, String)> {
    crate::tools::pcb_saved_reads::validate_value(text).map_err(|reason| {
        (
            "invalid_value",
            format!("the {} text {reason}", kind.name()),
        )
    })?;
    if *kind != FieldKind::Reference {
        return Ok(());
    }
    if !addressable_reference(text) {
        return Err((
            "invalid_value",
            "a Reference cannot be empty or 'REF**'; position files and the BOM would carry it \
             and no later edit could address the footprint"
                .into(),
        ));
    }
    if text.trim() != text {
        return Err((
            "invalid_value",
            "a Reference cannot have leading or trailing whitespace; it would not match the \
             trimmed reference"
                .into(),
        ));
    }
    Ok(())
}

/// `reference_conflict` for every Reference rename in `planned` whose new
/// reference another top-level footprint would also carry once the whole
/// batch is applied. `board` lists each footprint as (id, reference).
fn reference_conflicts<'a>(
    board: impl IntoIterator<Item = (&'a str, &'a str)>,
    planned: &'a [Planned],
) -> Vec<Refusal> {
    let renames: Vec<&Planned> = planned
        .iter()
        .filter(|p| p.kind == FieldKind::Reference && field_text(&p.before) != field_text(&p.after))
        .collect();
    let renamed: BTreeMap<&str, &str> = renames
        .iter()
        .map(|p| (p.kiid.as_str(), field_text(&p.after)))
        .collect();
    let mut carriers: BTreeMap<&str, usize> = BTreeMap::new();
    for (id, reference) in board {
        *carriers
            .entry(renamed.get(id).copied().unwrap_or(reference))
            .or_default() += 1;
    }
    renames
        .into_iter()
        .filter_map(|p| {
            let reference = field_text(&p.after);
            let count = carriers.get(reference).copied().unwrap_or(0);
            (count > 1).then(|| Refusal {
                index: p.index,
                reference: p.reference.clone(),
                code: "reference_conflict",
                detail: format!(
                    "{count} footprints would carry the reference {reference:?} after this \
                     batch; references must be unique on the board"
                ),
            })
        })
        .collect()
}

fn changes_board_only_text(planned: &[Planned]) -> bool {
    planned.iter().any(|p| {
        matches!(p.kind, FieldKind::Reference | FieldKind::Value)
            && field_text(&p.before) != field_text(&p.after)
    })
}

fn with_board_only_warning(
    mut body: Map<String, Value>,
    planned: &[Planned],
) -> Map<String, Value> {
    if changes_board_only_text(planned) {
        body.insert("board_only_warning".into(), json!(BOARD_ONLY_WARNING));
    }
    body
}

// ─── Loss diagnostics ─────────────────────────────────────────────────────────

/// Footprints whose saved form holds state that `UpdateItems` would drop.
///
/// Measured on KiCad 10.0.8 (2026-12-12): writing a footprint back, even
/// unchanged, deletes its `component_classes` and `units` clauses. `point`
/// and `variant` are refused as `live_loss_diagnostics` refuses them on the
/// same write path. Group membership survives and is not refused.
///
/// `component_classes` and `units` are matched as direct children only:
/// a dimension inside a footprint carries an unrelated `(units N)` in its
/// `format` block.
pub(crate) fn field_edit_loss_diagnostics(
    source: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    loss_diagnostics(source, &["component_classes", "units"])
}

/// [`field_edit_loss_diagnostics`], with the direct children that the write
/// drops given by name.
fn loss_diagnostics(source: &str, dropped: &[&str]) -> anyhow::Result<BTreeMap<String, String>> {
    use konnect_sexp::SexpNode;
    let root = konnect_sexp::parse_sexp(source)
        .map_err(|e| anyhow::anyhow!("live PCB snapshot could not be parsed: {e}"))?;
    anyhow::ensure!(
        root.head() == Some("kicad_pcb"),
        "live snapshot is not a PCB"
    );
    fn nested(node: &SexpNode) -> Option<&str> {
        if matches!(node.head(), Some("point" | "variant" | "variants")) {
            return node.head();
        }
        node.children().unwrap_or_default().iter().find_map(nested)
    }
    let mut blocked = BTreeMap::new();
    for footprint in root.find_all("footprint") {
        let Some(id) = footprint
            .find_str("uuid")
            .or_else(|| footprint.find_str("tstamp"))
        else {
            continue;
        };
        let children = footprint.children().unwrap_or_default();
        let clause = children
            .iter()
            .skip(2)
            .find_map(|child| child.head().filter(|h| dropped.contains(h)))
            .or_else(|| children.iter().skip(2).find_map(nested));
        if let Some(clause) = clause {
            blocked.insert(
                id.to_string(),
                format!(
                    "the footprint carries '{clause}', which KiCad's API cannot transport; \
                     writing the footprint back would delete it"
                ),
            );
        }
    }
    Ok(blocked)
}

// ─── Readback comparison (pure) ───────────────────────────────────────────────

fn field_with_normalized_angle(field: &Field) -> Field {
    let mut field = field.clone();
    if let Some(angle) = field
        .text
        .as_mut()
        .and_then(|t| t.text.as_mut())
        .and_then(|t| t.attributes.as_mut())
        .and_then(|a| a.angle.as_mut())
    {
        angle.value_degrees = normalize_angle(angle.value_degrees);
    }
    field
}

fn with_normalized_field_angles(mut footprint: FootprintInstance) -> FootprintInstance {
    for kind in [
        FieldKind::Reference,
        FieldKind::Value,
        FieldKind::Datasheet,
        FieldKind::Description,
    ] {
        if let Some(slot) = kind.mandatory_slot(&mut footprint) {
            if let Some(field) = slot.as_ref() {
                *slot = Some(field_with_normalized_angle(field));
            }
        }
    }
    if let Some(definition) = footprint.definition.as_mut() {
        for item in &mut definition.items {
            if konnect_ipc::builders::any_is(item, FIELD_TYPE) {
                if let Ok(field) = Field::decode(item.value.as_slice()) {
                    *item = konnect_ipc::builders::pack_any(
                        &field_with_normalized_angle(&field),
                        FIELD_TYPE,
                    );
                }
            }
        }
    }
    footprint
}

/// `None` when every footprint in `edited` (KIID → names of the fields
/// written) serialises exactly as before the commit, apart from the edited
/// `property` clauses. This sees state KiCad's API does not carry, such as
/// clauses a write-back could drop.
fn file_difference(
    before: &str,
    after: &str,
    edited: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    clause_difference(before, after, edited.keys(), |id, clause| {
        clause.head() == Some("property")
            && clause
                .get(1)
                .and_then(konnect_sexp::SexpNode::as_str)
                .is_some_and(|name| edited[id].iter().any(|f| f == name))
    })
}

/// The footprint with the KIID `id` in a parsed board.
fn footprint_by_id<'a>(
    root: &'a konnect_sexp::SexpNode,
    id: &str,
) -> Option<&'a konnect_sexp::SexpNode> {
    root.find_all("footprint")
        .into_iter()
        .find(|fp| fp.find_str("uuid").or_else(|| fp.find_str("tstamp")) == Some(id))
}

/// [`file_difference`] for the footprints `ids`, leaving out the clauses that
/// `is_edited` names.
fn clause_difference<'i>(
    before: &str,
    after: &str,
    ids: impl IntoIterator<Item = &'i String>,
    is_edited: impl Fn(&str, &konnect_sexp::SexpNode) -> bool,
) -> Option<String> {
    use konnect_sexp::SexpNode;
    let parse = |source: &str| {
        konnect_sexp::parse_sexp(source)
            .map_err(|e| format!("the saved board text could not be parsed: {e}"))
    };
    let (before, after) = match (parse(before), parse(after)) {
        (Ok(b), Ok(a)) => (b, a),
        (Err(e), _) | (_, Err(e)) => return Some(e),
    };
    fn kept(footprint: &SexpNode, is_edited: impl Fn(&SexpNode) -> bool) -> Vec<&SexpNode> {
        let clauses = footprint.children().unwrap_or_default().iter();
        clauses.filter(|clause| !is_edited(clause)).collect()
    }
    for id in ids {
        let (Some(was), Some(is)) = (footprint_by_id(&before, id), footprint_by_id(&after, id))
        else {
            return Some(format!(
                "footprint {id} is missing from the saved board text"
            ));
        };
        let edited = |clause: &SexpNode| is_edited(id, clause);
        let (was, is) = (kept(was, edited), kept(is, edited));
        if was.len() != is.len() {
            return Some(format!(
                "footprint {id} has {} clauses in the saved board text, {} before",
                is.len(),
                was.len()
            ));
        }
        if let Some(clause) = was.iter().zip(&is).find(|(x, y)| x != y).map(|(x, _)| x) {
            return Some(format!(
                "footprint {id}: its '{}' clause changed in the saved board text",
                clause.head().unwrap_or("?")
            ));
        }
    }
    None
}

/// `None` when `actual` is exactly `expected`, field angles taken mod 360;
/// otherwise the first part that differs, named for the caller.
fn footprint_difference(
    expected: &FootprintInstance,
    actual: &FootprintInstance,
) -> Option<String> {
    let expected = with_normalized_field_angles(expected.clone());
    let actual = with_normalized_field_angles(actual.clone());
    if expected == actual {
        return None;
    }
    macro_rules! part {
        ($name:literal, $field:ident) => {
            if expected.$field != actual.$field {
                return Some(format!("{} differs", $name));
            }
        };
    }
    part!("KIID", id);
    part!("footprint position", position);
    part!("footprint orientation", orientation);
    part!("footprint side", layer);
    part!("lock state", locked);
    part!("Reference field", reference_field);
    part!("Value field", value_field);
    part!("Datasheet field", datasheet_field);
    part!("Description field", description_field);
    part!("footprint attributes", attributes);
    part!("design-rule overrides", overrides);
    match (&expected.definition, &actual.definition) {
        (Some(e), Some(a)) if e != a => {
            if e.items.len() != a.items.len() {
                return Some(format!(
                    "footprint children: {} expected, {} read back",
                    e.items.len(),
                    a.items.len()
                ));
            }
            if let Some((index, item)) = e
                .items
                .iter()
                .zip(&a.items)
                .enumerate()
                .find(|(_, (x, y))| x != y)
                .map(|(i, (x, _))| (i, x))
            {
                return Some(format!(
                    "footprint child {index} ({}) differs",
                    konnect_ipc::builders::any_type_name(item)
                ));
            }
            Some("footprint definition differs".into())
        }
        (e, a) if e != a => Some("footprint definition differs".into()),
        _ => Some("other footprint properties differ".into()),
    }
}

// ─── Live orchestration ───────────────────────────────────────────────────────

/// The footprint changed between the preflight and the commit.
#[derive(Debug)]
struct FieldEditStale {
    reference: String,
    reason: String,
}

impl std::fmt::Display for FieldEditStale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.reference, self.reason)
    }
}

impl std::error::Error for FieldEditStale {}

/// The stale footprint behind a failed commit, unless the commit's own outcome
/// is in doubt, which outranks it.
fn stale_reason(error: &anyhow::Error) -> Option<String> {
    let uncertain = error
        .downcast_ref::<konnect_ipc::client::IpcOutcomeUnknown>()
        .is_some()
        || error
            .downcast_ref::<konnect_ipc::client::IpcBatchRecovered>()
            .is_some();
    (!uncertain)
        .then(|| error.downcast_ref::<FieldEditStale>())
        .flatten()
        .map(FieldEditStale::to_string)
}

enum LiveOutcome {
    Unsupported {
        capability: &'static str,
        needs: &'static str,
        kicad_version: String,
    },
    Blocked(Vec<Refusal>),
    DryRun(Vec<Planned>),
    Unchanged(Vec<Planned>),
    Stale(String),
    Applied {
        planned: Vec<Planned>,
        after: BTreeMap<String, FootprintInstance>,
    },
    Unverified {
        reason: String,
    },
}

fn read_footprints(
    client: &konnect_ipc::KiCadIpcClient,
    document: &kiapi::common::types::DocumentSpecifier,
) -> anyhow::Result<Vec<FootprintInstance>> {
    client
        .get_items_in(
            document.clone(),
            kiapi::common::types::KiCadObjectType::KotPcbFootprint,
        )?
        .into_iter()
        .filter(|item| konnect_ipc::builders::any_is(item, FOOTPRINT_TYPE))
        .map(|item| {
            FootprintInstance::decode(item.value.as_slice())
                .map_err(|e| anyhow::anyhow!("KiCad returned an undecodable footprint: {e}"))
        })
        .collect()
}

fn run_live(
    client: &konnect_ipc::KiCadIpcClient,
    document: kiapi::common::types::DocumentSpecifier,
    edits: &[FieldEdit],
    dry_run: bool,
) -> anyhow::Result<LiveOutcome> {
    let wants_visible = edits.iter().any(|e| e.visible.is_some());
    let wants_user = edits.iter().any(|e| matches!(e.kind, FieldKind::User(_)));
    if wants_visible || wants_user {
        let version = client.get_kicad_version()?;
        let current = (version.major, version.minor, version.patch);
        if wants_user && current < USER_FIELD_MIN_KICAD {
            return Ok(LiveOutcome::Unsupported {
                capability: "user_fields",
                needs: "Editing a user field live needs KiCad 10.0.8 or newer (the version it \
                        was measured on)",
                kicad_version: version.full_version,
            });
        }
        if wants_visible && current < FIELD_VISIBLE_MIN_KICAD {
            return Ok(LiveOutcome::Unsupported {
                capability: "visible",
                needs: "Hiding or showing a footprint field needs KiCad 9.0.1 or newer \
                        (Field.visible)",
                kicad_version: version.full_version,
            });
        }
    }
    let footprints = read_footprints(client, &document)?;
    let source = client.save_document_to_string_in(document.clone())?;
    let blocked = field_edit_loss_diagnostics(&source)?;
    // Reference uniqueness is judged on this preflight read only: commit_edits
    // and the readback re-check just the edited footprints, so another editor's
    // rename in between is not caught.
    let planned = match plan_edits(&footprints, &blocked, edits) {
        Ok(planned) => planned,
        Err(refusals) => return Ok(LiveOutcome::Blocked(refusals)),
    };
    if dry_run {
        return Ok(LiveOutcome::DryRun(planned));
    }
    if !planned.iter().any(|p| p.changed) {
        return Ok(LiveOutcome::Unchanged(planned));
    }

    let commit_document = document.clone();
    let committed =
        client.run_commit_recovering_in(document.clone(), "Edit footprint fields", |c| {
            commit_edits(c, &commit_document, &planned)
        });
    let before = match committed {
        Ok(before) => before,
        Err(error) => {
            return match stale_reason(&error) {
                Some(reason) => Ok(LiveOutcome::Stale(reason)),
                None => Err(error),
            }
        }
    };

    let after = match verify_commit(client, &document, &before, &planned) {
        Ok(after) => after,
        Err(reason) => return Ok(LiveOutcome::Unverified { reason }),
    };
    let mut edited: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for plan in planned.iter().filter(|p| p.changed) {
        edited
            .entry(plan.kiid.clone())
            .or_default()
            .push(plan.kind.name().to_string());
    }
    let saved = match client.save_document_to_string_in(document.clone()) {
        Ok(saved) => saved,
        Err(e) => {
            return Ok(LiveOutcome::Unverified {
                reason: format!("the post-commit board text could not be read: {e:#}"),
            })
        }
    };
    if let Some(reason) = file_difference(&source, &saved, &edited) {
        return Ok(LiveOutcome::Unverified { reason });
    }
    Ok(LiveOutcome::Applied { planned, after })
}

/// Inside the commit: re-read, prove nothing moved since the preflight,
/// write every changed footprint in one `UpdateItems`. Returns the
/// footprints as read here, keyed by KIID — the "before" for the readback.
fn commit_edits(
    client: &konnect_ipc::KiCadIpcClient,
    document: &kiapi::common::types::DocumentSpecifier,
    planned: &[Planned],
) -> anyhow::Result<BTreeMap<String, FootprintInstance>> {
    let current = read_footprints(client, document)?;
    let mut before = BTreeMap::new();
    let mut sent: BTreeMap<String, FootprintInstance> = BTreeMap::new();
    for plan in planned.iter().filter(|p| p.changed) {
        let stale = |reason: &str| FieldEditStale {
            reference: plan.reference.clone(),
            reason: reason.to_string(),
        };
        let Some(footprint) = current
            .iter()
            .find(|fp| kiid_of(fp) == Some(plan.kiid.as_str()))
        else {
            return Err(stale("the footprint is no longer on the board").into());
        };
        if guard(footprint) != plan.guard {
            return Err(stale("the footprint was moved, flipped, rotated or (un)locked").into());
        }
        if plan.kind.lookup(footprint) != FieldLookup::Found(Box::new(plan.before.clone())) {
            return Err(stale(&format!("its {} field was changed", plan.kind.name())).into());
        }
        before
            .entry(plan.kiid.clone())
            .or_insert_with(|| footprint.clone());
        let target = sent
            .entry(plan.kiid.clone())
            .or_insert_with(|| footprint.clone());
        plan.kind
            .put(target, plan.after.clone())
            .map_err(|reason| stale(&reason))?;
    }
    let items = sent
        .iter()
        .map(|(id, fp)| {
            let item = konnect_ipc::builders::pack_any(fp, FOOTPRINT_TYPE);
            (id.clone(), item)
        })
        .collect();
    send_footprints(client, document, items)?;
    Ok(before)
}

/// Send every footprint of `sent` (by KIID) in one `UpdateItems`.
fn send_footprints(
    client: &konnect_ipc::KiCadIpcClient,
    document: &kiapi::common::types::DocumentSpecifier,
    sent: BTreeMap<String, prost_types::Any>,
) -> anyhow::Result<()> {
    let (ids, items): (Vec<String>, Vec<_>) = sent.into_iter().unzip();
    let returned = client.update_items_in_returning(document.clone(), items)?;
    for (id, item) in ids.iter().zip(returned) {
        let item = item.ok_or_else(|| {
            anyhow::anyhow!("KiCad acknowledged the update of {id} without the item")
        })?;
        let echoed = FootprintInstance::decode(item.value.as_slice())
            .map_err(|e| anyhow::anyhow!("KiCad acknowledged an undecodable footprint: {e}"))?;
        anyhow::ensure!(
            kiid_of(&echoed) == Some(id.as_str()),
            "KiCad acknowledged footprint {:?} for update of {id}",
            kiid_of(&echoed)
        );
    }
    Ok(())
}

fn verify_commit(
    client: &konnect_ipc::KiCadIpcClient,
    document: &kiapi::common::types::DocumentSpecifier,
    before: &BTreeMap<String, FootprintInstance>,
    planned: &[Planned],
) -> Result<BTreeMap<String, FootprintInstance>, String> {
    let current = read_footprints(client, document)
        .map_err(|e| format!("the post-commit readback failed: {e:#}"))?;
    let mut after = BTreeMap::new();
    for (kiid, original) in before {
        let mut expected = original.clone();
        for plan in planned.iter().filter(|p| p.changed && &p.kiid == kiid) {
            plan.kind
                .put(&mut expected, plan.after.clone())
                .map_err(|e| format!("{} ({kiid}): {e}", reference_of(original)))?;
        }
        let reference = reference_of(original).to_string();
        let Some(actual) = current.iter().find(|fp| kiid_of(fp) == Some(kiid.as_str())) else {
            return Err(format!("{reference} ({kiid}) is missing after the commit"));
        };
        if let Some(difference) = footprint_difference(&expected, actual) {
            return Err(format!(
                "{reference} ({kiid}) does not read back as written: {difference}"
            ));
        }
        after.insert(kiid.clone(), actual.clone());
    }
    Ok(after)
}

// ─── Results ──────────────────────────────────────────────────────────────────

fn field_state(field: &Field) -> Value {
    let board_text = field.text.as_ref();
    let text = board_text.and_then(|t| t.text.as_ref());
    let attributes = text.and_then(|t| t.attributes.as_ref());
    let position = text.and_then(|t| t.position).unwrap_or_default();
    let size = attributes.and_then(|a| a.size).unwrap_or_default();
    let mm = |nm: i64| konnect_sexp::geometry::round6(nm as f64 / 1_000_000.0);
    json!({
        "text": text.map(|t| t.text.clone()),
        "x": mm(position.x_nm),
        "y": mm(position.y_nm),
        "rotation": attributes.and_then(|a| a.angle.as_ref()).map(|a| a.value_degrees).unwrap_or(0.0),
        "visible": field.visible,
        "width_mm": mm(size.x_nm),
        "height_mm": mm(size.y_nm),
        "thickness_mm": mm(attributes.and_then(|a| a.stroke_width.as_ref()).map_or(0, |d| d.value_nm)),
        "layer": board_text.map(|t| layer_text(t.layer)),
        "bold": attributes.is_some_and(|a| a.bold),
        "italic": attributes.is_some_and(|a| a.italic),
        "mirrored": attributes.is_some_and(|a| a.mirrored),
        "keep_upright": attributes.is_some_and(|a| a.keep_upright),
    })
}

fn edit_entry(plan: &Planned, after: &Field) -> Value {
    json!({
        "index": plan.index,
        "reference": plan.reference,
        "field": plan.kind.name(),
        "changed": plan.changed,
        "before": field_state(&plan.before),
        "after": field_state(after),
    })
}

fn summary(
    board: &std::path::Path,
    source: &str,
    entries: Vec<Value>,
    changed: usize,
) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("board".into(), json!(board.display().to_string()));
    body.insert("source".into(), json!(source));
    body.insert("count".into(), json!(entries.len()));
    body.insert("changed".into(), json!(changed));
    body.insert("edits".into(), Value::Array(entries));
    body
}

fn blocked_result(refusals: &[Refusal]) -> CallToolResult {
    let reasons: Vec<String> = refusals.iter().map(Refusal::render).collect();
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_string(),
            reasons: reasons.clone(),
        },
        format!(
            "No field was changed; {} edit(s) cannot be applied:\n{}",
            refusals.len(),
            reasons.join("\n")
        ),
    )
}

fn editor_unavailable(message: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::EditorUnavailable {
            editor: "pcb".to_string(),
            reason: message.to_string(),
        },
        format!(
            "KiCad is reachable but could not serve {OPERATION} on the requested board, so it \
             may hold the board and the saved file was not edited; nothing was written: \
             {message}"
        ),
    )
}

async fn handle_edit_footprint_fields(
    args: &Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let board = get_path(args, "board")?;
    let dry_run = match args.get("dry_run") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Ok(invalid_arg("dry_run", "must be a boolean")),
    };
    let edits = match parse_edits(args) {
        Ok(edits) => edits,
        Err(result) => return Ok(result),
    };

    let live_edits = edits.clone();
    let observed = live_board::observe(ctx, &board, move |client, document| {
        run_live(client, document, &live_edits, dry_run)
    })
    .await?;
    let outcome = match observed {
        LiveBoard::Answered(outcome) => outcome,
        LiveBoard::Unserved { message, .. } | LiveBoard::Rejected(message) => {
            return Ok(editor_unavailable(&message))
        }
        other => {
            return match board_write_route(&board, OPERATION, other) {
                BoardWrite::File(reason) => run_file(&board, &edits, dry_run, &reason),
                BoardWrite::Refused(result) => Ok(result),
                BoardWrite::Ipc(outcome) => Ok(live_result(&board, outcome)),
            }
        }
    };
    Ok(live_result(&board, outcome))
}

fn live_result(board: &std::path::Path, outcome: LiveOutcome) -> CallToolResult {
    match outcome {
        LiveOutcome::Unsupported {
            capability,
            needs,
            kicad_version,
        } => CallToolResult::error_kind(
            ToolErrorKind::UnsupportedCapability {
                capability: format!("{OPERATION}.{capability}"),
                kicad_version: Some(kicad_version.clone()),
            },
            format!("{needs}; this KiCad is {kicad_version}. Nothing was written."),
        ),
        LiveOutcome::Blocked(refusals) => blocked_result(&refusals),
        LiveOutcome::DryRun(planned) => {
            let changed = planned.iter().filter(|p| p.changed).count();
            let entries = planned.iter().map(|p| edit_entry(p, &p.after)).collect();
            let mut body =
                with_board_only_warning(summary(board, "ipc", entries, changed), &planned);
            body.insert("dry_run".into(), json!(true));
            CallToolResult::json(&Value::Object(body))
        }
        LiveOutcome::Unchanged(planned) => {
            let entries = planned.iter().map(|p| edit_entry(p, &p.before)).collect();
            let mut body = summary(board, "ipc", entries, 0);
            body.insert(
                "note".into(),
                json!("Every field already has the requested values; no KiCad commit was made."),
            );
            CallToolResult::json(&Value::Object(body))
        }
        LiveOutcome::Stale(reason) => CallToolResult::error_kind(
            ToolErrorKind::StaleTarget {
                target: board.display().to_string(),
                reason: reason.clone(),
            },
            format!(
                "A footprint changed in KiCad while the edit was being applied ({reason}). The \
                 commit was dropped and nothing was written; check the board and retry."
            ),
        ),
        LiveOutcome::Applied { planned, after } => {
            let changed = planned.iter().filter(|p| p.changed).count();
            let entries = planned
                .iter()
                .map(|plan| {
                    let field = after
                        .get(&plan.kiid)
                        .and_then(|fp| match plan.kind.lookup(fp) {
                            FieldLookup::Found(field) => Some(*field),
                            _ => None,
                        })
                        .unwrap_or_else(|| plan.before.clone());
                    edit_entry(plan, &field)
                })
                .collect();
            let mut body =
                with_board_only_warning(summary(board, "ipc", entries, changed), &planned);
            body.insert(
                "undo".into(),
                json!("One KiCad undo step reverses the whole batch."),
            );
            CallToolResult::json(&Value::Object(body))
        }
        LiveOutcome::Unverified { reason } => CallToolResult::error_kind(
            ToolErrorKind::IpcOutcomeUnknown {
                board_state: "committed".to_string(),
                retry_safe: false,
                reason: reason.clone(),
            },
            format!(
                "KiCad committed the field edits, but the board did not read back as written: \
                 {reason}. Do not repeat the call. Inspect the board in KiCad; one undo step \
                 reverses the whole batch."
            ),
        ),
    }
}

/// The closed-board path: plan against the saved bytes, check the prepared
/// text, and replace the file only if it still holds those bytes. Write
/// failures (`conflict`, a KiCad lock appearing, an uncertain write) return
/// as `Err` so the dispatcher gives them their typed error kinds.
fn run_file(
    board: &std::path::Path,
    edits: &[FieldEdit],
    dry_run: bool,
    reason: &NoLiveBoard,
) -> anyhow::Result<CallToolResult> {
    let content = konnect_sexp::writer::read_consistent(board)?;
    let (updated, planned) = match file::plan_file(&content, edits) {
        Ok(plan) => plan,
        Err(file::FilePlanError::Refused(refusals)) => return Ok(blocked_result(&refusals)),
        Err(file::FilePlanError::Internal(problem)) => {
            return Ok(CallToolResult::error_kind(
                ToolErrorKind::HandlerError {
                    reason: problem.clone(),
                },
                format!(
                    "{OPERATION} could not prepare the saved board ({problem}); nothing was \
                     written."
                ),
            ))
        }
    };
    let changed = planned.iter().filter(|p| p.changed).count();
    let entries = planned.iter().map(|p| edit_entry(p, &p.after)).collect();
    let mut body = with_board_only_warning(summary(board, "file", entries, changed), &planned);
    body.insert("fallback_reason".into(), reason.evidence());
    body.insert("warning".into(), json!(reason.warning()));
    if dry_run {
        body.insert("dry_run".into(), json!(true));
    } else if changed == 0 {
        body.insert(
            "note".into(),
            json!("Every field already has the requested values; the file was not written."),
        );
    } else {
        crate::tools::pcb_components::persist_board_replacement(board, &content, &updated)?;
        body.insert(
            "undo".into(),
            json!("There is no KiCad undo step: the saved board file was edited directly."),
        );
    }
    Ok(CallToolResult::json(&Value::Object(body)))
}

#[path = "footprint_fields_file.rs"]
mod file;
#[path = "footprint_lock.rs"]
pub(super) mod lock;
#[path = "footprint_pad_net.rs"]
pub(super) mod pad_net;

#[cfg(test)]
#[path = "footprint_fields_tests.rs"]
mod tests;
