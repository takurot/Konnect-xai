//! What a label rename does to one sheet's nets, for
//! `rename_schematic_net_label` (#37, `docs/plans/issue-37-rename-net-label.md`).
//!
//! On one sheet KiCad joins every point that carries the same name, whatever
//! the label kind (checked against kicad-cli 10.0.8). A rename therefore
//! changes connectivity only through names, and every name sits on a label,
//! power symbol or sheet pin, so grouping those items before and after
//! decides whether nets were joined or split. Pins are grouped as well, but
//! only to name what moved.

use super::sch_connectivity::PowerPinReach;
use super::sch_connectivity::{analysis_net_graph_with, analysis_net_labels, analysis_net_name};
use super::sch_connectivity::{NetGraph, NetRoot as NetGraphRoot};
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{
    extract_symbol_instances, extract_wires, find_lib_symbol, parse_at, pin_endpoint, Label,
    LabelKind,
};
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// At most this many pins are named per side of a change.
const PIN_LIST_LIMIT: usize = 8;

/// Brace tokens KiCad's `UnescapeString` reads back as one character; any
/// other brace group in a label is bus syntax.
const ESCAPE_TOKENS: &[&str] = &[
    "dblquote",
    "quote",
    "lt",
    "gt",
    "backslash",
    "slash",
    "bar",
    "comma",
    "colon",
    "space",
    "dollar",
    "tab",
    "return",
    "brace",
];

// ─── Bus syntax ───────────────────────────────────────────────────────────────

/// `PREFIX[lo..hi]` as (prefix, lo, hi), or `None` when `text` is no vector.
fn vector_parts(text: &str) -> Option<(&str, u64, u64)> {
    let inner = text.strip_suffix(']')?;
    let open = inner.rfind('[')?;
    let (lo, hi) = inner[open + 1..].split_once("..")?;
    let lo = lo.parse().ok()?;
    let hi = hi.parse().ok()?;
    Some((&inner[..open], lo, hi))
}

/// The byte offset of the first `{` that opens a bus group: not overbar,
/// superscript or subscript markup, not a text variable, not an escape token.
fn group_open(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'{' {
            index += 1;
            continue;
        }
        let Some(close) = text[index..].find('}').map(|offset| index + offset) else {
            return Some(index);
        };
        let marked = index > 0 && matches!(bytes[index - 1], b'~' | b'^' | b'_' | b'$');
        if !marked && !ESCAPE_TOKENS.contains(&&text[index + 1..close]) {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Whether a label text is a bus label in KiCad: a vector or a brace group.
pub(crate) fn is_bus_name(text: &str) -> bool {
    vector_parts(text).is_some() || group_open(text).is_some()
}

fn in_vector(name: &str, prefix: &str, lo: u64, hi: u64) -> bool {
    name.strip_prefix(prefix)
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|digits| digits.parse::<u64>().ok())
        .is_some_and(|n| (lo.min(hi)..=lo.max(hi)).contains(&n))
}

/// Whether `name` is one of the nets the bus label `bus` carries. Aliases
/// defined in the project are not resolved.
pub(crate) fn is_bus_member(name: &str, bus: &str) -> bool {
    if let Some((prefix, lo, hi)) = vector_parts(bus) {
        return in_vector(name, prefix, lo, hi);
    }
    let Some(open) = group_open(bus) else {
        return false;
    };
    let prefix = &bus[..open];
    let Some(close) = bus[open..].rfind('}').map(|offset| open + offset) else {
        return false;
    };
    let local = if prefix.is_empty() {
        Some(name)
    } else {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('.'))
    };
    let Some(local) = local else {
        return false;
    };
    bus[open + 1..close]
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|member| !member.is_empty())
        .any(|member| match vector_parts(member) {
            Some((member_prefix, lo, hi)) => in_vector(local, member_prefix, lo, hi),
            None => member == local,
        })
}

// ─── The sheet's net groups ───────────────────────────────────────────────────

/// One thing on the sheet that belongs to a net. Keys never include a label's
/// text, so a renamed label is the same item before and after.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Item {
    Label {
        kind: &'static str,
        id: String,
    },
    SheetPin {
        sheet: String,
        name: String,
        ordinal: usize,
    },
    Pin {
        placement: String,
        number: String,
        ordinal: usize,
    },
}

/// How a report names one item, and whether the net continues off the sheet
/// through it.
#[derive(Debug, Clone)]
struct ItemView {
    text: String,
    off_sheet: bool,
    pin: bool,
}

fn kind_tag(kind: LabelKind) -> &'static str {
    match kind {
        LabelKind::NetLabel => "label",
        LabelKind::GlobalLabel => "global label",
        LabelKind::HierarchicalLabel => "hierarchical label",
        LabelKind::PowerSymbol => "power symbol",
    }
}

/// Every item of one sheet state with its net group.
pub(crate) struct SheetNets {
    graph: NetGraph,
    labels: Vec<Label>,
    roots: BTreeMap<Item, NetGraphRoot>,
    views: HashMap<Item, ItemView>,
    /// References of symbols whose library pin geometry did not resolve.
    unlisted: Vec<String>,
}

impl SheetNets {
    pub(crate) fn of(source: &str) -> Result<Self, String> {
        Self::read(source, PowerPinReach::AnywhereOnWire)
    }

    /// The sheet with power pins read as the pins they are: one meets a wire
    /// interior only through a junction, and every power symbol pin is a
    /// terminal of the net it is on, including one that names no net (a
    /// `PWR_FLAG`'s `power_out`, a symbol with an empty Value).
    pub(crate) fn with_power_pins(source: &str) -> Result<Self, String> {
        Self::read(source, PowerPinReach::EndsAndJunctions)
    }

    fn read(source: &str, power_pins: PowerPinReach) -> Result<Self, String> {
        let tree =
            parse_sexp(source).map_err(|error| format!("the sheet cannot be parsed: {error}"))?;
        let wires = extract_wires(&tree);
        let labels = analysis_net_labels(&tree);
        let graph = analysis_net_graph_with(&tree, &wires, &labels, power_pins);
        let mut nets = Self {
            graph,
            labels,
            roots: BTreeMap::new(),
            views: HashMap::new(),
            unlisted: Vec::new(),
        };
        nets.add_labels();
        nets.add_sheet_pins(&tree);
        nets.add_pins(&tree, power_pins == PowerPinReach::EndsAndJunctions);
        Ok(nets)
    }

    fn add_labels(&mut self) {
        // A uuid shared by several labels, or no uuid at all, gets an
        // ordinal so every label stays its own item.
        let mut seen: HashMap<String, usize> = HashMap::new();
        let labels = self.labels.clone();
        for label in &labels {
            let base = match &label.uuid {
                Some(uuid) => uuid.clone(),
                None => format!("{},{}", round6(label.x), round6(label.y)),
            };
            let ordinal = seen.entry(base.clone()).or_default();
            *ordinal += 1;
            let id = match (*ordinal, &label.uuid) {
                (1, Some(_)) => base,
                (ordinal, _) => format!("{base}#{ordinal}"),
            };
            let item = Item::Label {
                kind: kind_tag(label.kind),
                id,
            };
            let view = ItemView {
                text: format!("{} {}", kind_tag(label.kind), label.net),
                off_sheet: label.kind != LabelKind::NetLabel,
                pin: false,
            };
            self.insert(item, view, label.x, label.y);
        }
    }

    fn insert(&mut self, item: Item, view: ItemView, x: f64, y: f64) {
        let root = self.graph.root_at(x, y);
        self.roots.insert(item.clone(), root);
        self.views.insert(item, view);
    }

    fn add_sheet_pins(&mut self, tree: &SexpNode) {
        for sheet in tree.find_all("sheet") {
            let sheet_id = sheet.find_str("uuid").unwrap_or_default().to_owned();
            let mut seen: HashMap<String, usize> = HashMap::new();
            for pin in sheet.find_all("pin") {
                let Some((x, y, _)) = parse_at(pin) else {
                    continue;
                };
                let name = pin.get(1).and_then(SexpNode::as_str).unwrap_or_default();
                let ordinal = seen.entry(name.to_owned()).or_default();
                let item = Item::SheetPin {
                    sheet: sheet_id.clone(),
                    name: name.to_owned(),
                    ordinal: *ordinal,
                };
                *ordinal += 1;
                let view = ItemView {
                    text: format!("sheet pin {name}"),
                    off_sheet: true,
                    pin: false,
                };
                self.insert(item, view, x, y);
            }
        }
    }

    /// Every pin of an ordinary symbol, and with `power_terminals` every pin
    /// of a power symbol.
    fn add_pins(&mut self, tree: &SexpNode, power_terminals: bool) {
        let grouped = super::analysis_placed_pins_by_reference(tree);
        // Decided per placement by the same library lookup the pin listing
        // uses, never by uuid, which can be missing or shared.
        let library = tree
            .find("lib_symbols")
            .map(|node| node.find_all("symbol"))
            .unwrap_or_default();
        self.unlisted = extract_symbol_instances(tree)
            .into_iter()
            .filter(|instance| find_lib_symbol(&library, instance).is_none())
            .map(|instance| instance.reference)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        // Ordinals span placements: two placements without uuids that share
        // a reference (or share a uuid) must not overwrite each other's pins.
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        for (instance, pins) in grouped {
            let power = super::is_power_symbol_reference(&instance.reference);
            if power && !power_terminals {
                continue;
            }
            let placement = instance
                .uuid
                .clone()
                .unwrap_or_else(|| instance.reference.clone());
            for (pin, transform) in pins {
                // A power symbol's pin is a terminal even when it names
                // nothing (an empty Value). Its power_in pin is listed by the
                // label it carries, so it stays out of the pin lists.
                let listed = !power || pin.electrical_type != "power_in";
                let ordinal = seen
                    .entry((placement.clone(), pin.number.clone()))
                    .or_default();
                let item = Item::Pin {
                    placement: placement.clone(),
                    number: pin.number.clone(),
                    ordinal: *ordinal,
                };
                *ordinal += 1;
                let (x, y) = pin_endpoint(&pin, transform);
                let view = ItemView {
                    text: format!("{} pin {}", instance.reference, pin.number),
                    off_sheet: false,
                    pin: listed,
                };
                self.insert(item, view, x, y);
            }
        }
    }

    /// The root of the label with this uuid.
    fn label_root(&mut self, uuid: &str) -> Option<NetGraphRoot> {
        let label = self
            .labels
            .iter()
            .find(|label| label.uuid.as_deref() == Some(uuid))?;
        let (x, y) = (label.x, label.y);
        Some(self.graph.root_at(x, y))
    }

    /// The name KiCad gives the net of the label with this uuid.
    pub(crate) fn net_name_of_label(&mut self, uuid: &str) -> Option<String> {
        let root = self.label_root(uuid)?;
        self.graph.name_of_root(root)
    }

    /// Labels other than `renamed` on the net of label `uuid` that still carry
    /// `old` (compared through `analysis_net_name`), each as (whether it is a
    /// local label, which `scope: "net"` can rename; its description).
    pub(crate) fn old_name_holders(
        &mut self,
        uuid: &str,
        old: &str,
        renamed: &BTreeSet<String>,
    ) -> Vec<(bool, String)> {
        let Some(root) = self.label_root(uuid) else {
            return Vec::new();
        };
        let old = analysis_net_name(old);
        if !self.graph.aliases_of_root(root).contains(&old) {
            return Vec::new();
        }
        let holders: Vec<(LabelKind, Option<String>, f64, f64)> = self
            .labels
            .iter()
            .filter(|label| label.net == old)
            .filter(|label| !label.uuid.as_ref().is_some_and(|id| renamed.contains(id)))
            .map(|label| (label.kind, label.uuid.clone(), label.x, label.y))
            .collect();
        holders
            .into_iter()
            .filter(|&(_, _, x, y)| self.graph.root_at(x, y) == root)
            .map(|(kind, uuid, x, y)| {
                let text = format!(
                    "{} '{old}' (uuid {}) at ({}, {})",
                    kind_tag(kind),
                    uuid.as_deref().unwrap_or("none"),
                    round6(x),
                    round6(y)
                );
                (kind == LabelKind::NetLabel, text)
            })
            .collect()
    }

    /// Every name on the net of the label with this uuid, through
    /// `analysis_net_name`, including names joined to it by name alone.
    pub(crate) fn names_on_label_net(&mut self, uuid: &str) -> BTreeSet<String> {
        match self.label_root(uuid) {
            Some(root) => self.graph.aliases_of_root(root),
            None => BTreeSet::new(),
        }
    }

    /// Global labels and power symbols on the sheet named `name`.
    pub(crate) fn global_names(&self, name: &str) -> Vec<&'static str> {
        let name = analysis_net_name(name);
        let kinds: BTreeSet<&'static str> = self
            .labels
            .iter()
            .filter(|label| label.net == name)
            .filter(|label| matches!(label.kind, LabelKind::GlobalLabel | LabelKind::PowerSymbol))
            .map(|label| kind_tag(label.kind))
            .collect();
        kinds.into_iter().collect()
    }

    /// Every label or power symbol name on the sheet.
    pub(crate) fn names(&self) -> BTreeSet<&str> {
        self.labels.iter().map(|label| label.net.as_str()).collect()
    }

    fn groups(&self) -> BTreeMap<NetGraphRoot, Vec<&Item>> {
        let mut groups: BTreeMap<NetGraphRoot, Vec<&Item>> = BTreeMap::new();
        for (item, root) in &self.roots {
            groups.entry(*root).or_default().push(item);
        }
        groups
    }

    fn describe(&self, root: NetGraphRoot, items: &[&Item]) -> NetView {
        let mut pins: Vec<String> = items
            .iter()
            .filter_map(|item| self.views.get(*item))
            .filter(|view| view.pin)
            .map(|view| view.text.clone())
            .collect();
        pins.sort();
        let off_sheet = items
            .iter()
            .filter_map(|item| self.views.get(*item))
            .filter(|view| view.off_sheet)
            .map(|view| view.text.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        NetView {
            names: self.graph.aliases_of_root(root).into_iter().collect(),
            pins,
            off_sheet,
            unlisted: !self.unlisted.is_empty(),
        }
    }
}

// ─── Changes between two states ───────────────────────────────────────────────

/// One net as a report shows it.
#[derive(Debug, Clone)]
pub(crate) struct NetView {
    names: Vec<String>,
    pins: Vec<String>,
    off_sheet: Vec<String>,
    /// Some symbol on the sheet has pins nobody can list, so an empty `pins`
    /// is unknown rather than none.
    unlisted: bool,
}

impl NetView {
    fn sentence(&self) -> String {
        let name = match self.names.as_slice() {
            [] => "an unnamed net".to_owned(),
            names => format!("net {}", names.join("/")),
        };
        let pins = if self.pins.is_empty() && self.unlisted {
            "no listed pins on this sheet".to_owned()
        } else if self.pins.is_empty() {
            "no pins on this sheet".to_owned()
        } else if self.pins.len() > PIN_LIST_LIMIT {
            format!(
                "{} and {} more",
                self.pins[..PIN_LIST_LIMIT].join(", "),
                self.pins.len() - PIN_LIST_LIMIT
            )
        } else {
            self.pins.join(", ")
        };
        format!("{name} ({pins})")
    }
}

/// A rename that joins nets or splits one.
#[derive(Debug, Clone)]
pub(crate) enum NetChange {
    Merge {
        before: Vec<NetView>,
        after: NetView,
    },
    Split {
        before: NetView,
        after: Vec<NetView>,
    },
}

fn join_sentences(views: &[NetView]) -> String {
    let sentences: Vec<String> = views.iter().map(NetView::sentence).collect();
    sentences.join(" and ")
}

fn off_sheet_note(views: &[&NetView]) -> String {
    let through: BTreeSet<&str> = views
        .iter()
        .flat_map(|view| view.off_sheet.iter().map(String::as_str))
        .collect();
    if through.is_empty() {
        String::new()
    } else {
        format!(
            "; the net continues off this sheet through {}, so pins on other sheets move too",
            through.into_iter().collect::<Vec<_>>().join(", ")
        )
    }
}

impl NetChange {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Merge { .. } => "merge",
            Self::Split { .. } => "split",
        }
    }

    pub(crate) fn reason(&self) -> String {
        self.reason_for("renaming")
    }

    /// [`reason`](Self::reason) for an edit described by `action`.
    pub(crate) fn reason_for(&self, action: &str) -> String {
        match self {
            Self::Merge { before, after } => format!(
                "{action} would join {}{}",
                join_sentences(before),
                off_sheet_note(&before.iter().chain([after]).collect::<Vec<_>>())
            ),
            Self::Split { before, after } => format!(
                "{action} would split {} into {}{}",
                before.sentence(),
                join_sentences(after),
                off_sheet_note(&after.iter().chain([before]).collect::<Vec<_>>())
            ),
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        let names = |views: &[NetView]| views.iter().map(|v| v.names.clone()).collect::<Vec<_>>();
        let pins = |views: &[NetView]| views.iter().map(|v| v.pins.clone()).collect::<Vec<_>>();
        let (before, after) = match self {
            Self::Merge { before, after } => (before.clone(), vec![after.clone()]),
            Self::Split { before, after } => (vec![before.clone()], after.clone()),
        };
        json!({
            "kind": self.kind(),
            "nets_before": names(&before),
            "nets_after": names(&after),
            "pins_before": pins(&before),
            "pins_after": pins(&after),
        })
    }
}

/// Merges and splits between two states of one sheet, found by which items
/// share a group, never by comparing roots or names across the two graphs.
pub(crate) fn changes_between(
    before: &SheetNets,
    after: &SheetNets,
) -> Result<Vec<NetChange>, String> {
    if before.roots.keys().ne(after.roots.keys()) {
        return Err("the rename changed which items are on the sheet".to_owned());
    }
    let mut changes = Vec::new();
    let after_groups = after.groups();
    let before_groups = before.groups();
    for (root, items) in &after_groups {
        let origins: BTreeSet<NetGraphRoot> =
            items.iter().map(|item| before.roots[*item]).collect();
        if origins.len() > 1 {
            changes.push(NetChange::Merge {
                before: origins
                    .iter()
                    .map(|origin| before.describe(*origin, &before_groups[origin]))
                    .collect(),
                after: after.describe(*root, items),
            });
        }
    }
    changes.extend(splits_between(before, after));
    Ok(changes)
}

/// The nets of `before` whose items are on more than one net in `after`.
/// Every before item must still be present.
pub(crate) fn splits_between(before: &SheetNets, after: &SheetNets) -> Vec<NetChange> {
    let after_groups = after.groups();
    let mut splits = Vec::new();
    for (root, items) in &before.groups() {
        let targets: BTreeSet<NetGraphRoot> = items.iter().map(|item| after.roots[*item]).collect();
        if targets.len() > 1 {
            splits.push(NetChange::Split {
                before: before.describe(*root, items),
                after: targets
                    .iter()
                    .map(|target| after.describe(*target, &after_groups[target]))
                    .collect(),
            });
        }
    }
    splits
}

/// A merge found by [`merges_from_additions`], with the ids of the labels
/// the after state added to the merged group.
#[derive(Debug, Clone)]
pub(crate) struct AddedMerge {
    pub(crate) change: NetChange,
    pub(crate) added: Vec<String>,
    /// The before root of each before group, in the order of the change's
    /// before views.
    before_roots: Vec<NetGraphRoot>,
}

/// Merges caused by adding items to a sheet. Adding cannot split a net, so
/// only merges are reported; every before item must still be present.
pub(crate) fn merges_from_additions(
    before: &SheetNets,
    after: &SheetNets,
) -> Result<Vec<AddedMerge>, String> {
    if !before
        .roots
        .keys()
        .all(|item| after.roots.contains_key(item))
    {
        return Err("the edit removed an item from the sheet".to_owned());
    }
    let before_groups = before.groups();
    let mut merges = Vec::new();
    for (root, items) in &after.groups() {
        let origins: BTreeSet<NetGraphRoot> = items
            .iter()
            .filter_map(|item| before.roots.get(*item).copied())
            .collect();
        if origins.len() < 2 {
            continue;
        }
        let added = items
            .iter()
            .filter(|item| !before.roots.contains_key(**item))
            .filter_map(|item| match item {
                Item::Label { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        merges.push(AddedMerge {
            change: NetChange::Merge {
                before: origins
                    .iter()
                    .map(|origin| before.describe(*origin, &before_groups[origin]))
                    .collect(),
                after: after.describe(*root, items),
            },
            added,
            before_roots: origins.into_iter().collect(),
        });
    }
    Ok(merges)
}

impl AddedMerge {
    /// Each before group of the merge: its before root and its names.
    pub(crate) fn before_groups(&self) -> impl Iterator<Item = (NetGraphRoot, &[String])> {
        let views = match &self.change {
            NetChange::Merge { before, .. } => before.as_slice(),
            NetChange::Split { .. } => &[],
        };
        self.before_roots
            .iter()
            .copied()
            .zip(views.iter().map(|view| view.names.as_slice()))
    }
}

impl SheetNets {
    /// Symbols whose pins a report cannot list.
    pub(crate) fn unlisted(&self) -> &[String] {
        &self.unlisted
    }

    /// The group of the point (`x`, `y`), which is the group an item there
    /// is filed under.
    pub(crate) fn root_at(&mut self, x: f64, y: f64) -> NetGraphRoot {
        self.graph.root_at(x, y)
    }

    /// Every name on the net at `root`, through `analysis_net_name`.
    pub(crate) fn names_of_root(&self, root: NetGraphRoot) -> BTreeSet<String> {
        self.graph.aliases_of_root(root)
    }

    /// The groups of the labels and power symbols that carry one of `names`.
    pub(crate) fn roots_named(&mut self, names: &BTreeSet<String>) -> BTreeSet<NetGraphRoot> {
        let points: Vec<(f64, f64)> = self
            .labels
            .iter()
            .filter(|label| names.contains(&label.net))
            .map(|label| (label.x, label.y))
            .collect();
        points
            .into_iter()
            .map(|(x, y)| self.graph.root_at(x, y))
            .collect()
    }

    /// The sheet pins on the net of the label with this uuid: each one's name
    /// and the group it is in on `before`.
    pub(crate) fn sheet_pins_on_label_net(
        &mut self,
        uuid: &str,
        before: &SheetNets,
    ) -> Vec<(String, NetGraphRoot)> {
        let Some(root) = self.label_root(uuid) else {
            return Vec::new();
        };
        self.roots
            .iter()
            .filter(|(_, item_root)| **item_root == root)
            .filter_map(|(item, _)| match item {
                Item::SheetPin { name, .. } => Some((name.clone(), *before.roots.get(item)?)),
                _ => None,
            })
            .collect()
    }
}

/// [`changes_between`] from two sheet sources.
#[cfg(test)]
pub(crate) fn net_changes(before: &str, after: &str) -> Result<Vec<NetChange>, Vec<String>> {
    let before = SheetNets::of(before).map_err(|reason| vec![reason])?;
    let after = SheetNets::of(after).map_err(|reason| vec![reason])?;
    changes_between(&before, &after).map_err(|reason| vec![reason])
}
