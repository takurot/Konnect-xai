//! Keepouts of a footprint: the rule areas `create_footprint` writes as
//! `(zone … (keepout …))`. What KiCad 10.0.8 keeps and enforces of each clause:
//! `docs/plans/issue-30-library-authoring.md` (KiCad tokens).

use crate::mcp::protocol::CallToolResult;
use crate::tools::{checked_board_mm, invalid_arg};
use konnect_sexp::geometry::fmt_mm;
use konnect_sexp::layers::{is_canonical_name, is_copper_name};
use konnect_sexp::SexpNode;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const KEYS: &[&str] = &["layers", "points", "disallow"];
const ALL_COPPER: &str = "*.Cu";
const INNER_COPPER_LAYERS: u32 = 30;
const NM_PER_MM: f64 = 1_000_000.0;

/// What a keepout can forbid: KiCad's token, and the word the tool takes.
/// In the order KiCad writes them.
const RESTRICTIONS: [(&str, &str); 5] = [
    ("tracks", "tracks"),
    ("vias", "vias"),
    ("pads", "pads"),
    ("copperpour", "copper_pour"),
    ("footprints", "footprints"),
];
const FOOTPRINTS: &str = "footprints";

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FootprintKeepout {
    /// Full names, in KiCad's order.
    layers: Vec<String>,
    /// KiCad's tokens of what is not allowed.
    disallowed: BTreeSet<&'static str>,
    outline: Vec<(f64, f64)>,
}

/// The `keepouts` argument of `create_footprint`.
pub(super) fn keepouts_schema() -> Value {
    json!({
        "type": "array",
        "description": "Keepouts (rule areas), such as the clear area round an antenna. KiCad's DRC enforces them wherever the footprint is placed, on the footprint's own pads too. Place such a footprint on a closed board: live placement refuses it.",
        "items": {
            "type": "object",
            "properties": {
                "layers": {
                    "type": "array",
                    "description": "Copper layers to keep clear, such as F.Cu. '*.Cu' is every copper layer, whatever the board has; KiCad reports lib_footprint_mismatch on a board without an inner layer named here",
                    "minItems": 1,
                    "items": { "type": "string" }
                },
                "points": {
                    "type": "array",
                    "description": "Corners in mm, relative to the footprint origin, of a polygon that does not cross or touch itself",
                    "minItems": 3,
                    "items": super::footprint_graphics::point_schema()
                },
                "disallow": {
                    "type": "array",
                    "description": "What must stay out. 'footprints' needs F.Cu or B.Cu in 'layers': KiCad checks it only against footprints on those sides",
                    "minItems": 1,
                    "items": { "type": "string", "enum": RESTRICTIONS.map(|(_, word)| word) }
                }
            },
            "required": KEYS,
            "additionalProperties": false
        }
    })
}

/// Parse the `keepouts` argument of `create_footprint`.
pub(super) fn keepouts_arg(args: &Value) -> Result<Vec<FootprintKeepout>, CallToolResult> {
    let Some(value) = args.get("keepouts") else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(|| invalid_arg("keepouts", "must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, keepout)| FootprintKeepout::from_args(keepout, &format!("keepouts[{index}]")))
        .collect()
}

impl FootprintKeepout {
    fn from_args(args: &Value, field: &str) -> Result<Self, CallToolResult> {
        let Some(object) = args.as_object() else {
            return Err(invalid_arg(field, "must be an object"));
        };
        if let Some(key) = object.keys().find(|key| !KEYS.contains(&key.as_str())) {
            return Err(invalid_arg(
                &format!("{field}.{key}"),
                "is not a keepout argument",
            ));
        }
        let layers = layers_arg(args, &format!("{field}.layers"))?;
        let disallowed = disallow_arg(args, &format!("{field}.disallow"))?;
        let outer = |layer: &String| layer == "F.Cu" || layer == "B.Cu";
        if disallowed.contains(FOOTPRINTS) && !layers.iter().any(outer) {
            return Err(invalid_arg(
                &format!("{field}.disallow"),
                "'footprints' needs F.Cu or B.Cu in layers; KiCad never checks it on inner layers",
            ));
        }
        Ok(Self {
            layers,
            disallowed,
            outline: outline_arg(args, &format!("{field}.points"))?,
        })
    }

    pub(super) fn to_sexp(&self) -> String {
        let layers: Vec<_> = self
            .layers
            .iter()
            .map(|layer| konnect_sexp::quoted(layer))
            .collect();
        let rules = RESTRICTIONS.map(|(token, _)| {
            let not = if self.disallowed.contains(token) {
                "not_"
            } else {
                ""
            };
            format!("({token} {not}allowed)")
        });
        let points: Vec<_> = self
            .outline
            .iter()
            .map(|(x, y)| format!("(xy {} {})", fmt_mm(*x), fmt_mm(*y)))
            .collect();
        format!(
            "(zone ({} {}) (hatch full 0.508) (connect_pads (clearance 0)) \
             (min_thickness 0.254) (keepout {}) (placement (enabled no) (sheetname \"\")) \
             (fill (thermal_gap 0.508) (thermal_bridge_width 0.508) (island_removal_mode 0)) \
             (polygon (pts {})))",
            if layers.len() == 1 { "layer" } else { "layers" },
            layers.join(" "),
            rules.join(" "),
            points.join(" "),
        )
    }

    fn from_sexp(zone: &SexpNode) -> Option<Self> {
        let layers = zone.find("layers").or_else(|| zone.find("layer"))?;
        let rules = zone.find("keepout")?;
        let points = zone.find("polygon")?.find("pts")?;
        Some(Self {
            layers: values(layers)
                .iter()
                .map(|layer| layer.as_str().map(str::to_string))
                .collect::<Option<_>>()?,
            disallowed: RESTRICTIONS
                .into_iter()
                .filter(|(token, _)| rules.find_str(token) == Some("not_allowed"))
                .map(|(token, _)| token)
                .collect(),
            outline: values(points)
                .iter()
                .map(|point| Some((point.get_f64(1)?, point.get_f64(2)?)))
                .collect::<Option<_>>()?,
        })
    }
}

/// The items of a list after its keyword.
fn values(node: &SexpNode) -> &[SexpNode] {
    node.children()
        .and_then(|items| items.get(1..))
        .unwrap_or(&[])
}

/// The words of a list argument that must hold at least one.
fn words<'a>(args: &'a Value, key: &str, field: &str) -> Result<Vec<&'a str>, CallToolResult> {
    let items = args[key]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| invalid_arg(field, "must be an array of one or more names"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_str()
                .ok_or_else(|| invalid_arg(&format!("{field}[{index}]"), "must be a string"))
        })
        .collect()
}

fn layers_arg(args: &Value, field: &str) -> Result<Vec<String>, CallToolResult> {
    let names = words(args, "layers", field)?;
    let copper = |name: &str| is_canonical_name(name) && is_copper_name(name);
    if let Some(index) = names
        .iter()
        .position(|name| *name != ALL_COPPER && !copper(name))
    {
        return Err(invalid_arg(
            &format!("{field}[{index}]"),
            "must be a copper layer such as F.Cu or In1.Cu, or '*.Cu' for all of them",
        ));
    }
    let every = names.contains(&ALL_COPPER);
    Ok(["F.Cu".to_string(), "B.Cu".to_string()]
        .into_iter()
        .chain((1..=INNER_COPPER_LAYERS).map(|index| format!("In{index}.Cu")))
        .filter(|layer| every || names.contains(&layer.as_str()))
        .collect())
}

fn disallow_arg(args: &Value, field: &str) -> Result<BTreeSet<&'static str>, CallToolResult> {
    words(args, "disallow", field)?
        .into_iter()
        .enumerate()
        .map(|(index, given)| {
            let known = RESTRICTIONS.into_iter().find(|(_, word)| *word == given);
            known.map(|(token, _)| token).ok_or_else(|| {
                let words = RESTRICTIONS.map(|(_, word)| word).join(", ");
                invalid_arg(
                    &format!("{field}[{index}]"),
                    &format!("must be one of {words}"),
                )
            })
        })
        .collect()
}

/// The outline as KiCad stores it: whole nanometres, no repeated corner.
fn outline_arg(args: &Value, field: &str) -> Result<Vec<(f64, f64)>, CallToolResult> {
    let points = args["points"]
        .as_array()
        .ok_or_else(|| invalid_arg(field, "must be an array of {x, y} points"))?;
    let mut outline = points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            let coordinate = |axis: &str| {
                let name = format!("{field}[{index}].{axis}");
                match point.get(axis).and_then(Value::as_f64) {
                    Some(value) => checked_board_mm(value, &name),
                    None => Err(invalid_arg(&name, "must be a number")),
                }
            };
            Ok((coordinate("x")?, coordinate("y")?))
        })
        .collect::<Result<Vec<_>, _>>()?;
    outline.dedup();
    if outline.len() > 1 && outline.first() == outline.last() {
        outline.pop();
    }
    if outline.len() < 3 {
        return Err(invalid_arg(field, "needs at least three different points"));
    }
    // Small whole numbers keep the crossing test exact: nanometres from the
    // first corner.
    let nanometres = |mm: f64| (mm * NM_PER_MM).round();
    let (x0, y0) = (nanometres(outline[0].0), nanometres(outline[0].1));
    let nanometres: Vec<_> = outline
        .iter()
        .map(|&(x, y)| (nanometres(x) - x0, nanometres(y) - y0))
        .collect();
    if !super::pcb_board::is_simple_polygon(&nanometres) {
        return Err(invalid_arg(
            field,
            "the outline must not cross or touch itself, and must enclose an area",
        ));
    }
    Ok(outline)
}

fn keepout_zones(footprint: &SexpNode) -> Vec<&SexpNode> {
    let zones = footprint.find_all("zone").into_iter();
    zones
        .filter(|zone| zone.find("keepout").is_some())
        .collect()
}

pub(super) fn keepout_count(footprint: &SexpNode) -> usize {
    keepout_zones(footprint).len()
}

/// The index of the first planned keepout the written footprint does not hold,
/// in the order planned.
pub(super) fn first_missing(footprint: &SexpNode, planned: &[FootprintKeepout]) -> Option<usize> {
    let zones = keepout_zones(footprint).into_iter();
    let mut written = zones.filter_map(FootprintKeepout::from_sexp);
    planned
        .iter()
        .position(|keepout| !written.any(|read| read == *keepout))
}
