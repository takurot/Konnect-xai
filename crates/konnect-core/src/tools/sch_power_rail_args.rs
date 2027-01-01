//! The arguments of `batch_add_power_symbol`, parsed before the file is read.

use super::rail_name;
use crate::mcp::protocol::CallToolResult;
use crate::tools::invalid_arg;
use crate::tools::sch_hier_labels_args::{required_text, ItemError, Refusal};
use crate::tools::sch_route_safety::allow_join;
use crate::tools::sch_values::check_schematic_coord;
use konnect_sexp::geometry::round6;
use serde_json::{json, Value};

pub(super) const ITEM_KEYS: [&str; 2] = ["reference", "pin_number"];
pub(super) const DEFAULT_MAX_GAP: f64 = 10.16;
pub(super) const DEFAULT_STUB_LENGTH: f64 = 2.54;
/// The schematic grid, in mm.
pub(super) const GRID: f64 = 1.27;

/// One item of `pins`.
pub(super) struct RailPin {
    pub(super) index: usize,
    pub(super) reference: String,
    pub(super) pin_number: String,
}

impl RailPin {
    fn parse(index: usize, value: &Value) -> Result<Self, ItemError> {
        let at = format!("pins[{index}]");
        let Value::Object(item) = value else {
            return Err((at, "must be an object".to_owned()));
        };
        if let Some(key) = item.keys().find(|key| !ITEM_KEYS.contains(&key.as_str())) {
            return Err((
                format!("{at}.{key}"),
                format!("unknown key '{key}'; accepted: {}", ITEM_KEYS.join(", ")),
            ));
        }
        let text = |key: &str| required_text(item.get(key), &format!("{at}.{key}"));
        Ok(Self {
            index,
            reference: text("reference")?,
            pin_number: text("pin_number")?,
        })
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "reference": self.reference,
            "pin_number": self.pin_number,
        })
    }
}

/// Which pins share a bar, and how far it is from them, in mm.
pub(super) struct Spacing {
    /// The largest gap between neighbours in one row, inclusive.
    pub(super) max_gap: f64,
    /// From a pin to the bar.
    pub(super) stub_length: f64,
}

impl Spacing {
    fn parse(args: &Value) -> Result<Self, CallToolResult> {
        Ok(Self {
            max_gap: max_gap(args)?,
            stub_length: stub_length(args)?,
        })
    }
}

fn max_gap(args: &Value) -> Result<f64, CallToolResult> {
    match args.get("max_gap") {
        None => Ok(DEFAULT_MAX_GAP),
        Some(value) => value
            .as_f64()
            .filter(|gap| *gap >= 0.0)
            .ok_or_else(|| invalid_arg("max_gap", "must be a number of 0 or more")),
    }
}

/// A whole number of grid steps, so that pins on the grid get a bar on it.
fn stub_length(args: &Value) -> Result<f64, CallToolResult> {
    let Some(value) = args.get("stub_length") else {
        return Ok(DEFAULT_STUB_LENGTH);
    };
    let length = value.as_f64().and_then(|length| {
        let steps = (length / GRID).round();
        let on_grid = round6(steps * GRID);
        (steps >= 1.0 && (length - on_grid).abs() < 1e-6).then_some(on_grid)
    });
    let Some(length) = length else {
        return Err(invalid_arg(
            "stub_length",
            &format!("must be a multiple of {GRID} greater than 0"),
        ));
    };
    check_schematic_coord(length, "stub_length")
}

/// A parsed, validated call.
pub(crate) struct RailRequest {
    pub(super) power_net: String,
    pub(super) pins: Vec<RailPin>,
    pub(super) spacing: Spacing,
    pub(super) allow_join: bool,
}

impl RailRequest {
    pub(crate) fn parse(args: &Value) -> Result<Self, Refusal> {
        let power_net = rail_name(args)?;
        let allow_join = allow_join(args)?;
        let spacing = Spacing::parse(args)?;
        let items = match args.get("pins") {
            Some(Value::Array(items)) if !items.is_empty() => items,
            _ => {
                return Err(invalid_arg(
                    "pins",
                    "required: a non-empty array of {reference, pin_number} items",
                )
                .into())
            }
        };
        let mut pins = Vec::new();
        let mut errors = Vec::new();
        for (index, item) in items.iter().enumerate() {
            match RailPin::parse(index, item) {
                Ok(pin) => pins.push(pin),
                Err(error) => errors.push((index, error)),
            }
        }
        match Refusal::malformed(&errors, items.len()) {
            Some(refusal) => Err(refusal),
            None => Ok(Self {
                power_net,
                pins,
                spacing,
                allow_join,
            }),
        }
    }
}
