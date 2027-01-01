//! `move_region` with `include: "all"`: move everything in a box as one rigid
//! block, or refuse (#37, `docs/plans/issue-37-move-region.md`).
//!
//! KiCad joins things on a sheet by position and by name. A rigid move keeps
//! every contact inside the block and every contact outside it, and edits no
//! name. So when no block item touches an item that stays, neither before nor
//! after the move, no net can change. That one test covers pins, wires, buses,
//! markers and labels alike. Rule areas act by area and have their own test.

use super::sch_block_items::{read_items, Extent, Role, SheetItem, Side, POSITION_TAGS};
use super::sch_connectivity::schematic_point;
use super::sch_field_edit::plan_blocked;
use super::sch_values::SCHEMATIC_COORD_LIMIT_MM;
use super::{
    committed_read_fault, get_path, invalid_arg, require_f64, saved_file_uncertain, CommittedRead,
};
use crate::mcp::protocol::CallToolResult;
use konnect_sexp::geometry::{fmt_mm, round6};
use konnect_sexp::schematic::write_schematic_if_unchanged;
use konnect_sexp::writer::{apply_edits, find_direct_child_blocks, find_direct_child_blocks_at};
use konnect_sexp::writer::{read_consistent, SexpEdit};
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const OPERATION: &str = "move_region";

/// KiCad's schematic unit, 100 nm.
const UNITS_PER_MM: f64 = 10_000.0;

/// At most this many reasons are listed in one refusal.
const REASON_LIMIT: usize = 20;

/// What `move_region` moves: the `include` argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Include {
    Symbols,
    All,
}

/// The accepted `include` values. The schema advertises this list.
pub(super) const INCLUDE_VALUES: [(&str, Include); 2] =
    [("symbols", Include::Symbols), ("all", Include::All)];

impl Include {
    pub(super) fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let value = match args.get("include") {
            None | Some(Value::Null) => return Ok(Self::Symbols),
            Some(value) => value,
        };
        INCLUDE_VALUES
            .iter()
            .find(|(name, _)| value.as_str() == Some(name))
            .map(|&(_, include)| include)
            .ok_or_else(|| invalid_arg("include", "expected \"symbols\" or \"all\""))
    }
}

#[derive(Debug, Clone, Copy)]
struct Offset {
    dx: f64,
    dy: f64,
}

impl Offset {
    fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let whole_units = |key: &str| {
            let value = require_f64(args, key)?;
            if value.abs() > 2.0 * SCHEMATIC_COORD_LIMIT_MM {
                return Err(invalid_arg(key, "moves the block off KiCad's sheet area"));
            }
            let exact = (value * UNITS_PER_MM).round() / UNITS_PER_MM;
            if (value - exact).abs() > 1e-9 {
                return Err(invalid_arg(
                    key,
                    "must be a multiple of 0.0001 mm, KiCad's schematic unit; a finer offset \
                     would round each item on its own and pull pins off their wires",
                ));
            }
            Ok(exact)
        };
        let offset = Self {
            dx: whole_units("dx")?,
            dy: whole_units("dy")?,
        };
        if offset.dx == 0.0 && offset.dy == 0.0 {
            return Err(invalid_arg(
                "dx",
                "dx and dy are both 0; nothing would move",
            ));
        }
        Ok(offset)
    }
}

pub(super) fn move_block(args: &Value) -> anyhow::Result<CallToolResult> {
    let path = get_path(args, "schematic")?;
    let (area, offset) = match parse(args) {
        Ok(request) => request,
        Err(error) => return Ok(error),
    };
    let source = read_consistent(&path)?;
    let plan = match BlockPlan::new(&source, &area, offset)? {
        Ok(plan) => plan,
        Err(refusal) => return Ok(refusal),
    };
    if plan.moved.is_empty() {
        return Ok(plan.response());
    }
    write_schematic_if_unchanged(&path, &source, &plan.candidate)?;
    if let Err(reason) = confirm_written(&path, &plan.candidate) {
        return Ok(saved_file_uncertain(&path, OPERATION, reason));
    }
    Ok(plan.response())
}

fn parse(args: &Value) -> Result<(Extent, Offset), CallToolResult> {
    let corner = |x, y| Ok((require_f64(args, x)?, require_f64(args, y)?));
    let corners = [corner("x1", "y1")?, corner("x2", "y2")?];
    let area = Extent::around(corners).expect("two corners make a box");
    Ok((area, Offset::parse(args)?))
}

fn confirm_written(path: &Path, candidate: &str) -> Result<(), String> {
    let unread = |error: String| format!("the written schematic cannot be read back: {error}");
    committed_read_fault(CommittedRead::Reload).map_err(|error| unread(error.to_string()))?;
    let written = read_consistent(path).map_err(|error| unread(error.to_string()))?;
    if written == candidate {
        Ok(())
    } else {
        Err("the written schematic does not hold the planned move".to_owned())
    }
}

// ─── The plan ─────────────────────────────────────────────────────────────────

/// A checked move: nothing in it may change a connection.
struct BlockPlan {
    offset: Offset,
    candidate: String,
    /// Each moved item as it was and as it will be.
    moved: Vec<(SheetItem, SheetItem)>,
    drawings_left: Vec<SheetItem>,
}

impl BlockPlan {
    /// The outer error is a sheet that does not parse, the inner one a refusal.
    fn new(
        source: &str,
        area: &Extent,
        offset: Offset,
    ) -> anyhow::Result<Result<Self, CallToolResult>> {
        let tree = parse_sexp(source)?;
        anyhow::ensure!(
            matches!(tree.get(0), Some(SexpNode::Atom(root)) if root == "kicad_sch"),
            "the file is not a KiCad schematic"
        );
        let items = match read_items(&tree) {
            Ok(items) => items,
            Err(reasons) => return Ok(Err(refuse(reasons))),
        };
        let clamped = clamped_items(&items);
        if !clamped.is_empty() {
            return Ok(Err(refuse(clamped)));
        }
        let chosen = match choose(&items, area) {
            Ok(chosen) => chosen,
            Err(reasons) => return Ok(Err(refuse(reasons))),
        };
        let candidate = shifted(source, &chosen.block, offset)?;
        let after_tree = parse_sexp(&candidate)?;
        let after = match read_items(&after_tree) {
            Ok(after) => after,
            Err(reasons) => return Ok(Err(refuse(reasons))),
        };
        if let Err(error) = check_range(&after, &chosen.block) {
            return Ok(Err(error));
        }
        let mut reasons = misplaced(&items, &after, &chosen.block, offset);
        reasons.extend(outside_edits(&tree, &after_tree, &chosen.block));
        if reasons.is_empty() {
            reasons = connection_changes(&items, &after, &chosen.block);
        }
        if !reasons.is_empty() {
            return Ok(Err(refuse(reasons)));
        }
        let moved = items
            .iter()
            .zip(after)
            .filter(|(item, _)| chosen.block.contains(&item.index))
            .map(|(item, after)| (item.clone(), after))
            .collect();
        Ok(Ok(Self {
            offset,
            candidate,
            moved,
            drawings_left: chosen.drawings_left,
        }))
    }

    fn response(&self) -> CallToolResult {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for (item, _) in &self.moved {
            *counts.entry(item.kind).or_default() += 1;
        }
        let mut seen = BTreeSet::new();
        let mut references = Vec::new();
        let mut placements = Vec::new();
        for (_, after) in &self.moved {
            if let Some(placed) = &after.unit {
                if seen.insert(&placed.reference) {
                    references.push(placed.reference.clone());
                }
                placements.push(json!({
                    "reference": placed.reference,
                    "unit": placed.unit,
                    "x": round6(after.anchor.0),
                    "y": round6(after.anchor.1)
                }));
            }
        }
        let markers: Vec<Value> = self
            .moved
            .iter()
            .filter(|(item, _)| item.kind == "no_connect")
            .map(|(item, after)| {
                json!({
                    "uuid": item.uuid,
                    "from": point_json(item.anchor),
                    "to": point_json(after.anchor)
                })
            })
            .collect();
        let left: Vec<Value> = self
            .drawings_left
            .iter()
            .map(|item| json!({ "kind": item.kind, "uuid": item.uuid }))
            .collect();
        CallToolResult::json(&json!({
            "include": "all",
            "dx": self.offset.dx,
            "dy": self.offset.dy,
            "items_moved": counts,
            "drawings_left": left,
            "moved_count": references.len(),
            "moved": references,
            "moved_unit_count": placements.len(),
            "placements": placements,
            "junctions_added_count": 0,
            "junctions_pruned_count": 0,
            "no_connects_moved_count": markers.len(),
            "no_connects_moved": markers
        }))
    }
}

fn point_json((x, y): (f64, f64)) -> Value {
    json!({ "x": round6(x), "y": round6(y) })
}

fn refuse(mut reasons: Vec<String>) -> CallToolResult {
    if reasons.len() > REASON_LIMIT {
        reasons.truncate(REASON_LIMIT);
        reasons.push("and more of the same kind".to_owned());
    }
    plan_blocked(OPERATION, reasons)
}

/// The block and the drawings that stay because they are only partly in it.
struct Chosen {
    /// Child indexes of the items that move.
    block: BTreeSet<usize>,
    drawings_left: Vec<SheetItem>,
}

fn choose(items: &[SheetItem], area: &Extent) -> Result<Chosen, Vec<String>> {
    let mut block = BTreeSet::new();
    let mut drawings_left = Vec::new();
    let mut reasons = Vec::new();
    for item in items {
        match item.side(area) {
            Side::Inside => {
                block.insert(item.index);
            }
            Side::Outside => {}
            Side::Across if item.role == Role::Drawing => drawings_left.push(item.clone()),
            Side::Across => reasons.push(format!(
                "{} crosses the edge of the box; make the box hold all of it or none of it",
                item.describe()
            )),
        }
    }
    if reasons.is_empty() {
        Ok(Chosen {
            block,
            drawings_left,
        })
    } else {
        Err(reasons)
    }
}

// ─── The edit ─────────────────────────────────────────────────────────────────

/// `source` with every position in the block's items moved by `offset`.
fn shifted(source: &str, block: &BTreeSet<usize>, offset: Offset) -> anyhow::Result<String> {
    let blocks = find_direct_child_blocks(source, "kicad_sch");
    let mut edits = Vec::new();
    for &index in block {
        let &(start, _) = blocks
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("item {index} is not in the sheet text"))?;
        shift_positions(source, start, offset, &mut edits);
    }
    Ok(apply_edits(source.to_owned(), edits))
}

/// Edit the positions in the list at `start`. A number that does not parse is
/// left alone; the check of the candidate then refuses the move.
fn shift_positions(source: &str, start: usize, offset: Offset, edits: &mut Vec<SexpEdit>) {
    let mut words = words_from(source, start + 1);
    let is_position = words
        .next()
        .is_some_and(|(from, to)| POSITION_TAGS.contains(&&source[from..to]));
    if !is_position {
        for (child, _) in find_direct_child_blocks_at(source, start) {
            shift_positions(source, child, offset, edits);
        }
        return;
    }
    for by in [offset.dx, offset.dy] {
        let Some((from, to)) = words.next() else {
            return;
        };
        if let (true, Ok(old)) = (by != 0.0, source[from..to].parse::<f64>()) {
            edits.push(SexpEdit::replace(from, to, fmt_mm(old + by)));
        }
    }
}

/// Byte ranges of the bare words from `start` up to the next parenthesis.
fn words_from(source: &str, start: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    let end = source[start..]
        .find(['(', ')'])
        .map_or(source.len(), |length| start + length);
    source[start..end].split_whitespace().map(move |word| {
        let from = word.as_ptr() as usize - source.as_ptr() as usize;
        (from, from + word.len())
    })
}

// ─── The checks on the candidate ──────────────────────────────────────────────

/// The move must not take a point past KiCad's limit, pins included.
fn check_range(after: &[SheetItem], block: &BTreeSet<usize>) -> Result<(), CallToolResult> {
    let moved = after.iter().filter(|item| block.contains(&item.index));
    for item in moved {
        if let Some((x, y)) = item.out_of_range() {
            let field = if x.abs() > SCHEMATIC_COORD_LIMIT_MM {
                "dx"
            } else {
                "dy"
            };
            return Err(invalid_arg(
                field,
                &format!(
                    "{} would land at ({x}, {y}), outside KiCad's schematic range of \
                     +-{SCHEMATIC_COORD_LIMIT_MM} mm",
                    item.describe()
                ),
            ));
        }
    }
    Ok(())
}

/// Items already past KiCad's limit: KiCad loads them at the limit, so their
/// saved position does not say what they touch.
fn clamped_items(items: &[SheetItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| {
            let (x, y) = item.out_of_range()?;
            Some(format!(
                "{} has a point at ({x}, {y}), outside KiCad's schematic range of \
                 +-{SCHEMATIC_COORD_LIMIT_MM} mm, so KiCad loads it somewhere else",
                item.describe()
            ))
        })
        .collect()
}

/// Items whose positions in the candidate are not the planned ones.
fn misplaced(
    before: &[SheetItem],
    after: &[SheetItem],
    block: &BTreeSet<usize>,
    offset: Offset,
) -> Vec<String> {
    if before.len() != after.len() {
        return vec!["the move would change which items are on the sheet".to_owned()];
    }
    let units = |points: &[(f64, f64)]| -> Vec<(i64, i64)> {
        points.iter().map(|&(x, y)| schematic_point(x, y)).collect()
    };
    // `schematic_point` clamps to the sheet, and an offset can be twice as wide.
    let whole = |mm: f64| (mm * UNITS_PER_MM).round() as i64;
    let (dx, dy) = (whole(offset.dx), whole(offset.dy));
    before
        .iter()
        .zip(after)
        .filter(|(old, new)| {
            let (dx, dy) = if block.contains(&old.index) {
                (dx, dy)
            } else {
                (0, 0)
            };
            let planned = |points: &[(f64, f64)]| -> Vec<(i64, i64)> {
                units(points)
                    .into_iter()
                    .map(|(x, y)| (x + dx, y + dy))
                    .collect()
            };
            planned(&old.positions) != units(&new.positions)
                || planned(&old.connections) != units(&new.connections)
        })
        .map(|(old, _)| {
            format!(
                "{} would not land exactly at its offset in KiCad's units",
                old.describe()
            )
        })
        .collect()
}

/// Every item outside the block must be the same node as before.
pub(super) fn outside_edits(
    before: &SexpNode,
    after: &SexpNode,
    block: &BTreeSet<usize>,
) -> Vec<String> {
    fn lists(tree: &SexpNode) -> impl Iterator<Item = &SexpNode> {
        tree.children()
            .unwrap_or_default()
            .iter()
            .filter(|node| node.children().is_some())
    }
    lists(before)
        .zip(lists(after))
        .enumerate()
        .filter(|(index, (old, new))| !block.contains(index) && *old != *new)
        .map(|(_, (old, _))| {
            format!(
                "the move would also change {}",
                old.head().unwrap_or("an item")
            )
        })
        .collect()
}

/// One reason per pair of a block item and an item that stays whose relation
/// the move changes, or may change. Stops once there are more than a refusal
/// lists.
fn connection_changes(
    before: &[SheetItem],
    after: &[SheetItem],
    block: &BTreeSet<usize>,
) -> Vec<String> {
    let pairs: Vec<(&SheetItem, &SheetItem)> = before.iter().zip(after).collect();
    let (moving, staying): (Vec<_>, Vec<_>) = pairs
        .into_iter()
        .partition(|(item, _)| block.contains(&item.index));
    let mut reasons = Vec::new();
    for (item, landed) in &moving {
        for (other, other_after) in &staying {
            if reasons.len() > REASON_LIMIT {
                return reasons;
            }
            if let Some((x, y)) = item.touches(other) {
                reasons.push(format!(
                    "the move would detach {} from {} at ({}, {})",
                    item.describe(),
                    other.describe(),
                    round6(x),
                    round6(y)
                ));
            } else if let Some((x, y)) = landed.touches(other_after) {
                reasons.push(format!(
                    "{} would touch {} at ({}, {})",
                    item.describe(),
                    other.describe(),
                    round6(x),
                    round6(y)
                ));
            }
            if may_change_rules(item, other, landed, other_after) {
                reasons.push(format!(
                    "the move may change whether a rule_area covers an item: {} moves, {} stays",
                    item.describe(),
                    other.describe()
                ));
            }
        }
    }
    reasons
}

fn may_change_rules(
    item: &SheetItem,
    other: &SheetItem,
    landed: &SheetItem,
    other_after: &SheetItem,
) -> bool {
    let changes = |area: &SheetItem, ruled: &SheetItem, area_after: &SheetItem, after| {
        let covered = area.covers(ruled);
        area.kind == "rule_area"
            && ruled.is_ruled()
            && (covered.is_none() || covered != area_after.covers(after))
    };
    changes(item, other, landed, other_after) || changes(other, item, other_after, landed)
}
