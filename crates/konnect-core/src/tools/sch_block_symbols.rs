//! What a block move reads from a placed symbol and from text: pins, body, and
//! how far drawn text could reach (#37, `docs/plans/issue-37-move-region.md`).

use super::sch_block_items::{angle_of, is_past_limit, join, own_pair, own_uuid, Extent, Point};
use super::UNRESOLVED_PIN_GEOMETRY;
use konnect_sexp::geometry::transform_pin;
use konnect_sexp::schematic::{
    extract_lib_pins_for_placement, extract_symbol_instance, find_lib_symbol, parse_subsymbol_unit,
    pin_endpoint, symbol_body_bounds_for_instance, symbol_bounds_for_instance, SymbolBounds,
    SymbolInstance,
};
use konnect_sexp::SexpNode;
use std::collections::BTreeSet;

/// Font widths a drawn character takes at most.
const WIDTH_PER_CHARACTER: f64 = 1.2;

/// The placed unit behind a `symbol` item.
#[derive(Debug, Clone)]
pub(super) struct PlacedUnit {
    pub(super) reference: String,
    pub(super) unit: u32,
}

/// What a sheet keeps about its symbols outside the symbols themselves.
pub(super) struct SharedSymbolData<'a> {
    library: Vec<&'a SexpNode>,
    /// The paths of the root sheet's `symbol_instances`, where KiCad 6 keeps
    /// what later versions keep in each symbol's `instances`.
    table: Vec<&'a SexpNode>,
}

impl<'a> SharedSymbolData<'a> {
    pub(super) fn of(tree: &'a SexpNode) -> Self {
        let listed = |list: &str, tag: &str| {
            tree.find(list)
                .map(|node| node.find_all(tag))
                .unwrap_or_default()
        };
        Self {
            library: listed("lib_symbols", "symbol"),
            table: listed("symbol_instances", "path"),
        }
    }

    /// Every sheet instance of a symbol. KiCad shows the one of the project it
    /// has open, and a sheet can keep the paths of several projects.
    pub(super) fn instance_paths(&self, symbol: &'a SexpNode) -> Vec<&'a SexpNode> {
        let uuid = own_uuid(symbol);
        let in_table = self.table.iter().copied().filter(|path| {
            let last = path.get(1).and_then(SexpNode::as_str);
            let last = last.and_then(|path| path.rsplit('/').next());
            uuid.is_some() && last == uuid.as_deref()
        });
        symbol
            .find_all("instances")
            .iter()
            .flat_map(|instances| instances.find_all("project"))
            .flat_map(|project| project.find_all("path"))
            .chain(in_table)
            .collect()
    }
}

/// A placed symbol as far as a block move needs it.
pub(super) struct PlacedSymbol {
    pub(super) unit: PlacedUnit,
    pub(super) origin: Point,
    pub(super) pins: Vec<Point>,
    pub(super) body: Option<Extent>,
    /// The body with the line of every pin, which a rule area may reach.
    pub(super) with_pin_lines: Option<Extent>,
    pub(super) texts: Texts,
}

impl PlacedSymbol {
    pub(super) fn read(node: &SexpNode, shared: &SharedSymbolData) -> Result<Self, String> {
        // The extractor reads an unreadable angle as 0, which moves the pins.
        // It also falls back to unit 1, whose pins may be other ones.
        if !["unit", "body_style", "convert"]
            .into_iter()
            .all(|tag| is_readable_selector(node, tag))
        {
            return Err("its unit or body style cannot be read".to_owned());
        }
        let instance = extract_symbol_instance(node)
            .filter(|_| angle_of(node).is_some())
            .ok_or("it has no library id, position or angle that can be read")?;
        let unresolved = || {
            format!(
                "{UNRESOLVED_PIN_GEOMETRY}: {} ({})",
                instance.reference, instance.lib_id
            )
        };
        let definition = find_lib_symbol(&shared.library, &instance).ok_or_else(unresolved)?;
        let units =
            shown_units(&shared.instance_paths(node), instance.unit).ok_or_else(unresolved)?;
        if !units.iter().all(|&unit| has_known_pins(definition, unit)) {
            return Err(unresolved());
        }
        let transform = instance.pin_transform();
        let extent = |bounds: SymbolBounds| {
            Extent::around([(bounds.min_x, bounds.min_y), (bounds.max_x, bounds.max_y)])
        };
        let mut pins = Vec::new();
        let (mut body, mut with_pin_lines) = (None, None);
        for unit in units {
            let shown = SymbolInstance {
                unit,
                ..instance.clone()
            };
            pins.extend(
                extract_lib_pins_for_placement(definition, node, unit)
                    .iter()
                    .map(|pin| pin_endpoint(pin, transform)),
            );
            let bounds = symbol_body_bounds_for_instance(definition, &shown);
            body = join(body, bounds.and_then(extent));
            let bounds = symbol_bounds_for_instance(definition, &shown);
            with_pin_lines = join(with_pin_lines, bounds.and_then(extent));
        }
        Ok(Self {
            origin: (instance.x, instance.y),
            pins,
            body,
            with_pin_lines,
            texts: library_texts(definition, &instance),
            unit: PlacedUnit {
                reference: instance.reference,
                unit: instance.unit,
            },
        })
    }
}

/// Whether a selector is absent or a whole number.
fn is_readable_selector(node: &SexpNode, tag: &str) -> bool {
    node.find(tag).is_none_or(|selector| {
        let number = selector.get(1).and_then(SexpNode::as_str);
        number.is_some_and(|number| number.parse::<u32>().is_ok())
    })
}

/// Whether the definition says which pins `unit` has and where they are. An
/// `extends` stub holds no pins of its own, and a unit the definition lacks
/// has none either; neither is the same as a symbol without pins.
fn has_known_pins(definition: &SexpNode, unit: u32) -> bool {
    let pins = definition_nodes(definition, "pin");
    let stub = definition.find("extends").is_some() && pins.is_empty();
    let units: Vec<u32> = definition
        .find_all("symbol")
        .iter()
        .filter_map(|unit| parse_subsymbol_unit(unit.get(1)?.as_str()?))
        .filter(|&unit| unit != 0)
        .collect();
    !stub
        && (units.is_empty() || units.contains(&unit))
        && pins.iter().all(|pin| is_readable_pin(pin))
}

/// The unit of the placement and of each of its sheet instances.
fn shown_units(paths: &[&SexpNode], placed: u32) -> Option<BTreeSet<u32>> {
    let listed = paths.iter().filter_map(|path| path.find("unit"));
    std::iter::once(Some(placed))
        .chain(listed.map(|unit| unit.get(1)?.as_str()?.parse().ok()))
        .collect()
}

/// Whether the file says where a library pin is, in a place KiCad keeps it.
fn is_readable_pin(pin: &SexpNode) -> bool {
    let length = pin.find("length").map_or(Some(0.0), |node| node.get_f64(1));
    length.is_some_and(f64::is_finite)
        && angle_of(pin).is_some()
        && own_pair(pin, "at").is_some_and(|at| !is_past_limit(at))
}

/// The definition's nodes with this tag, in it or in any of its units.
fn definition_nodes<'a>(definition: &'a SexpNode, tag: &str) -> Vec<&'a SexpNode> {
    let mut nodes = definition.find_all(tag);
    for unit in definition.find_all("symbol") {
        nodes.extend(definition_nodes(unit, tag));
    }
    nodes
}

fn library_texts(definition: &SexpNode, instance: &SymbolInstance) -> Texts {
    let mut texts = Texts::default();
    for node in definition_nodes(definition, "text") {
        let text = node.get(1).and_then(SexpNode::as_str).unwrap_or_default();
        let at = own_pair(node, "at").map(|(x, y)| transform_pin(x, y, instance.pin_transform()));
        texts.add(text, at, node);
    }
    texts
}

// ─── Text ─────────────────────────────────────────────────────────────────────

/// Boxes around the visible text of an item. The font is not measured, so each
/// box reaches as far as the text could go in any direction.
#[derive(Debug, Default)]
pub(super) struct Texts {
    boxes: Vec<Extent>,
    unknown: bool,
}

impl Texts {
    /// The visible fields of an item and, on a label, its name. A sheet
    /// instance in `paths` can show another text than the saved field.
    pub(super) fn of(node: &SexpNode, paths: &[&SexpNode]) -> Self {
        let mut texts = Self::default();
        if let Some(SexpNode::Str(name)) = node.get(1) {
            texts.add(name, own_pair(node, "at"), node);
        }
        for property in node.find_all("property") {
            let strings: Vec<&str> = property
                .children()
                .unwrap_or_default()
                .iter()
                .filter_map(|child| match child {
                    SexpNode::Str(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let (name, value) = match strings[..] {
                [name, value, ..] => (name, value),
                _ => continue,
            };
            if is_hidden(property) {
                continue;
            }
            let per_instance = match name {
                "Reference" => Some("reference"),
                "Value" => Some("value"),
                "Footprint" => Some("footprint"),
                _ => None,
            };
            let values = paths
                .iter()
                .filter_map(|path| path.find_str(per_instance?))
                .chain([value])
                .filter(|value| !value.is_empty());
            for value in values {
                let shown = if property.find_str("show_name") == Some("yes") {
                    format!("{name}: {value}")
                } else {
                    value.to_owned()
                };
                texts.add(&shown, own_pair(property, "at"), property);
            }
        }
        texts
    }

    fn add(&mut self, text: &str, at: Option<Point>, node: &SexpNode) {
        let font = node
            .find("effects")
            .and_then(|effects| effects.find("font"));
        let custom = font.is_some_and(|font| font.find("face").is_some());
        let (Some(at), false) = (at, custom || text.contains("${")) else {
            self.unknown = true;
            return;
        };
        let size = font
            .and_then(|font| own_pair(font, "size"))
            .map_or(1.27, |(height, width)| height.max(width));
        let reach = (text.chars().count() as f64 + 2.0) * WIDTH_PER_CHARACTER * size;
        self.boxes.push(Extent::at(at).grown(reach));
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.boxes.extend(other.boxes);
        self.unknown |= other.unknown;
    }

    /// The box around `drawn` and all text, `None` when a text has no known
    /// length. `length` is the line a directive label stands on.
    pub(super) fn reach(self, drawn: Option<Extent>, length: f64) -> Option<Extent> {
        if self.unknown {
            return None;
        }
        self.boxes
            .into_iter()
            .chain(drawn.map(|drawn| drawn.grown(length.abs())))
            .reduce(Extent::union)
    }
}

/// `(hide yes)` or a bare `hide`, on the field or in its effects.
fn is_hidden(field: &SexpNode) -> bool {
    let hides = |node: &SexpNode| {
        node.find("hide")
            .is_some_and(|hide| hide.get(1).and_then(SexpNode::as_str) != Some("no"))
            || node
                .children()
                .unwrap_or_default()
                .iter()
                .any(|child| matches!(child, SexpNode::Atom(atom) if atom == "hide"))
    };
    hides(field) || field.find("effects").is_some_and(hides)
}
