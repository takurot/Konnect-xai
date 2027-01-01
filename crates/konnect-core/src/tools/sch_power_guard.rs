//! The join guard of the power symbol tools: what new power symbols would
//! join on this sheet, and the refusals it leads to (#22, #37,
//! `docs/plans/issue-37-power-symbols.md`).

use super::{pins_at, PlacedPin};
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tools::sch_connectivity::{analysis_net_name, wire_covers_point, NetRoot};
use crate::tools::sch_label_rename_guard::{merges_from_additions, SheetNets};
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{extract_wires, Wire};
use konnect_sexp::SexpNode;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// A symbol the candidate adds: its uuid, where its pins land, and the pins
/// of other parts that the wires added with it join to it.
pub(super) struct NewSymbol<'a> {
    pub(super) uuid: &'a str,
    pub(super) pins: &'a [PlacedPin],
    pub(super) barred: Vec<(f64, f64)>,
}

/// One join the new symbols would make.
pub(super) struct Join {
    pub(super) reason: String,
    nets: Vec<String>,
    pub(super) summary: Value,
    /// Positions of the new symbols that reach the joined nets.
    pub(super) symbols: Vec<usize>,
    /// The joined nets those symbols reach directly, empty when they join
    /// the nets by name.
    pub(super) roots: BTreeSet<NetRoot>,
}

/// What the join guard found on the candidate.
pub(super) struct Guard {
    pub(super) joins: Vec<Join>,
    /// Placements whose pins the guard cannot see, before or after the
    /// write. A placement the new definition resolves counts: embedding it
    /// gives that placement pins, and so a net, the caller never named.
    pub(super) unlisted: Vec<String>,
    /// The nets of the candidate.
    pub(super) after: SheetNets,
}

/// Joins that `new` symbols of the rail `power_net` make on this sheet: a
/// second name on their net (a label, power symbol or hidden power pin, read
/// on the candidate graph), a sheet pin of another name, and a merge that
/// reaches more than the requested nets and groups already named only
/// `power_net`. `requested` holds the before groups of the pins the caller
/// named; a point names no group (`None`), so one group of any name passes as
/// the net at the point. A symbol that names no net (a `PWR_FLAG`) shares no
/// name with any group, so every merge it makes is foreign, one that joins
/// two requested pins included.
pub(super) fn join_guard(
    before: &mut SheetNets,
    before_tree: &SexpNode,
    candidate: &str,
    power_net: &str,
    new: &[NewSymbol],
    requested: Option<&BTreeSet<NetRoot>>,
) -> Result<Guard, String> {
    let names_rail = new
        .iter()
        .flat_map(|symbol| symbol.pins)
        .any(|pin| pin.kind == "power_in");
    let rail = analysis_net_name(power_net);
    let shared = names_rail.then_some(rail.as_str());
    // Read only for a conflict, which most calls do not have.
    let mut reach: Option<Reach> = None;
    let mut after = SheetNets::with_power_pins(candidate)?;
    let unlisted: BTreeSet<String> = before
        .unlisted()
        .iter()
        .chain(after.unlisted())
        .cloned()
        .collect();
    let mut joins = Vec::new();
    for merge in merges_from_additions(before, &after)? {
        let foreign: Vec<NetRoot> = merge
            .before_groups()
            .filter(|&(root, names)| {
                let named = requested.is_some_and(|roots| roots.contains(&root));
                !names_rail || (!named && *names != [rail.clone()])
            })
            .map(|(root, _)| root)
            .collect();
        if foreign.len() <= usize::from(requested.is_none()) {
            continue;
        }
        let (symbols, roots) = reach
            .get_or_insert_with(|| Reach::of(before, before_tree, new))
            .at_fault(foreign, before, shared);
        joins.push(Join {
            reason: merge
                .change
                .reason_for(&format!("a {rail} pin at {}", at(new, &symbols))),
            nets: merge
                .before_groups()
                .flat_map(|(_, names)| names.iter().cloned())
                .collect(),
            summary: merge.change.to_json(),
            symbols,
            roots,
        });
    }
    // Symbols that name the rail are all on one net, which KiCad joins by
    // name, so the first of them stands for all. One that names nothing
    // carries no label and has no names to compare.
    let uuid = new.first().map_or("", |symbol| symbol.uuid);
    let others: BTreeSet<String> = after
        .names_on_label_net(uuid)
        .into_iter()
        .filter(|name| *name != rail)
        .collect();
    if !others.is_empty() {
        let origins = before.roots_named(&others);
        let (symbols, roots) = reach
            .get_or_insert_with(|| Reach::of(before, before_tree, new))
            .at_fault(origins, before, shared);
        let reason = format!(
            "the net at {} would carry '{rail}' and {}: two names on one net",
            at(new, &symbols),
            quoted(&others)
        );
        let nets: Vec<String> = others.into_iter().chain([rail.clone()]).collect();
        joins.push(Join {
            reason,
            summary: json!({ "kind": "second_name", "nets": nets }),
            nets,
            symbols,
            roots,
        });
    }
    let (pins, origins): (Vec<String>, Vec<NetRoot>) = after
        .sheet_pins_on_label_net(uuid, before)
        .into_iter()
        .filter(|(name, _)| analysis_net_name(name) != rail)
        .unzip();
    if !pins.is_empty() {
        let (symbols, roots) = reach
            .get_or_insert_with(|| Reach::of(before, before_tree, new))
            .at_fault(origins, before, shared);
        let reason = format!(
            "the net at {} leaves this sheet through sheet pin {}, and '{rail}' would rename \
             it on both sheets",
            at(new, &symbols),
            quoted(&pins)
        );
        let nets: Vec<String> = pins.iter().cloned().chain([rail.clone()]).collect();
        joins.push(Join {
            reason,
            summary: json!({ "kind": "sheet_pin", "sheet_pins": pins, "nets": nets }),
            nets,
            symbols,
            roots,
        });
    }
    Ok(Guard {
        joins,
        unlisted: unlisted.into_iter().collect(),
        after,
    })
}

/// The before groups a new symbol's pins reach: the net at each pin, and the
/// net of each wire through it, which the symbol's junction joins.
fn touched_roots(before: &mut SheetNets, wires: &[Wire], pins: &[PlacedPin]) -> BTreeSet<NetRoot> {
    pins.iter()
        .flat_map(|pin| {
            let (x, y) = pin.at;
            wires
                .iter()
                .filter(move |wire| wire_covers_point(x, y, wire))
                .map(|wire| (wire.x1, wire.y1))
                .chain([(x, y)])
        })
        .map(|(x, y)| before.root_at(x, y))
        .collect()
}

/// Which before groups the new symbols reach, for naming the ones at fault.
struct Reach {
    symbols: usize,
    by_root: BTreeMap<NetRoot, Vec<usize>>,
}

impl Reach {
    fn of(before: &mut SheetNets, before_tree: &SexpNode, new: &[NewSymbol]) -> Self {
        let wires = extract_wires(before_tree);
        let mut by_root: BTreeMap<NetRoot, Vec<usize>> = BTreeMap::new();
        for (index, symbol) in new.iter().enumerate() {
            let mut roots = touched_roots(before, &wires, symbol.pins);
            roots.extend(symbol.barred.iter().map(|&(x, y)| before.root_at(x, y)));
            for root in roots {
                by_root.entry(root).or_default().push(index);
            }
        }
        Self {
            symbols: new.len(),
            by_root,
        }
    }

    /// The new symbols that join the before groups `origins`, and those groups
    /// that they reach directly. Symbols that
    /// share a name are on one net, so reaching one group is enough, and a
    /// group that already carries the `shared` name takes in all of them, as
    /// does one that no symbol reaches directly. Symbols that name nothing
    /// join only by a junction, so one is at fault only where it reaches two
    /// of the groups itself.
    fn at_fault(
        &self,
        origins: impl IntoIterator<Item = NetRoot>,
        before: &SheetNets,
        shared: Option<&str>,
    ) -> (Vec<usize>, BTreeSet<NetRoot>) {
        let all = || ((0..self.symbols).collect(), BTreeSet::new());
        let needed = if shared.is_some() { 1 } else { 2 };
        let mut reached: BTreeMap<usize, usize> = BTreeMap::new();
        let mut roots = BTreeSet::new();
        for root in origins {
            let by_name = shared.is_some_and(|name| before.names_of_root(root).contains(name));
            match self.by_root.get(&root) {
                Some(reaching) if !by_name => {
                    roots.insert(root);
                    for &symbol in reaching {
                        *reached.entry(symbol).or_default() += 1;
                    }
                }
                None if shared.is_none() => {}
                _ => return all(),
            }
        }
        let at_fault: Vec<usize> = reached
            .into_iter()
            .filter_map(|(symbol, groups)| (groups >= needed).then_some(symbol))
            .collect();
        if at_fault.is_empty() {
            return all();
        }
        (at_fault, roots)
    }
}

fn at(new: &[NewSymbol], symbols: &[usize]) -> String {
    pins_at(symbols.iter().flat_map(|&symbol| new[symbol].pins))
}

fn quoted<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let names: Vec<String> = names.into_iter().map(|name| format!("'{name}'")).collect();
    names.join(", ")
}

/// The refusal for `joins`, which the caller can allow with `allow_join`.
pub(super) fn refuse_joins(operation: &str, joins: &[Join], new: &[NewSymbol]) -> CallToolResult {
    let nets: BTreeSet<String> = joins.iter().flat_map(|join| join.nets.clone()).collect();
    let symbols: BTreeSet<usize> = joins.iter().flat_map(|join| join.symbols.clone()).collect();
    let mut at: Vec<[f64; 2]> = symbols
        .iter()
        .flat_map(|&symbol| new[symbol].pins)
        .map(|pin| [round6(pin.at.0), round6(pin.at.1)])
        .collect();
    at.dedup();
    let reasons: Vec<&str> = joins.iter().map(|join| join.reason.as_str()).collect();
    let message = format!(
        "{operation} wrote nothing: {}; set allow_join: true to join the nets explicitly",
        reasons.join("; ")
    );
    CallToolResult::error_kind(
        ToolErrorKind::WouldJoinNets {
            nets: nets.into_iter().collect(),
            at,
        },
        message,
    )
}

pub(super) fn plan_blocked(operation: &str, reasons: Vec<String>) -> CallToolResult {
    let message = format!("{operation} wrote nothing: {}", reasons.join("; "));
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: operation.to_owned(),
            reasons,
        },
        message,
    )
}

pub(super) fn unlisted_reason(unlisted: &[String]) -> String {
    format!(
        "the library definition of {} does not resolve, so their pins are on no net here and \
         the join check cannot see them; fix the symbol, or set allow_join: true to place the \
         symbol unchecked against them",
        unlisted.join(", ")
    )
}
