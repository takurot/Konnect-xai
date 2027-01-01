//! The JSON side of the pad model: what `create_footprint` and
//! `edit_footprint_pad` accept for a pad, and the KiCad text written for it.

use super::{
    by_token, Chamfer, Drill, Hole, PadAt, PadFabProperty, PadKind, PadMargins, PadShape, PadSpec,
    PadZoneConnect, CHAMFER_CORNERS, PAD_FAB_PROPERTIES,
};
use crate::mcp::protocol::CallToolResult;
use crate::tools::{checked_board_mm, invalid_arg};
use konnect_ipc::builders::{mm_to_nm, nm_to_mm};
use konnect_ipc::IpcChamferCorners;
use konnect_sexp::geometry::{fmt_mm, round6};
use konnect_sexp::quoted;
use serde_json::{json, Value};

/// Pad types `create_footprint` writes, a subset of `PAD_KINDS`.
pub(crate) const AUTHORED_KINDS: &[&str] = &["smd", "thru_hole", "np_thru_hole"];
/// Pad shapes both tools write, a subset of `PAD_SHAPES` by
/// `PadShape::json_name`.
pub(crate) const AUTHORED_SHAPES: &[&str] =
    &["circle", "rect", "oval", "roundrect", "chamfered_rect"];
/// KiCad keeps any chamfer ratio. Past half the shorter side two corners
/// overlap, and 0 cuts nothing.
const MAX_CHAMFER_RATIO: f64 = 0.5;
/// KiCad keeps any paste ratio. At -0.5 no paste is left, and its dialogs show
/// percent, so the bound is what refuses `-10` meant as -10 %.
const MAX_PASTE_RATIO: f64 = 1.0;
/// Footprint format from which KiCad 10.0.8 keeps a zero margin; in an older
/// file it reads zero as no override.
const ZERO_MARGIN_FORMAT: f64 = 20240202.0;
const AUTHORED_LAYERS: &[&str] = &[
    "F.Cu", "B.Cu", "F.Paste", "B.Paste", "F.Mask", "B.Mask", "*.Cu", "*.Mask",
];

/// The object form's `drill.shape` names, each with the keys that size it.
const DRILL_SHAPES: &[(&str, &[&str])] =
    &[("circle", &["diameter"]), ("oval", &["width", "height"])];

/// The schema of a drill argument. `clearable` adds the `offset: null` that
/// removes an existing offset.
pub(crate) fn drill_schema(description: &str, clearable: bool) -> Value {
    let size = json!({ "type": "number", "exclusiveMinimum": 0 });
    let mut offset = json!({
        "type": "object",
        "description": "Copper centre relative to the hole, in mm, in the pad's own frame (it turns with the pad). The pad's x/y stays the hole centre.",
        "properties": { "x": { "type": "number" }, "y": { "type": "number" } },
        "required": ["x", "y"],
        "additionalProperties": false
    });
    if clearable {
        offset["type"] = json!(["object", "null"]);
    }
    let objects = DRILL_SHAPES.iter().map(|(shape, sizes)| {
        let mut properties = json!({
            "shape": { "type": "string", "enum": [shape] },
            "offset": offset
        });
        for key in *sizes {
            properties[key] = size.clone();
        }
        let required = [&["shape"], *sizes].concat();
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        })
    });
    let forms: Vec<_> = std::iter::once(size.clone()).chain(objects).collect();
    json!({ "description": description, "anyOf": forms })
}

pub(crate) fn round_ratio_schema(chamfered_default: &str) -> Value {
    json!({
        "type": "number",
        "minimum": 0,
        "maximum": 0.5,
        "description": format!("Corner radius over the pad's shorter side (0..0.5); roundrect and chamfered_rect pads only. {chamfered_default}")
    })
}

pub(crate) fn chamfer_schema() -> Value {
    json!({
        "type": "object",
        "description": "Cut corners in the pad's own frame. Needs shape chamfered_rect, and a new chamfered_rect pad needs it.",
        "properties": {
            "ratio": {
                "type": "number",
                "exclusiveMinimum": 0,
                "maximum": MAX_CHAMFER_RATIO,
                "description": "Cut length over the pad's shorter side"
            },
            "corners": {
                "type": "array",
                "items": { "type": "string", "enum": CHAMFER_CORNERS },
                "minItems": 1,
                "uniqueItems": true
            }
        },
        "required": ["ratio", "corners"],
        "additionalProperties": false
    })
}

/// `schema`, also taking the `null` that removes the clause from a saved pad.
fn clearable_schema(mut schema: Value, clearable: bool) -> Value {
    if clearable {
        schema["type"] = json!([schema["type"], "null"]);
        if let Some(names) = schema.get_mut("enum").and_then(Value::as_array_mut) {
            names.push(Value::Null);
        }
    }
    schema
}

pub(crate) fn fab_property_schema(clearable: bool) -> Value {
    let names: Vec<_> = PAD_FAB_PROPERTIES.iter().map(|(_, name, _)| name).collect();
    let schema = json!({
        "type": "string",
        "enum": names,
        "description": "Fabrication property. KiCad's DRC expects bga on smd pads, castellated, mechanical and press_fit on thru_hole pads, and none on np_thru_hole pads; it warns otherwise."
    });
    clearable_schema(schema, clearable)
}

pub(crate) fn margin_schema(description: &str, clearable: bool) -> Value {
    clearable_schema(
        json!({ "type": "number", "description": description }),
        clearable,
    )
}

pub(crate) fn paste_ratio_schema(clearable: bool) -> Value {
    let schema = json!({
        "type": "number",
        "minimum": -MAX_PASTE_RATIO,
        "maximum": MAX_PASTE_RATIO,
        "description": "Solder paste margin per side as a fraction of the pad's width and height, added to solder_paste_margin: -0.1 leaves 80% of each. A fraction, not a percentage. 0 is refused where KiCad drops it: in a new footprint, and in a file older than format 20240202."
    });
    clearable_schema(schema, clearable)
}

pub(crate) fn pad_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "number": { "type": "string" },
            "type": { "type": "string", "enum": AUTHORED_KINDS },
            "shape": { "type": "string", "enum": AUTHORED_SHAPES },
            "x": { "type": "number" },
            "y": { "type": "number" },
            "width": { "type": "number", "exclusiveMinimum": 0 },
            "height": { "type": "number", "exclusiveMinimum": 0 },
            "drill": drill_schema(
                "Hole of a thru_hole or np_thru_hole pad in mm: a number is a round hole's diameter; the object form makes an oval slot or offsets the copper from the hole. An oval hole must fit in the pad's width and height.",
                false,
            ),
            "layers": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Explicit canonical KiCAD pad layers. Defaults to F.Cu/F.Paste/F.Mask for SMD and *.Cu/*.Mask otherwise."
            },
            "rotation": {
                "type": "number",
                "description": "Pad rotation in degrees (default 0)"
            },
            "roundrect_rratio": round_ratio_schema("Without it a chamfered_rect pad's other corners are square."),
            "chamfer": chamfer_schema(),
            "fab_property": fab_property_schema(false),
            "solder_mask_margin": margin_schema("Solder mask opening past the copper edge in mm, overriding the footprint's and the board's; negative shrinks it, and 0 is refused (KiCad drops it from a new footprint)", false),
            "solder_paste_margin": margin_schema("Solder paste opening past the copper edge in mm, overriding the footprint's and the board's; negative shrinks it, and 0 is refused (KiCad drops it from a new footprint)", false),
            "solder_paste_ratio": paste_ratio_schema(false)
        },
        "required": ["number", "type", "shape", "x", "y", "width", "height"]
    })
}

/// A present JSON length, in nm, within KiCad's board range.
pub(crate) fn length_arg(value: &Value, field: &str) -> Result<i64, CallToolResult> {
    let mm = value
        .as_f64()
        .ok_or_else(|| invalid_arg(field, "missing or not a number"))?;
    mm_to_nm(checked_board_mm(mm, field)?).map_err(|error| invalid_arg(field, &error.to_string()))
}

/// As [`length_arg`], for a dimension KiCad must not read as zero.
pub(crate) fn dimension_arg(value: &Value, field: &str) -> Result<i64, CallToolResult> {
    match length_arg(value, field)? {
        nm if nm > 0 => Ok(nm),
        _ => Err(invalid_arg(
            field,
            "must remain greater than zero at KiCad's nanometre precision",
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OffsetArg {
    Absent,
    /// `null`, or an offset of zero, which KiCad does not write.
    Clear,
    Set((i64, i64)),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DrillArg {
    /// A bare number: a round hole's diameter.
    Diameter(i64),
    Shaped {
        hole: Hole,
        offset: OffsetArg,
    },
}

impl DrillArg {
    pub(crate) fn parse(value: &Value, field: &str) -> Result<Self, CallToolResult> {
        if value.is_number() {
            return dimension_arg(value, field).map(Self::Diameter);
        }
        let object = value.as_object().ok_or_else(|| {
            invalid_arg(
                field,
                "must be a number, or an object {shape, diameter | width and height, offset}",
            )
        })?;
        let at = |key: &str| format!("{field}.{key}");
        let (shape, sizes) = value["shape"]
            .as_str()
            .and_then(|shape| DRILL_SHAPES.iter().find(|(name, _)| *name == shape))
            .ok_or_else(|| invalid_arg(&at("shape"), "must be circle or oval"))?;
        if let Some(key) = object.keys().find(|key| {
            !sizes.contains(&key.as_str()) && !["shape", "offset"].contains(&key.as_str())
        }) {
            return Err(invalid_arg(
                &at(key),
                &format!(
                    "is not part of a {shape} drill, which takes {}",
                    sizes.join(" and ")
                ),
            ));
        }
        let size = |key: &str| dimension_arg(&value[key], &at(key));
        let hole = match *shape {
            "circle" => Hole::Round {
                diameter_nm: size("diameter")?,
            },
            _ => Hole::Oval {
                width_nm: size("width")?,
                height_nm: size("height")?,
            },
        };
        let offset = match object.get("offset") {
            None => OffsetArg::Absent,
            Some(Value::Null) => OffsetArg::Clear,
            Some(offset) => match offset_arg(offset, &at("offset"))? {
                (0, 0) => OffsetArg::Clear,
                offset => OffsetArg::Set(offset),
            },
        };
        Ok(Self::Shaped { hole, offset })
    }

    pub(crate) fn hole(self) -> Hole {
        match self {
            Self::Diameter(diameter_nm) => Hole::Round { diameter_nm },
            Self::Shaped { hole, .. } => hole,
        }
    }
}

fn offset_arg(value: &Value, field: &str) -> Result<(i64, i64), CallToolResult> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid_arg(field, "must be an object {x, y}"))?;
    if let Some(key) = object
        .keys()
        .find(|key| !["x", "y"].contains(&key.as_str()))
    {
        return Err(invalid_arg(
            &format!("{field}.{key}"),
            "is not part of an offset, which takes x and y",
        ));
    }
    Ok((
        length_arg(&value["x"], &format!("{field}.x"))?,
        length_arg(&value["y"], &format!("{field}.y"))?,
    ))
}

/// A present chamfer, whole: an edit replaces both the ratio and the corners.
pub(crate) fn chamfer_arg(value: &Value, field: &str) -> Result<Chamfer, CallToolResult> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid_arg(field, "must be an object {ratio, corners}"))?;
    let at = |key: &str| format!("{field}.{key}");
    if let Some(key) = object
        .keys()
        .find(|key| !["ratio", "corners"].contains(&key.as_str()))
    {
        return Err(invalid_arg(
            &at(key),
            "is not part of a chamfer, which takes ratio and corners",
        ));
    }
    let ratio = value["ratio"]
        .as_f64()
        .filter(|ratio| *ratio > 0.0 && *ratio <= MAX_CHAMFER_RATIO)
        .ok_or_else(|| {
            invalid_arg(
                &at("ratio"),
                &format!("must be a number above 0, up to {MAX_CHAMFER_RATIO}"),
            )
        })?;
    let names = value["corners"]
        .as_array()
        .filter(|names| !names.is_empty())
        .ok_or_else(|| {
            invalid_arg(
                &at("corners"),
                &format!("must list one or more of {}", CHAMFER_CORNERS.join(", ")),
            )
        })?;
    let mut cut = [false; 4];
    for (index, name) in names.iter().enumerate() {
        let corner = CHAMFER_CORNERS
            .iter()
            .position(|corner| name.as_str() == Some(corner));
        let reason = match corner {
            None => format!("must be one of {}", CHAMFER_CORNERS.join(", ")),
            Some(corner) if cut[corner] => "names a corner more than once".to_string(),
            Some(corner) => {
                cut[corner] = true;
                continue;
            }
        };
        return Err(invalid_arg(&format!("{field}.corners[{index}]"), &reason));
    }
    let [top_left, top_right, bottom_left, bottom_right] = cut;
    Ok(Chamfer {
        ratio: Some(ratio),
        corners: Some(IpcChamferCorners {
            top_left,
            top_right,
            bottom_left,
            bottom_right,
        }),
    })
}

pub(crate) fn fab_property_arg(
    value: &Value,
    field: &str,
) -> Result<PadFabProperty, CallToolResult> {
    PAD_FAB_PROPERTIES
        .iter()
        .find(|(_, name, _)| value.as_str() == Some(name))
        .map(|(property, _, _)| *property)
        .ok_or_else(|| {
            let names: Vec<_> = PAD_FAB_PROPERTIES
                .iter()
                .map(|(_, name, _)| *name)
                .collect();
            invalid_arg(field, &format!("must be one of {}", names.join(", ")))
        })
}

pub(crate) fn paste_ratio_arg(value: &Value, field: &str) -> Result<f64, CallToolResult> {
    value
        .as_f64()
        .filter(|ratio| ratio.abs() <= MAX_PASTE_RATIO)
        .ok_or_else(|| {
            invalid_arg(
                field,
                "must be a number from -1 to 1: a fraction of the pad size, not a percentage",
            )
        })
}

/// A present `roundrect_rratio`.
pub(crate) fn round_ratio_arg(value: &Value, field: &str) -> Result<f64, CallToolResult> {
    let ratio = value
        .as_f64()
        .ok_or_else(|| invalid_arg(field, "must be a number"))?;
    if !(0.0..=0.5).contains(&ratio) {
        return Err(invalid_arg(
            field,
            "roundrect_rratio must be between 0 and 0.5",
        ));
    }
    Ok(ratio)
}

/// `(head ratio)`; adding zero keeps a `-0` out of the file.
pub(crate) fn ratio_clause(head: &str, ratio: f64) -> String {
    format!("({head} {})", ratio + 0.0)
}

impl Chamfer {
    fn corner_names(&self) -> Vec<&'static str> {
        let corners = self.corners.clone().unwrap_or_default();
        let cut = [
            corners.top_left,
            corners.top_right,
            corners.bottom_left,
            corners.bottom_right,
        ];
        let named = CHAMFER_CORNERS.iter().zip(cut);
        named
            .filter_map(|(name, cut)| cut.then_some(*name))
            .collect()
    }

    /// The `(chamfer …)` clause, its corners in the order KiCad writes them.
    pub(crate) fn corners_clause(&self) -> String {
        format!("(chamfer {})", self.corner_names().join(" "))
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({ "ratio": self.ratio, "corners": self.corner_names() })
    }
}

impl PadFabProperty {
    pub(crate) fn clause(self) -> String {
        format!("(property {})", self.token())
    }
}

impl PadMargins {
    /// The modelled clauses in KiCad's child order, each with the argument
    /// that sets it.
    pub(crate) fn clauses(&self) -> [(&'static str, &'static str, Option<String>); 3] {
        let length =
            |head, nm: Option<i64>| nm.map(|nm| format!("({head} {})", fmt_mm(nm_to_mm(nm))));
        [
            (
                "solder_mask_margin",
                "solder_mask_margin",
                length("solder_mask_margin", self.solder_mask_nm),
            ),
            (
                "solder_paste_margin",
                "solder_paste_margin",
                length("solder_paste_margin", self.solder_paste_nm),
            ),
            (
                "solder_paste_margin_ratio",
                "solder_paste_ratio",
                self.solder_paste_ratio
                    .map(|ratio| ratio_clause("solder_paste_margin_ratio", ratio)),
            ),
        ]
    }

    /// Refuse a zero KiCad would drop from a footprint of `format` (its
    /// `(version …)`), naming its argument.
    pub(crate) fn refuse_dropped_zero(
        &self,
        format: Option<f64>,
        at: impl Fn(&str) -> String,
    ) -> Result<(), CallToolResult> {
        if format.is_some_and(|format| format >= ZERO_MARGIN_FORMAT) {
            return Ok(());
        }
        let zero = [
            (self.solder_mask_nm == Some(0), "solder_mask_margin"),
            (self.solder_paste_nm == Some(0), "solder_paste_margin"),
            (self.solder_paste_ratio == Some(0.0), "solder_paste_ratio"),
        ]
        .into_iter()
        .find_map(|(zero, field)| zero.then_some(field));
        match zero {
            None => Ok(()),
            Some(field) => Err(invalid_arg(
                &at(field),
                "KiCad reads zero in this footprint's file format as no override and drops it. \
                 To override with zero, save the footprint with KiCad 10 \
                 (kicad-cli fp upgrade) and set it with edit_footprint_pad",
            )),
        }
    }
}

impl Drill {
    /// The clause as KiCad 10 writes it: one number for a round hole and for
    /// an oval hole of one size, and no zero offset.
    pub(crate) fn clause(&self) -> String {
        let mm = |nm: i64| fmt_mm(nm_to_mm(nm));
        let hole = match self.hole {
            None => String::new(),
            Some(Hole::Round { diameter_nm }) => format!(" {}", mm(diameter_nm)),
            Some(Hole::Oval {
                width_nm,
                height_nm,
            }) if width_nm == height_nm => format!(" oval {}", mm(width_nm)),
            Some(Hole::Oval {
                width_nm,
                height_nm,
            }) => format!(" oval {} {}", mm(width_nm), mm(height_nm)),
        };
        let offset = match self.offset_nm {
            None | Some((0, 0)) => String::new(),
            Some((x, y)) => format!(" (offset {} {})", mm(x), mm(y)),
        };
        format!("(drill{hole}{offset})")
    }

    /// The drill in the object form the tools accept.
    pub(crate) fn to_json(self) -> Value {
        let mut drill = match self.hole {
            None => json!({}),
            Some(Hole::Round { diameter_nm }) => {
                json!({ "shape": "circle", "diameter": nm_to_mm(diameter_nm) })
            }
            Some(Hole::Oval {
                width_nm,
                height_nm,
            }) => {
                json!({ "shape": "oval", "width": nm_to_mm(width_nm), "height": nm_to_mm(height_nm) })
            }
        };
        if let Some((x, y)) = self.offset_nm {
            drill["offset"] = json!({ "x": nm_to_mm(x), "y": nm_to_mm(y) });
        }
        drill
    }
}

impl PadKind {
    /// KiCad drops the hole of any other pad type on load.
    pub(crate) fn has_hole(self) -> bool {
        matches!(self, Self::ThruHole | Self::NpThruHole)
    }
}

impl PadSpec {
    /// The axes (`width`, `height`) on which an oval hole is larger than the
    /// pad.
    pub(crate) fn oval_hole_overflow(&self) -> Vec<&'static str> {
        let Some(Hole::Oval {
            width_nm,
            height_nm,
        }) = self.drill.and_then(|drill| drill.hole)
        else {
            return Vec::new();
        };
        [
            ("width", width_nm > self.size_nm.0),
            ("height", height_nm > self.size_nm.1),
        ]
        .into_iter()
        .filter_map(|(axis, larger)| larger.then_some(axis))
        .collect()
    }

    /// Parse one `create_footprint` pad. `path` (`pads[3]`) prefixes the
    /// field each refusal names.
    pub(crate) fn from_args(pad: &Value, path: &str) -> Result<Self, CallToolResult> {
        if !pad.is_object() {
            return Err(invalid_arg(path, "must be an object"));
        }
        let at = |key: &str| format!("{path}.{key}");
        let text = |key: &str| {
            pad[key]
                .as_str()
                .ok_or_else(|| invalid_arg(&at(key), "missing or not a string"))
        };
        let keyword = |key: &str, allowed: &[&str]| {
            let value = text(key)?;
            if !allowed.contains(&value) {
                return Err(invalid_arg(
                    &at(key),
                    &format!("expected one of {}", allowed.join(", ")),
                ));
            }
            Ok(value)
        };
        let number = text("number")?.to_string();
        let kind = keyword("type", AUTHORED_KINDS)?;
        let kind = by_token(super::PAD_KINDS, kind)
            .ok_or_else(|| invalid_arg(&at("type"), "is not a KiCad pad type"))?;
        let shape = keyword("shape", AUTHORED_SHAPES)?;
        let position = PadAt {
            x_nm: length_arg(&pad["x"], &at("x"))?,
            y_nm: length_arg(&pad["y"], &at("y"))?,
            rotation_deg: match &pad["rotation"] {
                Value::Null => 0.0,
                rotation => rotation
                    .as_f64()
                    .map(round6)
                    .ok_or_else(|| invalid_arg(&at("rotation"), "must be a number"))?,
            },
        };
        let size_nm = (
            dimension_arg(&pad["width"], &at("width"))?,
            dimension_arg(&pad["height"], &at("height"))?,
        );
        let layers = layers_arg(&pad["layers"], &at("layers"), kind)?;
        let shape = shape_args(pad, shape, at)?;
        let margin = |key: &str| {
            let value = pad.get(key);
            value.map(|value| length_arg(value, &at(key))).transpose()
        };
        let margins = PadMargins {
            solder_mask_nm: margin("solder_mask_margin")?,
            solder_paste_nm: margin("solder_paste_margin")?,
            solder_paste_ratio: pad
                .get("solder_paste_ratio")
                .map(|value| paste_ratio_arg(value, &at("solder_paste_ratio")))
                .transpose()?,
        };
        margins.refuse_dropped_zero(None, at)?;
        let spec = Self {
            number,
            kind,
            shape,
            at: position,
            size_nm,
            layers,
            drill: created_drill(pad.get("drill"), &at("drill"), kind)?,
            fab_property: pad
                .get("fab_property")
                .map(|value| fab_property_arg(value, &at("fab_property")))
                .transpose()?,
            remove_unused_layers: false,
            margins,
            zone_connect: PadZoneConnect::Inherited,
        };
        if let Some(axis) = spec.oval_hole_overflow().first() {
            return Err(invalid_arg(
                &at(&format!("drill.{axis}")),
                &format!("the oval hole is larger than the pad's {axis}"),
            ));
        }
        Ok(spec)
    }

    /// A new pad's text, its clauses in KiCad's child order. It writes what
    /// `from_args` can produce; `create_footprint` reads the result back
    /// against this spec, so a clause missing here refuses the write.
    pub(crate) fn to_sexp(&self) -> String {
        let mm = |nm: i64| fmt_mm(nm_to_mm(nm));
        let rotation = match self.at.rotation_deg {
            0.0 => String::new(),
            degrees => format!(" {}", fmt_mm(degrees)),
        };
        let layers: Vec<_> = self.layers.iter().map(|layer| quoted(layer)).collect();
        let (round_ratio, chamfer) = self.shape.corner_cuts();
        let clauses = [
            Some(format!(
                "(at {} {}{rotation})",
                mm(self.at.x_nm),
                mm(self.at.y_nm)
            )),
            Some(format!(
                "(size {} {})",
                mm(self.size_nm.0),
                mm(self.size_nm.1)
            )),
            self.drill.map(|drill| drill.clause()),
            self.fab_property.map(PadFabProperty::clause),
            Some(format!("(layers {})", layers.join(" "))),
            round_ratio.map(|ratio| ratio_clause("roundrect_rratio", ratio)),
            chamfer
                .and_then(|chamfer| chamfer.ratio)
                .map(|ratio| ratio_clause("chamfer_ratio", ratio)),
            chamfer.map(Chamfer::corners_clause),
        ]
        .into_iter()
        .chain(self.margins.clauses().map(|(_, _, clause)| clause));
        format!(
            "(pad {} {} {} {})",
            quoted(&self.number),
            self.kind.token(),
            self.shape.token(),
            clauses.flatten().collect::<Vec<_>>().join(" ")
        )
    }
}

fn created_drill(
    value: Option<&Value>,
    field: &str,
    kind: PadKind,
) -> Result<Option<Drill>, CallToolResult> {
    let Some(value) = value else {
        return Ok(None);
    };
    let drill = DrillArg::parse(value, field)?;
    if !kind.has_hole() {
        return Err(invalid_arg(
            field,
            &format!(
                "an {} pad has no hole, and KiCad drops a drill from it",
                kind.token()
            ),
        ));
    }
    let offset_nm = match drill {
        DrillArg::Shaped {
            offset: OffsetArg::Set(offset),
            ..
        } => Some(offset),
        DrillArg::Shaped {
            offset: OffsetArg::Clear,
            ..
        } if value["offset"].is_null() => {
            return Err(invalid_arg(
                &format!("{field}.offset"),
                "must be an object {x, y}; a new pad has no offset to remove",
            ))
        }
        _ => None,
    };
    Ok(Some(Drill {
        hole: Some(drill.hole()),
        offset_nm,
    }))
}

fn layers_arg(value: &Value, field: &str, kind: PadKind) -> Result<Vec<String>, CallToolResult> {
    if value.is_null() {
        let defaults: &[&str] = match kind {
            PadKind::Smd => &["F.Cu", "F.Paste", "F.Mask"],
            _ => &["*.Cu", "*.Mask"],
        };
        return Ok(defaults.iter().map(|layer| layer.to_string()).collect());
    }
    let layers = value
        .as_array()
        .ok_or_else(|| invalid_arg(field, "must be an array of layer names"))?;
    if layers.is_empty() {
        return Err(invalid_arg(field, "pad layers must not be empty"));
    }
    layers
        .iter()
        .enumerate()
        .map(|(position, layer)| {
            let field = format!("{field}[{position}]");
            let layer = layer
                .as_str()
                .ok_or_else(|| invalid_arg(&field, "pad layers must contain strings"))?;
            if !AUTHORED_LAYERS.contains(&layer) {
                return Err(invalid_arg(&field, &format!("invalid pad layer: {layer}")));
            }
            Ok(layer.to_string())
        })
        .collect()
}

/// A new pad's shape, one of `AUTHORED_SHAPES`, with its corner arguments.
fn shape_args(
    pad: &Value,
    shape: &str,
    at: impl Fn(&str) -> String,
) -> Result<PadShape, CallToolResult> {
    let round_ratio = Some(&pad["roundrect_rratio"])
        .filter(|value| !value.is_null())
        .map(|value| round_ratio_arg(value, &at("roundrect_rratio")))
        .transpose()?;
    let chamfer = pad
        .get("chamfer")
        .map(|value| chamfer_arg(value, &at("chamfer")))
        .transpose()?;
    Ok(match (shape, chamfer) {
        ("chamfered_rect", None) => {
            return Err(invalid_arg(
                &at("chamfer"),
                "a chamfered_rect pad needs {ratio, corners}",
            ))
        }
        ("chamfered_rect", chamfer) => PadShape::RoundRect {
            // KiCad reads an absent ratio as 0.25.
            round_ratio: Some(round_ratio.unwrap_or(0.0)),
            chamfer,
        },
        (other, Some(_)) => {
            return Err(invalid_arg(
                &at("chamfer"),
                &format!("a {other} pad has no chamfer; use shape chamfered_rect"),
            ))
        }
        ("roundrect", None) => PadShape::RoundRect {
            round_ratio,
            chamfer: None,
        },
        (other, None) if round_ratio.is_some() => {
            return Err(invalid_arg(
                &at("roundrect_rratio"),
                &format!(
                    "a {other} pad has no corner ratio, and KiCad drops it; use shape roundrect"
                ),
            ))
        }
        ("circle", None) => PadShape::Circle,
        ("rect", None) => PadShape::Rect,
        (_, None) => PadShape::Oval,
    })
}
