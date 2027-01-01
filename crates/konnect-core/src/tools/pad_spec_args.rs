//! The JSON side of the pad model: what `create_footprint` and
//! `edit_footprint_pad` accept for a pad, and the KiCad text written for it.

use super::{by_token, Drill, Hole, PadAt, PadKind, PadMargins, PadShape, PadSpec, PadZoneConnect};
use crate::mcp::protocol::CallToolResult;
use crate::tools::{checked_board_mm, invalid_arg};
use konnect_ipc::builders::{mm_to_nm, nm_to_mm};
use konnect_sexp::geometry::{fmt_mm, round6};
use konnect_sexp::quoted;
use serde_json::{json, Value};

/// Pad types `create_footprint` writes, a subset of `PAD_KINDS`.
pub(crate) const AUTHORED_KINDS: &[&str] = &["smd", "thru_hole", "np_thru_hole"];
/// Pad shapes both tools write, a subset of `PAD_SHAPES`.
pub(crate) const AUTHORED_SHAPES: &[&str] = &["circle", "rect", "oval", "roundrect"];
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
            "roundrect_rratio": {
                "type": "number",
                "minimum": 0,
                "maximum": 0.5,
                "description": "Rounded-rectangle corner radius ratio (0..0.5); roundrect pads only"
            }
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
        let round_ratio = round_ratio_arg(&pad["roundrect_rratio"], &at("roundrect_rratio"))?;
        let shape = match shape {
            "roundrect" => PadShape::RoundRect {
                round_ratio,
                chamfer: None,
            },
            other if round_ratio.is_some() => {
                return Err(invalid_arg(
                    &at("roundrect_rratio"),
                    &format!(
                    "a {other} pad has no corner ratio, and KiCad drops it; use shape roundrect"
                ),
                ))
            }
            "circle" => PadShape::Circle,
            "rect" => PadShape::Rect,
            _ => PadShape::Oval,
        };
        let spec = Self {
            number,
            kind,
            shape,
            at: position,
            size_nm,
            layers,
            drill: created_drill(pad.get("drill"), &at("drill"), kind)?,
            fab_property: None,
            remove_unused_layers: false,
            margins: PadMargins::default(),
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
        let round_ratio = match self.shape {
            PadShape::RoundRect { round_ratio, .. } => round_ratio,
            _ => None,
        };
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
            Some(format!("(layers {})", layers.join(" "))),
            round_ratio.map(|ratio| format!("(roundrect_rratio {ratio})")),
        ];
        format!(
            "(pad {} {} {} {})",
            quoted(&self.number),
            self.kind.token(),
            self.shape.token(),
            clauses.into_iter().flatten().collect::<Vec<_>>().join(" ")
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

fn round_ratio_arg(value: &Value, field: &str) -> Result<Option<f64>, CallToolResult> {
    if value.is_null() {
        return Ok(None);
    }
    let ratio = value
        .as_f64()
        .ok_or_else(|| invalid_arg(field, "must be a number"))?;
    if !(0.0..=0.5).contains(&ratio) {
        return Err(invalid_arg(
            field,
            "roundrect_rratio must be between 0 and 0.5",
        ));
    }
    Ok(Some(ratio))
}
