//! Which names a user field may take, in a schematic or a symbol library
//! (#37, #30).

/// KiCad's mandatory symbol fields. KiCad re-creates a missing one on load
/// (verified for `Description` on 10.0.8), so removing one loses its text.
const MANDATORY_FIELDS: [&str; 5] = [
    "Reference",
    "Value",
    "Footprint",
    "Datasheet",
    "Description",
];

pub(super) fn is_mandatory(name: &str) -> bool {
    MANDATORY_FIELDS
        .iter()
        .any(|field| field.eq_ignore_ascii_case(name))
}

/// `ki_*` keys are KiCad's own library records (keywords, filters, locks).
pub(super) fn is_kicad_key(name: &str) -> bool {
    name.get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ki_"))
}

/// Does a field named `new` collide with the `existing` one? Exports and BOM
/// presets compare field names loosely, so names differing only in case
/// collide. `source` is the field being renamed or set, which never collides
/// with itself.
pub(super) fn collides(existing: &str, new: &str, source: &str) -> bool {
    existing != source && existing.eq_ignore_ascii_case(new)
}

/// A name a new user field may take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FieldName(String);

impl FieldName {
    /// The error says why the name is refused.
    pub(super) fn parse(name: &str) -> Result<Self, String> {
        if name.trim().is_empty() {
            return Err("new field names cannot be empty".to_owned());
        }
        if name.chars().any(char::is_control) {
            return Err(format!(
                "new field name {name:?} contains a control character"
            ));
        }
        if is_mandatory(name) {
            return Err(format!("'{name}' is a mandatory KiCad field name"));
        }
        if name.eq_ignore_ascii_case("DNP") {
            return Err("use the native 'dnp' attribute instead of a DNP field".to_owned());
        }
        if is_kicad_key(name) {
            return Err(format!("'{name}' uses KiCad's reserved ki_ prefix"));
        }
        Ok(Self(name.to_owned()))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}
