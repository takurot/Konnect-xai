//! Readers of the modelled pad clauses, each refusing a malformed value on
//! the clause that holds it.

use super::{
    by_token, Chamfer, Drill, Hole, PadAt, PadFabProperty, PadKind, PadRefusal, PadShape,
    PadZoneConnect, CHAMFER_CORNERS, PAD_FAB_PROPERTIES,
};
use konnect_ipc::builders::mm_to_nm;
use konnect_ipc::IpcChamferCorners;
use konnect_sexp::SexpNode;

/// The modelled direct children of one pad, each at most once.
#[derive(Default)]
pub(super) struct Clauses<'a>(Vec<(&'static str, &'a SexpNode)>);

impl<'a> Clauses<'a> {
    pub(super) fn insert(
        &mut self,
        head: &'static str,
        arity: Option<usize>,
        clause: &'a SexpNode,
    ) -> Result<(), PadRefusal> {
        if self.get(head).is_some() {
            return Err(PadRefusal::new(
                head,
                format!("pad has more than one '{head}' clause"),
            ));
        }
        if let Some(arity) = arity.filter(|arity| clause.get(arity + 1).is_some()) {
            return Err(PadRefusal::new(
                head,
                format!("pad {head} takes at most {arity} arguments"),
            ));
        }
        self.0.push((head, clause));
        Ok(())
    }

    pub(super) fn get(&self, head: &str) -> Option<&'a SexpNode> {
        self.0
            .iter()
            .find(|(known, _)| *known == head)
            .map(|(_, clause)| *clause)
    }
}

pub(super) fn finite_number(
    clause: &SexpNode,
    index: usize,
    head: &str,
) -> Result<f64, PadRefusal> {
    clause
        .get_f64(index)
        .filter(|value| value.is_finite())
        .ok_or_else(|| PadRefusal::new(head, format!("pad {head} is invalid")))
}

fn length_nm(
    clause: &SexpNode,
    index: usize,
    head: &str,
    message: &str,
) -> Result<i64, PadRefusal> {
    clause
        .get_f64(index)
        .filter(|value| value.is_finite())
        .and_then(|value| mm_to_nm(value).ok())
        .ok_or_else(|| PadRefusal::new(head, message))
}

pub(super) fn optional_length(clauses: &Clauses, head: &str) -> Result<Option<i64>, PadRefusal> {
    clauses
        .get(head)
        .map(|clause| length_nm(clause, 1, head, &format!("pad {head} is invalid")))
        .transpose()
}

fn ratio(clause: &SexpNode, head: &str) -> Result<f64, PadRefusal> {
    let value = clause
        .get_f64(1)
        .ok_or_else(|| PadRefusal::new(head, format!("pad {head} is invalid")))?;
    if !value.is_finite() || !(0.0..=0.5).contains(&value) {
        return Err(PadRefusal::new(
            head,
            format!("pad {head} must be finite and between 0 and 0.5"),
        ));
    }
    Ok(value)
}

pub(super) fn read_shape(token: &str, clauses: &Clauses) -> Result<PadShape, PadRefusal> {
    let corners = clauses.get("chamfer").map(read_corners).transpose()?;
    let chamfer_ratio = clauses
        .get("chamfer_ratio")
        .map(|clause| ratio(clause, "chamfer_ratio"))
        .transpose()?;
    let round_ratio = clauses
        .get("roundrect_rratio")
        .map(|clause| ratio(clause, "roundrect_rratio"))
        .transpose()?;
    let chamfer = (corners.is_some() || chamfer_ratio.is_some()).then_some(Chamfer {
        ratio: chamfer_ratio,
        corners,
    });
    let shape = match token {
        "roundrect" => {
            return Ok(PadShape::RoundRect {
                round_ratio,
                chamfer,
            })
        }
        "chamfered_rect" => {
            return Ok(PadShape::ChamferedRect {
                round_ratio,
                chamfer: chamfer.unwrap_or(Chamfer {
                    ratio: None,
                    corners: None,
                }),
            })
        }
        "circle" => PadShape::Circle,
        "rect" => PadShape::Rect,
        "oval" => PadShape::Oval,
        "trapezoid" => PadShape::Trapezoid,
        "custom" => PadShape::Custom,
        other => unreachable!("PAD_SHAPES lists '{other}' without a variant"),
    };
    if chamfer.is_some_and(|chamfer| {
        chamfer.ratio.is_some_and(|ratio| ratio != 0.0) || chamfer.corners.is_some()
    }) {
        return Err(PadRefusal::new(
            "shape",
            format!("pad shape '{token}' cannot carry chamfer geometry"),
        ));
    }
    if round_ratio.is_some() {
        return Err(PadRefusal::new(
            "roundrect_rratio",
            format!("pad shape '{token}' cannot carry roundrect_rratio"),
        ));
    }
    Ok(shape)
}

pub(super) fn read_corners(clause: &SexpNode) -> Result<IpcChamferCorners, PadRefusal> {
    let mut corners = IpcChamferCorners::default();
    for corner in clause.children().unwrap_or_default().iter().skip(1) {
        let position = corner
            .as_str()
            .and_then(|token| CHAMFER_CORNERS.iter().position(|known| *known == token))
            .ok_or_else(|| {
                PadRefusal::new("chamfer", "pad chamfer contains an unsupported corner")
            })?;
        let flags = [
            &mut corners.top_left,
            &mut corners.top_right,
            &mut corners.bottom_left,
            &mut corners.bottom_right,
        ];
        if std::mem::replace(flags[position], true) {
            return Err(PadRefusal::new(
                "chamfer",
                format!(
                    "pad chamfer names '{}' more than once",
                    CHAMFER_CORNERS[position]
                ),
            ));
        }
    }
    Ok(corners)
}

pub(super) fn read_at(clause: Option<&SexpNode>) -> Result<PadAt, PadRefusal> {
    let at =
        clause.ok_or_else(|| PadRefusal::new("at", "footprint pad is missing its position"))?;
    let rotation_deg = match at.get(3) {
        None => 0.0,
        Some(_) => finite_number(at, 3, "at")
            .map_err(|_| PadRefusal::new("at", "footprint pad has an invalid rotation"))?,
    };
    Ok(PadAt {
        x_nm: length_nm(at, 1, "at", "footprint pad has an invalid X position")?,
        y_nm: length_nm(at, 2, "at", "footprint pad has an invalid Y position")?,
        rotation_deg,
    })
}

pub(super) fn read_size(clause: Option<&SexpNode>) -> Result<(i64, i64), PadRefusal> {
    let size =
        clause.ok_or_else(|| PadRefusal::new("size", "footprint pad is missing its size"))?;
    let width = length_nm(size, 1, "size", "footprint pad has an invalid width")?;
    let height = length_nm(size, 2, "size", "footprint pad has an invalid height")?;
    if width <= 0 || height <= 0 {
        return Err(PadRefusal::new(
            "size",
            "footprint pad size must be positive after rounding to nm",
        ));
    }
    Ok((width, height))
}

pub(super) fn read_layers(clause: Option<&SexpNode>) -> Result<Vec<String>, PadRefusal> {
    let layers = clause
        .ok_or_else(|| PadRefusal::new("layers", "footprint pad is missing its layer set"))?;
    let names = layers
        .children()
        .unwrap_or_default()
        .iter()
        .skip(1)
        .map(|layer| {
            layer
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    PadRefusal::new("layers", "pad layer set contains a non-name or blank entry")
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if names.is_empty() {
        return Err(PadRefusal::new("layers", "pad layer set is empty"));
    }
    Ok(names)
}

pub(crate) fn read_drill(clause: &SexpNode) -> Result<Drill, PadRefusal> {
    let items = clause.children().unwrap_or_default();
    let mut offset_nm = None;
    let mut numbers = Vec::new();
    let mut oval = false;
    for (index, item) in items.iter().enumerate().skip(1) {
        match (item.head(), item.as_str()) {
            (Some("offset"), _) if item.get(3).is_some() => {
                return Err(PadRefusal::new(
                    "drill",
                    "pad drill offset takes at most 2 arguments",
                ))
            }
            (Some("offset"), _) if offset_nm.is_none() => {
                let offset = (
                    length_nm(item, 1, "drill", "pad drill offset is invalid")?,
                    length_nm(item, 2, "drill", "pad drill offset is invalid")?,
                );
                // The same magnitude on either sign, so a flip stays in range.
                let limit = i32::MAX.unsigned_abs().into();
                if offset.0.unsigned_abs() > limit || offset.1.unsigned_abs() > limit {
                    return Err(PadRefusal::new(
                        "drill",
                        "pad drill offset is outside KiCad's board range",
                    ));
                }
                offset_nm = Some(offset);
            }
            (Some(nested), _) => {
                return Err(PadRefusal::new(
                    "drill",
                    format!("pad drill clause '{nested}' is not supported"),
                ))
            }
            (None, Some("oval")) if index == 1 => oval = true,
            (None, _) => numbers.push(length_nm(clause, index, "drill", "pad drill is invalid")?),
        }
    }
    let hole = match (oval, numbers.as_slice()) {
        (false, [diameter]) | (false, [diameter, _]) if numbers.iter().all(|n| n == diameter) => {
            Some(Hole::Round {
                diameter_nm: *diameter,
            })
        }
        (true, [width]) => Some(Hole::Oval {
            width_nm: *width,
            height_nm: *width,
        }),
        (true, [width, height]) => Some(Hole::Oval {
            width_nm: *width,
            height_nm: *height,
        }),
        (false, []) if offset_nm.is_some() => None,
        _ => return Err(PadRefusal::new("drill", "pad drill is invalid")),
    };
    let positive = match hole {
        None => true,
        Some(Hole::Round { diameter_nm }) => diameter_nm > 0,
        Some(Hole::Oval {
            width_nm,
            height_nm,
        }) => width_nm > 0 && height_nm > 0,
    };
    if !positive {
        return Err(PadRefusal::new(
            "drill",
            "pad drill must be positive after rounding to nm",
        ));
    }
    Ok(Drill { hole, offset_nm })
}

/// The drill KiCad 10.0.8 keeps on a pad of `kind`: an smd or connect pad
/// loses its hole on load, and only such a pad may have an offset alone.
pub(super) fn read_pad_drill(
    clause: &SexpNode,
    kind: PadKind,
) -> Result<Option<Drill>, PadRefusal> {
    let drill = read_drill(clause)?;
    if kind.has_hole() {
        return match drill.hole {
            Some(_) => Ok(Some(drill)),
            None => Err(PadRefusal::new("drill", "pad drill is invalid")),
        };
    }
    Ok(drill.offset_nm.map(|_| Drill {
        hole: None,
        ..drill
    }))
}

pub(super) fn read_fab_property(clause: &SexpNode) -> Result<PadFabProperty, PadRefusal> {
    let token = clause.get(1).and_then(SexpNode::as_str).unwrap_or_default();
    by_token(PAD_FAB_PROPERTIES, token).ok_or_else(|| {
        PadRefusal::new(
            "property",
            format!("pad property '{token}' is not a KiCad fabrication property"),
        )
    })
}

pub(super) fn read_remove_unused_layers(clause: &SexpNode) -> Result<bool, PadRefusal> {
    match clause.get(1).map(SexpNode::as_str) {
        None | Some(Some("yes")) => Ok(true),
        Some(Some("no")) => Ok(false),
        _ => Err(PadRefusal::new(
            "remove_unused_layers",
            "pad remove_unused_layers must be yes or no",
        )),
    }
}

pub(super) fn read_zone_connect(clause: &SexpNode) -> Result<PadZoneConnect, PadRefusal> {
    let token = clause.get(1).and_then(SexpNode::as_str).unwrap_or_default();
    PadZoneConnect::from_token(token).ok_or_else(|| {
        PadRefusal::new(
            "zone_connect",
            format!("pad zone_connect '{token}' is not a pad connection Konnect models"),
        )
    })
}
