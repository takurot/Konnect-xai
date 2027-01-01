//! Argument parsing for `batch_add_hierarchical_labels`: every item is
//! checked at the boundary, and every malformed item is reported.

use super::sch_label_rename_guard::is_bus_name;
use super::sch_route_safety::allow_join;
use super::sch_values::check_schematic_coord;
use super::{invalid_arg, schematic_rotation_arg};
use crate::mcp::protocol::CallToolResult;
use crate::outcome::{self, ItemFailure};
use serde_json::Value;
use std::path::Path;

pub(crate) const SHAPES: [&str; 5] = ["input", "output", "bidirectional", "tri_state", "passive"];
pub(crate) const DIRECTIONS: [&str; 5] = ["auto", "right", "left", "up", "down"];
pub(crate) const ITEM_KEYS: [&str; 8] = [
    "name",
    "shape",
    "x",
    "y",
    "rotation",
    "reference",
    "pin_number",
    "direction",
];

#[derive(Debug, Clone)]
pub(super) enum Anchor {
    Point {
        x: f64,
        y: f64,
        rotation: f64,
    },
    Pin {
        reference: String,
        pin_number: String,
        direction: &'static str,
    },
}

#[derive(Debug, Clone)]
pub(super) struct Item {
    pub(super) name: String,
    pub(super) shape: &'static str,
    pub(super) anchor: Anchor,
}

/// A parsed, validated call.
pub(crate) struct HierLabelRequest {
    pub(super) items: Vec<Item>,
    pub(super) allow_join: bool,
}

/// A call refused before the file is read.
pub(crate) struct Refusal {
    result: CallToolResult,
    failures: Vec<ItemFailure>,
    requested: usize,
}

impl Refusal {
    pub(super) fn into_result(self, path: &Path) -> CallToolResult {
        if self.failures.is_empty() {
            return self.result;
        }
        outcome::refuse_batch(&self.result, self.failures, self.requested, path)
    }
}

impl Refusal {
    /// The refusal for the malformed items of a list of `requested`, or
    /// `None` when there are none.
    pub(super) fn malformed(errors: &[(usize, ItemError)], requested: usize) -> Option<Self> {
        let (_, (field, reason)) = errors.first()?;
        Some(Self {
            result: invalid_arg(field, reason),
            failures: errors
                .iter()
                .map(|(index, (field, reason))| {
                    ItemFailure::new(*index, outcome::INVALID_ITEM, format!("{field}: {reason}"))
                })
                .collect(),
            requested,
        })
    }
}

impl From<CallToolResult> for Refusal {
    fn from(result: CallToolResult) -> Self {
        Self {
            result,
            failures: Vec::new(),
            requested: 0,
        }
    }
}

/// A malformed item: the field at fault and why.
pub(super) type ItemError = (String, String);

/// The message of an `invalid_arg` result, for an item failure.
fn reason_of(result: &CallToolResult) -> String {
    ItemFailure::from_result(0, result).message
}

fn keyword(
    value: Option<&Value>,
    field: &str,
    set: &[&'static str],
    default: &'static str,
) -> Result<&'static str, ItemError> {
    let Some(value) = value else {
        return Ok(default);
    };
    value
        .as_str()
        .and_then(|text| set.iter().find(|keyword| **keyword == text).copied())
        .ok_or_else(|| {
            (
                field.to_owned(),
                format!("must be one of: {}", set.join(", ")),
            )
        })
}

fn label_name(value: Option<&Value>, field: &str) -> Result<String, ItemError> {
    let refuse = |reason: &str| Err((field.to_owned(), reason.to_owned()));
    let Some(name) = value.and_then(Value::as_str) else {
        return refuse("required: the label text, a string");
    };
    if name.trim().is_empty() {
        return refuse("net name must not be empty");
    }
    if name.chars().any(char::is_control) {
        return refuse("net name must not contain control characters such as newlines or tabs");
    }
    // KiCad keeps the spaces: " A" and "A" export as two nets.
    if name.trim() != name {
        return refuse("leading or trailing whitespace is part of a KiCad name; remove it");
    }
    if is_bus_name(name) {
        return refuse(
            "bus syntax (NAME[0..7], {A B}) is not supported for hierarchical labels here",
        );
    }
    if name.contains("${") {
        return refuse("text variables (${...}) are resolved by KiCad and cannot be checked");
    }
    Ok(name.to_owned())
}

pub(super) fn required_text(value: Option<&Value>, field: &str) -> Result<String, ItemError> {
    match value.and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => Ok(text.to_owned()),
        _ => Err((field.to_owned(), "required: a non-empty string".to_owned())),
    }
}

fn parse_anchor(item: &serde_json::Map<String, Value>, at: &str) -> Result<Anchor, ItemError> {
    let field = |key: &str| format!("{at}.{key}");
    let point = ["x", "y", "rotation"]
        .iter()
        .any(|key| item.contains_key(*key));
    let pin = ["reference", "pin_number", "direction"]
        .iter()
        .any(|key| item.contains_key(*key));
    match (point, pin) {
        (true, true) => Err((
            at.to_owned(),
            "give either x/y (with rotation) or reference/pin_number (with direction), not both"
                .to_owned(),
        )),
        (false, false) => Err((
            at.to_owned(),
            "needs an anchor: x and y, or reference and pin_number".to_owned(),
        )),
        (true, false) => {
            let coord = |key: &str| {
                let value = item
                    .get(key)
                    .and_then(Value::as_f64)
                    .ok_or_else(|| (field(key), "required: a number".to_owned()))?;
                check_schematic_coord(value, &field(key))
                    .map_err(|error| (field(key), reason_of(&error)))
            };
            let (x, y) = (coord("x")?, coord("y")?);
            let rotation =
                schematic_rotation_arg(item.get("rotation"), &field("rotation"), Some(0.0))
                    .map_err(|error| (field("rotation"), reason_of(&error)))?;
            Ok(Anchor::Point { x, y, rotation })
        }
        (false, true) => Ok(Anchor::Pin {
            reference: required_text(item.get("reference"), &field("reference"))?,
            pin_number: required_text(item.get("pin_number"), &field("pin_number"))?,
            direction: keyword(
                item.get("direction"),
                &field("direction"),
                &DIRECTIONS,
                "auto",
            )?,
        }),
    }
}

fn parse_item(index: usize, value: &Value) -> Result<Item, ItemError> {
    let at = format!("labels[{index}]");
    let Value::Object(item) = value else {
        return Err((at, "must be an object".to_owned()));
    };
    if let Some(key) = item.keys().find(|key| !ITEM_KEYS.contains(&key.as_str())) {
        return Err((
            format!("{at}.{key}"),
            format!("unknown key '{key}'; accepted: {}", ITEM_KEYS.join(", ")),
        ));
    }
    Ok(Item {
        name: label_name(item.get("name"), &format!("{at}.name"))?,
        shape: keyword(item.get("shape"), &format!("{at}.shape"), &SHAPES, "input")?,
        anchor: parse_anchor(item, &at)?,
    })
}

impl HierLabelRequest {
    pub(crate) fn parse(args: &Value) -> Result<Self, Refusal> {
        let allow_join = allow_join(args)?;
        let labels = match args.get("labels") {
            Some(Value::Array(labels)) if !labels.is_empty() => labels,
            Some(Value::Array(_)) => return Err(invalid_arg("labels", "must not be empty").into()),
            _ => {
                return Err(
                    invalid_arg("labels", "required: a non-empty array of label items").into(),
                )
            }
        };
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for (index, value) in labels.iter().enumerate() {
            match parse_item(index, value) {
                Ok(item) => items.push(item),
                Err(error) => errors.push((index, error)),
            }
        }
        match Refusal::malformed(&errors, labels.len()) {
            Some(refusal) => Err(refusal),
            None => Ok(Self { items, allow_join }),
        }
    }
}
