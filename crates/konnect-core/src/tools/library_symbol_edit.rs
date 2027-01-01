//! `edit_library_symbol`: set, remove and rename properties of one symbol in a
//! `.kicad_sym`, and edit its pins (issue #30). The whole call is planned on the
//! symbol's text and checked, then written once. Only that symbol's own
//! `property` and `pin` clauses change.

use super::pad_edit::{item_ranges, leading_whitespace_start, replace_item};
use super::symbol_pins::{self, PinEdit, PinPlan};
use super::{
    descendants_of, extends_chain, invalid_library_argument, parse_library_document,
    require_library_extension,
};
use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tools::field_name::{collides, is_kicad_key, is_mandatory};
use crate::tools::library_symbol_spec::{hidden_property, SymbolProperties, FP_FILTERS, KEYWORDS};
use crate::tools::sch_field_edit::{
    collect_field_edits, plan_blocked, text_variable_references, CollectedFieldEdits,
    FieldEditPlan, FieldEditRequest,
};
use crate::tools::{get_path, require_str, ToolContext};
use konnect_sexp::parser::{parse_sexp, SexpNode};
use konnect_sexp::writer::{
    apply_edits, find_direct_child_blocks_at, read_consistent, write_atomic_if_unchanged, SexpEdit,
};
use konnect_sexp::SexpError;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

const OPERATION: &str = "edit_library_symbol";
const DESCRIPTION: &str = "Description";
/// Where KiCad 7 and older keep the description. KiCad 10 still reads it.
const LEGACY_DESCRIPTION: &str = "ki_description";
/// The library format of KiCad 10, which no longer reads a `~` datasheet as an
/// empty one.
const KICAD_10_FORMAT: f64 = 20251024.0;

const PLACED_SYMBOLS: &str = "Parts already on a schematic did not change. update_symbols_from_library refreshes their definition, and edit_schematic_component sets their fields.";
const MOVED_PINS: &str = "Wires attach at pin positions, so update_symbols_from_library refuses a symbol whose pins moved unless allow_pin_moves is true. Reconnect the moved_pins afterwards.";

pub(super) fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "library_path": { "type": "string", "description": "Path to .kicad_sym library file" },
            "symbol_name": { "type": "string", "description": "Name of the symbol to edit" },
            "properties": {
                "type": "object",
                "additionalProperties": false,
                "properties": SymbolProperties::schema(),
                "description": "Properties to set. Omitted ones stay as they are, and an empty value clears one. A property the symbol already has keeps its position and visibility."
            },
            "remove_fields": {
                "type": "array",
                "minItems": 1,
                "items": { "type": "string" },
                "description": "User fields to delete."
            },
            "rename_fields": {
                "type": "object",
                "minProperties": 1,
                "additionalProperties": { "type": "string" },
                "description": "User fields to rename as {old: new}, keeping value, position and visibility."
            },
            "pins": symbol_pins::schema()
        },
        "required": ["library_path", "symbol_name"]
    })
}

/// What one call asks for, validated at the boundary.
#[derive(Debug)]
pub(super) struct SymbolEdit {
    /// Property name as KiCad stores it, and its new text.
    settings: Vec<(String, String)>,
    fields: FieldEditRequest,
    pins: Vec<PinEdit>,
}

impl SymbolEdit {
    pub(super) fn from_args(args: &Value) -> Result<Self, CallToolResult> {
        let refuse = |reason: &str| invalid_library_argument("properties", reason);
        let given = args.get("properties").filter(|value| !value.is_null());
        let settings = match given {
            None => Vec::new(),
            Some(given) => {
                let known = SymbolProperties::schema();
                let entries = given
                    .as_object()
                    .ok_or_else(|| refuse("must be an object"))?;
                if let Some(name) = entries.keys().find(|name| !known.contains_key(*name)) {
                    return Err(refuse(&format!(
                        "has no '{name}'; user fields go in 'fields'"
                    )));
                }
                SymbolProperties::from_args(given)?.settings(given)
            }
        };
        let fields = FieldEditRequest::parse(args.get("remove_fields"), args.get("rename_fields"))?;
        let pins = PinEdit::parse(args.get("pins"))?;
        if settings.is_empty() && fields.is_none() && pins.is_empty() {
            return Err(refuse(
                "give at least one property to set, or use remove_fields, rename_fields or pins",
            ));
        }
        let fields = fields.unwrap_or_default();
        let set = given.and_then(|given| given["fields"].as_object());
        fields.check_against(set, None)?;
        Ok(Self {
            settings,
            fields,
            pins,
        })
    }
}

/// A symbol's own properties by name. KiCad never writes a name twice, so a
/// second value marks a file this tool will not edit under that name.
type Properties = BTreeMap<String, Vec<String>>;

/// The name and text of a `property` node, and the text's index in it.
fn property_text(property: &SexpNode) -> Option<(&str, &str, usize)> {
    let private = matches!(property.get(1), Some(SexpNode::Atom(flag)) if flag == "private");
    let value_at = 2 + usize::from(private);
    let text = |index| property.get(index).and_then(SexpNode::as_str);
    Some((text(value_at - 1)?, text(value_at).unwrap_or(""), value_at))
}

fn own_properties(symbol: &SexpNode) -> Properties {
    let mut properties = Properties::new();
    for (name, value, _) in symbol
        .find_all("property")
        .into_iter()
        .filter_map(property_text)
    {
        properties
            .entry(name.to_owned())
            .or_default()
            .push(value.to_owned());
    }
    properties
}

fn symbol_name(symbol: &SexpNode) -> &str {
    symbol.get(1).and_then(SexpNode::as_str).unwrap_or_default()
}

fn is_user_field(name: &str) -> bool {
    !is_mandatory(name) && !is_kicad_key(name)
}

/// The text `symbol` itself gives `name`, as KiCad reads it from `library`.
/// KiCad shows the parent's value for an empty built-in property, while an
/// empty user field hides the parent's.
fn own_text(library: &SexpNode, symbol: &SexpNode, name: &str) -> Option<String> {
    let mut own = own_properties(symbol);
    let text = match name {
        DESCRIPTION | LEGACY_DESCRIPTION => own
            .remove(DESCRIPTION)
            .or_else(|| own.remove(LEGACY_DESCRIPTION)),
        _ => own.remove(name),
    }?
    .swap_remove(0);
    let format = library.find("version").and_then(|node| node.get_f64(1));
    let placeholder =
        name == "Datasheet" && text == "~" && format.is_some_and(|format| format < KICAD_10_FORMAT);
    (is_user_field(name) || !(text.is_empty() || placeholder)).then_some(text)
}

/// The one edit a call makes, computed before anything is written.
#[derive(Debug)]
pub(super) struct SymbolEditPlan {
    symbol: String,
    candidate: String,
    changed: bool,
    expected: Properties,
    set: Vec<String>,
    unchanged: Vec<String>,
    fields: FieldEditPlan,
    pins: PinPlan,
    text_references: Vec<String>,
}

impl SymbolEditPlan {
    #[cfg(test)]
    pub(super) fn candidate(&self) -> &str {
        &self.candidate
    }

    /// Names whose value this call changes on the symbol.
    fn changed_names(&self) -> Vec<&str> {
        let removed = self.fields.removed.iter().map(|(name, _)| name);
        let renamed = self.fields.renamed.iter();
        let renamed = renamed.flat_map(|(old, new, _)| [old, new]);
        self.set
            .iter()
            .chain(removed)
            .chain(renamed)
            .map(String::as_str)
            .collect()
    }

    /// What of the symbol in `library` is not as planned.
    fn disagreements(&self, library: &SexpNode) -> Vec<String> {
        let symbols = library.find_all("symbol");
        let mut named = symbols
            .iter()
            .filter(|symbol| symbol_name(symbol) == self.symbol);
        let (Some(symbol), None) = (named.next(), named.next()) else {
            return vec![format!("the symbol '{}' itself", self.symbol)];
        };
        let observed = own_properties(symbol);
        let names = self.expected.keys().chain(observed.keys());
        let mut names: Vec<String> = names
            .filter(|name| self.expected.get(*name) != observed.get(*name))
            .map(|name| format!("'{name}'"))
            .collect();
        names.sort();
        names.dedup();
        names.extend(self.pins.disagreements(symbol));
        names
    }

    /// The result as `library`, read from the file, shows it.
    fn response(&self, path: &Path, library: &SexpNode) -> Value {
        let symbol = find_symbol(library, &self.symbol);
        let own = symbol.map(own_properties).unwrap_or_default();
        let properties: serde_json::Map<String, Value> = own
            .into_iter()
            .map(|(name, mut values)| (name, json!(values.swap_remove(0))))
            .collect();
        let changed = self.changed_names();
        let inherited: Vec<Value> = symbol
            .map(|symbol| {
                let chain = extends_chain(library, symbol);
                changed
                    .iter()
                    .filter(|name| own_text(library, symbol, name).is_none())
                    .filter_map(|name| {
                        let from = |parent: &&SexpNode| {
                            let value = own_text(library, parent, name)?;
                            Some(json!({"name": name, "value": value, "from": symbol_name(parent)}))
                        };
                        chain[1..].iter().find_map(from)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let descendants = descendants_of(library, &self.symbol);
        let derived: Vec<Value> = descendants
            .iter()
            .copied()
            .filter_map(|derived| {
                let own = changed
                    .iter()
                    .filter(|name| own_text(library, derived, name).is_some());
                let own: Vec<_> = own.collect();
                (!own.is_empty()).then(|| json!({"name": symbol_name(derived), "own_copies": own}))
            })
            .collect();
        let pins = self.pins.report(symbol);
        let sharing = descendants
            .iter()
            .copied()
            .filter(|_| !pins.changed.is_empty());
        let placed = match pins.moved.is_empty() {
            true => PLACED_SYMBOLS.to_owned(),
            false => format!("{PLACED_SYMBOLS} {MOVED_PINS}"),
        };
        let removed = self.fields.removed.iter().map(|(name, _)| name);
        let renamed = self.fields.renamed.iter();
        let renamed = renamed.map(|(from, to, _)| json!({"from": from, "to": to}));
        let already_renamed = self.fields.already_renamed.iter();
        let already_renamed = already_renamed
            .map(|(from, to, value)| json!({"from": from, "to": to, "value": value}));
        json!({
            "success": true,
            "symbol": self.symbol,
            "library": path,
            "changed": self.changed,
            "set_fields": self.set,
            "unchanged_fields": self.unchanged,
            "removed_fields": removed.collect::<Vec<_>>(),
            "renamed_fields": renamed.collect::<Vec<_>>(),
            "already_absent": self.fields.already_absent,
            "already_renamed": already_renamed.collect::<Vec<_>>(),
            "properties": properties,
            "extends": symbol.and_then(|symbol| symbol.find_str("extends")),
            "inherited_fields": inherited,
            "derived_symbols": derived,
            "text_variable_references": self.text_references,
            "changed_pins": pins.changed,
            "unchanged_pins": pins.unchanged,
            "moved_pins": pins.moved,
            "pins_shared_with": sharing.map(symbol_name).collect::<Vec<_>>(),
            "placed_symbols": placed
        })
    }
}

fn find_symbol<'a>(library: &'a SexpNode, name: &str) -> Option<&'a SexpNode> {
    let mut symbols = library.find_all("symbol").into_iter();
    symbols.find(|symbol| symbol_name(symbol) == name)
}

/// Byte range of the one top-level symbol called `name`.
fn symbol_block(content: &str, root: usize, name: &str) -> Result<(usize, usize), CallToolResult> {
    let blocks: Vec<_> = find_direct_child_blocks_at(content, root)
        .into_iter()
        .filter(|&(start, end)| {
            parse_sexp(&content[start..end])
                .is_ok_and(|node| node.head() == Some("symbol") && symbol_name(&node) == name)
        })
        .collect();
    match blocks[..] {
        [block] => Ok(block),
        [] => Err(invalid_library_argument(
            "symbol_name",
            format!("'{name}' is not a symbol in this library"),
        )),
        _ => Err(invalid_library_argument(
            "symbol_name",
            format!("the library defines '{name}' more than once"),
        )),
    }
}

/// Why the requested edit cannot be made. Empty when it can.
struct Refusals<'a> {
    library: &'a SexpNode,
    name: &'a str,
    own: &'a Properties,
    /// The symbols `name` extends, nearest first.
    parents: &'a [&'a SexpNode],
    /// Those and the symbols that extend `name`.
    relatives: Vec<&'a SexpNode>,
    reasons: Vec<String>,
}

impl Refusals<'_> {
    fn refuse_repeated(&mut self, name: &str) {
        if self.own.get(name).is_some_and(|values| values.len() > 1) {
            self.reasons.push(format!(
                "'{}' has more than one '{name}' property, so which to edit is unclear; fix it \
                 in KiCad's symbol editor",
                self.name
            ));
        }
    }

    /// The parent that gives the symbol a field it has no copy of.
    fn owner(&self, name: &str) -> Option<&str> {
        let mut parents = self.parents.iter();
        let owner = parents.find(|parent| own_text(self.library, parent, name).is_some())?;
        Some(symbol_name(owner))
    }

    fn refuse_inherited(&mut self, name: &str) -> bool {
        let reason = self.owner(name).map(|owner| {
            format!(
                "not_own_field: '{}' has no '{name}' of its own, it shows the one of '{owner}'; \
                 edit '{owner}' instead",
                self.name
            )
        });
        let refused = reason.is_some();
        self.reasons.extend(reason);
        refused
    }

    /// A derived symbol shows its parent's fields next to its own, so a name
    /// differing only in case would appear twice on one part.
    fn refuse_case_variant(&mut self, new: &str) {
        for relative in &self.relatives {
            let properties = own_properties(relative);
            let mut names = properties.keys();
            if let Some(name) = names.find(|name| collides(name, new, new)) {
                self.reasons.push(format!(
                    "'{new}' differs only in case from '{name}' of '{}', and '{}' and '{}' are \
                     related by extends",
                    symbol_name(relative),
                    self.name,
                    symbol_name(relative)
                ));
            }
        }
    }
}

/// Plan `edit` for the symbol `name` of the library text `content`.
pub(super) fn plan_edit(
    content: &str,
    name: &str,
    edit: &SymbolEdit,
) -> anyhow::Result<Result<SymbolEditPlan, CallToolResult>> {
    let located = parse_library_document(content, "kicad_symbol_lib", "library_path")
        .and_then(|(library, root)| Ok((symbol_block(content, root, name)?, library)));
    let ((start, end), library) = match located {
        Ok(located) => located,
        Err(error) => return Ok(Err(error)),
    };
    let block = &content[start..end];
    let symbol = parse_sexp(block)?;
    let own = own_properties(&symbol);
    let chain = extends_chain(&library, &symbol);
    let mut refusals = Refusals {
        library: &library,
        name,
        own: &own,
        parents: &chain[1..],
        relatives: chain[1..]
            .iter()
            .copied()
            .chain(descendants_of(&library, name))
            .collect(),
        reasons: Vec::new(),
    };

    let CollectedFieldEdits {
        mut plan,
        blocked,
        missing,
    } = collect_field_edits(block, name, &[(0, block.len())], &edit.fields)?;
    refusals.reasons.extend(blocked);
    for field in &plan.already_absent {
        refusals.refuse_inherited(field);
    }
    for (old, new) in &missing {
        if !refusals.refuse_inherited(old) {
            let reason = format!("'{name}' has neither a '{old}' nor a '{new}' field");
            refusals.reasons.push(reason);
        }
    }
    for (old, _, _) in &plan.already_renamed {
        refusals.refuse_inherited(old);
    }
    for (field, _) in &plan.removed {
        refusals.refuse_repeated(field);
    }
    for (old, new, _) in &plan.renamed {
        refusals.refuse_repeated(old);
        refusals.refuse_case_variant(new);
    }

    let mut set = Vec::new();
    let mut unchanged = Vec::new();
    for (field, value) in &edit.settings {
        let field = match field == DESCRIPTION && own.contains_key(LEGACY_DESCRIPTION) {
            true if own.contains_key(DESCRIPTION) => {
                refusals.reasons.push(format!(
                    "'{name}' has both a '{DESCRIPTION}' and a '{LEGACY_DESCRIPTION}' property; \
                     fix it in KiCad's symbol editor"
                ));
                continue;
            }
            true => LEGACY_DESCRIPTION,
            false => field,
        };
        refusals.refuse_repeated(field);
        let held = own.get(field).map(|values| values[0].as_str());
        if held.is_none() && is_user_field(field) {
            let mut names = own.keys();
            if let Some(other) = names.find(|other| collides(other, field, field)) {
                let reason = format!("'{name}' already has a '{other}' field, which differs from '{field}' only in case");
                refusals.reasons.push(reason);
            }
            refusals.refuse_case_variant(field);
        }
        // KiCad reads an absent built-in property as an empty one.
        let same = match held {
            Some(held) => held == value,
            None => value.is_empty() && !is_user_field(field),
        };
        match same {
            true => unchanged.push(field.to_owned()),
            false => set.push((field.to_owned(), value.clone())),
        }
    }
    let pins = match symbol.find("extends") {
        Some(_) if !edit.pins.is_empty() => {
            let root = chain.last().copied().unwrap_or(&symbol);
            let owner = root.find_str("extends").unwrap_or(symbol_name(root));
            Err(vec![format!(
                "not_own_pins: '{name}' takes its pins from '{owner}'; edit '{owner}' instead"
            )])
        }
        _ => {
            let format = library.find("version").and_then(|node| node.get_f64(1));
            PinPlan::new(block, &symbol, &edit.pins, format)
        }
    };
    let mut pins = pins.unwrap_or_else(|reasons| {
        refusals.reasons.extend(reasons);
        PinPlan::default()
    });
    if !refusals.reasons.is_empty() {
        let mut reasons = refusals.reasons;
        reasons.sort();
        reasons.dedup();
        return Ok(Err(plan_blocked(OPERATION, reasons)));
    }

    let mut expected = own;
    for (field, _) in &plan.removed {
        expected.remove(field);
    }
    for (old, new, _) in &plan.renamed {
        let values = expected.remove(old).unwrap_or_default();
        expected.insert(new.clone(), values);
    }
    let mut edits = std::mem::take(&mut plan.edits);
    edits.append(&mut pins.edits);
    let mut edited = apply_edits(block.to_owned(), edits);
    for (field, value) in &set {
        edited = set_property(&edited, field, value)?;
        match removes_record(field, value) {
            true => expected.remove(field),
            false => expected.insert(field.clone(), vec![value.clone()]),
        };
    }

    // `${NAME}` no longer resolves to a field that is gone.
    let text_references =
        text_variable_references(&edited, name, &[(0, edited.len())], &plan.absent_names());

    let changed = edited != block;
    let plan = SymbolEditPlan {
        symbol: name.to_owned(),
        candidate: format!("{}{edited}{}", &content[..start], &content[end..]),
        changed,
        expected,
        set: set.into_iter().map(|(field, _)| field).collect(),
        unchanged,
        fields: plan,
        pins,
        text_references,
    };
    let verified = parse_library_document(&plan.candidate, "kicad_symbol_lib", "library_path")
        .and_then(|(library, _)| {
            let wrong = plan.disagreements(&library);
            if wrong.is_empty() {
                return Ok(());
            }
            let wrong = wrong.join(", ");
            Err(invalid_library_argument(
                "library_path",
                format!("the edited symbol would not read back as requested ({wrong}); nothing was written"),
            ))
        });
    Ok(verified.map(|()| plan))
}

/// KiCad keeps no empty `ki_*` keyword or filter record.
fn removes_record(name: &str, value: &str) -> bool {
    value.is_empty() && [KEYWORDS, FP_FILTERS].contains(&name)
}

/// The direct child lists of `symbol` with their ranges.
fn children(symbol: &str) -> anyhow::Result<Vec<((usize, usize), SexpNode)>> {
    find_direct_child_blocks_at(symbol, 0)
        .into_iter()
        .map(|(start, end)| Ok(((start, end), parse_sexp(&symbol[start..end])?)))
        .collect()
}

/// `symbol` with the property `name` holding `value`: its text replaced, its
/// record deleted, or a hidden property added where KiCad would write it.
fn set_property(symbol: &str, name: &str, value: &str) -> anyhow::Result<String> {
    let children = children(symbol)?;
    let existing = children.iter().find_map(|(range, node)| {
        let (found, _, value_at) =
            property_text(node).filter(|_| node.head() == Some("property"))?;
        (found == name).then_some((*range, value_at))
    });
    let edit = match existing {
        Some(((start, end), _)) if removes_record(name, value) => {
            SexpEdit::delete(leading_whitespace_start(symbol, start), end)
        }
        Some(((start, end), value_at)) => {
            let text = konnect_sexp::quoted(value);
            let property = replace_item(&symbol[start..end], value_at, &text)
                .ok_or_else(|| anyhow::anyhow!("property '{name}' has no text to replace"))?;
            SexpEdit::replace(start, end, property)
        }
        None => {
            let rank = clause_rank("property", name);
            let before = children.iter().rev().find(|(_, node)| {
                let name = property_text(node).map_or("", |(name, _, _)| name);
                clause_rank(node.head().unwrap_or_default(), name) <= rank
            });
            let clause = hidden_property(name, value);
            match before {
                Some(&((start, end), _)) => {
                    let separator = &symbol[leading_whitespace_start(symbol, start)..start];
                    SexpEdit::insert(end, format!("{separator}{}", clause.trim_start()))
                }
                None => {
                    let named = item_ranges(symbol).and_then(|items| Some(items.get(1)?.1));
                    let end = named.ok_or_else(|| anyhow::anyhow!("the symbol has no name"))?;
                    SexpEdit::insert(end, clause)
                }
            }
        }
    };
    Ok(apply_edits(symbol.to_owned(), vec![edit]))
}

/// The order KiCad writes a symbol's clauses in: attributes, the mandatory
/// properties, user fields, `ki_*` records, then units and embedded files.
fn clause_rank(head: &str, name: &str) -> u8 {
    match (head, name) {
        ("symbol" | "embedded_fonts" | "embedded_files", _) => u8::MAX,
        ("property", "Reference") => 1,
        ("property", "Value") => 2,
        ("property", "Footprint") => 3,
        ("property", "Datasheet") => 4,
        ("property", DESCRIPTION | LEGACY_DESCRIPTION) => 5,
        ("property", KEYWORDS) => 7,
        ("property", FP_FILTERS) => 8,
        ("property", name) if is_kicad_key(name) => 9,
        ("property", _) => 6,
        _ => 0,
    }
}

/// Write the planned library, unless the file no longer holds `content`.
pub(super) fn commit(path: &Path, content: &str, plan: &SymbolEditPlan) -> anyhow::Result<()> {
    Ok(write_atomic_if_unchanged(path, content, &plan.candidate)?)
}

/// The library as read back after the write, when it holds what was planned.
pub(super) fn published(
    path: &Path,
    plan: &SymbolEditPlan,
    observed: Result<String, SexpError>,
) -> Result<SexpNode, CallToolResult> {
    let uncertain = |reason: String| {
        let message = format!("{OPERATION} wrote '{}', but {reason}", path.display());
        CallToolResult::error_kind(
            ToolErrorKind::MutationOutcomeUncertain {
                operation: OPERATION.to_owned(),
                path: path.display().to_string(),
                reason,
            },
            message,
        )
    };
    let observed = observed.map_err(|error| uncertain(format!("it cannot be read: {error}")))?;
    let (library, _) = parse_library_document(&observed, "kicad_symbol_lib", "library_path")
        .map_err(|_| uncertain("it is no longer a symbol library".to_owned()))?;
    let wrong = plan.disagreements(&library);
    if !wrong.is_empty() {
        let wrong = wrong.join(", ");
        return Err(uncertain(format!("these are not as requested: {wrong}")));
    }
    Ok(library)
}

pub(super) async fn handle_edit_library_symbol(
    args: &Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let path = get_path(args, "library_path")?;
    let request = require_library_extension(&path, "kicad_sym", "library_path").and_then(|()| {
        Ok((
            require_str(args, "symbol_name")?,
            SymbolEdit::from_args(args)?,
        ))
    });
    let (name, edit) = match request {
        Ok(request) => request,
        Err(error) => return Ok(error),
    };
    let content = read_consistent(&path)?;
    let plan = match plan_edit(&content, name, &edit)? {
        Ok(plan) => plan,
        Err(error) => return Ok(error),
    };
    let observed = match plan.changed {
        true => {
            commit(&path, &content, &plan)?;
            read_consistent(&path)
        }
        false => Ok(content),
    };
    Ok(match published(&path, &plan, observed) {
        Ok(library) => CallToolResult::json(&plan.response(&path, &library)),
        Err(error) => error,
    })
}
