//! Title block (title, date, revision, company, comments 1–9) of a schematic
//! sheet file or a board file (#37, `docs/plans/issue-37-title-block.md`).
//!
//! Only the root's `(title_block …)` child is rewritten, in the layout KiCad
//! writes (fields in KiCad's order, empty fields omitted, an empty block
//! dropped), so a written file survives `kicad-cli … upgrade --force`
//! unchanged. Every other byte of the file is kept.

use super::{
    committed_read_fault, get_path, invalid_arg, saved_file_uncertain, CommittedRead, ToolContext,
    ToolDef,
};
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tool;
use konnect_sexp::writer::{
    find_block_with_leading_whitespace, find_direct_child_blocks_at, read_consistent,
    write_atomic_if_unchanged,
};
use konnect_sexp::{parse_sexp, quoted, SexpNode};
use serde_json::{json, Map, Value};
use std::path::Path;

/// Every field, by its argument and response name, in KiCad's file order.
/// A function so the argument parser names each field where it reads it
/// (`schema_parameter_usage` checks that every advertised field is read).
pub(crate) const fn field_names() -> FieldNames {
    [
        "title", "date", "revision", "company", "comment1", "comment2", "comment3", "comment4",
        "comment5", "comment6", "comment7", "comment8", "comment9",
    ]
}

pub(crate) const FIELDS: FieldNames = field_names();

type FieldNames = [&'static str; 13];

/// File tokens of the first four fields; the rest are `(comment N …)`.
const TOKENS: [&str; 4] = ["title", "date", "rev", "company"];
const COMMENT_OFFSET: usize = TOKENS.len();

/// Root children KiCad writes ahead of the title block.
const HEADER: [&str; 6] = [
    "version",
    "generator",
    "generator_version",
    "uuid",
    "general",
    "paper",
];

/// Which KiCad document a call edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Document {
    Schematic,
    Board,
}

impl Document {
    fn argument(self) -> &'static str {
        match self {
            Self::Schematic => "schematic",
            Self::Board => "board",
        }
    }

    fn root(self) -> &'static str {
        match self {
            Self::Schematic => "kicad_sch",
            Self::Board => "kicad_pcb",
        }
    }

    fn operation(self) -> &'static str {
        match self {
            Self::Schematic => "set_schematic_title_block",
            Self::Board => "set_board_title_block",
        }
    }
}

// ─── Tools ────────────────────────────────────────────────────────────────────

fn field_properties(document: Document) -> Value {
    let mut properties = Map::new();
    properties.insert(
        document.argument().to_owned(),
        json!({ "type": "string", "description": format!("Path to the .{} file", document.root()) }),
    );
    for field in FIELDS {
        properties.insert(
            field.to_owned(),
            json!({
                "type": ["string", "null"],
                "description": format!("New {field}; \"\" clears it, null or absent leaves it unchanged")
            }),
        );
    }
    Value::Object(properties)
}

/// `get_schematic_title_block` and `set_schematic_title_block`.
pub(crate) fn schematic_tools() -> Vec<ToolDef> {
    vec![
        tool!(
            "get_schematic_title_block",
            "Read a schematic sheet file's title block: title, date, revision, company and \
             comment1..comment9 (\"\" when absent), and whether the file holds a block. Each \
             sheet file has its own title block; a sub-sheet does not inherit the root's. \
             Reads the saved file (source: \"file\").",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to the .kicad_sch file" }
                },
                "required": ["schematic"]
            }),
            |args, _ctx| async move { handle_get_schematic(args).await }
        ),
        tool!(
            "set_schematic_title_block",
            "Set fields of one schematic sheet file's title block (title, date, revision, \
             company, comment1..comment9). Only given fields change: a string sets it, \"\" \
             clears it, null or absent leaves it. The block belongs to the file, so every \
             instance of a reused sheet shows it and other sheet files are untouched (call \
             once per file). Written in KiCad's own layout after (paper …); every other byte \
             is kept. date is free text (an advisory warns when it is not YYYY-MM-DD); \
             newlines are allowed, other control characters refused; ${VAR} text is stored \
             as given. The same call twice writes nothing (changed: false). A block holding \
             anything else KiCad's title block does not is refused with plan_blocked. \
             KiCad's default frame shows comments 1-4; 5-9 are ${COMMENT5}..${COMMENT9}.",
            json!({
                "type": "object",
                "properties": field_properties(Document::Schematic),
                "required": ["schematic"]
            }),
            |args, _ctx| async move { handle_set_schematic(args).await }
        ),
    ]
}

/// `set_board_title_block`.
pub(crate) fn board_tool() -> ToolDef {
    tool!(
        "set_board_title_block",
        "Set fields of the board's title block (title, date, revision, company, \
         comment1..comment9) in the .kicad_pcb file. Only given fields change: a string \
         sets it, \"\" clears it, null or absent leaves it. File mode only: refused \
         without writing while KiCad holds the board open (close it, or use Page Settings \
         in pcbnew). Written in KiCad's own layout after (paper …); every other byte is \
         kept. date is free text (an advisory warns when it is not YYYY-MM-DD); newlines \
         are allowed, other control characters refused. The same call twice writes \
         nothing (changed: false). Read it back with get_board_info.",
        json!({
            "type": "object",
            "properties": field_properties(Document::Board),
            "required": ["board"]
        }),
        |args, ctx| async move { handle_set_board(args, ctx).await }
    )
    .with_board_access(crate::tools::BoardAccess::ClosedBoardOnly)
}

// ─── Arguments ────────────────────────────────────────────────────────────────

/// The fields a call sets: `Some` replaces (an empty string clears), `None`
/// leaves the stored value.
#[derive(Debug, Clone)]
pub(crate) struct TitleBlockRequest {
    updates: [Option<String>; 13],
}

impl TitleBlockRequest {
    /// Parse the field arguments. Keys other than fields are not looked at;
    /// [`refuse_unknown_keys`] owns those.
    pub(crate) fn parse(args: &Value) -> Result<Self, CallToolResult> {
        let mut updates: [Option<String>; 13] = Default::default();
        for (slot, field) in updates.iter_mut().zip(field_names()) {
            *slot = match args.get(field) {
                None | Some(Value::Null) => None,
                Some(Value::String(value)) => {
                    if value.chars().any(|c| c.is_control() && c != '\n') {
                        return Err(invalid_arg(
                            field,
                            "control characters other than a newline are not allowed",
                        ));
                    }
                    Some(value.clone())
                }
                Some(_) => return Err(invalid_arg(field, "must be a string or null")),
            };
        }
        if updates.iter().all(Option::is_none) {
            return Err(invalid_arg(
                "title",
                &format!("give at least one field to set: {}", FIELDS.join(", ")),
            ));
        }
        Ok(Self { updates })
    }

    fn date(&self) -> Option<&str> {
        self.updates[1].as_deref()
    }
}

/// Refuse any key but `allowed` (and the fields, for a setter).
fn refuse_unknown_keys(args: &Value, allowed: &str, fields: bool) -> Result<(), CallToolResult> {
    let Some(object) = args.as_object() else {
        return Ok(());
    };
    let accepted = |key: &str| key == allowed || fields && FIELDS.contains(&key);
    match object.keys().find(|key| !accepted(key)) {
        Some(key) if fields => Err(invalid_arg(
            key,
            &format!(
                "unknown argument; accepted: {allowed}, {}",
                FIELDS.join(", ")
            ),
        )),
        Some(key) => Err(invalid_arg(
            key,
            &format!("unknown argument; this reader takes only {allowed}"),
        )),
        None => Ok(()),
    }
}

fn document_path(
    args: &Value,
    document: Document,
) -> anyhow::Result<Result<std::path::PathBuf, CallToolResult>> {
    let path = get_path(args, document.argument())?;
    if !konnect_sexp::paths::has_document_extension(&path, document.root()) {
        return Ok(Err(invalid_arg(
            document.argument(),
            &format!("must be a .{} file", document.root()),
        )));
    }
    Ok(Ok(path))
}

// ─── The block in a file ──────────────────────────────────────────────────────

/// The 13 field values; `""` for a field the file does not hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TitleBlock {
    values: [String; 13],
}

impl TitleBlock {
    /// The fields of `content`'s title block, or why they cannot be read.
    #[cfg(test)]
    pub(crate) fn parse_document(content: &str) -> Result<Self, String> {
        for document in [Document::Schematic, Document::Board] {
            match locate(content, document) {
                Ok(Ok(located)) => return Ok(located.fields),
                Ok(Err(Refusal::WrongDocument(_))) => continue,
                Ok(Err(Refusal::Blocked(reason))) => return Err(reason),
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("not a schematic or board".to_owned())
    }

    pub(crate) fn merged(&self, request: &TitleBlockRequest) -> Self {
        let mut values = self.values.clone();
        for (value, update) in values.iter_mut().zip(&request.updates) {
            if let Some(update) = update {
                value.clone_from(update);
            }
        }
        Self { values }
    }

    fn is_empty(&self) -> bool {
        self.values.iter().all(String::is_empty)
    }

    fn to_json(&self) -> Value {
        Value::Object(
            FIELDS
                .iter()
                .zip(&self.values)
                .map(|(field, value)| ((*field).to_owned(), json!(value)))
                .collect(),
        )
    }

    /// Read a `(title_block …)` node, refusing anything KiCad's title block
    /// does not hold rather than dropping it on the next write.
    fn from_node(node: &SexpNode) -> Result<Self, String> {
        let mut values: [Option<String>; 13] = Default::default();
        for child in node.children().unwrap_or(&[]).iter().skip(1) {
            let shown = render(child);
            let (slot, value) = match (child.head(), child.children().map(<[_]>::len)) {
                (Some(tag), Some(2)) if TOKENS.contains(&tag) => (
                    TOKENS.iter().position(|token| *token == tag),
                    string_of(child.get(1)),
                ),
                (Some("comment"), Some(3)) => (
                    child
                        .get(1)
                        .and_then(SexpNode::as_str)
                        .and_then(|n| n.parse::<usize>().ok())
                        .filter(|n| (1..=9).contains(n))
                        .map(|n| COMMENT_OFFSET + n - 1),
                    string_of(child.get(2)),
                ),
                _ => (None, None),
            };
            let (Some(slot), Some(value)) = (slot, value) else {
                return Err(format!(
                    "the title block holds {shown}, which is not a KiCad title block field \
                     (title, date, rev, company, comment 1-9 with a string value); fix it in \
                     KiCad's Page Settings or remove it by hand"
                ));
            };
            if values[slot].is_some() {
                return Err(format!(
                    "the title block holds {} twice ({shown}); KiCad keeps only one",
                    FIELDS[slot]
                ));
            }
            values[slot] = Some(value);
        }
        Ok(Self {
            values: values.map(Option::unwrap_or_default),
        })
    }

    /// The block in KiCad's layout: one child per line, empty fields left out.
    fn format(&self, indent: &str) -> String {
        let inner = if indent.is_empty() {
            "\t".to_owned()
        } else {
            indent.repeat(2)
        };
        let mut block = String::from("(title_block\n");
        for (index, value) in self.values.iter().enumerate() {
            if value.is_empty() {
                continue;
            }
            let child = match TOKENS.get(index) {
                Some(token) => format!("({token} {})", quoted(value)),
                None => format!("(comment {} {})", index - COMMENT_OFFSET + 1, quoted(value)),
            };
            block.push_str(&format!("{inner}{child}\n"));
        }
        block.push_str(indent);
        block.push(')');
        block
    }
}

fn string_of(node: Option<&SexpNode>) -> Option<String> {
    match node? {
        SexpNode::Str(value) | SexpNode::Atom(value) => Some(value.clone()),
        SexpNode::List(_) => None,
    }
}

fn render(node: &SexpNode) -> String {
    match node {
        SexpNode::Atom(atom) => atom.clone(),
        SexpNode::Str(text) => quoted(text),
        SexpNode::List(items) => format!(
            "({})",
            items.iter().map(render).collect::<Vec<_>>().join(" ")
        ),
    }
}

/// Why a file cannot be planned.
enum Refusal {
    WrongDocument(String),
    Blocked(String),
}

impl Refusal {
    fn into_result(self, document: Document) -> CallToolResult {
        match self {
            Self::WrongDocument(reason) => invalid_arg(document.argument(), &reason),
            Self::Blocked(reason) => plan_blocked(document, vec![reason]),
        }
    }
}

fn plan_blocked(document: Document, reasons: Vec<String>) -> CallToolResult {
    let message = format!(
        "{} wrote nothing: {}",
        document.operation(),
        reasons.join("; ")
    );
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: document.operation().to_owned(),
            reasons,
        },
        message,
    )
}

/// Where the block is, or where a new one goes.
struct Located {
    fields: TitleBlock,
    /// Byte span of the existing block.
    block: Option<(usize, usize)>,
    /// End of the last leading header child, where a new block goes.
    anchor: Option<usize>,
}

/// Whitespace from the start of the line to `position`; `None` when anything
/// else precedes it on that line.
fn line_indent(content: &str, position: usize) -> Option<&str> {
    let line_start = content[..position].rfind('\n').map_or(0, |p| p + 1);
    let indent = &content[line_start..position];
    indent
        .bytes()
        .all(|b| b == b' ' || b == b'\t')
        .then_some(indent)
}

fn locate(content: &str, document: Document) -> anyhow::Result<Result<Located, Refusal>> {
    let tree = parse_sexp(content)?;
    if tree.head() != Some(document.root()) || !matches!(tree.get(0), Some(SexpNode::Atom(_))) {
        return Ok(Err(Refusal::WrongDocument(format!(
            "the file is not a {} document",
            document.root()
        ))));
    }
    let root_start = content
        .find('(')
        .ok_or_else(|| anyhow::anyhow!("no root list"))?;
    let children = find_direct_child_blocks_at(content, root_start);
    let head_of = |(start, end): (usize, usize)| {
        let text = &content[start + 1..end];
        let tag_end = text
            .find(|c: char| c.is_whitespace() || c == '(' || c == ')')
            .unwrap_or(text.len());
        text[..tag_end].to_owned()
    };
    let blocks: Vec<(usize, usize)> = children
        .iter()
        .copied()
        .filter(|span| head_of(*span) == "title_block")
        .collect();
    let anchor = children
        .iter()
        .copied()
        .take_while(|span| HEADER.contains(&head_of(*span).as_str()))
        .last()
        .map(|(_, end)| end);
    let (fields, block) = match blocks.as_slice() {
        [] => (TitleBlock::default(), None),
        [span] => {
            let node = parse_sexp(&content[span.0..span.1])?;
            match TitleBlock::from_node(&node) {
                Ok(fields) => (fields, Some(*span)),
                Err(reason) => return Ok(Err(Refusal::Blocked(reason))),
            }
        }
        many => {
            return Ok(Err(Refusal::Blocked(format!(
                "the file holds {} title blocks; KiCad keeps one, so remove the others in \
                 KiCad or by hand",
                many.len()
            ))))
        }
    };
    Ok(Ok(Located {
        fields,
        block,
        anchor,
    }))
}

/// The file with `merged` as its title block, every other byte kept.
fn plan_candidate(content: &str, located: &Located, merged: &TitleBlock) -> Result<String, String> {
    match (located.block, merged.is_empty()) {
        (Some((start, _)), true) => {
            let (from, to) = find_block_with_leading_whitespace(content, start)
                .ok_or_else(|| "the title block is unbalanced".to_owned())?;
            Ok(format!("{}{}", &content[..from], &content[to..]))
        }
        (Some((start, end)), false) => {
            let indent = line_indent(content, start).unwrap_or("\t");
            Ok(format!(
                "{}{}{}",
                &content[..start],
                merged.format(indent),
                &content[end..]
            ))
        }
        (None, true) => Ok(content.to_owned()),
        (None, false) => {
            let anchor = located.anchor.ok_or_else(|| {
                "the file has no (paper …) or other header to place a new title block after; \
                 open and save it in KiCad first"
                    .to_owned()
            })?;
            let anchor_start = content[..anchor].rfind('\n').map_or(0, |p| p + 1);
            let indent = content[anchor_start..]
                .find(|c: char| c != ' ' && c != '\t')
                .map_or("\t", |n| &content[anchor_start..anchor_start + n]);
            Ok(format!(
                "{}\n{indent}{}{}",
                &content[..anchor],
                merged.format(indent),
                &content[anchor..]
            ))
        }
    }
}

/// `content` without its title block (and the whitespace leading it).
fn outside_block(content: &str, located: &Located) -> anyhow::Result<String> {
    Ok(match located.block {
        None => content.to_owned(),
        Some((start, _)) => {
            let (from, to) = find_block_with_leading_whitespace(content, start)
                .ok_or_else(|| anyhow::anyhow!("unbalanced title block"))?;
            format!("{}{}", &content[..from], &content[to..])
        }
    })
}

/// The candidate holds exactly `planned` as its title block and is byte-equal
/// to `before` everywhere else. A failure is a bug in the plan, refused before
/// anything is written.
pub(crate) fn check_plan(
    before: &str,
    candidate: &str,
    planned: &TitleBlock,
) -> anyhow::Result<()> {
    let document = match parse_sexp(before)?.head() {
        Some("kicad_pcb") => Document::Board,
        _ => Document::Schematic,
    };
    let refused = |refusal: Refusal| match refusal {
        Refusal::WrongDocument(reason) | Refusal::Blocked(reason) => anyhow::anyhow!(reason),
    };
    let old = locate(before, document)?.map_err(refused)?;
    let new = locate(candidate, document)?.map_err(refused)?;
    anyhow::ensure!(
        new.fields == *planned && new.block.is_some() != planned.is_empty(),
        "the planned title block did not land as intended"
    );
    anyhow::ensure!(
        outside_block(before, &old)? == outside_block(candidate, &new)?,
        "the plan changed bytes outside the title block"
    );
    Ok(())
}

fn write(document: Document, path: &Path, before: &str, candidate: &str) -> anyhow::Result<()> {
    match document {
        Document::Schematic => {
            konnect_sexp::schematic::write_schematic_if_unchanged(path, before, candidate)?
        }
        Document::Board => write_atomic_if_unchanged(path, before, candidate)?,
    }
    Ok(())
}

/// Re-read the written file and confirm it holds the plan. `Err` is the reason
/// for an uncertain outcome.
pub(crate) fn read_back(
    path: &Path,
    candidate: &str,
    document: Document,
    planned: &TitleBlock,
) -> Result<TitleBlock, String> {
    committed_read_fault(CommittedRead::Reload).map_err(|error| error.to_string())?;
    let committed = read_consistent(path).map_err(|error| error.to_string())?;
    if committed != candidate {
        return Err("the file does not hold the planned bytes".to_owned());
    }
    match locate(&committed, document) {
        Ok(Ok(located)) if located.fields == *planned => Ok(located.fields),
        _ => Err("the title block does not read back as planned".to_owned()),
    }
}

fn is_iso_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    bytes.len() == 10
        && digits(0..4)
        && bytes[4] == b'-'
        && digits(5..7)
        && bytes[7] == b'-'
        && digits(8..10)
        && (1..=12).contains(&date[5..7].parse::<u8>().unwrap_or(0))
        && (1..=31).contains(&date[8..10].parse::<u8>().unwrap_or(0))
}

fn warnings(request: &TitleBlockRequest) -> Vec<String> {
    match request.date() {
        Some(date) if !date.is_empty() && !date.contains("${") && !is_iso_date(date) => {
            vec![format!(
                "date '{date}' is not YYYY-MM-DD, the form KiCad's Page Settings writes; it \
                 was stored as given"
            )]
        }
        _ => Vec::new(),
    }
}

fn response(
    path: &Path,
    changed: &[&str],
    fields: &TitleBlock,
    present: bool,
    warnings: Vec<String>,
) -> Value {
    json!({
        "file": konnect_sexp::paths::display_path(path),
        "source": "file",
        "changed": !changed.is_empty(),
        "changed_fields": changed,
        "title_block": fields.to_json(),
        "title_block_present": present,
        "warnings": warnings,
    })
}

/// Plan, check, write and read back `request` against `before`, the bytes
/// read from `path`.
pub(crate) fn set_title_block(
    path: &Path,
    before: &str,
    document: Document,
    request: &TitleBlockRequest,
) -> anyhow::Result<CallToolResult> {
    Ok(match plan_and_write(path, before, document, request)? {
        Ok(body) => CallToolResult::json(&body),
        Err(error) => error,
    })
}

fn plan_and_write(
    path: &Path,
    before: &str,
    document: Document,
    request: &TitleBlockRequest,
) -> anyhow::Result<Result<Value, CallToolResult>> {
    let located = match locate(before, document)? {
        Ok(located) => located,
        Err(refusal) => return Ok(Err(refusal.into_result(document))),
    };
    let merged = located.fields.merged(request);
    let warnings = warnings(request);
    if merged == located.fields {
        let present = located.block.is_some();
        return Ok(Ok(response(path, &[], &located.fields, present, warnings)));
    }
    let candidate = match plan_candidate(before, &located, &merged) {
        Ok(candidate) => candidate,
        Err(reason) => return Ok(Err(plan_blocked(document, vec![reason]))),
    };
    check_plan(before, &candidate, &merged)?;
    write(document, path, before, &candidate)?;
    let committed = match read_back(path, &candidate, document, &merged) {
        Ok(committed) => committed,
        Err(reason) => {
            return Ok(Err(saved_file_uncertain(
                path,
                document.operation(),
                reason,
            )))
        }
    };
    let changed: Vec<&str> = FIELDS
        .iter()
        .zip(located.fields.values.iter().zip(&committed.values))
        .filter(|(_, (old, new))| old != new)
        .map(|(field, _)| *field)
        .collect();
    let present = !committed.is_empty();
    Ok(Ok(response(path, &changed, &committed, present, warnings)))
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

async fn handle_get_schematic(args: &Value) -> anyhow::Result<CallToolResult> {
    if let Err(error) = refuse_unknown_keys(args, "schematic", false) {
        return Ok(error);
    }
    let path = match document_path(args, Document::Schematic)? {
        Ok(path) => path,
        Err(error) => return Ok(error),
    };
    let content = read_consistent(&path)?;
    let located = match locate(&content, Document::Schematic)? {
        Ok(located) => located,
        Err(Refusal::Blocked(reason)) => {
            return Ok(CallToolResult::error_kind(
                ToolErrorKind::PlanBlocked {
                    operation: "get_schematic_title_block".to_owned(),
                    reasons: vec![reason.clone()],
                },
                format!("get_schematic_title_block: {reason}"),
            ))
        }
        Err(refusal) => return Ok(refusal.into_result(Document::Schematic)),
    };
    Ok(CallToolResult::json(&json!({
        "file": konnect_sexp::paths::display_path(&path),
        "source": "file",
        "title_block": located.fields.to_json(),
        "title_block_present": located.block.is_some(),
    })))
}

async fn handle_set_schematic(args: &Value) -> anyhow::Result<CallToolResult> {
    let (path, request) = match parse_set(args, Document::Schematic)? {
        Ok(parsed) => parsed,
        Err(error) => return Ok(error),
    };
    let before = read_consistent(&path)?;
    set_title_block(&path, &before, Document::Schematic, &request)
}

async fn handle_set_board(args: &Value, ctx: &ToolContext) -> anyhow::Result<CallToolResult> {
    let (path, request) = match parse_set(args, Document::Board)? {
        Ok(parsed) => parsed,
        Err(error) => return Ok(error),
    };
    if let Some(refusal) =
        super::pcb_board::refuse_if_board_open_in_kicad(ctx, &path, "title block").await?
    {
        return Ok(refusal);
    }
    let before = read_consistent(&path)?;
    Ok(
        match plan_and_write(&path, &before, Document::Board, &request)? {
            Ok(mut body) => {
                // Only a write edited the saved file; a no-op claims nothing.
                if body["changed"] == json!(true) {
                    body["warning"] = json!(super::pcb_board::FILE_ONLY_EDIT_WARNING);
                }
                CallToolResult::json(&body)
            }
            Err(error) => error,
        },
    )
}

type Parsed = Result<(std::path::PathBuf, TitleBlockRequest), CallToolResult>;

fn parse_set(args: &Value, document: Document) -> anyhow::Result<Parsed> {
    if let Err(error) = refuse_unknown_keys(args, document.argument(), true) {
        return Ok(Err(error));
    }
    let path = match document_path(args, document)? {
        Ok(path) => path,
        Err(error) => return Ok(Err(error)),
    };
    Ok(TitleBlockRequest::parse(args).map(|request| (path, request)))
}
