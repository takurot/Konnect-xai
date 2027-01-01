//! The pins of one library symbol, and the edits `edit_library_symbol` makes
//! to them (issue #30). A pin keeps every clause an edit does not name.

use super::pad_edit::{leading_whitespace_start, replace_item};
use super::{
    invalid_library_argument, is_pin_style, pin_is_hidden, pin_item_schema,
    ALLOWED_PIN_ELECTRICAL_TYPES,
};
use crate::mcp::protocol::CallToolResult;
use crate::tools::library_symbol_spec::one_line;
use crate::tools::sch_values::SCHEMATIC_COORD_LIMIT_MM;
use crate::tools::schematic_rotation_arg;
use konnect_schematic_editor::types::fmt_f64;
use konnect_sexp::parser::{parse_sexp, SexpNode};
use konnect_sexp::writer::{apply_edits, find_direct_child_blocks_at, SexpEdit};
use serde_json::{json, Map, Value};

/// The library format of KiCad 9. Older ones write a hidden pin as a bare
/// `hide`, which newer KiCad versions still read.
const HIDE_CLAUSE_FORMAT: f64 = 20241209.0;

const UNIT: &str = "Unit the pin is drawn on, from 1; 0 is shared by every unit. Needed when several units have this number.";
const BODY_STYLE: &str =
    "Body style the pin is drawn on: 1 is the normal one, 2 the alternate (De Morgan).";

pub(super) fn schema() -> Value {
    let create = pin_item_schema("New electrical type.", false);
    let mut set = Map::new();
    for name in ["number", "name", "type", "style", "hide"] {
        let mut property = create["properties"][name].clone();
        if let Some(property) = property.as_object_mut() {
            property.remove("default");
        }
        set.insert(name.to_owned(), property);
    }
    set["style"]["description"] = json!("New graphic style.");
    for (name, description) in [
        (
            "x",
            "Wire end of the pin, in symbol millimetres. Written as given: the body does not follow.",
        ),
        ("y", "As `x`, positive upwards."),
        (
            "angle",
            "Multiple of 90: the direction from the wire end to the body, 0 right, 90 up.",
        ),
        ("length", "Length in millimetres, 0 or more."),
    ] {
        let schema = json!({"type": "number", "description": description});
        set.insert(name.to_owned(), schema);
    }
    json!({
        "type": "array",
        "minItems": 1,
        "description": "Pins to edit. `number` and any of `unit`, `body_style` and `name` select one pin as it is now, and `set` holds what changes.",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "number": { "type": "string", "description": "Present pin number." },
                "unit": { "type": "integer", "minimum": 0, "description": UNIT },
                "body_style": { "type": "integer", "minimum": 0, "description": BODY_STYLE },
                "name": { "type": "string", "description": "Present pin name, when the number repeats within a unit." },
                "set": {
                    "type": "object",
                    "minProperties": 1,
                    "additionalProperties": false,
                    "properties": set
                }
            },
            "required": ["number", "set"]
        }
    })
}

/// A pin as KiCad reads it, lengths in millimetres at KiCad's resolution.
#[derive(Debug, Clone, PartialEq)]
struct Pin {
    unit: u64,
    body_style: u64,
    number: String,
    name: String,
    kind: String,
    style: String,
    x: f64,
    y: f64,
    angle: f64,
    length: f64,
    hide: bool,
}

/// KiCad stores schematic lengths in units of 100 nm.
fn stored_mm(value: f64) -> f64 {
    (value * 1e4).round() / 1e4 + 0.0
}

/// KiCad reads a space in a pin name or number as an underscore.
fn stored_text(text: &str) -> String {
    text.replace(' ', "_")
}

impl Pin {
    /// `None` for a pin KiCad would not load, or of which it would use another
    /// clause than an edit would change.
    fn read(node: &SexpNode, (unit, body_style): (u64, u64)) -> Option<Self> {
        let only = |head: &str| match node.find_all(head)[..] {
            [child] => Some(child),
            _ => None,
        };
        let text = |head: &str| Some(stored_text(only(head)?.get(1)?.as_str()?));
        let at = |index| only("at")?.get_f64(index).map(stored_mm);
        if node.find_all("hide").len() > 1 {
            return None;
        }
        Some(Self {
            unit,
            body_style,
            number: text("number")?,
            name: text("name")?,
            kind: node.get(1)?.as_str()?.to_owned(),
            style: node.get(2)?.as_str()?.to_owned(),
            x: at(1)?,
            y: at(2)?,
            angle: at(3)?,
            length: stored_mm(only("length")?.get_f64(1)?),
            hide: pin_is_hidden(node),
        })
    }

    fn label(&self) -> String {
        format!("pin '{}' of unit {}", self.number, self.unit)
    }

    fn described(&self) -> String {
        format!(
            "unit {}, body style {}, name '{}' at ({}, {})",
            self.unit, self.body_style, self.name, self.x, self.y
        )
    }

    /// Whether KiCad draws both on one placed part.
    fn is_drawn_with(&self, other: &Self) -> bool {
        let shared = |one, other| one == other || one == 0 || other == 0;
        shared(self.unit, other.unit) && shared(self.body_style, other.body_style)
    }

    /// The settings, under the names of the `set` argument.
    fn settings(&self) -> Map<String, Value> {
        let settings = json!({
            "number": self.number,
            "name": self.name,
            "type": self.kind,
            "style": self.style,
            "x": self.x,
            "y": self.y,
            "angle": self.angle,
            "length": self.length,
            "hide": self.hide
        });
        settings.as_object().cloned().unwrap_or_default()
    }

    fn to_json(&self) -> Map<String, Value> {
        let mut pin = self.settings();
        pin.insert("unit".to_owned(), json!(self.unit));
        pin.insert("body_style".to_owned(), json!(self.body_style));
        pin
    }

    /// `source`, which reads as `self`, changed to read as `new`.
    fn rewrite(&self, source: &str, new: &Self, bare_hide: bool) -> Option<String> {
        let mut pin = source.to_owned();
        for (index, old, new) in [(1, &self.kind, &new.kind), (2, &self.style, &new.style)] {
            if old != new {
                pin = replace_item(&pin, index, new)?;
            }
        }
        let quoted = konnect_sexp::quoted;
        for (head, index, changed, value) in [
            ("at", 1, self.x != new.x, fmt_f64(new.x)),
            ("at", 2, self.y != new.y, fmt_f64(new.y)),
            ("at", 3, self.angle != new.angle, fmt_f64(new.angle)),
            ("length", 1, self.length != new.length, fmt_f64(new.length)),
            ("name", 1, self.name != new.name, quoted(&new.name)),
            ("number", 1, self.number != new.number, quoted(&new.number)),
        ] {
            if changed {
                let (start, end) = child(&pin, head)?;
                let clause = replace_item(&pin[start..end], index, &value)?;
                pin.replace_range(start..end, &clause);
            }
        }
        match self.hide == new.hide {
            true => Some(pin),
            false => set_hidden(&pin, new.hide, bare_hide),
        }
    }
}

/// Range of the direct child list of `block` with this head.
fn child(block: &str, head: &str) -> Option<(usize, usize)> {
    find_direct_child_blocks_at(block, 0)
        .into_iter()
        .find(|&(start, end)| parse_sexp(&block[start..end]).is_ok_and(|n| n.head() == Some(head)))
}

fn set_hidden(pin: &str, hide: bool, bare: bool) -> Option<String> {
    let old = child(pin, "hide").or_else(|| {
        let items = super::pad_edit::item_ranges(pin)?.into_iter().skip(3);
        let mut items = items.filter(|&(start, end)| &pin[start..end] == "hide");
        items.next()
    });
    let mut edits: Vec<_> = old
        .map(|(start, end)| SexpEdit::delete(leading_whitespace_start(pin, start), end))
        .into_iter()
        .collect();
    if hide {
        let (start, end) = child(pin, "length")?;
        let clause = match bare {
            true => " hide".to_owned(),
            false => format!(
                "{}(hide yes)",
                &pin[leading_whitespace_start(pin, start)..start]
            ),
        };
        edits.push(SexpEdit::insert(end, clause));
    }
    Some(apply_edits(pin.to_owned(), edits))
}

/// What the `set` of one edit changes.
#[derive(Debug, Default)]
struct PinChange {
    number: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    style: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    angle: Option<f64>,
    length: Option<f64>,
    hide: Option<bool>,
}

impl PinChange {
    fn from_args(set: &Map<String, Value>, path: &str) -> Result<Self, CallToolResult> {
        let refuse = |field: &str, reason: &str| {
            invalid_library_argument(&format!("{path}.{field}"), reason)
        };
        let text = |field: &str| {
            let text = set.get(field).map(|value| match one_line(value)? {
                "~" => Ok(String::new()),
                text => Ok(stored_text(text)),
            });
            text.transpose().map_err(|reason| refuse(field, reason))
        };
        let number = text("number")?;
        if number
            .as_ref()
            .is_some_and(|number| number.replace('_', "").is_empty())
        {
            return Err(refuse("number", "must not be blank"));
        }
        let word = |field: &str, known: fn(&Value) -> bool, reason: &str| {
            let value = set.get(field);
            let value = value.map(|value| value.as_str().filter(|_| known(value)));
            let value = value.map(|word| word.ok_or_else(|| refuse(field, reason)));
            Ok(value.transpose()?.map(str::to_owned))
        };
        let length = |field: &str, minimum: f64| {
            let Some(value) = set.get(field) else {
                return Ok(None);
            };
            match value.as_f64().map(stored_mm) {
                None => Err(refuse(field, "must be a number")),
                Some(mm) if !(minimum..=SCHEMATIC_COORD_LIMIT_MM).contains(&mm) => Err(refuse(
                    field,
                    &format!("must be from {minimum} to {SCHEMATIC_COORD_LIMIT_MM} mm"),
                )),
                Some(mm) => Ok(Some(mm)),
            }
        };
        let angle = set.get("angle").map(|angle| {
            let field = format!("{path}.angle");
            schematic_rotation_arg(Some(angle), &field, None)
        });
        let hide = set.get("hide").map(|hide| {
            hide.as_bool()
                .ok_or_else(|| refuse("hide", "must be a boolean"))
        });
        Ok(Self {
            number,
            name: text("name")?,
            kind: word("type", is_pin_type, "must be one of KiCad's pin types")?,
            style: word("style", is_pin_style, "must be one of KiCad's pin styles")?,
            x: length("x", -SCHEMATIC_COORD_LIMIT_MM)?,
            y: length("y", -SCHEMATIC_COORD_LIMIT_MM)?,
            angle: angle.transpose()?,
            length: length("length", 0.0)?,
            hide: hide.transpose()?,
        })
    }

    fn applied_to(&self, pin: &Pin) -> Pin {
        let text = |new: &Option<String>, old: &String| new.as_ref().unwrap_or(old).clone();
        Pin {
            unit: pin.unit,
            body_style: pin.body_style,
            number: text(&self.number, &pin.number),
            name: text(&self.name, &pin.name),
            kind: text(&self.kind, &pin.kind),
            style: text(&self.style, &pin.style),
            x: self.x.unwrap_or(pin.x),
            y: self.y.unwrap_or(pin.y),
            angle: self.angle.unwrap_or(pin.angle),
            length: self.length.unwrap_or(pin.length),
            hide: self.hide.unwrap_or(pin.hide),
        }
    }
}

fn is_pin_type(value: &Value) -> bool {
    let kind = value.as_str();
    kind.is_some_and(|kind| ALLOWED_PIN_ELECTRICAL_TYPES.contains(&kind))
}

/// One entry of `pins`, validated at the boundary.
#[derive(Debug)]
pub(super) struct PinEdit {
    number: String,
    name: Option<String>,
    unit: Option<u64>,
    body_style: Option<u64>,
    change: PinChange,
}

impl PinEdit {
    pub(super) fn parse(pins: Option<&Value>) -> Result<Vec<Self>, CallToolResult> {
        let Some(pins) = pins.filter(|pins| !pins.is_null()) else {
            return Ok(Vec::new());
        };
        let pins = pins.as_array().filter(|pins| !pins.is_empty());
        let pins = pins.ok_or_else(|| {
            invalid_library_argument("pins", "must be an array with at least one pin edit")
        })?;
        let edits = pins.iter().enumerate();
        edits
            .map(|(index, edit)| Self::from_args(edit, &format!("pins[{index}]")))
            .collect()
    }

    fn from_args(edit: &Value, path: &str) -> Result<Self, CallToolResult> {
        let known = schema();
        let object = |value: Option<&Value>, path: &str, known: &Value| {
            let object = value.and_then(Value::as_object).cloned();
            let object =
                object.ok_or_else(|| invalid_library_argument(path, "must be an object"))?;
            match object.keys().find(|key| known.get(*key).is_none()) {
                Some(key) => Err(invalid_library_argument(path, format!("has no '{key}'"))),
                None => Ok(object),
            }
        };
        let known = &known["items"]["properties"];
        let edit = object(Some(edit), path, known)?;
        let set_path = format!("{path}.set");
        let set = object(edit.get("set"), &set_path, &known["set"]["properties"])?;
        if set.is_empty() {
            return Err(invalid_library_argument(
                &set_path,
                "give at least one setting",
            ));
        }
        let text = |field: &str| {
            let text = edit
                .get(field)
                .map(|value| one_line(value).map(stored_text));
            text.transpose()
                .map_err(|reason| invalid_library_argument(&format!("{path}.{field}"), reason))
        };
        let count = |field: &str| {
            let count = edit.get(field).map(|value| {
                let reason = "must be a whole number, 0 or more";
                let field = format!("{path}.{field}");
                let count = value.as_u64();
                count.ok_or_else(|| invalid_library_argument(&field, reason))
            });
            count.transpose()
        };
        Ok(Self {
            number: text("number")?.ok_or_else(|| {
                invalid_library_argument(&format!("{path}.number"), "missing or not a string")
            })?,
            name: text("name")?,
            unit: count("unit")?,
            body_style: count("body_style")?,
            change: PinChange::from_args(&set, &set_path)?,
        })
    }

    fn selects(&self, pin: &Pin) -> bool {
        self.number == pin.number && self.is_within(pin) && self.has_name(self.name.as_deref(), pin)
    }

    fn is_within(&self, pin: &Pin) -> bool {
        self.unit.is_none_or(|unit| unit == pin.unit)
            && self.body_style.is_none_or(|style| style == pin.body_style)
    }

    fn has_name(&self, name: Option<&str>, pin: &Pin) -> bool {
        name.is_none_or(|name| name == pin.name)
    }

    /// Whether `pin` is what an earlier run of this edit left.
    fn is_done_on(&self, pin: &Pin) -> bool {
        let number = self.change.number.as_ref().unwrap_or(&self.number);
        let name = self.change.name.as_deref().or(self.name.as_deref());
        *number == pin.number
            && self.is_within(pin)
            && self.has_name(name, pin)
            && self.change.applied_to(pin) == *pin
    }

    /// The index of the one pin this edit is for, or why there is none.
    fn target(&self, pins: &[Pin]) -> Result<usize, String> {
        let matching = |test: &dyn Fn(&Pin) -> bool| -> Vec<usize> {
            (0..pins.len())
                .filter(|&index| test(&pins[index]))
                .collect()
        };
        let selected = matching(&|pin| self.selects(pin));
        let found = match selected.is_empty() {
            true => matching(&|pin| self.is_done_on(pin)),
            false => selected,
        };
        if let [index] = found[..] {
            return Ok(index);
        }
        let number = &self.number;
        let candidates = match found.is_empty() {
            true => matching(&|pin| pin.number == *number),
            false => found.clone(),
        };
        let candidates = candidates.iter().map(|&index| pins[index].described());
        let candidates = candidates.collect::<Vec<_>>().join("; ");
        Err(match (found.is_empty(), candidates.is_empty()) {
            (true, true) => format!("no pin has the number '{number}'"),
            (true, false) => format!(
                "no pin '{number}' matches the given unit, body_style and name; there is {candidates}"
            ),
            (false, _) => format!(
                "'{number}' names more than one pin, so give unit, body_style or name: {candidates}"
            ),
        })
    }
}

/// Every pin of `symbol` in file order, `None` where `Pin::read` has none.
fn read_pins(symbol: &SexpNode) -> Vec<Option<Pin>> {
    let name = symbol.get(1).and_then(SexpNode::as_str).unwrap_or_default();
    let mut pins = Vec::new();
    for child in symbol.children().unwrap_or_default() {
        match child.head() {
            // KiCad gives a pin outside any unit to the first one.
            Some("pin") => pins.push(Pin::read(child, (1, 1))),
            Some("symbol") => {
                let place = unit_and_body_style(child, name);
                let read = |pin: &SexpNode| Pin::read(pin, place?);
                pins.extend(child.find_all("pin").into_iter().map(read));
            }
            _ => {}
        }
    }
    pins
}

/// From a unit's name, `<symbol>_<unit>_<body style>`.
fn unit_and_body_style(unit: &SexpNode, symbol: &str) -> Option<(u64, u64)> {
    let suffix = unit.get(1)?.as_str()?.strip_prefix(symbol)?;
    let (unit, body_style) = suffix.strip_prefix('_')?.split_once('_')?;
    Some((unit.parse().ok()?, body_style.parse().ok()?))
}

/// The ranges in `block` of the pins `read_pins` gives, in the same order.
fn pin_ranges(block: &str) -> Vec<(usize, usize)> {
    let lists = |block: &str, offset: usize| {
        let children = find_direct_child_blocks_at(block, 0).into_iter();
        let children = children.filter_map(|(start, end)| {
            let head = parse_sexp(&block[start..end]).ok()?.head()?.to_owned();
            Some((head, (start + offset, end + offset)))
        });
        children.collect::<Vec<_>>()
    };
    let mut ranges = Vec::new();
    for (head, (start, end)) in lists(block, 0) {
        match head.as_str() {
            "pin" => ranges.push((start, end)),
            "symbol" => {
                let pins = lists(&block[start..end], start).into_iter();
                ranges.extend(
                    pins.filter(|(head, _)| head == "pin")
                        .map(|(_, range)| range),
                );
            }
            _ => {}
        }
    }
    ranges
}

/// The pin edits of one call, and what every pin is to be after them.
#[derive(Debug, Default)]
pub(super) struct PinPlan {
    pub(super) edits: Vec<SexpEdit>,
    /// Before the edits. Empty without pin edits, as `targets` is.
    before: Vec<Pin>,
    /// The pin each edit is for, in the order of the call.
    targets: Vec<usize>,
    expected: Vec<Option<Pin>>,
}

impl PinPlan {
    /// Plan `edits` on the symbol in `block`, in a library of this `format`, or
    /// say why each cannot be made.
    pub(super) fn new(
        block: &str,
        symbol: &SexpNode,
        edits: &[PinEdit],
        format: Option<f64>,
    ) -> Result<Self, Vec<String>> {
        let held = read_pins(symbol);
        if edits.is_empty() {
            let expected = held;
            return Ok(Self {
                expected,
                ..Self::default()
            });
        }
        let ranges = pin_ranges(block);
        let before: Option<Vec<Pin>> = held.into_iter().collect();
        let Some(before) = before.filter(|pins| pins.len() == ranges.len()) else {
            return Err(vec![
                "a pin of this symbol has a clause missing, repeated or malformed, so its pins \
                 cannot be edited safely; fix it in KiCad's symbol editor"
                    .to_owned(),
            ]);
        };
        let mut reasons = Vec::new();
        let mut targets: Vec<Option<usize>> = Vec::new();
        let mut after = before.clone();
        for (index, edit) in edits.iter().enumerate() {
            match edit.target(&before) {
                Err(reason) => {
                    reasons.push(format!("pins[{index}]: {reason}"));
                    targets.push(None);
                }
                Ok(target) => {
                    if let Some(first) = targets.iter().position(|other| *other == Some(target)) {
                        let pin = before[target].label();
                        reasons.push(format!("pins[{first}] and pins[{index}] both edit {pin}"));
                    }
                    targets.push(Some(target));
                    after[target] = edit.change.applied_to(&before[target]);
                }
            }
        }
        // Without every target, `after` is not what the call asks for.
        if reasons.is_empty() {
            reasons = taken_numbers(symbol, &before, &after);
            reasons.extend(unrepeatable(edits, &after));
        }
        if !reasons.is_empty() {
            return Err(reasons);
        }
        let bare_hide = format.is_some_and(|format| format < HIDE_CLAUSE_FORMAT);
        let mut planned = Vec::new();
        for (&(start, end), (old, new)) in ranges.iter().zip(before.iter().zip(&after)) {
            if old == new {
                continue;
            }
            match old.rewrite(&block[start..end], new, bare_hide) {
                Some(pin) => planned.push(SexpEdit::replace(start, end, pin)),
                None => reasons.push(format!("{} has a form that cannot be edited", old.label())),
            }
        }
        if !reasons.is_empty() {
            return Err(reasons);
        }
        Ok(Self {
            edits: planned,
            before,
            targets: targets.into_iter().flatten().collect(),
            expected: after.into_iter().map(Some).collect(),
        })
    }

    /// The pins of `symbol` that are not as planned.
    pub(super) fn disagreements(&self, symbol: &SexpNode) -> Vec<String> {
        let observed = read_pins(symbol);
        if observed.len() != self.expected.len() {
            let (planned, held) = (self.expected.len(), observed.len());
            return vec![format!("the number of pins ({held} instead of {planned})")];
        }
        let pairs = self.expected.iter().zip(&observed);
        let wrong = pairs.filter(|(expected, observed)| expected != observed);
        let label = |(expected, _): (&Option<Pin>, _)| match expected {
            Some(pin) => pin.label(),
            None => "a malformed pin".to_owned(),
        };
        wrong.map(label).collect()
    }

    /// The edited pins as `symbol`, read from the file, has them.
    pub(super) fn report(&self, symbol: Option<&SexpNode>) -> PinReport {
        let held = symbol.map(read_pins).unwrap_or_default();
        let mut report = PinReport::default();
        for &target in &self.targets {
            let (Some(Some(pin)), old) = (held.get(target), &self.before[target]) else {
                continue;
            };
            let mut shown = pin.to_json();
            if pin == old {
                report.unchanged.push(json!(shown));
                continue;
            }
            let now = pin.settings();
            let was = old.settings().into_iter();
            let was: Map<_, _> = was.filter(|(name, value)| now[name] != *value).collect();
            if ["x", "y", "number"]
                .iter()
                .any(|name| was.contains_key(*name))
            {
                report.moved.push(pin.number.clone());
            }
            if was.contains_key("x") || was.contains_key("y") {
                let others = held
                    .iter()
                    .enumerate()
                    .filter(|&(index, _)| index != target);
                let touched = others
                    .filter_map(|(_, other)| other.as_ref())
                    .filter(|other| {
                        pin.is_drawn_with(other) && (other.x, other.y) == (pin.x, pin.y)
                    });
                let touched: Vec<&str> = touched.map(|other| other.number.as_str()).collect();
                if !touched.is_empty() {
                    shown.insert("same_point_as".to_owned(), json!(touched));
                }
            }
            shown.insert("was".to_owned(), json!(was));
            report.changed.push(json!(shown));
        }
        report
    }
}

/// What a call did to the pins it named.
#[derive(Default)]
pub(super) struct PinReport {
    pub(super) changed: Vec<Value>,
    pub(super) unchanged: Vec<Value>,
    /// Numbers of the pins a wire on a placed part could lose.
    pub(super) moved: Vec<String>,
}

/// Why new numbers in `after` cannot be given.
fn taken_numbers(symbol: &SexpNode, before: &[Pin], after: &[Pin]) -> Vec<String> {
    if symbol.find_str("duplicate_pin_numbers_are_jumpers") == Some("yes") {
        return Vec::new();
    }
    let taken = |index: &usize| {
        let (old, new) = (&before[*index], &after[*index]);
        let mut others = (0..after.len()).filter(|other| other != index);
        old.number != new.number
            && others
                .any(|other| after[other].number == new.number && after[other].is_drawn_with(new))
    };
    let reason = |index: usize| {
        format!(
            "{} cannot become '{}': another pin drawn with it has that number, and the symbol \
             does not allow a number twice",
            before[index].label(),
            after[index].number
        )
    };
    (0..after.len()).filter(taken).map(reason).collect()
}

/// Why `edits` would change `after`, their own result, once more: a repeated
/// swap undoes the first one.
fn unrepeatable(edits: &[PinEdit], after: &[Pin]) -> Vec<String> {
    let edits = edits.iter().enumerate();
    let again = edits.filter_map(|(index, edit)| {
        let pin = &after[edit.target(after).ok()?];
        (edit.change.applied_to(pin) != *pin).then(|| {
            format!(
                "pins[{index}] would change {} as well if this call were repeated. To swap two \
                 pins, swap their names and types and select both by number and unit; otherwise \
                 use separate calls",
                pin.label()
            )
        })
    });
    again.collect()
}
