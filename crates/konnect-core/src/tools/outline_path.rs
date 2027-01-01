//! A board outline as one closed contour of lines and arcs (#37): what may be
//! written, and when two outlines are the same. No I/O. The limits and the KiCad
//! behaviour behind them: `docs/plans/issue-37-board-outline.md`.

use std::collections::HashMap;

use konnect_sexp::geometry::{arc_bbox, arc_parameters, flatten_arc};

use super::KICAD_BOARD_MAX_MM;

const NM_PER_MM: f64 = 1_000_000.0;
/// Within this distance KiCad joins the ends of outline items.
const MIN_GAP_MM: f64 = 0.01;
/// The smallest angle between two edges at their corner.
const MIN_CORNER_DEGREES: f64 = 1.0;
/// Away from their corner, neighbouring edges are too close only when they also
/// look closer than this from the corner.
const MIN_NEIGHBOUR_DEGREES: f64 = 0.5;
/// A crossing this near a shared corner is the corner itself after rounding.
const SAME_CORNER_MM: f64 = 0.000_01;
/// KiCad moves the middle point of an arc by up to 121 nm when it saves a board.
const SAME_MIDDLE_NM: f64 = 1_000.0;
/// Bounds the time of the distance check.
const MAX_CHORDS: usize = 50_000;

/// A point in whole nanometres, KiCad's own unit.
pub(super) type Vertex = (i64, i64);
/// A point in millimetres.
type Point = (f64, f64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edge {
    Line {
        start: Vertex,
        end: Vertex,
    },
    /// `mid` is the true middle of the arc, see [`Edge::arc`].
    Arc {
        start: Vertex,
        mid: Vertex,
        end: Vertex,
    },
}

/// One corner of a requested outline, with the edge that leaves it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Corner {
    pub(super) at: Vertex,
    /// A point on the arc to the next corner; `None` for a straight edge.
    pub(super) arc_through: Option<Vertex>,
}

/// A closed contour that KiCad accepts as a board outline.
#[derive(Debug, Clone)]
pub(super) struct Outline {
    edges: Vec<Edge>,
}

pub(super) fn to_nm(mm: f64) -> i64 {
    (mm * NM_PER_MM).round() as i64
}

pub(super) fn to_mm(nm: i64) -> f64 {
    nm as f64 / NM_PER_MM
}

fn point(vertex: Vertex) -> Point {
    (to_mm(vertex.0), to_mm(vertex.1))
}

fn distance(a: Point, b: Point) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// The angle in degrees between two directions, 0 to 180.
fn angle_between(a: Point, b: Point) -> f64 {
    let cross = a.0 * b.1 - a.1 * b.0;
    let dot = a.0 * b.0 + a.1 * b.1;
    cross.abs().atan2(dot).to_degrees()
}

impl Edge {
    /// The arc from `start` to `end` through any point between them, or `None`
    /// when the three are on one line. KiCad draws an arc on the wrong side when
    /// its middle point is near an end, so the true middle is stored.
    pub(super) fn arc(start: Vertex, through: Vertex, end: Vertex) -> Option<Self> {
        // Relative to the start, where the arithmetic is most exact.
        let local = |at: Vertex| point((at.0 - start.0, at.1 - start.1));
        let (centre, radius, angle, sweep) =
            arc_parameters((0.0, 0.0), local(through), local(end))?;
        let (sin, cos) = (angle + sweep / 2.0).sin_cos();
        let mid = (
            start.0 + to_nm(centre.0 + radius * cos),
            start.1 + to_nm(centre.1 + radius * sin),
        );
        Some(Self::Arc { start, mid, end })
    }

    fn ends(self) -> (Vertex, Vertex) {
        match self {
            Self::Line { start, end } | Self::Arc { start, end, .. } => (start, end),
        }
    }

    fn middle(self) -> Point {
        match self {
            Self::Line { start, end } => {
                let (a, b) = (point(start), point(end));
                ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
            }
            Self::Arc { mid, .. } => point(mid),
        }
    }

    /// Whether both draw the same thing, in either direction.
    fn same_as(self, other: Self) -> bool {
        let middles_match = match (self, other) {
            (Self::Line { .. }, Self::Line { .. }) => true,
            (Self::Arc { mid: a, .. }, Self::Arc { mid: b, .. }) => {
                ((a.0 - b.0) as f64).hypot((a.1 - b.1) as f64) <= SAME_MIDDLE_NM
            }
            _ => false,
        };
        middles_match && undirected(self.ends()) == undirected(other.ends())
    }

    /// The direction in which the edge leaves its start, or its end.
    fn direction_from(self, leaves_start: bool) -> Option<Point> {
        let (start, end) = self.ends();
        let (from, to) = if leaves_start {
            (point(start), point(end))
        } else {
            (point(end), point(start))
        };
        let Self::Arc { mid, .. } = self else {
            return Some((to.0 - from.0, to.1 - from.1));
        };
        let (centre, _, _, sweep) = arc_parameters(from, point(mid), to)?;
        let radial = (from.0 - centre.0, from.1 - centre.1);
        Some(if sweep > 0.0 {
            (-radial.1, radial.0)
        } else {
            (radial.1, -radial.0)
        })
    }

    /// The box around the edge, as `(x_min, y_min, x_max, y_max)` in mm.
    pub(super) fn bounds(self) -> (f64, f64, f64, f64) {
        let (start, end) = self.ends();
        let (a, b) = (point(start), point(end));
        match self {
            Self::Line { .. } => (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
            Self::Arc { mid, .. } => arc_bbox(a, point(mid), b),
        }
    }

    /// What is wrong with this edge alone.
    fn defect(self) -> Option<String> {
        let (start, end) = self.ends();
        if distance(point(start), point(end)) < MIN_GAP_MM {
            return Some(format!("is shorter than {MIN_GAP_MM} mm"));
        }
        if let Self::Arc { mid, .. } = self {
            let limit = KICAD_BOARD_MAX_MM;
            let drawable = arc_parameters(point(start), point(mid), point(end)).is_some_and(
                |(centre, radius, ..)| {
                    radius <= limit && centre.0.abs() <= limit && centre.1.abs() <= limit
                },
            );
            if !drawable {
                return Some(format!(
                    "is an arc too flat for KiCad, which needs the centre within ±{limit} mm and \
                     a radius up to {limit} mm; use a straight edge"
                ));
            }
        }
        let (x_min, y_min, x_max, y_max) = self.bounds();
        let inside = [x_min, y_min, x_max, y_max]
            .iter()
            .all(|mm| mm.abs() <= KICAD_BOARD_MAX_MM);
        (!inside)
            .then(|| format!("leaves KiCad's board coordinate range of ±{KICAD_BOARD_MAX_MM} mm"))
    }
}

fn undirected((a, b): (Vertex, Vertex)) -> (Vertex, Vertex) {
    (a.min(b), a.max(b))
}

/// An edge relative to one of its corners, which is then at the origin.
enum Local {
    Line {
        to: Point,
    },
    Arc {
        centre: Point,
        start_angle: f64,
        sweep: f64,
    },
}

impl Local {
    fn of(edge: Edge, corner: Vertex) -> Option<Self> {
        let local = |at: Vertex| point((at.0 - corner.0, at.1 - corner.1));
        Some(match edge {
            Edge::Line { start, end } => Self::Line {
                to: local(if start == corner { end } else { start }),
            },
            Edge::Arc { start, mid, end } => {
                let (centre, _, start_angle, sweep) =
                    arc_parameters(local(start), local(mid), local(end))?;
                Self::Arc {
                    centre,
                    start_angle,
                    sweep,
                }
            }
        })
    }

    /// Whether `at`, a point of the whole line or circle, is on the edge.
    fn holds(&self, at: Point) -> bool {
        match *self {
            Self::Line { to } => {
                let along = at.0 * to.0 + at.1 * to.1;
                along > 0.0 && along < to.0 * to.0 + to.1 * to.1
            }
            Self::Arc {
                centre,
                start_angle,
                sweep,
            } => {
                let angle = (at.1 - centre.1).atan2(at.0 - centre.0);
                let turned = (angle - start_angle) * sweep.signum();
                turned.rem_euclid(std::f64::consts::TAU) < sweep.abs()
            }
        }
    }
}

/// Where two lines or circles through the origin meet again, if they do.
fn second_crossing(one: &Local, other: &Local) -> Option<Point> {
    match (one, other) {
        (Local::Line { .. }, Local::Line { .. }) => None,
        (Local::Line { to }, Local::Arc { centre, .. })
        | (Local::Arc { centre, .. }, Local::Line { to }) => {
            let length = to.0 * to.0 + to.1 * to.1;
            let part = 2.0 * (centre.0 * to.0 + centre.1 * to.1) / length;
            Some((part * to.0, part * to.1))
        }
        (Local::Arc { centre: a, .. }, Local::Arc { centre: b, .. }) => {
            // The origin mirrored at the line through both centres.
            let along = (b.0 - a.0, b.1 - a.1);
            let length = along.0 * along.0 + along.1 * along.1;
            let part = -(a.0 * along.0 + a.1 * along.1) / length;
            (length > 0.0).then_some((2.0 * (a.0 + part * along.0), 2.0 * (a.1 + part * along.1)))
        }
    }
}

/// A straight piece of an edge.
#[derive(Debug, Clone, Copy)]
struct Chord {
    edge: usize,
    a: Point,
    b: Point,
}

impl Chord {
    fn x_min(&self) -> f64 {
        self.a.0.min(self.b.0)
    }

    fn x_max(&self) -> f64 {
        self.a.0.max(self.b.0)
    }

    fn distance_to(&self, at: Point) -> f64 {
        let along = (self.b.0 - self.a.0, self.b.1 - self.a.1);
        let length = along.0 * along.0 + along.1 * along.1;
        let part = if length == 0.0 {
            0.0
        } else {
            ((at.0 - self.a.0) * along.0 + (at.1 - self.a.1) * along.1) / length
        };
        let part = part.clamp(0.0, 1.0);
        // The ends themselves too, so that the distance to one is exactly zero.
        distance(at, (self.a.0 + part * along.0, self.a.1 + part * along.1))
            .min(distance(at, self.a))
            .min(distance(at, self.b))
    }

    fn gap_to(&self, other: &Self) -> f64 {
        let side = |chord: &Self, at: Point| {
            (chord.b.0 - chord.a.0) * (at.1 - chord.a.1)
                - (chord.b.1 - chord.a.1) * (at.0 - chord.a.0)
        };
        if side(self, other.a) * side(self, other.b) < 0.0
            && side(other, self.a) * side(other, self.b) < 0.0
        {
            return 0.0;
        }
        self.distance_to(other.a)
            .min(self.distance_to(other.b))
            .min(other.distance_to(self.a))
            .min(other.distance_to(self.b))
    }
}

impl Outline {
    /// The contour through `corners` in order and back to the first, or what is
    /// wrong with it. The corners are named as the caller gave them.
    pub(super) fn closed(corners: &[Corner]) -> Result<Self, String> {
        let count = corners.len();
        if count < 2 {
            return Err(
                "an outline needs at least 3 corners, or 2 with an arc between them".to_string(),
            );
        }
        let edges = (0..count)
            .map(|i| {
                let (start, end) = (corners[i].at, corners[(i + 1) % count].at);
                let edge = match corners[i].arc_through {
                    None => Edge::Line { start, end },
                    // Coincident ends say nothing about the circle.
                    Some(_) if start == end => Edge::Line { start, end },
                    Some(through) => Edge::arc(start, through, end).ok_or_else(|| {
                        format!(
                            "{} is an arc through a point on one line with its ends; use a \
                             straight edge",
                            edge_name(i, count)
                        )
                    })?,
                };
                match edge.defect() {
                    Some(defect) => Err(format!("{} {defect}", edge_name(i, count))),
                    None => Ok(edge),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let outline = Self { edges };
        let chords = outline.chords()?;
        outline.check_corners()?;
        outline.check_crossings_of_neighbours()?;
        outline.check_gaps(chords)?;
        Ok(outline)
    }

    pub(super) fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Whether `edges` are this outline, in any order and direction.
    pub(super) fn has_exactly(&self, edges: &[Edge]) -> bool {
        let mut wanted: HashMap<_, Vec<Edge>> = HashMap::new();
        for edge in &self.edges {
            wanted
                .entry(undirected(edge.ends()))
                .or_default()
                .push(*edge);
        }
        edges.len() == self.edges.len()
            && edges.iter().all(|edge| {
                let Some(candidates) = wanted.get_mut(&undirected(edge.ends())) else {
                    return false;
                };
                let found = candidates.iter().position(|wanted| wanted.same_as(*edge));
                found.map(|at| candidates.swap_remove(at)).is_some()
            })
    }

    fn check_corners(&self) -> Result<(), String> {
        let count = self.edges.len();
        for i in 0..count {
            let previous = (i + count - 1) % count;
            let angle = self.edges[previous]
                .direction_from(false)
                .zip(self.edges[i].direction_from(true))
                .map(|(back, on)| angle_between(back, on));
            if angle.is_none_or(|angle| angle < MIN_CORNER_DEGREES) {
                return Err(format!(
                    "the two edges at points[{i}] turn back on each other (less than \
                     {MIN_CORNER_DEGREES} degree apart)"
                ));
            }
        }
        Ok(())
    }

    /// Neighbours are checked on their exact curves, since an arc can cross the
    /// other edge within the first of its chords.
    fn check_crossings_of_neighbours(&self) -> Result<(), String> {
        let count = self.edges.len();
        for next in 0..count {
            let previous = (next + count - 1) % count;
            let (before, after) = (self.edges[previous], self.edges[next]);
            let corner = after.ends().0;
            let other_corner = (count == 2).then(|| after.ends().1);
            let crossing = Local::of(before, corner)
                .zip(Local::of(after, corner))
                .and_then(|(one, other)| {
                    second_crossing(&one, &other).filter(|at| one.holds(*at) && other.holds(*at))
                })
                .filter(|at| {
                    [Some(corner), other_corner]
                        .into_iter()
                        .flatten()
                        .map(|shared| point((shared.0 - corner.0, shared.1 - corner.1)))
                        .all(|shared| distance(*at, shared) > SAME_CORNER_MM)
                });
            if crossing.is_some() {
                return Err(too_close_to_each_other(previous, next, count));
            }
        }
        if let [one, other] = self.edges[..] {
            if distance(one.middle(), other.middle()) < MIN_GAP_MM {
                return Err(too_close_to_each_other(0, 1, count));
            }
        }
        Ok(())
    }

    fn check_gaps(&self, mut chords: Vec<Chord>) -> Result<(), String> {
        chords.sort_by(|a, b| a.x_min().total_cmp(&b.x_min()));
        for (index, chord) in chords.iter().enumerate() {
            let reach = chord.x_max() + MIN_GAP_MM;
            let (low, high) = (
                chord.a.1.min(chord.b.1) - MIN_GAP_MM,
                chord.a.1.max(chord.b.1) + MIN_GAP_MM,
            );
            let clash = chords[index + 1..]
                .iter()
                .take_while(|other| other.x_min() <= reach)
                .filter(|other| other.edge != chord.edge)
                .filter(|other| other.a.1.max(other.b.1) >= low && other.a.1.min(other.b.1) <= high)
                .find(|other| self.too_close(chord, other));
            if let Some(other) = clash {
                return Err(too_close_to_each_other(
                    chord.edge,
                    other.edge,
                    self.edges.len(),
                ));
            }
        }
        Ok(())
    }

    /// Every edge as straight pieces; an arc is at most 0.001 mm away from them.
    fn chords(&self) -> Result<Vec<Chord>, String> {
        let mut chords = Vec::new();
        for (edge, shape) in self.edges.iter().enumerate() {
            let (start, end) = shape.ends();
            let points = match *shape {
                Edge::Line { .. } => Some(vec![point(start), point(end)]),
                Edge::Arc { mid, .. } => flatten_arc(point(start), point(mid), point(end)),
            };
            let pieces = points.iter().flat_map(|points| points.windows(2));
            chords.extend(pieces.map(|pair| Chord {
                edge,
                a: pair[0],
                b: pair[1],
            }));
            if points.is_none() || chords.len() > MAX_CHORDS {
                return Err(format!(
                    "the arcs up to {} have too much detail to check; use fewer or smaller arcs",
                    edge_name(edge, self.edges.len())
                ));
            }
        }
        Ok(chords)
    }

    fn too_close(&self, one: &Chord, other: &Chord) -> bool {
        let gap = one.gap_to(other);
        if gap >= MIN_GAP_MM {
            return false;
        }
        let allowed = MIN_NEIGHBOUR_DEGREES.to_radians().tan();
        // How far from their corner the two pieces are; at the corner itself
        // `check_corners` decides.
        self.shared_corners(one.edge, other.edge)
            .map(|corner| one.distance_to(corner).max(other.distance_to(corner)))
            .reduce(f64::min)
            .is_none_or(|away| away > 0.0 && gap < away * allowed)
    }

    fn shared_corners(&self, one: usize, other: usize) -> impl Iterator<Item = Point> {
        let count = self.edges.len();
        let end_of = |edge: usize| point(self.edges[edge].ends().1);
        [
            ((one + 1) % count == other).then(|| end_of(one)),
            ((other + 1) % count == one).then(|| end_of(other)),
        ]
        .into_iter()
        .flatten()
    }
}

fn too_close_to_each_other(one: usize, other: usize, count: usize) -> String {
    format!(
        "{} and {} cross or come closer than {MIN_GAP_MM} mm",
        edge_name(one.min(other), count),
        edge_name(one.max(other), count)
    )
}

fn edge_name(edge: usize, count: usize) -> String {
    format!(
        "the edge from points[{edge}] to points[{}]",
        (edge + 1) % count
    )
}
