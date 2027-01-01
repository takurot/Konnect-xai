//! #37: which outlines may be written. See `docs/plans/issue-37-board-outline.md`.

use super::outline_path::{Corner, Edge, Outline, Vertex};
use std::time::{Duration, Instant};

fn nm(mm: f64) -> i64 {
    (mm * 1e6).round() as i64
}

fn at(x: f64, y: f64) -> Corner {
    Corner {
        at: (nm(x), nm(y)),
        arc_through: None,
    }
}

fn arc(x: f64, y: f64, through: (f64, f64)) -> Corner {
    Corner {
        arc_through: Some((nm(through.0), nm(through.1))),
        ..at(x, y)
    }
}

/// The point at `degrees` on a circle.
fn on(centre: (f64, f64), radius: f64, degrees: f64) -> (f64, f64) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (centre.0 + radius * cos, centre.1 + radius * sin)
}

#[track_caller]
fn refused(corners: &[Corner], reason: &str) {
    let error = Outline::closed(corners).expect_err("refused");
    assert!(error.contains(reason), "{error}");
}

#[track_caller]
fn accepted(corners: &[Corner]) -> Outline {
    Outline::closed(corners).unwrap_or_else(|reason| panic!("{reason}"))
}

fn l_shape() -> Vec<Corner> {
    vec![
        at(0.0, 0.0),
        at(30.0, 0.0),
        at(30.0, 10.0),
        at(10.0, 10.0),
        at(10.0, 30.0),
        at(0.0, 30.0),
    ]
}

/// A card: two round corners, and an edge connector tab between two notches, the
/// second of them with a round end.
fn card() -> Vec<Corner> {
    vec![
        arc(0.0, 2.0, on((2.0, 2.0), 2.0, 225.0)),
        at(2.0, 0.0),
        arc(58.0, 0.0, on((58.0, 2.0), 2.0, 315.0)),
        at(60.0, 2.0),
        at(60.0, 40.0),
        at(50.0, 40.0),
        at(50.0, 48.0),
        at(31.9, 48.0),
        arc(31.9, 41.0, (30.95, 40.05)),
        at(30.0, 41.0),
        at(30.0, 48.0),
        at(20.0, 48.0),
        at(20.0, 40.0),
        at(0.0, 40.0),
    ]
}

#[test]
fn shapes_that_a_board_can_have_are_accepted() {
    assert_eq!(accepted(&l_shape()).edges().len(), 6);
    assert_eq!(accepted(&card()).edges().len(), 14);
    // A circle of two arcs, and a D.
    accepted(&[arc(0.0, 0.0, (5.0, -5.0)), arc(10.0, 0.0, (5.0, 5.0))]);
    accepted(&[at(0.0, 0.0), arc(10.0, 0.0, (5.0, 5.0))]);
    // A corner on a straight side.
    accepted(&[at(0.0, 0.0), at(5.0, 0.0), at(10.0, 0.0), at(5.0, 9.0)]);
    let counterclockwise: Vec<Corner> = l_shape().into_iter().rev().collect();
    accepted(&counterclockwise);
}

#[test]
fn too_few_corners_enclose_nothing() {
    refused(&[], "at least");
    refused(&[arc(0.0, 0.0, (5.0, 5.0))], "at least");
    refused(&[at(0.0, 0.0), at(5.0, 0.0)], "points[");
    refused(&[at(0.0, 0.0), at(5.0, 0.0), at(9.0, 0.0)], "points[");
    // Out and back along one arc.
    refused(
        &[arc(0.0, 0.0, (5.0, 5.0)), arc(10.0, 0.0, (5.0, 5.0))],
        "points[",
    );
}

#[test]
fn edges_that_cross_or_touch_are_refused() {
    let bow = [at(0.0, 0.0), at(10.0, 10.0), at(10.0, 0.0), at(0.0, 10.0)];
    refused(&bow, "points[0] to points[1]");
    // A corner that lies on another side.
    let touching = [
        at(0.0, 0.0),
        at(10.0, 0.0),
        at(10.0, 10.0),
        at(5.0, 0.0),
        at(0.0, 10.0),
    ];
    refused(&touching, "points[");
    // An arc that bulges out through the opposite side.
    let bulge = |depth| {
        [
            at(0.0, 0.0),
            at(20.0, 0.0),
            at(20.0, 5.0),
            arc(15.0, 5.0, (10.0, depth)),
            at(5.0, 5.0),
            at(0.0, 5.0),
        ]
    };
    accepted(&bulge(0.2));
    refused(&bulge(-0.2), "points[0] to points[1]");
    // A line that leaves an arc's end and cuts through the same arc.
    let chord = [
        arc(0.0, 0.0, (5.0, -5.0)),
        at(10.0, 0.0),
        at(0.0, -4.0),
        at(-5.0, 0.0),
    ];
    refused(&chord, "points[");
}

#[test]
fn a_gap_needs_a_hundredth_of_a_millimetre() {
    let slit = |gap: f64| {
        [
            at(0.0, 0.0),
            at(10.0, 0.0),
            at(10.0, 10.0),
            at(5.0 + gap, 10.0),
            at(5.0 + gap, 3.0),
            at(5.0, 3.0),
            at(5.0, 10.0),
            at(0.0, 10.0),
        ]
    };
    accepted(&slit(0.0101));
    refused(&slit(0.0099), "0.01 mm");
    let bridge = |gap: f64| {
        [
            at(0.0, 0.0),
            at(10.0, 0.0),
            at(10.0, 5.0),
            arc(8.0, 5.0, (5.0, gap)),
            at(2.0, 5.0),
            at(0.0, 5.0),
        ]
    };
    accepted(&bridge(0.012));
    refused(&bridge(0.008), "0.01 mm");
}

#[test]
fn an_edge_needs_a_hundredth_of_a_millimetre() {
    let short = |length: f64| [at(0.0, 0.0), at(10.0, 0.0), at(10.0, length), at(0.0, 10.0)];
    accepted(&short(0.011));
    refused(&short(0.0099), "points[1] to points[2]");
    refused(&short(0.0), "points[1] to points[2]");
    // The last edge, and an arc that returns to its own start.
    refused(
        &[at(0.0, 0.0), at(5.0, 0.0), at(5.0, 5.0), at(0.0, 0.005)],
        "points[3] to points[0]",
    );
    refused(
        &[arc(0.0, 0.0, (5.0, 5.0)), at(0.0, 0.0), at(5.0, 0.0)],
        "points[0] to points[1]",
    );
}

/// KiCad draws an arc that turns back along the edge before it across that edge.
#[test]
fn edges_may_not_turn_back_on_each_other() {
    let spike = |degrees: f64| {
        let tip = 20.0 * degrees.to_radians().tan();
        [at(0.0, 0.0), at(20.0, 0.0), at(0.0, tip)]
    };
    accepted(&spike(1.1));
    refused(&spike(0.9), "1 degree");

    let hook = |degrees: f64| {
        let start = (-degrees).to_radians();
        let centre = (10.0 - 5.0 * start.cos(), 10.0 - 5.0 * start.sin());
        let (mid, end) = (on(centre, 5.0, -60.0), on(centre, 5.0, -120.0));
        vec![
            at(0.0, -5.0),
            at(10.0, -5.0),
            arc(10.0, 10.0, mid),
            at(end.0, end.1),
            at(0.0, 10.0),
        ]
    };
    accepted(&hook(1.2));
    refused(&hook(0.8), "1 degree");
}

/// In a contour of three edges all are neighbours, so the gap rule has to hold
/// for them too, away from the corner they share.
#[test]
fn neighbours_may_not_meet_again() {
    let two_humps = |gap: f64| {
        [
            at(0.0, 0.0),
            arc(20.0, 0.0, (15.0, 2.0)),
            arc(10.0, gap, (5.0, 2.0)),
        ]
    };
    accepted(&two_humps(0.012));
    refused(&two_humps(0.008), "0.01 mm");
    refused(&two_humps(-0.5), "0.01 mm");
}

/// The crossing lies so near the shared corner that the first straight piece of
/// the arc cuts it off.
#[test]
fn neighbours_may_not_cross_right_after_their_corner() {
    let fourth = |y: f64| [arc(0.0, 0.0, (0.6, 0.2)), at(1.0, 1.0), at(2.0, y)];
    refused(&fourth(0.04), "points[0] to points[1]");
    accepted(&fourth(-0.04));
    // Two arcs: the second circle cuts the first again near the corner.
    let arcs = |degrees: f64| {
        let centre = on((0.0, 0.0), 3.0, 90.0 + degrees);
        [
            arc(0.0, 0.0, (0.6, 0.2)),
            at(1.0, 1.0),
            at(2.0, 3.0),
            arc(
                on(centre, 3.0, -50.0).0,
                on(centre, 3.0, -50.0).1,
                on(centre, 3.0, -70.0),
            ),
        ]
    };
    refused(&arcs(2.0), "points[0] to points[1]");
    accepted(&arcs(-2.0));
    // A line that runs into a fillet is no crossing, also when rounding to whole
    // nanometres moves the arc's middle point to either side.
    let middle = std::f64::consts::FRAC_1_SQRT_2;
    let fillet = |x: f64| [at(-5.0, 0.0), arc(0.0, 0.0, (x, 0.292893)), at(1.0, 1.0)];
    accepted(&fillet(middle + 2e-7));
    accepted(&fillet(middle - 8e-7));
}

#[test]
fn two_edges_need_room_between_them() {
    let lens = |depth: f64| [arc(0.0, 0.0, (0.05, depth)), arc(0.1, 0.0, (0.05, -depth))];
    accepted(&lens(0.0051));
    refused(&lens(0.0049), "0.01 mm");
    refused(&lens(0.0004), "0.01 mm");
}

#[test]
fn arcs_that_kicad_would_change_are_refused() {
    let with_arc = |from: (f64, f64), through: (f64, f64), to: (f64, f64), inner: f64| {
        [
            arc(from.0, from.1, through),
            at(to.0, to.1),
            at(inner, to.1),
            at(inner, from.1),
        ]
    };
    refused(
        &with_arc((0.0, 0.0), (0.0, 5.0), (0.0, 10.0), -5.0),
        "one line",
    );
    // Centre outside the range, then only the radius.
    refused(
        &with_arc((0.0, -50.0), (0.1, 0.0), (0.0, 50.0), -5.0),
        "too flat",
    );
    let wide = |radius: f64| {
        let centre = (200.0 - radius, 0.0);
        let (from, to) = (on(centre, radius, -1.0), on(centre, radius, 1.0));
        with_arc(from, (200.0, 0.0), to, 150.0)
    };
    refused(&wide(2200.0), "too flat");
    accepted(&wide(2100.0));
    // The ends are on the board, the bulge is not.
    refused(
        &with_arc((2100.0, -60.0), (2160.0, 0.0), (2100.0, 60.0), 2000.0),
        "coordinate range",
    );
    accepted(&with_arc(
        (2080.0, -60.0),
        (2140.0, 0.0),
        (2080.0, 60.0),
        2000.0,
    ));
}

/// KiCad mirrors an arc whose middle point is near one of its ends.
#[test]
fn an_arc_keeps_its_true_middle() {
    let outline = accepted(&[
        arc(0.0, 0.0, on((5.0, 0.0), 5.0, 181.0)),
        at(10.0, 0.0),
        at(5.0, 9.0),
    ]);
    let Edge::Arc { start, mid, end } = outline.edges()[0] else {
        panic!("an arc");
    };
    assert_eq!((start, end), ((0, 0), (nm(10.0), 0)));
    assert!((mid.0 - nm(5.0)).abs() < 1000, "{mid:?}");
    assert!((mid.1 - nm(-5.0)).abs() < 1000, "{mid:?}");
    // The long way round.
    let outline = accepted(&[arc(0.0, 0.0, on((3.0, 4.0), 5.0, 100.0)), at(6.0, 0.0)]);
    let Edge::Arc { mid, .. } = outline.edges()[0] else {
        panic!("an arc");
    };
    assert!((mid.0 - nm(3.0)).abs() < 100 && (mid.1 - nm(9.0)).abs() < 100);
}

fn shifted(edge: Edge, by: i64) -> Edge {
    match edge {
        Edge::Arc { start, mid, end } => Edge::Arc {
            start,
            mid: (mid.0 + by, mid.1 - by),
            end,
        },
        line => line,
    }
}

fn reversed(edge: Edge) -> Edge {
    match edge {
        Edge::Line { start, end } => Edge::Line {
            start: end,
            end: start,
        },
        Edge::Arc { start, mid, end } => Edge::Arc {
            start: end,
            mid,
            end: start,
        },
    }
}

#[test]
fn the_same_outline_is_recognised_however_it_is_stored() {
    let outline = accepted(&card());
    let mut stored: Vec<Edge> = outline.edges().iter().map(|&e| reversed(e)).collect();
    stored.rotate_left(5);
    assert!(outline.has_exactly(&stored));
    let moved: Vec<Edge> = stored.iter().map(|&edge| shifted(edge, 121)).collect();
    assert!(outline.has_exactly(&moved));
    let far: Vec<Edge> = stored.iter().map(|&edge| shifted(edge, 2000)).collect();
    assert!(!outline.has_exactly(&far));
    assert!(!outline.has_exactly(&stored[1..]));
    let doubled: Vec<Edge> = stored[1..].iter().chain([&stored[1]]).copied().collect();
    assert!(!outline.has_exactly(&doubled));

    let corner: Vertex = (nm(60.0), nm(40.0));
    let nudged: Vec<Edge> = stored
        .iter()
        .map(|&edge| match edge {
            Edge::Line { start, end } if start == corner => Edge::Line {
                start: (start.0 + 1, start.1),
                end,
            },
            other => other,
        })
        .collect();
    assert!(!outline.has_exactly(&nudged));

    // Both halves of a circle have the same ends.
    let circle = accepted(&[arc(5.0, 0.0, (0.0, 5.0)), arc(5.0, 10.0, (10.0, 5.0))]);
    let halves = circle.edges();
    assert!(circle.has_exactly(&[halves[1], halves[0]]));
    assert!(!circle.has_exactly(&[halves[1], halves[1]]));
}

#[test]
fn a_thousand_arcs_are_checked_quickly() {
    let gear: Vec<Corner> = (0..1000)
        .map(|tooth| {
            let degrees = f64::from(tooth) * 0.36;
            let (x, y) = on((0.0, 0.0), 300.0, degrees);
            arc(x, y, on((0.0, 0.0), 300.8, degrees + 0.18))
        })
        .collect();
    let started = Instant::now();
    assert_eq!(accepted(&gear).edges().len(), 1000);
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn an_outline_with_too_much_arc_detail_is_refused() {
    // Each side is a long, nearly flat arc.
    let sawtooth: Vec<Corner> = (0..100)
        .flat_map(|row| {
            let y = f64::from(row) * 5.0;
            [
                arc(-1000.0, y, (0.0, y + 400.0)),
                arc(1000.0, y, (0.0, y + 410.0)),
            ]
        })
        .collect();
    refused(&sawtooth, "detail");
}
