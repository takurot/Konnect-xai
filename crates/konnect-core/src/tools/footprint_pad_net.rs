//! `edit_component`'s `pad` and `net` on the board KiCad holds (#37).
//!
//! Design: `docs/plans/issue-37-pad-net.md`.

use super::lock::{
    fields, lock_state_missing, one_footprint, replace_field, FootprintEdit, LiveEdit,
    EDIT_OPERATION, FOOTPRINT_DEFINITION, PAD_TYPE,
};
use super::*;
use crate::tools::pad_net::{footprint_net_difference, PadNetChange, PadNetRequest};
use kiapi::board::types::{Net, Pad, PadType};
use kiapi::common::types::DocumentSpecifier;
use konnect_ipc::{types::IpcNet, KiCadIpcClient};

/// The first KiCad that this was measured on. KiCad 9 reads a net by its code.
const PAD_NET_MIN_KICAD: (u32, u32, u32) = (10, 0, 8);
// Field numbers in `board_types.proto` and `google/protobuf/any.proto`.
const PAD_NET: u32 = 4;
const DEFINITION_ITEMS: u32 = 11;
const ANY_VALUE: u32 = 2;

pub(in crate::tools) fn set_live_pad_net(
    client: &KiCadIpcClient,
    document: DocumentSpecifier,
    request: &PadNetRequest,
) -> anyhow::Result<LiveEdit<PadNetChange>> {
    let (item, before) = match one_footprint(client, &document, &request.reference)? {
        Ok(found) => found,
        Err(outcome) => return Ok(outcome),
    };
    let mut pads = Vec::new();
    for pad in pads_of(&before)? {
        if pad.number == request.pad {
            pads.push((connects(&pad), Some(net_of(&pad))));
        }
    }
    let mut change = match request.change(&pads) {
        Ok(change) => change,
        Err(refusal) => return Ok(LiveEdit::Refused(refusal)),
    };
    let summary = konnect_ipc::client::footprint_summary(&before);
    if change.pads_changed == 0 {
        return Ok(LiveEdit::Held {
            footprint: summary,
            detail: change,
        });
    }
    match summary.locked {
        None => return Ok(LiveEdit::Refused(lock_state_missing(&request.reference))),
        Some(true) => return Ok(LiveEdit::Refused(request.locked())),
        Some(false) => {}
    }
    let version = client.get_kicad_version()?;
    if (version.major, version.minor, version.patch) < PAD_NET_MIN_KICAD {
        return Ok(LiveEdit::Refused(too_old(version.full_version)));
    }
    let nets = client.get_nets_in(document.clone())?;
    change.net_created = match request.is_new_net(names(&nets)) {
        Ok(new) => new,
        Err(refusal) => return Ok(LiveEdit::Refused(refusal)),
    };

    let edit = FootprintEdit {
        what: &format!("net of pad '{}'", request.pad),
        undo: "Set pad net",
        reference: &request.reference,
    };
    let committed = edit.commit(
        client,
        &document,
        (&item, &before),
        |client, message| {
            // Sent by name, a net that is gone would be created again.
            let nets = client.get_nets_in(document.clone())?;
            if request.is_new_net(names(&nets)).is_err() {
                let reason = format!("the net '{}' is no longer on the board", request.net);
                return Err(edit.stale_error(reason).into());
            }
            with_pad_net(message, &request.pad, &request.net)
        },
        |text, after, kiid, actual| {
            let expected = with_pad_net(&before.encode_to_vec(), &request.pad, &request.net)?;
            let expected = FootprintInstance::decode(expected.as_slice())?;
            Ok(
                text_difference(text, after, kiid, request)?.or(footprint_difference(
                    &with_comparable_nets(&expected)?,
                    &with_comparable_nets(actual)?,
                )),
            )
        },
    )?;
    Ok(match committed {
        Err(outcome) => outcome,
        Ok(()) => LiveEdit::Held {
            footprint: summary,
            detail: change,
        },
    })
}

fn names(nets: &[IpcNet]) -> impl Iterator<Item = &str> {
    nets.iter().map(|net| net.name.as_str())
}

fn pads_of(footprint: &FootprintInstance) -> anyhow::Result<Vec<Pad>> {
    let items = footprint.definition.iter().flat_map(|d| &d.items);
    items
        .filter(|item| konnect_ipc::builders::any_is(item, PAD_TYPE))
        .map(|item| {
            Pad::decode(item.value.as_slice())
                .map_err(|e| anyhow::anyhow!("KiCad returned an undecodable pad: {e}"))
        })
        .collect()
}

/// KiCad puts nets on copper only, and none on an unplated hole.
fn connects(pad: &Pad) -> bool {
    let layers = pad.pad_stack.iter().flat_map(|stack| stack.layers());
    pad.r#type() != PadType::PtNpth
        && layers
            .filter_map(konnect_ipc::builders::layer_name)
            .any(|layer| layer.ends_with(".Cu"))
}

/// The net name of a pad. KiCad has three ways to send "no net".
fn net_of(pad: &Pad) -> String {
    pad.net.as_ref().map(|n| n.name.clone()).unwrap_or_default()
}

/// The encoded footprint `message` with the pads `number` on `net`.
///
/// Edited in place, because KiCad sends fields that our bindings do not know
/// and would reset them if they were missing.
pub(super) fn with_pad_net(message: &[u8], number: &str, net: &str) -> anyhow::Result<Vec<u8>> {
    edit_messages(message, FOOTPRINT_DEFINITION, |definition| {
        edit_messages(definition, DEFINITION_ITEMS, |item| {
            let any = prost_types::Any::decode(item)?;
            if !konnect_ipc::builders::any_is(&any, PAD_TYPE) {
                return Ok(item.to_vec());
            }
            let pad = Pad::decode(any.value.as_slice())?;
            if pad.number != number || !connects(&pad) || net_of(&pad) == net {
                return Ok(item.to_vec());
            }
            edit_messages(item, ANY_VALUE, |pad| {
                replace_field(pad, PAD_NET, &net_field(net))
            })
        })
    })
}

/// The encoded net field of a pad; nothing for a pad without a net.
fn net_field(net: &str) -> Vec<u8> {
    let net = (!net.is_empty()).then(|| Net {
        code: None,
        name: net.to_string(),
    });
    Pad {
        net,
        ..Default::default()
    }
    .encode_to_vec()
}

/// The protobuf `message` with the content of each length-delimited field
/// `tag` as `edit` gives it. Every other byte is kept.
fn edit_messages(
    message: &[u8],
    tag: u32,
    edit: impl Fn(&[u8]) -> anyhow::Result<Vec<u8>>,
) -> anyhow::Result<Vec<u8>> {
    use prost::encoding::{decode_key, decode_varint, encode_key, encode_varint, WireType};
    let mut edited = Vec::with_capacity(message.len());
    for (found, field) in fields(message)? {
        if found != tag {
            edited.extend(field);
            continue;
        }
        let mut content = field;
        let (_, wire_type) = decode_key(&mut content)?;
        anyhow::ensure!(
            wire_type == WireType::LengthDelimited,
            "KiCad sent field {tag} in an unexpected form"
        );
        decode_varint(&mut content)?;
        let content = edit(content)?;
        encode_key(tag, WireType::LengthDelimited, &mut edited);
        encode_varint(content.len() as u64, &mut edited);
        edited.extend(content);
    }
    Ok(edited)
}

/// `footprint` with the net of every pad in one form, for comparison only:
/// KiCad may number the nets again, and has three ways to send "no net".
fn with_comparable_nets(footprint: &FootprintInstance) -> anyhow::Result<FootprintInstance> {
    let mut footprint = footprint.clone();
    let items = footprint.definition.iter_mut().flat_map(|d| &mut d.items);
    for item in items.filter(|item| konnect_ipc::builders::any_is(item, PAD_TYPE)) {
        let net = net_of(&Pad::decode(item.value.as_slice())?);
        item.value = replace_field(&item.value, PAD_NET, &[])?;
        item.value.extend(net_field(&net));
    }
    Ok(footprint)
}

fn text_difference(
    before: &str,
    after: &str,
    kiid: &str,
    request: &PadNetRequest,
) -> anyhow::Result<Option<String>> {
    let (before, after) = (
        konnect_sexp::parse_sexp(before)?,
        konnect_sexp::parse_sexp(after)?,
    );
    let (Some(was), Some(is)) = (
        footprint_by_id(&before, kiid),
        footprint_by_id(&after, kiid),
    ) else {
        return Ok(Some(
            "the footprint is missing from the board text".to_string(),
        ));
    };
    Ok(footprint_net_difference(
        was,
        is,
        &request.pad,
        &request.net,
    ))
}

fn too_old(kicad_version: String) -> CallToolResult {
    let (major, minor, patch) = PAD_NET_MIN_KICAD;
    let message = format!(
        "Setting a pad's net on the open board needs KiCad {major}.{minor}.{patch} or newer (the \
         version it was measured on); this is KiCad {kicad_version}. Nothing was written. Close \
         the board and call again, or set the net in KiCad."
    );
    CallToolResult::error_kind(
        ToolErrorKind::UnsupportedCapability {
            capability: format!("{EDIT_OPERATION}.net"),
            kicad_version: Some(kicad_version),
        },
        message,
    )
}
