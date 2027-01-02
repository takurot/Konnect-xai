//! One model of a footprint pad, read from a saved `.kicad_mod` pad and turned
//! into the typed IPC placement payload. Plan:
//! `docs/plans/issue-30-library-authoring.md` (Data shapes, P1b).

use konnect_ipc::builders::nm_to_mm;
use konnect_ipc::{
    IpcChamferCorners, IpcPad, IpcPadDefinition, IpcPadDrill, IpcPadLayerGeometry, IpcPadMargins,
    IpcVector2,
};
use konnect_sexp::SexpNode;

/// Direct pad children in the order KiCad 10.0.8 writes them. A headless
/// `kicad-cli fp upgrade` of scrambled pads wrote every child here in this
/// order except `net`, `pinfunction`, `pintype` (a footprint library drops
/// them; KiCad-saved boards show them after `roundrect_rratio`),
/// `zone_layer_connections` and `padstack`, whose places are unverified.
/// A sibling missing from this table never decides where a new child goes.
pub(crate) const PAD_CHILD_ORDER: &[&str] = &[
    "at",
    "size",
    "rect_delta",
    "drill",
    "property",
    "layers",
    "remove_unused_layers",
    "keep_end_layers",
    "roundrect_rratio",
    "chamfer_ratio",
    "chamfer",
    "net",
    "pinfunction",
    "pintype",
    "die_length",
    "solder_mask_margin",
    "solder_paste_margin",
    "solder_paste_margin_ratio",
    "clearance",
    "zone_connect",
    "thermal_bridge_width",
    "thermal_bridge_angle",
    "thermal_gap",
    "options",
    "primitives",
    "zone_layer_connections",
    "padstack",
    "teardrops",
    "tenting",
    "uuid",
];

/// Unmodelled clauses the typed IPC rebuild carries: they identify the pad
/// and change nothing KiCad draws.
const LIVE_IDENTITY_CLAUSES: &[&str] = &["uuid", "tstamp"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PadKind {
    Smd,
    ThruHole,
    NpThruHole,
    Connect,
}

/// `(kind, json_name, kicad_token)`.
pub(crate) const PAD_KINDS: &[(PadKind, &str, &str)] = &[
    (PadKind::Smd, "smd", "smd"),
    (PadKind::ThruHole, "thru_hole", "thru_hole"),
    (PadKind::NpThruHole, "np_thru_hole", "np_thru_hole"),
    (PadKind::Connect, "connect", "connect"),
];

/// Every shape token `from_sexp` reads; the JSON name is the token.
/// `chamfered_rect` is accepted for Konnect-authored text only: KiCad writes a
/// chamfered pad as `roundrect` and refuses this token.
pub(crate) const PAD_SHAPES: &[&str] = &[
    "circle",
    "rect",
    "oval",
    "trapezoid",
    "roundrect",
    "chamfered_rect",
    "custom",
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PadShape {
    Circle,
    Rect,
    Oval,
    Trapezoid,
    Custom,
    RoundRect {
        round_ratio: Option<f64>,
        chamfer: Option<Chamfer>,
    },
    ChamferedRect {
        round_ratio: Option<f64>,
        chamfer: Chamfer,
    },
}

impl PadShape {
    pub(crate) fn token(&self) -> &'static str {
        match self {
            Self::Circle => "circle",
            Self::Rect => "rect",
            Self::Oval => "oval",
            Self::Trapezoid => "trapezoid",
            Self::Custom => "custom",
            Self::RoundRect { .. } => "roundrect",
            Self::ChamferedRect { .. } => "chamfered_rect",
        }
    }

    /// The shape as the tools name it: KiCad has no token of its own for a
    /// chamfered pad and writes it as `roundrect`.
    pub(crate) fn json_name(&self) -> &'static str {
        match self {
            Self::RoundRect {
                chamfer: Some(Chamfer {
                    corners: Some(_), ..
                }),
                ..
            } => "chamfered_rect",
            other => other.token(),
        }
    }

    /// The `roundrect_rratio` and chamfer of a shape that can have them.
    pub(crate) fn corner_cuts(&self) -> (Option<f64>, Option<&Chamfer>) {
        match self {
            Self::RoundRect {
                round_ratio,
                chamfer,
            } => (*round_ratio, chamfer.as_ref()),
            Self::ChamferedRect {
                round_ratio,
                chamfer,
            } => (*round_ratio, Some(chamfer)),
            _ => (None, None),
        }
    }
}

/// `ratio` is in `0..=0.5`, or `None` when the pad has no `chamfer_ratio`
/// (KiCad then reads 0.2). `corners` is `None` when the pad has no
/// `(chamfer …)` clause, which the live path keeps distinct from an empty one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Chamfer {
    pub(crate) ratio: Option<f64>,
    pub(crate) corners: Option<IpcChamferCorners>,
}

/// The corner tokens of `(chamfer …)`, in `IpcChamferCorners` field order;
/// the JSON name is the token.
pub(crate) const CHAMFER_CORNERS: &[&str] =
    &["top_left", "top_right", "bottom_left", "bottom_right"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PadAt {
    pub(crate) x_nm: i64,
    pub(crate) y_nm: i64,
    pub(crate) rotation_deg: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hole {
    Round { diameter_nm: i64 },
    Oval { width_nm: i64, height_nm: i64 },
}

/// `hole` is `None` for a pad that only offsets its copper: KiCad writes an
/// smd or connect pad's offset as `(drill (offset X Y))`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Drill {
    pub(crate) hole: Option<Hole>,
    pub(crate) offset_nm: Option<(i64, i64)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PadFabProperty {
    Bga,
    FiducialGlobal,
    FiducialLocal,
    Testpoint,
    Heatsink,
    Castellated,
    Mechanical,
    PressFit,
}

/// `(property, json_name, kicad_token)`. Headless KiCad 10.0.8 keeps every
/// token on every pad type; its DRC warns about an unusual pairing, such as
/// `castellated` on a pad that is not `thru_hole`.
pub(crate) const PAD_FAB_PROPERTIES: &[(PadFabProperty, &str, &str)] = &[
    (PadFabProperty::Bga, "bga", "pad_prop_bga"),
    (
        PadFabProperty::FiducialGlobal,
        "fiducial_global",
        "pad_prop_fiducial_glob",
    ),
    (
        PadFabProperty::FiducialLocal,
        "fiducial_local",
        "pad_prop_fiducial_loc",
    ),
    (PadFabProperty::Testpoint, "testpoint", "pad_prop_testpoint"),
    (PadFabProperty::Heatsink, "heatsink", "pad_prop_heatsink"),
    (
        PadFabProperty::Castellated,
        "castellated",
        "pad_prop_castellated",
    ),
    (
        PadFabProperty::Mechanical,
        "mechanical",
        "pad_prop_mechanical",
    ),
    (PadFabProperty::PressFit, "press_fit", "pad_prop_pressfit"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PadMargins {
    pub(crate) solder_mask_nm: Option<i64>,
    pub(crate) solder_paste_nm: Option<i64>,
    pub(crate) solder_paste_ratio: Option<f64>,
}

impl PadMargins {
    fn to_ipc(self) -> IpcPadMargins {
        IpcPadMargins {
            solder_mask_mm: self.solder_mask_nm.map(nm_to_mm),
            solder_paste_mm: self.solder_paste_nm.map(nm_to_mm),
            solder_paste_ratio: self.solder_paste_ratio.map(saved_ratio),
        }
    }
}

/// `ratio` with the 10 digits KiCad saves, so that a reloaded board still has
/// the value that was sent.
fn saved_ratio(ratio: f64) -> f64 {
    format!("{ratio:.9e}").parse().unwrap_or(ratio)
}

/// Footprint format from which KiCad 10.0.8 keeps a zero margin; in an older
/// file, or one without a format, it reads zero as no override.
const ZERO_MARGIN_FORMAT: f64 = 20240202.0;

pub(crate) fn footprint_format(footprint: &SexpNode) -> Option<f64> {
    footprint
        .find("version")
        .and_then(|version| version.get_f64(1))
}

pub(crate) fn keeps_zero_margins(format: Option<f64>) -> bool {
    format.is_some_and(|format| format >= ZERO_MARGIN_FORMAT)
}

/// A pad's `(zone_connect N)` override. The numbers are KiCad's
/// `ZONE_CONNECTION` values; `Inherited` is written by omitting the token.
/// KiCad's pad dialog offers these four and not `THT_THERMAL` (3), which is a
/// zone setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PadZoneConnect {
    Inherited,
    None,
    Thermal,
    Solid,
}

/// `(connection, json_name, kicad_token)`; `Inherited` has no token.
pub(crate) const PAD_ZONE_CONNECTS: &[(PadZoneConnect, &str, Option<&str>)] = &[
    (PadZoneConnect::Inherited, "inherited", None),
    (PadZoneConnect::None, "none", Some("0")),
    (PadZoneConnect::Thermal, "thermal", Some("1")),
    (PadZoneConnect::Solid, "solid", Some("2")),
];

impl PadZoneConnect {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        PAD_ZONE_CONNECTS
            .iter()
            .find(|(_, json, _)| *json == name)
            .map(|(value, _, _)| *value)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Inherited => "inherited",
            Self::None => "none",
            Self::Thermal => "thermal",
            Self::Solid => "solid",
        }
    }

    pub(crate) fn token(self) -> Option<&'static str> {
        match self {
            Self::Inherited => None,
            Self::None => Some("0"),
            Self::Thermal => Some("1"),
            Self::Solid => Some("2"),
        }
    }

    pub(crate) fn from_token(token: &str) -> Option<Self> {
        PAD_ZONE_CONNECTS
            .iter()
            .find(|(_, _, written)| *written == Some(token))
            .map(|(value, _, _)| *value)
    }
}

impl PadKind {
    pub(crate) fn token(self) -> &'static str {
        match self {
            Self::Smd => "smd",
            Self::ThruHole => "thru_hole",
            Self::NpThruHole => "np_thru_hole",
            Self::Connect => "connect",
        }
    }
}

impl PadFabProperty {
    pub(crate) fn json_name(self) -> &'static str {
        match self {
            Self::Bga => "bga",
            Self::FiducialGlobal => "fiducial_global",
            Self::FiducialLocal => "fiducial_local",
            Self::Testpoint => "testpoint",
            Self::Heatsink => "heatsink",
            Self::Castellated => "castellated",
            Self::Mechanical => "mechanical",
            Self::PressFit => "press_fit",
        }
    }

    pub(crate) fn token(self) -> &'static str {
        match self {
            Self::Bga => "pad_prop_bga",
            Self::FiducialGlobal => "pad_prop_fiducial_glob",
            Self::FiducialLocal => "pad_prop_fiducial_loc",
            Self::Testpoint => "pad_prop_testpoint",
            Self::Heatsink => "pad_prop_heatsink",
            Self::Castellated => "pad_prop_castellated",
            Self::Mechanical => "pad_prop_mechanical",
            Self::PressFit => "pad_prop_pressfit",
        }
    }
}

fn by_token<T: Copy>(table: &[(T, &str, &str)], token: &str) -> Option<T> {
    table
        .iter()
        .find(|(_, _, written)| *written == token)
        .map(|(value, _, _)| *value)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PadSpec {
    pub(crate) number: String,
    pub(crate) kind: PadKind,
    pub(crate) shape: PadShape,
    pub(crate) at: PadAt,
    pub(crate) size_nm: (i64, i64),
    pub(crate) layers: Vec<String>,
    pub(crate) drill: Option<Drill>,
    pub(crate) fab_property: Option<PadFabProperty>,
    pub(crate) remove_unused_layers: bool,
    pub(crate) margins: PadMargins,
    pub(crate) zone_connect: PadZoneConnect,
}

/// A direct pad child that `PadSpec` does not model. Edits keep its bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Unmodelled<'a>(&'a SexpNode);

impl Unmodelled<'_> {
    pub(crate) fn head(&self) -> &str {
        self.0.head().unwrap_or_default()
    }
}

/// Why a pad cannot be read or placed, naming the pad clause (or header item:
/// `number`, `type`, `shape`) responsible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PadRefusal {
    clause: String,
    message: String,
}

impl PadRefusal {
    fn new(clause: &str, message: impl Into<String>) -> Self {
        Self {
            clause: clause.to_string(),
            message: message.into(),
        }
    }

    pub(crate) fn clause(&self) -> &str {
        &self.clause
    }
}

impl std::fmt::Display for PadRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PadRefusal {}

/// Each modelled clause with the most arguments it takes, or `None` when its
/// reader bounds a list itself.
const MODELLED_CLAUSES: &[(&str, Option<usize>)] = &[
    ("at", Some(3)),
    ("size", Some(2)),
    ("drill", None),
    ("property", Some(1)),
    ("layers", None),
    ("remove_unused_layers", Some(1)),
    ("roundrect_rratio", Some(1)),
    ("chamfer_ratio", Some(1)),
    ("chamfer", None),
    ("solder_mask_margin", Some(1)),
    ("solder_paste_margin", Some(1)),
    ("solder_paste_margin_ratio", Some(1)),
    ("zone_connect", Some(1)),
];

impl PadSpec {
    pub(crate) fn from_sexp(pad: &SexpNode) -> Result<(Self, Vec<Unmodelled<'_>>), PadRefusal> {
        let header = |index: usize, label: &str| {
            pad.get(index)
                .and_then(SexpNode::as_str)
                .ok_or_else(|| PadRefusal::new(label, format!("footprint pad is missing {label}")))
        };
        let shape_token = pad
            .get(3)
            .and_then(SexpNode::as_str)
            .ok_or_else(|| PadRefusal::new("shape", "footprint pad is missing its shape"))?;
        if !PAD_SHAPES.contains(&shape_token) {
            return Err(PadRefusal::new(
                "shape",
                format!("pad shape '{shape_token}' is not a KiCad pad shape"),
            ));
        }
        let number = header(1, "number")?.to_string();
        let kind_token = header(2, "type")?;
        let kind = by_token(PAD_KINDS, kind_token).ok_or_else(|| {
            PadRefusal::new(
                "type",
                format!("pad type '{kind_token}' is not a KiCad pad type"),
            )
        })?;

        let mut clauses = Clauses::default();
        let mut unmodelled = Vec::new();
        for child in pad.children().unwrap_or_default().iter().skip(4) {
            let Some(head) = child.head() else {
                continue;
            };
            match MODELLED_CLAUSES
                .iter()
                .find(|(modelled, _)| *modelled == head)
            {
                Some((modelled, arity)) => clauses.insert(modelled, *arity, child)?,
                None => unmodelled.push(Unmodelled(child)),
            }
        }

        let spec = Self {
            number,
            kind,
            shape: read_shape(shape_token, &clauses)?,
            at: read_at(clauses.get("at"))?,
            size_nm: read_size(clauses.get("size"))?,
            layers: read_layers(clauses.get("layers"))?,
            drill: clauses
                .get("drill")
                .map(|clause| read_pad_drill(clause, kind))
                .transpose()?
                .flatten(),
            fab_property: clauses.get("property").map(read_fab_property).transpose()?,
            remove_unused_layers: clauses
                .get("remove_unused_layers")
                .map(read_remove_unused_layers)
                .transpose()?
                .unwrap_or(false),
            margins: PadMargins {
                solder_mask_nm: optional_length(&clauses, "solder_mask_margin")?,
                solder_paste_nm: optional_length(&clauses, "solder_paste_margin")?,
                solder_paste_ratio: clauses
                    .get("solder_paste_margin_ratio")
                    .map(|clause| finite_number(clause, 1, "solder_paste_margin_ratio"))
                    .transpose()?,
            },
            zone_connect: clauses
                .get("zone_connect")
                .map(read_zone_connect)
                .transpose()?
                .unwrap_or(PadZoneConnect::Inherited),
        };
        Ok((spec, unmodelled))
    }

    /// The typed IPC payload for this pad. `unmodelled` is what `from_sexp`
    /// returned with it; every such clause but `uuid` and `tstamp` is refused.
    pub(crate) fn to_ipc(&self, unmodelled: &[Unmodelled]) -> Result<IpcPadDefinition, PadRefusal> {
        if matches!(self.shape, PadShape::Trapezoid | PadShape::Custom) {
            return Err(PadRefusal::new(
                "shape",
                format!(
                    "pad shape '{}' is not supported by typed IPC footprint rebuild",
                    self.shape.token()
                ),
            ));
        }
        let (round_ratio, chamfer) = self.shape.corner_cuts();
        if let Some(head) = self.first_live_unsupported(unmodelled) {
            return Err(live_refusal(head));
        }
        let (drill_x, drill_y, drill_oval) = match self.drill.and_then(|drill| drill.hole) {
            None => (None, None, false),
            Some(Hole::Round { diameter_nm }) => (
                Some(nm_to_mm(diameter_nm)),
                Some(nm_to_mm(diameter_nm)),
                false,
            ),
            Some(Hole::Oval {
                width_nm,
                height_nm,
            }) => (Some(nm_to_mm(width_nm)), Some(nm_to_mm(height_nm)), true),
        };
        Ok(IpcPadDefinition {
            number: self.number.clone(),
            pad_type: self.kind.token().to_string(),
            shape: self.shape.token().to_string(),
            x: nm_to_mm(self.at.x_nm),
            y: nm_to_mm(self.at.y_nm),
            rotation: self.at.rotation_deg,
            size_x: nm_to_mm(self.size_nm.0),
            size_y: nm_to_mm(self.size_nm.1),
            drill_x,
            drill_y,
            drill_oval,
            drill_offset: self
                .drill
                .and_then(|drill| drill.offset_nm)
                .filter(|offset| *offset != (0, 0))
                .map(|(x, y)| (nm_to_mm(x), nm_to_mm(y))),
            margins: self.margins.to_ipc(),
            layers: self.layers.clone(),
            roundrect_ratio: round_ratio.unwrap_or(0.0),
            chamfer_ratio: chamfer.and_then(|chamfer| chamfer.ratio).unwrap_or(0.0),
            chamfered_corners: chamfer.and_then(|chamfer| chamfer.corners.clone()),
        })
    }

    /// The clause the typed rebuild cannot carry that KiCad writes first.
    fn first_live_unsupported<'a>(&self, unmodelled: &'a [Unmodelled]) -> Option<&'a str> {
        let modelled = [
            (self.fab_property.is_some(), "property"),
            (self.remove_unused_layers, "remove_unused_layers"),
            (
                self.zone_connect != PadZoneConnect::Inherited,
                "zone_connect",
            ),
        ];
        let rank = |head: &str| {
            PAD_CHILD_ORDER
                .iter()
                .position(|known| *known == head)
                .unwrap_or(0)
        };
        modelled
            .into_iter()
            .filter_map(|(present, head)| present.then_some(head))
            .chain(
                unmodelled
                    .iter()
                    .map(Unmodelled::head)
                    .filter(|head| !LIVE_IDENTITY_CLAUSES.contains(head)),
            )
            .min_by_key(|head| rank(head))
    }
}

/// The typed IPC payload of every pad of a footprint, in file order. The
/// first pad the typed rebuild cannot carry refuses the whole footprint.
/// A zero margin KiCad would drop from a footprint of this format is absent.
pub(crate) fn ipc_pad_definitions(source: &str) -> anyhow::Result<Vec<IpcPadDefinition>> {
    let footprint = konnect_sexp::parse_sexp(source)?;
    let keeps_zero = keeps_zero_margins(footprint_format(&footprint));
    footprint
        .find_all("pad")
        .into_iter()
        .map(|node| {
            let mut pad = ipc_pad_definition(node)?;
            if !keeps_zero {
                pad.margins = without_zeros(pad.margins);
            }
            Ok(pad)
        })
        .collect()
}

fn without_zeros(margins: IpcPadMargins) -> IpcPadMargins {
    let nonzero = |margin: Option<f64>| margin.filter(|value| *value != 0.0);
    IpcPadMargins {
        solder_mask_mm: nonzero(margins.solder_mask_mm),
        solder_paste_mm: nonzero(margins.solder_paste_mm),
        solder_paste_ratio: nonzero(margins.solder_paste_ratio),
    }
}

/// As [`ipc_pad_definitions`], for one pad, which a refusal names.
pub(crate) fn ipc_pad_definition(pad: &SexpNode) -> anyhow::Result<IpcPadDefinition> {
    PadSpec::from_sexp(pad)
        .and_then(|(spec, unmodelled)| spec.to_ipc(&unmodelled))
        .map_err(|refusal| {
            let number = pad.get(1).and_then(SexpNode::as_str).unwrap_or_default();
            anyhow::anyhow!("pad '{number}': {refusal}")
        })
}

/// A saved pad as `get_footprint_info` reports it; `null` is a clause the pad
/// does not have. `get_component_pads` takes `geometry` alone: its live answer
/// has the same keys, without the fabrication property, which KiCad's API
/// cannot supply, and without the margins.
#[derive(Debug, serde::Serialize)]
pub(crate) struct SavedPad {
    #[serde(flatten)]
    pub(crate) geometry: IpcPad,
    fab_property: Option<&'static str>,
    solder_mask_margin: Option<f64>,
    solder_paste_margin: Option<f64>,
    solder_paste_ratio: Option<f64>,
}

/// A saved pad in the typed shape the live pad reader returns. `x`, `y` and
/// `rotation_deg` are already in the caller's coordinate space: board space
/// for `get_component_pads`, footprint-local for library inspection.
pub(crate) fn saved_pad_info(
    pad: &SexpNode,
    x: f64,
    y: f64,
    rotation_deg: f64,
    net: String,
) -> Result<SavedPad, PadRefusal> {
    let (spec, _) = PadSpec::from_sexp(pad)?;
    let shape = spec.shape.json_name();
    let (round_ratio, chamfer) = spec.shape.corner_cuts();
    let size = IpcVector2 {
        x: nm_to_mm(spec.size_nm.0),
        y: nm_to_mm(spec.size_nm.1),
    };
    let offset = spec
        .drill
        .and_then(|drill| drill.offset_nm)
        .map(|(x, y)| IpcVector2 {
            x: nm_to_mm(x),
            y: nm_to_mm(y),
        });
    let copper_layers = spec
        .layers
        .iter()
        .filter(|layer| layer.ends_with(".Cu"))
        .map(|layer| IpcPadLayerGeometry {
            layer: layer.clone(),
            shape: Some(shape.to_string()),
            size: Some(size.clone()),
            offset: offset.clone(),
            corner_rounding_ratio: round_ratio,
            chamfer_ratio: chamfer.and_then(|chamfer| chamfer.ratio),
            chamfered_corners: chamfer.and_then(|chamfer| chamfer.corners.clone()),
        })
        .collect();
    let drill = spec.drill.and_then(|drill| drill.hole).map(|hole| {
        let (shape, width_nm, height_nm) = match hole {
            Hole::Round { diameter_nm } => ("circle", diameter_nm, diameter_nm),
            Hole::Oval {
                width_nm,
                height_nm,
            } => ("oval", width_nm, height_nm),
        };
        IpcPadDrill {
            shape: Some(shape.to_string()),
            size: Some(IpcVector2 {
                x: nm_to_mm(width_nm),
                y: nm_to_mm(height_nm),
            }),
            start_layer: None,
            end_layer: None,
        }
    });
    let geometry = IpcPad {
        uuid: pad
            .find_str("uuid")
            .filter(|uuid| !uuid.is_empty())
            .map(str::to_string),
        number: spec.number,
        x,
        y,
        net,
        pad_type: Some(
            match spec.kind {
                PadKind::Connect => "edge_connector",
                kind => kind.token(),
            }
            .to_string(),
        ),
        rotation_deg: Some(rotation_deg),
        shape: Some(shape.to_string()),
        size: Some(size),
        drill,
        copper_layers,
        layers: spec.layers,
    };
    Ok(SavedPad {
        geometry,
        fab_property: spec.fab_property.map(PadFabProperty::json_name),
        solder_mask_margin: spec.margins.solder_mask_nm.map(nm_to_mm),
        solder_paste_margin: spec.margins.solder_paste_nm.map(nm_to_mm),
        solder_paste_ratio: spec.margins.solder_paste_ratio,
    })
}

fn live_refusal(head: &str) -> PadRefusal {
    let message = match head {
        "remove_unused_layers" => {
            "pad 'remove_unused_layers yes' is not supported by typed IPC footprint rebuild"
                .to_string()
        }
        other => format!("pad clause '{other}' is not supported by typed IPC footprint rebuild"),
    };
    PadRefusal::new(head, message)
}

#[path = "pad_spec_args.rs"]
mod args;
pub(crate) use args::{
    chamfer_arg, chamfer_schema, dimension_arg, drill_schema, fab_property_arg,
    fab_property_schema, length_arg, margin_schema, pad_item_schema, paste_ratio_arg,
    paste_ratio_schema, ratio_clause, round_ratio_arg, round_ratio_schema, DrillArg, OffsetArg,
    AUTHORED_SHAPES,
};

#[path = "pad_spec_clauses.rs"]
mod clauses;
pub(crate) use clauses::read_drill;
use clauses::{
    finite_number, optional_length, read_at, read_fab_property, read_layers, read_pad_drill,
    read_remove_unused_layers, read_shape, read_size, read_zone_connect, Clauses,
};
