use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Context, Result};
use prost::Message;

use crate::builders::{any_is, nm_to_mm};
use crate::gen::kiapi::board::types::{FootprintInstance, Pad, PadStackOuterLayer};

type PointNm = (i64, i64);

/// The margins one side of a pad holds. `None` is no override, which is not
/// zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd)]
struct SideMargins {
    solder_mask_nm: Option<i64>,
    solder_paste_nm: Option<i64>,
    solder_paste_ratio: Option<f64>,
}

/// What a pad is held to beyond its number and place.
#[derive(Debug, Clone, PartialEq, PartialOrd)]
struct PadState {
    /// Copper offsets, one for each distinct value in the padstack.
    offsets: BTreeSet<PointNm>,
    front: SideMargins,
    back: SideMargins,
}

impl PadState {
    fn is_plain(&self) -> bool {
        self.offsets.iter().all(|offset| *offset == (0, 0))
            && self.front == SideMargins::default()
            && self.back == SideMargins::default()
    }
}

/// A footprint's pads by number and board position. Coincident pads of one
/// number share an entry.
type PadStates = BTreeMap<(String, PointNm), Vec<PadState>>;

#[derive(Debug, Clone)]
struct SentFootprint {
    id: Option<String>,
    reference: String,
    pads: PadStates,
}

/// The pad offsets and margins of sent footprints, to hold KiCad's readback
/// to. KiCad acknowledges an item it stored differently.
#[derive(Debug, Clone, Default)]
pub struct FootprintPads(Vec<SentFootprint>);

impl FootprintPads {
    /// A footprint without a KIID is a new one. It needs no readback when its
    /// pads have no offset and no margin. One with a KIID replaces what is on
    /// the board, where a plain pad may have to lose them.
    pub fn from_items<'a>(items: impl IntoIterator<Item = &'a prost_types::Any>) -> Result<Self> {
        let mut footprints = Vec::new();
        for item in items {
            if !any_is(item, "kiapi.board.types.FootprintInstance") {
                continue;
            }
            let footprint = decode(item)?;
            let id = footprint_id(&footprint).map(str::to_string);
            let pads = pad_states(&footprint)?;
            if id.is_some() || !pads.values().flatten().all(PadState::is_plain) {
                footprints.push(SentFootprint {
                    id,
                    reference: crate::client::footprint_reference(&footprint).to_string(),
                    pads,
                });
            }
        }
        Ok(Self(footprints))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn verify(&self, items: &[prost_types::Any]) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let observed = items
            .iter()
            .filter(|item| any_is(item, "kiapi.board.types.FootprintInstance"))
            .map(decode)
            .collect::<Result<Vec<_>>>()?;
        let mut by_id: BTreeMap<&str, Vec<&FootprintInstance>> = BTreeMap::new();
        let mut by_reference: BTreeMap<&str, Vec<&FootprintInstance>> = BTreeMap::new();
        for footprint in &observed {
            if let Some(id) = footprint_id(footprint) {
                by_id.entry(id).or_default().push(footprint);
            }
            by_reference
                .entry(crate::client::footprint_reference(footprint))
                .or_default()
                .push(footprint);
        }
        for expected in &self.0 {
            let reference = &expected.reference;
            let matching = match &expected.id {
                Some(id) => by_id.get(id.as_str()),
                None => by_reference.get(reference.as_str()),
            };
            let footprint = match matching.map(Vec::as_slice) {
                None | Some([]) => {
                    bail!("footprint '{reference}' is missing from the pad readback")
                }
                Some([footprint]) => footprint,
                Some(_) => {
                    bail!("footprint '{reference}' is duplicated in the pad readback")
                }
            };
            let read = pad_states(footprint)?;
            let differences = expected
                .pads
                .iter()
                .filter(|(pad, sent)| read.get(*pad) != Some(*sent))
                .map(|((number, (x, y)), sent)| {
                    let found = read.get(&(number.clone(), (*x, *y)));
                    format!(
                        "pad '{number}' at ({}, {}): {}",
                        nm_to_mm(*x),
                        nm_to_mm(*y),
                        difference(sent, found)
                    )
                })
                .collect::<Vec<_>>();
            if !differences.is_empty() {
                bail!(
                    "footprint '{reference}' (KIID {}) reads back with other pad offsets or margins than were sent, in mm: {}",
                    footprint_id(footprint).unwrap_or("unknown"),
                    differences.join("; ")
                );
            }
        }
        Ok(())
    }
}

fn decode(item: &prost_types::Any) -> Result<FootprintInstance> {
    FootprintInstance::decode(item.value.as_slice())
        .context("unreadable footprint during pad verification")
}

fn footprint_id(footprint: &FootprintInstance) -> Option<&str> {
    let id = footprint.id.as_ref()?;
    (!id.value.is_empty()).then_some(id.value.as_str())
}

fn pad_states(footprint: &FootprintInstance) -> Result<PadStates> {
    let mut pads = PadStates::new();
    for item in footprint.definition.iter().flat_map(|body| &body.items) {
        if !any_is(item, "kiapi.board.types.Pad") {
            continue;
        }
        let pad =
            Pad::decode(item.value.as_slice()).context("unreadable pad during pad verification")?;
        let point = |point: Option<crate::gen::kiapi::common::types::Vector2>| {
            point.map_or((0, 0), |point| (point.x_nm, point.y_nm))
        };
        let stack = pad.pad_stack.unwrap_or_default();
        let state = PadState {
            front: side_margins(stack.front_outer_layers.as_ref()),
            back: side_margins(stack.back_outer_layers.as_ref()),
            offsets: stack
                .copper_layers
                .into_iter()
                .map(|layer| point(layer.offset))
                .collect(),
        };
        pads.entry((pad.number, point(pad.position)))
            .or_default()
            .push(state);
    }
    for states in pads.values_mut() {
        states.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    }
    Ok(pads)
}

fn side_margins(outer: Option<&PadStackOuterLayer>) -> SideMargins {
    let mask = outer.and_then(|outer| outer.solder_mask_settings.as_ref());
    let paste = outer.and_then(|outer| outer.solder_paste_settings.as_ref());
    SideMargins {
        solder_mask_nm: mask
            .and_then(|mask| mask.solder_mask_margin.as_ref())
            .map(|margin| margin.value_nm),
        solder_paste_nm: paste
            .and_then(|paste| paste.solder_paste_margin.as_ref())
            .map(|margin| margin.value_nm),
        solder_paste_ratio: paste
            .and_then(|paste| paste.solder_paste_margin_ratio.as_ref())
            .map(|ratio| ratio.value),
    }
}

/// What was sent and what was read, for the parts that differ.
fn difference(sent: &[PadState], read: Option<&Vec<PadState>>) -> String {
    let Some(read) = read else {
        return format!(
            "sent {} and {}, read no such pad",
            listed(sent, offsets_text),
            listed(sent, margins_text)
        );
    };
    [offsets_text, margins_text]
        .into_iter()
        .map(|text| (listed(sent, text), listed(read, text)))
        .filter(|(sent, read)| sent != read)
        .map(|(sent, read)| format!("sent {sent}, read {read}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

fn listed(pads: &[PadState], text: fn(&PadState) -> String) -> String {
    pads.iter().map(text).collect::<Vec<_>>().join(" and ")
}

fn offsets_text(pad: &PadState) -> String {
    pad.offsets
        .iter()
        .map(|(x, y)| format!("({}, {})", nm_to_mm(*x), nm_to_mm(*y)))
        .collect::<Vec<_>>()
        .join(" and ")
}

fn margins_text(pad: &PadState) -> String {
    let side = |margins: &SideMargins| {
        let clauses = [
            ("solder_mask_margin", margins.solder_mask_nm.map(nm_to_mm)),
            ("solder_paste_margin", margins.solder_paste_nm.map(nm_to_mm)),
            ("solder_paste_margin_ratio", margins.solder_paste_ratio),
        ]
        .into_iter()
        .filter_map(|(clause, value)| Some(format!("{clause} {}", value?)))
        .collect::<Vec<_>>();
        if clauses.is_empty() {
            "no margins".to_string()
        } else {
            clauses.join(", ")
        }
    };
    if pad.front == pad.back {
        side(&pad.front)
    } else {
        format!("front {}, back {}", side(&pad.front), side(&pad.back))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IpcPadDefinition, IpcPadMargins, KiCadIpcClient};

    fn pad(number: &str, x: f64, offset: Option<(f64, f64)>) -> IpcPadDefinition {
        IpcPadDefinition {
            number: number.to_string(),
            pad_type: "thru_hole".to_string(),
            shape: "oval".to_string(),
            x,
            y: 0.0,
            rotation: 0.0,
            size_x: 2.0,
            size_y: 2.0,
            drill_x: Some(0.6),
            drill_y: Some(1.2),
            drill_oval: true,
            drill_offset: offset,
            margins: Default::default(),
            layers: vec!["*.Cu".to_string()],
            roundrect_ratio: 0.0,
            chamfer_ratio: 0.0,
            chamfered_corners: None,
        }
    }

    fn footprint(reference: &str, pads: &[IpcPadDefinition]) -> prost_types::Any {
        KiCadIpcClient::build_footprint_item(
            "Lib:Part",
            reference,
            "",
            pads,
            &[],
            &Default::default(),
            10.0,
            20.0,
            30.0,
            "F.Cu",
        )
        .unwrap()
    }

    fn with_id(item: &prost_types::Any, id: &str) -> prost_types::Any {
        let mut footprint = decode(item).unwrap();
        footprint.id = Some(crate::gen::kiapi::common::types::Kiid { value: id.into() });
        crate::builders::pack_any(&footprint, "kiapi.board.types.FootprintInstance")
    }

    #[test]
    fn a_pad_offset_is_sent_in_the_pads_own_frame() {
        let item = footprint("J1", &[pad("1", 0.0, Some((0.1, -0.2)))]);
        let sent = pad_states(&decode(&item).unwrap()).unwrap();
        let offsets: Vec<_> = sent
            .into_values()
            .flatten()
            .flat_map(|pad| pad.offsets)
            .collect();
        assert_eq!(offsets, [(100_000, -200_000)], "not turned by the 30 deg");
    }

    #[test]
    fn a_footprint_without_offsets_needs_no_readback() {
        let plain = footprint(
            "J1",
            &[pad("1", 0.0, None), pad("2", 3.0, Some((0.0, 0.0)))],
        );
        let expected = FootprintPads::from_items([&plain]).unwrap();
        assert!(expected.is_empty());
        expected.verify(&[]).unwrap();
    }

    #[test]
    fn a_readback_that_moves_or_loses_an_offset_is_named_by_pad() {
        let sent = footprint(
            "J1",
            &[
                pad("1", 0.0, Some((0.1, 0.0))),
                pad("1", 3.0, None),
                pad("2", 6.0, None),
            ],
        );
        let expected = FootprintPads::from_items([&sent]).unwrap();
        let other = footprint("J2", &[pad("1", 0.0, None)]);
        let read = with_id(&sent, "kiid-1");
        expected.verify(&[other.clone(), read.clone()]).unwrap();

        // The same offsets on the wrong one of two pads numbered 1.
        let swapped = footprint(
            "J1",
            &[
                pad("1", 0.0, None),
                pad("1", 3.0, Some((0.1, 0.0))),
                pad("2", 6.0, None),
            ],
        );
        let error = expected
            .verify(&[with_id(&swapped, "kiid-1")])
            .unwrap_err()
            .to_string();
        for part in [
            "'J1'",
            "kiid-1",
            "sent (0.1, 0), read (0, 0)",
            "sent (0, 0), read (0.1, 0)",
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
        assert!(!error.contains("pad '2'"), "{error}");

        let lost = footprint("J1", &[pad("1", 3.0, None), pad("2", 6.0, None)]);
        let error = expected.verify(&[lost]).unwrap_err().to_string();
        assert!(error.contains("read no such pad"), "{error}");
        assert!(expected
            .verify(&[other])
            .unwrap_err()
            .to_string()
            .contains("missing"));
        let error = expected
            .verify(&[sent.clone(), read])
            .unwrap_err()
            .to_string();
        assert!(error.contains("duplicated"), "{error}");
    }

    fn with_margins(number: &str, margins: IpcPadMargins) -> IpcPadDefinition {
        IpcPadDefinition {
            margins,
            ..pad(number, 0.0, None)
        }
    }

    fn margins(mask: Option<f64>, paste: Option<f64>, ratio: Option<f64>) -> IpcPadMargins {
        IpcPadMargins {
            solder_mask_mm: mask,
            solder_paste_mm: paste,
            solder_paste_ratio: ratio,
        }
    }

    fn sent_pad(item: &prost_types::Any) -> Pad {
        let footprint = decode(item).unwrap();
        Pad::decode(footprint.definition.unwrap().items[0].value.as_slice()).unwrap()
    }

    /// KiCad holds a pad it loaded from a file this way: both sides alike, and
    /// no message for what the pad does not override.
    #[test]
    fn each_margin_is_sent_alone_on_both_sides_and_absent_is_not_zero() {
        for (mask, paste, ratio) in [
            (Some(0.05), None, None),
            (None, Some(-0.03), None),
            (None, None, Some(-0.1)),
            (Some(0.0), None, None),
            (None, Some(0.0), None),
            (None, None, Some(0.0)),
            (Some(0.05), Some(0.0), Some(-0.1)),
        ] {
            let item = footprint("J1", &[with_margins("1", margins(mask, paste, ratio))]);
            let stack = sent_pad(&item).pad_stack.unwrap();
            assert_eq!(stack.front_outer_layers, stack.back_outer_layers);
            let outer = stack.front_outer_layers.unwrap();
            assert_eq!(outer.solder_mask_settings.is_some(), mask.is_some());
            assert_eq!(
                outer.solder_paste_settings.is_some(),
                paste.is_some() || ratio.is_some()
            );
            let mask_nm = outer
                .solder_mask_settings
                .and_then(|settings| settings.solder_mask_margin)
                .map(|distance| distance.value_nm);
            assert_eq!(mask_nm, mask.map(|mm| (mm * 1e6) as i64));
            let settings = outer.solder_paste_settings.unwrap_or_default();
            assert_eq!(
                settings.solder_paste_margin.map(|paste| paste.value_nm),
                paste.map(|mm| (mm * 1e6) as i64)
            );
            assert_eq!(
                settings.solder_paste_margin_ratio.map(|ratio| ratio.value),
                ratio
            );
        }
        let stack = sent_pad(&footprint("J1", &[pad("1", 0.0, None)]))
            .pad_stack
            .unwrap();
        assert_eq!(stack.front_outer_layers, None);
        assert_eq!(stack.back_outer_layers, None);
    }

    #[test]
    fn a_readback_that_changes_a_margin_is_named_by_pad_and_clause() {
        let margined = |mask, paste, ratio| {
            let plain = IpcPadDefinition {
                x: 3.0,
                ..pad("2", 3.0, None)
            };
            footprint(
                "J1",
                &[with_margins("1", margins(mask, paste, ratio)), plain],
            )
        };
        let sent = margined(Some(0.05), None, Some(-0.1));
        let expected = FootprintPads::from_items([&sent]).unwrap();
        assert!(!expected.is_empty());
        expected.verify(&[with_id(&sent, "kiid-1")]).unwrap();
        for (read, difference) in [
            (
                margined(None, None, Some(-0.1)),
                "sent solder_mask_margin 0.05, solder_paste_margin_ratio -0.1, \
                 read solder_paste_margin_ratio -0.1",
            ),
            (
                margined(Some(0.05), Some(0.0), Some(-0.1)),
                "read solder_mask_margin 0.05, solder_paste_margin 0, \
                 solder_paste_margin_ratio -0.1",
            ),
            (margined(None, None, None), "read no margins"),
        ] {
            let error = expected
                .verify(&[with_id(&read, "kiid-1")])
                .unwrap_err()
                .to_string();
            for part in ["'J1'", "kiid-1", "pad '1'", difference] {
                assert!(error.contains(part), "{part}: {error}");
            }
            assert!(!error.contains("pad '2'"), "{error}");
        }

        // A plain pad next to one with margins must not gain a zero.
        let gained = footprint(
            "J1",
            &[
                with_margins("1", margins(Some(0.05), None, Some(-0.1))),
                IpcPadDefinition {
                    x: 3.0,
                    ..with_margins("2", margins(Some(0.0), None, None))
                },
            ],
        );
        let error = expected.verify(&[gained]).unwrap_err().to_string();
        assert!(
            error.contains("pad '2'")
                && error.contains("sent no margins, read solder_mask_margin 0"),
            "{error}"
        );
    }

    #[test]
    fn a_readback_that_loses_only_the_back_side_margin_differs() {
        let sent = footprint("J1", &[with_margins("1", margins(Some(0.05), None, None))]);
        let mut read = decode(&sent).unwrap();
        let child = &mut read.definition.as_mut().unwrap().items[0];
        let mut pad = Pad::decode(child.value.as_slice()).unwrap();
        pad.pad_stack.as_mut().unwrap().back_outer_layers = None;
        *child = crate::builders::pack_any(&pad, "kiapi.board.types.Pad");
        let read = crate::builders::pack_any(&read, "kiapi.board.types.FootprintInstance");
        let error = FootprintPads::from_items([&sent])
            .unwrap()
            .verify(&[read])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("read front solder_mask_margin 0.05, back no margins"),
            "{error}"
        );
    }

    /// An update can take a margin away, so a plain footprint is held to
    /// having none.
    #[test]
    fn an_update_to_plain_pads_is_checked_for_what_kicad_kept() {
        let plain = with_id(&footprint("J1", &[pad("1", 0.0, None)]), "kiid-1");
        let expected = FootprintPads::from_items([&plain]).unwrap();
        expected.verify(std::slice::from_ref(&plain)).unwrap();
        let kept = footprint("J1", &[with_margins("1", margins(None, Some(0.1), None))]);
        let error = expected
            .verify(&[with_id(&kept, "kiid-1")])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("sent no margins, read solder_paste_margin 0.1"),
            "{error}"
        );
    }

    #[test]
    fn a_footprint_with_a_kiid_is_found_by_it_when_references_repeat() {
        let sent = with_id(&footprint("H1", &[pad("1", 0.0, Some((0.1, 0.0)))]), "a");
        let twin = with_id(&footprint("H1", &[pad("1", 0.0, None)]), "b");
        let expected = FootprintPads::from_items([&sent]).unwrap();
        expected.verify(&[twin.clone(), sent]).unwrap();
        assert!(expected.verify(&[twin]).is_err());
    }
}
