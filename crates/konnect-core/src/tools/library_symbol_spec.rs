//! The properties of a library symbol, other than its reference and value:
//! one model for the tool arguments, the `.kicad_sym` writer and its reader
//! (issue #30).

use super::field_name::{collides, FieldName};
use super::invalid_arg;
use crate::mcp::protocol::CallToolResult;
use konnect_sexp::parser::SexpNode;
use serde_json::{json, Map, Value};

pub(super) const KEYWORDS: &str = "ki_keywords";
pub(super) const FP_FILTERS: &str = "ki_fp_filters";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SymbolProperties {
    /// Empty or `Nickname:Footprint`.
    footprint: String,
    datasheet: String,
    description: String,
    keywords: String,
    fp_filters: Vec<String>,
    fields: Vec<(FieldName, String)>,
}

impl SymbolProperties {
    pub(super) fn schema() -> Map<String, Value> {
        let schema = json!({
            "datasheet": { "type": "string", "description": "Datasheet URL or path (default empty). A '~' is written as an empty string — carrying it fails ERC's library-match check." },
            "footprint": { "type": "string", "description": "Default footprint as 'Nickname:Footprint'. Placed symbols start with it." },
            "description": { "type": "string", "description": "Text KiCad's symbol chooser shows and searches." },
            "keywords": { "type": "string", "description": "Space-separated search words (ki_keywords)." },
            "fp_filters": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Footprint name patterns such as 'SOIC*3.9x4.9mm*' that filter KiCad's footprint chooser (ki_fp_filters). No whitespace inside a pattern."
            },
            "fields": {
                "type": "object",
                "additionalProperties": { "type": "string" },
                "description": "User fields as {name: value}, such as MPN or LCSC, written hidden. Reference, Value, Footprint, Datasheet, Description, DNP and ki_* names are refused, as are two names that differ only in case."
            }
        });
        match schema {
            Value::Object(properties) => properties,
            _ => Map::new(),
        }
    }

    pub(super) fn from_args(args: &Value) -> Result<Self, CallToolResult> {
        let text = |field| Ok(text_arg(args, field)?.unwrap_or_default().to_owned());
        Ok(Self {
            footprint: footprint_arg(args)?,
            // `~` is KiCAD's legacy "no datasheet" placeholder. Its library loader
            // normalises it to the empty string and its schematic lib_symbols loader
            // does not, so a symbol carrying `~` never matches its own library copy in
            // ERC. Write the normalised form on both paths.
            datasheet: Some(text("datasheet")?)
                .filter(|datasheet| datasheet != "~")
                .unwrap_or_default(),
            description: text("description")?,
            keywords: text("keywords")?,
            fp_filters: fp_filters_arg(args)?,
            fields: fields_arg(args)?,
        })
    }

    /// The `property` clauses in the order KiCad writes them. KiCad drops an
    /// empty `ki_*` record, so none is written.
    pub(super) fn clauses(&self) -> String {
        let filters = self.fp_filters.join(" ");
        let mandatory = [
            ("Footprint", &self.footprint),
            ("Datasheet", &self.datasheet),
            ("Description", &self.description),
        ];
        let fields = self
            .fields
            .iter()
            .map(|(name, value)| (name.as_str(), value));
        let records = [(KEYWORDS, &self.keywords), (FP_FILTERS, &filters)];
        mandatory
            .into_iter()
            .chain(fields)
            .chain(records.into_iter().filter(|(_, value)| !value.is_empty()))
            .map(|(name, value)| hidden_property(name, value))
            .collect()
    }

    /// The properties `given` names, by the name KiCad stores each under.
    pub(super) fn settings(&self, given: &Value) -> Vec<(String, String)> {
        let filters = self.fp_filters.join(" ");
        let fields = self.fields.iter();
        [
            ("footprint", "Footprint", &self.footprint),
            ("datasheet", "Datasheet", &self.datasheet),
            ("description", "Description", &self.description),
            ("keywords", KEYWORDS, &self.keywords),
            ("fp_filters", FP_FILTERS, &filters),
        ]
        .into_iter()
        .filter(|(argument, _, _)| given.get(argument).is_some())
        .map(|(_, name, value)| (name.to_owned(), value.clone()))
        .chain(fields.map(|(name, value)| (name.as_str().to_owned(), value.clone())))
        .collect()
    }

    /// Read a symbol's own properties. The error names a property that
    /// `clauses` would not have written.
    pub(super) fn from_symbol(symbol: &SexpNode) -> Result<Self, String> {
        let mut properties = Self::default();
        for property in symbol.find_all("property") {
            let text = |index| property.get(index).and_then(SexpNode::as_str);
            let (Some(name), Some(value)) = (text(1), text(2)) else {
                return Err("a property has no name or value".to_owned());
            };
            let value = value.to_owned();
            match name {
                "Reference" | "Value" => {}
                "Footprint" => properties.footprint = value,
                "Datasheet" => properties.datasheet = value,
                "Description" => properties.description = value,
                KEYWORDS => properties.keywords = value,
                FP_FILTERS => {
                    properties.fp_filters = value.split_whitespace().map(str::to_owned).collect();
                }
                _ => properties.fields.push((FieldName::parse(name)?, value)),
            }
        }
        Ok(properties)
    }

    pub(super) fn to_json(&self) -> Value {
        let fields: Map<String, Value> = self
            .fields
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), json!(value)))
            .collect();
        json!({
            "footprint": self.footprint,
            "datasheet": self.datasheet,
            "description": self.description,
            "keywords": self.keywords,
            "fp_filters": self.fp_filters,
            "fields": fields
        })
    }
}

pub(super) fn hidden_property(name: &str, value: &str) -> String {
    let name = konnect_sexp::escaped_string(name);
    let value = konnect_sexp::escaped_string(value);
    format!(
        "\n    (property \"{name}\" \"{value}\" (at 0 0 0) \
         (show_name no) (do_not_autoplace no) (hide yes) \
         (effects (font (size 1.27 1.27))))"
    )
}

/// An optional one-line string. `None` only when the argument is absent.
pub(super) fn text_arg<'a>(
    args: &'a Value,
    field: &str,
) -> Result<Option<&'a str>, CallToolResult> {
    args.get(field)
        .map(|value| one_line(value).map_err(|reason| invalid_arg(field, reason)))
        .transpose()
}

/// A string without control characters, or why `value` is not one.
pub(super) fn one_line(value: &Value) -> Result<&str, &'static str> {
    match value.as_str() {
        None => Err("must be a string"),
        Some(text) if text.chars().any(char::is_control) => {
            Err("must not contain a control character such as a line break")
        }
        Some(text) => Ok(text),
    }
}

fn footprint_arg(args: &Value) -> Result<String, CallToolResult> {
    let footprint = text_arg(args, "footprint")?.unwrap_or_default();
    let is_id = footprint.split_once(':').is_some_and(|(nickname, name)| {
        !nickname.trim().is_empty()
            && !name.trim().is_empty()
            && !name.contains(':')
            && !footprint.contains(['/', '\\', '"'])
    });
    if footprint.is_empty() || is_id {
        return Ok(footprint.to_owned());
    }
    Err(invalid_arg(
        "footprint",
        "must be 'Nickname:Footprint', such as 'Package_SO:SOIC-8_3.9x4.9mm_P1.27mm'",
    ))
}

fn fp_filters_arg(args: &Value) -> Result<Vec<String>, CallToolResult> {
    let Some(value) = args.get("fp_filters") else {
        return Ok(Vec::new());
    };
    let filters = value
        .as_array()
        .ok_or_else(|| invalid_arg("fp_filters", "must be an array of strings"))?;
    filters
        .iter()
        .enumerate()
        .map(|(index, filter)| match one_line(filter) {
            Ok(text) if !text.is_empty() && !text.contains(char::is_whitespace) => {
                Ok(text.to_owned())
            }
            _ => Err(invalid_arg(
                &format!("fp_filters[{index}]"),
                "must be one pattern, a non-empty string without whitespace",
            )),
        })
        .collect()
}

fn fields_arg(args: &Value) -> Result<Vec<(FieldName, String)>, CallToolResult> {
    let refuse = |reason: &str| invalid_arg("fields", reason);
    let Some(value) = args.get("fields") else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_object()
        .ok_or_else(|| refuse("must be an object of {name: value}"))?;
    let mut fields: Vec<(FieldName, String)> = Vec::new();
    for (name, value) in entries {
        let parsed = FieldName::parse(name).map_err(|reason| refuse(&reason))?;
        if let Some((other, _)) = fields
            .iter()
            .find(|(other, _)| collides(other.as_str(), name, name))
        {
            let other = other.as_str();
            return Err(refuse(&format!(
                "'{other}' and '{name}' differ only in case"
            )));
        }
        let value = one_line(value).map_err(|reason| refuse(&format!("'{name}' {reason}")))?;
        fields.push((parsed, value.to_owned()));
    }
    Ok(fields)
}
