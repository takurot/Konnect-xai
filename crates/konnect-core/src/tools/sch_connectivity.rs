//! One shared answer to "what is attached at (x, y)".
//!
//! The connectivity tools each used to carry their own tolerance and their own
//! set of items that count as a connection, so they disagreed on real sheets: a
//! wire ending on a hierarchical sheet pin was terminated for `find_orphan_items`
//! and floating for `validate_wire_connections`, and two pins placed directly on
//! each other were connected for the first and unconnected for
//! `validate_component_connections`. The net graph was a fourth answer again,
//! burying its attach tolerance in the function body and knowing nothing about
//! sheet pins. That tolerance is now a property of the [`WireIndex`] the seeder
//! is handed rather than a literal — the value every production caller uses is
//! still [`COINCIDENT_TOLERANCE`], so this is structure, not a behaviour change.
//!
//! One invariant is worth stating, because the two layers are not identical:
//! coincidence is a **superset** of the graph. A point is coincident within the
//! index's tolerance, while [`NetGraph`] joins nodes on exact [`pt_key`]
//! equality plus the attach step. So a wire ending 5 µm off a sheet pin is
//! *terminated* for the validators yet does not reach that pin's net. That is
//! the safe direction and it is deliberate: leniency suppresses a false
//! "floating end" from a rounding artefact, while strictness keeps the graph
//! from inventing a net connection KiCad's own netlister would not make.
//! KiCad snaps to grid, so exact agreement is the normal case.
//!
//! [`ConnectivityIndex`] is built once per tree and holds every item that can
//! terminate a point — wires, wire endpoints, verified wire-side bus-entry
//! corners, labels, pins with the reference that owns them, sheet pins,
//! junctions and no-connects — under a single tolerance, and the tools express
//! policy over it. Bus geometry is indexed for attachment decisions but is
//! intentionally absent from [`NetGraph`]: a bus is a bundle, not one electrical
//! net. One [`seed_net_graph`] is
//! the only definition of the graph, so the ten read-only tools that want net
//! names cannot drift from the three that ask about attachment.

use konnect_sexp::{
    geometry::{point_on_segment, points_coincident},
    schematic::{
        extract_active_power_symbol_labels, extract_bus_entries, extract_junctions, extract_labels,
        extract_legacy_power_pin_labels, extract_no_connects, extract_sheet_pins, pin_endpoint,
        Label, LabelKind, LibPin, Wire,
    },
    SexpNode,
};
use std::collections::{BTreeSet, HashMap, HashSet};

/// The coincidence tolerance the connectivity tools have always used, in mm.
/// `find_orphan_items` takes its own as an argument; the rest use this.
pub(crate) const COINCIDENT_TOLERANCE: f64 = 0.01;

// ─── Spatial indices ──────────────────────────────────────────────────────────

fn bucket(value: f64, tolerance: f64) -> i64 {
    (value / tolerance).floor() as i64
}

// KiCad 10's schematic internal unit is 0.0001 mm (base_units.h), and KiCad
// clamps every loaded point to its coordinate range: kicad-cli 10.0.8 saves a
// wire written from -1e15 to 1e15 mm as -151848.5687 to 151848.5687. Reading
// the clamped point keeps the electrical arithmetic far from i64 overflow.
fn schematic_unit(value: f64) -> i64 {
    let limit = (super::sch_values::SCHEMATIC_COORD_LIMIT_MM * 10_000.0).round();
    (value * 10_000.0).round().clamp(-limit, limit) as i64
}

pub(crate) fn schematic_point(x: f64, y: f64) -> (i64, i64) {
    (schematic_unit(x), schematic_unit(y))
}

/// Whether `(x, y)` lies on `wire` in KiCad's internal units, ends included.
pub(crate) fn wire_covers_point(x: f64, y: f64, wire: &Wire) -> bool {
    Precision::Electrical.wire_covers(x, y, wire)
}

#[derive(Clone, Copy)]
enum Precision {
    Proximity(f64),
    Electrical,
}

impl Precision {
    fn cell(self, value: f64) -> i64 {
        match self {
            Self::Proximity(tolerance) => bucket(value, tolerance),
            Self::Electrical => schematic_unit(value),
        }
    }

    fn radius(self) -> i64 {
        match self {
            Self::Proximity(_) => 1,
            Self::Electrical => 0,
        }
    }

    fn same_point(self, x1: f64, y1: f64, x2: f64, y2: f64) -> bool {
        match self {
            Self::Proximity(tolerance) => points_coincident(x1, y1, x2, y2, tolerance),
            Self::Electrical => schematic_point(x1, y1) == schematic_point(x2, y2),
        }
    }

    fn same_axis(self, from: f64, to: f64) -> bool {
        match self {
            Self::Proximity(tolerance) => (from - to).abs() < tolerance,
            Self::Electrical => schematic_unit(from) == schematic_unit(to),
        }
    }

    fn wire_covers(self, x: f64, y: f64, wire: &Wire) -> bool {
        match self {
            Self::Proximity(tolerance) => {
                point_on_segment(x, y, wire.x1, wire.y1, wire.x2, wire.y2, tolerance)
            }
            // Any angle: KiCad draws and connects 45 degree wires too.
            Self::Electrical => {
                let (x, y) = schematic_point(x, y);
                let (x1, y1) = schematic_point(wire.x1, wire.y1);
                let (x2, y2) = schematic_point(wire.x2, wire.y2);
                let cross = i128::from(x2 - x1) * i128::from(y - y1)
                    - i128::from(y2 - y1) * i128::from(x - x1);
                cross == 0
                    && (x1.min(x2)..=x1.max(x2)).contains(&x)
                    && (y1.min(y2)..=y1.max(y2)).contains(&y)
            }
        }
    }

    fn net_point(self, x: f64, y: f64) -> (i64, i64) {
        match self {
            Self::Proximity(_) => pt_key(x, y),
            Self::Electrical => schematic_point(x, y),
        }
    }
}

/// Points bucketed at the coincidence tolerance, so a lookup probes nine cells
/// instead of scanning every point. `points_coincident` compares an L∞ box of
/// side `tol`, which the 3×3 neighbourhood covers exactly.
///
/// Each point keeps the position it was built at, so a caller holding the slice
/// the index was built from can recover the item itself and not only its
/// coordinates — see [`ConnectivityIndex::point_detail`].
struct PointIndex {
    precision: Precision,
    buckets: HashMap<(i64, i64), Vec<IndexedPoint>>,
}

/// An indexed point: where it is, and the position it was built at.
type IndexedPoint = (f64, f64, usize);

impl PointIndex {
    fn build(points: impl IntoIterator<Item = (f64, f64)>, precision: Precision) -> Self {
        let mut index = PointIndex {
            precision,
            buckets: HashMap::new(),
        };
        for (ordinal, (x, y)) in points.into_iter().enumerate() {
            let key = index.cell(x, y);
            index.buckets.entry(key).or_default().push((x, y, ordinal));
        }
        index
    }

    fn cell(&self, x: f64, y: f64) -> (i64, i64) {
        (self.precision.cell(x), self.precision.cell(y))
    }

    /// Every indexed point coinciding with `(x, y)`, as `(x, y, build ordinal)`.
    /// Yielded in bucket order, which is not build order: two coincident points
    /// can fall in different cells, so a caller that reports them must sort on
    /// the ordinal rather than inherit whichever cell was probed first.
    fn hits_at(&self, x: f64, y: f64) -> impl Iterator<Item = IndexedPoint> + '_ {
        let (cx, cy) = self.cell(x, y);
        let radius = self.precision.radius();
        (-radius..=radius)
            .flat_map(move |dx| {
                (-radius..=radius).map(move |dy| (cx.saturating_add(dx), cy.saturating_add(dy)))
            })
            .filter_map(move |key| self.buckets.get(&key))
            .flatten()
            .copied()
            .filter(move |(px, py, _)| self.precision.same_point(x, y, *px, *py))
    }

    /// How many indexed points coincide with `(x, y)`.
    fn count_at(&self, x: f64, y: f64) -> usize {
        self.hits_at(x, y).count()
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        self.hits_at(x, y).next().is_some()
    }
}

/// Wires bucketed by the coordinate they hold constant: a horizontal wire can
/// only be met in its own row, a vertical one in its own column. At a
/// proximity tolerance this mirrors `point_on_segment`, which answers `false`
/// for anything diagonal. At electrical precision a diagonal wire is a wire,
/// as in KiCad, and every lookup tries it.
struct WireIndex<'a> {
    precision: Precision,
    rows: HashMap<i64, Vec<&'a Wire>>,
    columns: HashMap<i64, Vec<&'a Wire>>,
    diagonals: Vec<&'a Wire>,
}

impl<'a> WireIndex<'a> {
    fn build(wires: &'a [Wire], tol: f64) -> Self {
        Self::build_with_precision(wires, Precision::Proximity(tol))
    }

    fn build_with_precision(wires: &'a [Wire], precision: Precision) -> Self {
        let mut index = WireIndex {
            precision,
            rows: HashMap::new(),
            columns: HashMap::new(),
            diagonals: Vec::new(),
        };
        for wire in wires {
            if precision.same_axis(wire.x1, wire.x2) {
                index
                    .columns
                    .entry(precision.cell(wire.x1))
                    .or_default()
                    .push(wire);
            } else if precision.same_axis(wire.y1, wire.y2) {
                index
                    .rows
                    .entry(precision.cell(wire.y1))
                    .or_default()
                    .push(wire);
            } else if matches!(precision, Precision::Electrical) {
                index.diagonals.push(wire);
            }
        }
        index
    }

    /// Every wire that could pass through `(x, y)`.
    fn candidates(&self, x: f64, y: f64) -> impl Iterator<Item = &&'a Wire> {
        let cell_x = self.precision.cell(x);
        let cell_y = self.precision.cell(y);
        let radius = self.precision.radius();
        (-radius..=radius)
            .flat_map(move |delta| {
                let column = self
                    .columns
                    .get(&cell_x.saturating_add(delta))
                    .into_iter()
                    .flatten();
                let row = self
                    .rows
                    .get(&cell_y.saturating_add(delta))
                    .into_iter()
                    .flatten();
                column.chain(row)
            })
            .chain(self.diagonals.iter())
    }

    /// Every wire that actually passes through `(x, y)`.
    fn hits(&self, x: f64, y: f64) -> impl Iterator<Item = &&'a Wire> {
        self.candidates(x, y)
            .filter(move |wire| self.precision.wire_covers(x, y, wire))
    }

    /// Lies anywhere on a wire, endpoints included.
    fn covers(&self, x: f64, y: f64) -> bool {
        self.hits(x, y).next().is_some()
    }

    /// Lies on the interior of a wire — a T-junction, which KiCAD connects
    /// without splitting the crossed wire.
    fn covers_interior(&self, x: f64, y: f64) -> bool {
        self.hits(x, y).any(|wire| {
            !self.precision.same_point(x, y, wire.x1, wire.y1)
                && !self.precision.same_point(x, y, wire.x2, wire.y2)
        })
    }
}

pub(crate) fn electrical_t_junctions(wires: &[Wire]) -> Vec<(f64, f64)> {
    let index = WireIndex::build_with_precision(wires, Precision::Electrical);
    let mut seen = HashSet::new();
    wires
        .iter()
        .flat_map(|wire| [(wire.x1, wire.y1), (wire.x2, wire.y2)])
        .filter(|&(x, y)| seen.insert(schematic_point(x, y)) && index.covers_interior(x, y))
        .collect()
}

// ─── Union-find net graph ─────────────────────────────────────────────────────

/// A graph node's identity: coordinates quantized to 1 µm.
///
/// Deliberately *not* the index's tolerance. This is an equality key, and a
/// bucket boundary would separate two points closer together than two points it
/// keeps — so widening it does not make near-misses union, it only makes which
/// ones union depend on where the grid falls. Tolerance is applied by
/// [`seed_net_graph`]'s attach step, which is where a near-miss is resolved
/// against a wire it lies on.
pub(crate) fn pt_key(x: f64, y: f64) -> (i64, i64) {
    ((x * 1000.0).round() as i64, (y * 1000.0).round() as i64)
}

/// A name a label puts on a point, with the kind of label that put it there.
///
/// The kind is what makes [`NetGraph::name_of_root`] deterministic: one net can
/// carry several names, and which one it is *called* follows KiCad's own
/// precedence rather than whichever the map happened to yield first.
#[derive(Clone)]
struct NetName {
    name: String,
    kind: LabelKind,
}

/// KiCad's net-name precedence, highest first: a global label outranks a power
/// symbol, which outranks a local label, which outranks a hierarchical one.
///
/// Verified against KiCad 10.0.5 by netlisting one net carrying each pair:
/// `+3V3` power symbol with a `LOCAL_VCC` label nets as `+3V3`, either with a
/// `GLOBAL_SYS` global label nets as `GLOBAL_SYS`, and a local label beats a
/// hierarchical one. It is `CONNECTION_SUBGRAPH`'s driver priority, minus the
/// sheet-pin and pin ranks below it — neither names a net here.
fn driver_priority(kind: LabelKind) -> u8 {
    match kind {
        LabelKind::GlobalLabel => 3,
        LabelKind::PowerSymbol => 2,
        LabelKind::NetLabel => 1,
        LabelKind::HierarchicalLabel => 0,
    }
}

/// Whether `a` names the net in preference to `b`. Equal priority is broken on
/// the name, ascending, which is KiCad's own tie-break (two local labels on one
/// net gave `AAA` over `LOCAL_VCC`, and `LOCAL_VCC` over `ZZZ`).
fn names_ahead_of(a: &NetName, b: &NetName) -> bool {
    let (pa, pb) = (driver_priority(a.kind), driver_priority(b.kind));
    pa > pb || (pa == pb && a.name < b.name)
}

/// A net's identity: the union-find root every point on that net resolves to.
///
/// Distinct from a net *name*, which a net may have several of or none at all.
pub(crate) type NetRoot = (i64, i64);

/// A graph of points joined into nets, and the name each net carries.
///
/// Built only by [`seed_net_graph`], which is why every mutator below is
/// private: once seeding calls [`NetGraph::name_nets`] the graph is frozen, and
/// `root_names` cannot go stale behind a later union. Callers get the two
/// questions they actually ask — [`root_at`](Self::root_at) for a net's
/// identity, [`name_of_root`](Self::name_of_root) for what it is called.
pub(crate) struct NetGraph {
    precision: Precision,
    /// Every name at a point, not just the winning one. A rail label written
    /// over the power symbol that names it puts two names on one coordinate,
    /// and dropping the loser would keep it out of
    /// [`merge_named_nets`](Self::merge_named_nets) — so a point carrying
    /// `AAA` and `ZZZ` would never join a disconnected `ZZZ` segment.
    point_nets: HashMap<(i64, i64), Vec<NetName>>,
    parent: HashMap<(i64, i64), NetRoot>,
    /// The winning name per root, resolved once at the end of seeding.
    root_names: HashMap<NetRoot, String>,
    /// Every name on each root, sorted. A caller classifying a net — is this a
    /// rail? is it ground? — must read all of them: the winning name can be a
    /// global label that says nothing about the `+3V3` alias beside it.
    root_aliases: HashMap<NetRoot, BTreeSet<String>>,
}

/// Default KiCad alphabetic sub-reference: A through Z, then AA, AB, ….
fn default_unit_suffix(mut unit: u32) -> String {
    let mut reversed = Vec::new();
    while unit > 0 {
        let digit = (unit - 1) % 26;
        reversed.push(char::from(b'A' + digit as u8));
        unit = (unit - 1) / 26;
    }
    reversed.into_iter().rev().collect()
}

impl NetGraph {
    fn new(precision: Precision) -> Self {
        NetGraph {
            precision,
            point_nets: HashMap::new(),
            parent: HashMap::new(),
            root_names: HashMap::new(),
            root_aliases: HashMap::new(),
        }
    }

    fn ensure(&mut self, k: (i64, i64)) {
        self.parent.entry(k).or_insert(k);
    }

    fn find(&mut self, k: (i64, i64)) -> NetRoot {
        self.ensure(k);
        let p = self.parent[&k];
        if p == k {
            return k;
        }
        let root = self.find(p);
        self.parent.insert(k, root);
        root
    }

    fn union(&mut self, a: (i64, i64), b: (i64, i64)) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent.insert(rb, ra);
        }
    }

    fn add_wire(&mut self, w: &Wire) {
        let a = self.precision.net_point(w.x1, w.y1);
        let b = self.precision.net_point(w.x2, w.y2);
        self.ensure(a);
        self.ensure(b);
        self.union(a, b);
    }

    fn add_label(&mut self, x: f64, y: f64, net: &str, kind: LabelKind) {
        let k = self.precision.net_point(x, y);
        self.ensure(k);
        let held = self.point_nets.entry(k).or_default();
        // Kept whole, and ranked only when a name has to be *chosen*: every
        // name at this point still has to reach `merge_named_nets`, or a net
        // joined to this one by the losing name would stay a net of its own.
        if !held.iter().any(|name| name.name == net) {
            held.push(NetName {
                name: net.to_string(),
                kind,
            });
        }
    }

    /// The graph node a point belongs to. Two points share a root exactly when
    /// they are on one net — through wire and junction geometry, and through
    /// [`merge_named_nets`](Self::merge_named_nets) for the pieces KiCad joins
    /// by name alone.
    ///
    /// This is the comparison a caller wants wherever it would otherwise
    /// compare net *names*: a net carrying two names has one root and would
    /// fail a name comparison against itself.
    pub(crate) fn root_at(&mut self, x: f64, y: f64) -> NetRoot {
        self.find(self.precision.net_point(x, y))
    }

    /// What the net at `root` is called, or `None` when no label names it.
    ///
    /// A net can carry more than one name — a rail named by a `+3V3` power
    /// symbol that also has a label on it, a local label on a net that also
    /// carries a global one. The answer is the one KiCad's netlister would
    /// choose (see [`driver_priority`]), not whichever the map yielded first:
    /// that was `HashMap` iteration order, so the name moved between runs of
    /// the same binary and the audits reported the losing name as a rail of its
    /// own.
    pub(crate) fn name_of_root(&self, root: NetRoot) -> Option<String> {
        self.root_names.get(&root).cloned()
    }

    /// Every name on the net at `root`, sorted, empty when nothing names it.
    ///
    /// [`name_of_root`](Self::name_of_root) answers what the net is *called*;
    /// this answers what it is *known as*, which is the question a classifier
    /// asks. A rail whose winning name is the global label `SYS` is still the
    /// `+3V3` rail, and reading only the winner made it neither a rail to
    /// decouple nor a pull-up destination.
    pub(crate) fn aliases_of_root(&self, root: NetRoot) -> BTreeSet<String> {
        self.root_aliases.get(&root).cloned().unwrap_or_default()
    }

    /// Join the points that carry the same name.
    ///
    /// KiCad nets a sheet by name as well as by wire: two segments each
    /// carrying a `SIG` label are one net, and every `GND` power symbol on the
    /// sheet is the same rail. Wires and junctions alone answer for one piece
    /// of copper, so without this a root is a *segment* rather than a net —
    /// and a decoupling capacitor drawn the normal way, on its own stub with
    /// its own `+3V3` symbol, shares no root with the pin it decouples.
    ///
    /// Anchoring each name at the first point that carries it and unioning the
    /// rest into it makes every same-named point one root, whatever order the
    /// map yields them in.
    fn merge_named_nets(&mut self) {
        let mut anchors: HashMap<String, (i64, i64)> = HashMap::new();
        let named: Vec<((i64, i64), Vec<String>)> = self
            .point_nets
            .iter()
            .map(|(k, names)| (*k, names.iter().map(|name| name.name.clone()).collect()))
            .collect();
        for (k, names) in named {
            for name in names {
                match anchors.get(&name) {
                    Some(&anchor) => self.union(anchor, k),
                    None => {
                        anchors.insert(name, k);
                    }
                }
            }
        }
    }

    /// Resolve one winning name per root. Called once, by [`seed_net_graph`],
    /// after the last union — a name is a property of the finished net, so
    /// there is nothing to resolve until the graph stops moving.
    fn name_nets(&mut self) {
        let mut best: HashMap<NetRoot, NetName> = HashMap::new();
        let mut aliases: HashMap<NetRoot, BTreeSet<String>> = HashMap::new();
        for k in self.point_nets.keys().copied().collect::<Vec<_>>() {
            let root = self.find(k);
            for candidate in self.point_nets[&k].clone() {
                aliases
                    .entry(root)
                    .or_default()
                    .insert(candidate.name.clone());
                let wins = match best.get(&root) {
                    Some(held) => names_ahead_of(&candidate, held),
                    None => true,
                };
                if wins {
                    best.insert(root, candidate);
                }
            }
        }
        self.root_names = best
            .into_iter()
            .map(|(root, name)| (root, name.name))
            .collect();
        self.root_aliases = aliases;
    }

    /// The name of the net at a point — [`root_at`](Self::root_at) then
    /// [`name_of_root`](Self::name_of_root). For reporting a single point only:
    /// a caller asking whether two points are on one net wants their roots, not
    /// their names, since a net can carry more than one.
    pub(crate) fn net_at(&mut self, x: f64, y: f64) -> Option<String> {
        let root = self.root_at(x, y);
        self.name_of_root(root)
    }

    pub(crate) fn points_on_net(&mut self, net: &str) -> Vec<(i64, i64)> {
        let net_roots = self
            .root_aliases
            .iter()
            .filter(|(_, aliases)| aliases.contains(net))
            .map(|(&root, _)| root)
            .collect();
        self.points_on_roots(&net_roots)
    }

    pub(crate) fn names(&self) -> BTreeSet<String> {
        self.root_aliases.values().flatten().cloned().collect()
    }

    fn name_unlabelled_nets(&mut self, tree: &SexpNode) {
        let unit_counts = super::sch_annotate::lib_symbol_units(tree);
        let no_connect: HashSet<_> = extract_no_connects(tree)
            .into_iter()
            .map(|(x, y)| schematic_point(x, y))
            .collect();
        let mut candidates: HashMap<NetRoot, HashMap<(String, String), String>> = HashMap::new();
        for (symbol, pins) in crate::tools::analysis_placed_pins_by_reference(tree) {
            if symbol.reference.is_empty()
                || symbol.reference.ends_with('?')
                || symbol.reference.starts_with('#')
            {
                continue;
            }
            let named_reference = if unit_counts
                .get(symbol.lib_symbol_name())
                .is_some_and(|&count| count > 1)
            {
                format!("{}{}", symbol.reference, default_unit_suffix(symbol.unit))
            } else {
                symbol.reference.clone()
            };
            for (pin, transform) in &pins {
                let (x, y) = pin_endpoint(pin, *transform);
                if pin.electrical_type == "no_connect"
                    || no_connect.contains(&schematic_point(x, y))
                {
                    continue;
                }
                let root = self.root_at(x, y);
                if self.root_names.contains_key(&root) {
                    continue;
                }
                let name = if pin.name.is_empty() || pin.name == "~" || pin.name == pin.number {
                    format!("Net-({}-Pad{})", symbol.reference, pin.number)
                } else if pins.iter().any(|(other, _)| {
                    other.name == pin.name
                        && other.number != pin.number
                        && other.electrical_type != "no_connect"
                }) {
                    format!("Net-({named_reference}-{}-Pad{})", pin.name, pin.number)
                } else {
                    format!("Net-({named_reference}-{})", pin.name)
                };
                candidates
                    .entry(root)
                    .or_default()
                    .insert((symbol.reference.clone(), pin.number.clone()), name);
            }
        }
        let mut generated: Vec<_> = candidates
            .into_iter()
            .filter(|(_, pins)| pins.len() >= 2)
            .filter_map(|(root, pins)| {
                let name = pins.into_values().min_by(|a, b| {
                    a.contains("-Pad")
                        .cmp(&b.contains("-Pad"))
                        .then_with(|| a.cmp(b))
                })?;
                Some((analysis_net_name(&name), root))
            })
            .collect();
        generated.sort_unstable();

        // Real aliases keep their established saved-sheet spelling. Give an
        // occupied generated name a unique query key to keep roots separate.
        let mut occupied = self.names();
        for (base, root) in generated {
            let name = if occupied.insert(base.clone()) {
                base
            } else {
                (2u64..)
                    .map(|index| format!("{base}#{index}"))
                    .find(|name| occupied.insert(name.clone()))
                    .expect("finitely many names are occupied")
            };
            self.root_names.insert(root, name.clone());
            self.root_aliases.entry(root).or_default().insert(name);
        }
    }

    /// Every point on any of `roots` — the same walk [`points_on_net`] does,
    /// for a caller that already holds identities rather than a name. Asking
    /// once for several nets also walks the graph once instead of per net.
    ///
    /// [`points_on_net`]: Self::points_on_net
    pub(crate) fn points_on_roots(&mut self, roots: &HashSet<NetRoot>) -> Vec<(i64, i64)> {
        let all_keys: Vec<(i64, i64)> = self.parent.keys().cloned().collect();
        all_keys
            .into_iter()
            .filter(|k| roots.contains(&self.find(*k)))
            .collect()
    }
}

/// Seed a graph from the terminals that name and join nets. Both
/// [`net_graph_for`] and [`ConnectivityIndex::net_graph`] come through here, so
/// the two cannot answer differently.
///
/// Labels and junction dots connect anywhere along a wire, not only at an
/// endpoint, so each is unioned with every wire it lies on.
///
/// Sheet pins are only *registered*, never attached mid-span. A hierarchical
/// sheet pin is a pin, and KiCad connects a pin landing mid-wire only through a
/// junction dot (#104) — the rule [`ConnectivityIndex::attaches_pin`] states for
/// symbol pins. A wire that *ends* on a sheet pin is already unioned by
/// `add_wire`, and one that merely passes through its coordinates must not be:
/// a wire routed along a sheet edge would otherwise merge with whatever net
/// that pin carries, inventing a short KiCad does not see. Registering the
/// point is still worth doing, so a query at a sheet pin resolves its net.
fn seed_net_graph(
    wires: &[Wire],
    labels: &[Label],
    junctions: &[(f64, f64)],
    sheet_pins: &[(f64, f64)],
    on_wire: &WireIndex,
    power_pins: PowerPinReach,
) -> NetGraph {
    let mut graph =
        seed_physically_connected_graph(wires, labels, junctions, sheet_pins, on_wire, power_pins);
    graph.merge_named_nets();
    graph.name_nets();
    graph
}

/// Where a power pin, which the graph carries as a
/// [`LabelKind::PowerSymbol`] label, meets a wire.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerPinReach {
    /// Anywhere along it, like a label. What every reader but the power
    /// symbol guard has always used.
    AnywhereOnWire,
    /// At a wire end, or mid-wire through a junction dot, which is how KiCad
    /// 10.0.8 connects it: a pin is a pin, power or not.
    EndsAndJunctions,
}

fn seed_physically_connected_graph(
    wires: &[Wire],
    labels: &[Label],
    junctions: &[(f64, f64)],
    sheet_pins: &[(f64, f64)],
    on_wire: &WireIndex,
    power_pins: PowerPinReach,
) -> NetGraph {
    let precision = on_wire.precision;
    let mut graph = NetGraph::new(precision);
    for wire in wires {
        graph.add_wire(wire);
    }
    let attach = |graph: &mut NetGraph, x: f64, y: f64| {
        for wire in on_wire.hits(x, y) {
            graph.union(
                precision.net_point(x, y),
                precision.net_point(wire.x1, wire.y1),
            );
        }
    };
    for label in labels {
        graph.add_label(label.x, label.y, &label.net, label.kind);
        if label.kind != LabelKind::PowerSymbol || power_pins == PowerPinReach::AnywhereOnWire {
            attach(&mut graph, label.x, label.y);
        }
    }
    for &(x, y) in junctions {
        graph.ensure(precision.net_point(x, y));
        attach(&mut graph, x, y);
    }
    for &(x, y) in sheet_pins {
        graph.ensure(precision.net_point(x, y));
    }
    graph
}

/// Each label paired with the graph root it sits on.
///
/// Two tools read the one relation from opposite ends — `find_shorted_nets`
/// root-first, since more than one name on a root is a short, and
/// `find_single_pin_nets` name-first, pooling the roots one name reaches. The
/// walk lives here so a refinement to which label anchors which root cannot
/// land in only one of them.
pub(crate) fn label_roots<'a>(
    graph: &mut NetGraph,
    labels: &'a [Label],
) -> Vec<((i64, i64), &'a Label)> {
    labels
        .iter()
        .map(|label| (graph.root_at(label.x, label.y), label))
        .collect()
}

/// The net graph for a whole tree, at [`COINCIDENT_TOLERANCE`].
///
/// `labels` must be `extract_all_net_labels` — power symbols name nets too, and
/// a graph built from `extract_labels` alone reports every `power:` rail
/// unconnected.
///
/// This deliberately does not go through [`ConnectivityIndex`]: the graph reads
/// none of the pin geometry an index parses, and this is the entry point ten
/// read-only tools use.
pub(crate) fn net_graph_for(tree: &SexpNode, wires: &[Wire], labels: &[Label]) -> NetGraph {
    seed_net_graph(
        wires,
        labels,
        &extract_junctions(tree),
        &extract_sheet_pins(tree),
        &WireIndex::build(wires, COINCIDENT_TOLERANCE),
        PowerPinReach::AnywhereOnWire,
    )
}

/// Expose a literal slash in saved KiCad net-name text; keep unrelated
/// markup intact. The same conversion applies to caller-provided names.
pub(crate) fn analysis_net_name(name: &str) -> String {
    let mut result = String::new();
    let mut remaining = name;
    while let Some((prefix, suffix)) = remaining.split_once("{slash}") {
        result.push_str(prefix);
        if result.ends_with(['$', '~', '^', '_']) {
            result.push_str("{slash}");
        } else {
            result.push('/');
        }
        remaining = suffix;
    }
    result.push_str(remaining);
    result
}

pub(crate) fn analysis_net_labels(tree: &SexpNode) -> Vec<Label> {
    extract_labels(tree)
        .into_iter()
        .chain(extract_active_power_symbol_labels(tree))
        .chain(extract_legacy_power_pin_labels(tree))
        .map(|mut label| {
            label.net = analysis_net_name(&label.net);
            label
        })
        .collect()
}

pub(crate) fn analysis_net_graph(tree: &SexpNode, wires: &[Wire], labels: &[Label]) -> NetGraph {
    analysis_net_graph_with(tree, wires, labels, PowerPinReach::AnywhereOnWire)
}

/// [`analysis_net_graph`], with power pins meeting wires as `power_pins` says.
pub(crate) fn analysis_net_graph_with(
    tree: &SexpNode,
    wires: &[Wire],
    labels: &[Label],
    power_pins: PowerPinReach,
) -> NetGraph {
    let mut graph = seed_net_graph(
        wires,
        labels,
        &extract_junctions(tree),
        &extract_sheet_pins(tree),
        &WireIndex::build_with_precision(wires, Precision::Electrical),
        power_pins,
    );
    graph.name_unlabelled_nets(tree);
    graph
}

/// The same physical attachments as the net graph, without merging remote
/// labels solely because their text matches. A scoped stub request must prove
/// what kind of label is actually attached to its selected endpoint.
pub(crate) fn net_graph_for_physical_links(
    tree: &SexpNode,
    wires: &[Wire],
    labels: &[Label],
) -> NetGraph {
    let mut graph = seed_physically_connected_graph(
        wires,
        labels,
        &extract_junctions(tree),
        &extract_sheet_pins(tree),
        &WireIndex::build(wires, COINCIDENT_TOLERANCE),
        PowerPinReach::AnywhereOnWire,
    );
    graph.name_nets();
    graph
}

// ─── The index ────────────────────────────────────────────────────────────────

/// A pin on the sheet, with the reference designator that owns it. Unit-aware
/// via `placed_pins_by_reference`, so a multi-unit symbol never contributes
/// another unit's pins as phantom connection points (#35).
pub(crate) struct PlacedPin {
    pub(crate) reference: String,
    /// The owning component's value, carried so a caller reporting a pin does
    /// not re-walk the instances this was built from.
    pub(crate) value: String,
    pub(crate) pin: LibPin,
    pub(crate) at: (f64, f64),
}

/// The items sitting on one point, rather than the counts and booleans the
/// attachment predicates ask for. `trace_from_point` is the one tool whose
/// answer *is* that inventory, so it reads this instead of scanning the tree
/// again at a tolerance of its own (#539).
pub(crate) struct PointDetail<'i> {
    /// Component pins at the point, in the order the sheet places them. One
    /// entry per pin, so two pins stacked on a point are both here.
    pub(crate) pins: Vec<&'i PlacedPin>,
    /// Junction dots at the point, as stored in the file.
    pub(crate) junctions: Vec<(f64, f64)>,
}

/// Every item that can terminate a point on one sheet, under one tolerance.
pub(crate) struct ConnectivityIndex<'a> {
    wires: &'a [Wire],
    labels: &'a [Label],
    on_wire: WireIndex<'a>,
    on_bus: WireIndex<'a>,
    bus_entry_wire_points: PointIndex,
    wire_ends: PointIndex,
    label_points: PointIndex,
    pin_points: PointIndex,
    sheet_pin_points: PointIndex,
    junction_points: PointIndex,
    no_connect_points: PointIndex,
    placed_pins: Vec<PlacedPin>,
}

impl<'a> ConnectivityIndex<'a> {
    /// `labels` should be `extract_all_net_labels`: a power symbol names a net
    /// exactly as a label does, and [`net_graph`](Self::net_graph) needs both.
    /// Its points coincide with the power symbol's own pin, so passing them
    /// changes no coincidence answer — only the names the graph can reach.
    pub(crate) fn build(
        tree: &SexpNode,
        wires: &'a [Wire],
        buses: &'a [Wire],
        labels: &'a [Label],
        tolerance: f64,
    ) -> Self {
        Self::build_with_precision(
            tree,
            wires,
            buses,
            labels,
            Precision::Proximity(tolerance),
            crate::tools::placed_pins_by_reference(tree),
        )
    }

    pub(crate) fn for_electrical_analysis(
        tree: &SexpNode,
        wires: &'a [Wire],
        buses: &'a [Wire],
        labels: &'a [Label],
    ) -> Self {
        Self::build_with_precision(
            tree,
            wires,
            buses,
            labels,
            Precision::Electrical,
            crate::tools::analysis_placed_pins_by_reference(tree),
        )
    }

    pub(crate) fn for_analysis_proximity(
        tree: &SexpNode,
        wires: &'a [Wire],
        buses: &'a [Wire],
        labels: &'a [Label],
        tolerance: f64,
    ) -> Self {
        Self::build_with_precision(
            tree,
            wires,
            buses,
            labels,
            Precision::Proximity(tolerance),
            crate::tools::analysis_placed_pins_by_reference(tree),
        )
    }

    fn build_with_precision(
        tree: &SexpNode,
        wires: &'a [Wire],
        buses: &'a [Wire],
        labels: &'a [Label],
        precision: Precision,
        placed_pins: super::PlacedPinsByReference,
    ) -> Self {
        let placed_pins: Vec<PlacedPin> = placed_pins
            .into_iter()
            .flat_map(|(inst, pins)| {
                pins.into_iter().map(move |(pin, transform)| PlacedPin {
                    reference: inst.reference.clone(),
                    value: inst.value.clone(),
                    at: pin_endpoint(&pin, transform),
                    pin,
                })
            })
            .collect();
        let junctions = extract_junctions(tree);
        let sheet_pins = extract_sheet_pins(tree);
        let on_bus = WireIndex::build_with_precision(buses, precision);
        // An entry terminates a wire only when saved geometry proves exactly
        // one corner lies on a bus. Zero matches are detached; two matches are
        // ambiguous between buses. Neither case licenses a guessed wire side.
        let bus_entry_wire_points = extract_bus_entries(tree)
            .into_iter()
            .filter_map(|entry| entry.endpoints())
            .filter_map(|(at, far)| {
                match (on_bus.covers(at.0, at.1), on_bus.covers(far.0, far.1)) {
                    (true, false) => Some(far),
                    (false, true) => Some(at),
                    _ => None,
                }
            })
            .collect::<Vec<_>>();

        ConnectivityIndex {
            wires,
            labels,
            on_wire: WireIndex::build_with_precision(wires, precision),
            on_bus,
            bus_entry_wire_points: PointIndex::build(bus_entry_wire_points, precision),
            wire_ends: PointIndex::build(
                wires
                    .iter()
                    .flat_map(|wire| [(wire.x1, wire.y1), (wire.x2, wire.y2)]),
                precision,
            ),
            // Power symbols excluded on purpose. `extract_power_symbol_labels`
            // places a pseudo-label *on the symbol's own pin*, so indexing it
            // here would make every power pin see a label at its own position
            // and report itself attached — hiding the unwired GND that is one
            // of the commonest real mistakes on a sheet. A wire arriving at a
            // power symbol is terminated by its pin, which `pin_points` covers.
            label_points: PointIndex::build(
                labels
                    .iter()
                    .filter(|label| label.kind != LabelKind::PowerSymbol)
                    .map(|label| (label.x, label.y)),
                precision,
            ),
            // Built from `placed_pins` in order, so a hit's ordinal indexes
            // straight back into that slice — which is what lets
            // `point_detail` report the pin and not just its coordinates.
            pin_points: PointIndex::build(placed_pins.iter().map(|p| p.at), precision),
            sheet_pin_points: PointIndex::build(sheet_pins, precision),
            junction_points: PointIndex::build(junctions, precision),
            no_connect_points: PointIndex::build(extract_no_connects(tree), precision),
            placed_pins,
        }
    }

    pub(crate) fn placed_pins(&self) -> &[PlacedPin] {
        &self.placed_pins
    }

    pub(crate) fn labels(&self) -> &[Label] {
        self.labels
    }

    /// How many wire endpoints lie at `(x, y)`. A point that is itself a wire
    /// endpoint counts itself, so two or more means wires meet here.
    pub(crate) fn wire_ends_at(&self, x: f64, y: f64) -> usize {
        self.wire_ends.count_at(x, y)
    }

    pub(crate) fn has_wire_end(&self, x: f64, y: f64) -> bool {
        self.wire_ends.contains(x, y)
    }

    /// Lies anywhere on a wire, endpoints included.
    pub(crate) fn on_wire(&self, x: f64, y: f64) -> bool {
        self.on_wire.covers(x, y)
    }

    /// Lies on a wire's interior — a T-junction KiCAD connects without
    /// splitting the crossed wire.
    pub(crate) fn on_wire_interior(&self, x: f64, y: f64) -> bool {
        self.on_wire.covers_interior(x, y)
    }

    /// Lies anywhere on a bus segment, endpoints included. This is geometric
    /// attachment only: buses are bundles, never nodes in [`NetGraph`].
    pub(crate) fn on_bus(&self, x: f64, y: f64) -> bool {
        self.on_bus.covers(x, y)
    }

    /// A bus entry whose opposite corner is proven to touch exactly one bus
    /// has its wire-side endpoint here.
    pub(crate) fn has_bus_entry_wire_end(&self, x: f64, y: f64) -> bool {
        self.bus_entry_wire_points.contains(x, y)
    }

    /// How many wires lie under `(x, y)` — endpoint and interior alike. The
    /// booleans above cannot tell one wire passing from two wires crossing,
    /// and the junction reconciler needs that distinction: a dot on a lone
    /// wire connects nothing, a dot where two wires cross joins two nets.
    pub(crate) fn wires_at(&self, x: f64, y: f64) -> usize {
        self.wires
            .iter()
            .filter(|w| self.on_wire.precision.wire_covers(x, y, w))
            .count()
    }

    pub(crate) fn has_label(&self, x: f64, y: f64) -> bool {
        self.label_points.contains(x, y)
    }

    /// What is on `(x, y)`, item by item: the component pins there and the
    /// junction dots there, under this index's tolerance. The predicates below
    /// answer whether a point is attached; this answers what is attached, for
    /// the tool that has to report it.
    ///
    /// Sheet pins and no-connect flags are indexed too but are deliberately not
    /// returned: `trace_from_point` does not report them, and handing them over
    /// unused would let the two drift apart silently.
    pub(crate) fn point_detail(&self, x: f64, y: f64) -> PointDetail<'_> {
        let mut pins: Vec<(usize, &PlacedPin)> = self
            .pin_points
            .hits_at(x, y)
            .map(|(_, _, ordinal)| (ordinal, &self.placed_pins[ordinal]))
            .collect();
        let mut junctions: Vec<(usize, (f64, f64))> = self
            .junction_points
            .hits_at(x, y)
            .map(|(jx, jy, ordinal)| (ordinal, (jx, jy)))
            .collect();
        // Bucket order is not file order, and a reported list that reorders
        // itself with the query point is a list a caller cannot diff.
        pins.sort_by_key(|(ordinal, _)| *ordinal);
        junctions.sort_by_key(|(ordinal, _)| *ordinal);
        PointDetail {
            pins: pins.into_iter().map(|(_, pin)| pin).collect(),
            junctions: junctions.into_iter().map(|(_, at)| at).collect(),
        }
    }

    /// How many pins lie at `(x, y)`. A point that is itself a pin counts
    /// itself, so two or more means pins are stacked — a legal connection.
    pub(crate) fn pins_at(&self, x: f64, y: f64) -> usize {
        self.pin_points.count_at(x, y)
    }

    pub(crate) fn has_pin(&self, x: f64, y: f64) -> bool {
        self.pin_points.contains(x, y)
    }

    pub(crate) fn has_sheet_pin(&self, x: f64, y: f64) -> bool {
        self.sheet_pin_points.contains(x, y)
    }

    pub(crate) fn has_junction(&self, x: f64, y: f64) -> bool {
        self.junction_points.contains(x, y)
    }

    pub(crate) fn has_no_connect(&self, x: f64, y: f64) -> bool {
        self.no_connect_points.contains(x, y)
    }

    /// Whether a wire endpoint at `(x, y)` is terminated. Everything but the
    /// endpoint itself terminates it: a pin, a label, a hierarchical sheet pin,
    /// a junction dot, a no-connect flag, another wire's endpoint, or the
    /// interior of a wire it lands mid-span on.
    pub(crate) fn terminates_wire_end(&self, x: f64, y: f64) -> bool {
        self.has_pin(x, y)
            || self.has_label(x, y)
            || self.has_sheet_pin(x, y)
            || self.has_junction(x, y)
            || self.has_no_connect(x, y)
            || self.has_bus_entry_wire_end(x, y)
            || self.wire_ends_at(x, y) >= 2
            || self.on_wire_interior(x, y)
    }

    /// Whether a pin at `(x, y)` is attached to anything. A wire ending on it,
    /// a label naming it, a hierarchical sheet pin meeting it, or a second pin
    /// stacked on it all connect. A pin landing mid-wire connects only through
    /// a junction dot: KiCAD's netlister registers the unsplit wire at a
    /// junction point, so the dot alone is enough (#104).
    pub(crate) fn attaches_pin(&self, x: f64, y: f64) -> bool {
        self.has_wire_end(x, y)
            || self.has_label(x, y)
            || self.has_sheet_pin(x, y)
            || self.pins_at(x, y) >= 2
            || (self.has_junction(x, y) && self.on_wire(x, y))
    }

    /// Every wire endpoint that nothing terminates, as `(x, y, wire uuid)`.
    /// Both tools that report floating ends read this, so a refinement to what
    /// counts as terminated cannot land in only one of them.
    pub(crate) fn floating_wire_ends(&self) -> Vec<(f64, f64, Option<&str>)> {
        self.wires
            .iter()
            .flat_map(|wire| {
                [(wire.x1, wire.y1), (wire.x2, wire.y2)].map(|(x, y)| (x, y, wire.uuid.as_deref()))
            })
            .filter(|&(x, y, _)| !self.terminates_wire_end(x, y))
            .collect()
    }
}

#[cfg(test)]
mod agreement_tests {
    use super::*;
    use crate::tools::{ServerConfig, ToolContext};
    use konnect_sexp::schematic::{
        extract_all_net_labels, extract_buses, extract_wires, read_schematic,
    };
    use serde_json::json;
    use std::io::Write;
    use std::sync::Arc;

    /// Run a registered tool from either schematic toolset against a temporary
    /// file, exactly as the MCP dispatch layer does after selecting its
    /// `ToolDef`. Both toolsets are searched so one test can ask two tools the
    /// same question — which is the whole point of this module.
    async fn call(
        tool_name: &str,
        schematic: &str,
        mut args: serde_json::Value,
    ) -> serde_json::Value {
        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        file.write_all(schematic.as_bytes()).unwrap();
        file.flush().unwrap();
        args["schematic"] = json!(file.path().to_str().unwrap());

        let definition = crate::tools::sch_analysis::tools()
            .into_iter()
            .chain(crate::tools::sch_batch::tools())
            .find(|tool| tool.name == tool_name)
            .unwrap_or_else(|| panic!("no tool named {tool_name}"));
        let context = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = (definition.handler)(&args, Arc::new(context))
            .await
            .unwrap();
        assert!(!result.is_error, "{tool_name} failed: {:?}", result.content);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content from {tool_name}");
        };
        serde_json::from_str(text).unwrap()
    }

    /// A one-pin symbol whose connection point is the placement origin.
    const LIB: &str = "\t(lib_symbols\n\t\t(symbol \"Test:P1\"\n\t\t\t(symbol \"P1_1_1\"\n\t\t\t\t(pin passive line (at 0 0 0) (length 2.54)\n\t\t\t\t\t(name \"~\" (effects (font (size 1.27 1.27))))\n\t\t\t\t\t(number \"1\" (effects (font (size 1.27 1.27))))\n\t\t\t\t)\n\t\t\t)\n\t\t)\n\t)\n";

    fn symbol(reference: &str, uuid: &str, x: f64, y: f64) -> String {
        format!(
            "\t(symbol\n\t\t(lib_id \"Test:P1\")\n\t\t(at {x} {y} 0)\n\t\t(unit 1)\n\t\t(uuid \"{uuid}\")\n\t\t(property \"Reference\" \"{reference}\"\n\t\t\t(at {x} {y} 0)\n\t\t)\n\t)\n"
        )
    }

    fn sheet(x: f64, y: f64, pin_x: f64, pin_y: f64) -> String {
        format!(
            "\t(sheet\n\t\t(at {x} {y})\n\t\t(size 20 20)\n\t\t(uuid \"sh1\")\n\t\t(pin \"OUT\" input\n\t\t\t(at {pin_x} {pin_y} 180)\n\t\t\t(uuid \"sp1\")\n\t\t)\n\t)\n"
        )
    }

    fn schematic(body: &str) -> String {
        format!("(kicad_sch\n\t(version 20260306)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n{LIB}{body}\t(sheet_instances (path \"/\" (page \"1\")))\n)\n")
    }

    /// U1 —— wire —— sheet pin. Both ends of the wire are terminated, and every
    /// tool has to say so: `validate_wire_connections` used to report the
    /// sheet-pin end as floating because sheet pins were not in its item set.
    #[tokio::test]
    async fn a_sheet_pin_terminates_a_wire_end_for_every_tool() {
        let sch = schematic(&format!(
            "\t(wire\n\t\t(pts (xy 100 80) (xy 120 80))\n\t\t(uuid \"w1\")\n\t)\n{}{}",
            symbol("U1", "u1", 100.0, 80.0),
            sheet(120.0, 70.0, 120.0, 80.0),
        ));

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 0, "{orphans}");

        let wires = call("validate_wire_connections", &sch, json!({})).await;
        assert_eq!(wires["floating_count"], 0, "{wires}");
    }

    /// Two pins placed on each other are a legal connection with no wire at
    /// all. `find_orphan_items` has always counted it; the component validator
    /// used to demand a wire endpoint and report both pins unconnected.
    #[tokio::test]
    async fn stacked_pins_are_connected_for_every_tool() {
        let sch = schematic(&format!(
            "{}{}",
            symbol("U1", "u1", 100.0, 80.0),
            symbol("U2", "u2", 100.0, 80.0),
        ));

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 0, "{orphans}");

        let components = call("validate_component_connections", &sch, json!({})).await;
        assert_eq!(components["unconnected_count"], 0, "{components}");
    }

    /// The point the validator called connected is the point `trace_from_point`
    /// inventories, and both read one index: the pins the decision was made on
    /// are the pins reported. A second scan of its own is how this tool could
    /// answer with a set the decision never saw (#539).
    #[tokio::test]
    async fn a_traced_point_reports_the_pins_the_validator_judged() {
        let sch = schematic(&format!(
            "\t(junction (at 100 80) (uuid \"j1\"))\n{}{}",
            symbol("U1", "u1", 100.0, 80.0),
            symbol("U2", "u2", 100.0, 80.0),
        ));

        let components = call("validate_component_connections", &sch, json!({})).await;
        assert_eq!(components["unconnected_count"], 0, "{components}");

        let trace = call("trace_from_point", &sch, json!({ "x": 100.0, "y": 80.0 })).await;
        let mut found: Vec<&str> = trace["pins_here"]
            .as_array()
            .expect("pins_here is always present")
            .iter()
            .map(|pin| pin["reference"].as_str().unwrap())
            .collect();
        found.sort_unstable();
        assert_eq!(found, ["U1", "U2"], "{trace}");
        assert_eq!(
            trace["junctions_here"].as_array().unwrap().len(),
            1,
            "{trace}"
        );
    }

    /// A lone pin is unconnected for both tools — the agreement has to hold in
    /// the direction that still reports a fault, or the fix above is just a
    /// blanket "everything is connected".
    #[tokio::test]
    async fn an_isolated_pin_is_unconnected_for_every_tool() {
        let sch = schematic(&symbol("U1", "u1", 100.0, 80.0));

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 1, "{orphans}");
        assert_eq!(orphans["orphans"][0]["type"], "unconnected_pin");

        let components = call("validate_component_connections", &sch, json!({})).await;
        assert_eq!(components["unconnected_count"], 1, "{components}");
        assert_eq!(components["unconnected_pins"][0]["reference"], "U1");
    }

    fn bus(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> String {
        format!("\t(bus (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"{uuid}\"))\n")
    }

    fn bus_entry(x: f64, y: f64, dx: f64, dy: f64, uuid: &str) -> String {
        format!(
            "\t(bus_entry (at {x} {y}) (size {dx} {dy}) (stroke (width 0) (type default)) (uuid \"{uuid}\"))\n"
        )
    }

    fn wire(x1: f64, y1: f64, x2: f64, y2: f64, uuid: &str) -> String {
        format!("\t(wire (pts (xy {x1} {y1}) (xy {x2} {y2})) (uuid \"{uuid}\"))\n")
    }

    fn label(net: &str, x: f64, y: f64, uuid: &str) -> String {
        format!("\t(label \"{net}\" (at {x} {y} 0) (uuid \"{uuid}\"))\n")
    }

    /// KiCad connects the corner opposite the bus only when the other corner
    /// really lies on bus geometry. Both public validators consume that same
    /// decision, and a label directly on the bus is not a floating label.
    #[tokio::test]
    async fn a_verified_bus_entry_terminates_only_its_wire_side_for_every_tool() {
        let sch = schematic(&format!(
            "{}{}{}{}{}",
            bus(90.0, 80.0, 110.0, 80.0, "b1"),
            bus_entry(100.0, 80.0, 2.54, 2.54, "be1"),
            wire(102.54, 82.54, 120.0, 82.54, "w1"),
            label("D0", 120.0, 82.54, "l1"),
            label("D[0..3]", 95.0, 80.0, "l2"),
        ));

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 0, "{orphans}");

        let wires = call("validate_wire_connections", &sch, json!({})).await;
        assert_eq!(wires["floating_count"], 0, "{wires}");

        let (tree, wires, labels) = index_for(&sch);
        let buses = extract_buses(&tree);
        let index = ConnectivityIndex::build(&tree, &wires, &buses, &labels, COINCIDENT_TOLERANCE);
        assert!(index.on_bus(100.0, 80.0), "test setup needs a bus");
        assert!(index.has_bus_entry_wire_end(102.54, 82.54));
        assert!(!index.has_bus_entry_wire_end(100.0, 80.0));
    }

    /// The acceptance fixture was resaved by KiCad 10. Its companion README
    /// records the CLI ERC comparison: KiCad does not report the wire/entry or
    /// bus label as dangling (only the deliberately pin-less scalar label).
    #[tokio::test]
    async fn kicad_saved_bus_fixture_agrees_across_internal_validators() {
        let sch = include_str!("../../tests/fixtures/bus_connectivity_kicad10.kicad_sch");

        let orphans = call("find_orphan_items", sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 0, "{orphans}");

        let wires = call("validate_wire_connections", sch, json!({})).await;
        assert_eq!(wires["floating_count"], 0, "{wires}");
    }

    #[test]
    fn bus_entry_classification_abstains_for_detached_and_ambiguous_geometry() {
        struct Case {
            name: &'static str,
            body: String,
            wire_end: (f64, f64),
        }
        let cases = [
            Case {
                name: "direct wire-to-bus touch has no entry",
                body: format!(
                    "{}{}",
                    bus(90.0, 80.0, 110.0, 80.0, "b1"),
                    wire(100.0, 80.0, 120.0, 80.0, "w1")
                ),
                wire_end: (100.0, 80.0),
            },
            Case {
                name: "bus-side corner is not the wire side",
                body: format!(
                    "{}{}{}",
                    bus(90.0, 80.0, 110.0, 80.0, "b1"),
                    bus_entry(100.0, 80.0, 2.54, 2.54, "be1"),
                    wire(100.0, 80.0, 120.0, 80.0, "w1")
                ),
                wire_end: (100.0, 80.0),
            },
            Case {
                name: "detached entry cannot infer a wire side",
                body: format!(
                    "{}{}{}",
                    bus(90.0, 80.0, 110.0, 80.0, "b1"),
                    bus_entry(100.0, 85.0, 2.54, 2.54, "be1"),
                    wire(102.54, 87.54, 120.0, 87.54, "w1")
                ),
                wire_end: (102.54, 87.54),
            },
            Case {
                name: "entry with both corners on buses is ambiguous",
                body: format!(
                    "{}{}{}{}",
                    bus(90.0, 80.0, 110.0, 80.0, "b1"),
                    bus(90.0, 82.54, 110.0, 82.54, "b2"),
                    bus_entry(100.0, 80.0, 0.0, 2.54, "be1"),
                    wire(100.0, 82.54, 120.0, 82.54, "w1")
                ),
                wire_end: (100.0, 82.54),
            },
        ];

        for case in cases {
            let sch = schematic(&case.body);
            let (tree, wires, labels) = index_for(&sch);
            let buses = extract_buses(&tree);
            let index =
                ConnectivityIndex::build(&tree, &wires, &buses, &labels, COINCIDENT_TOLERANCE);
            assert!(index.on_bus(100.0, 80.0), "{}", case.name);
            assert!(
                !index.has_bus_entry_wire_end(case.wire_end.0, case.wire_end.1),
                "{}",
                case.name
            );
            assert!(
                !index.terminates_wire_end(case.wire_end.0, case.wire_end.1),
                "{}",
                case.name
            );
        }
    }

    #[tokio::test]
    async fn a_label_near_but_outside_bus_tolerance_stays_floating() {
        let sch = schematic(&format!(
            "{}{}",
            bus(90.0, 80.0, 110.0, 80.0, "b1"),
            label("NEAR_BUS", 100.0, 80.02, "l1")
        ));

        let orphans = call("find_orphan_items", &sch, json!({ "tolerance": 0.01 })).await;
        assert_eq!(orphans["orphan_count"], 1, "{orphans}");
        assert_eq!(orphans["orphans"][0]["type"], "floating_label");
        assert_eq!(orphans["orphans"][0]["net"], "NEAR_BUS");
    }

    /// The component validator still reports the value it always has, which now
    /// comes from a lookup rather than from the instance being iterated.
    #[tokio::test]
    async fn an_unconnected_pin_still_reports_its_component_value() {
        let sch = schematic(&symbol("U1", "u1", 100.0, 80.0).replace(
            "(property \"Reference\" \"U1\"",
            "(property \"Value\" \"10k\"\n\t\t\t(at 100 80 0)\n\t\t)\n\t\t(property \"Reference\" \"U1\"",
        ));

        let components = call("validate_component_connections", &sch, json!({})).await;
        assert_eq!(
            components["unconnected_pins"][0]["value"], "10k",
            "{components}"
        );
    }

    /// A graph seeded exactly as `net_graph_for` seeds one, but at a chosen
    /// tolerance, so a test can vary the only knob the seeder takes.
    fn graph_at(
        tree: &konnect_sexp::SexpNode,
        wires: &[Wire],
        labels: &[Label],
        tol: f64,
    ) -> NetGraph {
        seed_net_graph(
            wires,
            labels,
            &extract_junctions(tree),
            &extract_sheet_pins(tree),
            &WireIndex::build(wires, tol),
            PowerPinReach::AnywhereOnWire,
        )
    }

    fn index_for(sch: &str) -> (konnect_sexp::SexpNode, Vec<Wire>, Vec<Label>) {
        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        file.write_all(sch.as_bytes()).unwrap();
        file.flush().unwrap();
        let (_, tree) = read_schematic(file.path()).unwrap();
        let wires = extract_wires(&tree);
        let labels = extract_all_net_labels(&tree);
        (tree, wires, labels)
    }

    /// The graph now attaches at the index's tolerance instead of a hardcoded
    /// 0.01, so a label 0.03 mm off a wire joins that wire's net when the
    /// caller asked for 0.05 and stays an island when it asked for 0.01.
    #[tokio::test]
    async fn the_graph_attaches_at_the_index_tolerance() {
        let sch = schematic(
            "\t(wire\n\t\t(pts (xy 100 80) (xy 120 80))\n\t\t(uuid \"w1\")\n\t)\n\t(label \"NETA\"\n\t\t(at 110 80.03 0)\n\t\t(uuid \"l1\")\n\t)\n",
        );
        let (tree, wires, labels) = index_for(&sch);

        for (tolerance, expected) in [(0.05, Some("NETA".to_string())), (0.01, None)] {
            let mut graph = graph_at(&tree, &wires, &labels, tolerance);
            assert_eq!(
                graph.net_at(100.0, 80.0),
                expected,
                "tolerance {tolerance} should have given {expected:?}"
            );
        }
    }

    /// A wire *ending* on a sheet pin reaches it, so the net does not stop at
    /// the sheet boundary — the blindness this index was built to remove.
    #[tokio::test]
    async fn a_wire_ending_on_a_sheet_pin_joins_its_net() {
        let sch = schematic(&format!(
            "\t(wire\n\t\t(pts (xy 100 80) (xy 120 80))\n\t\t(uuid \"w1\")\n\t)\n\t(label \"NETA\"\n\t\t(at 100 80 0)\n\t\t(uuid \"l1\")\n\t)\n{}",
            sheet(120.0, 70.0, 120.0, 80.0),
        ));
        let (tree, wires, labels) = index_for(&sch);
        let buses = Vec::new();
        let index = ConnectivityIndex::build(&tree, &wires, &buses, &labels, COINCIDENT_TOLERANCE);

        assert!(index.has_sheet_pin(120.0, 80.0));
        let mut graph = net_graph_for(&tree, &wires, &labels);
        assert_eq!(graph.net_at(120.0, 80.0), Some("NETA".to_string()));
    }

    /// A sheet pin a wire merely passes through is a pin landing mid-wire, and
    /// KiCad connects one of those only through a junction dot (#104). Merging
    /// without the dot would invent a short between the net on the wire and
    /// whatever the sheet pin carries.
    #[tokio::test]
    async fn a_sheet_pin_mid_wire_joins_its_net_only_through_a_junction() {
        for (junction, expected) in [
            ("", None),
            (
                "\t(junction (at 120 80) (diameter 0) (color 0 0 0 0) (uuid \"j1\"))\n",
                Some("NETA".to_string()),
            ),
        ] {
            let sch = schematic(&format!(
                "\t(wire\n\t\t(pts (xy 100 80) (xy 140 80))\n\t\t(uuid \"w1\")\n\t)\n\t(label \"NETA\"\n\t\t(at 100 80 0)\n\t\t(uuid \"l1\")\n\t)\n{junction}{}",
                sheet(110.0, 70.0, 120.0, 80.0),
            ));
            let (tree, wires, labels) = index_for(&sch);
            let buses = Vec::new();
            let index =
                ConnectivityIndex::build(&tree, &wires, &buses, &labels, COINCIDENT_TOLERANCE);

            assert!(index.has_sheet_pin(120.0, 80.0));
            let mut graph = net_graph_for(&tree, &wires, &labels);
            assert_eq!(
                graph.net_at(120.0, 80.0),
                expected,
                "junction present: {}",
                !junction.is_empty()
            );
        }
    }
    fn power_symbol(reference: &str, value: &str, x: f64, y: f64) -> String {
        format!(
            "\t(symbol\n\t\t(lib_id \"power:GND\")\n\t\t(at {x} {y} 0)\n\t\t(unit 1)\n\t\t(uuid \"p1\")\n\t\t(property \"Reference\" \"{reference}\"\n\t\t\t(at {x} {y} 0)\n\t\t)\n\t\t(property \"Value\" \"{value}\"\n\t\t\t(at {x} {y} 0)\n\t\t)\n\t)\n"
        )
    }

    /// The real KiCad fixture, at the graph level: `TP7` reaches the `+3V3`
    /// rail only through the `ALT` label sitting on the second `+3V3` power
    /// symbol's own pin. KiCad nets them together (`+3V3` has five pins), so a
    /// graph that keeps one name per point loses that join — and with it the
    /// alias every classifier reads.
    ///
    /// Provenance and KiCad's own net table: `two_name_nets.README.md`.
    #[tokio::test]
    async fn an_alias_on_a_power_symbol_pin_joins_its_segment() {
        let sch = include_str!("../../tests/fixtures/two_name_nets.kicad_sch");
        let (tree, wires, labels) = index_for(sch);
        let mut graph = net_graph_for(&tree, &wires, &labels);

        // TP7's pin, and U1's VCC pin at the other end of the rail.
        let stub = graph.root_at(30.48, 88.9);
        let rail = graph.root_at(110.49, 72.39);
        assert_eq!(stub, rail, "TP7 joins the rail through the ALT alias");
        assert_eq!(graph.name_of_root(rail), Some("+3V3".to_string()));
        assert!(
            graph.aliases_of_root(rail).contains("ALT"),
            "the alias survives to the classifiers: {:?}",
            graph.aliases_of_root(rail)
        );

        // The same join without an alias: two `+3V3` power symbols on separate
        // stubs are one rail, and C1's pin reaches U1's through it.
        assert_eq!(graph.root_at(59.69, 96.52), rail);

        // And a plain label doing it: `U1.5` and `R1.2` carry `SDA` on segments
        // that share no wire. KiCad nets both (`/SDA` has two pins).
        assert_eq!(graph.root_at(120.65, 77.47), graph.root_at(160.02, 63.5));
    }

    /// A power symbol's net name is synthesised as a pseudo-label sitting on
    /// the symbol's own pin. Index that as a label and every power pin sees a
    /// label at its own position and reports itself attached — so an unwired
    /// GND, one of the commonest real mistakes, becomes invisible.
    #[tokio::test]
    async fn an_unwired_power_symbol_is_still_an_orphan() {
        let sch = format!(
            "(kicad_sch\n\t(version 20260306)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n\t(lib_symbols\n\t\t(symbol \"power:GND\"\n\t\t\t(power)\n\t\t\t(symbol \"GND_0_1\"\n\t\t\t\t(pin power_in line (at 0 0 270) (length 0)\n\t\t\t\t\t(name \"~\") (number \"1\"))\n\t\t\t)\n\t\t)\n\t)\n{}\t(sheet_instances (path \"/\" (page \"1\")))\n)\n",
            power_symbol("#PWR01", "GND", 100.0, 80.0)
        );

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 1, "{orphans}");
        assert_eq!(orphans["orphans"][0]["type"], "unconnected_pin");
        assert_eq!(orphans["orphans"][0]["reference"], "#PWR01");
    }

    /// Values are read from the instance that placed each pin, not looked up by
    /// reference: on a pre-annotation sheet every part is `R?`, and a
    /// reference-keyed map would report one arbitrary value for all of them.
    #[tokio::test]
    async fn unannotated_components_keep_their_own_values() {
        let with_value = |reference: &str, uuid: &str, value: &str, x: f64| {
            symbol(reference, uuid, x, 80.0).replace(
                "(property \"Reference\"",
                &format!("(property \"Value\" \"{value}\"\n\t\t\t(at {x} 80 0)\n\t\t)\n\t\t(property \"Reference\""),
            )
        };
        let sch = schematic(&format!(
            "{}{}",
            with_value("R?", "r1", "1k", 100.0),
            with_value("R?", "r2", "10k", 120.0),
        ));

        let body = call("validate_component_connections", &sch, json!({})).await;
        let mut values: Vec<&str> = body["unconnected_pins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pin| pin["value"].as_str().unwrap())
            .collect();
        values.sort_unstable();
        assert_eq!(values, ["10k", "1k"], "{body}");
    }

    /// The power-symbol trap again, one layer down. A pseudo-label is kept out
    /// of the index's label points, but the *graph* still holds it — so a
    /// reachability fallback answered "connected" for a power symbol attached
    /// to nothing, disagreeing with `find_orphan_items` on the same sheet.
    ///
    /// There is no such fallback now: every point the graph can name is a wire
    /// endpoint, label, junction or sheet pin, and `attaches_pin` already
    /// covers all four at tolerance rather than at exact `pt_key` equality.
    #[tokio::test]
    async fn an_unwired_power_symbol_is_unconnected_for_every_tool() {
        let sch = format!(
            "(kicad_sch\n\t(version 20260306)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n\t(lib_symbols\n\t\t(symbol \"power:GND\"\n\t\t\t(power)\n\t\t\t(symbol \"GND_0_1\"\n\t\t\t\t(pin power_in line (at 0 0 270) (length 0)\n\t\t\t\t\t(name \"~\") (number \"1\"))\n\t\t\t)\n\t\t)\n\t)\n{}\t(sheet_instances (path \"/\" (page \"1\")))\n)\n",
            power_symbol("#PWR01", "GND", 100.0, 80.0)
        );

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 1, "{orphans}");
        assert_eq!(orphans["orphans"][0]["reference"], "#PWR01");

        let components = call("validate_component_connections", &sch, json!({})).await;
        assert_eq!(components["unconnected_count"], 1, "{components}");
        assert_eq!(components["unconnected_pins"][0]["reference"], "#PWR01");
    }

    /// A power symbol wired to something is connected for both — the agreement
    /// has to hold in the direction that reports no fault, too.
    #[tokio::test]
    async fn a_wired_power_symbol_is_connected_for_every_tool() {
        let sch = format!(
            "(kicad_sch\n\t(version 20260306)\n\t(generator \"eeschema\")\n\t(uuid \"root\")\n\t(lib_symbols\n\t\t(symbol \"power:GND\"\n\t\t\t(power)\n\t\t\t(symbol \"GND_0_1\"\n\t\t\t\t(pin power_in line (at 0 0 270) (length 0)\n\t\t\t\t\t(name \"~\") (number \"1\"))\n\t\t\t)\n\t\t)\n\t\t(symbol \"Test:P1\"\n\t\t\t(symbol \"P1_1_1\"\n\t\t\t\t(pin passive line (at 0 0 0) (length 2.54)\n\t\t\t\t\t(name \"~\") (number \"1\"))\n\t\t\t)\n\t\t)\n\t)\n\t(wire\n\t\t(pts (xy 100 80) (xy 120 80))\n\t\t(uuid \"w1\")\n\t)\n{}{}\t(sheet_instances (path \"/\" (page \"1\")))\n)\n",
            power_symbol("#PWR01", "GND", 100.0, 80.0),
            symbol("U1", "u1", 120.0, 80.0),
        );

        let orphans = call("find_orphan_items", &sch, json!({})).await;
        assert_eq!(orphans["orphan_count"], 0, "{orphans}");

        let components = call("validate_component_connections", &sch, json!({})).await;
        assert_eq!(components["unconnected_count"], 0, "{components}");
    }
}
