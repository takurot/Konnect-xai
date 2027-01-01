//! Zones inside a footprint on a saved board. KiCad stores the position of
//! every other footprint child relative to the footprint, but reads a zone's
//! vertices as board positions, in every format from KiCad 6 to KiCad 10
//! (measured with `kicad-cli pcb drc` 10.0.8; `docs/plans/issue-30-library-authoring.md`).

use anyhow::Context;
use konnect_sexp::geometry::{board_to_footprint_local, fmt_mm, transform_pad};
use konnect_sexp::writer::{
    apply_edits, find_direct_child_blocks, find_direct_child_blocks_at, SexpEdit,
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
    for polygon in named(zone, 0, &["polygon", "filled_polygon"])? {
        for pts in named(zone, polygon, &["pts"])? {
            for (start, end, head) in children(zone, pts)? {
                match head.as_str() {
                    "xy" => points.push((start, end)),
                    "arc" => points.extend(arc_points(zone, start)?),
                    other => {
                        anyhow::bail!("a footprint zone has an unknown outline item '{other}'")
                    }
                }
            }
        }
    }
    Ok(points)
}

fn arc_points(zone: &str, arc: usize) -> anyhow::Result<Vec<(usize, usize)>> {
    let (points, heads): (Vec<_>, Vec<_>) = children(zone, arc)?
        .into_iter()
        .map(|(start, end, head)| ((start, end), head))
        .unzip();
    anyhow::ensure!(
        heads == ["start", "mid", "end"],
        "a footprint zone has an arc without its start, mid and end"
    );
    Ok(points)
}

/// Where the child lists with one of these keywords start.
fn named(source: &str, parent: usize, keywords: &[&str]) -> anyhow::Result<Vec<usize>> {
    let children = children(source, parent)?.into_iter();
    Ok(children
        .filter(|(_, _, head)| keywords.contains(&head.as_str()))
        .map(|(start, _, _)| start)
        .collect())
}

/// The direct child lists of the list at `parent`, each with its keyword.
fn children(source: &str, parent: usize) -> anyhow::Result<Vec<(usize, usize, String)>> {
    find_direct_child_blocks_at(source, parent)
        .into_iter()
        .map(|(start, end)| {
            let node = konnect_sexp::parse_sexp(&source[start..end])?;
            let head = node
                .head()
                .context("a footprint zone has a list without a keyword")?;
            Ok((start, end, head.to_string()))
        })
        .collect()
}

fn carry_point(point: &str, from: Anchor, to: Anchor) -> anyhow::Result<String> {
    let node = konnect_sexp::parse_sexp(point)?;
    let head = node.head().context("an outline point has no keyword")?;
    anyhow::ensure!(
        node.children().is_some_and(|items| items.len() == 3),
        "{point} is not a point"
    );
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
