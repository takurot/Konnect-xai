//! The items on a sheet as `move_region` with `include: "all"` sees them: what
//! each one is, where it is, and where it can connect (#37,
//! `docs/plans/issue-37-move-region.md`).
//!
//! Positions are read strictly. The extractors in `konnect_sexp::schematic`
//! drop an unreadable item or put it at (0, 0), and a block move must not pass
//! over an item it cannot see.

use super::sch_connectivity::schematic_point;
use super::sch_values::SCHEMATIC_COORD_LIMIT_MM;
use super::UNRESOLVED_PIN_GEOMETRY;
use konnect_sexp::geometry::{arc_bbox, round6, transform_pin};
use konnect_sexp::schematic::{
    extract_lib_pins_for_placement, extract_symbol_instance, find_lib_symbol, pin_endpoint,
    symbol_body_bounds_for_instance, symbol_bounds_for_instance, SymbolBounds, SymbolInstance,
};
use konnect_sexp::SexpNode;

pub(super) type Point = (f64, f64);

/// The nodes that hold a position on the sheet. Sizes, lengths and radii are
/// not among them, so they never move.
pub(super) const POSITION_TAGS: [&str; 6] = ["at", "xy", "start", "mid", "end", "center"];

/// How far a point may be from a diagonal wire and still count as on it, in
/// KiCad units. kicad-cli 10.0.8 joins a label about 1.3 units off.
const DIAGONAL_REACH: i128 = 5;

/// More than the separate rounding of an origin and an offset on load can move
/// an edge, in mm.
const ROUNDING: f64 = 0.001;

/// Font widths a drawn character takes at most.
const WIDTH_PER_CHARACTER: f64 = 1.2;

/// What a kind of top-level item is to a block move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    /// Has no position.
    Static,
    /// Belongs to the block by its anchor.
    Anchored,
    /// A drawing whose size the file does not hold; belongs by its anchor.
    AnchoredDrawing,
    /// A wire, bus or bus entry: belongs when all of it is inside.
    Line,
    /// A sheet or rule area: belongs when all of it is inside.
    Solid,
    /// A drawing: belongs when all of it is inside, and may stay when it is not.
    Drawing,
}

const KINDS: [(&str, Role); 34] = [
    ("version", Role::Static),
    ("generator", Role::Static),
    ("generator_version", Role::Static),
    ("uuid", Role::Static),
    ("paper", Role::Static),
    ("title_block", Role::Static),
    ("lib_symbols", Role::Static),
    ("bus_alias", Role::Static),
    ("sheet_instances", Role::Static),
    ("symbol_instances", Role::Static),
    ("embedded_fonts", Role::Static),
    ("embedded_files", Role::Static),
    ("group", Role::Static),
    ("symbol", Role::Anchored),
    ("junction", Role::Anchored),
    ("no_connect", Role::Anchored),
    ("label", Role::Anchored),
    ("global_label", Role::Anchored),
    ("hierarchical_label", Role::Anchored),
    ("netclass_flag", Role::Anchored),
    ("text", Role::AnchoredDrawing),
    ("image", Role::AnchoredDrawing),
    ("wire", Role::Line),
    ("bus", Role::Line),
    ("bus_entry", Role::Line),
    ("sheet", Role::Solid),
    ("rule_area", Role::Solid),
    ("polyline", Role::Drawing),
    ("bezier", Role::Drawing),
    ("arc", Role::Drawing),
    ("circle", Role::Drawing),
    ("rectangle", Role::Drawing),
    ("text_box", Role::Drawing),
    ("table", Role::Drawing),
];

// ─── Boxes ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Extent {
    min: Point,
    max: Point,
}

impl Extent {
    pub(super) fn around(points: impl IntoIterator<Item = Point>) -> Option<Self> {
        points
            .into_iter()
            .fold(None, |extent: Option<Self>, point| {
                let at = Self {
                    min: point,
                    max: point,
                };
                Some(extent.map_or(at, |extent| extent.union(at)))
            })
    }

    fn union(self, other: Self) -> Self {
        Self {
            min: (self.min.0.min(other.min.0), self.min.1.min(other.min.1)),
            max: (self.max.0.max(other.max.0), self.max.1.max(other.max.1)),
        }
    }

    fn corners(&self) -> [Point; 4] {
        [
            self.min,
            (self.max.0, self.min.1),
            self.max,
            (self.min.0, self.max.1),
        ]
    }

    fn grown(self, by: f64) -> Self {
        Self {
            min: (self.min.0 - by, self.min.1 - by),
            max: (self.max.0 + by, self.max.1 + by),
        }
    }

    fn holds(&self, (x, y): Point) -> bool {
        (self.min.0..=self.max.0).contains(&x) && (self.min.1..=self.max.1).contains(&y)
    }

    fn holds_all(&self, other: &Self) -> bool {
        self.holds(other.min) && self.holds(other.max)
    }

    fn strictly_holds(&self, other: &Self) -> bool {
        self.min.0 < other.min.0
            && self.min.1 < other.min.1
            && self.max.0 > other.max.0
            && self.max.1 > other.max.1
    }

    fn apart_from(&self, other: &Self) -> bool {
        self.min.0 > other.max.0
            || other.min.0 > self.max.0
            || self.min.1 > other.max.1
            || other.min.1 > self.max.1
    }

    /// Whether any part of the segment is in the box: the segment is clipped
    /// against each side in turn (Liang and Barsky). The margin, under KiCad's
    /// resolution, keeps rounding from missing a wire that meets a corner.
    fn meets(&self, (from, to): (Point, Point)) -> bool {
        let area = self.grown(1e-6);
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
        for (step, room) in [
            (-dx, from.0 - area.min.0),
            (dx, area.max.0 - from.0),
            (-dy, from.1 - area.min.1),
            (dy, area.max.1 - from.1),
        ] {
            if step == 0.0 {
                if room < 0.0 {
                    return false;
                }
            } else if step < 0.0 {
                enter = enter.max(room / step);
            } else {
                leave = leave.min(room / step);
            }
        }
        enter <= leave
    }
}

// ─── Items ────────────────────────────────────────────────────────────────────

/// Where an item is, relative to the box of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Inside,
    Outside,
    Across,
}

/// The placed unit behind a `symbol` item.
#[derive(Debug, Clone)]
pub(super) struct PlacedUnit {
    pub(super) reference: String,
    pub(super) unit: u32,
}

#[derive(Debug, Clone)]
pub(super) struct SheetItem {
    /// Position among the root's direct children.
    pub(super) index: usize,
    pub(super) kind: &'static str,
    pub(super) role: Role,
    pub(super) uuid: Option<String>,
    pub(super) unit: Option<PlacedUnit>,
    /// The item's own position, or the first of its points.
    pub(super) anchor: Point,
    /// Every position in the item, in file order, fields included.
    pub(super) positions: Vec<Point>,
    /// Where the item can connect.
    pub(super) connections: Vec<Point>,
    /// The stretches of wire or bus that others can connect to.
    segments: Vec<(Point, Point)>,
    /// The lines that cross the edge of the box when the item does.
    edges: Vec<(Point, Point)>,
    /// What decides whether the item is inside the box.
    extent: Extent,
    /// Parts KiCad certainly draws: connection points, symbol body, sheet
    /// outline. `None` when the file shows none.
    drawn: Option<Extent>,
    /// A box nothing of the item can reach past, `None` when unknown.
    reach: Option<Extent>,
    /// For a rule area, whether its outline is its `extent`.
    rectangular: bool,
}

/// Every item on the sheet that has a position, or a reason per item that
/// cannot be read.
pub(super) fn read_items(tree: &SexpNode) -> Result<Vec<SheetItem>, Vec<String>> {
    let library = tree
        .find("lib_symbols")
        .map(|node| node.find_all("symbol"))
        .unwrap_or_default();
    let nodes = tree
        .children()
        .unwrap_or_default()
        .iter()
        .filter(|node| node.children().is_some());
    let mut items = Vec::new();
    let mut unreadable = Vec::new();
    for (index, node) in nodes.enumerate() {
        match read_item(index, node, &library) {
            Ok(item) => items.extend(item),
            Err(reason) => unreadable.push(reason),
        }
    }
    if unreadable.is_empty() {
        Ok(items)
    } else {
        Err(unreadable)
    }
}

fn read_item(
    index: usize,
    node: &SexpNode,
    library: &[&SexpNode],
) -> Result<Option<SheetItem>, String> {
    let tag = node.head().unwrap_or_default();
    let uuid = own_uuid(node);
    let named = || match &uuid {
        Some(uuid) => format!("{tag} (uuid {uuid})"),
        None => tag.to_owned(),
    };
    let Some(&(kind, role)) = KINDS.iter().find(|(known, _)| *known == tag) else {
        return Err(format!(
            "{} is an item kind this tool does not know how to move or connect",
            named()
        ));
    };
    if role == Role::Static {
        return Ok(None);
    }
    let unreadable = || format!("the position of {} cannot be read", named());
    let positions = positions_of(node).ok_or_else(unreadable)?;
    // An item that lacks its own `at` must not pass off a field's position as
    // its anchor.
    let anchor = match role {
        Role::Anchored | Role::AnchoredDrawing => own_pair(node, "at"),
        _ if kind == "bus_entry" => own_pair(node, "at"),
        _ => positions.first().copied(),
    };
    let anchor = anchor.ok_or_else(unreadable)?;
    let mut item = SheetItem {
        index,
        kind,
        role,
        unit: None,
        connections: Vec::new(),
        segments: Vec::new(),
        edges: Vec::new(),
        extent: Extent {
            min: anchor,
            max: anchor,
        },
        drawn: None,
        reach: None,
        rectangular: false,
        uuid: uuid.clone(),
        anchor,
        positions,
    };
    let mut texts = Texts::of(node);
    let mut pin_lines = None;
    match kind {
        "symbol" => {
            let placed = PlacedSymbol::read(node, library)
                .map_err(|reason| format!("{}: {reason}", named()))?;
            item.extent = Extent {
                min: placed.origin,
                max: placed.origin,
            };
            item.connections = placed.pins;
            item.drawn = placed.body;
            pin_lines = placed.with_pin_lines;
            texts.extend(placed.texts);
            item.unit = Some(placed.unit);
        }
        "wire" | "bus" => {
            let points = own_points(node).filter(|points| points.len() > 1);
            let points = points.ok_or_else(unreadable)?;
            item.segments = lines_through(&points);
            item.edges = item.segments.clone();
            item.connections = points;
        }
        "bus_entry" => {
            let (width, height) = own_pair(node, "size").ok_or_else(unreadable)?;
            // KiCad loads the anchor and the size as separate whole units.
            let far = (
                round6(kicad_unit(anchor.0) + kicad_unit(width)),
                round6(kicad_unit(anchor.1) + kicad_unit(height)),
            );
            item.edges = vec![(anchor, far)];
            item.connections = vec![anchor, far];
        }
        "sheet" => {
            item.extent = sized_box(node).ok_or_else(unreadable)?;
            item.drawn = Some(item.extent);
            item.edges = closed(&item.extent.corners());
            let pins = node.find_all("pin").into_iter();
            let pins: Option<Vec<Point>> = pins.map(|pin| own_pair(pin, "at")).collect();
            item.connections = pins.ok_or_else(unreadable)?;
        }
        "rule_area" => {
            let outline = node.find("polyline").and_then(own_points);
            let outline = outline.ok_or_else(unreadable)?;
            item.extent = Extent::around(outline.iter().copied()).ok_or_else(unreadable)?;
            item.edges = closed(&outline);
            item.rectangular = is_rectangle(&outline, &item.extent);
        }
        _ if role == Role::Anchored => item.connections = vec![anchor],
        _ if role == Role::Drawing => {
            item.extent = drawing_extent(node).ok_or_else(unreadable)?;
        }
        _ => {}
    }
    if role == Role::Line {
        item.extent = Extent::around(item.connections.iter().copied()).ok_or_else(unreadable)?;
    }
    item.drawn = join(item.drawn, Extent::around(item.connections.iter().copied()));
    item.reach = texts.reach(
        join(join(item.drawn, pin_lines), Some(item.extent)),
        node.find_f64("length").unwrap_or(0.0),
    );
    Ok(Some(item))
}

fn join(one: Option<Extent>, other: Option<Extent>) -> Option<Extent> {
    match (one, other) {
        (Some(one), Some(other)) => Some(one.union(other)),
        (one, other) => one.or(other),
    }
}

impl SheetItem {
    /// The item as a message names it.
    pub(super) fn describe(&self) -> String {
        let name = match &self.unit {
            Some(placed) => format!("symbol {} unit {}", placed.reference, placed.unit),
            None => self.kind.to_owned(),
        };
        match &self.uuid {
            Some(uuid) => format!("{name} (uuid {uuid})"),
            None => format!(
                "{name} at ({}, {})",
                round6(self.anchor.0),
                round6(self.anchor.1)
            ),
        }
    }

    /// A point KiCad would load somewhere else, because it clamps at its limit.
    pub(super) fn out_of_range(&self) -> Option<Point> {
        self.positions
            .iter()
            .chain(&self.connections)
            .copied()
            .find(|&point| is_past_limit(point))
    }

    pub(super) fn side(&self, area: &Extent) -> Side {
        if area.holds_all(&self.extent) {
            return Side::Inside;
        }
        let across = match self.role {
            // A sheet or rule area around the whole box has no edge in it.
            Role::Line | Role::Solid => self.edges.iter().any(|&line| area.meets(line)),
            Role::Drawing => !area.apart_from(&self.extent),
            _ => false,
        };
        if across {
            Side::Across
        } else {
            Side::Outside
        }
    }

    /// A point where the two items touch: a connection point of one on a
    /// connection point or on the line of the other.
    pub(super) fn touches(&self, other: &Self) -> Option<Point> {
        // Most pairs are far apart. The margin is wider than any reach below.
        if self.drawn?.grown(0.01).apart_from(&other.drawn?) {
            return None;
        }
        let on = |point: &&Point, item: &Self| {
            let at = schematic_point(point.0, point.1);
            item.connections
                .iter()
                .any(|&(x, y)| schematic_point(x, y) == at)
                || item.segments.iter().any(|&line| is_on_line(at, line))
        };
        self.connections
            .iter()
            .find(|point| on(point, other))
            .or_else(|| other.connections.iter().find(|point| on(point, self)))
            .copied()
    }

    /// Whether a rule area's settings can apply to this item.
    pub(super) fn is_ruled(&self) -> bool {
        matches!(self.role, Role::Anchored | Role::Line) || self.kind == "sheet"
    }

    /// Whether this rule area covers `item`, when the file settles it.
    pub(super) fn covers(&self, item: &Self) -> Option<bool> {
        if self.rectangular
            && item
                .drawn
                .is_some_and(|drawn| self.extent.strictly_holds(&drawn.grown(ROUNDING)))
        {
            return Some(true);
        }
        item.reach
            .is_some_and(|reach| self.extent.apart_from(&reach.grown(ROUNDING)))
            .then_some(false)
    }
}

/// Whether `point` is on the line, in KiCad's integer units.
fn is_on_line(point: (i64, i64), (from, to): (Point, Point)) -> bool {
    let wide = |(x, y): (i64, i64)| (i128::from(x), i128::from(y));
    let (x, y) = wide(point);
    let (x1, y1) = wide(schematic_point(from.0, from.1));
    let (x2, y2) = wide(schematic_point(to.0, to.1));
    let (dx, dy) = (x2 - x1, y2 - y1);
    let reach = if dx == 0 || dy == 0 {
        0
    } else {
        DIAGONAL_REACH
    };
    let cross = dx * (y - y1) - dy * (x - x1);
    cross * cross <= reach * reach * (dx * dx + dy * dy)
        && (x1.min(x2) - reach..=x1.max(x2) + reach).contains(&x)
        && (y1.min(y2) - reach..=y1.max(y2) + reach).contains(&y)
}

fn is_past_limit((x, y): Point) -> bool {
    x.abs() > SCHEMATIC_COORD_LIMIT_MM || y.abs() > SCHEMATIC_COORD_LIMIT_MM
}

/// A length as KiCad loads it, in whole 0.0001 mm units.
fn kicad_unit(mm: f64) -> f64 {
    (mm * 10_000.0).round() / 10_000.0
}

// ─── Strict reading ───────────────────────────────────────────────────────────

/// The item's own uuid. KiCad keeps a rule area's on its outline.
fn own_uuid(node: &SexpNode) -> Option<String> {
    node.find_str("uuid")
        .or_else(|| node.find("polyline")?.find_str("uuid"))
        .map(str::to_owned)
}

fn pair(node: &SexpNode) -> Option<Point> {
    let (x, y) = (node.get_f64(1)?, node.get_f64(2)?);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// The angle in the item's `at`, 0 when it gives none.
fn angle_of(node: &SexpNode) -> Option<f64> {
    let Some(angle) = node.find("at")?.get(3) else {
        return Some(0.0);
    };
    let angle: f64 = angle.as_str()?.parse().ok()?;
    angle.is_finite().then_some(angle)
}

fn own_pair(node: &SexpNode, tag: &str) -> Option<Point> {
    pair(node.find(tag)?)
}

fn own_points(node: &SexpNode) -> Option<Vec<Point>> {
    node.find("pts")?
        .find_all("xy")
        .into_iter()
        .map(pair)
        .collect()
}

/// Every position in `node`, or `None` when one of them is not two numbers.
fn positions_of(node: &SexpNode) -> Option<Vec<Point>> {
    if node.head().is_some_and(|tag| POSITION_TAGS.contains(&tag)) {
        return pair(node).map(|point| vec![point]);
    }
    let mut positions = Vec::new();
    for child in node.children().unwrap_or_default() {
        positions.extend(positions_of(child)?);
    }
    Some(positions)
}

fn sized_box(node: &SexpNode) -> Option<Extent> {
    let (x, y) = own_pair(node, "at")?;
    let (width, height) = own_pair(node, "size")?;
    Extent::around([(x, y), (round6(x + width), round6(y + height))])
}

fn lines_through(points: &[Point]) -> Vec<(Point, Point)> {
    points.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

/// The lines around a shape, back to its first corner.
fn closed(corners: &[Point]) -> Vec<(Point, Point)> {
    let mut lines = lines_through(corners);
    lines.extend(corners.last().copied().zip(corners.first().copied()));
    lines
}

fn is_rectangle(outline: &[Point], extent: &Extent) -> bool {
    let corners = extent.corners();
    let open = match outline {
        [first, middle @ .., last] if first == last => &outline[..middle.len() + 1],
        _ => outline,
    };
    open.len() == 4
        && corners.iter().all(|corner| open.contains(corner))
        && open
            .iter()
            .zip(open.iter().cycle().skip(1))
            .all(|(a, b)| a.0 == b.0 || a.1 == b.1)
}

fn drawing_extent(node: &SexpNode) -> Option<Extent> {
    match node.head()? {
        "circle" => {
            let radius = node
                .find_f64("radius")
                .filter(|radius| radius.is_finite())?;
            let (x, y) = own_pair(node, "center")?;
            let corner = |by: f64| (round6(x + by), round6(y + by));
            Extent::around([corner(-radius), corner(radius)])
        }
        "arc" => {
            let point = |tag| own_pair(node, tag);
            let (x1, y1, x2, y2) = arc_bbox(point("start")?, point("mid")?, point("end")?);
            Extent::around([(round6(x1), round6(y1)), (round6(x2), round6(y2))])
        }
        "text_box" if node.find("size").is_some() => sized_box(node),
        "table" => node
            .find("cells")?
            .find_all("table_cell")
            .into_iter()
            .map(sized_box)
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .reduce(Extent::union),
        // A rectangle, and the text box of older files.
        "rectangle" | "text_box" => {
            Extent::around([own_pair(node, "start")?, own_pair(node, "end")?])
        }
        _ => Extent::around(own_points(node).filter(|points| points.len() > 1)?),
    }
}

// ─── Symbols ──────────────────────────────────────────────────────────────────

struct PlacedSymbol {
    unit: PlacedUnit,
    origin: Point,
    pins: Vec<Point>,
    body: Option<Extent>,
    /// The body with the line of every pin, which a rule area may reach.
    with_pin_lines: Option<Extent>,
    texts: Texts,
}

impl PlacedSymbol {
    fn read(node: &SexpNode, library: &[&SexpNode]) -> Result<Self, String> {
        // The extractor reads an unreadable angle as 0, which moves the pins.
        // It also falls back to unit 1, whose pins may be other ones.
        let readable = |tag: &str| {
            node.find(tag).is_none_or(|selector| {
                let number = selector.get(1).and_then(SexpNode::as_str);
                number.is_some_and(|number| number.parse::<u32>().is_ok())
            })
        };
        if !["unit", "body_style", "convert"].into_iter().all(readable) {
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
        let definition = find_lib_symbol(library, &instance).ok_or_else(unresolved)?;
        let pins = definition_nodes(definition, "pin");
        // An `extends` stub holds no pins of its own, which is not the same as
        // a symbol without pins.
        let stub = definition.find("extends").is_some() && pins.is_empty();
        if stub || !pins.iter().all(|pin| is_readable_pin(pin)) {
            return Err(unresolved());
        }
        let transform = instance.pin_transform();
        let extent = |bounds: SymbolBounds| {
            Extent::around([(bounds.min_x, bounds.min_y), (bounds.max_x, bounds.max_y)])
        };
        Ok(Self {
            origin: (instance.x, instance.y),
            pins: extract_lib_pins_for_placement(definition, node, instance.unit)
                .iter()
                .map(|pin| pin_endpoint(pin, transform))
                .collect(),
            body: symbol_body_bounds_for_instance(definition, &instance).and_then(extent),
            with_pin_lines: symbol_bounds_for_instance(definition, &instance).and_then(extent),
            texts: library_texts(definition, &instance),
            unit: PlacedUnit {
                reference: instance.reference,
                unit: instance.unit,
            },
        })
    }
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
struct Texts {
    boxes: Vec<Extent>,
    unknown: bool,
}

impl Texts {
    /// The visible fields of an item and, on a label, its name.
    fn of(node: &SexpNode) -> Self {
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
            if value.is_empty() || is_hidden(property) {
                continue;
            }
            let shown = if property.find_str("show_name") == Some("yes") {
                format!("{name}: {value}")
            } else {
                value.to_owned()
            };
            texts.add(&shown, own_pair(property, "at"), property);
        }
        texts
    }

    fn add(&mut self, text: &str, at: Option<Point>, node: &SexpNode) {
        let (Some(at), false) = (at, text.contains("${")) else {
            self.unknown = true;
            return;
        };
        let size = node
            .find("effects")
            .and_then(|effects| own_pair(effects.find("font")?, "size"))
            .map_or(1.27, |(height, width)| height.max(width));
        let reach = (text.chars().count() as f64 + 2.0) * WIDTH_PER_CHARACTER * size;
        self.boxes.push(Extent { min: at, max: at }.grown(reach));
    }

    fn extend(&mut self, other: Self) {
        self.boxes.extend(other.boxes);
        self.unknown |= other.unknown;
    }

    /// The box around `drawn` and all text, `None` when a text has no known
    /// length. `length` is the line a directive label stands on.
    fn reach(self, drawn: Option<Extent>, length: f64) -> Option<Extent> {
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
