//! The shape of an edited pad: its token, corner radius and chamfer.

use super::{
    editable_child, held_spec, invalid_library_argument, item, pad_children, replace_item,
    set_pad_child, PadPatch,
};
use crate::mcp::protocol::CallToolResult;
use crate::tools::pad_spec::ratio_clause;

/// Children a shape change removes because they only mean something for
/// another shape.
const SHAPE_SPECIFIC_CHILDREN: &[&str] = &[
    "roundrect_rratio",
    "chamfer_ratio",
    "chamfer",
    "rect_delta",
    "options",
    "primitives",
];

const DEFAULT_ROUNDRECT_RATIO: f64 = 0.25;
/// A chamfered pad's corners are square unless the call rounds them. KiCad
/// reads an absent ratio as 0.25, so the zero is written.
const DEFAULT_CHAMFERED_RATIO: f64 = 0.0;

impl PadPatch {
    pub(super) fn refuse_corners_on_another_shape(&self) -> Result<(), CallToolResult> {
        let Some(shape) = self.shape.filter(|shape| *shape != "chamfered_rect") else {
            return Ok(());
        };
        if self.chamfer.is_some() {
            return Err(invalid_library_argument(
                "chamfer",
                format!("a {shape} pad has no chamfer; use shape chamfered_rect"),
            ));
        }
        if self.round_ratio.is_some() && shape != "roundrect" {
            return Err(invalid_library_argument(
                "roundrect_rratio",
                format!("a {shape} pad has no corner ratio, and KiCad drops it"),
            ));
        }
        Ok(())
    }

    /// Set the chamfer and corner radius of a pad that already has its shape.
    pub(super) fn set_corners(&self, mut pad: String) -> Result<String, CallToolResult> {
        let chamfering = self.shape == Some("chamfered_rect");
        if self.chamfer.is_some() && !chamfering && !is_chamfered(&pad) {
            return Err(invalid_library_argument(
                "chamfer",
                "the pad is not chamfered; pass shape: \"chamfered_rect\" as well",
            ));
        }
        if chamfering && self.chamfer.is_none() && !is_chamfered(&pad) {
            return Err(invalid_library_argument(
                "chamfer",
                "the pad has no chamfer yet, so shape chamfered_rect needs {ratio, corners}",
            ));
        }
        if self.round_ratio.is_some() && !is_rounded(&pad) {
            return Err(invalid_library_argument(
                "roundrect_rratio",
                "the pad has no corner ratio; pass shape: \"roundrect\" as well",
            ));
        }
        if (self.chamfer.is_some() || self.round_ratio.is_some())
            && item(&pad, 3) == Some("chamfered_rect")
        {
            // KiCad refuses a footprint with this token.
            pad = replace_item(&pad, 3, "roundrect").unwrap_or(pad);
        }
        let held = held_spec(&pad);
        let (held_ratio, held_chamfer) = held
            .as_ref()
            .map_or((None, None), |spec| spec.shape.corner_cuts());
        if let Some(ratio) = self.round_ratio.filter(|ratio| held_ratio != Some(*ratio)) {
            let clause = ratio_clause("roundrect_rratio", ratio);
            pad = set_pad_child(&pad, "roundrect_rratio", Some(&clause), "roundrect_rratio")?;
        }
        if let Some(chamfer) = self
            .chamfer
            .as_ref()
            .filter(|chamfer| held_chamfer != Some(*chamfer))
        {
            let ratio = chamfer
                .ratio
                .map(|ratio| ratio_clause("chamfer_ratio", ratio));
            pad = set_pad_child(&pad, "chamfer_ratio", ratio.as_deref(), "chamfer")?;
            let corners = chamfer.corners_clause();
            pad = set_pad_child(&pad, "chamfer", Some(&corners), "chamfer")?;
        }
        Ok(pad)
    }
}

fn is_rounded(pad_block: &str) -> bool {
    matches!(item(pad_block, 3), Some("roundrect" | "chamfered_rect"))
}

/// Whether the pad has a cut corner: KiCad also keeps `(chamfer)` with no
/// corner and a `(chamfer_ratio 0)`.
fn is_chamfered(pad_block: &str) -> bool {
    let children = pad_children(pad_block);
    let child = |wanted: &str| {
        let found = children.iter().find(|(_, head)| *head == wanted);
        found.map(|&((start, end), _)| &pad_block[start..end])
    };
    is_rounded(pad_block)
        && child("chamfer").is_some_and(|corners| item(corners, 1).is_some())
        && !child("chamfer_ratio").is_some_and(is_zero)
}

fn is_zero(ratio_clause: &str) -> bool {
    item(ratio_clause, 1).and_then(|ratio| ratio.parse::<f64>().ok()) == Some(0.0)
}

/// Give the pad the shape the tools call `shape`, removing what only another
/// shape has. A rounded pad keeps its corner ratio, except that one chamfered
/// with square corners gets the default when it becomes a roundrect.
pub(super) fn set_pad_shape(pad_block: &str, shape: &str) -> Result<String, CallToolResult> {
    let (token, default_ratio) = match shape {
        "chamfered_rect" => ("roundrect", Some(DEFAULT_CHAMFERED_RATIO)),
        "roundrect" => ("roundrect", Some(DEFAULT_ROUNDRECT_RATIO)),
        other => (other, None),
    };
    let chamfering = shape == "chamfered_rect";
    let keep_ratio = match shape {
        "chamfered_rect" => is_rounded(pad_block),
        "roundrect" => editable_child(pad_block, "roundrect_rratio", "shape")?
            .is_some_and(|clause| !(is_chamfered(pad_block) && is_zero(clause))),
        _ => false,
    };
    let mut pad = replace_item(pad_block, 3, token)
        .ok_or_else(|| invalid_library_argument("shape", "could not locate the pad shape token"))?;
    for head in SHAPE_SPECIFIC_CHILDREN {
        let keep = match *head {
            "roundrect_rratio" => keep_ratio,
            "chamfer_ratio" | "chamfer" => chamfering && keep_ratio,
            _ => false,
        };
        if !keep {
            pad = set_pad_child(&pad, head, None, "shape")?;
        }
    }
    if let Some(ratio) = default_ratio.filter(|_| !keep_ratio) {
        let clause = ratio_clause("roundrect_rratio", ratio);
        pad = set_pad_child(&pad, "roundrect_rratio", Some(&clause), "shape")?;
    }
    Ok(pad)
}
