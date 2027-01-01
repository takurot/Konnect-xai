//! One model of a footprint's user text (`fp_text user`), shared by
//! `create_footprint`, `set_footprint_graphics` and `get_footprint_info`.
//! What KiCad 10.0.8 keeps of each clause:
//! `docs/plans/issue-30-library-authoring.md` (KiCad tokens).

use crate::mcp::protocol::CallToolResult;
use crate::tools::footprint_fields::{MAX_STROKE_RATIO, TEXT_MAX_MM, TEXT_MIN_MM};
use crate::tools::{checked_board_mm, invalid_arg};
use konnect_schematic_editor::types::fmt_f64;
use konnect_sexp::geometry::round6;
use konnect_sexp::SexpNode;
use serde_json::{json, Map, Value};

const DEFAULT_HEIGHT_MM: f64 = 1.0;
const DEFAULT_STROKE_RATIO: f64 = 0.15;

const KEYS: &[&str] = &[
    "text",
    "at",
    "rotation",
    "height_mm",
    "width_mm",
    "thickness_mm",
    "knockout",
];

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FootprintText {
    text: String,
    at: (f64, f64),
    /// Degrees in [0, 360), as KiCad saves it.
    rotation: f64,
    layer: String,
    height: Option<f64>,
    width: Option<f64>,
    thickness: Option<f64>,
    knockout: bool,
    mirrored: bool,
    hidden: bool,
}

/// The arguments of one text, without its layer.
pub(super) fn properties() -> Map<String, Value> {
    let size = |description: String| {
        json!({
            "type": "number", "minimum": TEXT_MIN_MM, "maximum": TEXT_MAX_MM,
            "description": description
        })
    };
    Map::from_iter([
        (
            "text".to_string(),
            json!({
                "type": "string", "minLength": 1,
                "description": "May hold line breaks and KiCad variables such as ${REFERENCE}; no other control characters"
            }),
        ),
        ("at".to_string(), super::footprint_graphics::point_schema()),
        (
            "rotation".to_string(),
            json!({ "type": "number", "default": 0, "description": "Degrees" }),
        ),
        (
            "height_mm".to_string(),
            size(format!("Character height (default {DEFAULT_HEIGHT_MM})")),
        ),
        (
            "width_mm".to_string(),
            size("Character width (default height_mm)".to_string()),
        ),
        (
            "thickness_mm".to_string(),
            json!({
                "type": "number", "exclusiveMinimum": 0,
                "description": format!("Stroke width, at most {MAX_STROKE_RATIO} of the smaller of height and width (default {DEFAULT_STROKE_RATIO} of it)")
            }),
        ),
        (
            "knockout".to_string(),
            json!({
                "type": "boolean", "default": false,
                "description": "Cut the text out of a filled box"
            }),
        ),
    ])
}

/// The `texts` argument of `create_footprint`.
pub(super) fn texts_schema() -> Value {
    let mut properties = properties();
    properties.insert(
        "layer".to_string(),
        json!({ "type": "string", "description": "Canonical KiCad layer name, such as F.SilkS" }),
    );
    json!({
        "type": "array",
        "description": "User text to draw besides the reference and value. Text on a B.* layer is written mirrored, so it reads from the back. There is no hidden text: KiCad 10 turns it into a custom field.",
        "items": {
            "type": "object",
            "properties": properties,
            "required": ["text", "at", "layer"],
            "additionalProperties": false
        }
    })
}

/// Parse the `texts` argument of `create_footprint`.
pub(super) fn texts_arg(args: &Value) -> Result<Vec<FootprintText>, CallToolResult> {
    let Some(value) = args.get("texts") else {
        return Ok(Vec::new());
    };
    let texts = value
        .as_array()
        .ok_or_else(|| invalid_arg("texts", "must be an array"))?;
    texts
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let field = format!("texts[{index}]");
            let layer = text.get("layer").and_then(Value::as_str);
            let layer = layer
                .filter(|layer| konnect_sexp::layers::is_canonical_name(layer))
                .filter(|_| text.is_object());
            match layer {
                Some(layer) => FootprintText::from_args(text, &field, layer, &["layer"]),
                None if text.is_object() => Err(invalid_arg(
                    &format!("{field}.layer"),
                    "must be a canonical KiCad layer",
                )),
                None => Err(invalid_arg(&field, "must be an object")),
            }
        })
        .collect()
}

impl FootprintText {
    /// Read one text argument. `other_keys` are the keys the caller reads.
    pub(super) fn from_args(
        args: &Value,
        field: &str,
        layer: &str,
        other_keys: &[&str],
    ) -> Result<Self, CallToolResult> {
        let refuse = |key: &str, reason: &str| Err(invalid_arg(&format!("{field}.{key}"), reason));
        let Some(object) = args.as_object() else {
            return Err(invalid_arg(field, "must be an object"));
        };
        if let Some(key) = object
            .keys()
            .find(|key| !KEYS.contains(&key.as_str()) && !other_keys.contains(&key.as_str()))
        {
            return refuse(
                key,
                match key.as_str() {
                    "hide" => "KiCad 10 turns hidden footprint text into a custom field",
                    "layer" => "comes from selector.layer",
                    _ => "is not a text argument",
                },
            );
        }
        let number = |key: &str| match object.get(key) {
            None => Ok(None),
            Some(value) => match value.as_f64().filter(|number| number.is_finite()) {
                Some(number) => Ok(Some(round6(number))),
                None => Err(invalid_arg(&format!("{field}.{key}"), "must be a number")),
            },
        };
        let size = |key: &str, default: f64| match number(key)?.unwrap_or(default) {
            size if (TEXT_MIN_MM..=TEXT_MAX_MM).contains(&size) => Ok(size),
            _ => Err(invalid_arg(
                &format!("{field}.{key}"),
                &format!("must be between {TEXT_MIN_MM} and {TEXT_MAX_MM} mm, KiCad's text limits"),
            )),
        };
        let coordinate = |key: &str| {
            let name = format!("{field}.at.{key}");
            match args["at"][key].as_f64() {
                Some(value) => checked_board_mm(value, &name),
                None => Err(invalid_arg(&name, "must be a number")),
            }
        };

        let text = match object.get("text").and_then(Value::as_str) {
            Some(text) if text.trim().is_empty() => return refuse("text", "must not be blank"),
            Some(text) => text,
            None => return refuse("text", "must be a string"),
        };
        if let Some(bad) = text.chars().find(|c| c.is_control() && *c != '\n') {
            return refuse(
                "text",
                &format!(
                    "must not contain control characters other than line breaks (found U+{:04X})",
                    bad as u32
                ),
            );
        }
        if !args["at"].is_object() {
            return refuse("at", "must be an object with x and y");
        }
        let at = (coordinate("x")?, coordinate("y")?);
        let rotation = number("rotation")?.unwrap_or(0.0);
        let height = size("height_mm", DEFAULT_HEIGHT_MM)?;
        let width = size("width_mm", height)?;
        let smaller = height.min(width);
        let widest = smaller * MAX_STROKE_RATIO;
        let thickness = match number("thickness_mm")? {
            None => round6(smaller * DEFAULT_STROKE_RATIO),
            Some(thickness) if thickness > 0.0 && thickness <= widest => thickness,
            Some(_) => {
                return refuse(
                    "thickness_mm",
                    &format!(
                    "must be above 0 and at most {widest} mm, the widest KiCad draws at this size"
                ),
                )
            }
        };
        let knockout = match object.get("knockout") {
            None => false,
            Some(Value::Bool(knockout)) => *knockout,
            Some(_) => return refuse("knockout", "must be a boolean"),
        };
        Ok(Self {
            text: text.to_string(),
            at,
            rotation: round6(rotation.rem_euclid(360.0)),
            layer: layer.to_string(),
            height: Some(height),
            width: Some(width),
            thickness: Some(thickness),
            knockout,
            mirrored: layer.starts_with("B."),
            hidden: false,
        })
    }

    pub(super) fn to_sexp(&self) -> String {
        let size = |size: Option<f64>| fmt_f64(size.unwrap_or(DEFAULT_HEIGHT_MM));
        let thickness = self.thickness.map_or(String::new(), |thickness| {
            format!(" (thickness {})", fmt_f64(thickness))
        });
        format!(
            "(fp_text user {} (at {} {} {}) (layer {}{}) (effects (font (size {} {}){thickness}){}))",
            konnect_sexp::quoted(&self.text),
            fmt_f64(self.at.0),
            fmt_f64(self.at.1),
            fmt_f64(self.rotation),
            konnect_sexp::quoted(&self.layer),
            if self.knockout { " knockout" } else { "" },
            size(self.height),
            size(self.width),
            if self.mirrored { " (justify mirror)" } else { "" },
        )
    }

    /// Read a saved text, or name the clause that cannot be read.
    fn from_sexp(node: &SexpNode) -> Result<Self, &'static str> {
        let content = node.get(2).and_then(SexpNode::as_str).ok_or("content")?;
        let at = node.find("at").ok_or("at")?;
        let finite = |clause: &SexpNode, index, name| {
            let number = clause.get_f64(index).filter(|n| n.is_finite());
            number.ok_or(name)
        };
        let layer = node.find("layer").ok_or("layer")?;
        let effects = node.find("effects");
        let font = effects.and_then(|effects| effects.find("font"));
        let optional = |name, index| {
            let clause = font.and_then(|font| font.find(name));
            clause.map(|clause| finite(clause, index, name)).transpose()
        };
        // Skips the keyword, the kind and the content, which may read "hide".
        let atom = |node: Option<&SexpNode>, skip: usize, word: &str| {
            node.and_then(SexpNode::children)
                .is_some_and(|items| items.iter().skip(skip).any(|i| i.as_str() == Some(word)))
        };
        Ok(Self {
            text: content.to_string(),
            at: (finite(at, 1, "at")?, finite(at, 2, "at")?),
            rotation: match at.get(3).map(SexpNode::as_str) {
                None | Some(Some("unlocked")) => 0.0,
                Some(_) => finite(at, 3, "at")?,
            },
            layer: layer
                .get(1)
                .and_then(SexpNode::as_str)
                .ok_or("layer")?
                .to_string(),
            height: optional("size", 1)?,
            width: optional("size", 2)?,
            thickness: optional("thickness", 1)?,
            knockout: atom(Some(layer), 2, "knockout"),
            mirrored: atom(effects.and_then(|e| e.find("justify")), 1, "mirror"),
            hidden: node.find_str("hide") == Some("yes")
                || atom(Some(node), 3, "hide")
                || atom(effects, 1, "hide")
                || effects.and_then(|e| e.find_str("hide")) == Some("yes"),
        })
    }

    fn to_json(&self, item_id: Option<&str>) -> Value {
        json!({
            "type": "text",
            "text": self.text,
            "at": { "x": self.at.0, "y": self.at.1 },
            "rotation": self.rotation,
            "layer": self.layer,
            "height_mm": self.height,
            "width_mm": self.width,
            "thickness_mm": self.thickness,
            "knockout": self.knockout,
            "mirrored": self.mirrored,
            "hidden": self.hidden,
            "item_id": item_id,
        })
    }
}

/// Whether a footprint child is user text, rather than the reference or value.
pub(super) fn is_user_text(node: &SexpNode) -> bool {
    node.head() == Some("fp_text") && node.get(1).and_then(SexpNode::as_str) == Some("user")
}

fn user_texts(footprint: &SexpNode) -> impl Iterator<Item = &SexpNode> {
    let items = footprint.children().unwrap_or(&[]);
    items.iter().filter(|item| is_user_text(item))
}

pub(super) fn user_text_count(footprint: &SexpNode) -> usize {
    user_texts(footprint).count()
}

/// The user texts of a footprint, as `get_footprint_info` reports them.
pub(super) fn inspect_texts(
    footprint: &SexpNode,
    layer: Option<&str>,
) -> Result<Vec<Value>, CallToolResult> {
    user_texts(footprint)
        .filter(|node| layer.is_none() || node.find_str("layer") == layer)
        .map(|node| {
            let item_id = node.find_str("uuid").or_else(|| node.find_str("tstamp"));
            match FootprintText::from_sexp(node) {
                Ok(text) => Ok(text.to_json(item_id)),
                Err(clause) => Err(invalid_arg(
                    "footprint_path",
                    &format!("a user text has no readable {clause}"),
                )),
            }
        })
        .collect()
}

/// The index of the first planned text the written footprint does not hold,
/// in the order planned.
pub(super) fn first_missing<'a>(
    footprint: &SexpNode,
    planned: impl IntoIterator<Item = &'a FootprintText>,
) -> Option<usize> {
    let mut written = user_texts(footprint).filter_map(|node| FootprintText::from_sexp(node).ok());
    planned
        .into_iter()
        .position(|text| !written.any(|read| read == *text))
}
