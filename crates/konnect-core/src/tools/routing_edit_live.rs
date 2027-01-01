//! `edit_tracks_and_vias` on the board KiCad holds (#37).
//!
//! KiCad can change the result when a commit is published: it puts copper that
//! is connected to a pad, also through other copper, on the net of that pad.
//! Only the board read back afterwards tells, so a success needs that
//! comparison.

use std::collections::{BTreeMap, HashMap};

use konnect_ipc::builders::{any_is, build_track, build_via, pack_any};
use konnect_ipc::client::{IpcOutcomeUnknown, KiCadIpcClient};
use konnect_ipc::gen::kiapi::board::types::{Arc, Net, Track, Via};
use konnect_ipc::gen::kiapi::common::types::{DocumentSpecifier, KiCadObjectType, Kiid};
use prost::Message;
use serde_json::Value;

use super::board_source::BoardSource;
use super::footprint_fields::lock::replace_field;
use super::pcb_rule_areas::to_mm;
use super::pcb_zones::{read_when_ready, BoardText};
use super::routing_edit::{
    differences, done, some_of, stale, NewItem, Plan, Request, Shape, OPERATION,
};
use super::routing_items::members_below;
use crate::mcp::error::ToolErrorKind;
use crate::mcp::protocol::CallToolResult;

/// The version that the behaviour this relies on was measured on.
const MIN_KICAD: (u32, u32, u32) = (10, 0, 8);
const TRACK: &str = "kiapi.board.types.Track";
const ARC: &str = "kiapi.board.types.Arc";
const VIA: &str = "kiapi.board.types.Via";

/// What became of a live edit. Everything after the commit is a value: an error
/// out of the live call is reported as "the board file was not modified".
pub(super) enum LiveOutcome {
    Done(Value),
    Refused(CallToolResult),
    Uncertain { reason: String, new: Vec<String> },
}

/// Stops a commit because the board is not the one that was planned for.
#[derive(Debug)]
struct BoardChanged;

impl std::fmt::Display for BoardChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the board changed during the call")
    }
}

impl std::error::Error for BoardChanged {}

pub(super) fn edit_live(
    client: &KiCadIpcClient,
    document: DocumentSpecifier,
    request: &Request,
) -> anyhow::Result<LiveOutcome> {
    let version = client.get_kicad_version()?;
    if (version.major, version.minor, version.patch) < MIN_KICAD {
        return Ok(LiveOutcome::Refused(too_old(version.full_version)));
    }
    let text = client.document_text_in(document.clone())?;
    let before = BoardText::read_live(&text)?;
    let plan = match request.plan(&before, BoardSource::Live) {
        Ok(plan) => plan,
        Err(refusal) => return Ok(LiveOutcome::Refused(refusal)),
    };
    if plan.is_empty() {
        return Ok(LiveOutcome::Done(done(&plan, &before, &before)));
    }
    let uncertain = |reason: String| {
        Ok(LiveOutcome::Uncertain {
            reason,
            new: plan.adds.iter().map(|(uuid, _)| uuid.clone()).collect(),
        })
    };
    let edit = Edit {
        client,
        document: &document,
    };
    let old = match edit.publish(&before, &plan) {
        Ok(old) => old,
        // First: a stale commit that could not be dropped is both.
        Err(error) if error.downcast_ref::<IpcOutcomeUnknown>().is_some() => {
            return uncertain(format!("KiCad did not confirm the edit ({error:#})"))
        }
        Err(error) if error.downcast_ref::<BoardChanged>().is_some() => {
            let reason = BoardChanged.to_string();
            let refusal = stale("routing".to_string(), &reason, BoardSource::Live);
            return Ok(LiveOutcome::Refused(refusal));
        }
        Err(error) => return Err(error),
    };
    let unread = |error: anyhow::Error| {
        uncertain(format!(
            "KiCad accepted the edit, but the board could not be read back ({error:#})"
        ))
    };
    let text = match read_when_ready(client, &document) {
        Ok(text) => text,
        Err(error) => return unread(error),
    };
    let after = match BoardText::read_live(&text) {
        Ok(after) => after,
        Err(error) => return unread(error),
    };
    let found = differences(&before, &after, &plan);
    if found.other.is_empty() && found.nets.is_empty() {
        return Ok(LiveOutcome::Done(done(&plan, &before, &after)));
    }
    if !found.other.is_empty() {
        return uncertain(format!("on read-back {}", some_of(&found.all())));
    }
    if !can_be_created_again(&before, &plan) {
        return uncertain(format!(
            "on read-back {}. The rest of the edit was done. It was not reversed, because a deleted \
             item was in a group and would not return to it",
            some_of(&found.nets)
        ));
    }
    match edit.reverse(&before, &after, &plan, old) {
        Ok(()) => Ok(LiveOutcome::Refused(reversed(found.nets))),
        Err(error) => uncertain(format!(
            "on read-back {}, and the edit could not be reversed ({error:#})",
            some_of(&found.nets)
        )),
    }
}

/// Whether the deleted items of `plan` can come back as they were: an item made
/// over the API is in no group.
fn can_be_created_again(before: &BoardText, plan: &Plan) -> bool {
    let grouped = members_below(before, |_| true);
    !plan
        .deletes
        .iter()
        .any(|uuid| grouped.contains(uuid.as_str()))
}

struct Edit<'a> {
    client: &'a KiCadIpcClient,
    document: &'a DocumentSpecifier,
}

impl Edit<'_> {
    /// Apply `plan` in one commit. Returns the deleted and edited items as
    /// KiCad had them.
    fn publish(
        &self,
        before: &BoardText,
        plan: &Plan,
    ) -> anyhow::Result<BTreeMap<String, prost_types::Any>> {
        let document = self.document;
        let commit = |client: &KiCadIpcClient| {
            expect_unchanged(client, document, before)?;
            let old = raw_items(client, document, plan)?;
            let edited = plan
                .nets
                .iter()
                .map(|(uuid, net)| with_net(&old[uuid], net))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let new = plan
                .adds
                .iter()
                .map(|(uuid, item)| new_message(uuid, item))
                .collect::<anyhow::Result<Vec<_>>>()?;
            client.delete_items_in(document.clone(), plan.deletes.iter().cloned().collect())?;
            client.update_items_in(document.clone(), edited)?;
            client.create_items_in(document.clone(), new)?;
            Ok(old)
        };
        self.client
            .run_commit_recovering_in(document.clone(), "Edit tracks and vias", commit)
    }

    /// Undo `plan` in a second commit and prove that the board is as `before`.
    fn reverse(
        &self,
        before: &BoardText,
        after: &BoardText,
        plan: &Plan,
        old: BTreeMap<String, prost_types::Any>,
    ) -> anyhow::Result<()> {
        let document = self.document;
        let (deleted, edited): (BTreeMap<_, _>, BTreeMap<_, _>) = old
            .into_iter()
            .partition(|(uuid, _)| plan.deletes.contains(uuid));
        let commit = |client: &KiCadIpcClient| {
            expect_unchanged(client, document, after)?;
            let new = plan.adds.iter().map(|(uuid, _)| uuid.clone()).collect();
            client.delete_items_in(document.clone(), new)?;
            client.update_items_in(document.clone(), edited.into_values().collect())?;
            client.create_items_in(document.clone(), deleted.into_values().collect())
        };
        self.client.run_commit_recovering_in(
            document.clone(),
            "Reverse edit of tracks and vias",
            commit,
        )?;
        let text = read_when_ready(self.client, document)?;
        let now = BoardText::read_live(&text)?;
        let left = differences(before, &now, &Plan::default()).all();
        anyhow::ensure!(left.is_empty(), "{}", some_of(&left));
        Ok(())
    }
}

fn expect_unchanged(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
    board: &BoardText,
) -> anyhow::Result<()> {
    let text = client.document_text_in(document.clone())?;
    if text == board.content() {
        return Ok(());
    }
    let now = BoardText::read_live(&text)?;
    if differences(board, &now, &Plan::default()).all().is_empty() {
        Ok(())
    } else {
        Err(BoardChanged.into())
    }
}

/// The items that `plan` deletes or edits, as KiCad sends them.
fn raw_items(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
    plan: &Plan,
) -> anyhow::Result<BTreeMap<String, prost_types::Any>> {
    if plan.deletes.is_empty() && plan.nets.is_empty() {
        return Ok(BTreeMap::new());
    }
    let kinds = [
        KiCadObjectType::KotPcbTrace,
        KiCadObjectType::KotPcbArc,
        KiCadObjectType::KotPcbVia,
    ];
    let mut items = HashMap::new();
    for item in client.get_items_of_types_in(document.clone(), &kinds)? {
        let bytes = item.value.as_slice();
        let id = if any_is(&item, TRACK) {
            Track::decode(bytes)?.id
        } else if any_is(&item, ARC) {
            Arc::decode(bytes)?.id
        } else if any_is(&item, VIA) {
            Via::decode(bytes)?.id
        } else {
            continue;
        };
        if let Some(id) = id {
            items.insert(id.value, item);
        }
    }
    plan.deletes
        .iter()
        .chain(plan.nets.keys())
        .map(|uuid| {
            let item = items
                .remove(uuid)
                .ok_or_else(|| anyhow::anyhow!("KiCad's API does not list the item {uuid}"))?;
            Ok((uuid.clone(), item))
        })
        .collect()
}

/// KiCad's own message with only the net replaced, by name. KiCad sends fields
/// that our bindings do not know (`free` of a via, the solder mask of a track)
/// and resets them when they are missing.
fn with_net(item: &prost_types::Any, net: &str) -> anyhow::Result<prost_types::Any> {
    let net = named_net(net);
    // The field numbers are those in `board_types.proto`.
    let (tag, field) = if any_is(item, TRACK) {
        let message = Track {
            net,
            ..Default::default()
        };
        (7, message.encode_to_vec())
    } else if any_is(item, ARC) {
        let message = Arc {
            net,
            ..Default::default()
        };
        (8, message.encode_to_vec())
    } else {
        let message = Via {
            net,
            ..Default::default()
        };
        (5, message.encode_to_vec())
    };
    Ok(prost_types::Any {
        type_url: item.type_url.clone(),
        value: replace_field(&item.value, tag, &field)?,
    })
}

fn named_net(name: &str) -> Option<Net> {
    Some(Net {
        code: None,
        name: name.to_string(),
    })
}

fn new_message(uuid: &str, item: &NewItem) -> anyhow::Result<prost_types::Any> {
    let id = Some(Kiid {
        value: uuid.to_string(),
    });
    let net = named_net(&item.net);
    Ok(match &item.shape {
        Shape::Track {
            layer,
            width,
            from,
            to,
        } => {
            let track = build_track(
                &item.net,
                0,
                layer,
                to_mm(*width),
                to_mm(from.0),
                to_mm(from.1),
                to_mm(to.0),
                to_mm(to.1),
            )?;
            pack_any(&Track { id, net, ..track }, TRACK)
        }
        Shape::Via { at, size, drill } => {
            let via = build_via(
                &item.net,
                0,
                to_mm(at.0),
                to_mm(at.1),
                to_mm(*drill),
                to_mm(*size),
            )?;
            pack_any(&Via { id, net, ..via }, VIA)
        }
    })
}

fn reversed(reasons: Vec<String>) -> CallToolResult {
    let message = format!(
        "KiCad did not keep the requested nets, so the edit was published and then reversed; the \
         board was read back and is as before, with two more undo steps. After the edit {}. KiCad \
         puts copper that is connected to a pad, also through other copper, on the net of that \
         pad. Change the pad's net first (edit_component with pad and net), or edit only copper \
         that no pad is connected to.",
        some_of(&reasons)
    );
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: OPERATION.to_string(),
            reasons,
        },
        message,
    )
}

fn too_old(kicad_version: String) -> CallToolResult {
    let (major, minor, patch) = MIN_KICAD;
    let message = format!(
        "Editing tracks and vias on the open board needs KiCad {major}.{minor}.{patch} or newer \
         (the version it was measured on); this is KiCad {kicad_version}. Nothing was changed. \
         Close the board and call again to edit the saved file."
    );
    CallToolResult::error_kind(
        ToolErrorKind::UnsupportedCapability {
            capability: OPERATION.to_string(),
            kicad_version: Some(kicad_version),
        },
        message,
    )
}
