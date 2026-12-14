//! `edit_schematic_component`'s `remove_fields` and `rename_fields`: delete or
//! rename a user field on every placed unit of a component, editing only the
//! property block (remove) or its quoted name token (rename), and the power
//! symbol `Value` guard shared with the batch tool (#37,
//! `docs/plans/issue-37-symbol-fields.md`).

use super::invalid_arg;
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use konnect_sexp::parser::SexpNode;
use konnect_sexp::writer::{
    find_block_with_leading_whitespace, find_direct_child_blocks_at, SexpEdit,
};
use konnect_sexp::{escaped_string, parse_sexp};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const REMOVE: &str = "remove_fields";
const RENAME: &str = "rename_fields";

/// KiCad's mandatory symbol fields. KiCad re-creates a missing one on load
/// (verified for `Description` on 10.0.8), so removing one loses its text.
const MANDATORY_FIELDS: [&str; 5] = [
    "Reference",
    "Value",
    "Footprint",
    "Datasheet",
    "Description",
];

fn is_mandatory(name: &str) -> bool {
    MANDATORY_FIELDS
        .iter()
        .any(|field| field.eq_ignore_ascii_case(name))
}

/// `ki_*` keys are KiCad's own library records (keywords, filters, locks).
fn is_kicad_key(name: &str) -> bool {
    name.get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ki_"))
}

/// The requested structural field edits, validated at the boundary.
#[derive(Debug, Default)]
pub(super) struct FieldEditRequest {
    removes: Vec<String>,
    renames: Vec<(String, String)>,
}

impl FieldEditRequest {
    /// `None` when neither argument is present. Takes the two argument
    /// values rather than the whole request so the handler names them.
    pub(super) fn parse(
        remove_fields: Option<&Value>,
        rename_fields: Option<&Value>,
    ) -> Result<Option<Self>, CallToolResult> {
        let removes = match remove_fields {
            None | Some(Value::Null) => None,
            Some(value) => Some(parse_removes(value)?),
        };
        let renames = match rename_fields {
            None | Some(Value::Null) => None,
            Some(value) => Some(parse_renames(value)?),
        };
        if removes.is_none() && renames.is_none() {
            return Ok(None);
        }
        let request = Self {
            removes: removes.unwrap_or_default(),
            renames: renames.unwrap_or_default(),
        };
        request.check_internal_overlaps()?;
        Ok(Some(request))
    }

    /// Rename targets compare case-insensitively, as collisions with existing
    /// fields do: `{MPN: Part, LCSC: part}` would leave two fields that
    /// differ only in case. A pair's own case-only rename is not a chain.
    fn check_internal_overlaps(&self) -> Result<(), CallToolResult> {
        let olds: BTreeSet<&str> = self.renames.iter().map(|(old, _)| old.as_str()).collect();
        let mut news: Vec<&str> = Vec::new();
        for (old, new) in &self.renames {
            if news.iter().any(|seen| seen.eq_ignore_ascii_case(new)) {
                return Err(invalid_arg(
                    RENAME,
                    &format!("two fields cannot both be renamed to '{new}' (any case)"),
                ));
            }
            news.push(new);
            if self
                .renames
                .iter()
                .any(|(other, _)| other != old && other.eq_ignore_ascii_case(new))
            {
                return Err(invalid_arg(
                    RENAME,
                    &format!(
                        "'{new}' is both renamed and a rename target; chains and swaps \
                         are ambiguous, use separate calls"
                    ),
                ));
            }
        }
        for name in &self.removes {
            if olds.contains(name.as_str()) || news.contains(&name.as_str()) {
                return Err(invalid_arg(
                    REMOVE,
                    &format!("'{name}' is also named in rename_fields"),
                ));
            }
        }
        Ok(())
    }

    /// Refuse a name this call also sets through `fields` or moves through
    /// `field_placements`: the order of the two edits would decide the result.
    /// Names compare case-insensitively, as rename collisions do, because a
    /// `fields` entry may create a field next to the renamed one.
    pub(super) fn check_against(
        &self,
        fields: Option<&Map<String, Value>>,
        placements: Option<&Map<String, Value>>,
    ) -> Result<(), CallToolResult> {
        let touched = self.removes.iter().map(|name| (REMOVE, name)).chain(
            self.renames
                .iter()
                .flat_map(|(old, new)| [(RENAME, old), (RENAME, new)]),
        );
        for (argument, name) in touched {
            for (other, map) in [("fields", fields), ("field_placements", placements)] {
                if map.is_some_and(|map| map.keys().any(|key| key.eq_ignore_ascii_case(name))) {
                    return Err(invalid_arg(
                        argument,
                        &format!("'{name}' is also named in {other}; use separate calls"),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn parse_removes(value: &Value) -> Result<Vec<String>, CallToolResult> {
    let Some(items) = value.as_array() else {
        return Err(invalid_arg(REMOVE, "expected an array of field names"));
    };
    if items.is_empty() {
        return Err(invalid_arg(REMOVE, "name at least one field"));
    }
    let mut names = Vec::new();
    for item in items {
        let Some(name) = item.as_str() else {
            return Err(invalid_arg(REMOVE, "every entry must be a string"));
        };
        check_source_name(REMOVE, name)?;
        if names.iter().any(|seen| seen == name) {
            return Err(invalid_arg(REMOVE, &format!("'{name}' is listed twice")));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn parse_renames(value: &Value) -> Result<Vec<(String, String)>, CallToolResult> {
    let Some(map) = value.as_object() else {
        return Err(invalid_arg(
            RENAME,
            "expected an object of {old: new} names",
        ));
    };
    if map.is_empty() {
        return Err(invalid_arg(RENAME, "name at least one field"));
    }
    let mut renames = Vec::new();
    for (old, new) in map {
        let Some(new) = new.as_str() else {
            return Err(invalid_arg(
                RENAME,
                &format!("new name for '{old}' must be a string"),
            ));
        };
        check_source_name(RENAME, old)?;
        check_target_name(new)?;
        if old == new {
            return Err(invalid_arg(
                RENAME,
                &format!("'{old}' is renamed to itself"),
            ));
        }
        renames.push((old.clone(), new.to_owned()));
    }
    Ok(renames)
}

fn check_source_name(argument: &str, name: &str) -> Result<(), CallToolResult> {
    if name.trim().is_empty() {
        return Err(invalid_arg(argument, "field names cannot be empty"));
    }
    if is_mandatory(name) {
        return Err(invalid_arg(
            argument,
            &format!(
                "'{name}' is a mandatory KiCad field and cannot be removed or renamed \
                 (set Value, Footprint and Datasheet through their own arguments)"
            ),
        ));
    }
    if is_kicad_key(name) {
        return Err(invalid_arg(
            argument,
            &format!("'{name}' is a KiCad library key, not a user field"),
        ));
    }
    Ok(())
}

fn check_target_name(name: &str) -> Result<(), CallToolResult> {
    if name.trim().is_empty() {
        return Err(invalid_arg(RENAME, "new field names cannot be empty"));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid_arg(
            RENAME,
            &format!("new field name {name:?} contains a control character"),
        ));
    }
    if is_mandatory(name) {
        return Err(invalid_arg(
            RENAME,
            &format!("'{name}' is a mandatory KiCad field name"),
        ));
    }
    if name.eq_ignore_ascii_case("DNP") {
        return Err(invalid_arg(
            RENAME,
            "use the native 'dnp' attribute instead of a DNP field",
        ));
    }
    if is_kicad_key(name) {
        return Err(invalid_arg(
            RENAME,
            &format!("'{name}' uses KiCad's reserved ki_ prefix"),
        ));
    }
    Ok(())
}

/// One user property of a placed unit, located in the file.
struct UnitProperty {
    name: String,
    value: String,
    /// The block, with its leading indentation and newline, for removal.
    removal: (usize, usize),
    /// The quoted name token.
    name_span: (usize, usize),
}

/// What a bound unit holds: its properties and the field names its variant
/// overrides name, as `(variant, instance path, field)`.
struct UnitFields {
    properties: Vec<UnitProperty>,
    overrides: Vec<(String, String, String)>,
}

impl UnitFields {
    fn find(&self, name: &str) -> Option<&UnitProperty> {
        self.properties
            .iter()
            .find(|property| property.name == name)
    }

    fn overrides_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = String> + 'a {
        self.overrides
            .iter()
            .filter(move |(_, _, field)| field == name)
            .map(|(variant, path, field)| {
                format!("variant '{variant}' at instance {path} overrides '{field}'")
            })
    }
}

/// The span of the quoted string at or after `from`.
fn quoted_span(content: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let start = from + content[from..].find('"')?;
    let mut index = start + 1;
    loop {
        match *bytes.get(index)? {
            b'\\' => index += 2,
            b'"' => return Some((start, index + 1)),
            _ => index += 1,
        }
    }
}

fn read_unit(content: &str, (start, end): (usize, usize)) -> anyhow::Result<UnitFields> {
    let mut properties = Vec::new();
    for (child_start, child_end) in find_direct_child_blocks_at(content, start) {
        let node = parse_sexp(&content[child_start..child_end])?;
        if node.head() != Some("property") {
            continue;
        }
        let private = matches!(node.get(1), Some(SexpNode::Atom(flag)) if flag == "private");
        let offset = usize::from(private);
        let name = node
            .get(1 + offset)
            .and_then(SexpNode::as_str)
            .ok_or_else(|| anyhow::anyhow!("property at byte {child_start} has no name"))?;
        let value = node
            .get(2 + offset)
            .and_then(SexpNode::as_str)
            .unwrap_or_default();
        let after_tag = child_start + "(property".len();
        let name_from = if private {
            after_tag + content[after_tag..].find("private").unwrap_or(0) + "private".len()
        } else {
            after_tag
        };
        let name_span = quoted_span(content, name_from)
            .filter(|&(_, name_end)| name_end <= child_end)
            .ok_or_else(|| anyhow::anyhow!("property '{name}' has no quoted name token"))?;
        let removal = find_block_with_leading_whitespace(content, child_start)
            .ok_or_else(|| anyhow::anyhow!("property '{name}' is unbalanced"))?;
        properties.push(UnitProperty {
            name: name.to_owned(),
            value: value.to_owned(),
            removal,
            name_span,
        });
    }
    let block = parse_sexp(&content[start..end])?;
    let mut overrides = Vec::new();
    for instances in block.find_all("instances") {
        for project in instances.find_all("project") {
            for path in project.find_all("path") {
                let path_name = path.get(1).and_then(SexpNode::as_str).unwrap_or_default();
                for variant in path.find_all("variant") {
                    let variant_name = variant.find_str("name").unwrap_or_default();
                    for field in variant.find_all("field") {
                        if let Some(field_name) = field.find_str("name") {
                            overrides.push((
                                variant_name.to_owned(),
                                path_name.to_owned(),
                                field_name.to_owned(),
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(UnitFields {
        properties,
        overrides,
    })
}

/// Does a field named `new` collide with the `existing` one? Exports and BOM
/// presets compare field names loosely, so names differing only in case
/// collide. `source` is the field being renamed or set, which never collides
/// with itself.
fn collides(existing: &str, new: &str, source: &str) -> bool {
    existing != source && existing.eq_ignore_ascii_case(new)
}

/// A field of the unit at `block` that differs from `name` only in case.
pub(super) fn case_variant(
    content: &str,
    block: (usize, usize),
    name: &str,
) -> anyhow::Result<Option<String>> {
    Ok(read_unit(content, block)?
        .properties
        .into_iter()
        .map(|property| property.name)
        .find(|existing| collides(existing, name, name)))
}

/// The planned edits and what the response reports about them.
#[derive(Debug, Default)]
pub(super) struct FieldEditPlan {
    pub(super) edits: Vec<SexpEdit>,
    pub(super) removed: Vec<(String, usize)>,
    pub(super) renamed: Vec<(String, String, usize)>,
    pub(super) already_absent: Vec<String>,
    pub(super) already_renamed: Vec<(String, String, String)>,
}

impl FieldEditPlan {
    pub(super) fn changes_anything(&self) -> bool {
        !self.edits.is_empty()
    }

    /// Names the committed file must not hold on any bound unit.
    pub(super) fn absent_names(&self) -> Vec<String> {
        self.removed
            .iter()
            .map(|(name, _)| name.clone())
            .chain(self.renamed.iter().map(|(old, _, _)| old.clone()))
            .collect()
    }

    pub(super) fn renames(&self) -> Vec<(String, String)> {
        self.renamed
            .iter()
            .map(|(old, new, _)| (old.clone(), new.clone()))
            .collect()
    }

    pub(super) fn report(&self, result: &mut Value) {
        result["removed_fields"] = self
            .removed
            .iter()
            .map(|(name, units)| json!({"name": name, "units": units}))
            .collect();
        result["renamed_fields"] = self
            .renamed
            .iter()
            .map(|(from, to, units)| json!({"from": from, "to": to, "units": units}))
            .collect();
        result["already_absent"] = json!(self.already_absent);
        result["already_renamed"] = self
            .already_renamed
            .iter()
            .map(|(from, to, value)| json!({"from": from, "to": to, "value": value}))
            .collect();
    }
}

pub(super) fn plan_blocked(operation: &str, reasons: Vec<String>) -> CallToolResult {
    let message = format!("{operation} wrote nothing: {}", reasons.join("; "));
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: operation.to_owned(),
            reasons,
        },
        message,
    )
}

/// Plan the request against the bound unit blocks of `reference`. A
/// `plan_blocked` refusal names `operation`, the tool the caller invoked.
pub(super) fn plan_field_edits(
    content: &str,
    reference: &str,
    blocks: &[(usize, usize)],
    request: &FieldEditRequest,
    operation: &str,
) -> anyhow::Result<Result<FieldEditPlan, CallToolResult>> {
    let units = blocks
        .iter()
        .map(|&block| read_unit(content, block))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut plan = FieldEditPlan::default();
    let mut blocked = Vec::new();

    for name in &request.removes {
        let holders: Vec<&UnitFields> = units
            .iter()
            .filter(|unit| unit.find(name).is_some())
            .collect();
        if holders.is_empty() {
            plan.already_absent.push(name.clone());
            continue;
        }
        blocked.extend(units.iter().flat_map(|unit| unit.overrides_of(name)));
        for unit in &holders {
            let property = unit.find(name).expect("filtered on presence");
            plan.edits
                .push(SexpEdit::delete(property.removal.0, property.removal.1));
        }
        plan.removed.push((name.clone(), holders.len()));
    }

    for (old, new) in &request.renames {
        let holders: Vec<&UnitFields> = units
            .iter()
            .filter(|unit| unit.find(old).is_some())
            .collect();
        if holders.is_empty() {
            match units.iter().find_map(|unit| unit.find(new)) {
                Some(existing) => {
                    plan.already_renamed
                        .push((old.clone(), new.clone(), existing.value.clone()));
                    continue;
                }
                None => {
                    return Ok(Err(invalid_arg(
                        RENAME,
                        &format!("'{reference}' has neither a '{old}' nor a '{new}' field"),
                    )))
                }
            }
        }
        for unit in &units {
            for property in &unit.properties {
                if collides(&property.name, new, old) && !request.removes.contains(&property.name) {
                    blocked.push(format!(
                        "'{reference}' already has a '{}' field; renaming '{old}' to '{new}' \
                         would collide with it",
                        property.name
                    ));
                }
            }
            blocked.extend(unit.overrides_of(old));
            blocked.extend(unit.overrides_of(new));
        }
        let replacement = format!("\"{}\"", escaped_string(new));
        for unit in &holders {
            let property = unit.find(old).expect("filtered on presence");
            plan.edits.push(SexpEdit::replace(
                property.name_span.0,
                property.name_span.1,
                replacement.clone(),
            ));
        }
        plan.renamed.push((old.clone(), new.clone(), holders.len()));
    }

    if !blocked.is_empty() {
        blocked.sort();
        blocked.dedup();
        return Ok(Err(plan_blocked(operation, blocked)));
    }
    Ok(Ok(plan))
}

/// Quoted strings in `content` that name a removed or renamed field as a
/// text variable: `${NAME}` inside the bound unit blocks (KiCad resolves a
/// bare name against the symbol's own fields), or `${REF:NAME}` anywhere.
pub(super) fn text_variable_references(
    content: &str,
    reference: &str,
    blocks: &[(usize, usize)],
    names: &[String],
) -> Vec<String> {
    let escaped_reference = escaped_string(reference);
    let qualified: Vec<String> = names
        .iter()
        .map(|name| format!("${{{escaped_reference}:{}}}", escaped_string(name)))
        .collect();
    let bare: Vec<String> = names
        .iter()
        .map(|name| format!("${{{}}}", escaped_string(name)))
        .collect();
    let mut found = BTreeSet::new();
    let mut search = 0;
    while let Some((start, end)) = quoted_span(content, search) {
        let text = &content[start + 1..end - 1];
        let inside = blocks
            .iter()
            .any(|&(block_start, block_end)| start >= block_start && end <= block_end);
        let names_field = qualified
            .iter()
            .any(|pattern| text.contains(pattern.as_str()))
            || (inside && bare.iter().any(|pattern| text.contains(pattern.as_str())));
        if names_field {
            found.insert(text.to_owned());
        }
        search = end;
    }
    found.into_iter().collect()
}

/// The embedded library symbol a placed unit draws from.
fn library_symbol<'a>(tree: &'a SexpNode, lib_key: &str) -> Option<&'a SexpNode> {
    tree.find("lib_symbols")?
        .find_all("symbol")
        .into_iter()
        .find(|symbol| symbol.get(1).and_then(SexpNode::as_str) == Some(lib_key))
}

/// `(lib_name …)` when present, else `(lib_id …)`, as KiCad resolves it.
fn lib_key(unit: &SexpNode) -> Option<&str> {
    unit.find_str("lib_name")
        .or_else(|| unit.find_str("lib_id"))
}

/// The embedded library symbol's `Value` for the first bound unit, or `None`
/// when no library symbol is embedded.
pub(super) fn library_value(
    content: &str,
    blocks: &[(usize, usize)],
) -> anyhow::Result<Option<String>> {
    let Some(&(start, end)) = blocks.first() else {
        return Ok(None);
    };
    let tree = parse_sexp(content)?;
    let unit = parse_sexp(&content[start..end])?;
    let Some(symbol) = lib_key(&unit).and_then(|key| library_symbol(&tree, key)) else {
        return Ok(None);
    };
    Ok(symbol
        .find_all("property")
        .into_iter()
        .find(|property| property.get(1).and_then(SexpNode::as_str) == Some("Value"))
        .and_then(|property| property.get(2).and_then(SexpNode::as_str))
        .map(str::to_owned))
}

/// Why changing the `Value` of these unit blocks would rename a net: KiCad
/// takes a power symbol's net name from its Value. `None` for ordinary parts.
pub(super) fn power_value_refusal(
    content: &str,
    reference: &str,
    blocks: &[(usize, usize)],
) -> anyhow::Result<Option<String>> {
    let tree = parse_sexp(content)?;
    let mut power = super::is_power_symbol_reference(reference);
    for &(start, end) in blocks {
        let unit = parse_sexp(&content[start..end])?;
        if lib_key(&unit)
            .and_then(|key| library_symbol(&tree, key))
            .is_some_and(|symbol| symbol.find("power").is_some())
        {
            power = true;
        }
    }
    Ok(power.then(|| {
        format!(
            "'{reference}' is a power symbol: its Value is the net it drives, so changing \
             it moves every pin on that rail to another net. Place the other power symbol \
             instead"
        )
    }))
}

/// The batch tool's power guard: matches `reference` across the file (an
/// unannotated `#PWR?` names several symbols) and lets an equal value through.
pub(super) fn power_value_change_refusal(
    content: &str,
    reference: &str,
    new_value: &str,
) -> anyhow::Result<Option<String>> {
    let blocks = super::find_all_symbol_instance_blocks(content, reference);
    if current_values(content, &blocks, "Value")?
        .iter()
        .all(|current| current.as_deref() == Some(new_value))
    {
        return Ok(None);
    }
    power_value_refusal(content, reference, &blocks)
}

/// Each bound unit's current value of `field`, to tell an equal assignment
/// from a change.
pub(super) fn current_values(
    content: &str,
    blocks: &[(usize, usize)],
    field: &str,
) -> anyhow::Result<Vec<Option<String>>> {
    blocks
        .iter()
        .map(|&block| {
            Ok(read_unit(content, block)?
                .find(field)
                .map(|property| property.value.clone()))
        })
        .collect()
}

/// Check the committed document against a field plan: removed and old names
/// absent from every bound unit, and each renamed field placed exactly where
/// the original sat.
pub(super) fn verify_field_plan(
    observed: &Value,
    before: &Value,
    absent: &[String],
    renames: &[(String, String)],
) -> Result<(), String> {
    let before_units: BTreeMap<&str, &Value> = before["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|unit| Some((unit["uuid"].as_str()?, unit)))
        .collect();
    for unit in observed["units"].as_array().into_iter().flatten() {
        for name in absent {
            if unit["fields"].get(name).is_some() {
                return Err(format!(
                    "field '{name}' is still present on unit {}",
                    unit["unit"]
                ));
            }
        }
        let Some(original) = unit["uuid"]
            .as_str()
            .and_then(|uuid| before_units.get(uuid))
        else {
            return Err(format!("unit {} has no pre-edit observation", unit["uuid"]));
        };
        for (old, new) in renames {
            if original["fields"].get(old).is_none() {
                continue;
            }
            if unit["fields"][new] != original["fields"][old]
                || unit["field_placements"][new] != original["field_placements"][old]
            {
                return Err(format!(
                    "renamed field '{new}' on unit {} does not carry '{old}''s value and placement",
                    unit["unit"]
                ));
            }
        }
    }
    Ok(())
}
