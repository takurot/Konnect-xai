//! Footprints, traces and nets read from a saved `.kicad_pcb`, and the
//! closed-board Value (#134) and lock (#37) edits.
//!
//! The readers here answer `get_component_list`, `find_component`,
//! `query_traces` and `get_nets_list` when `board_source::read_board` says the
//! saved file may stand in for KiCad. They read the parsed tree only, and a
//! load-bearing field that cannot be read refuses the whole answer rather
//! than reporting a zero or dropping the item.

use konnect_sexp::writer::{apply_edits, find_balanced_block, find_direct_child_blocks_at};
use konnect_sexp::{SexpEdit, SexpNode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

use crate::tools::pcb_components::ClosedBoardError;

/// One top-level footprint of a saved board.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SavedFootprint {
    pub reference: String,
    /// `None` when the footprint carries no Value field at all.
    pub value: Option<String>,
    pub footprint: String,
    pub x: f64,
    pub y: f64,
    pub rotation: f64,
    pub layer: String,
    pub locked: bool,
}

impl SavedFootprint {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "reference": self.reference,
            "value": self.value,
            "footprint": self.footprint,
            "x": konnect_sexp::geometry::round6(self.x),
            "y": konnect_sexp::geometry::round6(self.y),
            "rotation": self.rotation,
            "layer": self.layer,
            "locked": self.locked,
        })
    }
}

/// Parse `content` and require a `(kicad_pcb …)` root.
pub(crate) fn parse_board(content: &str) -> Result<SexpNode, String> {
    let tree = konnect_sexp::parse_sexp(content)
        .map_err(|error| format!("the board could not be parsed ({error})"))?;
    if tree.head() != Some("kicad_pcb") {
        return Err("the file is not a (kicad_pcb …) board".to_string());
    }
    Ok(tree)
}

/// The Value of a footprint: `(property "Value" …)` in current formats,
/// `(fp_text value …)` in legacy ones.
fn footprint_value(fp: &SexpNode) -> Option<String> {
    value_fields(fp)
        .first()
        .and_then(|field| field.get(2))
        .and_then(SexpNode::as_str)
        .map(str::to_string)
}

/// Every direct child of `fp` that holds its Value.
fn value_fields(fp: &SexpNode) -> Vec<&SexpNode> {
    fp.children()
        .unwrap_or(&[])
        .iter()
        .filter(|child| is_value_field(child))
        .collect()
}

fn is_value_field(node: &SexpNode) -> bool {
    match node.head() {
        Some("property") => matches!(node.get(1), Some(SexpNode::Str(name)) if name == "Value"),
        Some("fp_text") => node.get(1).and_then(SexpNode::as_str) == Some("value"),
        _ => false,
    }
}

pub(crate) fn saved_footprint(fp: &SexpNode, index: usize) -> Result<SavedFootprint, String> {
    let reference = konnect_sexp::board::footprint_reference(fp)
        .ok_or_else(|| format!("footprint #{index} has no readable reference"))?;
    let footprint = fp
        .get(1)
        .and_then(SexpNode::as_str)
        .ok_or_else(|| format!("footprint '{reference}' has no library identifier"))?
        .to_string();
    let at = fp
        .find("at")
        .ok_or_else(|| format!("footprint '{reference}' has no placement (at …)"))?;
    let (x, y) = match (at.get_f64(1), at.get_f64(2)) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => (x, y),
        _ => {
            return Err(format!(
                "footprint '{reference}' has an unreadable position"
            ))
        }
    };
    let rotation = match at.get(3) {
        None => 0.0,
        Some(_) => at
            .get_f64(3)
            .filter(|angle| angle.is_finite())
            .ok_or_else(|| format!("footprint '{reference}' has an unreadable rotation"))?,
    };
    let layer = fp
        .find_str("layer")
        .ok_or_else(|| format!("footprint '{reference}' has no layer"))?
        .to_string();
    Ok(SavedFootprint {
        reference,
        value: footprint_value(fp),
        footprint,
        x,
        y,
        rotation,
        layer,
        locked: konnect_sexp::board::footprint_locked(fp),
    })
}

/// Every footprint on the saved board, in file order.
pub(crate) fn saved_footprints(content: &str) -> Result<Vec<SavedFootprint>, String> {
    let tree = parse_board(content)?;
    konnect_sexp::board::footprints(&tree)
        .into_iter()
        .enumerate()
        .map(|(index, fp)| saved_footprint(fp, index + 1))
        .collect()
}

/// The one footprint carrying `reference`, refusing when none or several do.
pub(crate) fn find_saved_footprint(
    content: &str,
    reference: &str,
) -> Result<SavedFootprint, FindError> {
    let mut matches = saved_footprints(content)
        .map_err(FindError::Unreadable)?
        .into_iter()
        .filter(|fp| fp.reference == reference);
    let found = matches.next().ok_or(FindError::NotFound)?;
    if matches.next().is_some() {
        return Err(FindError::Ambiguous);
    }
    Ok(found)
}

#[derive(Debug, PartialEq)]
pub(crate) enum FindError {
    NotFound,
    Ambiguous,
    Unreadable(String),
}

/// Straight track segments on the saved board, filtered by exact net and
/// layer name like the live reader. Returns the traces and how many segments
/// were too malformed to report.
pub(crate) fn saved_traces(
    content: &str,
    net: Option<&str>,
    layer: Option<&str>,
) -> Result<(Vec<Value>, usize), String> {
    let tree = parse_board(content)?;
    let scan = konnect_sexp::board::tracks(&tree);
    let traces = scan
        .items
        .iter()
        .filter(|track| net.is_none_or(|net| track.net.as_deref().unwrap_or("") == net))
        .filter(|track| layer.is_none_or(|layer| track.layer == layer))
        .map(|track| {
            json!({
                "uuid": track.uuid,
                "net": track.net.as_deref().unwrap_or(""),
                "layer": track.layer,
                "width": konnect_sexp::geometry::round6(track.width),
                "x1": konnect_sexp::geometry::round6(track.x1),
                "y1": konnect_sexp::geometry::round6(track.y1),
                "x2": konnect_sexp::geometry::round6(track.x2),
                "y2": konnect_sexp::geometry::round6(track.y2),
            })
        })
        .collect();
    Ok((traces, scan.skipped))
}

/// Every named net on the saved board, sorted by name, with the net number a
/// pre-KiCad-10 file declares for it (`None` in KiCad 10, which has none).
/// The unconnected pseudo-net (empty name) is not a net and is left out.
pub(crate) fn saved_nets(content: &str) -> Result<Vec<(String, Option<i64>)>, String> {
    let tree = parse_board(content)?;
    let declared: BTreeMap<String, i64> = tree
        .find_all("net")
        .into_iter()
        .filter_map(|node| {
            let id = konnect_sexp::net::net_id(node)?.parse().ok()?;
            Some((konnect_sexp::net::net_name(node)?.to_string(), id))
        })
        .collect();
    let mut names = BTreeSet::new();
    collect_net_names(&tree, &mut names);
    Ok(names
        .into_iter()
        .map(|name| {
            let code = declared.get(&name).copied();
            (name, code)
        })
        .collect())
}

pub(super) fn collect_net_names(node: &SexpNode, names: &mut BTreeSet<String>) {
    let Some(children) = node.children() else {
        return;
    };
    if node.head() == Some("net") {
        if let Some(name) = konnect_sexp::net::net_name(node).filter(|name| !name.is_empty()) {
            names.insert(name.to_string());
        }
    }
    for child in children {
        collect_net_names(child, names);
    }
}

// ─── Closed-board Value and lock edits ───────────────────────────────────────

/// What an edit of one footprint would do to the saved board.
#[derive(Debug)]
pub(crate) struct FootprintEditPlan {
    /// The replacement board text, or `None` when the footprint already holds
    /// the requested state and nothing needs writing.
    pub updated: Option<String>,
    /// The footprint as the planned content holds it.
    pub footprint: SavedFootprint,
}

/// Refuse a Value KiCad cannot round-trip as one line of text.
pub(crate) fn validate_value(value: &str) -> Result<(), String> {
    if let Some(bad) = value.chars().find(|c| c.is_control()) {
        return Err(format!(
            "must not contain control characters (found U+{:04X})",
            bad as u32
        ));
    }
    Ok(())
}

/// Plan the edit of `reference`'s Value in `content`, verify the planned text
/// by re-parsing it, and hand back what would be written.
pub(crate) fn plan_value_edit(
    content: &str,
    reference: &str,
    value: &str,
) -> Result<FootprintEditPlan, ClosedBoardError> {
    let tree = parse_board(content).map_err(ClosedBoardError::Unusable)?;
    let footprint_count = konnect_sexp::board::footprints(&tree).len();
    let (start, end) = footprint_block(content, reference)?;
    let current = konnect_sexp::parse_sexp(&content[start..end])
        .map_err(|error| ClosedBoardError::Unusable(format!("{error}")))?;
    let current = saved_footprint(&current, 0).map_err(ClosedBoardError::Unusable)?;
    if current.value.as_deref() == Some(value) {
        return Ok(FootprintEditPlan {
            updated: None,
            footprint: current,
        });
    }
    let token = value_token(&content[start..end], reference)?;
    let updated = apply_edits(
        content.to_string(),
        vec![SexpEdit::replace(
            start + token.0,
            start + token.1,
            konnect_sexp::quoted(value),
        )],
    );
    let footprint =
        verify_value_edit(&updated, reference, value, footprint_count).map_err(|reason| {
            ClosedBoardError::Unusable(format!(
                "the planned Value edit did not read back as requested: {reason}"
            ))
        })?;
    Ok(FootprintEditPlan {
        updated: Some(updated),
        footprint,
    })
}

/// Re-read planned board text: the same number of footprints, and exactly one
/// footprint `reference` holding `value`.
pub(crate) fn verify_value_edit(
    updated: &str,
    reference: &str,
    value: &str,
    footprint_count: usize,
) -> Result<SavedFootprint, String> {
    let footprints = saved_footprints(updated)?;
    if footprints.len() != footprint_count {
        return Err(format!(
            "{} footprints instead of {footprint_count}",
            footprints.len()
        ));
    }
    let mut matching = footprints
        .into_iter()
        .filter(|fp| fp.reference == reference);
    let found = matching
        .next()
        .ok_or_else(|| format!("footprint '{reference}' is missing"))?;
    if matching.next().is_some() {
        return Err(format!("footprint '{reference}' appears more than once"));
    }
    if found.value.as_deref() != Some(value) {
        return Err(format!(
            "footprint '{reference}' holds Value {:?}",
            found.value
        ));
    }
    Ok(found)
}

/// The first board format with footprint locks as `(locked yes)`
/// (`pcb_io_kicad_sexpr.h`, "footprint boolean format"); before it, `locked`.
const FOOTPRINT_BOOLEAN_FORMAT: f64 = 20231212.0;

/// Plan locking or unlocking `reference` in `content`, and verify that the
/// planned text changes nothing but that lock.
pub(crate) fn plan_lock_edit(
    content: &str,
    reference: &str,
    locked: bool,
) -> Result<FootprintEditPlan, ClosedBoardError> {
    let board = parse_board(content).map_err(ClosedBoardError::Unusable)?;
    let (start, end) = footprint_block(content, reference)?;
    let footprint = &content[start..end];
    let describe = |text: &str| {
        konnect_sexp::parse_sexp(text)
            .map_err(|error| error.to_string())
            .and_then(|node| saved_footprint(&node, 0))
            .map_err(ClosedBoardError::Unusable)
    };
    let current = describe(footprint)?;
    if current.locked == locked {
        return Ok(FootprintEditPlan {
            updated: None,
            footprint: current,
        });
    }

    let mut planned = without_lock(footprint);
    if locked {
        let tokens = leading_tokens(&planned, 3);
        let (name_end, next) = match tokens.as_slice() {
            [_, (_, name_end), (next, _)] => (*name_end, *next),
            _ => {
                return Err(ClosedBoardError::Unusable(format!(
                    "footprint '{reference}' has no contents"
                )))
            }
        };
        let clause = match board.find("version").and_then(|version| version.get_f64(1)) {
            Some(version) if version < FOOTPRINT_BOOLEAN_FORMAT => " locked".to_string(),
            _ => format!("{}(locked yes)", &planned[name_end..next]),
        };
        planned.insert_str(name_end, &clause);
    }
    let footprint = describe(&planned)?;
    let updated = apply_edits(
        content.to_string(),
        vec![SexpEdit::replace(start, end, planned)],
    );
    verify_lock_edit(&board, &updated, reference, locked).map_err(|reason| {
        ClosedBoardError::Unusable(format!(
            "the planned lock edit did not read back as requested: {reason}"
        ))
    })?;
    Ok(FootprintEditPlan {
        updated: Some(updated),
        footprint,
    })
}

/// Whether a direct child of a footprint is its lock.
pub(crate) fn is_lock_clause(child: &SexpNode) -> bool {
    matches!(child, SexpNode::Atom(word) if word == "locked") || child.head() == Some("locked")
}

/// `footprint` without its lock clauses and the whitespace before each.
fn without_lock(footprint: &str) -> String {
    let edits = leading_tokens(footprint, usize::MAX)
        .into_iter()
        .skip(2)
        .filter(|(start, end)| match &footprint[*start..*end] {
            "locked" => true,
            token => {
                token.starts_with('(')
                    && konnect_sexp::parse_sexp(token).is_ok_and(|node| is_lock_clause(&node))
            }
        })
        .map(|(start, end)| SexpEdit::delete(footprint[..start].trim_end().len(), end))
        .collect();
    apply_edits(footprint.to_string(), edits)
}

/// Re-read planned board text: every item as in `before`, except that
/// `reference` is now `locked`.
fn verify_lock_edit(
    before: &SexpNode,
    updated: &str,
    reference: &str,
    locked: bool,
) -> Result<(), String> {
    let after = parse_board(updated)?;
    let (before, after) = (
        before.children().unwrap_or(&[]),
        after.children().unwrap_or(&[]),
    );
    if before.len() != after.len() {
        return Err("the number of board items changed".to_string());
    }
    fn unlocked(node: &SexpNode) -> impl Iterator<Item = &SexpNode> {
        let children = node.children().unwrap_or(&[]).iter();
        children.filter(|child| !is_lock_clause(child))
    }
    for (was, is) in before.iter().zip(after) {
        let target = was.head() == Some("footprint")
            && konnect_sexp::board::footprint_reference(was).as_deref() == Some(reference);
        if target {
            if konnect_sexp::board::footprint_locked(is) != locked {
                return Err(format!("the lock of '{reference}' did not change"));
            }
            if !unlocked(was).eq(unlocked(is)) {
                return Err(format!("another clause of '{reference}' changed"));
            }
        } else if was != is {
            return Err("another board item changed".to_string());
        }
    }
    Ok(())
}

/// Byte range of the one top-level footprint carrying `reference`.
pub(crate) fn footprint_block(
    content: &str,
    reference: &str,
) -> Result<(usize, usize), ClosedBoardError> {
    let root = content.find('(').ok_or_else(|| {
        ClosedBoardError::Unusable("the board has no S-expression root".to_string())
    })?;
    let mut matched = None;
    for (start, end) in find_direct_child_blocks_at(content, root) {
        let Ok(node) = konnect_sexp::parse_sexp(&content[start..end]) else {
            continue;
        };
        if node.head() != Some("footprint")
            || konnect_sexp::board::footprint_reference(&node).as_deref() != Some(reference)
        {
            continue;
        }
        if matched.replace((start, end)).is_some() {
            return Err(ClosedBoardError::ReferenceAmbiguous(reference.to_string()));
        }
    }
    matched.ok_or_else(|| ClosedBoardError::ReferenceNotFound(reference.to_string()))
}

/// Byte range, within `footprint`, of the quoted text of its one Value field.
fn value_token(footprint: &str, reference: &str) -> Result<(usize, usize), ClosedBoardError> {
    let root = footprint.find('(').unwrap_or(0);
    let fields: Vec<(usize, usize)> = find_direct_child_blocks_at(footprint, root)
        .into_iter()
        .filter(|(start, end)| {
            konnect_sexp::parse_sexp(&footprint[*start..*end])
                .is_ok_and(|node| is_value_field(&node))
        })
        .collect();
    let (start, end) = match fields.as_slice() {
        [one] => *one,
        [] => {
            return Err(ClosedBoardError::Unusable(format!(
                "footprint '{reference}' has no Value field to edit"
            )))
        }
        _ => {
            return Err(ClosedBoardError::Unusable(format!(
                "footprint '{reference}' has {} Value fields, so which one KiCad shows is \
                 ambiguous",
                fields.len()
            )))
        }
    };
    let tokens = leading_tokens(&footprint[start..end], 3);
    match tokens.get(2) {
        Some(&(token_start, token_end)) if footprint[start + token_start..].starts_with('"') => {
            Ok((start + token_start, start + token_end))
        }
        _ => Err(ClosedBoardError::Unusable(format!(
            "footprint '{reference}' has a Value field whose text is not a quoted string"
        ))),
    }
}

/// Replace the Value text of one footprint block (a library footprint being
/// placed), refusing a block with no single quoted Value field.
pub(crate) fn set_footprint_block_value(footprint: &str, value: &str) -> Result<String, String> {
    let (start, end) = value_token(footprint, "being placed").map_err(|error| match error {
        ClosedBoardError::Unusable(reason) => reason,
        other => format!("{other:?}"),
    })?;
    let updated = apply_edits(
        footprint.to_string(),
        vec![SexpEdit::replace(start, end, konnect_sexp::quoted(value))],
    );
    let node = konnect_sexp::parse_sexp(&updated).map_err(|error| error.to_string())?;
    if footprint_value(&node).as_deref() != Some(value) {
        return Err("the placed footprint did not read back with the requested Value".into());
    }
    Ok(updated)
}

/// Byte ranges of the first `count` tokens inside the list that `block`
/// starts with: the head, then each following atom, string or nested list.
pub(crate) fn leading_tokens(block: &str, count: usize) -> Vec<(usize, usize)> {
    let bytes = block.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 1; // past the opening paren
    while tokens.len() < count && index < bytes.len() {
        match bytes[index] {
            b' ' | b'\t' | b'\r' | b'\n' => index += 1,
            b')' => break,
            b'"' => {
                let start = index;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                index += 1;
                tokens.push((start, index.min(bytes.len())));
            }
            b'(' => match find_balanced_block(block, index) {
                Some((start, end)) => {
                    tokens.push((start, end));
                    index = end;
                }
                None => break,
            },
            _ => {
                let start = index;
                while index < bytes.len()
                    && !matches!(bytes[index], b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')')
                {
                    index += 1;
                }
                tokens.push((start, index));
            }
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: &str = r#"(kicad_pcb (version 20211014)
  (net 0 "")
  (net 1 "GND")
  (net 2 "VCC")
  (footprint "R:R" (layer "B.Cu") (at 1 2 -90)
    (fp_text reference "R1" (at 0 0) (layer "B.SilkS"))
    (fp_text value "old" (at 0 1) (layer "B.Fab"))
    (pad "1" smd rect (at 0 0) (size 1 1) (layers "B.Cu") (net 1 "GND"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "B.Cu") (net 2 "VCC")))
  (segment (start 0 0) (end 1 0) (width 0.2) (layer "B.Cu") (net 1))
)"#;

    #[test]
    fn legacy_footprints_and_numbered_nets_read() {
        let fps = saved_footprints(LEGACY).unwrap();
        assert_eq!(fps.len(), 1);
        assert_eq!(fps[0].value.as_deref(), Some("old"));
        assert_eq!(fps[0].layer, "B.Cu");
        assert_eq!(fps[0].rotation, -90.0);
        assert_eq!(
            saved_nets(LEGACY).unwrap(),
            vec![("GND".to_string(), Some(1)), ("VCC".to_string(), Some(2))]
        );
        let (traces, skipped) = saved_traces(LEGACY, Some("GND"), None).unwrap();
        assert_eq!((traces.len(), skipped), (1, 0));
        assert!(traces[0]["uuid"].is_null());
    }

    #[test]
    fn legacy_value_text_is_edited_in_place() {
        let plan = plan_value_edit(LEGACY, "R1", "new").unwrap();
        let updated = plan.updated.unwrap();
        assert_eq!(
            updated,
            LEGACY.replace(r#"(fp_text value "old""#, r#"(fp_text value "new""#)
        );
    }

    #[test]
    fn an_unreadable_position_refuses_instead_of_zero_filling() {
        let board = LEGACY.replace("(at 1 2 -90)", "(at x 2)");
        let error = saved_footprints(&board).unwrap_err();
        assert!(error.contains("R1"), "{error}");
    }

    #[test]
    fn duplicate_references_are_ambiguous_for_find_and_edit() {
        let footprint_start = LEGACY.find("  (footprint").unwrap();
        let segment_start = LEGACY.find("  (segment").unwrap();
        let block = &LEGACY[footprint_start..segment_start];
        let board = LEGACY.replacen(block, &format!("{block}{block}"), 1);
        assert_eq!(
            find_saved_footprint(&board, "R1").unwrap_err(),
            FindError::Ambiguous
        );
        assert!(matches!(
            plan_value_edit(&board, "R1", "x"),
            Err(ClosedBoardError::ReferenceAmbiguous(_))
        ));
    }

    #[test]
    fn missing_or_doubled_value_fields_refuse() {
        let none = LEGACY.replace(r#"(fp_text value "old" (at 0 1) (layer "B.Fab"))"#, "");
        assert!(matches!(
            plan_value_edit(&none, "R1", "x"),
            Err(ClosedBoardError::Unusable(reason)) if reason.contains("no Value")
        ));
        let both = LEGACY.replace(
            r#"(fp_text value "old" (at 0 1) (layer "B.Fab"))"#,
            r#"(fp_text value "old" (at 0 1) (layer "B.Fab")) (property "Value" "other")"#,
        );
        assert!(matches!(
            plan_value_edit(&both, "R1", "x"),
            Err(ClosedBoardError::Unusable(reason)) if reason.contains("2 Value fields")
        ));
    }

    #[test]
    fn readback_refuses_a_value_the_text_does_not_hold() {
        let error = verify_value_edit(LEGACY, "R1", "new", 1).unwrap_err();
        assert!(error.contains("old"), "{error}");
        let error = verify_value_edit(LEGACY, "R1", "old", 2).unwrap_err();
        assert!(error.contains("1 footprints instead of 2"), "{error}");
        let error = verify_value_edit(LEGACY, "R9", "old", 1).unwrap_err();
        assert!(error.contains("missing"), "{error}");
    }

    #[test]
    fn a_lock_readback_refuses_anything_but_the_requested_lock() {
        let before = parse_board(LEGACY).unwrap();
        let verify = |updated: &str| verify_lock_edit(&before, updated, "R1", true);
        let locked = LEGACY.replace("\"R:R\"", "\"R:R\" locked");
        assert_eq!(verify(&locked), Ok(()));
        for (updated, reason) in [
            (LEGACY.to_string(), "did not change"),
            (locked.replace("\"old\"", "\"new\""), "another clause"),
            (
                locked.replace("(width 0.2)", "(width 0.3)"),
                "another board item",
            ),
            (
                locked.replace("(net 2 \"VCC\")\n", "\n"),
                "number of board items",
            ),
        ] {
            let error = verify(&updated).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_library_block_value_is_replaced_by_token() {
        let block = "(footprint \"R_0402\"\n\t(property \"Reference\" \"REF**\")\n\t(property \"Value\" \"R_0402\" (at 0 1))\n)";
        let updated = set_footprint_block_value(block, "10k").unwrap();
        assert_eq!(
            updated,
            block.replace("\"Value\" \"R_0402\"", "\"Value\" \"10k\"")
        );
        assert!(set_footprint_block_value("(footprint \"X\")", "10k").is_err());
    }

    #[test]
    fn control_characters_are_refused() {
        assert!(validate_value("10k\n").is_err());
        assert!(validate_value("").is_ok());
        assert!(validate_value(r#"10k "1%" a\b"#).is_ok());
    }

    #[test]
    fn tokens_skip_escaped_quotes() {
        let block = r#"(property "Value" "a\"b" (at 0 0))"#;
        let tokens = leading_tokens(block, 3);
        assert_eq!(&block[tokens[2].0..tokens[2].1], r#""a\"b""#);
    }
}
