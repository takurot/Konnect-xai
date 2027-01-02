//! The stackup half of `add_layer` (#178): the entries of a new inner copper
//! pair, written in the same edit as the layer table.
//!
//! Upstream #716 decided against a closed-file stackup writer. This is a narrow
//! exception, not the start of one: it only splits the gap above `B.Cu`, from
//! values the caller gives. KiCad reads a stackup entry that the layer table
//! does not have as a dielectric, without an error, and then loses every
//! thickness in the Gerber job file. So [`entries`] must agree with the layer
//! table before the edit and after it.

use crate::mcp::protocol::CallToolResult;
use crate::tools::{checked_board_mm, invalid_arg, KICAD_BOARD_MAX_MM};
use konnect_sexp::{
    geometry::fmt_mm,
    layers::{copper, Layer},
    parser::{parse_sexp, SexpNode},
    quoted,
    writer::{find_direct_child_blocks_at, SexpEdit},
};
use serde::Serialize;
use serde_json::{json, Map, Value};

const ARG: &str = "stackup";
const DIELECTRIC_TYPES: [&str; 2] = ["core", "prepreg"];
const DIELECTRIC_KEYS: [&str; 5] = [
    "type",
    "thickness_mm",
    "material",
    "epsilon_r",
    "loss_tangent",
];
const PAIR_KEYS: [&str; 2] = ["dielectrics", "copper_thickness_mm"];
/// The relative permittivity of a vacuum.
const MIN_EPSILON_R: f64 = 1.0;
const NM_PER_MM: f64 = 1_000_000.0;

/// The non-copper layers a KiCad stackup lists above and below the copper
/// (`BOARD_STACKUP::BuildDefaultStackupList`), from the top.
const ABOVE_COPPER: [&str; 3] = ["F.SilkS", "F.Paste", "F.Mask"];
const BELOW_COPPER: [&str; 3] = ["B.Mask", "B.Paste", "B.SilkS"];

pub(crate) fn is_technical_stackup_layer(name: &str) -> bool {
    ABOVE_COPPER.contains(&name) || BELOW_COPPER.contains(&name)
}

pub(crate) fn of(board: &SexpNode) -> Option<&SexpNode> {
    board.find("setup")?.find("stackup")
}

// ─── The argument ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
struct Dielectric {
    #[serde(rename = "type")]
    kind: String,
    thickness_mm: f64,
    material: String,
    epsilon_r: f64,
    loss_tangent: f64,
}

/// What the caller says about the gap a new pair splits: its three dielectrics
/// and the two new copper layers between them, from the top.
#[derive(Debug, Clone)]
pub(crate) struct PairStackup {
    dielectrics: [Dielectric; 3],
    copper_mm: [f64; 2],
}

impl PairStackup {
    /// `None` when the argument is absent. Nothing in it has a default.
    pub(crate) fn from_args(args: &Value) -> Result<Option<Self>, CallToolResult> {
        let Some(value) = args.get(ARG) else {
            return Ok(None);
        };
        let given = object(value, ARG, &PAIR_KEYS)?;
        let [a, b, c] = items::<3>(given, "dielectrics", "the three dielectrics, from the top")?;
        let [upper, lower] = items::<2>(
            given,
            "copper_thickness_mm",
            "the thickness of the upper and the lower new copper layer",
        )?;
        Ok(Some(Self {
            dielectrics: [dielectric(a, 0)?, dielectric(b, 1)?, dielectric(c, 2)?],
            copper_mm: [
                thickness(Some(upper), &format!("{ARG}.copper_thickness_mm[0]"))?,
                thickness(Some(lower), &format!("{ARG}.copper_thickness_mm[1]"))?,
            ],
        }))
    }
}

pub(crate) fn schema() -> Value {
    let positive = json!({ "type": "number", "exclusiveMinimum": 0 });
    json!({
        "type": "object",
        "description": "Required for inner copper on a board that defines a stackup, refused otherwise. Nothing has a default.",
        "properties": {
            "dielectrics": {
                "type": "array", "minItems": 3, "maxItems": 3,
                "description": "The dielectrics from the last copper layer above B.Cu down to B.Cu, from the top: above, between and below the new pair. One ply each.",
                "items": {
                    "type": "object",
                    "properties": {
                        "type": { "type": "string", "enum": DIELECTRIC_TYPES },
                        "thickness_mm": positive,
                        "material": { "type": "string", "minLength": 1 },
                        "epsilon_r": { "type": "number", "minimum": MIN_EPSILON_R },
                        "loss_tangent": { "type": "number", "minimum": 0 }
                    },
                    "required": DIELECTRIC_KEYS,
                    "additionalProperties": false
                }
            },
            "copper_thickness_mm": {
                "type": "array", "minItems": 2, "maxItems": 2, "items": positive,
                "description": "Thickness of the upper and the lower new copper layer"
            }
        },
        "required": PAIR_KEYS,
        "additionalProperties": false
    })
}

/// The refusal for a board that needs the argument and did not get it.
pub(crate) fn missing() -> CallToolResult {
    invalid_arg(
        ARG,
        "this board defines a stackup, so give the values of the new layers: 'dielectrics', \
         the three dielectrics from the last copper layer above B.Cu down to B.Cu, each with \
         type, thickness_mm, material, epsilon_r and loss_tangent, and 'copper_thickness_mm', \
         the thickness of the two new copper layers. They come from the fabricator and have no \
         default. Nothing was written",
    )
}

/// The refusal for an argument that would be ignored.
pub(crate) fn unused() -> CallToolResult {
    invalid_arg(
        ARG,
        "only for inner copper on a board that defines a stackup; here it would be ignored. \
         Nothing was written",
    )
}

fn object<'a>(
    value: &'a Value,
    path: &str,
    keys: &[&str],
) -> Result<&'a Map<String, Value>, CallToolResult> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid_arg(path, "must be an object"))?;
    match map.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(unknown) => Err(invalid_arg(
            &format!("{path}.{unknown}"),
            &format!("unknown; expected {}", keys.join(", ")),
        )),
        None => Ok(map),
    }
}

fn items<'a, const N: usize>(
    given: &'a Map<String, Value>,
    key: &str,
    what: &str,
) -> Result<&'a [Value; N], CallToolResult> {
    given
        .get(key)
        .and_then(Value::as_array)
        .and_then(|list| <&[Value; N]>::try_from(list.as_slice()).ok())
        .ok_or_else(|| {
            invalid_arg(
                &format!("{ARG}.{key}"),
                &format!("must be an array of exactly {N}: {what}"),
            )
        })
}

fn dielectric(value: &Value, index: usize) -> Result<Dielectric, CallToolResult> {
    let path = format!("{ARG}.dielectrics[{index}]");
    let given = object(value, &path, &DIELECTRIC_KEYS)?;
    let field = |key: &str| format!("{path}.{key}");
    let kind = given
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| DIELECTRIC_TYPES.contains(kind))
        .ok_or_else(|| invalid_arg(&field("type"), "required: core or prepreg"))?;
    let material = given
        .get("material")
        .and_then(Value::as_str)
        .filter(|name| !super::board_stackup::unspecified(name))
        .filter(|name| !name.chars().any(char::is_control))
        .ok_or_else(|| invalid_arg(&field("material"), "required: the material's name"))?;
    let at_least = |key: &str, least: f64| {
        given
            .get(key)
            .and_then(Value::as_f64)
            .filter(|number| *number >= least)
            .ok_or_else(|| {
                invalid_arg(
                    &field(key),
                    &format!("required: a number of {least} or more"),
                )
            })
    };
    Ok(Dielectric {
        kind: kind.to_string(),
        thickness_mm: thickness(given.get("thickness_mm"), &field("thickness_mm"))?,
        material: material.to_string(),
        epsilon_r: at_least("epsilon_r", MIN_EPSILON_R)?,
        loss_tangent: at_least("loss_tangent", 0.0)?,
    })
}

/// A thickness as KiCad stores it, in whole nanometres.
fn thickness(value: Option<&Value>, field: &str) -> Result<f64, CallToolResult> {
    let given = value
        .and_then(Value::as_f64)
        .ok_or_else(|| invalid_arg(field, "required: a number of millimetres"))?;
    match checked_board_mm(given, field)? {
        stored if stored > 0.0 => Ok(stored),
        _ => Err(invalid_arg(field, "must be at least 0.000001 mm")),
    }
}

// ─── The stackup on file ──────────────────────────────────────────────────────

/// The names KiCad gives the entries of a stackup for this layer table, from
/// the top: one dielectric between each two copper layers.
fn names_for(table: &[Layer]) -> Vec<String> {
    let technical = |names: [&str; 3]| {
        names
            .into_iter()
            .filter(|name| table.iter().any(|layer| layer.name == *name))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let copper = copper(table)
        .into_iter()
        .enumerate()
        .flat_map(|(i, layer)| {
            (i > 0)
                .then(|| dielectric_name(i))
                .into_iter()
                .chain(std::iter::once(layer.name.clone()))
        });
    technical(ABOVE_COPPER)
        .into_iter()
        .chain(copper)
        .chain(technical(BELOW_COPPER))
        .collect()
}

fn dielectric_name(number: usize) -> String {
    format!("dielectric {number}")
}

/// The entries of `stackup`, if they are the ones `table` calls for.
fn entries(stackup: &SexpNode, table: &[Layer]) -> Result<Vec<SexpNode>, String> {
    let found: Vec<SexpNode> = stackup.find_all("layer").into_iter().cloned().collect();
    let names: Vec<&str> = found.iter().map(entry_name).collect();
    let expected = names_for(table);
    if names == expected {
        Ok(found)
    } else {
        Err(format!(
            "the stackup lists {names:?}, and the layer table calls for {expected:?}"
        ))
    }
}

fn entry_name(entry: &SexpNode) -> &str {
    entry.get(1).and_then(SexpNode::as_str).unwrap_or("")
}

/// The board thickness KiCad derives from a stackup, in nanometres: each
/// copper, mask and dielectric entry, a dielectric with all its sub-layers
/// (`BOARD_STACKUP::BuildBoardThicknessFromStackup`).
fn total_nm(entries: &[SexpNode]) -> Result<i64, String> {
    entries
        .iter()
        .filter(|entry| {
            let name = entry_name(entry);
            !name.ends_with(".SilkS") && !name.ends_with(".Paste")
        })
        .map(|entry| {
            entry_nm(entry).ok_or_else(|| {
                format!(
                    "the stackup gives no usable thickness for '{}', so the board thickness is \
                     unknown",
                    entry_name(entry)
                )
            })
        })
        .sum()
}

/// One entry's thickness, if each of its plies states one that KiCad can store.
fn entry_nm(entry: &SexpNode) -> Option<i64> {
    entry
        .children()?
        .split(|child| child.as_str() == Some("addsublayer"))
        .map(|ply| {
            let mut given = ply.iter().filter(|node| node.head() == Some("thickness"));
            let mm = given.next()?.get_f64(1)?;
            let nm = (mm * NM_PER_MM).round() as i64;
            (given.next().is_none() && mm <= KICAD_BOARD_MAX_MM && nm > 0).then_some(nm)
        })
        .sum()
}

// ─── The edit ─────────────────────────────────────────────────────────────────

/// The stackup part of the edit, and the stackup as it must read back.
#[derive(Debug)]
pub(crate) struct StackupPlan {
    pub(crate) edits: Vec<SexpEdit>,
    /// What the answer adds to `add_layer`'s own.
    pub(crate) answer: Map<String, Value>,
    planned: Vec<SexpNode>,
    thickness_mm: f64,
}

const SEE_BOARD_SETUP: &str =
    "Check the stackup in KiCad's Board Setup, under Board Stackup, and save. Nothing was written.";

/// Split the gap above `B.Cu` for `pair`, the new layers from the top. `before`
/// is the layer table without them.
pub(crate) fn plan(
    content: &str,
    board: &SexpNode,
    before: &[Layer],
    pair: [&str; 2],
    values: &PairStackup,
) -> Result<StackupPlan, String> {
    plan_edit(content, board, before, pair, values).map_err(|why| {
        format!("Inner copper cannot be added to this board's stackup: {why}. {SEE_BOARD_SETUP}")
    })
}

fn plan_edit(
    content: &str,
    board: &SexpNode,
    before: &[Layer],
    pair: [&str; 2],
    values: &PairStackup,
) -> Result<StackupPlan, String> {
    let [stackup] = board
        .find("setup")
        .map(|setup| setup.find_all("stackup"))
        .unwrap_or_default()[..]
    else {
        return Err("the board does not have exactly one".to_string());
    };
    let old = entries(stackup, before)?;
    let number = copper(before).len() - 1;
    let name = dielectric_name(number);
    let index = old
        .iter()
        .position(|entry| entry_name(entry) == name)
        .filter(|index| *index > 0)
        .ok_or_else(|| format!("'{name}' is missing"))?;
    let locked = old[index]
        .find_all("thickness")
        .iter()
        .any(|node| node.get(2).is_some());
    if locked {
        return Err(format!(
            "the thickness of '{name}', which the new layers split, is locked"
        ));
    }

    let (inserted, written) = new_entries(number, pair, values);
    let parsed = written
        .iter()
        .map(|entry| parse_sexp(entry).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let planned: Vec<SexpNode> = old[..index]
        .iter()
        .chain(&parsed)
        .chain(&old[index + 1..])
        .cloned()
        .collect();
    let total = total_nm(&planned)? as f64 / NM_PER_MM;
    if total > KICAD_BOARD_MAX_MM {
        return Err(format!(
            "the board would be {total} mm thick, more than KiCad can store"
        ));
    }

    let (general, old_mm) = board
        .find("general")
        .and_then(|general| general.find_f64("thickness"))
        .and_then(|mm| Some((child(content, &["general", "thickness"])?, mm)))
        .ok_or("the board has no (general (thickness …))")?;
    let spans = child(content, &["setup", "stackup"])
        .map(|(start, _)| children(content, start, "layer"))
        .filter(|spans| spans.len() == old.len())
        .ok_or("its entries could not be located in the file")?;
    let (start, end) = spans[index];
    // The white space the file puts in front of an entry, in its own line
    // endings.
    let before_entry = &content[spans[index - 1].1..start];
    let separator = &before_entry[before_entry.trim_end().len()..];

    Ok(StackupPlan {
        edits: vec![
            SexpEdit::replace(
                general.0,
                general.1,
                format!("(thickness {})", fmt_mm(total)),
            ),
            SexpEdit::replace(start, end, written.join(separator)),
        ],
        answer: Map::from_iter([
            (
                "board_thickness_mm".to_string(),
                json!({"old": old_mm, "new": total}),
            ),
            ("inserted_stackup".to_string(), Value::Array(inserted)),
            (
                "replaced_dielectric".to_string(),
                Value::from(&content[start..end]),
            ),
        ]),
        planned,
        thickness_mm: total,
    })
}

/// The five entries that take the place of dielectric `number`, as the answer
/// reports them and as the file holds them.
fn new_entries(number: usize, pair: [&str; 2], values: &PairStackup) -> (Vec<Value>, Vec<String>) {
    let dielectric = |offset: usize| {
        let layer = &values.dielectrics[offset];
        let name = dielectric_name(number + offset);
        let text = format!(
            "(layer {} (type {}) (thickness {}) (material {}) (epsilon_r {}) (loss_tangent {}))",
            quoted(&name),
            quoted(&layer.kind),
            fmt_mm(layer.thickness_mm),
            quoted(&layer.material),
            layer.epsilon_r,
            layer.loss_tangent
        );
        let mut answer = json!(layer);
        answer["name"] = json!(name);
        (answer, text)
    };
    let copper = |offset: usize| {
        let (name, mm) = (pair[offset], values.copper_mm[offset]);
        (
            json!({"name": name, "type": "copper", "thickness_mm": mm}),
            format!(
                "(layer {} (type \"copper\") (thickness {}))",
                quoted(name),
                fmt_mm(mm)
            ),
        )
    };
    [
        dielectric(0),
        copper(0),
        dielectric(1),
        copper(1),
        dielectric(2),
    ]
    .into_iter()
    .unzip()
}

impl StackupPlan {
    /// Whether the edited board holds this plan and agrees with `table`, its
    /// own new layer table.
    pub(crate) fn reads_back(&self, board: &SexpNode, table: &[Layer]) -> Result<(), String> {
        let found = entries(of(board).ok_or("the stackup is gone")?, table)?;
        if found != self.planned {
            return Err("a stackup entry differs from the plan".to_string());
        }
        let thickness = board.find("general").and_then(|g| g.find_f64("thickness"));
        if thickness != Some(self.thickness_mm) {
            return Err(format!("the board thickness reads {thickness:?}"));
        }
        Ok(())
    }
}

// ─── Places in the file ───────────────────────────────────────────────────────

fn children(content: &str, parent: usize, tag: &str) -> Vec<(usize, usize)> {
    find_direct_child_blocks_at(content, parent)
        .into_iter()
        .filter(|(start, end)| {
            content[start + 1..*end]
                .strip_prefix(tag)
                .is_some_and(|rest| rest.starts_with([' ', '\t', '\r', '\n', '(', ')', '"']))
        })
        .collect()
}

/// The block at `path` below the root, by direct children only.
pub(crate) fn child(content: &str, path: &[&str]) -> Option<(usize, usize)> {
    let root = (content.find('(')?, content.len());
    path.iter().try_fold(root, |(start, _), tag| {
        children(content, start, tag).first().copied()
    })
}
