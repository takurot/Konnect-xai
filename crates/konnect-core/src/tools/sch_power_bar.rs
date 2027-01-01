//! The bars of `batch_add_power_symbol`: which pins are a row, the wires that
//! join a row under one power symbol, and what on the sheet keeps them from
//! being drawn (#37 slice B2, `docs/plans/issue-37-power-symbols.md`).

use super::rail::RailPoint;
use super::rail_args::{Spacing, GRID};
use crate::mcp::protocol::CallToolResult;
use crate::tools::analysis_placed_pins_by_reference;
use crate::tools::sch_connectivity::{NetRoot, COINCIDENT_TOLERANCE};
use crate::tools::sch_label_rename_guard::SheetNets;
use crate::tools::sch_route_safety::Segment;
use crate::tools::sch_values::check_schematic_coord;
use konnect_sexp::geometry::round6;
use konnect_sexp::schematic::{
    extract_bus_entries, extract_buses, extract_junctions, extract_labels, extract_no_connects,
    extract_sheet_pins, extract_wires, pin_endpoint, Wire,
};
use konnect_sexp::SexpNode;
use std::collections::BTreeSet;

type Point = (f64, f64);

const FLAG_REASON: &str = "the symbol names no net, so a bar would join the nets of its pins";

/// How a group of points gets its one symbol.
pub(super) enum Layout {
    /// On a pin of the group. A row that gets no bar says why.
    Single { not_joined_reason: Option<String> },
    /// On a bar, with a stub from each pin.
    Bar(Bar),
}

/// The axes of a row of pins that face `outward`, a Y-up quadrant.
#[derive(Clone, Copy)]
struct Axes {
    upright: bool,
    sign: f64,
}

impl Axes {
    fn facing(outward: f64) -> Self {
        let outward = outward as i64;
        Self {
            upright: matches!(outward, 90 | 270),
            // Sheet Y grows downward, so "up" is negative.
            sign: if matches!(outward, 0 | 270) {
                1.0
            } else {
                -1.0
            },
        }
    }

    /// The position along the row.
    fn across(self, (x, y): Point) -> f64 {
        if self.upright {
            x
        } else {
            y
        }
    }

    /// How far out the point is, in the direction the pins face.
    fn depth(self, (x, y): Point) -> f64 {
        self.sign * if self.upright { y } else { x }
    }

    fn point(self, across: f64, depth: f64) -> Point {
        let out = round6(self.sign * depth);
        if self.upright {
            (across, out)
        } else {
            (out, across)
        }
    }
}

/// Sort `points` along the row that the first one faces out of, and points at
/// one position along it by their sheet coordinate.
pub(super) fn sort_across(points: &mut [RailPoint]) {
    let Some(first) = points.first() else { return };
    let axes = Axes::facing(first.outward());
    points.sort_by(|a, b| {
        let (a, b) = (a.at(), b.at());
        axes.across(a)
            .total_cmp(&axes.across(b))
            .then(a.0.total_cmp(&b.0))
            .then(a.1.total_cmp(&b.1))
    });
}

/// The middle of a sorted row, the first of two middles.
pub(super) fn middle<T>(row: &[T]) -> &T {
    &row[(row.len() - 1) / 2]
}

/// Split `points` into rows: pins that face one way, end at one depth, and
/// have no gap wider than `max_gap` between neighbours. Neighbours too close
/// for two stubs to be told apart are not in one row either.
fn rows<'a>(mut points: Vec<RailPoint<'a>>, max_gap: f64) -> Vec<Vec<RailPoint<'a>>> {
    let depth = |point: &RailPoint| Axes::facing(point.outward()).depth(point.at());
    points.sort_by(|a, b| {
        a.outward()
            .total_cmp(&b.outward())
            .then(depth(a).total_cmp(&depth(b)))
    });
    let mut level: Vec<Vec<RailPoint>> = Vec::new();
    for point in points {
        match level.last_mut() {
            Some(row)
                if row[0].outward() == point.outward()
                    && round6(depth(&point) - depth(&row[0])) <= COINCIDENT_TOLERANCE =>
            {
                row.push(point)
            }
            _ => level.push(vec![point]),
        }
    }
    let mut rows: Vec<Vec<RailPoint>> = Vec::new();
    for mut points in level {
        sort_across(&mut points);
        let axes = Axes::facing(points[0].outward());
        let mut last: Option<f64> = None;
        for point in points {
            let across = axes.across(point.at());
            // Rounded, so that 172.72 - 165.1 is 7.62.
            let gap = last.map(|last| round6(across - last));
            last = Some(across);
            match (rows.last_mut(), gap) {
                (Some(row), Some(gap)) if gap > COINCIDENT_TOLERANCE && gap <= max_gap => {
                    row.push(point)
                }
                _ => rows.push(vec![point]),
            }
        }
    }
    rows
}

/// The wires that join a row of pins.
pub(super) struct Bar {
    /// One per pin, from the pin out to the bar.
    stubs: Vec<Segment>,
    line: Segment,
}

impl Bar {
    /// `row` is sorted and has at least two points. Every stub ends exactly
    /// on the bar, so a pin within tolerance of the row still connects. The
    /// bar is measured from a pin on the grid when the row has one.
    fn across(row: &[RailPoint], stub_length: f64) -> Self {
        let axes = Axes::facing(row[0].outward());
        let on_grid = |depth: &f64| (depth / GRID - (depth / GRID).round()).abs() < 1e-6;
        let mut depths = row.iter().map(|point| axes.depth(point.at()));
        let depth = depths
            .find(on_grid)
            .unwrap_or_else(|| axes.depth(row[0].at()))
            + stub_length;
        let stubs: Vec<Segment> = row
            .iter()
            .map(|point| {
                let at = point.at();
                (at, axes.point(axes.across(at), depth))
            })
            .collect();
        let line = (stubs[0].1, stubs[stubs.len() - 1].1);
        Self { stubs, line }
    }

    /// The stubs, then the bar.
    pub(super) fn segments(&self) -> impl Iterator<Item = Segment> + '_ {
        self.stubs.iter().copied().chain([self.line])
    }

    /// Refuse a bar with an end that KiCad would clamp on load.
    pub(super) fn check_range(&self) -> Result<(), CallToolResult> {
        for (from, to) in self.segments() {
            for value in [from.0, from.1, to.0, to.1] {
                check_schematic_coord(value, "pins")?;
            }
        }
        Ok(())
    }

    /// Where the symbol goes: the end of the middle stub.
    pub(super) fn symbol_at(&self) -> Point {
        middle(&self.stubs).1
    }

    /// The stub ends that meet the bar mid-span.
    pub(super) fn inner_ends(&self) -> impl Iterator<Item = Point> + '_ {
        self.stubs[1..self.stubs.len() - 1]
            .iter()
            .map(|stub| stub.1)
    }
}

/// Something a bar must keep clear of. A point has two equal ends.
struct Obstacle {
    name: String,
    segment: Segment,
    /// The net it is on. A bar may touch what is on a net of its own pins.
    root: Option<NetRoot>,
}

/// Everything connectable on the sheet, and the bars planned so far.
struct Obstacles {
    found: Vec<Obstacle>,
    /// The sheet has a bus entry whose ends are not known, so no place is
    /// known to be clear.
    unknown_entry: bool,
}

impl Obstacles {
    fn of(tree: &SexpNode, nets: &mut SheetNets) -> Self {
        let mut all = Self {
            found: Vec::new(),
            unknown_entry: false,
        };
        for label in extract_labels(tree) {
            all.point(format!("label '{}'", label.net), (label.x, label.y), nets);
        }
        for (instance, pins) in analysis_placed_pins_by_reference(tree) {
            for (pin, transform) in pins {
                let name = format!("{} pin {}", instance.reference, pin.number);
                all.point(name, pin_endpoint(&pin, transform), nets);
            }
        }
        for at in extract_sheet_pins(tree) {
            all.point("a sheet pin".to_owned(), at, nets);
        }
        for at in extract_no_connects(tree) {
            all.point("a no-connect".to_owned(), at, nets);
        }
        for wire in extract_wires(tree) {
            let root = nets.root_at(wire.x1, wire.y1);
            let names: Vec<String> = nets.names_of_root(root).into_iter().collect();
            let name = match names.as_slice() {
                [] => "a wire".to_owned(),
                names => format!("a wire of {}", names.join(", ")),
            };
            all.push(name, ends(&wire), Some(root));
        }
        for bus in extract_buses(tree) {
            all.push("a bus".to_owned(), ends(&bus), None);
        }
        for entry in extract_bus_entries(tree) {
            match entry.endpoints() {
                Some(segment) => all.push("a bus entry".to_owned(), segment, None),
                None => all.unknown_entry = true,
            }
        }
        for at in extract_junctions(tree) {
            all.point("a junction".to_owned(), at, nets);
        }
        all
    }

    fn push(&mut self, name: String, segment: Segment, root: Option<NetRoot>) {
        self.found.push(Obstacle {
            name,
            segment,
            root,
        });
    }

    fn point(&mut self, name: String, at: Point, nets: &mut SheetNets) {
        let root = nets.root_at(at.0, at.1);
        self.push(name, (at, at), Some(root));
    }

    /// Why `bar` cannot be drawn: the first obstacle it touches. Touching
    /// something on a net of its `own` pins joins nothing new, but no wire
    /// runs along another, which could not be read.
    fn blocking(&self, bar: &Bar, own: &BTreeSet<NetRoot>) -> Option<String> {
        if self.unknown_entry {
            return Some("the sheet has a bus entry whose ends cannot be read".to_owned());
        }
        self.found.iter().find_map(|obstacle| {
            let is_own = obstacle.root.is_some_and(|root| own.contains(&root));
            let ((x, y), verb) = bar.segments().find_map(|segment| {
                let at = contact(segment, obstacle.segment)?;
                let along = runs_along(segment, obstacle.segment);
                (along || !is_own).then_some((at, if along { "run along" } else { "touch" }))
            })?;
            Some(format!(
                "a bar would {verb} {} at ({}, {})",
                obstacle.name,
                round6(x),
                round6(y)
            ))
        })
    }

    fn add(&mut self, bar: &Bar) {
        for segment in bar.segments() {
            self.push("another bar of this call".to_owned(), segment, None);
        }
    }
}

fn ends(wire: &Wire) -> Segment {
    ((wire.x1, wire.y1), (wire.x2, wire.y2))
}

/// Where `other`, which may run at any angle, comes within tolerance of
/// `planned`, which is horizontal or vertical.
fn contact(planned: Segment, other: Segment) -> Option<Point> {
    let ((px1, py1), (px2, py2)) = planned;
    let ((x1, y1), (x2, y2)) = other;
    let (dx, dy) = (x2 - x1, y2 - y1);
    let (mut from, mut to) = (0.0_f64, 1.0_f64);
    for (start, delta, a, b) in [(x1, dx, px1, px2), (y1, dy, py1, py2)] {
        let low = a.min(b) - COINCIDENT_TOLERANCE;
        let high = a.max(b) + COINCIDENT_TOLERANCE;
        if delta == 0.0 {
            if start < low || start > high {
                return None;
            }
            continue;
        }
        let (enter, leave) = ((low - start) / delta, (high - start) / delta);
        from = from.max(enter.min(leave));
        to = to.min(enter.max(leave));
    }
    if from > to {
        return None;
    }
    let middle = (from + to) / 2.0;
    Some((
        (x1 + middle * dx).clamp(px1.min(px2), px1.max(px2)),
        (y1 + middle * dy).clamp(py1.min(py2), py1.max(py2)),
    ))
}

/// Whether two segments in contact are parallel and share more than a point.
fn runs_along(planned: Segment, other: Segment) -> bool {
    let upright = planned.0 .0 == planned.1 .0;
    let span = |(from, to): Segment| {
        let (along, off) = if upright {
            ((from.1, to.1), to.0 - from.0)
        } else {
            ((from.0, to.0), to.1 - from.1)
        };
        (along.0.min(along.1), along.0.max(along.1), off.abs())
    };
    let (low, high, _) = span(planned);
    let (other_low, other_high, off) = span(other);
    off <= COINCIDENT_TOLERANCE && round6(high.min(other_high) - low.max(other_low)) > 0.0
}

/// Lay out the open points, one list per net that existing wiring joins, in
/// the order the call names them. A net of several points keeps its wiring
/// and gets a symbol. The lone points form rows, and a row gets a bar unless
/// something is in the way or the symbol `names_rail` is false: a bar under a
/// `PWR_FLAG` would join nets that share no name.
pub(super) fn lay_out_points<'a>(
    open: Vec<Vec<RailPoint<'a>>>,
    spacing: &Spacing,
    names_rail: bool,
    tree: &SexpNode,
    nets: &mut SheetNets,
) -> Vec<(Vec<RailPoint<'a>>, Layout)> {
    let (wired, lone): (Vec<_>, Vec<_>) = open.into_iter().partition(|points| points.len() > 1);
    let rows = rows(lone.into_iter().flatten().collect(), spacing.max_gap);
    let mut groups: Vec<(Vec<RailPoint>, bool)> = wired
        .into_iter()
        .map(|points| (points, false))
        .chain(rows.into_iter().map(|row| {
            let is_row = row.len() > 1;
            (row, is_row)
        }))
        .collect();
    groups.sort_by_key(|(points, _)| points.iter().map(RailPoint::first_index).min());

    let single = |not_joined_reason| Layout::Single { not_joined_reason };
    // Read for the first row only, which many calls do not have.
    let mut sheet: Option<Obstacles> = None;
    let mut laid_out = Vec::new();
    for (points, is_row) in groups {
        if !is_row {
            laid_out.push((points, single(None)));
            continue;
        }
        let singles = |points: Vec<RailPoint<'a>>, reason: &str| {
            points
                .into_iter()
                .map(|point| (vec![point], single(Some(reason.to_owned()))))
                .collect::<Vec<_>>()
        };
        if !names_rail {
            laid_out.extend(singles(points, FLAG_REASON));
            continue;
        }
        let bar = Bar::across(&points, spacing.stub_length);
        let own = points
            .iter()
            .map(|point| nets.root_at(point.at().0, point.at().1))
            .collect();
        let obstacles = sheet.get_or_insert_with(|| Obstacles::of(tree, nets));
        match obstacles.blocking(&bar, &own) {
            Some(reason) => laid_out.extend(singles(points, &reason)),
            None => {
                obstacles.add(&bar);
                laid_out.push((points, Layout::Bar(bar)));
            }
        }
    }
    laid_out
}
