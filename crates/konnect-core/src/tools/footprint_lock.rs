//! `edit_component`'s `locked` on the board KiCad holds (#37).
//!
//! Design: `docs/plans/issue-37-footprint-lock.md`. Over IPC a lock changes
//! only by writing the whole footprint back, so this uses the checks of
//! `edit_footprint_fields`.

use super::*;
use crate::tools::pcb_saved_reads::is_lock_clause;
use crate::tools::pcb_zones::read_when_ready;
use kiapi::board::types::{Footprint, Pad};
use kiapi::common::types::{DocumentSpecifier, LockedState};
use konnect_ipc::{types::IpcFootprint, KiCadIpcClient};

const LOCK_OPERATION: &str = "edit_component";
const PAD_TYPE: &str = "kiapi.board.types.Pad";
// Field numbers in `board_types.proto`.
const PAD_LOCKED: u32 = 2;
const FOOTPRINT_LOCKED: u32 = 5;
const FOOTPRINT_DEFINITION: u32 = 6;
const FOOTPRINT_SYMBOL_UNITS: u32 = 21;

/// What became of a live lock edit. Everything after the commit is a value: an
/// error out of the live call may be reported as "not modified".
pub(in crate::tools) enum LockOutcome {
    NotFound,
    Ambiguous,
    Refused(CallToolResult),
    Unverified(String),
    Held {
        footprint: IpcFootprint,
        changed: bool,
    },
}

pub(in crate::tools) fn set_live_lock(
    client: &KiCadIpcClient,
    document: DocumentSpecifier,
    reference: &str,
    locked: bool,
) -> anyhow::Result<LockOutcome> {
    let mut matches = read_footprint_items(client, &document)?;
    matches.retain(|(_, footprint)| reference_of(footprint) == reference);
    let Some((item, before)) = matches.pop() else {
        return Ok(LockOutcome::NotFound);
    };
    if !matches.is_empty() {
        return Ok(LockOutcome::Ambiguous);
    }
    let summary = konnect_ipc::client::footprint_summary(&before);
    match summary.locked {
        None => return Ok(LockOutcome::Refused(lock_state_missing(reference))),
        Some(current) if current == locked => {
            return Ok(LockOutcome::Held {
                footprint: summary,
                changed: false,
            })
        }
        Some(_) => {}
    }
    let Some(kiid) = kiid_of(&before).map(str::to_string) else {
        return Ok(LockOutcome::Refused(lock_blocked(
            reference,
            "KiCad reported the footprint without a KIID",
        )));
    };
    let text = client.save_document_to_string_in(document.clone())?;
    let dropped: &[&str] = if has_field(&item.value, FOOTPRINT_SYMBOL_UNITS)? {
        &["component_classes"]
    } else {
        &["component_classes", "units"]
    };
    if let Some(reason) = loss_diagnostics(&text, dropped)?.get(&kiid) {
        return Ok(LockOutcome::Refused(lock_blocked(reference, reason)));
    }

    let state = if locked {
        LockedState::LsLocked
    } else {
        LockedState::LsUnlocked
    };
    let description = if locked {
        "Lock footprint"
    } else {
        "Unlock footprint"
    };
    let committed = client.run_commit_recovering_in(document.clone(), description, |client| {
        let stale = |reason: String| FieldEditStale {
            reference: reference.to_string(),
            reason,
        };
        let (mut item, current) = read_footprint_item(client, &document, &kiid)?
            .ok_or_else(|| stale("the footprint is no longer on the board".to_string()))?;
        if let Some(reason) = footprint_difference(&before, &current) {
            return Err(stale(reason).into());
        }
        item.value = with_lock(&item.value, state)?;
        send_footprints(client, &document, BTreeMap::from([(kiid.clone(), item)]))
    });
    if let Err(error) = committed {
        return match stale_reason(&error) {
            Some(reason) => Ok(LockOutcome::Refused(lock_stale(reference, &reason))),
            None => Err(error),
        };
    }

    let difference = read_when_ready(client, &document)
        .and_then(|after| Ok((after, read_footprint_item(client, &document, &kiid)?)))
        .and_then(|(after, found)| {
            let Some((_, actual)) = found else {
                return Ok(Some("the footprint is missing".to_string()));
            };
            // KiCad reports the pads of a locked footprint as locked.
            let expected = FootprintInstance {
                locked: state as i32,
                definition: with_pad_locks(before.definition.as_ref(), state)?,
                ..before.clone()
            };
            Ok(lock_text_difference(&text, &after, &kiid, locked)
                .or_else(|| footprint_difference(&expected, &actual)))
        });
    Ok(match difference {
        Ok(None) => LockOutcome::Held {
            footprint: IpcFootprint {
                locked: Some(locked),
                ..summary
            },
            changed: true,
        },
        Ok(Some(reason)) => LockOutcome::Unverified(format!("on read-back {reason}")),
        Err(error) => LockOutcome::Unverified(format!("reading it back failed: {error:#}")),
    })
}

/// Every footprint as KiCad sent it, and decoded.
fn read_footprint_items(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
) -> anyhow::Result<Vec<(prost_types::Any, FootprintInstance)>> {
    let kind = kiapi::common::types::KiCadObjectType::KotPcbFootprint;
    client
        .get_items_in(document.clone(), kind)?
        .into_iter()
        .filter(|item| konnect_ipc::builders::any_is(item, FOOTPRINT_TYPE))
        .map(|item| {
            let footprint = FootprintInstance::decode(item.value.as_slice())
                .map_err(|e| anyhow::anyhow!("KiCad returned an undecodable footprint: {e}"))?;
            Ok((item, footprint))
        })
        .collect()
}

/// The one of [`read_footprint_items`] with the KIID `kiid`.
fn read_footprint_item(
    client: &KiCadIpcClient,
    document: &DocumentSpecifier,
    kiid: &str,
) -> anyhow::Result<Option<(prost_types::Any, FootprintInstance)>> {
    let items = read_footprint_items(client, document)?;
    Ok(items.into_iter().find(|(_, fp)| kiid_of(fp) == Some(kiid)))
}

/// The encoded footprint `message` with its lock set to `state`.
///
/// Edited in place, because KiCad sends fields that our bindings do not know
/// (pad teardrops, embedded files) and would reset them if they were missing.
///
/// KiCad reports a pad as locked when its footprint is (`PAD::IsLocked`), but
/// stores what it is sent as the pad's own lock. So an unlock clears the pads
/// too, and a lock leaves them alone.
pub(super) fn with_lock(message: &[u8], state: LockedState) -> anyhow::Result<Vec<u8>> {
    let lock = FootprintInstance {
        locked: state as i32,
        ..Default::default()
    };
    let message = replace_field(message, FOOTPRINT_LOCKED, &lock.encode_to_vec())?;
    if state == LockedState::LsLocked {
        return Ok(message);
    }
    let footprint = FootprintInstance::decode(message.as_slice())?;
    let definition = FootprintInstance {
        definition: with_pad_locks(footprint.definition.as_ref(), state)?,
        ..Default::default()
    };
    replace_field(&message, FOOTPRINT_DEFINITION, &definition.encode_to_vec())
}

/// `definition` with the lock of each pad set to `state`.
fn with_pad_locks(
    definition: Option<&Footprint>,
    state: LockedState,
) -> anyhow::Result<Option<Footprint>> {
    let lock = Pad {
        locked: state as i32,
        ..Default::default()
    }
    .encode_to_vec();
    let mut definition = definition.cloned();
    let items = definition.iter_mut().flat_map(|d| &mut d.items);
    for item in items.filter(|item| konnect_ipc::builders::any_is(item, PAD_TYPE)) {
        item.value = replace_field(&item.value, PAD_LOCKED, &lock)?;
    }
    Ok(definition)
}

/// The fields of a protobuf `message`: each number with its encoded bytes.
fn fields(message: &[u8]) -> anyhow::Result<Vec<(u32, &[u8])>> {
    use prost::encoding::{decode_key, skip_field, DecodeContext};
    let mut fields = Vec::new();
    let mut rest = message;
    while !rest.is_empty() {
        let start = rest;
        let (tag, wire_type) = decode_key(&mut rest)?;
        skip_field(wire_type, tag, &mut rest, DecodeContext::default())?;
        fields.push((tag, &start[..start.len() - rest.len()]));
    }
    Ok(fields)
}

fn has_field(message: &[u8], tag: u32) -> anyhow::Result<bool> {
    Ok(fields(message)?.iter().any(|(found, _)| *found == tag))
}

/// The protobuf `message` with its field `tag` replaced by the encoded
/// `field`, or `field` added at the end. Every other byte is kept.
pub(super) fn replace_field(message: &[u8], tag: u32, field: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut field = Some(field);
    let mut replaced = Vec::with_capacity(message.len());
    for (found, bytes) in fields(message)? {
        if found == tag {
            replaced.extend(field.take().unwrap_or_default());
        } else {
            replaced.extend(bytes);
        }
    }
    replaced.extend(field.unwrap_or_default());
    Ok(replaced)
}

/// How the board text differs from `before` with only the lock of `kiid` set.
fn lock_text_difference(before: &str, after: &str, kiid: &String, locked: bool) -> Option<String> {
    clause_difference(before, after, [kiid], |_, clause| is_lock_clause(clause)).or_else(|| {
        let held = konnect_sexp::parse_sexp(after).is_ok_and(|root| {
            root.find_all("footprint").into_iter().any(|fp| {
                fp.find_str("uuid").or_else(|| fp.find_str("tstamp")) == Some(kiid)
                    && konnect_sexp::board::footprint_locked(fp) == locked
            })
        });
        (!held).then(|| "the board text does not show the requested lock".to_string())
    })
}

fn lock_state_missing(reference: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::UnsupportedCapability {
            capability: format!("{LOCK_OPERATION}.locked"),
            kicad_version: None,
        },
        format!(
            "KiCad sent no lock state for footprint '{reference}', so the result of a change \
             could not be checked. Nothing was written."
        ),
    )
}

fn lock_blocked(reference: &str, reason: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::PlanBlocked {
            operation: LOCK_OPERATION.to_string(),
            reasons: vec![reason.to_string()],
        },
        format!(
            "The lock of footprint '{reference}' was not changed: {reason}. Change it in KiCad, \
             or close the board and call again."
        ),
    )
}

fn lock_stale(reference: &str, reason: &str) -> CallToolResult {
    CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target: reference.to_string(),
            reason: reason.to_string(),
        },
        format!(
            "The lock of footprint '{reference}' was not changed, because the footprint changed \
             during the call: {reason}. Call again."
        ),
    )
}
