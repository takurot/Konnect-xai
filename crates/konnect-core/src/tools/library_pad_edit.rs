//! Span edits of one footprint pad. Each edit replaces, inserts or deletes one
//! direct child of the pad, or one token of the pad or of a child, so every
//! other byte (unmodelled children, tabs, CRLF) stays as it was.

use super::invalid_library_argument;
use crate::mcp::protocol::CallToolResult;
use konnect_schematic_editor::types::fmt_f64;
use konnect_sexp::writer::{apply_edits, find_balanced_block, SexpEdit};

/// Direct pad children in the order KiCad 10 writes them. The fixtures show
/// `at size drill property layers remove_unused_layers roundrect_rratio net
/// zone_connect options primitives uuid`; the rest follow KiCad's pad writer.
/// A sibling missing from this table never decides where a new child goes.
const PAD_CHILD_ORDER: &[&str] = &[
    "at",
    "size",
    "rect_delta",
    "drill",
    "property",
    "layers",
    "remove_unused_layers",
    "keep_end_layers",
    "roundrect_rratio",
    "chamfer_ratio",
    "chamfer",
    "net",
    "pinfunction",
    "pintype",
    "die_length",
    "solder_mask_margin",
    "solder_paste_margin",
    "solder_paste_margin_ratio",
    "clearance",
    "zone_connect",
    "thermal_bridge_width",
    "thermal_bridge_angle",
    "thermal_gap",
    "options",
    "primitives",
    "zone_layer_connections",
    "padstack",
    "teardrops",
    "uuid",
];

/// Children a shape change removes because they only mean something for
/// another shape.
const SHAPE_SPECIFIC_CHILDREN: &[&str] = &[
    "roundrect_rratio",
    "chamfer_ratio",
    "chamfer",
    "rect_delta",
    "options",
    "primitives",
];

const DEFAULT_ROUNDRECT_RATIO: &str = "(roundrect_rratio 0.25)";

/// A pad's `(zone_connect N)` override. The numbers are KiCad's
/// `ZONE_CONNECTION` values; `Inherited` is written by omitting the token.
/// KiCad's pad dialog offers these four and not `THT_THERMAL` (3), which is a
/// zone setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PadZoneConnect {
    Inherited,
    None,
    Thermal,
    Solid,
}

impl PadZoneConnect {
    pub(super) fn parse(name: &str) -> Option<Self> {
        match name {
            "inherited" => Some(Self::Inherited),
            "none" => Some(Self::None),
            "thermal" => Some(Self::Thermal),
            "solid" => Some(Self::Solid),
            _ => None,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Inherited => "inherited",
            Self::None => "none",
            Self::Thermal => "thermal",
            Self::Solid => "solid",
        }
    }

    fn token(self) -> Option<u8> {
        match self {
            Self::Inherited => None,
            Self::None => Some(0),
            Self::Thermal => Some(1),
            Self::Solid => Some(2),
        }
    }

    /// The connection a pad block carries, or `None` for a value this enum
    /// cannot name (such as KiCad's `3`).
    pub(super) fn of_pad(pad_block: &str) -> Option<Self> {
        let Some(child) = pad_child(pad_block, "zone_connect") else {
            return Some(Self::Inherited);
        };
        match item(child, 1)? {
            "0" => Some(Self::None),
            "1" => Some(Self::Thermal),
            "2" => Some(Self::Solid),
            _ => None,
        }
    }
}

pub(super) fn set_pad_zone_connect(pad_block: String, zone_connect: PadZoneConnect) -> String {
    let clause = zone_connect
        .token()
        .map(|token| format!("(zone_connect {token})"));
    set_pad_child(&pad_block, "zone_connect", clause.as_deref())
}

/// Byte ranges of the direct items (atoms, strings and lists) of the list
/// that starts at `block[0]`, or `None` if it is not one balanced list.
fn item_ranges(block: &str) -> Option<Vec<(usize, usize)>> {
    let bytes = block.as_bytes();
    if bytes.first() != Some(&b'(') {
        return None;
    }
    let mut items = Vec::new();
    let mut index = 1;
    loop {
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        let start = index;
        match *bytes.get(index)? {
            b')' => return Some(items),
            b'(' => index = find_balanced_block(block, index)?.1,
            b'"' => {
                index += 1;
                loop {
                    match *bytes.get(index)? {
                        b'\\' => index += 2,
                        b'"' => break,
                        _ => index += 1,
                    }
                }
                index += 1;
            }
            _ => {
                while bytes
                    .get(index)
                    .is_some_and(|byte| !byte.is_ascii_whitespace() && !b"()\"".contains(byte))
                {
                    index += 1;
                }
            }
        }
        items.push((start, index));
    }
}

/// The `index`-th direct item of `block` when it is an atom or a string.
fn item(block: &str, index: usize) -> Option<&str> {
    let (start, end) = *item_ranges(block)?.get(index)?;
    (!block[start..].starts_with('(')).then_some(&block[start..end])
}

/// `block` with its `index`-th direct atom replaced by `value`.
fn replace_item(block: &str, index: usize, value: &str) -> Option<String> {
    let (start, end) = *item_ranges(block)?.get(index)?;
    if block[start..].starts_with('(') {
        return None;
    }
    Some(format!("{}{value}{}", &block[..start], &block[end..]))
}

/// The pad's direct child lists with their heads, in file order.
fn pad_children(pad_block: &str) -> Vec<((usize, usize), &str)> {
    item_ranges(pad_block)
        .unwrap_or_default()
        .into_iter()
        .filter(|&(start, _)| pad_block[start..].starts_with('('))
        .filter_map(|(start, end)| Some(((start, end), item(&pad_block[start..end], 0)?)))
        .collect()
}

fn pad_child<'a>(pad_block: &'a str, head: &str) -> Option<&'a str> {
    pad_children(pad_block)
        .into_iter()
        .find(|(_, child_head)| *child_head == head)
        .map(|((start, end), _)| &pad_block[start..end])
}

/// Whitespace immediately before `index`, so a child can be added or removed
/// with the indentation and line endings its siblings already use.
fn leading_whitespace_start(source: &str, index: usize) -> usize {
    source[..index]
        .trim_end_matches(|c: char| c.is_ascii_whitespace())
        .len()
}

/// Replace the pad's `head` child with `clause`, delete it for `None`, or
/// insert `clause` where KiCad writes it: before the first sibling that KiCad
/// writes after `head`, else after the last child. Duplicates of `head` are
/// removed.
pub(super) fn set_pad_child(pad_block: &str, head: &str, clause: Option<&str>) -> String {
    let children = pad_children(pad_block);
    let mut existing = children
        .iter()
        .filter(|(_, child_head)| *child_head == head)
        .map(|&(range, _)| range);
    let delete = |(start, end): (usize, usize)| {
        SexpEdit::delete(leading_whitespace_start(pad_block, start), end)
    };
    let mut edits = Vec::new();
    match (clause, existing.next()) {
        (Some(clause), Some((start, end))) => {
            edits.push(SexpEdit::replace(start, end, clause.to_string()));
            edits.extend(existing.map(delete));
        }
        (Some(clause), None) => edits.push(insertion(pad_block, head, clause, &children)),
        (None, first) => edits.extend(first.into_iter().chain(existing).map(delete)),
    }
    apply_edits(pad_block.to_string(), edits)
}

fn insertion(
    pad_block: &str,
    head: &str,
    clause: &str,
    children: &[((usize, usize), &str)],
) -> SexpEdit {
    let later = PAD_CHILD_ORDER
        .iter()
        .position(|known| *known == head)
        .map_or(&[][..], |position| &PAD_CHILD_ORDER[position + 1..]);
    let separator = |start: usize| &pad_block[leading_whitespace_start(pad_block, start)..start];
    if let Some(&((start, _), _)) = children
        .iter()
        .find(|(_, child_head)| later.contains(child_head))
    {
        return SexpEdit::insert(start, format!("{clause}{}", separator(start)));
    }
    if let Some(&((start, end), _)) = children.last() {
        return SexpEdit::insert(end, format!("{}{clause}", separator(start)));
    }
    SexpEdit::insert(pad_block.trim_end().len() - 1, format!(" {clause}"))
}

/// Apply one `edit_footprint_pad` call's pad-level arguments to one pad.
pub(super) fn edit_footprint_pad_block(
    pad_block: &str,
    args: &serde_json::Value,
    new_number: Option<&str>,
    shape: Option<&str>,
) -> Result<String, CallToolResult> {
    if item(pad_block, 0) != Some("pad") {
        return Err(invalid_library_argument(
            "footprint_path",
            "the pad is not a (pad number type shape …) list",
        ));
    }
    let mut pad = pad_block.to_string();
    if let Some(number) = new_number {
        pad = replace_item(&pad, 1, &konnect_sexp::quoted(number))
            .ok_or_else(|| invalid_library_argument("new_number", "the pad has no number token"))?;
    }
    if let Some(shape) = shape {
        pad = set_pad_shape(&pad, shape)?;
    }
    pad = set_child_values(&pad, "at", args, &[(1, "x"), (2, "y")])?;
    pad = set_child_values(&pad, "size", args, &[(1, "width"), (2, "height")])?;
    if let Some(diameter) = args["drill"].as_f64() {
        pad = set_round_drill(&pad, diameter)?;
    }
    Ok(pad)
}

fn set_pad_shape(pad_block: &str, shape: &str) -> Result<String, CallToolResult> {
    let mut pad = replace_item(pad_block, 3, shape)
        .ok_or_else(|| invalid_library_argument("shape", "could not locate the pad shape token"))?;
    let keep_ratio = shape == "roundrect" && pad_child(&pad, "roundrect_rratio").is_some();
    for head in SHAPE_SPECIFIC_CHILDREN {
        if !(keep_ratio && *head == "roundrect_rratio") {
            pad = set_pad_child(&pad, head, None);
        }
    }
    if shape == "roundrect" && !keep_ratio {
        pad = set_pad_child(&pad, "roundrect_rratio", Some(DEFAULT_ROUNDRECT_RATIO));
    }
    Ok(pad)
}

/// Replace the numeric tokens of the pad's `head` child named by the present
/// arguments; absent arguments leave their token's bytes alone.
fn set_child_values(
    pad_block: &str,
    head: &str,
    args: &serde_json::Value,
    tokens: &[(usize, &'static str)],
) -> Result<String, CallToolResult> {
    let present: Vec<(usize, &str, f64)> = tokens
        .iter()
        .filter_map(|&(index, field)| Some((index, field, args[field].as_f64()?)))
        .collect();
    let Some(&(_, first_field, _)) = present.first() else {
        return Ok(pad_block.to_string());
    };
    let mut child = pad_child(pad_block, head)
        .ok_or_else(|| invalid_library_argument(first_field, format!("the pad has no ({head} …)")))?
        .to_string();
    for (index, field, value) in present {
        child = replace_item(&child, index, &fmt_f64(value)).ok_or_else(|| {
            invalid_library_argument(
                field,
                format!("the pad's ({head} …) has no value to replace"),
            )
        })?;
    }
    Ok(set_pad_child(pad_block, head, Some(&child)))
}

/// Set a round hole's diameter, keeping a nested `(offset …)`, or add a
/// round drill where KiCad writes it.
fn set_round_drill(pad_block: &str, diameter: f64) -> Result<String, CallToolResult> {
    let value = fmt_f64(diameter);
    let Some(drill) = pad_child(pad_block, "drill") else {
        return Ok(set_pad_child(
            pad_block,
            "drill",
            Some(&format!("(drill {value})")),
        ));
    };
    // Decide on the atoms as the pad readers decode them (`"oval"` is `oval`).
    let parsed = konnect_sexp::parse_sexp(drill).ok();
    let atom = |index| parsed.as_ref()?.get(index)?.as_str();
    if atom(1) == Some("oval") {
        let hole = [2, 3].map(|index| atom(index).unwrap_or("?")).join(" ");
        return Err(invalid_library_argument(
            "drill",
            format!(
                "the pad has an oval hole (drill oval {hole}); a numeric drill would make it \
                 round. Edit oval holes in KiCad's footprint editor"
            ),
        ));
    }
    let number = |index| atom(index)?.parse::<f64>().ok();
    let Some(diameter_now) = number(1) else {
        return Err(invalid_library_argument(
            "drill",
            "the pad's (drill …) has no numeric diameter to replace",
        ));
    };
    // The readers take a second number as the hole's height, so a round hole
    // written as `(drill D D)` must keep both numbers equal.
    let indices: &[usize] = match atom(2) {
        None => &[1],
        Some(_) if number(2) == Some(diameter_now) => &[1, 2],
        Some(second) => {
            return Err(invalid_library_argument(
                "drill",
                format!(
                    "the pad's hole is (drill {} {second}), not one diameter; a numeric \
                     drill cannot keep both. Edit it in KiCad's footprint editor",
                    atom(1).unwrap_or("?")
                ),
            ))
        }
    };
    let mut drill = drill.to_string();
    for &index in indices {
        drill = replace_item(&drill, index, &value).ok_or_else(|| {
            invalid_library_argument("drill", "the pad's (drill …) has no diameter to replace")
        })?;
    }
    Ok(set_pad_child(pad_block, "drill", Some(&drill)))
}
