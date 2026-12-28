//! The closed-board path of `edit_footprint_fields`
//! (`docs/plans/footprint-field-text-ext.md` §2).
//!
//! Each field is read from the saved board into the same `Field` shape the
//! live path works on, so validation, planning and the reported state are
//! shared. Only the clauses of the edited `property` blocks are rewritten;
//! every other byte stays as it was. Before anything is written, the prepared
//! text is parsed again and checked against the plan.
//!
//! Geometry, measured on KiCad 10.0.8: a field's saved `(at lx ly angle)`
//! holds its position in the footprint's local frame (`transform_pad`, no
//! extra mirror on the back) and its angle as an absolute board angle; the
//! font size is saved height first, `(size h w)`.

use super::*;
use crate::tools::pcb_components::{at_components, check_single_board_form, footprint_reference};
use crate::tools::pcb_saved_reads::leading_tokens;
use konnect_sexp::geometry::{board_to_footprint_local, fmt_mm, transform_pad};
use konnect_sexp::writer::{apply_edits, find_direct_child_blocks};
use konnect_sexp::{SexpEdit, SexpNode};

/// Why a file plan produced no text to write.
#[derive(Debug)]
pub(super) enum FilePlanError {
    /// The request cannot be applied to this board; nothing is written.
    Refused(Vec<Refusal>),
    /// The board is not one this path edits, or the prepared text failed its
    /// own check. Nothing is written either way.
    Internal(String),
}

/// A footprint as found among the direct children of `kicad_pcb`.
struct Block {
    start: usize,
    end: usize,
    node: SexpNode,
}

fn footprint_blocks(content: &str) -> Result<Vec<Block>, String> {
    let mut blocks = Vec::new();
    for (start, end) in find_direct_child_blocks(content, "kicad_pcb") {
        let node = konnect_sexp::parse_sexp(&content[start..end])
            .map_err(|e| format!("a board item could not be parsed: {e}"))?;
        if node.head() == Some("footprint") {
            blocks.push(Block { start, end, node });
        }
    }
    Ok(blocks)
}

/// The footprint root `(at x y [rot])`.
fn footprint_at(node: &SexpNode) -> Option<(f64, f64, f64)> {
    let at = node.find("at")?;
    Some((at.get_f64(1)?, at.get_f64(2)?, at.get_f64(3).unwrap_or(0.0)))
}

/// Direct `property` children of a footprint named `name`, as byte ranges
/// relative to the footprint block.
fn property_spans(footprint: &str, name: &str) -> Vec<(usize, usize, SexpNode)> {
    find_direct_child_blocks(footprint, "footprint")
        .into_iter()
        .filter_map(|(start, end)| {
            let node = konnect_sexp::parse_sexp(&footprint[start..end]).ok()?;
            (node.head() == Some("property")
                && node.get(1).and_then(SexpNode::as_str) == Some(name))
            .then_some((start, end, node))
        })
        .collect()
}

/// A legacy `fp_text reference|value` carrying the field instead of a
/// `property` (boards from KiCad 7 and older).
fn legacy_field_text(footprint: &SexpNode, kind: &FieldKind) -> bool {
    let wanted = match kind {
        FieldKind::Reference => "reference",
        FieldKind::Value => "value",
        _ => return false,
    };
    footprint
        .children()
        .unwrap_or_default()
        .iter()
        .any(|child| {
            child.head() == Some("fp_text")
                && child.get(1).and_then(SexpNode::as_str) == Some(wanted)
        })
}

fn flag(node: Option<&SexpNode>, name: &str) -> bool {
    node.is_some_and(|n| {
        n.find_str(name) == Some("yes")
            || n.children()
                .unwrap_or_default()
                .iter()
                .any(|c| c.as_str() == Some(name))
    })
}

/// The `keep_upright` KiCad reports for a saved field. An explicit token
/// wins; without one, KiCad 10.0.8 reports `false` for Reference and Value
/// and `true` for every other field (measured over IPC on all 87 footprints
/// of a board that carries no such token).
fn keep_upright(property: &SexpNode, effects: Option<&SexpNode>) -> bool {
    let explicit = property
        .find_str("keep_upright")
        .or_else(|| effects.and_then(|e| e.find_str("keep_upright")));
    match explicit {
        Some(value) => value == "yes",
        None => !matches!(
            property.get(1).and_then(SexpNode::as_str),
            Some("Reference" | "Value")
        ),
    }
}

/// A bare `hide` atom inside `effects` (KiCad 7 and older).
fn legacy_hide(property: &SexpNode) -> bool {
    let bare = |node: &SexpNode, skip: usize| {
        node.children()
            .unwrap_or_default()
            .iter()
            .skip(skip)
            .any(|c| c.as_str() == Some("hide"))
    };
    // A property's first three atoms are the keyword, its name and its value,
    // and the value may well read "hide".
    bare(property, 3)
        || property
            .find("effects")
            .is_some_and(|effects| bare(effects, 1))
}

/// The field with its angle rounded as the file stores it (six decimals), so
/// the planned state, the semantic check and the response agree with the
/// text that is written.
fn with_angle_as_written(mut field: Field) -> Field {
    if let Some(angle) = field
        .text
        .as_mut()
        .and_then(|t| t.text.as_mut())
        .and_then(|t| t.attributes.as_mut())
        .and_then(|a| a.angle.as_mut())
    {
        angle.value_degrees = konnect_sexp::geometry::round6(angle.value_degrees);
    }
    field
}

/// The saved field as the `Field` the live path would report: absolute
/// position in nanometres, absolute angle, size `x` = width.
fn property_field(
    property: &SexpNode,
    footprint_at: (f64, f64, f64),
) -> Result<Field, (&'static str, String)> {
    use kiapi::common::types as ct;
    let at = property.find("at").ok_or((
        "unsupported_field",
        "the saved field has no position, so it is not placed text".to_string(),
    ))?;
    let (lx, ly) = (
        at.get_f64(1).unwrap_or_default(),
        at.get_f64(2).unwrap_or_default(),
    );
    let angle = at.get_f64(3).unwrap_or(0.0);
    let (fx, fy, rotation) = footprint_at;
    let (bx, by) = transform_pad(lx, ly, fx, fy, rotation);
    let out_of_range = || {
        (
            "invalid_position",
            "the saved field lies outside KiCad's board range".to_string(),
        )
    };
    let effects = property.find("effects");
    let font = effects.and_then(|e| e.find("font"));
    let size = font.and_then(|f| f.find("size"));
    let height = size.and_then(|s| s.get_f64(1)).unwrap_or(1.0);
    let width = size.and_then(|s| s.get_f64(2)).unwrap_or(height);
    let stroke = font.and_then(|f| f.find_f64("thickness"));
    let mirrored = effects
        .and_then(|e| e.find("justify"))
        .and_then(SexpNode::children)
        .is_some_and(|c| c.iter().any(|a| a.as_str() == Some("mirror")));
    Ok(Field {
        id: None,
        name: property
            .get(1)
            .and_then(SexpNode::as_str)
            .unwrap_or_default()
            .to_string(),
        visible: property.find_str("hide") != Some("yes") && !legacy_hide(property),
        text: Some(kiapi::board::types::BoardText {
            id: property.find_str("uuid").map(|value| ct::Kiid {
                value: value.to_string(),
            }),
            text: Some(ct::Text {
                position: Some(ct::Vector2 {
                    x_nm: mm_to_nm(bx).ok_or_else(out_of_range)?,
                    y_nm: mm_to_nm(by).ok_or_else(out_of_range)?,
                }),
                attributes: Some(ct::TextAttributes {
                    angle: Some(ct::Angle {
                        value_degrees: angle,
                    }),
                    size: Some(ct::Vector2 {
                        x_nm: mm_to_nm(width).ok_or_else(out_of_range)?,
                        y_nm: mm_to_nm(height).ok_or_else(out_of_range)?,
                    }),
                    stroke_width: stroke.map(|mm| ct::Distance {
                        value_nm: mm_to_nm(mm).unwrap_or_default(),
                    }),
                    bold: flag(font, "bold"),
                    italic: flag(font, "italic"),
                    mirrored,
                    keep_upright: keep_upright(property, effects),
                    ..Default::default()
                }),
                text: property
                    .get(2)
                    .and_then(SexpNode::as_str)
                    .unwrap_or_default()
                    .to_string(),
                hyperlink: String::new(),
            }),
            layer: konnect_ipc::builders::layer_from_name(
                property.find_str("layer").unwrap_or_default(),
            ) as i32,
            ..Default::default()
        }),
    })
}

fn text_of(field: &Field) -> Option<&kiapi::common::types::Text> {
    field.text.as_ref().and_then(|t| t.text.as_ref())
}

fn attributes_of(field: &Field) -> kiapi::common::types::TextAttributes {
    text_of(field)
        .and_then(|t| t.attributes.clone())
        .unwrap_or_default()
}

fn position_of(field: &Field) -> (i64, i64) {
    let p = text_of(field).and_then(|t| t.position).unwrap_or_default();
    (p.x_nm, p.y_nm)
}

fn nm_to_mm(nm: i64) -> f64 {
    nm as f64 / 1_000_000.0
}

/// The only direct child `(tag …)` of the block starting `source`, as a range
/// relative to `source`; `Err` when there is more than one.
fn direct_child(source: &str, parent: &str, tag: &str) -> Result<Option<(usize, usize)>, String> {
    let found: Vec<_> = find_direct_child_blocks(source, parent)
        .into_iter()
        .filter(|(start, end)| {
            konnect_sexp::parse_sexp(&source[*start..*end])
                .ok()
                .is_some_and(|n| n.head() == Some(tag))
        })
        .collect();
    match found.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        _ => Err(format!("({parent} …) holds more than one ({tag} …)")),
    }
}

/// The whitespace a block's line starts with, when the block opens its line.
fn line_indent(source: &str, start: usize) -> Option<&str> {
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &source[line_start..start];
    indent
        .chars()
        .all(|c| c == ' ' || c == '\t')
        .then_some(indent)
}

/// Text that puts `clause` right after the block ending at `after`, on its
/// own line with the indentation of the block starting at `sibling`.
fn insert_after(source: &str, sibling: usize, after: usize, clause: &str, eol: &str) -> SexpEdit {
    let separator = match line_indent(source, sibling) {
        Some(indent) => format!("{eol}{indent}"),
        None => " ".to_string(),
    };
    SexpEdit::replace(after, after, format!("{separator}{clause}"))
}

/// Removes the block `[start, end)` together with the whitespace and line
/// break in front of it.
fn remove_with_line(source: &str, start: usize, end: usize) -> SexpEdit {
    let mut from = source[..start].trim_end_matches([' ', '\t']).len();
    if source[..from].ends_with("\r\n") {
        from -= 2;
    } else if source[..from].ends_with('\n') {
        from -= 1;
    } else {
        from = start;
    }
    SexpEdit::replace(from, end, String::new())
}

/// `property` with the clauses that differ between `before` and `after`
/// rewritten; every other byte is kept.
fn rewrite_property(
    property: &str,
    before: &Field,
    after: &Field,
    footprint_at: (f64, f64, f64),
    eol: &str,
) -> Result<String, String> {
    let mut edits = Vec::new();
    if field_text(before) != field_text(after) {
        let (start, end) = leading_tokens(property, 3)
            .get(2)
            .copied()
            .filter(|(start, _)| property[*start..].starts_with('"'))
            .ok_or("the field's text is not a quoted string")?;
        edits.push(SexpEdit::replace(
            start,
            end,
            konnect_sexp::quoted(field_text(after)),
        ));
    }
    let (was, now) = (attributes_of(before), attributes_of(after));
    let angle = now.angle.as_ref().map_or(0.0, |a| a.value_degrees);
    let moved = position_of(before) != position_of(after);
    let turned = normalize_angle(was.angle.as_ref().map_or(0.0, |a| a.value_degrees))
        != normalize_angle(angle);
    if moved || turned {
        let (start, end) =
            direct_child(property, "property", "at")?.ok_or("the field has no (at …) clause")?;
        let (mut lx, mut ly, _, suffix) =
            at_components(&property[start..end]).map_err(|e| format!("{e:#}"))?;
        if moved {
            let (x, y) = position_of(after);
            let (fx, fy, rotation) = footprint_at;
            (lx, ly) = board_to_footprint_local(nm_to_mm(x), nm_to_mm(y), fx, fy, rotation);
        }
        let mut at = format!(
            "(at {} {} {}",
            fmt_mm(lx),
            fmt_mm(ly),
            fmt_mm(normalize_angle(angle))
        );
        for atom in &suffix {
            at.push(' ');
            at.push_str(atom);
        }
        at.push(')');
        edits.push(SexpEdit::replace(start, end, at));
    }

    let layer_span = direct_child(property, "property", "layer")?;
    let (old_layer, new_layer) = (
        before.text.as_ref().map(|t| t.layer),
        after.text.as_ref().map(|t| t.layer),
    );
    if old_layer != new_layer {
        let (start, end) = layer_span.ok_or("the field has no (layer …) clause")?;
        edits.push(SexpEdit::replace(
            start,
            end,
            format!(
                "(layer {})",
                konnect_sexp::quoted(&layer_text(new_layer.unwrap_or_default()))
            ),
        ));
    }

    if before.visible != after.visible {
        let hide = direct_child(property, "property", "hide")?;
        match (after.visible, hide) {
            (true, Some((start, end))) => edits.push(remove_with_line(property, start, end)),
            (false, Some((start, end))) => {
                edits.push(SexpEdit::replace(start, end, "(hide yes)".to_string()));
            }
            (false, None) => {
                let (start, end) = layer_span.ok_or("the field has no (layer …) clause")?;
                edits.push(insert_after(property, start, end, "(hide yes)", eol));
            }
            _ => return Err("the field's saved visibility has an unexpected form".into()),
        }
    }

    let resized = was.size != now.size;
    let restroked = was.stroke_width != now.stroke_width;
    if resized || restroked {
        let (effects_start, effects_end) = direct_child(property, "property", "effects")?
            .ok_or("the field has no (effects …) clause")?;
        let effects = &property[effects_start..effects_end];
        let (font_start, font_end) =
            direct_child(effects, "effects", "font")?.ok_or("the field has no (font …) clause")?;
        let font = &effects[font_start..font_end];
        let base = effects_start + font_start;
        let (size_start, size_end) =
            direct_child(font, "font", "size")?.ok_or("the field has no (size …) clause")?;
        if resized {
            let size = now.size.unwrap_or_default();
            edits.push(SexpEdit::replace(
                base + size_start,
                base + size_end,
                format!(
                    "(size {} {})",
                    fmt_mm(nm_to_mm(size.y_nm)),
                    fmt_mm(nm_to_mm(size.x_nm))
                ),
            ));
        }
        if restroked {
            let clause = format!(
                "(thickness {})",
                fmt_mm(nm_to_mm(now.stroke_width.map_or(0, |d| d.value_nm)))
            );
            match direct_child(font, "font", "thickness")? {
                Some((start, end)) => {
                    edits.push(SexpEdit::replace(base + start, base + end, clause))
                }
                None => edits.push(insert_after(
                    property,
                    base + size_start,
                    base + size_end,
                    &clause,
                    eol,
                )),
            }
        }
    }
    Ok(apply_edits(property.to_string(), edits))
}

/// Plan every edit against the saved board `content` and return the text to
/// write with the planned entries, or why nothing can be written.
pub(super) fn plan_file(
    content: &str,
    edits: &[FieldEdit],
) -> Result<(String, Vec<Planned>), FilePlanError> {
    check_single_board_form(content).map_err(FilePlanError::Internal)?;
    let blocks = footprint_blocks(content).map_err(FilePlanError::Internal)?;
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    struct Target {
        block: usize,
        span: (usize, usize),
        footprint_at: (f64, f64, f64),
    }
    let mut refusals = Vec::new();
    let mut planned = Vec::new();
    let mut targets = Vec::new();
    for edit in edits {
        let refuse = |code: &'static str, detail: String| Refusal {
            index: edit.index,
            reference: edit.reference.clone(),
            code,
            detail,
        };
        let matches: Vec<usize> = (0..blocks.len())
            .filter(|i| footprint_reference(&blocks[*i].node).as_deref() == Some(&edit.reference))
            .collect();
        let index = match matches.as_slice() {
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
        let block = &blocks[index];
        let Some(uuid) = block.node.find_str("uuid") else {
            refusals.push(refuse(
                "unsupported_field",
                "the saved footprint has no uuid".into(),
            ));
            continue;
        };
        let Some(footprint_at) = footprint_at(&block.node) else {
            refusals.push(refuse(
                "unsupported_field",
                "the saved footprint has no position".into(),
            ));
            continue;
        };
        let mut ok = true;
        if konnect_sexp::board::footprint_locked(&block.node) {
            refusals.push(refuse(
                "locked",
                "the footprint is locked; unlock it first".into(),
            ));
            ok = false;
        }
        let footprint_layer = block.node.find_str("layer").unwrap_or_default();
        if let Some(layer) = &edit.layer {
            let allowed = match footprint_layer {
                "F.Cu" => Some(["F.SilkS", "F.Fab"]),
                "B.Cu" => Some(["B.SilkS", "B.Fab"]),
                _ => None,
            };
            if !allowed.is_some_and(|a| a.contains(&layer.as_str())) {
                refusals.push(refuse(
                    "wrong_side",
                    match allowed {
                        Some(a) => format!(
                            "the footprint is on {footprint_layer}; its field may only go to {} or {}",
                            a[0], a[1]
                        ),
                        None => format!("the footprint is on {footprint_layer}, not F.Cu or B.Cu"),
                    },
                ));
                ok = false;
            }
        }
        let source = &content[block.start..block.end];
        let spans = property_spans(source, edit.kind.name());
        let (start, end, property) = match spans.as_slice() {
            [] if legacy_field_text(&block.node, &edit.kind) => {
                refusals.push(refuse(
                    "unsupported_field",
                    format!(
                        "the {} field is saved in the legacy fp_text form; open and save the \
                         board in KiCad 8 or newer first",
                        edit.kind.name()
                    ),
                ));
                continue;
            }
            [] => {
                refusals.push(refuse(
                    "missing_field",
                    format!("the footprint has no {} field", edit.kind.name()),
                ));
                continue;
            }
            [one] => one,
            many => {
                refusals.push(refuse(
                    "ambiguous_field",
                    format!(
                        "the footprint has {} fields named {}",
                        many.len(),
                        edit.kind.name()
                    ),
                ));
                continue;
            }
        };
        if edit.visible.is_some() && legacy_hide(property) {
            refusals.push(refuse(
                "unsupported_field",
                "the field is hidden in the legacy form; open and save the board in KiCad 8 or \
                 newer first"
                    .into(),
            ));
            continue;
        }
        let resizes =
            edit.height_mm.is_some() || edit.width_mm.is_some() || edit.thickness_mm.is_some();
        let has_size = property
            .find("effects")
            .and_then(|e| e.find("font"))
            .and_then(|f| f.find("size"))
            .is_some();
        if resizes && !has_size {
            refusals.push(refuse(
                "unsupported_field",
                "the saved field has no (effects (font (size …))) clause to resize".into(),
            ));
            continue;
        }
        let before = match property_field(property, footprint_at) {
            Ok(field) => field,
            Err((code, detail)) => {
                refusals.push(refuse(code, detail));
                continue;
            }
        };
        let after = match apply_edit(&before, edit) {
            Ok(after) => with_angle_as_written(after),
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
                kiid: uuid.to_string(),
                guard: Guard::none(),
                changed: field_with_normalized_angle(&after)
                    != field_with_normalized_angle(&before),
                before,
                after,
            });
            targets.push(Target {
                block: index,
                span: (block.start + start, block.start + end),
                footprint_at,
            });
        }
    }
    let board: Vec<(&str, String)> = blocks
        .iter()
        .map(|b| {
            (
                b.node.find_str("uuid").unwrap_or(""),
                footprint_reference(&b.node).unwrap_or_default(),
            )
        })
        .collect();
    refusals.extend(reference_conflicts(
        board
            .iter()
            .map(|(id, reference)| (*id, reference.as_str())),
        &planned,
    ));
    if !refusals.is_empty() {
        return Err(FilePlanError::Refused(refusals));
    }

    let mut replacements = Vec::new();
    for (plan, target) in planned.iter().zip(&targets) {
        if !plan.changed {
            continue;
        }
        let (start, end) = target.span;
        let rewritten = rewrite_property(
            &content[start..end],
            &plan.before,
            &plan.after,
            target.footprint_at,
            eol,
        )
        .map_err(|e| {
            FilePlanError::Internal(format!("{} {}: {e}", plan.reference, plan.kind.name()))
        })?;
        replacements.push(SexpEdit::replace(start, end, rewritten));
    }
    let updated = apply_edits(content.to_string(), replacements);
    let touched: HashSet<usize> = planned
        .iter()
        .zip(&targets)
        .filter(|(p, _)| p.changed)
        .map(|(_, t)| t.block)
        .collect();
    check_prepared(content, &updated, &planned, &touched).map_err(FilePlanError::Internal)?;
    Ok((updated, planned))
}

/// The prepared text must hold exactly the planned fields and nothing else
/// may differ. A failure is a defect in this module, reported before any
/// write.
fn check_prepared(
    content: &str,
    updated: &str,
    planned: &[Planned],
    touched: &HashSet<usize>,
) -> Result<(), String> {
    check_single_board_form(updated)?;
    let (was, now) = (
        find_direct_child_blocks(content, "kicad_pcb"),
        find_direct_child_blocks(updated, "kicad_pcb"),
    );
    if was.len() != now.len() {
        return Err("the prepared board has a different number of items".into());
    }
    let blocks = footprint_blocks(updated)?;
    let mut footprint = 0;
    let mut previous = (0, 0);
    for ((ws, we), (ns, ne)) in was.iter().zip(&now) {
        if content[previous.0..*ws] != updated[previous.1..*ns] {
            return Err("text between board items changed".into());
        }
        previous = (*we, *ne);
        let is_footprint = konnect_sexp::parse_sexp(&content[*ws..*we])
            .ok()
            .is_some_and(|n| n.head() == Some("footprint"));
        if is_footprint {
            if !touched.contains(&footprint) && content[*ws..*we] != updated[*ns..*ne] {
                return Err("an untouched footprint changed".into());
            }
            footprint += 1;
        } else if content[*ws..*we] != updated[*ns..*ne] {
            return Err("a board item other than a footprint changed".into());
        }
    }
    if content[previous.0..] != updated[previous.1..] {
        return Err("text after the last board item changed".into());
    }

    let mut edited: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for plan in planned.iter().filter(|p| p.changed) {
        edited
            .entry(plan.kiid.clone())
            .or_default()
            .push(plan.kind.name().to_string());
        let block = blocks
            .iter()
            .find(|b| b.node.find_str("uuid") == Some(plan.kiid.as_str()))
            .ok_or("an edited footprint is missing from the prepared board")?;
        let footprint_at =
            footprint_at(&block.node).ok_or("an edited footprint lost its position")?;
        let spans = property_spans(&updated[block.start..block.end], plan.kind.name());
        let [(_, _, property)] = spans.as_slice() else {
            return Err(format!(
                "{} lost its {} field",
                plan.reference,
                plan.kind.name()
            ));
        };
        let written = property_field(property, footprint_at).map_err(|(_, d)| d)?;
        let (wx, wy) = position_of(&written);
        let (px, py) = position_of(&plan.after);
        if (wx - px).abs() > 1 || (wy - py).abs() > 1 {
            return Err(format!(
                "{} {} would be written at ({wx}, {wy}) nm instead of ({px}, {py}) nm",
                plan.reference,
                plan.kind.name()
            ));
        }
        let mut expected = field_with_normalized_angle(&plan.after);
        let mut actual = field_with_normalized_angle(&written);
        for field in [&mut expected, &mut actual] {
            if let Some(p) = field
                .text
                .as_mut()
                .and_then(|t| t.text.as_mut())
                .and_then(|t| t.position.as_mut())
            {
                (p.x_nm, p.y_nm) = (0, 0);
            }
        }
        if expected != actual {
            return Err(format!(
                "{} {} would not be written as planned",
                plan.reference,
                plan.kind.name()
            ));
        }
    }
    if let Some(difference) = file_difference(content, updated, &edited) {
        return Err(difference);
    }
    Ok(())
}

#[cfg(test)]
#[path = "footprint_fields_file_tests.rs"]
mod tests;
