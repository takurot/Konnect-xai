//! `edit_component`'s `pad` and `net`: the net of a placed footprint's pad (#37).
//!
//! Design: `docs/plans/issue-37-pad-net.md`. The live half is
//! `footprint_pad_net.rs`.

use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;
use crate::tools::footprint_fields::pad_net::set_live_pad_net;
use crate::tools::pcb_board::{board_write_route, BoardWrite};
use crate::tools::pcb_components::{persist_board_replacement, persist_failure, ClosedBoardError};
use crate::tools::pcb_saved_reads::{
    footprint_block, leading_tokens, parse_board, saved_footprint, saved_nets, validate_value,
    SavedFootprint,
};
use crate::tools::{invalid_arg, live_board, ToolContext};
use konnect_sexp::net::{net_name, net_ref_for_write, NetRef};
use konnect_sexp::writer::{apply_edits, find_direct_child_blocks_at, read_consistent};
use konnect_sexp::{SexpEdit, SexpNode};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

const WARNING: &str = "The net is edited on the board only: KiCad's 'Update PCB from Schematic' \
     puts the schematic's net back. The copper on the pad keeps its net: check the tracks and vias \
     that touch it, refill the zones and run DRC.";

/// The net asked for; an empty name disconnects the pad.
#[derive(Debug, Clone)]
pub(super) struct PadNetRequest {
    pub reference: String,
    pub pad: String,
    pub net: String,
    pub create_net: bool,
}

/// What an edit did, or would do, to the pads with the requested number.
#[derive(Debug, Default)]
pub(super) struct PadNetChange {
    pub pads_changed: usize,
    /// `None` for a net that the board does not name clearly.
    pub previous_nets: BTreeSet<Option<String>>,
    pub net_created: bool,
}

impl PadNetRequest {
    /// `None` when the call names no part of a pad edit.
    pub(super) fn parse(args: &Value, reference: &str) -> Result<Option<Self>, CallToolResult> {
        let given = |key: &str| args.get(key).filter(|value| !value.is_null());
        let text = |key: &str| match given(key) {
            None => Ok(None),
            Some(Value::String(text)) => validate_value(text)
                .map(|()| Some(text.clone()))
                .map_err(|reason| invalid_arg(key, &reason)),
            Some(_) => Err(invalid_arg(key, "must be a string")),
        };
        let create_net = match given("create_net") {
            None => false,
            Some(Value::Bool(create)) => *create,
            Some(_) => return Err(invalid_arg("create_net", "must be a boolean")),
        };
        let (pad, net) = match (text("pad")?, text("net")?) {
            (Some(pad), Some(net)) => (pad, net),
            (None, None) if !create_net => return Ok(None),
            (None, None) => return Err(invalid_arg("create_net", "needs 'pad' and 'net'")),
            (Some(_), None) => return Err(invalid_arg("net", "is required with 'pad'")),
            (None, Some(_)) => return Err(invalid_arg("pad", "is required with 'net'")),
        };
        if pad.is_empty() {
            return Err(invalid_arg("pad", "must name a pad number"));
        }
        if create_net && net.is_empty() {
            return Err(invalid_arg("create_net", "needs a net name in 'net'"));
        }
        if given("value").is_some() || given("locked").is_some() {
            return Err(invalid_arg(
                "pad",
                "cannot be combined with 'value' or 'locked'; make separate calls",
            ));
        }
        Ok(Some(Self {
            reference: reference.to_string(),
            pad,
            net,
            create_net,
        }))
    }

    /// The requested change, given for each pad with the requested number
    /// whether it can carry a net, and its net.
    pub(super) fn change(
        &self,
        pads: &[(bool, Option<String>)],
    ) -> Result<PadNetChange, CallToolResult> {
        let (pad, reference) = (&self.pad, &self.reference);
        if pads.is_empty() {
            let reason = format!("footprint '{reference}' has no pad '{pad}'");
            return Err(invalid_arg("pad", &reason));
        }
        let nets = pads.iter().filter(|(connects, _)| *connects);
        let nets: Vec<&Option<String>> = nets.map(|(_, net)| net).collect();
        if nets.is_empty() {
            let reason = format!("pad '{pad}' of '{reference}' has no copper that can carry a net");
            return Err(invalid_arg("pad", &reason));
        }
        Ok(PadNetChange {
            pads_changed: nets
                .iter()
                .filter(|net| net.as_deref() != Some(self.net.as_str()))
                .count(),
            previous_nets: nets.into_iter().cloned().collect(),
            net_created: false,
        })
    }

    /// Whether the requested net is new to a board with the nets `names`.
    pub(super) fn is_new_net<'a>(
        &self,
        mut names: impl Iterator<Item = &'a str>,
    ) -> Result<bool, CallToolResult> {
        let new = !self.net.is_empty() && !names.any(|name| name == self.net);
        if new && !self.create_net {
            let reason = format!(
                "no item of this board has the net '{}'. get_nets_list names the nets of the \
                 board; pass create_net: true to make a new one",
                self.net
            );
            return Err(invalid_arg("net", &reason));
        }
        Ok(new)
    }

    pub(super) fn locked(&self) -> CallToolResult {
        let reason = format!("footprint '{}' is locked", self.reference);
        CallToolResult::error_kind(
            ToolErrorKind::PlanBlocked {
                operation: "edit_component".to_string(),
                reasons: vec![reason.clone()],
            },
            format!(
                "The net of pad '{}' was not changed: {reason}. Unlock it with locked: false, \
                 set the net, then lock it again.",
                self.pad
            ),
        )
    }

    /// `body` describes the footprint; this adds what became of the pads.
    fn result(
        &self,
        mut body: Value,
        change: &PadNetChange,
        warning: Option<String>,
    ) -> CallToolResult {
        let changed = change.pads_changed > 0;
        body["pad"] = json!(self.pad);
        body["net"] = json!(self.net);
        body["previous_nets"] = json!(change.previous_nets);
        body["pads_changed"] = json!(change.pads_changed);
        body["net_created"] = json!(change.net_created);
        body["changed"] = json!(changed);
        let warnings: Vec<String> = warning
            .into_iter()
            .chain(changed.then(|| WARNING.to_string()))
            .collect();
        if !warnings.is_empty() {
            body["warning"] = json!(warnings.join(" "));
        }
        CallToolResult::json(&body)
    }
}

/// Set the net of a pad, live or in the saved board.
pub(super) async fn edit_pad_net(
    ctx: &ToolContext,
    board: &Path,
    request: PadNetRequest,
) -> anyhow::Result<CallToolResult> {
    let live_request = request.clone();
    let observed = live_board::observe(ctx, board, move |client, document| {
        set_live_pad_net(client, document, &live_request)
    })
    .await?;
    let what = format!("the net of pad '{}'", request.pad);
    let edited = match board_write_route(board, "pad net edit", observed) {
        BoardWrite::Refused(result) => Err(result),
        BoardWrite::Ipc(outcome) => outcome.held(&request.reference, &what).map(|(fp, change)| {
            let footprint = json!({
                "reference": fp.reference,
                "value": fp.value,
                "footprint": fp.footprint,
                "locked": fp.locked,
                "source": "ipc"
            });
            request.result(footprint, &change, None)
        }),
        BoardWrite::File(reason) => edit_saved_pad_net(board, &request).map(|(fp, change)| {
            let footprint = json!({
                "reference": fp.reference,
                "value": fp.value,
                "footprint": fp.footprint,
                "locked": fp.locked,
                "source": "file",
                "fallback_reason": reason.evidence()
            });
            request.result(footprint, &change, Some(reason.warning()))
        }),
    };
    Ok(edited.unwrap_or_else(|refusal| refusal))
}

// ─── Closed board ─────────────────────────────────────────────────────────────

fn edit_saved_pad_net(
    board: &Path,
    request: &PadNetRequest,
) -> Result<(SavedFootprint, PadNetChange), CallToolResult> {
    let content =
        read_consistent(board).map_err(|e| ClosedBoardError::Io(e.into()).into_result())?;
    let (footprint, change, updated) = plan_pad_net_edit(&content, request)?;
    if let Some(updated) = updated {
        persist_board_replacement(board, &content, &updated)
            .map_err(|error| persist_failure(error).into_result())?;
    }
    Ok((footprint, change))
}

/// The footprint, what changes, and the new board text if anything does.
fn plan_pad_net_edit(
    content: &str,
    request: &PadNetRequest,
) -> Result<(SavedFootprint, PadNetChange, Option<String>), CallToolResult> {
    let unusable = |reason: String| ClosedBoardError::Unusable(reason).into_result();
    let board = parse_board(content).map_err(unusable)?;
    let (start, end) =
        footprint_block(content, &request.reference).map_err(ClosedBoardError::into_result)?;
    let node = konnect_sexp::parse_sexp(&content[start..end])
        .map_err(|error| unusable(error.to_string()))?;
    let footprint = saved_footprint(&node, 0).map_err(unusable)?;

    let named: Vec<&SexpNode> = node
        .find_all("pad")
        .into_iter()
        .filter(|pad| pad_number(pad) == Some(request.pad.as_str()))
        .collect();
    let pads = named
        .iter()
        .map(|pad| (connects(pad), pad_net(pad).map(str::to_string)));
    let mut change = request.change(&pads.collect::<Vec<_>>())?;
    if change.pads_changed == 0 {
        return Ok((footprint, change, None));
    }
    if footprint.locked {
        return Err(request.locked());
    }
    let names = saved_nets(content).map_err(unusable)?;
    let clause = if request.net.is_empty() {
        None
    } else {
        let reference = net_ref_for_write(&board, &request.net).ok_or_else(|| {
            let reason = format!(
                "this board is in the format of KiCad 9 or older and does not declare the net \
                 '{}'; declare it with add_net first",
                request.net
            );
            invalid_arg("net", &reason)
        })?;
        change.net_created = request.is_new_net(names.iter().map(|(name, _)| name.as_str()))?;
        Some(match reference {
            NetRef::ByName(name) => format!("(net {})", konnect_sexp::quoted(&name)),
            NetRef::ById { id, name } => format!("(net {id} {})", konnect_sexp::quoted(&name)),
        })
    };

    let mut edits = Vec::new();
    for (pad_start, pad_end) in find_direct_child_blocks_at(content, start) {
        let block = &content[pad_start..pad_end];
        let target = konnect_sexp::parse_sexp(block).is_ok_and(|pad| {
            is_target(&pad, &request.pad) && pad_net(&pad) != Some(request.net.as_str())
        });
        if target {
            edits.extend(net_clause_edits(block, pad_start, clause.as_deref()));
        }
    }
    let updated = apply_edits(content.to_string(), edits);
    verify_pad_net_edit(
        &board,
        &updated,
        &request.reference,
        &request.pad,
        &request.net,
    )
    .map_err(|reason| {
        unusable(format!(
            "the planned net edit did not read back as requested: {reason}"
        ))
    })?;
    Ok((footprint, change, Some(updated)))
}

/// Edits that leave `clause` as the one net of the pad `block`, which starts
/// at `offset` of the board text.
fn net_clause_edits(block: &str, offset: usize, clause: Option<&str>) -> Vec<SexpEdit> {
    /// What KiCad writes before the net of a pad.
    const BEFORE_NET: [&str; 12] = [
        "at",
        "size",
        "rect_delta",
        "drill",
        "property",
        "layers",
        "remove_unused_layers",
        "keep_end_layers",
        "zone_layer_connections",
        "roundrect_rratio",
        "chamfer_ratio",
        "chamfer",
    ];
    let tokens = leading_tokens(block, usize::MAX);
    let head = |(start, end): (usize, usize)| {
        let node = konnect_sexp::parse_sexp(&block[start..end]).ok()?;
        node.head().map(str::to_string)
    };
    let mut clause = clause;
    let mut edits = Vec::new();
    let mut insert_at = None;
    for &(start, end) in &tokens {
        match head((start, end)).as_deref() {
            Some("net") => edits.push(match clause.take() {
                Some(text) => SexpEdit::replace(offset + start, offset + end, text.to_string()),
                None => {
                    let gap = block[..start].trim_end().len();
                    SexpEdit::delete(offset + gap, offset + end)
                }
            }),
            Some(name) if BEFORE_NET.contains(&name) => insert_at = Some((start, end)),
            _ => {}
        }
    }
    if let (Some(text), Some((start, end))) = (clause, insert_at) {
        let gap = &block[block[..start].trim_end().len()..start];
        edits.push(SexpEdit::insert(offset + end, format!("{gap}{text}")));
    }
    edits
}

fn pad_number(pad: &SexpNode) -> Option<&str> {
    pad.get(1).and_then(SexpNode::as_str)
}

/// KiCad puts nets on copper only, and none on an unplated hole.
fn connects(pad: &SexpNode) -> bool {
    let layers = pad.find("layers").and_then(SexpNode::children);
    pad.get(2).and_then(SexpNode::as_str) != Some("np_thru_hole")
        && layers
            .unwrap_or_default()
            .iter()
            .skip(1)
            .any(|layer| layer.as_str().is_some_and(|layer| layer.ends_with(".Cu")))
}

fn is_target(pad: &SexpNode, number: &str) -> bool {
    pad.head() == Some("pad") && pad_number(pad) == Some(number) && connects(pad)
}

/// The net name of a pad, empty without a net. `None` if the clause gives no
/// name or is not the only one.
fn pad_net(pad: &SexpNode) -> Option<&str> {
    match pad.find_all("net").as_slice() {
        [] => Some(""),
        [net] => net_name(net),
        _ => None,
    }
}

/// Re-read planned board text: every item as in `before`, except that the pads
/// `pad` of `reference` now have `net`.
pub(super) fn verify_pad_net_edit(
    before: &SexpNode,
    updated: &str,
    reference: &str,
    pad: &str,
    net: &str,
) -> Result<(), String> {
    let after = parse_board(updated)?;
    let (before, after) = (
        before.children().unwrap_or_default(),
        after.children().unwrap_or_default(),
    );
    if before.len() != after.len() {
        return Err("the number of board items changed".to_string());
    }
    for (was, is) in before.iter().zip(after) {
        let target = was.head() == Some("footprint")
            && konnect_sexp::board::footprint_reference(was).as_deref() == Some(reference);
        if target {
            footprint_net_difference(was, is, pad, net).map_or(Ok(()), Err)?;
        } else if was != is {
            return Err("another board item changed".to_string());
        }
    }
    Ok(())
}

/// How `after` differs from the footprint `before` with its pads `pad` on `net`.
pub(super) fn footprint_net_difference(
    before: &SexpNode,
    after: &SexpNode,
    pad: &str,
    net: &str,
) -> Option<String> {
    let (before, after) = (
        before.children().unwrap_or_default(),
        after.children().unwrap_or_default(),
    );
    if before.len() != after.len() {
        return Some("the number of clauses of the footprint changed".to_string());
    }
    fn without_net(pad: &SexpNode) -> impl Iterator<Item = &SexpNode> {
        let clauses = pad.children().unwrap_or_default().iter();
        clauses.filter(|clause| clause.head() != Some("net"))
    }
    before.iter().zip(after).find_map(|(was, is)| {
        if !is_target(was, pad) {
            return (was != is).then(|| "another clause of the footprint changed".to_string());
        }
        if !without_net(was).eq(without_net(is)) {
            return Some(format!("more than the net of pad '{pad}' changed"));
        }
        (pad_net(is) != Some(net))
            .then(|| "the board text does not show the requested net".to_string())
    })
}
