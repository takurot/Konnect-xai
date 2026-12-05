//! `annotate_schematic` (#454): Konnect's own annotator, because kicad-cli has
//! no `sch annotate`.
//!
//! The semantics are eeschema's Tools → Annotate defaults, pinned against
//! eeschema 10.0.5 on `tests/fixtures/annotate_duplicates*.kicad_sch`:
//!
//! - a `?` designator is numbered with the first free number for its prefix
//!   on its sheet instance, in ascending X (then Y);
//! - a designator that is already numbered is kept, so two symbols that share
//!   one are **reported**, never renumbered — unless `resolve_duplicates`
//!   asks for it, in which case the first in ascending X keeps the number and
//!   the rest get the first free one, which is what eeschema's "Reset existing
//!   annotations" produced on the fixture;
//! - a designator lives in two places, `(property "Reference" …)` and the
//!   `(instances …)` block, and both are written, as eeschema writes both;
//! - a `#`-prefixed designator is spelled the way eeschema spells it,
//!   `#PWR01`, `#PWR010`, `#PWR0100`: the prefix, a `0`, then the number.
//!
//! Every count in the response is derived from the committed file's readback,
//! never from the plan.

use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::outcome::{self, OutcomeStatus};
use konnect_sexp::{
    parse_sexp,
    schematic::{has_schematic_root, parse_subsymbol_unit},
    transaction::{commit_file_transaction_with_dependencies, FileTransition},
    writer::{apply_edits, find_enclosing_block, read_consistent, SexpEdit},
    SexpError, SexpNode,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tracing::info;

const OPERATION: &str = "annotate_schematic";

/// An optional boolean argument: absent or `null` is `false`; anything else
/// that is not a boolean is refused by name rather than read as a default.
pub(crate) fn opt_bool(args: &Value, key: &str) -> Result<bool, CallToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: key.to_string(),
                reason: "must be a boolean".to_string(),
            },
            format!("Argument '{key}' must be a boolean"),
        )),
    }
}

// ─── Model ────────────────────────────────────────────────────────────────────

/// One `(instances (project … (path … (reference …))))` entry of a placed symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathReference {
    pub project: String,
    pub path: String,
    pub reference: String,
}

/// A placed symbol as the annotator sees it: KiCad's ordering key, the property
/// designator, and the per-sheet-instance designators in its instances block.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlacedSymbol {
    pub uuid: String,
    pub lib_symbol: String,
    pub unit: u32,
    /// Units the embedded library definition declares (`Name_U_S` sub-symbols);
    /// `None` when the definition is missing from `lib_symbols`, in which case
    /// package identity cannot be proven.
    pub unit_count: Option<u32>,
    pub value: String,
    pub x: f64,
    pub y: f64,
    pub property_reference: String,
    pub paths: Vec<PathReference>,
}

/// Every placed symbol of a schematic, in file order.
///
/// Only the root's direct `symbol` children are placements; the definitions
/// under `lib_symbols` are nested one level down and carry no `lib_id`.
/// Unit count per embedded library definition, read from the `Name_U_S`
/// sub-symbol names KiCad writes under `lib_symbols`; a derived definition
/// (`extends`) takes its parent's count. A definition with no unit
/// sub-symbols is a single-unit part.
pub(super) fn lib_symbol_units(tree: &SexpNode) -> BTreeMap<String, u32> {
    let mut declared: BTreeMap<String, Option<u32>> = BTreeMap::new();
    let mut extends: BTreeMap<String, String> = BTreeMap::new();
    if let Some(lib) = tree.find("lib_symbols") {
        for definition in lib.find_all("symbol") {
            let Some(name) = definition.get(1).and_then(SexpNode::as_str) else {
                continue;
            };
            let max_unit = definition
                .find_all("symbol")
                .iter()
                .filter_map(|sub| sub.get(1).and_then(SexpNode::as_str))
                .filter_map(parse_subsymbol_unit)
                .filter(|&unit| unit >= 1)
                .max();
            if let Some(parent) = definition.find_str("extends") {
                extends.insert(name.to_string(), parent.to_string());
            }
            declared.insert(name.to_string(), max_unit);
        }
    }
    let mut out = BTreeMap::new();
    for name in declared.keys() {
        let mut current = name.clone();
        let mut seen = BTreeSet::new();
        let count = loop {
            if !seen.insert(current.clone()) {
                break 1;
            }
            match declared.get(&current) {
                Some(Some(units)) => break *units,
                Some(None) => match extends.get(&current) {
                    Some(parent) => current = parent.clone(),
                    None => break 1,
                },
                None => break 1,
            }
        };
        out.insert(name.clone(), count);
    }
    out
}

pub(crate) fn placed_symbols(tree: &SexpNode) -> Result<Vec<PlacedSymbol>, String> {
    let lib_units = lib_symbol_units(tree);
    let mut out = Vec::new();
    for node in tree.find_all("symbol") {
        let Some(lib_id) = node.find_str("lib_id") else {
            continue;
        };
        let lib_symbol = node.find_str("lib_name").unwrap_or(lib_id).to_string();
        let at = node
            .find("at")
            .ok_or_else(|| format!("a placed '{lib_id}' has no (at …)"))?;
        let (x, y) = match (at.get_f64(1), at.get_f64(2)) {
            (Some(x), Some(y)) => (x, y),
            _ => return Err(format!("a placed '{lib_id}' has a malformed (at …)")),
        };
        let unit = node.find_f64("unit").map(|u| u as u32).unwrap_or(1);
        let uuid = node
            .find_str("uuid")
            .ok_or_else(|| format!("the '{lib_id}' at ({x}, {y}) has no uuid"))?
            .to_string();
        let property = |name: &str| {
            node.find_all("property")
                .into_iter()
                .find(|property| property.get(1).and_then(SexpNode::as_str) == Some(name))
                .and_then(|property| property.get(2))
                .and_then(SexpNode::as_str)
                .map(str::to_string)
        };
        let property_reference = property("Reference")
            .ok_or_else(|| format!("symbol {uuid} has no Reference property"))?;
        let value = property("Value").unwrap_or_default();
        let mut paths = Vec::new();
        if let Some(instances) = node.find("instances") {
            for project in instances.find_all("project") {
                let project_name = project
                    .get(1)
                    .and_then(SexpNode::as_str)
                    .unwrap_or_default()
                    .to_string();
                for path in project.find_all("path") {
                    let Some(path_name) = path.get(1).and_then(SexpNode::as_str) else {
                        continue;
                    };
                    let reference = path
                        .find_str("reference")
                        .ok_or_else(|| {
                            format!("symbol {uuid} has an instance path without a reference")
                        })?
                        .to_string();
                    paths.push(PathReference {
                        project: project_name.clone(),
                        path: path_name.to_string(),
                        reference,
                    });
                }
            }
        }
        out.push(PlacedSymbol {
            uuid,
            unit_count: lib_units.get(&lib_symbol).copied(),
            lib_symbol,
            unit,
            value,
            x,
            y,
            property_reference,
            paths,
        });
    }
    Ok(out)
}

// ─── Designators ──────────────────────────────────────────────────────────────

/// A designator split the way eeschema splits it: the letters (and any `#`)
/// in front, the number behind. `None` is unannotated: a trailing `?`, or no
/// number at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Designator {
    pub prefix: String,
    pub number: Option<u32>,
}

pub(crate) fn parse_designator(reference: &str) -> Designator {
    let unannotated = reference.ends_with('?');
    let trimmed = reference.trim_end_matches('?');
    let prefix_len = trimmed.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let number = if unannotated {
        None
    } else {
        trimmed[prefix_len..].parse::<u32>().ok()
    };
    Designator {
        prefix: trimmed[..prefix_len].to_string(),
        number,
    }
}

/// Spell a designator the way eeschema does. Power-style prefixes get a `0`
/// between prefix and number: eeschema writes `#PWR01`, `#PWR010`, `#PWR0100`
/// (every KiCad demo agrees), never `#PWR1` or `#PWR001`.
pub(crate) fn format_designator(prefix: &str, number: u32) -> String {
    if prefix.starts_with('#') {
        format!("{prefix}0{number}")
    } else {
        format!("{prefix}{number}")
    }
}

// ─── Plan ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Assignment {
    pub uuid: String,
    pub unit: u32,
    pub project: String,
    pub path: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct DuplicateGroup {
    pub reference: String,
    pub project: String,
    pub paths: Vec<String>,
    pub uuids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Unresolved {
    pub reference: String,
    pub project: String,
    pub paths: Vec<String>,
    pub uuids: Vec<String>,
    pub reason: String,
}

/// A symbol whose instance records name other projects but not the selected
/// one: outside this annotation, and left exactly as found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OutsideProject {
    pub uuid: String,
    pub reference: String,
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AnnotationPlan {
    pub project: String,
    pub paths: Vec<String>,
    pub unannotated_before: usize,
    pub duplicates_before: Vec<DuplicateGroup>,
    pub assignments: Vec<Assignment>,
    pub unresolved: Vec<Unresolved>,
    pub outside_project: Vec<OutsideProject>,
    #[serde(skip)]
    preserve_shared_reference: bool,
}

const REASON_DUPLICATE: &str = "duplicate designator in this project; set resolve_duplicates \
                                to keep the first in ascending X and renumber the rest";
const REASON_AMBIGUOUS: &str = "shared by different library symbols, at least one of them \
                                multi-unit; whether these are separate parts or units of one \
                                package is not proven, so nothing is renumbered";
const REASON_UNPROVEN_PACKAGE: &str =
    "units of one multi-unit part share this designator but do not form one package (a unit \
     repeats, is out of range, or the values differ); which units belong together is not \
     proven, so nothing is renumbered";
const REASON_UNPROVEN_NEW_PACKAGE: &str =
    "unannotated units of one multi-unit part on this sheet instance form more than one \
     package; which units belong together is not proven, so they stay unannotated";
const REASON_NO_DEFINITION: &str =
    "the library definition is missing from lib_symbols, so the unit count and package \
     identity cannot be proven; nothing is renumbered";
const REASON_NO_INSTANCE: &str =
    "no (instances …) entry ties this symbol to a sheet instance, so it \
                                  is left alone";

/// What a set of placements sharing one designator provably is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Identity {
    /// The units of one multi-unit package: not a duplicate.
    OnePackage,
    /// Distinct single-unit parts: duplicates that can be renumbered
    /// placement by placement without dismantling anything.
    SeparateParts,
    /// Neither is proven; renumbering could split a package.
    Unproven(&'static str),
}

fn package_identity(members: &[&PlacedSymbol]) -> Identity {
    let Some(first) = members.first() else {
        return Identity::OnePackage;
    };
    let libraries: BTreeSet<&str> = members.iter().map(|m| m.lib_symbol.as_str()).collect();
    let units: BTreeSet<u32> = members.iter().map(|m| m.unit).collect();
    let all_single = members
        .iter()
        .all(|m| m.unit_count == Some(1) && m.unit == 1);
    if libraries.len() > 1 {
        return if all_single {
            Identity::SeparateParts
        } else {
            Identity::Unproven(REASON_AMBIGUOUS)
        };
    }
    match first.unit_count {
        None => Identity::Unproven(REASON_NO_DEFINITION),
        Some(1) => {
            if all_single {
                Identity::SeparateParts
            } else {
                Identity::Unproven(REASON_UNPROVEN_PACKAGE)
            }
        }
        Some(count) => {
            let same_value = members.iter().all(|m| m.value == first.value);
            let in_range = units.iter().all(|unit| (1..=count).contains(unit));
            if same_value && in_range && units.len() == members.len() {
                Identity::OnePackage
            } else {
                Identity::Unproven(REASON_UNPROVEN_PACKAGE)
            }
        }
    }
}

/// Verify the common package identity for placements sharing one number.
pub(crate) fn one_package(members: &[&PlacedSymbol]) -> bool {
    let first = members.first();
    members
        .iter()
        .all(|item| first.is_none_or(|first| first.unit_count == item.unit_count))
        && package_identity(members) == Identity::OnePackage
}

/// eeschema's annotation order: ascending X, then Y; the uuid only breaks an
/// exact tie so the result is deterministic.
fn kicad_order(a: &PlacedSymbol, b: &PlacedSymbol) -> std::cmp::Ordering {
    a.x.total_cmp(&b.x)
        .then(a.y.total_cmp(&b.y))
        .then_with(|| a.uuid.cmp(&b.uuid))
}

fn distinct_paths(symbols: &[PlacedSymbol], entries: &[(usize, usize)]) -> Vec<String> {
    entries
        .iter()
        .map(|&(si, pi)| symbols[si].paths[pi].path.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// (symbol index, path index) into the placed symbols.
type Entry = (usize, usize);
/// One number to hand out: the sheet instance path, the leftmost member's
/// symbol index for ordering, and every entry that receives the number.
type Allocation = (String, usize, Vec<Entry>);
/// (path, prefix, library symbol, value): the unannotated placements that
/// could be the units of one package.
type NewGroupKey = (String, String, String, String);

/// Plan the annotation of one project's instance records.
///
/// References are unique across the whole project (KiCad's flat list), so
/// numbers are reserved per project across every sheet instance in the file,
/// and a designator shared across instances is a duplicate unless it is the
/// units of one package. Instance records of other projects are never planned
/// or edited. Numbers used on the project's other sheets arrive through
/// `reserved` (see [`inspect_sheets`]); duplicates that already
/// exist across files are not detected here — annotating a whole hierarchy
/// from its root is #463.
#[cfg(test)]
pub(crate) fn plan_annotation(
    symbols: &[PlacedSymbol],
    project: &str,
    resolve_duplicates: bool,
) -> AnnotationPlan {
    plan_annotation_reserving(
        symbols,
        project,
        &Reserved::default(),
        &PlacementOrder::default(),
        resolve_duplicates,
    )
}

/// Numbers in use per prefix on the project's other sheets, so the file being
/// annotated cannot hand out a number the root or a sibling sheet already
/// owns.
pub(crate) type Reserved = BTreeMap<String, BTreeSet<u32>>;

fn plan_annotation_reserving(
    symbols: &[PlacedSymbol],
    project: &str,
    reserved: &Reserved,
    placement: &PlacementOrder,
    resolve_duplicates: bool,
) -> AnnotationPlan {
    let mut plan = AnnotationPlan {
        project: project.to_string(),
        ..AnnotationPlan::default()
    };

    // Entries of the selected project in saved file order.
    let mut entries: Vec<(usize, usize)> = Vec::new();
    for (si, symbol) in symbols.iter().enumerate() {
        if symbol.paths.is_empty() {
            plan.unresolved.push(Unresolved {
                reference: symbol.property_reference.clone(),
                project: project.to_string(),
                paths: Vec::new(),
                uuids: vec![symbol.uuid.clone()],
                reason: REASON_NO_INSTANCE.to_string(),
            });
            continue;
        }
        let mut own = false;
        for (pi, entry) in symbol.paths.iter().enumerate() {
            if entry.project == project {
                entries.push((si, pi));
                own = true;
            }
        }
        if !own {
            plan.outside_project.push(OutsideProject {
                uuid: symbol.uuid.clone(),
                reference: symbol.property_reference.clone(),
                projects: symbol
                    .paths
                    .iter()
                    .map(|p| p.project.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            });
        }
    }
    let mut saved_order = BTreeMap::new();
    for (index, &(symbol, entry)) in entries.iter().enumerate() {
        saved_order
            .entry(symbols[symbol].paths[entry].path.as_str())
            .or_insert(index);
    }
    let by_placement = |a: &str, b: &str| match (placement.get(a), placement.get(b)) {
        (Some(a), Some(b)) => compare_pages(a.page.as_deref(), b.page.as_deref())
            .then_with(|| a.hierarchy.cmp(&b.hierarchy)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => saved_order.get(a).cmp(&saved_order.get(b)),
    };
    plan.paths = distinct_paths(symbols, &entries);
    plan.paths.sort_by(|a, b| by_placement(a, b));

    // Numbers in use anywhere in the project, per prefix: the other sheets'
    // first, then every instance in this file.
    let mut used: BTreeMap<String, BTreeSet<u32>> = reserved.clone();
    let mut groups: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    let mut unannotated: Vec<(usize, usize)> = Vec::new();
    for &(si, pi) in &entries {
        let reference = symbols[si].paths[pi].reference.as_str();
        match parse_designator(reference).number {
            Some(number) => {
                used.entry(parse_designator(reference).prefix)
                    .or_default()
                    .insert(number);
                groups.entry(reference).or_default().push((si, pi));
            }
            None => {
                plan.unannotated_before += 1;
                unannotated.push((si, pi));
            }
        }
    }

    // An allocation takes one number: a single placement, or every unit of a
    // proven package. Ordered by path, then eeschema's X order of the
    // leftmost member.
    let mut allocations: Vec<Allocation> = Vec::new();

    for (reference, members) in &groups {
        if members.len() < 2 {
            continue;
        }
        let placed: Vec<&PlacedSymbol> = members.iter().map(|&(si, _)| &symbols[si]).collect();
        let identity = package_identity(&placed);
        if identity == Identity::OnePackage {
            continue;
        }
        let mut ordered = members.clone();
        ordered.sort_by(|a, b| {
            by_placement(&symbols[a.0].paths[a.1].path, &symbols[b.0].paths[b.1].path)
                .then_with(|| kicad_order(&symbols[a.0], &symbols[b.0]))
        });
        let uuids: Vec<String> = ordered
            .iter()
            .map(|&(si, _)| symbols[si].uuid.clone())
            .collect();
        let paths = distinct_paths(symbols, &ordered);
        plan.duplicates_before.push(DuplicateGroup {
            reference: reference.to_string(),
            project: project.to_string(),
            paths: paths.clone(),
            uuids: uuids.clone(),
        });
        match identity {
            Identity::Unproven(reason) => plan.unresolved.push(Unresolved {
                reference: reference.to_string(),
                project: project.to_string(),
                paths,
                uuids,
                reason: reason.to_string(),
            }),
            Identity::SeparateParts if resolve_duplicates => {
                for (si, pi) in ordered.into_iter().skip(1) {
                    allocations.push((symbols[si].paths[pi].path.clone(), si, vec![(si, pi)]));
                }
            }
            Identity::SeparateParts => plan.unresolved.push(Unresolved {
                reference: reference.to_string(),
                project: project.to_string(),
                paths,
                uuids,
                reason: REASON_DUPLICATE.to_string(),
            }),
            Identity::OnePackage => unreachable!("handled above"),
        }
    }

    // Unannotated placements: the units of one multi-unit part on one sheet
    // instance (same definition and value) are one package when their units
    // are distinct; otherwise which units belong together is a guess, and
    // eeschema's guess is not reproduced here.
    let mut new_groups: BTreeMap<NewGroupKey, Vec<Entry>> = BTreeMap::new();
    for (si, pi) in unannotated {
        let symbol = &symbols[si];
        let key = (
            symbol.paths[pi].path.clone(),
            parse_designator(&symbol.paths[pi].reference).prefix,
            symbol.lib_symbol.clone(),
            symbol.value.clone(),
        );
        new_groups.entry(key).or_default().push((si, pi));
    }
    for ((path, _, _, _), members) in new_groups {
        let count = symbols[members[0].0].unit_count;
        let units: BTreeSet<u32> = members.iter().map(|&(si, _)| symbols[si].unit).collect();
        let one_package = match count {
            Some(count) if count >= 2 => {
                units.len() == members.len() && units.iter().all(|u| (1..=count).contains(u))
            }
            _ => false,
        };
        if one_package {
            let leftmost = members
                .iter()
                .map(|&(si, _)| si)
                .min_by(|&a, &b| kicad_order(&symbols[a], &symbols[b]))
                .unwrap_or(members[0].0);
            allocations.push((path, leftmost, members));
        } else if count.is_some_and(|count| count >= 2) {
            let mut ordered = members.clone();
            ordered.sort_by(|a, b| kicad_order(&symbols[a.0], &symbols[b.0]));
            plan.unresolved.push(Unresolved {
                reference: symbols[ordered[0].0].paths[ordered[0].1].reference.clone(),
                project: project.to_string(),
                paths: vec![path.clone()],
                uuids: ordered
                    .iter()
                    .map(|&(si, _)| symbols[si].uuid.clone())
                    .collect(),
                reason: REASON_UNPROVEN_NEW_PACKAGE.to_string(),
            });
        } else {
            for (si, pi) in members {
                allocations.push((path.clone(), si, vec![(si, pi)]));
            }
        }
    }

    allocations.sort_by(|a, b| {
        by_placement(&a.0, &b.0).then_with(|| kicad_order(&symbols[a.1], &symbols[b.1]))
    });
    for (path, _, members) in allocations {
        let prefix = parse_designator(&symbols[members[0].0].paths[members[0].1].reference).prefix;
        let taken = used.entry(prefix.clone()).or_default();
        let number = (1u32..).find(|n| !taken.contains(n)).unwrap_or(1);
        taken.insert(number);
        let to = format_designator(&prefix, number);
        for (si, pi) in members {
            let symbol = &symbols[si];
            plan.assignments.push(Assignment {
                uuid: symbol.uuid.clone(),
                unit: symbol.unit,
                project: project.to_string(),
                path: path.clone(),
                from: symbol.paths[pi].reference.clone(),
                to: to.clone(),
            });
        }
    }
    plan
}

// ─── Edits ────────────────────────────────────────────────────────────────────

/// Byte range of the placed `(symbol …)` block carrying `uuid`.
pub(crate) fn symbol_block(content: &str, uuid: &str) -> Result<(usize, usize), String> {
    let needle = format!("(uuid \"{uuid}\")");
    let pos = content
        .find(&needle)
        .ok_or_else(|| format!("symbol {uuid} is not in the file"))?;
    let (start, end) = find_enclosing_block(content, "symbol", pos)
        .ok_or_else(|| format!("symbol {uuid} has no enclosing (symbol …) block"))?;
    if !content[start..end].contains("(lib_id ") {
        return Err(format!(
            "symbol {uuid} resolved to a library definition, not a placement"
        ));
    }
    Ok((start, end))
}

/// The property a symbol shows after its assignments.
///
/// In a reused sheet the property carries the designator of whichever sheet
/// instance eeschema last displayed, which need not be the first instance
/// path in the file (the `multichannel` demo has `#PWR016` in the property
/// and `#PWR024` on its first path). So the property follows the instance
/// whose designator it currently shows, and is otherwise left alone.
fn property_after(
    symbol: &PlacedSymbol,
    assignments: &[&Assignment],
    preserve_shared_reference: bool,
) -> String {
    if preserve_shared_reference
        && symbol.paths.iter().any(|row| {
            row.reference == symbol.property_reference
                && !assignments.iter().any(|assignment| {
                    assignment.project == row.project && assignment.path == row.path
                })
        })
    {
        return symbol.property_reference.clone();
    }
    assignments
        .iter()
        .find(|a| a.from == symbol.property_reference)
        .map(|a| a.to.clone())
        .unwrap_or_else(|| symbol.property_reference.clone())
}

/// Replace the quoted value that follows `needle` inside `block` (an absolute
/// byte range of `content`), demanding exactly one occurrence.
fn replace_quoted_after(
    content: &str,
    block: (usize, usize),
    needle: &str,
    replacement: &str,
    what: &str,
) -> Result<SexpEdit, String> {
    let text = &content[block.0..block.1];
    let mut hits = text.match_indices(needle);
    let (rel, _) = hits
        .next()
        .ok_or_else(|| format!("{what}: '{needle}' not found in the symbol block"))?;
    if hits.next().is_some() {
        return Err(format!(
            "{what}: '{needle}' occurs more than once in the symbol block"
        ));
    }
    let value_start = block.0 + rel + needle.len();
    let value_len = content[value_start..]
        .find('"')
        .ok_or_else(|| format!("{what}: unterminated value after '{needle}'"))?;
    Ok(SexpEdit::replace(
        value_start,
        value_start + value_len,
        replacement.to_string(),
    ))
}

/// The byte edits that realise `plan` on `content`: for every assigned symbol,
/// the `(reference …)` of each assigned sheet instance and, when it changes,
/// the `(property "Reference" …)`.
pub(crate) fn plan_edits(
    content: &str,
    symbols: &[PlacedSymbol],
    plan: &AnnotationPlan,
) -> Result<Vec<SexpEdit>, String> {
    let mut by_uuid: BTreeMap<&str, Vec<&Assignment>> = BTreeMap::new();
    for assignment in &plan.assignments {
        by_uuid
            .entry(assignment.uuid.as_str())
            .or_default()
            .push(assignment);
    }
    let mut edits = Vec::new();
    for (uuid, assignments) in by_uuid {
        let symbol = symbols
            .iter()
            .find(|s| s.uuid == uuid)
            .ok_or_else(|| format!("assignment for unknown symbol {uuid}"))?;
        let block = symbol_block(content, uuid)?;
        for assignment in &assignments {
            // The instance entry is addressed by project first, then path: two
            // projects sharing a sheet share its path strings.
            let project_needle = format!("(project \"{}\"", assignment.project);
            let rel = content[block.0..block.1]
                .find(&project_needle)
                .ok_or_else(|| {
                    format!(
                        "symbol {uuid} has no instance records for project '{}'",
                        assignment.project
                    )
                })?;
            let project_block = find_enclosing_block(content, "project", block.0 + rel + 1)
                .ok_or_else(|| format!("symbol {uuid}: instance project block not found"))?;
            let path_needle = format!("(path \"{}\"", assignment.path);
            let rel = content[project_block.0..project_block.1]
                .find(&path_needle)
                .ok_or_else(|| {
                    format!(
                        "symbol {uuid} has no instance path '{}' in project '{}'",
                        assignment.path, assignment.project
                    )
                })?;
            let path_block = find_enclosing_block(content, "path", project_block.0 + rel + 1)
                .ok_or_else(|| format!("symbol {uuid}: instance path block not found"))?;
            edits.push(replace_quoted_after(
                content,
                path_block,
                "(reference \"",
                &assignment.to,
                &format!("symbol {uuid} instance '{}'", assignment.path),
            )?);
        }
        let property = property_after(symbol, &assignments, plan.preserve_shared_reference);
        if property != symbol.property_reference {
            edits.push(replace_quoted_after(
                content,
                block,
                "(property \"Reference\" \"",
                &property,
                &format!("symbol {uuid} Reference property"),
            )?);
        }
    }
    Ok(edits)
}

/// Prove that `after` is `before` with exactly the plan's assignments applied:
/// every assigned instance shows its new designator, every other instance and
/// every property is as expected, and no symbol appeared or vanished.
pub(crate) fn verify_applied(
    before: &[PlacedSymbol],
    after: &[PlacedSymbol],
    plan: &AnnotationPlan,
) -> Result<(), String> {
    if before.len() != after.len() {
        return Err(format!(
            "symbol count changed from {} to {}",
            before.len(),
            after.len()
        ));
    }
    let assigned: BTreeMap<(&str, &str, &str), &Assignment> = plan
        .assignments
        .iter()
        .map(|a| ((a.uuid.as_str(), a.project.as_str(), a.path.as_str()), a))
        .collect();
    for symbol in before {
        let observed = after
            .iter()
            .find(|s| s.uuid == symbol.uuid)
            .ok_or_else(|| format!("symbol {} vanished", symbol.uuid))?;
        if observed.paths.len() != symbol.paths.len() {
            return Err(format!(
                "symbol {} lost or gained an instance path",
                symbol.uuid
            ));
        }
        for entry in &symbol.paths {
            let expected = assigned
                .get(&(
                    symbol.uuid.as_str(),
                    entry.project.as_str(),
                    entry.path.as_str(),
                ))
                .map(|a| a.to.as_str())
                .unwrap_or(entry.reference.as_str());
            let got = observed
                .paths
                .iter()
                .find(|p| p.project == entry.project && p.path == entry.path)
                .map(|p| p.reference.as_str())
                .ok_or_else(|| {
                    format!(
                        "symbol {} lost instance path '{}' of project '{}'",
                        symbol.uuid, entry.path, entry.project
                    )
                })?;
            if got != expected {
                return Err(format!(
                    "symbol {} on '{}' ({}) reads '{got}', expected '{expected}'",
                    symbol.uuid, entry.path, entry.project
                ));
            }
        }
        let own: Vec<&Assignment> = plan
            .assignments
            .iter()
            .filter(|a| a.uuid == symbol.uuid)
            .collect();
        let expected_property = property_after(symbol, &own, plan.preserve_shared_reference);
        if observed.property_reference != expected_property {
            return Err(format!(
                "symbol {} Reference property reads '{}', expected '{expected_property}'",
                symbol.uuid, observed.property_reference
            ));
        }
    }
    Ok(())
}

// ─── Run ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub(crate) struct AnnotateOptions {
    pub resolve_duplicates: bool,
    pub dry_run: bool,
    /// Project whose instance records are annotated; `None` resolves it from
    /// the schematic's owner (its `.kicad_pro`) or the only project named.
    pub project: Option<String>,
}

pub(crate) fn opt_string(args: &Value, key: &str) -> Result<Option<String>, CallToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: key.to_string(),
                reason: "must be a string".to_string(),
            },
            format!("Argument '{key}' must be a string"),
        )),
    }
}

/// The project whose instance records this call annotates: the explicit
/// argument, else the schematic's owning project (#189's sheet-tree rule),
/// else the only project the file names. Anything ambiguous is refused with
/// the candidates, so another project's records are never edited by accident.
/// The selected project and, when ownership is proven through a `.kicad_pro`
/// and its sheet tree, the root schematic that tree hangs from.
fn select_project(
    path: &Path,
    symbols: &[PlacedSymbol],
    requested: Option<&str>,
    require_proven_owner: bool,
) -> Result<(String, Option<std::path::PathBuf>), CallToolResult> {
    let named: Vec<String> = symbols
        .iter()
        .flat_map(|s| s.paths.iter().map(|p| p.project.clone()))
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let refuse = |reason: String| {
        CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: "project".to_string(),
                reason: reason.clone(),
            },
            format!(
                "Cannot decide which project's instance records to annotate: {reason}. \
                 Pass project to choose one of {named:?}."
            ),
        )
    };
    // Naming a project cannot make unreadable files' numbers visible, so the
    // only advice is to fix them.
    let refuse_unreadable = |reason: String, unreadable: Vec<String>| {
        let reason = format!(
            "{reason} These files could not be read: {}",
            unreadable.join("; ")
        );
        CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: "project".to_string(),
                reason: reason.clone(),
            },
            format!(
                "Cannot decide which project's instance records to annotate: {reason}. \
                 Fix each listed file, then run the call again; nothing was written."
            ),
        )
    };
    // Ownership is consulted even for an explicit project: it is what makes
    // the other sheets' numbers visible. Unproven ownership with a named
    // project still surveys that project's sheets when exactly one candidate
    // `.kicad_pro` carries the name, so a broken sheet blocks the write.
    let mut fallback = None;
    let owner = match crate::tools::resolve_schematic_ownership(path) {
        Ok(owner) => owner,
        Err(error) if requested.is_some() && !require_proven_owner => {
            fallback = requested.and_then(|project| candidate_project_file(path, project));
            if let Some(file) = fallback.as_deref() {
                if saved_roots(path, Some(file)).is_err() {
                    return Err(refuse_unreadable(
                        format!("project ownership is not proven: {error}"),
                        vec![unreadable_project(file)],
                    ));
                }
            }
            info!(
                "[annotate] project ownership not proven ({error}); surveying {:?}",
                fallback.as_deref().unwrap_or(path)
            );
            None
        }
        Err(error) => {
            let names: Vec<&str> = requested
                .into_iter()
                .chain(named.iter().map(String::as_str))
                .collect();
            let unreadable = unreadable_in_candidates(path, &names);
            let reason = format!("project ownership is not proven: {error}");
            return Err(if unreadable.is_empty() {
                refuse(reason)
            } else {
                refuse_unreadable(reason, unreadable)
            });
        }
    };
    let owner_stem = owner.as_ref().map(|owner| {
        owner
            .project_file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    if let Some((requested, owner)) = requested
        .zip(owner_stem.as_deref())
        .filter(|(requested, owner)| require_proven_owner && requested != owner)
    {
        return Err(refuse(format!(
            "saved project '{requested}' does not own this schematic; the owner is '{owner}'"
        )));
    }
    let root_for = |project: &str| {
        owner
            .as_ref()
            .filter(|_| owner_stem.as_deref() == Some(project))
            .map(|owner| owner.project_file.clone())
            .or_else(|| fallback.clone().filter(|_| requested == Some(project)))
    };
    if named.is_empty() && requested.is_none() {
        return Ok((
            owner_stem.unwrap_or_default(),
            owner.map(|owner| owner.project_file),
        ));
    }
    if let Some(requested) = requested {
        return if named.iter().any(|n| n == requested)
            || (named.is_empty() && owner_stem.as_deref() == Some(requested))
        {
            Ok((requested.to_string(), root_for(requested)))
        } else {
            Err(refuse(format!(
                "'{requested}' is not among the projects named by {}'s instance records",
                path.display()
            )))
        };
    }
    match (owner_stem.as_deref(), named.len()) {
        (Some(stem), _) if named.iter().any(|n| n == stem) => {
            let root = root_for(stem);
            Ok((stem.to_string(), root))
        }
        (Some(stem), _) => Err(refuse(format!(
            "the schematic belongs to project '{stem}' but its instance records name {named:?}"
        ))),
        (None, 1) => Ok((named[0].clone(), None)),
        (None, _) => Err(refuse(format!(
            "no .kicad_pro owns this schematic and its instance records name several \
             projects: {named:?}"
        ))),
    }
}

/// The one candidate `.kicad_pro` named `project`, if exactly one exists.
fn candidate_project_file(path: &Path, project: &str) -> Option<PathBuf> {
    let candidates = super::schematic_project_candidates(path).ok()?;
    let mut named = candidates
        .into_iter()
        .filter(|file| file.file_stem().and_then(|stem| stem.to_str()) == Some(project));
    let file = named.next()?;
    named.next().is_none().then_some(file)
}

fn unreadable_project(file: &Path) -> String {
    format!("{}: is not a readable KiCad project", file.display())
}

/// `"<sheet>: <why>"` for each unreadable sheet of the candidate projects
/// with one of `names`: what keeps ownership from being proven.
fn unreadable_in_candidates(path: &Path, names: &[&str]) -> Vec<String> {
    let Ok(candidates) = super::schematic_project_candidates(path) else {
        return Vec::new();
    };
    candidates
        .iter()
        .filter_map(|file| {
            let stem = file.file_stem()?.to_str()?;
            if !names.contains(&stem) {
                return None;
            }
            Some(match saved_roots(path, Some(file)) {
                Ok((roots, _)) => inspect_sheets(&roots, path, stem).unreadable_reasons(),
                Err(_) => vec![unreadable_project(file)],
            })
        })
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

type SheetRoot = (PathBuf, Option<String>);
type ProjectInput = (PathBuf, String);

#[derive(Default)]
struct SheetSurvey {
    reserved: Reserved,
    consulted: Vec<String>,
    /// Keyed by canonical path, so two spellings of one file count once.
    unreadable: BTreeMap<PathBuf, UnreadableSheet>,
    unannotated: Vec<OtherSheet>,
    trees: BTreeMap<PathBuf, SexpNode>,
    sources: BTreeMap<PathBuf, String>,
    displays: BTreeMap<PathBuf, String>,
    offer_recovery: bool,
}

/// A sheet whose numbers cannot be reserved, and why.
struct UnreadableSheet {
    display: String,
    reason: String,
}

impl SheetSurvey {
    fn mark_unreadable(&mut self, canonical: PathBuf, display: String, reason: String) {
        self.unreadable
            .entry(canonical)
            .or_insert(UnreadableSheet { display, reason });
    }

    fn unreadable_paths(&self) -> Vec<&str> {
        self.unreadable
            .values()
            .map(|sheet| sheet.display.as_str())
            .collect()
    }

    /// One `"<sheet>: <why>"` entry per sheet; a write is refused while any
    /// would apply.
    fn unreadable_reasons(&self) -> Vec<String> {
        self.unreadable
            .values()
            .map(|sheet| format!("{}: {}", sheet.display, sheet.reason))
            .collect()
    }
}

#[derive(Serialize)]
struct OtherSheet {
    schematic: String,
    unannotated_instances: usize,
}

struct SavedPlacement {
    page: Option<String>,
    hierarchy: Vec<usize>,
}

type PlacementOrder = BTreeMap<String, SavedPlacement>;

fn canonical_file(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn sheet_file(sheet: &SexpNode) -> Option<&str> {
    sheet.find_all("property").into_iter().find_map(|property| {
        let name = property.get(1)?.as_str()?;
        if name.eq_ignore_ascii_case("Sheetfile") || name.eq_ignore_ascii_case("Sheet file") {
            property.get(2)?.as_str()
        } else {
            None
        }
    })
}

fn saved_roots(
    path: &Path,
    project_file: Option<&Path>,
) -> Result<(Vec<SheetRoot>, Option<ProjectInput>), CallToolResult> {
    let Some(project_file) = project_file else {
        return Ok((vec![(path.to_path_buf(), None)], None));
    };
    let refusal = |error: &dyn std::fmt::Display| {
        CallToolResult::error(format!("Cannot read the project roots: {error}"))
    };
    let source = read_consistent(project_file).map_err(|error| refusal(&error))?;
    let roots =
        super::project_schematic_roots(project_file, &source).map_err(|error| refusal(&error))?;
    Ok((roots, Some((canonical_file(project_file), source))))
}

/// Inspect saved files without changing them. A repeat of a physical sheet
/// is consulted once; its saved rows already identify every logical instance.
fn inspect_sheets(roots: &[SheetRoot], path: &Path, project: &str) -> SheetSurvey {
    let mut survey = SheetSurvey::default();
    let target = canonical_file(path);
    let mut stack: Vec<_> = roots
        .iter()
        .rev()
        .map(|(file, _)| (file.clone(), Vec::new()))
        .collect();
    let mut seen = BTreeSet::new();
    while let Some((file, mut ancestors)) = stack.pop() {
        let canonical = canonical_file(&file);
        let display = file.display().to_string();
        let parent = || {
            ancestors
                .last()
                .and_then(|parent| survey.displays.get(parent))
                .cloned()
                .unwrap_or_default()
        };
        if ancestors.contains(&canonical) {
            let reason = format!("referenced recursively from {}", parent());
            survey.mark_unreadable(canonical, display, reason);
            continue;
        }
        if ancestors.len() > super::sch_hierarchy::MAX_HIERARCHY_DEPTH {
            let reason = format!(
                "nested deeper than {} sheets below {}",
                super::sch_hierarchy::MAX_HIERARCHY_DEPTH,
                parent()
            );
            survey.mark_unreadable(canonical, display, reason);
            continue;
        }
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let source = match read_consistent(&file) {
            Ok(source) => source,
            Err(SexpError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                survey.mark_unreadable(canonical, display, "not found".into());
                continue;
            }
            Err(_) => {
                survey.mark_unreadable(canonical, display, "cannot be read".into());
                continue;
            }
        };
        let Some(tree) = parse_sexp(&source)
            .ok()
            .filter(|tree| tree.head() == Some("kicad_sch"))
        else {
            survey.mark_unreadable(canonical, display, "is not a KiCad schematic".into());
            continue;
        };
        ancestors.push(canonical.clone());
        let directory = file.parent().unwrap_or_else(|| Path::new("."));
        for child in tree
            .find_all("sheet")
            .into_iter()
            .rev()
            .filter_map(sheet_file)
        {
            stack.push((directory.join(child), ancestors.clone()));
        }
        if canonical != target {
            match placed_symbols(&tree) {
                Ok(symbols) => {
                    let mut unannotated_instances = 0;
                    for row in symbols
                        .iter()
                        .flat_map(|symbol| &symbol.paths)
                        .filter(|row| project.is_empty() || row.project == project)
                    {
                        let designator = parse_designator(&row.reference);
                        if let Some(number) = designator.number {
                            survey
                                .reserved
                                .entry(designator.prefix)
                                .or_default()
                                .insert(number);
                        } else {
                            unannotated_instances += 1;
                        }
                    }
                    if unannotated_instances > 0 {
                        survey.unannotated.push(OtherSheet {
                            schematic: display.clone(),
                            unannotated_instances,
                        });
                    }
                    survey.consulted.push(display.clone());
                }
                Err(_) => {
                    survey.mark_unreadable(
                        canonical.clone(),
                        display.clone(),
                        "its symbols cannot be read".into(),
                    );
                }
            }
        }
        survey.sources.insert(canonical.clone(), source);
        survey.displays.insert(canonical.clone(), display);
        survey.trees.insert(canonical, tree);
    }
    survey
}

#[cfg(test)]
fn reserved_on_other_sheets(
    root: &Path,
    target: &Path,
    project: &str,
) -> (Reserved, Vec<String>, Vec<String>) {
    let survey = inspect_sheets(&[(root.to_path_buf(), None)], target, project);
    let unreadable = survey
        .unreadable_paths()
        .into_iter()
        .map(str::to_owned)
        .collect();
    (survey.reserved, survey.consulted, unreadable)
}

/// Numeric pages precede text pages. Compare digit runs in text naturally,
/// so a page labelled A2 also precedes A10.
fn compare_pages(a: Option<&str>, b: Option<&str>) -> Ordering {
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        (Some(_), None) => return Ordering::Less,
        (None, Some(_)) => return Ordering::Greater,
        (None, None) => return Ordering::Equal,
    };
    match (a.parse::<i64>(), b.parse::<i64>()) {
        (Ok(a), Ok(b)) => return a.cmp(&b),
        (Ok(_), Err(_)) => return Ordering::Less,
        (Err(_), Ok(_)) => return Ordering::Greater,
        (Err(_), Err(_)) => {}
    }
    let same_kind = |a: &u8, b: &u8| a.is_ascii_digit() == b.is_ascii_digit();
    let mut a = a.as_bytes().chunk_by(same_kind);
    let mut b = b.as_bytes().chunk_by(same_kind);
    loop {
        match (a.next(), b.next()) {
            (Some(a), Some(b)) => {
                let result = if a[0].is_ascii_digit() && b[0].is_ascii_digit() {
                    let a = &a[a.iter().take_while(|&&c| c == b'0').count()..];
                    let b = &b[b.iter().take_while(|&&c| c == b'0').count()..];
                    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
                } else {
                    a.cmp(b)
                };
                if !result.is_eq() {
                    return result;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

fn saved_placement(
    instance: &str,
    roots: &[SheetRoot],
    target: &Path,
    project: &str,
    survey: &SheetSurvey,
) -> Option<SavedPlacement> {
    let mut parts = instance.strip_prefix('/')?.split('/');
    let first = parts.next()?;
    let (index, mut file) = roots.iter().enumerate().find_map(|(index, (root, uuid))| {
        let file = canonical_file(root);
        let tree = survey.trees.get(&file)?;
        (uuid.as_deref().or_else(|| tree.find_str("uuid")) == Some(first)).then_some((index, file))
    })?;
    let mut hierarchy = vec![index];
    let mut parent_path = format!("/{first}");
    let mut page = survey
        .trees
        .get(&file)?
        .find("sheet_instances")
        .and_then(|footer| {
            footer
                .find_all("path")
                .into_iter()
                .find(|row| row.get(1).and_then(SexpNode::as_str) == Some("/"))
        })
        .and_then(|row| row.find_str("page"))
        .map(str::to_owned);
    for uuid in parts {
        let tree = survey.trees.get(&file)?;
        let (index, sheet) = tree
            .find_all("sheet")
            .into_iter()
            .enumerate()
            .find(|(_, sheet)| sheet.find_str("uuid") == Some(uuid))?;
        page = sheet
            .find("instances")
            .and_then(|instances| {
                instances
                    .find_all("project")
                    .into_iter()
                    .filter(|node| node.get(1).and_then(SexpNode::as_str) == Some(project))
                    .flat_map(|node| node.find_all("path"))
                    .find(|row| row.get(1).and_then(SexpNode::as_str) == Some(parent_path.as_str()))
            })
            .and_then(|row| row.find_str("page"))
            .map(str::to_owned);
        file = canonical_file(&file.parent()?.join(sheet_file(sheet)?));
        hierarchy.push(index);
        parent_path.push('/');
        parent_path.push_str(uuid);
    }
    (file == target).then_some(SavedPlacement { page, hierarchy })
}

fn placement_order(
    roots: &[SheetRoot],
    path: &Path,
    project: &str,
    symbols: &[PlacedSymbol],
    survey: &SheetSurvey,
) -> PlacementOrder {
    let target = canonical_file(path);
    let paths: BTreeSet<_> = symbols
        .iter()
        .flat_map(|symbol| &symbol.paths)
        .filter(|row| row.project == project)
        .map(|row| row.path.as_str())
        .collect();
    paths
        .into_iter()
        .filter_map(|instance| {
            saved_placement(instance, roots, &target, project, survey)
                .map(|placement| (instance.to_owned(), placement))
        })
        .collect()
}

fn parse_file(path: &Path, content: &str) -> Result<Vec<PlacedSymbol>, String> {
    let tree = parse_sexp(content).map_err(|e| format!("{}: {e}", path.display()))?;
    placed_symbols(&tree)
}

fn retry_for(plan: &AnnotationPlan, resolve_duplicates: bool) -> Option<Value> {
    if plan.unresolved.is_empty() {
        return None;
    }
    let only_resolvable = plan.unresolved.iter().all(|u| u.reason == REASON_DUPLICATE);
    if only_resolvable && !resolve_duplicates {
        Some(json!({
            "safe": true,
            "scope": "unresolved_duplicates",
            "instruction": "call again with resolve_duplicates: true to renumber the listed duplicate groups; nothing already assigned needs repeating"
        }))
    } else {
        Some(json!({
            "safe": false,
            "scope": "unresolved_designators",
            "instruction": "Inspect unresolved groups. Where recovery is listed, choose one repeated unit and pass its arguments to edit_schematic_component, then run annotate_schematic again."
        }))
    }
}

fn reserved_designators(
    symbols: &[PlacedSymbol],
    project: &str,
    other: &Reserved,
    assignments: &[Assignment],
) -> Reserved {
    let mut used = other.clone();
    for reference in symbols
        .iter()
        .flat_map(|symbol| &symbol.paths)
        .filter(|row| row.project == project)
        .map(|row| row.reference.as_str())
        .chain(assignments.iter().map(|assignment| assignment.to.as_str()))
    {
        let designator = parse_designator(reference);
        if let Some(number) = designator.number {
            used.entry(designator.prefix).or_default().insert(number);
        }
    }
    used
}

fn recovery_actions(
    path: &Path,
    symbols: &[PlacedSymbol],
    unresolved: &Unresolved,
    used: &Reserved,
) -> Vec<Value> {
    if unresolved.reason != REASON_UNPROVEN_NEW_PACKAGE {
        return Vec::new();
    }
    let designator = parse_designator(&unresolved.reference);
    let Some(number) = (1u32..=u32::MAX).find(|number| {
        !used
            .get(&designator.prefix)
            .is_some_and(|numbers| numbers.contains(number))
    }) else {
        return Vec::new();
    };
    let new_reference = format_designator(&designator.prefix, number);
    let selected: Vec<_> = symbols
        .iter()
        .filter(|symbol| unresolved.uuids.contains(&symbol.uuid))
        .collect();
    let mut counts = BTreeMap::new();
    for symbol in &selected {
        *counts.entry(symbol.unit).or_insert(0usize) += 1;
    }
    let mut actions = Vec::new();
    for symbol in selected.iter().filter(|symbol| counts[&symbol.unit] > 1) {
        for row in symbol
            .paths
            .iter()
            .filter(|row| row.project == unresolved.project && unresolved.paths.contains(&row.path))
        {
            actions.push(json!({
                "tool": "edit_schematic_component",
                "unit": symbol.unit,
                "arguments": {
                    "schematic": path, "uuid": symbol.uuid, "project": row.project,
                    "instance_path": row.path, "new_reference": new_reference
                }
            }));
        }
    }
    actions
}

fn body(
    path: &Path,
    options: &AnnotateOptions,
    plan: &AnnotationPlan,
    survey: &SheetSurvey,
    symbols: &[PlacedSymbol],
    written: bool,
) -> Value {
    let blocking = blocking_reasons(plan, survey);
    let mut unresolved = json!(plan.unresolved);
    if survey.offer_recovery && survey.unreadable.is_empty() {
        let used =
            reserved_designators(symbols, &plan.project, &survey.reserved, &plan.assignments);
        if let Some(reports) = unresolved.as_array_mut() {
            for (report, group) in reports.iter_mut().zip(&plan.unresolved) {
                let actions = recovery_actions(path, symbols, group, &used);
                if !actions.is_empty() {
                    report["recovery"] = json!(actions);
                }
            }
        }
    }
    json!({
        "schematic": path.display().to_string(),
        "dry_run": options.dry_run,
        "resolve_duplicates": options.resolve_duplicates,
        "written": written,
        "project": plan.project,
        "paths": plan.paths,
        "outside_project": plan.outside_project,
        "scope": "saved_schematic",
        "other_sheets_consulted": survey.consulted,
        "other_sheets_unreadable": survey.unreadable_paths(),
        "plan_status": if blocking.is_empty() { "ready" } else { "blocked" },
        "blocking_reasons": blocking,
        "other_sheets_unannotated": survey.unannotated,
        "unannotated_before": plan.unannotated_before,
        "duplicates_before": plan.duplicates_before,
        "assigned": plan.assignments,
        "unresolved": unresolved,
    })
}

/// Why a real run of `plan` would be refused: numbers it would assign could
/// already be used on a sheet whose numbers were not reserved.
fn blocking_reasons(plan: &AnnotationPlan, survey: &SheetSurvey) -> Vec<String> {
    if plan.assignments.is_empty() {
        Vec::new()
    } else {
        survey.unreadable_reasons()
    }
}

const UNBLOCK_INSTRUCTION: &str = "Do not repeat this call until each sheet in \
    error.reasons (or blocking_reasons) is fixed: restore a sheet that is not found or \
    remove it from its parent sheet in KiCad, fix the permissions of one that cannot be \
    read, repair one that is not a KiCad schematic or whose symbols cannot be read (for \
    example from a backup), and fix a recursive or too-deep sheet reference in KiCad. \
    Then run annotate_schematic again with the same arguments; nothing was written.";

fn unblock_retry() -> Value {
    json!({"safe": true, "scope": "whole_request", "instruction": UNBLOCK_INSTRUCTION})
}

/// A refusal before any write: another sheet's numbers could not be reserved.
fn blocked(path: &Path, reasons: Vec<String>, requested: usize) -> CallToolResult {
    let message = format!(
        "Annotation refused before writing; {} is unchanged. These sheets of the project \
         could not be read, so their designators could not be reserved and a new number \
         could duplicate one of theirs: {}. Fix each sheet, then run annotate_schematic \
         again.",
        path.display(),
        reasons.join("; ")
    );
    let result = CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_string(),
            reasons,
        },
        message,
    );
    outcome::attach(
        result,
        outcome::summary(
            OutcomeStatus::Failed,
            path.display().to_string(),
            "saved_file",
            requested,
            0,
            requested,
            Some(unblock_retry()),
        ),
    )
}

/// Rename exactly one logical placement selected by the recovery response.
pub(crate) fn rename_instance_reference(
    path: &Path,
    uuid: &str,
    project: Option<&str>,
    instance_path: Option<&str>,
    new_reference: &str,
) -> CallToolResult {
    use konnect_sexp::transaction::commit_file_transaction_with_dependencies;

    let Ok(id) = uuid::Uuid::parse_str(uuid) else {
        return super::invalid_arg("uuid", "expected a saved symbol UUID");
    };
    let content = match read_consistent(path) {
        Ok(source) => source,
        Err(error) => return CallToolResult::error(format!("Cannot read the schematic: {error}")),
    };
    let before = match parse_file(path, &content) {
        Ok(symbols) => symbols,
        Err(error) => return CallToolResult::error(error),
    };
    let matches: Vec<_> = before
        .iter()
        .filter(|symbol| uuid::Uuid::parse_str(&symbol.uuid).ok() == Some(id))
        .collect();
    let [symbol] = matches.as_slice() else {
        return super::invalid_arg("uuid", "expected exactly one matching placed symbol");
    };
    let (project, project_file) = match select_project(path, &before, project, true) {
        Ok(selected) => selected,
        Err(error) => return error,
    };
    let rows: Vec<_> = symbol
        .paths
        .iter()
        .filter(|row| row.project == project && instance_path.is_none_or(|path| row.path == path))
        .collect();
    let [row] = rows.as_slice() else {
        return super::invalid_arg(
            "instance_path",
            "choose exactly one of the symbol's saved instance paths in the selected project",
        );
    };
    let from = parse_designator(&row.reference);
    let to = parse_designator(new_reference);
    let Some(number) = to.number.filter(|&number| number > 0) else {
        return super::invalid_arg("new_reference", "expected a positive numbered designator");
    };
    if to.prefix != from.prefix
        || to.prefix.trim_start_matches('#').is_empty()
        || !to
            .prefix
            .trim_start_matches('#')
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic())
        || format_designator(&to.prefix, number) != new_reference
    {
        return super::invalid_arg(
            "new_reference",
            "expected the original prefix followed by a canonical number",
        );
    }
    let (roots, project_input) = match saved_roots(path, project_file.as_deref()) {
        Ok(scope) => scope,
        Err(error) => return error,
    };
    let target = canonical_file(path);
    let survey = inspect_sheets(&roots, path, &project);
    if !survey.unreadable.is_empty() || survey.sources.get(&target) != Some(&content) {
        return CallToolResult::error(
            "Could not verify the selected project files. Inspect them before retrying.",
        );
    }
    if project_file.is_some()
        && saved_placement(&row.path, &roots, &target, &project, &survey).is_none()
    {
        return super::invalid_arg(
            "instance_path",
            "the saved instance path does not resolve to this schematic",
        );
    }
    let result = |written: bool| {
        CallToolResult::json(&json!({
            "reference": new_reference, "uuid": symbol.uuid, "project": project,
            "instance_path": row.path, "written": written,
            "changes": if written { vec![format!("Reference → {new_reference} (1 unit)")] } else { vec![] }
        }))
    };
    if row.reference == new_reference {
        return result(false);
    }
    let used = reserved_designators(&before, &project, &survey.reserved, &[]);
    if used
        .get(&to.prefix)
        .is_some_and(|numbers| numbers.contains(&number))
    {
        return super::invalid_arg(
            "new_reference",
            "that designator is already used in the selected project",
        );
    }
    let plan = AnnotationPlan {
        project: project.clone(),
        assignments: vec![Assignment {
            uuid: symbol.uuid.clone(),
            unit: symbol.unit,
            project: project.clone(),
            path: row.path.clone(),
            from: row.reference.clone(),
            to: new_reference.to_string(),
        }],
        preserve_shared_reference: true,
        ..Default::default()
    };
    let edits = match plan_edits(&content, &before, &plan) {
        Ok(edits) => edits,
        Err(error) => return CallToolResult::error(error),
    };
    let prospective = apply_edits(content.clone(), edits);
    if let Err(error) =
        parse_file(path, &prospective).and_then(|saved| verify_applied(&before, &saved, &plan))
    {
        return CallToolResult::error(format!(
            "Prospective reference edit could not be verified: {error}"
        ));
    }

    const EDIT: &str = "edit_schematic_component";
    let Some(directory) = target.parent() else {
        return CallToolResult::error("The schematic has no containing directory");
    };
    let mut dependencies: Vec<_> = survey
        .sources
        .into_iter()
        .filter(|(file, _)| file != &target)
        .collect();
    dependencies.extend(project_input);
    if let Err(error) = commit_file_transaction_with_dependencies(
        directory,
        vec![konnect_sexp::FileTransition::replace(
            &target,
            content,
            prospective,
        )],
        dependencies,
    ) {
        return super::mutation_outcome_uncertain(path, EDIT, error.to_string());
    }
    let verified = read_consistent(path)
        .map_err(|error| error.to_string())
        .and_then(|source| parse_file(path, &source))
        .and_then(|saved| verify_applied(&before, &saved, &plan));
    match verified {
        Ok(()) => result(true),
        Err(error) => super::mutation_outcome_uncertain(path, EDIT, error),
    }
}

/// Annotate the schematic at `path` and report exactly what happened.
pub(crate) fn annotate_file(path: &Path, options: AnnotateOptions) -> CallToolResult {
    annotate_file_with_persistence(path, options, commit_annotation)
}

/// The annotated target and every other file its numbers were planned from.
struct AnnotationCommit {
    journal_root: PathBuf,
    target: PathBuf,
    expected: String,
    replacement: String,
    dependencies: Vec<(PathBuf, String)>,
}

/// Write the target only while every sheet and the project file the plan read
/// still hold that text. The target's own revision check cannot see
/// another session numbering a different sheet of the same project.
fn commit_annotation(commit: AnnotationCommit) -> Result<(), SexpError> {
    if !has_schematic_root(commit.expected.as_bytes())?
        || !has_schematic_root(commit.replacement.as_bytes())?
    {
        return Err(SexpError::MissingNode("kicad_sch".into()));
    }
    commit_file_transaction_with_dependencies(
        &commit.journal_root,
        vec![FileTransition::replace(
            &commit.target,
            commit.expected,
            commit.replacement,
        )],
        commit.dependencies,
    )
    .map(|_| ())
}

/// One journal root per project, so a later annotation of any sheet first
/// completes an interrupted one and then sees that sheet changed.
fn journal_root(target: &Path, project_file: Option<&Path>) -> Option<PathBuf> {
    project_file
        .and_then(|file| canonical_file(file).parent().map(Path::to_path_buf))
        .filter(|directory| target.starts_with(directory))
        .or_else(|| target.parent().map(Path::to_path_buf))
}

/// Keep persistence injectable so tests can interleave another session or
/// exercise failures after an actual replacement.
fn annotate_file_with_persistence(
    path: &Path,
    options: AnnotateOptions,
    persist: impl FnOnce(AnnotationCommit) -> Result<(), SexpError>,
) -> CallToolResult {
    let content = match read_consistent(path) {
        Ok(content) => content,
        Err(SexpError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return CallToolResult::error_kind(
                ToolErrorKind::FileNotFound {
                    path: path.display().to_string(),
                },
                format!("Schematic not found: {}", path.display()),
            );
        }
        Err(error) => {
            return CallToolResult::error_kind(
                ToolErrorKind::HandlerError {
                    reason: error.to_string(),
                },
                format!("Could not read {}: {error}", path.display()),
            );
        }
    };
    let before = match parse_file(path, &content) {
        Ok(symbols) => symbols,
        Err(reason) => {
            return CallToolResult::error_kind(
                ToolErrorKind::HandlerError {
                    reason: reason.clone(),
                },
                format!("Could not read the schematic's symbols: {reason}"),
            );
        }
    };
    let (project, project_file) =
        match select_project(path, &before, options.project.as_deref(), false) {
            Ok(selected) => selected,
            Err(refusal) => return refusal,
        };
    let (roots, project_input) = match saved_roots(path, project_file.as_deref()) {
        Ok(roots) => roots,
        Err(error) => return error,
    };
    let mut survey = inspect_sheets(&roots, path, &project);
    if let (Some(file), Some((canonical, _))) = (project_file.as_deref(), &project_input) {
        survey
            .displays
            .insert(canonical.clone(), file.display().to_string());
    }
    let placement = placement_order(&roots, path, &project, &before, &survey);
    let plan = plan_annotation_reserving(
        &before,
        &project,
        &survey.reserved,
        &placement,
        options.resolve_duplicates,
    );
    // Recovery calls go through edit_schematic_component, which needs proven
    // ownership; a project surveyed only because it was named does not have it.
    survey.offer_recovery = !plan.unresolved.is_empty()
        && ((project_file.is_some()
            && crate::tools::resolve_schematic_ownership(path).is_ok_and(|owner| owner.is_some()))
            || super::schematic_project_candidates(path).is_ok_and(|paths| paths.is_empty()));
    let target = path.display().to_string();
    let requested = plan.assignments.len() + plan.unresolved.len();
    let blocking = blocking_reasons(&plan, &survey);
    if !options.dry_run && !blocking.is_empty() {
        return blocked(path, blocking, requested);
    }

    if options.dry_run || plan.assignments.is_empty() {
        let status = if plan.unresolved.is_empty() && survey.unreadable.is_empty() {
            OutcomeStatus::Complete
        } else {
            OutcomeStatus::Partial
        };
        let source = if options.dry_run {
            "dry_run_plan"
        } else {
            "saved_file"
        };
        let retry = match retry_for(&plan, options.resolve_duplicates) {
            _ if !blocking.is_empty() => Some(unblock_retry()),
            Some(_) if !survey.unreadable.is_empty() => Some(unblock_retry()),
            retry => retry,
        };
        let mut response = body(path, &options, &plan, &survey, &before, false);
        response["message"] = json!(if options.dry_run && !blocking.is_empty() {
            "Dry run: nothing was written. A real run would be refused: some other sheets \
             could not be read (see blocking_reasons); assigned lists what it would write \
             once they are fixed."
        } else if options.dry_run {
            "Dry run: nothing was written; assigned lists what a real run would write."
        } else if plan.unresolved.is_empty() && !survey.unreadable.is_empty() {
            "Nothing was written: some other sheets could not be read."
        } else if plan.unresolved.is_empty() {
            "Nothing was written: no designator in the requested schematic needed annotation. See other_sheets_unannotated for other files."
        } else {
            "Nothing was written: the requested schematic contains unresolved designators."
        });
        return outcome::attach(
            CallToolResult::json(&response),
            outcome::summary(
                status,
                target,
                source,
                requested,
                plan.assignments.len(),
                plan.unresolved.len(),
                retry,
            ),
        );
    }

    // Preflight: the exact prospective text must show every assignment and
    // nothing else changed, or nothing is written.
    let edits = match plan_edits(&content, &before, &plan) {
        Ok(edits) => edits,
        Err(reason) => return refused(path, &plan, &options, reason),
    };
    let prospective = apply_edits(content.clone(), edits);
    match parse_file(path, &prospective).and_then(|after| verify_applied(&before, &after, &plan)) {
        Ok(()) => {}
        Err(reason) => return refused(path, &plan, &options, reason),
    }

    let canonical_target = canonical_file(path);
    let Some(journal_root) = journal_root(&canonical_target, project_file.as_deref()) else {
        return refused(
            path,
            &plan,
            &options,
            "the schematic has no directory".into(),
        );
    };
    let dependencies = survey
        .sources
        .iter()
        .filter(|(file, _)| **file != canonical_target)
        .map(|(file, source)| (file.clone(), source.clone()))
        .chain(project_input)
        .collect();
    let commit = AnnotationCommit {
        journal_root,
        target: canonical_target.clone(),
        expected: content,
        replacement: prospective,
        dependencies,
    };
    match persist(commit) {
        Ok(()) => {}
        // The transaction raises Conflict only before it persists its journal:
        // a changed or vanished dependency, or an interrupted journal naming
        // a file it locked.
        Err(SexpError::Conflict { path: changed }) if changed != canonical_target => {
            let changed = survey
                .displays
                .get(&changed)
                .cloned()
                .unwrap_or_else(|| changed.display().to_string());
            return planned_from_changed_sheet(path, changed, requested);
        }
        Err(error) => {
            // Any other error can follow a replacement or a persisted
            // journal, so it does not prove nothing was applied.
            let result = crate::tools::mutation_outcome_uncertain(
                path,
                OPERATION,
                format!("schematic persistence failed: {error}"),
            );
            return outcome::attach(
                result,
                outcome::summary(
                    OutcomeStatus::Uncertain,
                    target,
                    "saved_file_readback",
                    requested,
                    0,
                    requested,
                    Some(outcome::inspect_before_retry()),
                ),
            );
        }
    }

    // Readback: every count below comes from the committed file.
    let committed = match read_consistent(path)
        .map_err(|e| e.to_string())
        .and_then(|content| parse_file(path, &content))
    {
        Ok(after) => after,
        Err(reason) => {
            let result = crate::tools::mutation_outcome_uncertain(
                path,
                OPERATION,
                format!("saved schematic could not be reloaded: {reason}"),
            );
            return outcome::attach(
                result,
                outcome::summary(
                    OutcomeStatus::Uncertain,
                    target,
                    "saved_file_readback",
                    requested,
                    0,
                    requested,
                    Some(outcome::inspect_before_retry()),
                ),
            );
        }
    };
    if let Err(reason) = verify_applied(&before, &committed, &plan) {
        let result = crate::tools::mutation_outcome_uncertain(
            path,
            OPERATION,
            format!("the saved schematic does not show the annotation as planned: {reason}"),
        );
        return outcome::attach(
            result,
            outcome::summary(
                OutcomeStatus::Uncertain,
                target,
                "saved_file_readback",
                requested,
                0,
                requested,
                Some(outcome::inspect_before_retry()),
            ),
        );
    }
    // What still needs a decision after the write, read from the file.
    let remaining = plan_annotation_reserving(
        &committed,
        &project,
        &survey.reserved,
        &placement,
        options.resolve_duplicates,
    );
    // A plan with assignments and an unreadable sheet was refused above.
    let status = if remaining.assignments.is_empty() && remaining.unresolved.is_empty() {
        OutcomeStatus::Complete
    } else {
        OutcomeStatus::Partial
    };
    let mut response = body(path, &options, &plan, &survey, &committed, true);
    response["remaining_unannotated"] = json!(remaining.unannotated_before);
    response["message"] = json!(match status {
        OutcomeStatus::Complete =>
            "Annotated the requested schematic. See other_sheets_unannotated for other files.",
        _ => "Annotated what could be decided; the listed groups are unresolved.",
    });
    outcome::attach(
        CallToolResult::json(&response),
        outcome::summary(
            status,
            target,
            "saved_file_readback",
            requested,
            plan.assignments.len(),
            plan.unresolved.len(),
            retry_for(&remaining, options.resolve_duplicates),
        ),
    )
}

/// Another write changed a file this plan read; this annotation was not written.
fn planned_from_changed_sheet(path: &Path, changed: String, requested: usize) -> CallToolResult {
    let result = CallToolResult::error_kind(
        ToolErrorKind::Conflict {
            paths: vec![changed.clone()],
        },
        format!(
            "{changed} changed after this call planned its references, or an interrupted Konnect \
             transaction is pending on it, so this annotation of {} was not written. Run \
             annotate_schematic again; each run completes pending transactions and reads every \
             sheet before numbering.",
            path.display()
        ),
    );
    outcome::attach(
        result,
        outcome::summary(
            OutcomeStatus::Failed,
            path.display().to_string(),
            "saved_file",
            requested,
            0,
            requested,
            Some(json!({
                "safe": true,
                "scope": "whole_request",
                "instruction": "run annotate_schematic again with the same arguments; \
                                it plans from the sheets as they are now. Repeat while it \
                                returns this retryable conflict"
            })),
        ),
    )
}

/// A refusal before any write: the prospective text did not prove the plan.
fn refused(
    path: &Path,
    plan: &AnnotationPlan,
    options: &AnnotateOptions,
    reason: String,
) -> CallToolResult {
    let requested = plan.assignments.len() + plan.unresolved.len();
    let result = CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target: path.display().to_string(),
            reason: reason.clone(),
        },
        format!(
            "Annotation refused before writing; {} is unchanged: {reason}",
            path.display()
        ),
    );
    let _ = options;
    outcome::attach(
        result,
        outcome::summary(
            OutcomeStatus::Failed,
            path.display().to_string(),
            "saved_file",
            requested,
            0,
            requested,
            Some(outcome::inspect_before_retry()),
        ),
    )
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::error::extract_error_kind;
    use crate::mcp::protocol::ToolContent;

    #[test]
    fn persistence_conflicts_require_inspection_before_retry() {
        for after_replacement in [true, false] {
            let (_dir, path) = write_fixture(BEFORE);
            let result =
                annotate_file_with_persistence(&path, AnnotateOptions::default(), |commit| {
                    let target = commit.target.clone();
                    if after_replacement {
                        // Execute the real replacement, then simulate a
                        // post-write conflict that names the target.
                        commit_annotation(commit).unwrap();
                    }
                    Err(SexpError::Conflict { path: target })
                });
            let saved = std::fs::read_to_string(&path).unwrap();
            if after_replacement {
                assert_eq!(designators(&saved), designators(KICAD_KEEP));
            } else {
                assert_eq!(saved, BEFORE);
            }
            let body = response_json(&result);
            assert_eq!(body["outcome"]["status"], "uncertain", "{body}");
            assert_eq!(
                body["outcome"]["retry"],
                outcome::inspect_before_retry(),
                "{body}"
            );
            assert_eq!(
                extract_error_kind(&result).as_deref(),
                Some("mutation_outcome_uncertain")
            );
            assert!(!text_of(&result).contains("nothing was written"));
        }
    }

    /// Built through Konnect's tools, re-serialised by `kicad-cli sch upgrade`
    /// (eeschema, version 20260306): three `R1` (1k at x=101.6, 2k at
    /// x=50.8, 3k at x=127.0) and two `C?` (100n at x=139.7, 1u at x=63.5).
    const BEFORE: &str = include_str!("../../tests/fixtures/annotate_duplicates.kicad_sch");
    /// The same file after eeschema 10.0.5 Tools → Annotate with its defaults
    /// (keep existing annotations, sort by X): `C1`/`C2` assigned, `R1`s
    /// untouched, two "Duplicate items R1" errors reported.
    const KICAD_KEEP: &str =
        include_str!("../../tests/fixtures/annotate_duplicates.kicad_keep_existing.kicad_sch");
    /// The same file after eeschema's "Reset existing annotations": the
    /// leftmost `R1` (2k) kept its number, 1k became `R2`, 3k `R3`.
    const KICAD_RESET: &str =
        include_str!("../../tests/fixtures/annotate_duplicates.kicad_reset.kicad_sch");
    /// eeschema-authored: U1 is three placed units of one dual triode.
    const MULTI_UNIT: &str = include_str!("../../tests/fixtures/ecc83_multiunit.kicad_sch");
    /// KiCad's `multichannel` demo child sheet, instantiated four times by
    /// its parent: every symbol carries four instance paths.
    const REUSED_SHEET: &str =
        include_str!("../../tests/fixtures/multichannel_channel_strip.kicad_sch");

    const UUID_1K: &str = "3e7f8c3e-69e6-41ab-a78f-765980213126";
    const UUID_2K: &str = "837d10e6-224a-4c0b-975a-139efaa126f3";
    const UUID_3K: &str = "e27496de-5f59-4cbf-a398-22e562bed8a2";
    const UUID_100N: &str = "4795413c-fead-4496-9988-5992855383e1";
    const UUID_1U: &str = "ac80bc97-8707-4117-b008-ef58f4ccc658";

    fn symbols_of(content: &str) -> Vec<PlacedSymbol> {
        placed_symbols(&parse_sexp(content).unwrap()).unwrap()
    }

    /// (uuid, property, [(path, reference)]) for every symbol — the shape a
    /// designator-only comparison needs, independent of serialisation.
    fn designators(content: &str) -> BTreeMap<String, (String, Vec<(String, String)>)> {
        symbols_of(content)
            .into_iter()
            .map(|s| {
                (
                    s.uuid,
                    (
                        s.property_reference,
                        s.paths.into_iter().map(|p| (p.path, p.reference)).collect(),
                    ),
                )
            })
            .collect()
    }

    fn write_fixture(content: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("annotate.kicad_sch");
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    fn response_json(result: &CallToolResult) -> Value {
        match result.content.first() {
            Some(ToolContent::Text { text }) => serde_json::from_str(text).unwrap(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    #[test]
    fn designators_split_and_spell_the_way_eeschema_does() {
        assert_eq!(
            parse_designator("R?"),
            Designator {
                prefix: "R".into(),
                number: None
            }
        );
        assert_eq!(
            parse_designator("R12"),
            Designator {
                prefix: "R".into(),
                number: Some(12)
            }
        );
        assert_eq!(
            parse_designator("R"),
            Designator {
                prefix: "R".into(),
                number: None
            }
        );
        assert_eq!(
            parse_designator("#PWR?"),
            Designator {
                prefix: "#PWR".into(),
                number: None
            }
        );
        assert_eq!(
            parse_designator("#PWR01"),
            Designator {
                prefix: "#PWR".into(),
                number: Some(1)
            }
        );
        assert_eq!(
            parse_designator("#PWR0100"),
            Designator {
                prefix: "#PWR".into(),
                number: Some(100)
            }
        );
        assert_eq!(
            parse_designator("#PWR001"),
            Designator {
                prefix: "#PWR".into(),
                number: Some(1)
            }
        );
        assert_eq!(format_designator("R", 7), "R7");
        assert_eq!(format_designator("#PWR", 1), "#PWR01");
        assert_eq!(format_designator("#PWR", 10), "#PWR010");
        assert_eq!(format_designator("#PWR", 100), "#PWR0100");
        assert_eq!(format_designator("#FLG", 2), "#FLG02");
    }

    #[test]
    fn default_run_matches_eeschema_keep_existing_and_reports_the_duplicates() {
        let (_dir, path) = write_fixture(BEFORE);
        let result = annotate_file(&path, AnnotateOptions::default());
        let body = response_json(&result);
        assert!(!result.is_error, "{body}");

        // The two places eeschema wrote, and nothing else.
        assert_eq!(
            designators(&std::fs::read_to_string(&path).unwrap()),
            designators(KICAD_KEEP)
        );

        assert_eq!(body["written"], true);
        assert_eq!(body["unannotated_before"], 2);
        let assigned = body["assigned"].as_array().unwrap();
        assert_eq!(assigned.len(), 2, "{body}");
        assert_eq!(
            assigned[0]["uuid"], UUID_1U,
            "1u at x=63.5 is annotated first"
        );
        assert_eq!(assigned[0]["to"], "C1");
        assert_eq!(assigned[1]["uuid"], UUID_100N);
        assert_eq!(assigned[1]["to"], "C2");

        let unresolved = body["unresolved"].as_array().unwrap();
        assert_eq!(unresolved.len(), 1, "{body}");
        assert_eq!(unresolved[0]["reference"], "R1");
        assert_eq!(
            unresolved[0]["uuids"],
            json!([UUID_2K, UUID_1K, UUID_3K]),
            "ascending X: 2k, 1k, 3k"
        );
        assert_eq!(body["outcome"]["status"], "partial", "{body}");
        assert_eq!(body["outcome"]["completed"], 2);
        assert_eq!(body["outcome"]["failed"], 1);
        assert_eq!(body["outcome"]["retry"]["scope"], "unresolved_duplicates");
    }

    #[test]
    fn resolve_duplicates_matches_eeschema_reset_on_the_duplicate_groups() {
        let (_dir, path) = write_fixture(BEFORE);
        let result = annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: true,
                dry_run: false,
                project: None,
            },
        );
        let body = response_json(&result);
        assert!(!result.is_error, "{body}");
        assert_eq!(
            designators(&std::fs::read_to_string(&path).unwrap()),
            designators(KICAD_RESET)
        );

        let assigned = body["assigned"].as_array().unwrap();
        let by_uuid: BTreeMap<&str, &str> = assigned
            .iter()
            .map(|a| (a["uuid"].as_str().unwrap(), a["to"].as_str().unwrap()))
            .collect();
        assert_eq!(by_uuid.get(UUID_1K), Some(&"R2"), "{body}");
        assert_eq!(by_uuid.get(UUID_3K), Some(&"R3"), "{body}");
        assert!(
            !by_uuid.contains_key(UUID_2K),
            "the leftmost R1 keeps its number"
        );
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        assert!(body["unresolved"].as_array().unwrap().is_empty());
        assert!(body["outcome"]["retry"].is_null());
    }

    #[test]
    fn the_property_is_written_alongside_the_instances_block() {
        // Defect 2 of #454: the old annotator rewrote only (instances …).
        let (_dir, path) = write_fixture(BEFORE);
        annotate_file(&path, AnnotateOptions::default());
        let after = designators(&std::fs::read_to_string(&path).unwrap());
        for uuid in [UUID_1U, UUID_100N] {
            let (property, paths) = &after[uuid];
            assert_eq!(
                property, &paths[0].1,
                "{uuid}: property and instances disagree"
            );
            assert!(property.starts_with('C') && !property.ends_with('?'));
        }
    }

    #[test]
    fn a_multi_unit_part_is_not_a_duplicate() {
        let symbols = symbols_of(MULTI_UNIT);
        let plan = plan_annotation(&symbols, &sole_project(&symbols), true);
        let u1_units = symbols
            .iter()
            .filter(|s| s.property_reference == "U1")
            .count();
        assert!(u1_units >= 2, "the fixture places several units of U1");
        assert!(plan.duplicates_before.is_empty(), "{plan:?}");
        assert!(plan.assignments.is_empty(), "{plan:?}");

        let (_dir, path) = write_fixture(MULTI_UNIT);
        let before = std::fs::read(&path).unwrap();
        let body = response_json(&annotate_file(&path, AnnotateOptions::default()));
        assert_eq!(body["written"], false, "{body}");
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "an annotated file is left alone"
        );
    }

    #[test]
    fn a_reused_sheet_is_numbered_per_instance_path() {
        let symbols = symbols_of(REUSED_SHEET);
        assert!(
            symbols.iter().all(|s| s.paths.len() == 4),
            "four instances per symbol"
        );
        let plan = plan_annotation(&symbols, &sole_project(&symbols), false);
        assert_eq!(plan.paths.len(), 4);
        assert!(
            plan.duplicates_before.is_empty() && plan.assignments.is_empty(),
            "{plan:?}"
        );

        // Derived input, stated rather than hidden: on ONE instance path only,
        // the second symbol takes the first symbol's designator.
        let first = &symbols[0];
        let second = &symbols[1];
        let path0 = first.paths[0].path.clone();
        let clash = first.paths[0].reference.clone();
        let (start, end) = symbol_block(REUSED_SHEET, &second.uuid).unwrap();
        let block = &REUSED_SHEET[start..end];
        let path_needle = format!("(path \"{path0}\"");
        let rel = block.find(&path_needle).unwrap();
        let path_block = find_enclosing_block(REUSED_SHEET, "path", start + rel + 1).unwrap();
        let edit = replace_quoted_after(REUSED_SHEET, path_block, "(reference \"", &clash, "test")
            .unwrap();
        let derived = apply_edits(REUSED_SHEET.to_string(), vec![edit]);

        let plan = plan_annotation(
            &symbols_of(&derived),
            &sole_project(&symbols_of(&derived)),
            true,
        );
        assert_eq!(plan.duplicates_before.len(), 1, "{plan:?}");
        assert_eq!(plan.duplicates_before[0].paths, vec![path0.clone()]);
        assert_eq!(
            plan.assignments.len(),
            1,
            "only the clashing instance is renumbered"
        );
        assert_eq!(plan.assignments[0].path, path0);

        let (_dir, path) = write_fixture(&derived);
        let body = response_json(&annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: true,
                dry_run: false,
                project: None,
            },
        ));
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        let after = designators(&std::fs::read_to_string(&path).unwrap());
        let before = designators(REUSED_SHEET);
        for (uuid, (_, paths_before)) in &before {
            for (p, reference) in paths_before {
                if !(uuid == &second.uuid && p == &path0) {
                    let (_, paths_after) = &after[uuid];
                    let got = &paths_after.iter().find(|(q, _)| q == p).unwrap().1;
                    assert_eq!(got, reference, "{uuid} on {p} must be untouched");
                }
            }
        }
    }

    #[test]
    fn the_first_free_number_fills_a_gap_as_eeschema_documents() {
        // Derived from BEFORE: 1k becomes R3 in both places, 3k becomes R?.
        let mut derived = BEFORE.to_string();
        for (uuid, from, to) in [(UUID_1K, "R1", "R3"), (UUID_3K, "R1", "R?")] {
            let block = symbol_block(&derived, uuid).unwrap();
            let edits = vec![
                replace_quoted_after(&derived, block, "(property \"Reference\" \"", to, "t")
                    .unwrap(),
                replace_quoted_after(&derived, block, "(reference \"", to, "t").unwrap(),
            ];
            assert_eq!(&derived[edits[0].start..edits[0].end], from);
            derived = apply_edits(derived, edits);
        }
        let plan = plan_annotation(
            &symbols_of(&derived),
            &sole_project(&symbols_of(&derived)),
            false,
        );
        let r = plan
            .assignments
            .iter()
            .find(|a| a.uuid == UUID_3K)
            .expect("3k is assigned");
        assert_eq!(
            r.to, "R2",
            "R1 and R3 are taken, so the first free number is 2: {plan:?}"
        );
    }

    #[test]
    fn a_designator_shared_by_different_symbols_with_distinct_units_is_never_guessed() {
        // Derived from BEFORE: 2k becomes a Device:C unit 2, 3k a unit 3. The
        // R1 group now looks like a multi-unit part across two libraries.
        let mut derived = BEFORE.to_string();
        let (s, e) = symbol_block(&derived, UUID_2K).unwrap();
        let block = derived[s..e]
            .replacen("(lib_id \"Device:R\")", "(lib_id \"Device:C\")", 1)
            .replacen("(unit 1)", "(unit 2)", 1);
        derived.replace_range(s..e, &block);
        let (s, e) = symbol_block(&derived, UUID_3K).unwrap();
        let block = derived[s..e].replacen("(unit 1)", "(unit 3)", 1);
        derived.replace_range(s..e, &block);

        let plan = plan_annotation(
            &symbols_of(&derived),
            &sole_project(&symbols_of(&derived)),
            true,
        );
        assert_eq!(plan.unresolved.len(), 1, "{plan:?}");
        assert_eq!(plan.unresolved[0].reason, REASON_AMBIGUOUS);
        assert!(
            plan.assignments.iter().all(|a| a.from == "C?"),
            "only the C? symbols are assigned: {plan:?}"
        );
    }

    #[test]
    fn a_dry_run_writes_nothing_and_reports_the_same_plan() {
        let (_dir, path) = write_fixture(BEFORE);
        let before = std::fs::read(&path).unwrap();
        let body = response_json(&annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: true,
                dry_run: true,
                project: None,
            },
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(body["dry_run"], true);
        assert_eq!(body["written"], false);
        assert_eq!(body["assigned"].as_array().unwrap().len(), 4, "{body}");
        assert_eq!(body["outcome"]["source"], "dry_run_plan");
        assert_eq!(body["outcome"]["status"], "complete");
    }

    #[test]
    fn a_missing_schematic_is_file_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let result = annotate_file(
            &dir.path().join("absent.kicad_sch"),
            AnnotateOptions::default(),
        );
        assert!(result.is_error);
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("file_not_found")
        );
    }

    #[test]
    fn a_plan_that_does_not_survive_preflight_writes_nothing() {
        // A plan naming a symbol the file does not have cannot be realised;
        // the refusal must leave the file byte-identical.
        let (_dir, path) = write_fixture(BEFORE);
        let before = std::fs::read(&path).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        let symbols = symbols_of(&content);
        let mut plan = plan_annotation(&symbols, &sole_project(&symbols), false);
        plan.assignments.push(Assignment {
            uuid: "00000000-0000-0000-0000-00000000dead".into(),
            unit: 1,
            project: "adj".into(),
            path: "/nowhere".into(),
            from: "X?".into(),
            to: "X1".into(),
        });
        let error = plan_edits(&content, &symbols, &plan).unwrap_err();
        assert!(error.contains("unknown symbol"), "{error}");
        let result = refused(&path, &plan, &AnnotateOptions::default(), error);
        assert_eq!(extract_error_kind(&result).as_deref(), Some("stale_target"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let body = response_json(&result);
        assert_eq!(body["outcome"]["status"], "failed");
        assert_eq!(body["outcome"]["completed"], 0);
    }

    fn sole_project(symbols: &[PlacedSymbol]) -> String {
        let named: BTreeSet<&str> = symbols
            .iter()
            .flat_map(|s| s.paths.iter().map(|p| p.project.as_str()))
            .collect();
        assert_eq!(named.len(), 1, "fixture names one project: {named:?}");
        named.into_iter().next().unwrap().to_string()
    }

    /// The Reference property and every `(reference "…")` inside the symbol
    /// block carrying `uuid`, set to `reference`.
    fn set_every_reference(content: &str, uuid: &str, reference: &str) -> String {
        let (start, end) = symbol_block(content, uuid).unwrap();
        let mut block = String::new();
        let mut rest = &content[start..end];
        while let Some(i) = rest.find("(reference \"") {
            let value_start = i + "(reference \"".len();
            let value_len = rest[value_start..].find('"').unwrap();
            block.push_str(&rest[..value_start]);
            block.push_str(reference);
            rest = &rest[value_start + value_len..];
        }
        block.push_str(rest);
        let needle = "(property \"Reference\" \"";
        let i = block.find(needle).unwrap() + needle.len();
        let len = block[i..].find('"').unwrap();
        block.replace_range(i..i + len, reference);
        let mut derived = content.to_string();
        derived.replace_range(start..end, &block);
        derived
    }

    fn text_of(result: &CallToolResult) -> String {
        match result.content.first() {
            Some(ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    #[test]
    fn unannotated_units_of_one_package_share_one_reference() {
        let symbols = symbols_of(MULTI_UNIT);
        let units: Vec<&PlacedSymbol> = symbols
            .iter()
            .filter(|s| s.property_reference == "U1")
            .collect();
        assert_eq!(units.len(), 3, "the ecc83 places three units of U1");
        assert_eq!(
            units[0].unit_count,
            Some(3),
            "the embedded ECC83 definition declares three units"
        );
        let mut derived = MULTI_UNIT.to_string();
        for unit in &units {
            derived = set_every_reference(&derived, &unit.uuid, "U?");
        }
        let derived_symbols = symbols_of(&derived);
        let plan = plan_annotation(&derived_symbols, &sole_project(&derived_symbols), false);
        assert_eq!(plan.unannotated_before, 3, "{plan:?}");
        let u: Vec<&Assignment> = plan.assignments.iter().filter(|a| a.from == "U?").collect();
        assert_eq!(u.len(), 3, "{plan:?}");
        assert!(
            u.iter().all(|a| a.to == "U1"),
            "one package takes one number: {plan:?}"
        );
        assert!(plan.unresolved.is_empty(), "{plan:?}");

        let (_dir, path) = write_fixture(&derived);
        let body = response_json(&annotate_file(&path, AnnotateOptions::default()));
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        assert_eq!(body["written"], true, "{body}");
        let after = symbols_of(&std::fs::read_to_string(&path).unwrap());
        let mut placed_units: Vec<u32> = Vec::new();
        for unit in &units {
            let observed = after.iter().find(|s| s.uuid == unit.uuid).unwrap();
            assert_eq!(observed.property_reference, "U1", "{}", unit.uuid);
            assert_eq!(observed.paths.len(), 1);
            assert_eq!(observed.paths[0].reference, "U1");
            placed_units.push(observed.unit);
        }
        placed_units.sort_unstable();
        assert_eq!(placed_units, vec![1, 2, 3], "the package keeps its units");
    }

    #[tokio::test]
    async fn unannotated_units_forming_two_packages_are_not_guessed() {
        let symbols = symbols_of(MULTI_UNIT);
        let units: Vec<String> = symbols
            .iter()
            .filter(|s| s.property_reference == "U1")
            .map(|s| s.uuid.clone())
            .collect();
        let mut derived = MULTI_UNIT.to_string();
        for uuid in &units {
            derived = set_every_reference(&derived, uuid, "U?");
        }
        // The third unit becomes a second unit 1: two packages' worth of units.
        let third = symbols
            .iter()
            .find(|s| s.property_reference == "U1" && s.unit == 3)
            .unwrap();
        let (s, e) = symbol_block(&derived, &third.uuid).unwrap();
        let block = derived[s..e].replacen("(unit 3)", "(unit 1)", 1);
        derived.replace_range(s..e, &block);

        let derived_symbols = symbols_of(&derived);
        let plan = plan_annotation(&derived_symbols, &sole_project(&derived_symbols), false);
        assert!(
            plan.assignments.iter().all(|a| a.from != "U?"),
            "no unit is numbered: {plan:?}"
        );
        let unresolved = plan
            .unresolved
            .iter()
            .find(|u| u.reference == "U?")
            .expect("the units are reported");
        assert_eq!(unresolved.reason, REASON_UNPROVEN_NEW_PACKAGE);
        assert_eq!(unresolved.uuids.len(), 3);

        let (_dir, path) = write_fixture(&derived);
        let before = std::fs::read(&path).unwrap();
        let body = response_json(&annotate_file(&path, AnnotateOptions::default()));
        assert_eq!(body["outcome"]["status"], "partial", "{body}");
        assert_eq!(body["written"], false, "{body}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "nothing is guessed");

        let unresolved_body = body["unresolved"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["reference"] == "U?")
            .unwrap();
        let recovery = &unresolved_body["recovery"][0];
        let args = recovery["arguments"].clone();
        assert_eq!(recovery["tool"], "edit_schematic_component", "{body}");
        assert!(unresolved
            .uuids
            .iter()
            .any(|uuid| args["uuid"].as_str() == Some(uuid.as_str())));
        let handler = crate::mcp::handler::McpHandler::new(crate::tools::ServerConfig {
            auto_load_toolsets: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let edited = handler
            .handle_message(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": recovery["tool"], "arguments": args}
            }))
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(edited["isError"], false, "{edited}");
        let annotated = response_json(&annotate_file(&path, AnnotateOptions::default()));
        assert_eq!(annotated["outcome"]["status"], "complete", "{annotated}");
        let units = symbols_of(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(
            units
                .iter()
                .filter(|unit| unit.property_reference == "U?")
                .count(),
            0
        );
    }

    #[test]
    fn uuid_recovery_refuses_cached_project_that_does_not_own_the_sheet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("different-owner.kicad_sch");
        std::fs::write(&path, MULTI_UNIT).unwrap();
        std::fs::write(path.with_extension("kicad_pro"), "{}").unwrap();
        let symbols = symbols_of(MULTI_UNIT);
        let symbol = symbols
            .iter()
            .find(|symbol| !symbol.paths.is_empty())
            .unwrap();
        let row = &symbol.paths[0];
        let result = rename_instance_reference(
            &path,
            &symbol.uuid,
            Some(&row.project),
            Some(&row.path),
            "U1234",
        );
        assert!(result.is_error);
        assert!(response_json(&result).to_string().contains("does not own"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), MULTI_UNIT);
    }

    #[test]
    fn uuid_recovery_preserves_the_reference_showing_an_untouched_instance() {
        let symbols = symbols_of(REUSED_SHEET);
        let resistor = symbols
            .iter()
            .find(|symbol| symbol.property_reference.starts_with('R'))
            .unwrap();
        let source = set_every_reference(REUSED_SHEET, &resistor.uuid, "R?");
        let (_dir, path) = write_fixture(&source);
        let paths = symbols_of(&source)
            .into_iter()
            .find(|symbol| symbol.uuid == resistor.uuid)
            .unwrap()
            .paths;
        assert!(paths.len() > 1);
        let chosen = &paths[0];
        let result = rename_instance_reference(
            &path,
            &resistor.uuid,
            Some(&chosen.project),
            Some(&chosen.path),
            "R99999",
        );
        assert!(!result.is_error, "{result:?}");
        let after = symbols_of(&std::fs::read_to_string(&path).unwrap())
            .into_iter()
            .find(|symbol| symbol.uuid == resistor.uuid)
            .unwrap();
        assert_eq!(after.property_reference, "R?");
        for (before, after) in paths.iter().zip(&after.paths) {
            let reference = if before == chosen { "R99999" } else { "R?" };
            assert_eq!(after.reference, reference);
            assert_eq!(
                (&after.project, &after.path),
                (&before.project, &before.path)
            );
        }
    }

    #[test]
    fn native_page_order_wins_over_uuid_and_empty_root_reports_unannotated_child() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("multichannel_mixer.kicad_sch");
        let child = dir.path().join("channel_strip.kicad_sch");
        let root_source = include_str!("../../tests/fixtures/multichannel_mixer.kicad_sch");
        let root_symbols = konnect_sexp::writer::find_direct_child_blocks(root_source, "kicad_sch")
            .into_iter()
            .filter(|&(start, end)| {
                parse_sexp(&root_source[start..end]).unwrap().head() == Some("symbol")
            })
            .map(|(start, end)| SexpEdit::delete(start, end))
            .collect();
        let root_source = apply_edits(root_source.to_owned(), root_symbols);
        std::fs::write(&root, &root_source).unwrap();
        std::fs::write(
            root.with_extension("kicad_pro"),
            include_str!("../../tests/fixtures/multichannel_mixer.kicad_pro"),
        )
        .unwrap();
        let symbols = symbols_of(REUSED_SHEET);
        let resistor = symbols
            .iter()
            .find(|symbol| symbol.property_reference.starts_with('R'))
            .unwrap();
        let unannotated = set_every_reference(REUSED_SHEET, &resistor.uuid, "R?");
        std::fs::write(&child, &unannotated).unwrap();

        let report = response_json(&annotate_file(&root, AnnotateOptions::default()));
        assert_eq!(report["project"], "multichannel_mixer", "{report}");
        assert_eq!(report["scope"], "saved_schematic", "{report}");
        assert_eq!(report["written"], false, "{report}");
        assert!(
            report["other_sheets_unannotated"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["schematic"]
                    .as_str()
                    .unwrap()
                    .ends_with("channel_strip.kicad_sch")
                    && entry["unannotated_instances"] == 4),
            "{report}"
        );
        assert_eq!(std::fs::read_to_string(&root).unwrap(), root_source);
        assert_eq!(std::fs::read_to_string(&child).unwrap(), unannotated);

        let preview = response_json(&annotate_file(
            &child,
            AnnotateOptions {
                dry_run: true,
                ..Default::default()
            },
        ));
        let assignment_paths: Vec<&str> = preview["assigned"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap().rsplit('/').next().unwrap())
            .collect();
        assert_eq!(
            assignment_paths,
            [
                "8b945230-5f99-4834-98ec-44a11b86c8e7", // Page 2
                "28f12a69-adb8-432e-b16f-23450e62f642", // Page 3
                "b924e033-d20d-4b7d-8c8a-6be6c11f2802", // Page 4
                "eaae7191-0144-4728-9382-3abf6e7a2d68", // Page 5
            ],
            "{preview}"
        );
        assert_eq!(std::fs::read_to_string(&child).unwrap(), unannotated);
    }

    #[test]
    fn a_reused_sheet_reserves_numbers_project_wide() {
        let symbols = symbols_of(REUSED_SHEET);
        let resistor = symbols
            .iter()
            .find(|s| s.property_reference.starts_with('R'))
            .unwrap();
        assert_eq!(resistor.paths.len(), 4, "four instances of the sheet");
        let derived = set_every_reference(REUSED_SHEET, &resistor.uuid, "R?");
        let derived_symbols = symbols_of(&derived);
        let project = sole_project(&derived_symbols);
        let taken: BTreeSet<String> = derived_symbols
            .iter()
            .filter(|s| s.uuid != resistor.uuid)
            .flat_map(|s| s.paths.iter().map(|p| p.reference.clone()))
            .collect();

        let plan = plan_annotation(&derived_symbols, &project, false);
        let own: Vec<&Assignment> = plan
            .assignments
            .iter()
            .filter(|a| a.uuid == resistor.uuid)
            .collect();
        assert_eq!(own.len(), 4, "one assignment per instance path: {plan:?}");
        let numbers: BTreeSet<&str> = own.iter().map(|a| a.to.as_str()).collect();
        assert_eq!(numbers.len(), 4, "four distinct numbers: {plan:?}");
        assert!(
            numbers.iter().all(|n| !taken.contains(*n)),
            "a number used on any instance is never reused: {plan:?}"
        );
        assert_eq!(plan.assignments.len(), 4, "{plan:?}");
        assert!(plan.unresolved.is_empty(), "{plan:?}");

        let (_dir, path) = write_fixture(&derived);
        let body = response_json(&annotate_file(&path, AnnotateOptions::default()));
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        assert_eq!(body["project"], project, "{body}");
        let after = symbols_of(&std::fs::read_to_string(&path).unwrap());
        let all_r: Vec<String> = after
            .iter()
            .filter(|s| s.property_reference.starts_with('R'))
            .flat_map(|s| s.paths.iter().map(|p| p.reference.clone()))
            .collect();
        let distinct: BTreeSet<&String> = all_r.iter().collect();
        let resistors = after
            .iter()
            .filter(|s| s.property_reference.starts_with('R'))
            .count();
        assert_eq!(
            all_r.len(),
            4 * resistors,
            "every resistor on four instances"
        );
        assert_eq!(
            distinct.len(),
            all_r.len(),
            "every resistor instance keeps a unique reference: {all_r:?}"
        );
    }

    #[test]
    fn separate_projects_sharing_a_path_are_not_duplicates() {
        // 2k's instance record moves to another project on the same sheet
        // path: it is no longer one of adj's R1s, and adj's run leaves it
        // byte-identical.
        let mut derived = BEFORE.to_string();
        let (s, e) = symbol_block(&derived, UUID_2K).unwrap();
        let block = derived[s..e].replacen("(project \"adj\"", "(project \"other\"", 1);
        derived.replace_range(s..e, &block);
        let (s, e) = symbol_block(&derived, UUID_2K).unwrap();
        let other_block = derived[s..e].to_string();

        let symbols = symbols_of(&derived);
        let plan = plan_annotation(&symbols, "adj", false);
        assert_eq!(plan.duplicates_before.len(), 1, "{plan:?}");
        assert_eq!(
            plan.duplicates_before[0].uuids.len(),
            2,
            "1k and 3k only: {plan:?}"
        );
        assert!(!plan.duplicates_before[0]
            .uuids
            .contains(&UUID_2K.to_string()));
        assert_eq!(plan.outside_project.len(), 1, "{plan:?}");
        assert_eq!(plan.outside_project[0].uuid, UUID_2K);
        assert_eq!(plan.outside_project[0].projects, vec!["other".to_string()]);
        let other = plan_annotation(&symbols, "other", true);
        assert!(
            other.duplicates_before.is_empty() && other.assignments.is_empty(),
            "{other:?}"
        );

        let (_dir, path) = write_fixture(&derived);
        let body = response_json(&annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: true,
                dry_run: false,
                project: Some("adj".into()),
            },
        ));
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        assert_eq!(body["project"], "adj", "{body}");
        let after = std::fs::read_to_string(&path).unwrap();
        let (s, e) = symbol_block(&after, UUID_2K).unwrap();
        assert_eq!(
            &after[s..e],
            other_block,
            "the other project's record is byte-identical"
        );
    }

    #[test]
    fn edits_address_the_selected_projects_instance_entry() {
        // 1k carries records for two projects on the same sheet path, the
        // other project's first. adj's entry is unannotated; only it is written.
        let mut derived = BEFORE.to_string();
        let (s, e) = symbol_block(&derived, UUID_1K).unwrap();
        let block = &derived[s..e];
        let project_start = block.find("(project \"adj\"").unwrap();
        let project_block = find_enclosing_block(block, "project", project_start + 1).unwrap();
        let adj_record = block[project_block.0..project_block.1].to_string();
        let other_record = adj_record
            .replacen("(project \"adj\"", "(project \"other\"", 1)
            .replacen("(reference \"R1\")", "(reference \"R9\")", 1);
        let adj_unannotated = adj_record.replacen("(reference \"R1\")", "(reference \"R?\")", 1);
        let mut new_block = block.to_string();
        new_block.replace_range(
            project_block.0..project_block.1,
            &format!("{other_record}{adj_unannotated}"),
        );
        let needle = "(property \"Reference\" \"R1\"";
        let at = new_block.find(needle).unwrap() + "(property \"Reference\" \"".len();
        new_block.replace_range(at..at + 2, "R?");
        derived.replace_range(s..e, &new_block);

        let symbols = symbols_of(&derived);
        let one_k = symbols.iter().find(|s| s.uuid == UUID_1K).unwrap();
        assert_eq!(one_k.paths.len(), 2);
        assert_eq!(one_k.paths[0].project, "other");
        let plan = plan_annotation(&symbols, "adj", false);
        let a = plan
            .assignments
            .iter()
            .find(|a| a.uuid == UUID_1K)
            .expect("adj's entry is assigned");
        assert_eq!(
            (a.project.as_str(), a.from.as_str(), a.to.as_str()),
            ("adj", "R?", "R2")
        );

        let (_dir, path) = write_fixture(&derived);
        let body = response_json(&annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: false,
                dry_run: false,
                project: Some("adj".into()),
            },
        ));
        assert_eq!(body["written"], true, "{body}");
        let after = symbols_of(&std::fs::read_to_string(&path).unwrap());
        let one_k = after.iter().find(|s| s.uuid == UUID_1K).unwrap();
        let by_project: BTreeMap<&str, &str> = one_k
            .paths
            .iter()
            .map(|p| (p.project.as_str(), p.reference.as_str()))
            .collect();
        assert_eq!(by_project.get("adj"), Some(&"R2"));
        assert_eq!(
            by_project.get("other"),
            Some(&"R9"),
            "the other project's entry on the same path is untouched"
        );
        assert_eq!(one_k.property_reference, "R2");
    }

    #[test]
    fn resolve_duplicates_never_splits_a_multi_unit_package() {
        let symbols = symbols_of(MULTI_UNIT);
        let third = symbols
            .iter()
            .find(|s| s.property_reference == "U1" && s.unit == 3)
            .unwrap();
        let mut derived = MULTI_UNIT.to_string();
        let (s, e) = symbol_block(&derived, &third.uuid).unwrap();
        let block = derived[s..e].replacen("(unit 3)", "(unit 1)", 1);
        derived.replace_range(s..e, &block);

        let derived_symbols = symbols_of(&derived);
        let plan = plan_annotation(&derived_symbols, &sole_project(&derived_symbols), true);
        let group = plan
            .unresolved
            .iter()
            .find(|u| u.reference == "U1")
            .expect("U1 is reported");
        assert_eq!(group.reason, REASON_UNPROVEN_PACKAGE);
        assert_eq!(group.uuids.len(), 3);
        assert!(
            plan.assignments.iter().all(|a| a.from != "U1"),
            "nothing of U1 is renumbered: {plan:?}"
        );

        let (_dir, path) = write_fixture(&derived);
        let before = std::fs::read(&path).unwrap();
        let body = response_json(&annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: true,
                dry_run: false,
                project: None,
            },
        ));
        assert_eq!(body["outcome"]["status"], "partial", "{body}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn project_selection_is_refused_when_ambiguous_and_honoured_when_named() {
        let mut derived = BEFORE.to_string();
        let (s, e) = symbol_block(&derived, UUID_2K).unwrap();
        let block = derived[s..e].replacen("(project \"adj\"", "(project \"other\"", 1);
        derived.replace_range(s..e, &block);
        let (_dir, path) = write_fixture(&derived);
        let before = std::fs::read(&path).unwrap();

        let result = annotate_file(&path, AnnotateOptions::default());
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("invalid_argument"),
            "{result:?}"
        );
        let text = text_of(&result);
        assert!(
            text.contains("adj") && text.contains("other"),
            "the candidates are named: {text}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let wrong = annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: false,
                dry_run: true,
                project: Some("nope".into()),
            },
        );
        assert_eq!(
            extract_error_kind(&wrong).as_deref(),
            Some("invalid_argument")
        );

        let named = response_json(&annotate_file(
            &path,
            AnnotateOptions {
                resolve_duplicates: false,
                dry_run: true,
                project: Some("other".into()),
            },
        ));
        assert_eq!(named["project"], "other", "{named}");
        assert_eq!(
            named["outside_project"].as_array().map(Vec::len),
            Some(4),
            "1k, 3k and the two C? belong to adj only: {named}"
        );
    }

    #[test]
    fn numbers_used_on_the_projects_other_sheets_are_reserved() {
        // The multichannel demo's root sheet owns R1..R3; the child sheet,
        // annotated on its own, must not hand those numbers out.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("multichannel_mixer.kicad_pro"),
            include_str!("../../tests/fixtures/multichannel_mixer.kicad_pro"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("multichannel_mixer.kicad_sch"),
            include_str!("../../tests/fixtures/multichannel_mixer.kicad_sch"),
        )
        .unwrap();
        let symbols = symbols_of(REUSED_SHEET);
        let resistor = symbols
            .iter()
            .find(|s| s.property_reference.starts_with('R'))
            .unwrap();
        let derived = set_every_reference(REUSED_SHEET, &resistor.uuid, "R?");
        let child = dir.path().join("channel_strip.kicad_sch");
        std::fs::write(&child, &derived).unwrap();

        let root_numbers: BTreeSet<String> = symbols_of(include_str!(
            "../../tests/fixtures/multichannel_mixer.kicad_sch"
        ))
        .iter()
        .flat_map(|s| s.paths.iter().map(|p| p.reference.clone()))
        .filter(|r| r.starts_with('R'))
        .collect();
        assert!(
            root_numbers.contains("R1"),
            "the root sheet owns R1: {root_numbers:?}"
        );
        let (reserved, consulted, unreadable) = reserved_on_other_sheets(
            &dir.path().join("multichannel_mixer.kicad_sch"),
            &child,
            "multichannel_mixer",
        );
        assert_eq!(consulted.len(), 1, "the root only: {consulted:?}");
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert!(reserved["R"].contains(&1) && reserved["R"].contains(&3));

        let body = response_json(&annotate_file(&child, AnnotateOptions::default()));
        assert_eq!(body["outcome"]["status"], "complete", "{body}");
        assert_eq!(body["project"], "multichannel_mixer", "{body}");
        assert_eq!(
            body["other_sheets_consulted"].as_array().map(Vec::len),
            Some(1),
            "{body}"
        );
        let assigned: Vec<String> = body["assigned"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["to"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(assigned.len(), 4, "{body}");
        assert!(
            assigned.iter().all(|r| !root_numbers.contains(r)),
            "no number the root owns is handed out: {assigned:?}"
        );
    }

    fn concurrent_project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            (
                "ordering.kicad_pro",
                include_str!("../../tests/fixtures/concurrent_annotate/ordering.kicad_pro"),
            ),
            (
                "ordering.kicad_sch",
                include_str!("../../tests/fixtures/concurrent_annotate/ordering.kicad_sch"),
            ),
            (
                "a.kicad_sch",
                include_str!("../../tests/fixtures/concurrent_annotate/a.kicad_sch"),
            ),
            (
                "b.kicad_sch",
                include_str!("../../tests/fixtures/concurrent_annotate/b.kicad_sch"),
            ),
        ] {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        dir
    }

    fn project_references(dir: &Path) -> Vec<String> {
        ["a.kicad_sch", "b.kicad_sch"]
            .iter()
            .flat_map(|sheet| {
                symbols_of(&std::fs::read_to_string(dir.join(sheet)).unwrap())
                    .into_iter()
                    .flat_map(|symbol| symbol.paths.into_iter().map(|row| row.reference))
            })
            .collect()
    }

    #[test]
    fn a_sheet_annotated_by_another_session_mid_call_never_shares_a_number() {
        let dir = concurrent_project();
        let a = dir.path().join("a.kicad_sch");
        let b = dir.path().join("b.kicad_sch");
        let a_before = std::fs::read_to_string(&a).unwrap();

        let result = annotate_file_with_persistence(&a, AnnotateOptions::default(), |commit| {
            let other = response_json(&annotate_file(&b, AnnotateOptions::default()));
            assert_eq!(other["outcome"]["status"], "complete", "{other}");
            commit_annotation(commit)
        });

        let references = project_references(dir.path());
        let distinct: BTreeSet<_> = references.iter().collect();
        assert_eq!(
            distinct.len(),
            references.len(),
            "duplicate reference saved: {references:?}"
        );
        let body = response_json(&result);
        assert_eq!(body["outcome"]["status"], "failed", "{body}");
        assert_eq!(body["outcome"]["retry"]["safe"], true, "{body}");
        assert_eq!(extract_error_kind(&result).as_deref(), Some("conflict"));
        assert!(text_of(&result).contains("annotate_schematic"), "{body}");
        assert_eq!(
            body["error"]["paths"],
            json!([b.display().to_string()]),
            "the caller's spelling of the changed sheet: {body}"
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), a_before);

        let rerun = response_json(&annotate_file(&a, AnnotateOptions::default()));
        assert_eq!(rerun["outcome"]["status"], "complete", "{rerun}");
        assert_eq!(project_references(dir.path()), ["R2", "R1"]);
    }

    #[test]
    fn a_project_file_changed_mid_call_is_a_retryable_conflict_named_as_given() {
        let dir = concurrent_project();
        let a = dir.path().join("a.kicad_sch");
        let project = dir.path().join("ordering.kicad_pro");
        let a_before = std::fs::read_to_string(&a).unwrap();

        let result = annotate_file_with_persistence(&a, AnnotateOptions::default(), |commit| {
            let saved = std::fs::read_to_string(&project).unwrap();
            std::fs::write(&project, format!("{saved}\n")).unwrap();
            commit_annotation(commit)
        });

        let body = response_json(&result);
        assert_eq!(body["outcome"]["status"], "failed", "{body}");
        assert_eq!(body["outcome"]["retry"]["safe"], true, "{body}");
        assert_eq!(
            body["error"]["paths"],
            json!([project.display().to_string()]),
            "{body}"
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), a_before);
    }

    /// Annotate sheet `b` to R1, so an unreadable `b` hides a used number.
    fn project_with_b_numbered() -> (tempfile::TempDir, PathBuf, PathBuf, String) {
        let dir = concurrent_project();
        let a = dir.path().join("a.kicad_sch");
        let b = dir.path().join("b.kicad_sch");
        let numbered = response_json(&annotate_file(&b, AnnotateOptions::default()));
        assert_eq!(numbered["outcome"]["status"], "complete", "{numbered}");
        assert_eq!(project_references(dir.path()), ["R?", "R1"]);
        let b_saved = std::fs::read_to_string(&b).unwrap();
        (dir, a, b, b_saved)
    }

    /// Insert a sheet node pointing at `file` into the schematic at `into`.
    fn add_sheet_reference(into: &Path, file: &str) {
        let saved = std::fs::read_to_string(into).unwrap();
        let close = saved.trim_end().len() - 1;
        let sheet = format!(
            "\t(sheet (at 10 10) (size 10 10) \
             (uuid \"7f2c3a10-0000-4000-8000-000000000189\") \
             (property \"Sheetname\" \"loop\" (at 10 9 0)) \
             (property \"Sheetfile\" \"{file}\" (at 10 21 0)))\n"
        );
        std::fs::write(
            into,
            format!("{}{sheet}{}", &saved[..close], &saved[close..]),
        )
        .unwrap();
    }

    fn named_project() -> AnnotateOptions {
        AnnotateOptions {
            project: Some("ordering".into()),
            ..Default::default()
        }
    }

    fn dry_run() -> AnnotateOptions {
        AnnotateOptions {
            dry_run: true,
            ..Default::default()
        }
    }

    /// Keep `b` a parseable schematic whose symbols cannot be read.
    fn break_symbols(b: &Path, b_saved: &str) {
        assert!(b_saved.contains("(reference \"R1\")"));
        std::fs::write(
            b,
            b_saved.replace("(reference \"R1\")", "(designator \"R1\")"),
        )
        .unwrap();
    }

    /// Run a real annotation of `a` and assert it was refused untouched.
    fn assert_blocked(a: &Path, options: AnnotateOptions, expected_reasons: &[String]) -> Value {
        let a_before = std::fs::read_to_string(a).unwrap();
        let result = annotate_file(a, options);
        let body = response_json(&result);
        assert!(result.is_error, "{body}");
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("plan_blocked"),
            "{body}"
        );
        assert_eq!(body["error"]["operation"], "annotate_schematic", "{body}");
        assert_eq!(body["error"]["reasons"], json!(expected_reasons), "{body}");
        assert_eq!(body["outcome"]["status"], "failed", "{body}");
        assert_eq!(body["outcome"]["source"], "saved_file", "{body}");
        assert_eq!(body["outcome"]["completed"], 0, "{body}");
        assert_eq!(body["outcome"]["failed"], 1, "{body}");
        assert_eq!(body["outcome"]["retry"]["safe"], true, "{body}");
        assert_eq!(body["outcome"]["retry"]["scope"], "whole_request", "{body}");
        let instruction = body["outcome"]["retry"]["instruction"].as_str().unwrap();
        assert!(instruction.starts_with("Do not repeat"), "{body}");
        let message = body["message"].as_str().unwrap();
        for reason in expected_reasons {
            assert!(message.contains(reason.as_str()), "{body}");
        }
        assert_eq!(std::fs::read_to_string(a).unwrap(), a_before);
        body
    }

    /// Unproven ownership is refused, and the refusal names the broken sheet.
    fn assert_ownership_refusal_names(a: &Path, reason: &str) {
        let a_before = std::fs::read_to_string(a).unwrap();
        let result = annotate_file(a, AnnotateOptions::default());
        let body = response_json(&result);
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("invalid_argument"),
            "{body}"
        );
        let message = body["message"].as_str().unwrap();
        assert!(message.contains(reason), "{body}");
        assert!(!message.contains("Pass project"), "{body}");
        assert!(message.contains("Fix each listed file"), "{body}");
        assert_eq!(std::fs::read_to_string(a).unwrap(), a_before);
    }

    #[test]
    fn an_unparseable_sheet_blocks_annotation_that_could_reuse_its_numbers() {
        let (dir, a, b, b_saved) = project_with_b_numbered();
        std::fs::write(&b, "(kicad_sch (version 20250114)").unwrap();
        let reason = format!("{}: is not a KiCad schematic", b.display());

        assert_ownership_refusal_names(&a, &reason);
        // Naming the project used to skip every other sheet and save R1.
        assert_blocked(&a, named_project(), std::slice::from_ref(&reason));
        std::fs::write(&b, &b_saved).unwrap();
        assert_eq!(project_references(dir.path()), ["R?", "R1"]);

        let rerun = response_json(&annotate_file(&a, AnnotateOptions::default()));
        assert_eq!(rerun["outcome"]["status"], "complete", "{rerun}");
        assert_eq!(rerun["plan_status"], "ready", "{rerun}");
        assert_eq!(rerun["blocking_reasons"], json!([]), "{rerun}");
        assert_eq!(project_references(dir.path()), ["R2", "R1"]);
    }

    #[test]
    fn a_missing_sheet_blocks_annotation() {
        let (_dir, a, b, _) = project_with_b_numbered();
        std::fs::remove_file(&b).unwrap();
        let reason = format!("{}: not found", b.display());
        assert_ownership_refusal_names(&a, &reason);
        assert_blocked(&a, named_project(), &[reason]);
    }

    #[test]
    fn a_broken_project_file_is_named_and_never_bypassed() {
        let (dir, a, _, _) = project_with_b_numbered();
        let project = dir.path().join("ordering.kicad_pro");
        std::fs::write(&project, "{ not json").unwrap();
        let reason = format!("{}: is not a readable KiCad project", project.display());
        assert_ownership_refusal_names(&a, &reason);

        let a_before = std::fs::read_to_string(&a).unwrap();
        let result = annotate_file(&a, named_project());
        let body = response_json(&result);
        assert_eq!(
            extract_error_kind(&result).as_deref(),
            Some("invalid_argument"),
            "{body}"
        );
        assert!(
            body["message"].as_str().unwrap().contains(&reason),
            "{body}"
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), a_before);
    }

    #[test]
    fn a_sheet_whose_symbols_cannot_be_read_blocks_annotation() {
        let (_dir, a, b, b_saved) = project_with_b_numbered();
        break_symbols(&b, &b_saved);
        let reasons = [format!("{}: its symbols cannot be read", b.display())];
        assert_blocked(&a, AnnotateOptions::default(), &reasons);
        assert_blocked(&a, named_project(), &reasons);
    }

    #[test]
    fn a_recursive_sheet_reference_blocks_annotation_and_names_its_parent() {
        let (_dir, a, b, _) = project_with_b_numbered();
        add_sheet_reference(&b, "b.kicad_sch");
        assert_blocked(
            &a,
            AnnotateOptions::default(),
            &[format!(
                "{}: referenced recursively from {}",
                b.display(),
                b.display()
            )],
        );

        // The target itself closing the cycle names the parent to fix.
        let (_dir, a, _, _) = project_with_b_numbered();
        add_sheet_reference(&a, "a.kicad_sch");
        assert_blocked(
            &a,
            named_project(),
            &[format!(
                "{}: referenced recursively from {}",
                a.display(),
                a.display()
            )],
        );
    }

    #[test]
    fn a_dry_run_reports_the_blocking_reasons_a_real_run_refuses_with() {
        let (dir, a, b, b_saved) = project_with_b_numbered();
        let ready = response_json(&annotate_file(&a, dry_run()));
        assert_eq!(ready["plan_status"], "ready", "{ready}");
        assert_eq!(ready["blocking_reasons"], json!([]), "{ready}");

        break_symbols(&b, &b_saved);
        let a_before = std::fs::read_to_string(&a).unwrap();
        let result = annotate_file(&a, dry_run());
        let dry = response_json(&result);
        assert!(!result.is_error, "{dry}");
        assert_eq!(dry["written"], false, "{dry}");
        assert_eq!(dry["outcome"]["status"], "partial", "{dry}");
        assert_eq!(dry["plan_status"], "blocked", "{dry}");
        assert!(
            dry["message"]
                .as_str()
                .unwrap()
                .contains("would be refused"),
            "{dry}"
        );
        assert_eq!(
            dry["outcome"]["retry"]["instruction"]
                .as_str()
                .map(|text| text.starts_with("Do not repeat")),
            Some(true),
            "{dry}"
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), a_before);

        let reasons = [format!("{}: its symbols cannot be read", b.display())];
        let refused = assert_blocked(&a, AnnotateOptions::default(), &reasons);
        assert_eq!(dry["blocking_reasons"], refused["error"]["reasons"]);
        assert_eq!(project_references_of(dir.path(), "a.kicad_sch"), ["R?"]);
    }

    #[test]
    fn nothing_to_assign_is_not_blocked_by_an_unreadable_sheet() {
        let (dir, a, b, b_saved) = project_with_b_numbered();
        let first = response_json(&annotate_file(&a, AnnotateOptions::default()));
        assert_eq!(first["outcome"]["status"], "complete", "{first}");
        break_symbols(&b, &b_saved);

        let result = annotate_file(&a, AnnotateOptions::default());
        let body = response_json(&result);
        assert!(!result.is_error, "{body}");
        assert_eq!(body["written"], false, "{body}");
        assert_eq!(body["outcome"]["status"], "partial", "{body}");
        assert_eq!(body["plan_status"], "ready", "{body}");
        assert_eq!(
            body["other_sheets_unreadable"],
            json!([b.display().to_string()]),
            "{body}"
        );
        assert_eq!(project_references_of(dir.path(), "a.kicad_sch"), ["R2"]);
    }

    fn project_references_of(dir: &Path, sheet: &str) -> Vec<String> {
        symbols_of(&std::fs::read_to_string(dir.join(sheet)).unwrap())
            .into_iter()
            .flat_map(|symbol| symbol.paths.into_iter().map(|row| row.reference))
            .collect()
    }

    #[test]
    fn one_project_shares_one_journal_root_unless_the_sheet_lives_outside_it() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("p");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::create_dir_all(dir.path().join("shared")).unwrap();
        let file = project.join("p.kicad_pro");
        std::fs::write(&file, "{}").unwrap();
        let root = canonical_file(&project);
        let nested = root.join("sub").join("a.kicad_sch");
        let outside = canonical_file(&dir.path().join("shared")).join("x.kicad_sch");

        assert_eq!(journal_root(&nested, Some(&file)), Some(root.clone()));
        assert_eq!(
            journal_root(&outside, Some(&file)),
            outside.parent().map(Path::to_path_buf)
        );
        assert_eq!(journal_root(&nested, None), Some(root.join("sub")));
    }

    /// Data rows of a kicad-cli BOM; the header is translated by KiCad.
    fn bom_rows(csv: &str) -> BTreeSet<String> {
        csv.lines().skip(1).map(str::to_owned).collect()
    }

    #[test]
    #[ignore = "needs a real kicad-cli; set KICAD_CLI"]
    fn kicad_lists_both_parts_after_concurrent_annotation_and_rerun() {
        let dir = concurrent_project();
        let a = dir.path().join("a.kicad_sch");
        let b = dir.path().join("b.kicad_sch");
        let first = annotate_file_with_persistence(&a, AnnotateOptions::default(), |commit| {
            annotate_file(&b, AnnotateOptions::default());
            commit_annotation(commit)
        });
        assert_eq!(response_json(&first)["outcome"]["status"], "failed");
        annotate_file(&a, AnnotateOptions::default());

        let bom = dir.path().join("bom.csv");
        let config = dir.path().join("kicad-config");
        let status = std::process::Command::new(
            std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".to_string()),
        )
        .args(["sch", "export", "bom", "--output"])
        .arg(&bom)
        .arg(dir.path().join("ordering.kicad_sch"))
        .env("KICAD_CONFIG_HOME", &config)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
        assert!(status.success(), "kicad-cli exited {status}");
        assert_eq!(
            bom_rows(&std::fs::read_to_string(&bom).unwrap()),
            bom_rows(include_str!(
                "../../tests/fixtures/concurrent_annotate/distinct.bom.csv"
            )),
        );
    }
}

#[cfg(test)]
mod annotation_evidence_contract_tests {
    use super::*;

    const SOURCE: &str = include_str!("../../tests/fixtures/annotate_duplicates.kicad_sch");

    #[test]
    fn annotation_readback_refuses_count_path_reference_and_property_loss() {
        let before = placed_symbols(&parse_sexp(SOURCE).unwrap()).unwrap();
        let project = before[0].paths[0].project.clone();
        let plan = plan_annotation(&before, &project, true);
        let edited = apply_edits(
            SOURCE.to_owned(),
            plan_edits(SOURCE, &before, &plan).unwrap(),
        );
        let after = placed_symbols(&parse_sexp(&edited).unwrap()).unwrap();
        verify_applied(&before, &after, &plan).unwrap();
        for (fault, expected) in [
            ("count", "symbol count changed"),
            ("uuid", "vanished"),
            ("path_count", "lost or gained an instance path"),
            ("path_identity", "lost instance path"),
            ("reference", "expected"),
            ("property", "Reference property reads"),
        ] {
            let mut incomplete = after.clone();
            match fault {
                "count" => {
                    incomplete.pop();
                }
                "uuid" => incomplete[0].uuid = "different-symbol".into(),
                "path_count" => incomplete[0].paths.clear(),
                "path_identity" => incomplete[0].paths[0].path = "/different-sheet".into(),
                "reference" => incomplete[0].paths[0].reference = "wrong-reference".into(),
                "property" => incomplete[0].property_reference = "wrong-property".into(),
                _ => unreachable!(),
            }
            let error = verify_applied(&before, &incomplete, &plan).unwrap_err();
            assert!(error.contains(expected), "{fault}: {error}");
        }
    }

    #[test]
    fn derived_library_units_follow_inheritance_and_bound_missing_or_cyclic_parents() {
        let source = r#"(kicad_sch (lib_symbols
            (symbol "Test:Parent" (symbol "Parent_1_1") (symbol "Parent_2_1"))
            (symbol "Test:Child" (extends "Test:Parent"))
            (symbol "Test:Orphan" (extends "Test:Missing"))
            (symbol "Test:LoopA" (extends "Test:LoopB"))
            (symbol "Test:LoopB" (extends "Test:LoopA"))))"#;
        let units = lib_symbol_units(&parse_sexp(source).unwrap());
        assert_eq!(units["Test:Child"], 2);
        assert_eq!(units["Test:Parent"], 2);
        assert_eq!(units["Test:Orphan"], 1);
        assert_eq!(units["Test:LoopA"], 1);
        assert_eq!(units["Test:LoopB"], 1);
    }

    #[test]
    fn an_instance_without_paths_is_unresolved_instead_of_assigned_a_guessed_reference() {
        let mut symbols = placed_symbols(&parse_sexp(SOURCE).unwrap()).unwrap();
        let project = symbols[0].paths[0].project.clone();
        let uuid = symbols[0].uuid.clone();
        symbols[0].paths.clear();
        let plan = plan_annotation(&symbols, &project, true);
        assert!(plan
            .unresolved
            .iter()
            .any(|entry| entry.uuids.contains(&uuid) && entry.reason == REASON_NO_INSTANCE));
        assert!(!plan
            .assignments
            .iter()
            .any(|assignment| assignment.uuid == uuid));
    }

    #[test]
    fn multi_unit_package_requires_consistent_values_distinct_units_and_valid_unit_ranges() {
        let source = include_str!("../../tests/fixtures/ecc83_multiunit.kicad_sch");
        let symbols = placed_symbols(&parse_sexp(source).unwrap()).unwrap();
        let package: Vec<_> = symbols
            .into_iter()
            .filter(|symbol| symbol.property_reference == "U1")
            .collect();
        assert_eq!(
            package_identity(&package.iter().collect::<Vec<_>>()),
            Identity::OnePackage
        );
        for fault in [
            "value",
            "unit_range",
            "duplicate_unit",
            "missing_definition",
            "mixed_library",
        ] {
            let mut ambiguous = package.clone();
            match fault {
                "value" => ambiguous[0].value = "different".into(),
                "unit_range" => ambiguous[0].unit = u32::MAX,
                "duplicate_unit" => ambiguous[0].unit = ambiguous[1].unit,
                "missing_definition" => ambiguous[0].unit_count = None,
                "mixed_library" => ambiguous[0].lib_symbol = "Other:Part".into(),
                _ => unreachable!(),
            }
            assert!(
                matches!(
                    package_identity(&ambiguous.iter().collect::<Vec<_>>()),
                    Identity::Unproven(_)
                ),
                "{fault}"
            );
        }
        let mut invalid_single = package[0].clone();
        invalid_single.unit_count = Some(1);
        invalid_single.unit = 2;
        assert!(matches!(
            package_identity(&[&invalid_single]),
            Identity::Unproven(_)
        ));
    }
}
