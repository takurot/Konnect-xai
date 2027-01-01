//! Where `add_power_symbol` puts its symbol: a snapped point, or a named pin
//! with the symbol turned so its body extends away from the part (#37 slice
//! A2, `docs/plans/issue-37-power-symbols.md`).

use super::PlacedPower;
use crate::mcp::protocol::CallToolResult;
use crate::tools::sch_connectivity::{analysis_net_name, NetRoot};
use crate::tools::sch_label_rename_guard::SheetNets;
use crate::tools::sch_values::{check_schematic_coord, schematic_coord, SCHEMATIC_COORD_LIMIT_MM};
use crate::tools::sch_wiring::{ambiguous_reference_result, resolve_placed_pin};
use crate::tools::{invalid_arg, require_str, schematic_rotation_arg};
use konnect_sexp::geometry::{round6, snap_point, transform_direction, PinTransform};
use konnect_sexp::schematic::{
    extract_lib_pins_for_placement, extract_symbol_instance, find_lib_symbol, pin_endpoint,
    pin_outward_direction, LibPin, SymbolInstance,
};
use konnect_sexp::SexpNode;
use serde_json::{json, Value};

/// The `direction` values, each with the way the body extends as a Y-up
/// quadrant. `auto` takes the target pin's outward direction.
pub(super) const BODY_DIRECTIONS: [(&str, Option<f64>); 5] = [
    ("auto", None),
    ("right", Some(0.0)),
    ("up", Some(90.0)),
    ("left", Some(180.0)),
    ("down", Some(270.0)),
];

const QUADRANTS: [f64; 4] = [0.0, 90.0, 180.0, 270.0];

pub(super) fn direction_names() -> Vec<&'static str> {
    BODY_DIRECTIONS.iter().map(|(name, _)| *name).collect()
}

pub(crate) enum PowerAnchor {
    /// Snapped to the 1.27 mm grid, with the rotation normalised.
    Point { x: f64, y: f64, rotation: f64 },
    Pin {
        reference: String,
        pin_number: String,
        body: Option<f64>,
    },
}

impl PowerAnchor {
    /// Exactly one anchor, refused before the file is read when the call
    /// gives both, neither, half of one, or the other anchor's option.
    pub(super) fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let given = |key: &str| args.get(key).is_some();
        match (
            given("x") || given("y"),
            given("reference") || given("pin_number"),
        ) {
            (true, true) => Err(invalid_arg(
                "reference",
                "give either x + y (a point) or reference + pin_number (a pin), not both",
            )),
            (false, false) => Err(invalid_arg(
                "x",
                "give either x + y (a point) or reference + pin_number (a pin)",
            )),
            (true, false) if given("direction") => Err(invalid_arg(
                "direction",
                "direction goes with a pin anchor (reference + pin_number); a point takes rotation",
            )),
            (false, true) if given("rotation") => Err(invalid_arg(
                "rotation",
                "a pin anchor turns the symbol by direction; rotation goes with x + y",
            )),
            (true, false) => Self::point(args),
            (false, true) => Ok(Self::Pin {
                reference: non_blank(args, "reference")?,
                pin_number: non_blank(args, "pin_number")?,
                body: body_direction(args)?,
            }),
        }
    }

    fn point(args: &Value) -> Result<Self, CallToolResult> {
        let x = schematic_coord(args, "x")?;
        let y = schematic_coord(args, "y")?;
        let rotation = schematic_rotation_arg(args.get("rotation"), "rotation", Some(0.0))?;
        // Snap like `place_one_component` does for the other two placers. Wires and
        // labels are snapped to this grid, so a power symbol left off it cannot be
        // reached by them: ERC reports the endpoint off grid and the pin
        // unconnected (#662).
        let (x, y) = snap_point(x, y, 1.27);
        // Snapping can carry a point just inside KiCad's range out of it.
        Ok(Self::Point {
            x: check_schematic_coord(x, "x")?,
            y: check_schematic_coord(y, "y")?,
            rotation,
        })
    }

    /// The origin and rotation of the new symbol, and the pin it goes on.
    /// `pins` are the new definition's pins in the unit and body style it is
    /// placed with.
    pub(super) fn place(
        &self,
        tree: &SexpNode,
        lib_id: &str,
        pins: &[LibPin],
    ) -> Result<Placing, CallToolResult> {
        let (reference, pin_number, body) = match self {
            Self::Point { x, y, rotation } => {
                return Ok(Placing {
                    at: (*x, *y),
                    rotation: *rotation,
                    target: None,
                })
            }
            Self::Pin {
                reference,
                pin_number,
                body,
            } => (reference, pin_number, *body),
        };
        let pin = only_pin(lib_id, pins)?;
        Placing::on_pin(
            lib_id,
            pin,
            PinTarget::resolve(&PlacedParts::of(tree), reference, pin_number, body)?,
        )
    }

    pub(super) fn to_json(&self, placing: &Placing) -> Value {
        match (self, &placing.target) {
            (
                Self::Pin {
                    reference,
                    pin_number,
                    ..
                },
                Some(target),
            ) => json!({
                "reference": reference,
                "pin_number": pin_number,
                "direction": target.direction,
            }),
            _ => Value::Null,
        }
    }
}

/// The one pin of a power symbol that goes on a named pin.
pub(super) fn only_pin<'a>(lib_id: &str, pins: &'a [LibPin]) -> Result<&'a LibPin, CallToolResult> {
    let [pin] = pins else {
        return Err(invalid_arg(
            "power_net",
            &format!(
                "{lib_id} has {} pins where it is placed; a pin anchor needs a power symbol \
                 with exactly one",
                pins.len()
            ),
        ));
    };
    Ok(pin)
}

/// Where the new symbol goes.
pub(super) struct Placing {
    pub(super) at: (f64, f64),
    pub(super) rotation: f64,
    pub(super) target: Option<PinTarget>,
}

impl Placing {
    /// `lib_id`, whose one pin is `pin`, with that pin on `target` and its
    /// body extending the way `target` says.
    pub(super) fn on_pin(
        lib_id: &str,
        pin: &LibPin,
        target: PinTarget,
    ) -> Result<Self, CallToolResult> {
        let Some(rotation) = rotation_for(pin.rotation, target.body) else {
            return Err(invalid_arg(
                "power_net",
                &format!(
                    "the pin of {lib_id} is at {} degrees, which no rotation turns to {}",
                    pin.rotation, target.direction
                ),
            ));
        };
        let (dx, dy) = pin_endpoint(pin, turned(rotation));
        let (x, y) = (target.at.0 - dx, target.at.1 - dy);
        // An in-range pin can need an origin out of range, which KiCad
        // would clamp, pulling the pin off its target.
        if [x, y]
            .iter()
            .any(|&v| check_schematic_coord(v, "").is_err())
        {
            return Err(invalid_arg(
                "reference",
                &format!(
                    "the origin of {lib_id} would be at ({}, {}), outside the schematic \
                     coordinate range of +-{SCHEMATIC_COORD_LIMIT_MM} mm; KiCad would clamp it",
                    round6(x),
                    round6(y)
                ),
            ));
        }
        Ok(Self {
            at: (x, y),
            rotation,
            target: Some(target),
        })
    }
}

/// The placed symbols of one sheet, read once for any number of pins.
pub(super) struct PlacedParts<'a> {
    instances: Vec<SymbolInstance>,
    /// The node of each instance.
    nodes: Vec<&'a SexpNode>,
    library: Vec<&'a SexpNode>,
}

impl<'a> PlacedParts<'a> {
    pub(super) fn of(tree: &'a SexpNode) -> Self {
        let (instances, nodes) = tree
            .find_all("symbol")
            .into_iter()
            .filter_map(|node| Some((extract_symbol_instance(node)?, node)))
            .unzip();
        Self {
            instances,
            nodes,
            library: tree
                .find("lib_symbols")
                .map(|node| node.find_all("symbol"))
                .unwrap_or_default(),
        }
    }

    /// The pin numbered `pin_number` in the unit and body style a placement
    /// of `reference` is drawn with, and that placement. Ambiguity and a
    /// missing part are refused before this by `resolve_placed_pin`.
    fn active_pin(&self, reference: &str, pin_number: &str) -> Option<(LibPin, &SymbolInstance)> {
        self.instances
            .iter()
            .zip(&self.nodes)
            .filter(|(instance, _)| is_named(instance, reference))
            .find_map(|(instance, node)| {
                let definition = find_lib_symbol(&self.library, instance)?;
                extract_lib_pins_for_placement(definition, node, instance.unit)
                    .into_iter()
                    .find(|pin| pin.number == pin_number)
                    .map(|pin| (pin, instance))
            })
    }
}

fn is_named(instance: &SymbolInstance, reference: &str) -> bool {
    instance.reference == reference || instance.uuid.as_deref() == Some(reference)
}

/// The pin a pin anchor names, as the sheet places it.
#[derive(Clone)]
pub(super) struct PinTarget {
    pub(super) at: (f64, f64),
    /// The way the new symbol's body extends, a Y-up quadrant.
    pub(super) body: f64,
    direction: &'static str,
    pub(super) hidden: bool,
    pub(super) name: String,
    /// The reference and uuid of the placement that owns the pin.
    pub(super) placement: (String, Option<String>),
}

impl PinTarget {
    pub(super) fn resolve(
        parts: &PlacedParts,
        reference: &str,
        pin_number: &str,
        body: Option<f64>,
    ) -> Result<Self, CallToolResult> {
        if !parts.instances.iter().any(|i| is_named(i, reference)) {
            return Err(invalid_arg(
                "reference",
                &format!("no placed symbol has the reference or uuid '{reference}'"),
            ));
        }
        resolve_placed_pin(&parts.instances, &parts.library, reference, pin_number).map_err(
            |error| {
                ambiguous_reference_result(&error)
                    .unwrap_or_else(|| invalid_arg("pin_number", &error.to_string()))
            },
        )?;
        let Some((pin, instance)) = parts.active_pin(reference, pin_number) else {
            return Err(invalid_arg(
                "pin_number",
                &format!(
                    "pin '{pin_number}' of {reference} is not in the body style it is placed with"
                ),
            ));
        };
        let t = instance.pin_transform();
        let body = body.unwrap_or_else(|| pin_outward_direction(&pin, t));
        let direction = BODY_DIRECTIONS
            .iter()
            .find(|(_, angle)| *angle == Some(body))
            .map_or("right", |(name, _)| name);
        Ok(Self {
            at: pin_endpoint(&pin, t),
            body,
            direction,
            hidden: pin.hidden,
            name: format!("{reference} pin {pin_number}"),
            placement: (instance.reference.clone(), instance.uuid.clone()),
        })
    }

    /// The same pin reached through a wire that ends at `at`.
    pub(super) fn moved_to(self, at: (f64, f64)) -> Self {
        Self { at, ..self }
    }
}

/// The rotation in {0, 90, 180, 270} that turns a power symbol whose pin
/// points into its body at `pin` degrees so that its body extends towards
/// `body`, through the transform every placement uses.
pub(super) fn rotation_for(pin: f64, body: f64) -> Option<f64> {
    QUADRANTS
        .into_iter()
        .find(|&rotation| transform_direction(pin, turned(rotation)) == body)
}

fn turned(rotation: f64) -> PinTransform {
    PinTransform {
        comp_x: 0.0,
        comp_y: 0.0,
        rotation_deg: rotation,
        mirror_x: false,
        mirror_y: false,
    }
}

/// The pins `definition` puts on the sheet in unit 1, body style 1, which is
/// how `add_power_symbol` places it.
pub(super) fn placed_pins(definition: &SexpNode) -> Vec<LibPin> {
    let placement = SexpNode::List(vec![SexpNode::Atom("symbol".to_owned())]);
    extract_lib_pins_for_placement(definition, &placement, 1)
}

fn non_blank(args: &Value, key: &str) -> Result<String, CallToolResult> {
    let value = require_str(args, key)?;
    if value.trim().is_empty() {
        return Err(invalid_arg(key, "must not be blank"));
    }
    Ok(value.to_owned())
}

fn body_direction(args: &Value) -> Result<Option<f64>, CallToolResult> {
    let Some(value) = args.get("direction") else {
        return Ok(None);
    };
    BODY_DIRECTIONS
        .iter()
        .find(|(name, _)| value.as_str() == Some(name))
        .map(|(_, angle)| *angle)
        .ok_or_else(|| {
            invalid_arg(
                "direction",
                &format!("must be one of {}", direction_names().join(", ")),
            )
        })
}

/// The `(power)` symbol of `placed` already on the net at `root` under the
/// name KiCad gives it: its placed Value names the rail, it has the new
/// symbol's scope, and a pin of the new pin's electrical type on that net.
/// Same-name joins count, as KiCad joins them on a sheet.
pub(super) fn already_on_rail<'a>(
    nets: &mut SheetNets,
    placed: &'a [PlacedPower],
    power_net: &str,
    global: bool,
    kind: &str,
    root: NetRoot,
) -> Option<&'a PlacedPower> {
    let rail = analysis_net_name(power_net);
    placed.iter().find(|symbol| {
        analysis_net_name(&symbol.instance.value) == rail
            && symbol.global == global
            && symbol
                .pins
                .iter()
                .any(|pin| pin.kind == kind && nets.root_at(pin.at.0, pin.at.1) == root)
    })
}
