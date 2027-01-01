//! Footprint zones on a saved board (issue #30, slice P6). KiCad reads their
//! vertices as board positions, unlike every other footprint child.

use super::*;

const ZONES: &str = r#"(footprint "X"
	(layer "F.Cu")
	(property "Reference" "REF**" (at 0 -3 0) (layer "F.Fab"))
	(fp_poly (pts (xy 1 1) (xy 2 1) (xy 2 2)) (layer "F.Fab"))
	(pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu"))
	(zone
		(layer "F.Cu")
		(name "(xy 7 7) \"a\"")
		(hatch full 0.508)
		(keepout (tracks not_allowed))
		(polygon
			(pts
				(xy 4 -1) (xy 8 -1)
				(arc (start 8 -1) (mid 9 0) (end 8 1))
				(xy 4 1)
			)
		)
		(filled_polygon (layer "F.Cu") (pts (xy 5 0) (xy 6 0) (xy 6 1)))
	)
)
"#;

/// Every vertex of every zone, in file order.
fn vertices(footprint: &str) -> Vec<(f64, f64)> {
    fn collect(node: &konnect_sexp::SexpNode, out: &mut Vec<(f64, f64)>) {
        if matches!(node.head(), Some("xy" | "start" | "mid" | "end")) {
            out.push((node.get_f64(1).unwrap(), node.get_f64(2).unwrap()));
        }
        let children = node.children().unwrap_or_default();
        children.iter().for_each(|child| collect(child, out));
    }
    let root = konnect_sexp::parse_sexp(footprint).unwrap();
    let mut out = Vec::new();
    root.find_all("zone")
        .into_iter()
        .for_each(|zone| collect(zone, &mut out));
    out
}

fn place(x: f64, y: f64, rotation: f64) -> Result<String, String> {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("X.kicad_mod");
    std::fs::write(&library, ZONES).unwrap();
    let id = library.to_str().unwrap();
    board_footprint_sexp(id, x, y, rotation, "F.Cu", Some("U1"), None)
}

/// The vertices of `ZONES` on a footprint at (100, 50).
const UNTURNED: [(f64, f64); 9] = [
    (104.0, 49.0),
    (108.0, 49.0),
    (108.0, 49.0),
    (109.0, 50.0),
    (108.0, 51.0),
    (104.0, 51.0),
    (105.0, 50.0),
    (106.0, 50.0),
    (106.0, 51.0),
];
/// The same, turned 90 degrees: KiCad turns counterclockwise, so what was to
/// the right is above.
const TURNED: [(f64, f64); 9] = [
    (99.0, 46.0),
    (99.0, 42.0),
    (99.0, 42.0),
    (100.0, 41.0),
    (101.0, 42.0),
    (101.0, 46.0),
    (100.0, 45.0),
    (100.0, 44.0),
    (101.0, 44.0),
];

#[test]
fn placing_a_footprint_puts_its_zones_where_the_footprint_is() {
    let placed = place(100.0, 50.0, 0.0).unwrap();
    assert_eq!(vertices(&placed), UNTURNED);
    assert_eq!(vertices(&place(100.0, 50.0, 90.0).unwrap()), TURNED);
    // Everything else stays in the footprint's own coordinates.
    assert!(placed.contains("(fp_poly (pts (xy 1 1) (xy 2 1) (xy 2 2))"));
    assert!(placed.contains(r#"(name "(xy 7 7) \"a\"")"#));
    assert_eq!(vertices(&place(0.0, 0.0, 0.0).unwrap()), vertices(ZONES));
}

#[test]
fn moving_and_turning_a_footprint_carries_its_zones() {
    use FootprintPlacementUpdate::{Move, Rotate, Set};
    let start = place(10.0, 20.0, 0.0).unwrap();
    let moved = update_footprint_placement(&start, Move { x: 100.0, y: 50.0 }).unwrap();
    assert_eq!(vertices(&moved), UNTURNED);
    let turned = update_footprint_placement(&moved, Rotate { rotation: 90.0 }).unwrap();
    assert_eq!(vertices(&turned), TURNED);
    let back = Set {
        x: 10.0,
        y: 20.0,
        rotation: 0.0,
    };
    let back = update_footprint_placement(&turned, back).unwrap();
    assert_eq!(vertices(&back), vertices(&start));
    // A move to the same place changes nothing.
    let same = update_footprint_placement(&start, Move { x: 10.0, y: 20.0 }).unwrap();
    assert_eq!(same, start);
}

#[test]
fn a_zone_is_found_whatever_the_space_round_its_keywords() {
    let placed = place(10.0, 20.0, 0.0).unwrap();
    let spaced = placed
        .replacen("(pts\n\t\t\t\t(xy 14", "( pts\n\t\t\t\t( xy 14", 1)
        .replacen("(filled_polygon", "(\nfilled_polygon", 1);
    assert_eq!(spaced.len(), placed.len() + 3);
    let update = FootprintPlacementUpdate::Move { x: 100.0, y: 50.0 };
    let moved = update_footprint_placement(&spaced, update).unwrap();
    assert_eq!(vertices(&moved), UNTURNED);
}

#[test]
fn a_zone_that_cannot_be_carried_is_refused() {
    let reason = place(2145.0, 0.0, 0.0).unwrap_err();
    assert!(reason.contains("zone"), "{reason}");
    let placed = place(10.0, 20.0, 0.0).unwrap();
    for (from, to) in [
        ("(xy 14 19)", "(xy 14)"),
        ("(xy 14 19)", "(xy 14 NaN)"),
        ("(arc ", "(curve "),
        ("(mid ", "(middle "),
        ("(xy 14 19)", "(xy 14 19 (pts (xy 1 2)))"),
    ] {
        let broken = placed.replacen(from, to, 1);
        assert_ne!(broken, placed, "{from}");
        let update = FootprintPlacementUpdate::Move { x: 1.0, y: 1.0 };
        let reason = update_footprint_placement(&broken, update)
            .unwrap_err()
            .to_string();
        assert!(reason.contains("zone"), "{to}: {reason}");
    }
}
