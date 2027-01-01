//! Span edits of one footprint pad. Each edit replaces, inserts or deletes one
//! direct child of the pad, or one token of the pad or of a child, so every
//! other byte (unmodelled children, tabs, CRLF) stays as it was.

use super::invalid_library_argument;
use crate::mcp::protocol::CallToolResult;
use konnect_ipc::builders::nm_to_mm;
use konnect_schematic_editor::types::fmt_f64;
use konnect_sexp::writer::{apply_edits, find_balanced_block, SexpEdit};

use crate::tools::pad_spec::{
    chamfer_arg, dimension_arg, fab_property_arg, length_arg, paste_ratio_arg, read_drill,
    round_ratio_arg, Chamfer, Drill, DrillArg, Hole, OffsetArg, PadFabProperty, PadMargins,
    PadSpec, PadZoneConnect, AUTHORED_SHAPES, PAD_CHILD_ORDER,
};

pub(super) fn set_pad_zone_connect(
    pad_block: &str,
    zone_connect: PadZoneConnect,
) -> Result<String, CallToolResult> {
    let clause = zone_connect
        .token()
        .map(|token| format!("(zone_connect {token})"));
    set_pad_child(pad_block, "zone_connect", clause.as_deref(), "zone_connect")
}

/// Byte ranges of the direct items (atoms, strings and lists) of the list
/// that starts at `block[0]`, or `None` if it is not one balanced list.
pub(super) fn item_ranges(block: &str) -> Option<Vec<(usize, usize)>> {
    let bytes = block.as_bytes();
    if bytes.first() != Some(&b'(') {
        return None;
    }
    let mut items = Vec::new();
    let mut index = 1;
    loop {
        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
            index += 1;
        }
        let start = index;
        match *bytes.get(index)? {
            b')' => return Some(items),
            b'(' => index = find_balanced_block(block, index)?.1,
            b'"' => {
                index += 1;
                loop {
                    match *bytes.get(index)? {
                        b'\\' => index += 2,
                        b'"' => break,
                        _ => index += 1,
                    }
                }
                index += 1;
            }
            _ => {
                while bytes
                    .get(index)
                    .is_some_and(|byte| !byte.is_ascii_whitespace() && !b"()\"".contains(byte))
                {
                    index += 1;
                }
            }
        }
        items.push((start, index));
    }
}

/// The `index`-th direct item of `block` when it is an atom or a string.
pub(super) fn item(block: &str, index: usize) -> Option<&str> {
    let (start, end) = *item_ranges(block)?.get(index)?;
    (!block[start..].starts_with('(')).then_some(&block[start..end])
}

/// `block` with its `index`-th direct atom replaced by `value`. A bare value
/// that would touch a neighbouring token (`"1"2` becoming `32`) is kept
/// apart from it with a space.
pub(super) fn replace_item(block: &str, index: usize, value: &str) -> Option<String> {
    let (start, end) = *item_ranges(block)?.get(index)?;
    if block[start..].starts_with('(') {
        return None;
    }
    let bare = !value.starts_with('"');
    let gap = |byte: u8| match bare && !byte.is_ascii_whitespace() && !b"()".contains(&byte) {
        true => " ",
        false => "",
    };
    let (before, after) = (gap(block.as_bytes()[start - 1]), gap(block.as_bytes()[end]));
    Some(format!(
        "{}{before}{value}{after}{}",
        &block[..start],
        &block[end..]
    ))
}

/// A direct child list's byte range in its pad, and its head.
type PadChild<'a> = ((usize, usize), &'a str);

/// The pad's direct child lists with their heads, in file order.
fn pad_children(pad_block: &str) -> Vec<PadChild<'_>> {
    item_ranges(pad_block)
        .unwrap_or_default()
        .into_iter()
        .filter(|&(start, _)| pad_block[start..].starts_with('('))
        .filter_map(|(start, end)| Some(((start, end), item(&pad_block[start..end], 0)?)))
        .collect()
}

/// The pad's children when an edit of `head` can address them as KiCad reads
/// them, else a refusal on `field`: a quoted head (`("drill" …)`, which KiCad
/// reads as `drill`) would be missed, and of two `head` children an edit
/// would keep one and lose the other.
fn editable_children<'a>(
    pad_block: &'a str,
    head: &str,
    field: &str,
) -> Result<Vec<PadChild<'a>>, CallToolResult> {
    let children = pad_children(pad_block);
    let refuse = |reason: String| {
        Err(invalid_library_argument(
            field,
            format!("{reason}. Fix the pad in KiCad's footprint editor"),
        ))
    };
    if let Some((_, quoted)) = children.iter().find(|(_, child)| child.starts_with('"')) {
        return refuse(format!(
            "the pad has a quoted child head ({quoted} …), which KiCad never writes"
        ));
    }
    if children.iter().filter(|(_, child)| *child == head).count() > 1 {
        return refuse(format!(
            "the pad has more than one ({head} …), and an edit would keep only one"
        ));
    }
    Ok(children)
}

fn editable_child<'a>(
    pad_block: &'a str,
    head: &str,
    field: &str,
) -> Result<Option<&'a str>, CallToolResult> {
    Ok(editable_children(pad_block, head, field)?
        .into_iter()
        .find(|(_, child)| *child == head)
        .map(|((start, end), _)| &pad_block[start..end]))
}

/// Whitespace immediately before `index`, so a child can be added or removed
/// with the indentation and line endings its siblings already use.
pub(super) fn leading_whitespace_start(source: &str, index: usize) -> usize {
    source[..index]
        .trim_end_matches(|c: char| c.is_ascii_whitespace())
        .len()
}

/// Replace the pad's `head` child with `clause`, delete it for `None`, or
/// insert `clause` in `PAD_CHILD_ORDER`: before the first sibling listed
/// after `head`, else after the last child. A pad `editable_children`
/// refuses is refused on `field`.
pub(super) fn set_pad_child(
    pad_block: &str,
    head: &str,
    clause: Option<&str>,
    field: &str,
) -> Result<String, CallToolResult> {
    let children = editable_children(pad_block, head, field)?;
    let existing = children
        .iter()
        .find(|(_, child_head)| *child_head == head)
        .map(|&(range, _)| range);
    let edit = match (clause, existing) {
        (Some(clause), Some((start, end))) => SexpEdit::replace(start, end, clause.to_string()),
        (Some(clause), None) => insertion(pad_block, head, clause, &children),
        (None, Some((start, end))) => {
            SexpEdit::delete(leading_whitespace_start(pad_block, start), end)
        }
        (None, None) => return Ok(pad_block.to_string()),
    };
    Ok(apply_edits(pad_block.to_string(), vec![edit]))
}

fn insertion(pad_block: &str, head: &str, clause: &str, children: &[PadChild<'_>]) -> SexpEdit {
    let later = PAD_CHILD_ORDER
        .iter()
        .position(|known| *known == head)
        .map_or(&[][..], |position| &PAD_CHILD_ORDER[position + 1..]);
    let separator = |start: usize| &pad_block[leading_whitespace_start(pad_block, start)..start];
    if let Some(&((start, _), _)) = children
        .iter()
        .find(|(_, child_head)| later.contains(child_head))
    {
        return SexpEdit::insert(start, format!("{clause}{}", separator(start)));
    }
    if let Some(&((start, end), _)) = children.last() {
        return SexpEdit::insert(end, format!("{}{clause}", separator(start)));
    }
    SexpEdit::insert(pad_block.trim_end().len() - 1, format!(" {clause}"))
}

#[path = "library_pad_corners.rs"]
mod corners;
use corners::set_pad_shape;

/// The pad changes one `edit_footprint_pad` call asks for. An absent field
/// leaves that part of the pad alone.
#[derive(Debug, Default)]
pub(super) struct PadPatch {
    number: Option<String>,
    shape: Option<&'static str>,
    x_nm: Option<i64>,
    y_nm: Option<i64>,
    width_nm: Option<i64>,
    height_nm: Option<i64>,
    drill: Option<DrillArg>,
    round_ratio: Option<f64>,
    chamfer: Option<Chamfer>,
    /// `Some(None)` removes the clause, as it does for each margin.
    fab_property: Option<Option<PadFabProperty>>,
    solder_mask_nm: Option<Option<i64>>,
    solder_paste_nm: Option<Option<i64>>,
    solder_paste_ratio: Option<Option<f64>>,
    zone_connect: Option<PadZoneConnect>,
}

impl PadPatch {
    /// An explicit `null` removes the fabrication property or a margin, and is
    /// refused for `zone_connect`, `chamfer` and `roundrect_rratio`, whose
    /// schemas give it no meaning. For the others it means absent.
    pub(super) fn from_args(args: &serde_json::Value) -> Result<Self, CallToolResult> {
        type Parse<T> = fn(&serde_json::Value, &str) -> Result<T, CallToolResult>;
        fn present<T>(
            args: &serde_json::Value,
            field: &str,
            parse: Parse<T>,
        ) -> Result<Option<T>, CallToolResult> {
            let value = args.get(field).filter(|value| !value.is_null());
            value.map(|value| parse(value, field)).transpose()
        }
        fn given<T>(
            args: &serde_json::Value,
            field: &str,
            parse: Parse<T>,
        ) -> Result<Option<T>, CallToolResult> {
            let value = args.get(field);
            value.map(|value| parse(value, field)).transpose()
        }
        fn clearable<T>(
            args: &serde_json::Value,
            field: &str,
            parse: Parse<T>,
        ) -> Result<Option<Option<T>>, CallToolResult> {
            match args.get(field) {
                Some(serde_json::Value::Null) => Ok(Some(None)),
                _ => Ok(given(args, field, parse)?.map(Some)),
            }
        }
        let patch = Self {
            number: present(args, "new_number", |value, field| {
                text_arg(value, field).map(str::to_string)
            })?,
            shape: present(args, "shape", shape_arg)?,
            x_nm: present(args, "x", length_arg)?,
            y_nm: present(args, "y", length_arg)?,
            width_nm: present(args, "width", dimension_arg)?,
            height_nm: present(args, "height", dimension_arg)?,
            drill: present(args, "drill", DrillArg::parse)?,
            round_ratio: given(args, "roundrect_rratio", round_ratio_arg)?,
            chamfer: given(args, "chamfer", chamfer_arg)?,
            fab_property: clearable(args, "fab_property", fab_property_arg)?,
            solder_mask_nm: clearable(args, "solder_mask_margin", length_arg)?,
            solder_paste_nm: clearable(args, "solder_paste_margin", length_arg)?,
            solder_paste_ratio: clearable(args, "solder_paste_ratio", paste_ratio_arg)?,
            zone_connect: given(args, "zone_connect", zone_connect_arg)?,
        };
        patch.refuse_corners_on_another_shape()?;
        Ok(patch)
    }

    /// Refuse what KiCad would drop from a footprint of this file format.
    pub(super) fn refuse_dropped_by(
        &self,
        footprint: &konnect_sexp::SexpNode,
    ) -> Result<(), CallToolResult> {
        let format = footprint
            .find("version")
            .and_then(|version| version.get_f64(1));
        self.margins()
            .refuse_dropped_zero(format, |field| field.to_string())
    }

    /// The margins the patch sets; one it removes or leaves alone is `None`.
    fn margins(&self) -> PadMargins {
        PadMargins {
            solder_mask_nm: self.solder_mask_nm.flatten(),
            solder_paste_nm: self.solder_paste_nm.flatten(),
            solder_paste_ratio: self.solder_paste_ratio.flatten(),
        }
    }

    pub(super) fn apply(&self, pad_block: &str) -> Result<String, CallToolResult> {
        if item(pad_block, 0) != Some("pad") {
            return Err(invalid_library_argument(
                "footprint_path",
                "the pad is not a (pad number type shape …) list",
            ));
        }
        let mut pad = pad_block.to_string();
        if let Some(number) = &self.number {
            pad = replace_item(&pad, 1, &konnect_sexp::quoted(number)).ok_or_else(|| {
                invalid_library_argument("new_number", "the pad has no number token")
            })?;
        }
        if let Some(shape) = self.shape {
            pad = set_pad_shape(&pad, shape)?;
        }
        pad = self.set_corners(pad)?;
        pad = set_child_values(&pad, "at", [("x", self.x_nm), ("y", self.y_nm)])?;
        pad = set_child_values(
            &pad,
            "size",
            [("width", self.width_nm), ("height", self.height_nm)],
        )?;
        pad = match self.drill {
            None => pad,
            Some(DrillArg::Diameter(diameter_nm)) => set_round_drill(&pad, diameter_nm)?,
            Some(DrillArg::Shaped { hole, offset }) => set_hole(&pad, hole, offset)?,
        };
        pad = self.set_fabrication(pad)?;
        match self.zone_connect {
            None => Ok(pad),
            Some(zone_connect) => set_pad_zone_connect(&pad, zone_connect),
        }
    }

    /// Set or remove the fabrication property and the margins. A clause that
    /// already holds the value keeps its bytes.
    fn set_fabrication(&self, mut pad: String) -> Result<String, CallToolResult> {
        let held = held_spec(&pad);
        let holds = |same: &dyn Fn(&PadSpec) -> bool| held.as_ref().is_some_and(same);
        if let Some(property) = self
            .fab_property
            .filter(|property| !holds(&|held| held.fab_property == *property))
        {
            let clause = property.map(PadFabProperty::clause);
            pad = set_pad_child(&pad, "property", clause.as_deref(), "fab_property")?;
        }
        let wanted = self.margins();
        let changed = [
            self.solder_mask_nm
                .is_some_and(|nm| !holds(&|held| held.margins.solder_mask_nm == nm)),
            self.solder_paste_nm
                .is_some_and(|nm| !holds(&|held| held.margins.solder_paste_nm == nm)),
            self.solder_paste_ratio
                .is_some_and(|ratio| !holds(&|held| held.margins.solder_paste_ratio == ratio)),
        ];
        for ((head, field, clause), changed) in wanted.clauses().into_iter().zip(changed) {
            if changed {
                pad = set_pad_child(&pad, head, clause.as_deref(), field)?;
            }
        }
        Ok(pad)
    }

    /// Read an edited pad back and hold it to this patch, before anything is
    /// written.
    pub(super) fn read_back(&self, pad_block: &str) -> Result<PadSpec, CallToolResult> {
        let unreadable = |reason: String| {
            invalid_library_argument(
                "footprint_path",
                format!("the edited pad cannot be read back ({reason}); nothing was written"),
            )
        };
        let node =
            konnect_sexp::parse_sexp(pad_block).map_err(|error| unreadable(error.to_string()))?;
        let (spec, _) = PadSpec::from_sexp(&node)
            .map_err(|refusal| unreadable(format!("{}: {refusal}", refusal.clause())))?;
        if let Some(field) = self.first_difference(&spec) {
            return Err(unreadable(format!(
                "it does not hold the requested {field}"
            )));
        }
        self.refuse_hole_larger_than_pad(&spec)?;
        Ok(spec)
    }

    fn first_difference(&self, spec: &PadSpec) -> Option<&'static str> {
        fn differs<T: PartialEq>(wanted: &Option<T>, read: T) -> bool {
            wanted.as_ref().is_some_and(|wanted| *wanted != read)
        }
        let drill_differs = self.drill.is_some_and(|wanted| {
            let Some(drill) = spec.drill else {
                return true;
            };
            let offset_differs = match wanted {
                DrillArg::Shaped {
                    offset: OffsetArg::Set(offset),
                    ..
                } => drill.offset_nm != Some(offset),
                DrillArg::Shaped {
                    offset: OffsetArg::Clear,
                    ..
                } => drill.offset_nm.is_some(),
                _ => false,
            };
            drill.hole != Some(wanted.hole()) || offset_differs
        });
        let (round_ratio, chamfer) = spec.shape.corner_cuts();
        [
            (
                "new_number",
                differs(&self.number.as_deref(), spec.number.as_str()),
            ),
            ("shape", differs(&self.shape, spec.shape.json_name())),
            ("x", differs(&self.x_nm, spec.at.x_nm)),
            ("y", differs(&self.y_nm, spec.at.y_nm)),
            ("width", differs(&self.width_nm, spec.size_nm.0)),
            ("height", differs(&self.height_nm, spec.size_nm.1)),
            ("drill", drill_differs),
            (
                "roundrect_rratio",
                self.round_ratio.is_some() && self.round_ratio != round_ratio,
            ),
            (
                "chamfer",
                self.chamfer.is_some() && self.chamfer.as_ref() != chamfer,
            ),
            (
                "fab_property",
                differs(&self.fab_property, spec.fab_property),
            ),
            (
                "solder_mask_margin",
                differs(&self.solder_mask_nm, spec.margins.solder_mask_nm),
            ),
            (
                "solder_paste_margin",
                differs(&self.solder_paste_nm, spec.margins.solder_paste_nm),
            ),
            (
                "solder_paste_ratio",
                differs(&self.solder_paste_ratio, spec.margins.solder_paste_ratio),
            ),
            (
                "zone_connect",
                differs(&self.zone_connect, spec.zone_connect),
            ),
        ]
        .into_iter()
        .find_map(|(field, differs)| differs.then_some(field))
    }

    /// Only an edit that sets the hole or that side of the pad is refused, so
    /// a pad already saved this way can still be moved or renumbered.
    fn refuse_hole_larger_than_pad(&self, spec: &PadSpec) -> Result<(), CallToolResult> {
        let set = |axis: &&str| match *axis {
            _ if self.drill.is_some() => true,
            "width" => self.width_nm.is_some(),
            _ => self.height_nm.is_some(),
        };
        let Some(axis) = spec.oval_hole_overflow().into_iter().find(set) else {
            return Ok(());
        };
        let field = match self.drill {
            Some(_) => format!("drill.{axis}"),
            None => axis.to_string(),
        };
        Err(invalid_library_argument(
            &field,
            format!("the oval hole would be larger than the pad's {axis}"),
        ))
    }

    /// What the response reports for each argument given, read off the pads
    /// as written: one value, or one per pad where they differ.
    pub(super) fn report(&self, pads: &[PadSpec]) -> Vec<(&'static str, serde_json::Value)> {
        let agreed = |read: &dyn Fn(&PadSpec) -> serde_json::Value| {
            let values: Vec<_> = pads.iter().map(read).collect();
            match values.as_slice() {
                [first, rest @ ..] if rest.iter().all(|value| value == first) => first.clone(),
                _ => serde_json::Value::Array(values),
            }
        };
        let mut report = Vec::new();
        let mut add = |given: bool, field, read: &dyn Fn(&PadSpec) -> serde_json::Value| {
            if given {
                report.push((field, agreed(read)));
            }
        };
        add(self.shape.is_some(), "shape", &|pad| {
            pad.shape.json_name().into()
        });
        add(self.round_ratio.is_some(), "roundrect_rratio", &|pad| {
            pad.shape.corner_cuts().0.into()
        });
        add(self.chamfer.is_some(), "chamfer", &|pad| {
            pad.shape.corner_cuts().1.map(Chamfer::to_json).into()
        });
        add(self.drill.is_some(), "drill", &|pad| {
            pad.drill.map(Drill::to_json).into()
        });
        add(self.fab_property.is_some(), "fab_property", &|pad| {
            pad.fab_property.map(PadFabProperty::json_name).into()
        });
        add(
            self.solder_mask_nm.is_some(),
            "solder_mask_margin",
            &|pad| pad.margins.solder_mask_nm.map(nm_to_mm).into(),
        );
        add(
            self.solder_paste_nm.is_some(),
            "solder_paste_margin",
            &|pad| pad.margins.solder_paste_nm.map(nm_to_mm).into(),
        );
        add(
            self.solder_paste_ratio.is_some(),
            "solder_paste_ratio",
            &|pad| pad.margins.solder_paste_ratio.into(),
        );
        add(self.zone_connect.is_some(), "zone_connect", &|pad| {
            pad.zone_connect.as_str().into()
        });
        report
    }
}

fn text_arg<'a>(value: &'a serde_json::Value, field: &str) -> Result<&'a str, CallToolResult> {
    value
        .as_str()
        .ok_or_else(|| invalid_library_argument(field, "must be a string when supplied"))
}

fn shape_arg(value: &serde_json::Value, field: &str) -> Result<&'static str, CallToolResult> {
    let shape = text_arg(value, field)?;
    AUTHORED_SHAPES
        .iter()
        .find(|known| **known == shape)
        .copied()
        .ok_or_else(|| {
            invalid_library_argument(
                field,
                format!(
                    "unsupported standard shape '{shape}'; expected one of {}",
                    AUTHORED_SHAPES.join(", ")
                ),
            )
        })
}

fn zone_connect_arg(
    value: &serde_json::Value,
    field: &str,
) -> Result<PadZoneConnect, CallToolResult> {
    let name = text_arg(value, field)?;
    PadZoneConnect::parse(name).ok_or_else(|| {
        invalid_library_argument(
            field,
            format!(
                "unsupported zone connection '{name}'; expected inherited, solid, thermal, or none"
            ),
        )
    })
}

/// The pad as the model reads it, or `None` when it cannot; `read_back` then
/// refuses the edit unless the edit repairs the pad.
fn held_spec(pad_block: &str) -> Option<PadSpec> {
    let node = konnect_sexp::parse_sexp(pad_block).ok()?;
    Some(PadSpec::from_sexp(&node).ok()?.0)
}

/// Replace the first two numbers of the pad's `head` child with the present
/// values; an absent one leaves its token's bytes alone.
fn set_child_values(
    pad_block: &str,
    head: &str,
    values: [(&'static str, Option<i64>); 2],
) -> Result<String, CallToolResult> {
    let present: Vec<(usize, &str, i64)> = values
        .into_iter()
        .enumerate()
        .filter_map(|(index, (field, nm))| Some((index + 1, field, nm?)))
        .collect();
    let Some(&(_, first_field, _)) = present.first() else {
        return Ok(pad_block.to_string());
    };
    let mut child = editable_child(pad_block, head, first_field)?
        .ok_or_else(|| invalid_library_argument(first_field, format!("the pad has no ({head} …)")))?
        .to_string();
    for (index, field, nm) in present {
        child = replace_item(&child, index, &fmt_f64(nm_to_mm(nm))).ok_or_else(|| {
            invalid_library_argument(
                field,
                format!("the pad's ({head} …) has no value to replace"),
            )
        })?;
    }
    set_pad_child(pad_block, head, Some(&child), first_field)
}

/// KiCad 10.0.8 drops the hole of an smd or connect pad on load.
fn refuse_pad_without_hole(pad_block: &str) -> Result<(), CallToolResult> {
    let kind = item(pad_block, 2).unwrap_or("?");
    if matches!(kind, "thru_hole" | "np_thru_hole") {
        return Ok(());
    }
    Err(invalid_library_argument(
        "drill",
        format!(
            "a {kind} pad has no hole, and KiCad drops a drill from it. Make it a \
             thru_hole pad in KiCad's footprint editor first"
        ),
    ))
}

/// Give the pad `hole`, replacing any hole it has. An absent offset keeps the
/// pad's own, so a drill that cannot be read is refused.
fn set_hole(pad_block: &str, hole: Hole, offset: OffsetArg) -> Result<String, CallToolResult> {
    refuse_pad_without_hole(pad_block)?;
    let existing = editable_child(pad_block, "drill", "drill")?
        .map(|drill| {
            let node = konnect_sexp::parse_sexp(drill).map_err(|error| error.to_string())?;
            read_drill(&node).map_err(|refusal| refusal.to_string())
        })
        .transpose()
        .map_err(|reason| {
            invalid_library_argument(
                "drill",
                format!("{reason}. Fix the pad in KiCad's footprint editor"),
            )
        })?;
    let drill = Drill {
        hole: Some(hole),
        offset_nm: match offset {
            OffsetArg::Absent => existing.and_then(|drill| drill.offset_nm),
            OffsetArg::Clear => None,
            OffsetArg::Set(offset) => Some(offset),
        },
    };
    if existing == Some(drill) {
        return Ok(pad_block.to_string());
    }
    set_pad_child(pad_block, "drill", Some(&drill.clause()), "drill")
}

/// Set a round hole's diameter, keeping a nested `(offset …)`, or add a
/// round drill where KiCad writes it.
fn set_round_drill(pad_block: &str, diameter_nm: i64) -> Result<String, CallToolResult> {
    refuse_pad_without_hole(pad_block)?;
    let value = fmt_f64(nm_to_mm(diameter_nm));
    let Some(drill) = editable_child(pad_block, "drill", "drill")? else {
        return set_pad_child(
            pad_block,
            "drill",
            Some(&format!("(drill {value})")),
            "drill",
        );
    };
    // Decide on the atoms as the pad readers decode them (`"oval"` is `oval`).
    let parsed = konnect_sexp::parse_sexp(drill).ok();
    let atom = |index| parsed.as_ref()?.get(index)?.as_str();
    if atom(1) == Some("oval") {
        let hole = [2, 3].map(|index| atom(index).unwrap_or("?")).join(" ");
        return Err(invalid_library_argument(
            "drill",
            format!(
                "the pad has an oval hole (drill oval {hole}); a numeric drill would make it \
                 round. Pass the object form, {{shape: \"oval\", width, height}} or \
                 {{shape: \"circle\", diameter}}, to say which hole it should have"
            ),
        ));
    }
    let number = |index| {
        atom(index)?
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
    };
    let Some(diameter_now) = number(1) else {
        return Err(invalid_library_argument(
            "drill",
            "the pad's (drill …) has no numeric diameter to replace",
        ));
    };
    // The readers take a second number as the hole's height, so a round hole
    // written as `(drill D D)` must keep both numbers equal.
    let indices: &[usize] = match atom(2) {
        None => &[1],
        Some(_) if number(2) == Some(diameter_now) => &[1, 2],
        Some(second) => {
            return Err(invalid_library_argument(
                "drill",
                format!(
                    "the pad's hole is (drill {} {second}), not one diameter; a numeric \
                     drill cannot keep both. Edit it in KiCad's footprint editor",
                    atom(1).unwrap_or("?")
                ),
            ))
        }
    };
    let mut drill = drill.to_string();
    for &index in indices {
        drill = replace_item(&drill, index, &value).ok_or_else(|| {
            invalid_library_argument("drill", "the pad's (drill …) has no diameter to replace")
        })?;
    }
    set_pad_child(pad_block, "drill", Some(&drill), "drill")
}
