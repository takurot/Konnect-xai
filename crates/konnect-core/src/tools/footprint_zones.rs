//! Zones inside a footprint on a saved board. KiCad stores the position of
//! every other footprint child relative to the footprint, but reads a zone's
//! vertices as board positions, in every format from KiCad 6 to KiCad 10
//! (measured with `kicad-cli pcb drc` 10.0.8; `docs/plans/issue-30-library-authoring.md`).

use anyhow::Context;
use konnect_sexp::geometry::{board_to_footprint_local, fmt_mm, transform_pad};
use konnect_sexp::writer::{
    apply_edits, find_block_starts, find_direct_child_blocks, find_direct_child_blocks_at, SexpEdit,
};

/// Where a footprint is, in mm and degrees.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Anchor {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) rotation: f64,
}

/// Where a library file holds its footprint.
pub(super) const LIBRARY_ORIGIN: Anchor = Anchor {
    x: 0.0,
    y: 0.0,
    rotation: 0.0,
};

/// `footprint` with its zones carried from one anchor to the other. Only the
/// coordinates change.
pub(super) fn carry_zones(footprint: &str, from: Anchor, to: Anchor) -> anyhow::Result<String> {
    if from == to {
        return Ok(footprint.to_string());
    }
    let mut edits = Vec::new();
    for (start, end) in find_direct_child_blocks(footprint, "footprint") {
        let block = &footprint[start..end];
        if konnect_sexp::parse_sexp(block)?.head() != Some("zone") {
            continue;
        }
        for (point, point_end) in zone_points(block)? {
            let moved = carry_point(&block[point..point_end], from, to)
                .context("a footprint zone cannot be moved with its footprint")?;
            edits.push(SexpEdit::replace(start + point, start + point_end, moved));
        }
    }
    Ok(apply_edits(footprint.to_string(), edits))
}

/// Where each point of a zone's outlines is in `zone`.
fn zone_points(zone: &str) -> anyhow::Result<Vec<(usize, usize)>> {
    let mut points = Vec::new();
    for pts in find_block_starts(zone, "pts") {
        for (start, end) in find_direct_child_blocks_at(zone, pts) {
            match konnect_sexp::parse_sexp(&zone[start..end])?.head() {
                Some("xy") => points.push((start, end)),
                Some("arc") => points.extend(find_direct_child_blocks_at(zone, start)),
                other => anyhow::bail!("a footprint zone has an unknown outline item {other:?}"),
            }
        }
    }
    Ok(points)
}

fn carry_point(point: &str, from: Anchor, to: Anchor) -> anyhow::Result<String> {
    let node = konnect_sexp::parse_sexp(point)?;
    let head = node.head().context("an outline point has no keyword")?;
    let coordinate = |index| {
        let value = node.get_f64(index).filter(|value: &f64| value.is_finite());
        value.with_context(|| format!("{point} is not a point"))
    };
    let (x, y) = board_to_footprint_local(
        coordinate(1)?,
        coordinate(2)?,
        from.x,
        from.y,
        from.rotation,
    );
    let (x, y) = transform_pad(x, y, to.x, to.y, to.rotation);
    anyhow::ensure!(
        x.abs() <= super::KICAD_BOARD_MAX_MM && y.abs() <= super::KICAD_BOARD_MAX_MM,
        "its corner would be at ({}, {}), outside KiCad's ±{} mm board range",
        fmt_mm(x),
        fmt_mm(y),
        super::KICAD_BOARD_MAX_MM
    );
    Ok(format!("({head} {} {})", fmt_mm(x), fmt_mm(y)))
}
