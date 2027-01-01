use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Context, Result};
use prost::Message;

use crate::builders::{any_is, nm_to_mm};
use crate::gen::kiapi::board::types::{FootprintInstance, Pad};

type PointNm = (i64, i64);

/// The copper offsets of a footprint's pads, by pad number and board
/// position. Coincident pads of one number share an entry.
type PadOffsets = BTreeMap<(String, PointNm), Vec<BTreeSet<PointNm>>>;

#[derive(Debug, Clone)]
struct OffsetFootprint {
    id: Option<String>,
    reference: String,
    pads: PadOffsets,
}

/// The pad offsets of every sent footprint that has one, to hold KiCad's
/// readback to. KiCad acknowledges an item it stored differently.
#[derive(Debug, Clone, Default)]
pub struct FootprintPadOffsets(Vec<OffsetFootprint>);

impl FootprintPadOffsets {
    pub fn from_items<'a>(items: impl IntoIterator<Item = &'a prost_types::Any>) -> Result<Self> {
        let mut footprints = Vec::new();
        for item in items {
            if !any_is(item, "kiapi.board.types.FootprintInstance") {
                continue;
            }
            let footprint = decode(item)?;
            let pads = pad_offsets(&footprint)?;
            if pads
                .values()
                .flatten()
                .flatten()
                .any(|offset| *offset != (0, 0))
            {
                footprints.push(OffsetFootprint {
                    id: footprint_id(&footprint).map(str::to_string),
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
                    bail!("footprint '{reference}' is missing from the pad offset readback")
                }
                Some([footprint]) => footprint,
                Some(_) => {
                    bail!("footprint '{reference}' is duplicated in the pad offset readback")
                }
            };
            let read = pad_offsets(footprint)?;
            let differences = expected
                .pads
                .iter()
                .filter(|(pad, sent)| read.get(*pad) != Some(*sent))
                .map(|((number, (x, y)), sent)| {
                    let found = read.get(&(number.clone(), (*x, *y)));
                    format!(
                        "pad '{number}' at ({}, {}): sent {}, read {}",
                        nm_to_mm(*x),
                        nm_to_mm(*y),
                        listed(sent),
                        found.map_or("no such pad".to_string(), |found| listed(found))
                    )
                })
                .collect::<Vec<_>>();
            if !differences.is_empty() {
                bail!(
                    "footprint '{reference}' (KIID {}) reads back with different pad offsets in mm: {}",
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
        .context("unreadable footprint during pad offset verification")
}

fn footprint_id(footprint: &FootprintInstance) -> Option<&str> {
    let id = footprint.id.as_ref()?;
    (!id.value.is_empty()).then_some(id.value.as_str())
}

fn pad_offsets(footprint: &FootprintInstance) -> Result<PadOffsets> {
    let mut pads = PadOffsets::new();
    for item in footprint.definition.iter().flat_map(|body| &body.items) {
        if !any_is(item, "kiapi.board.types.Pad") {
            continue;
        }
        let pad = Pad::decode(item.value.as_slice())
            .context("unreadable pad during pad offset verification")?;
        let point = |point: Option<crate::gen::kiapi::common::types::Vector2>| {
            point.map_or((0, 0), |point| (point.x_nm, point.y_nm))
        };
        let offsets = pad
            .pad_stack
            .into_iter()
            .flat_map(|stack| stack.copper_layers)
            .map(|layer| point(layer.offset))
            .collect();
        pads.entry((pad.number, point(pad.position)))
            .or_default()
            .push(offsets);
    }
    for offsets in pads.values_mut() {
        offsets.sort();
    }
    Ok(pads)
}

fn listed(pads: &[BTreeSet<PointNm>]) -> String {
    pads.iter()
        .flatten()
        .map(|(x, y)| format!("({}, {})", nm_to_mm(*x), nm_to_mm(*y)))
        .collect::<Vec<_>>()
        .join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IpcPadDefinition, KiCadIpcClient};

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
        let sent = pad_offsets(&decode(&item).unwrap()).unwrap();
        let offsets: Vec<_> = sent.into_values().flatten().flatten().collect();
        assert_eq!(offsets, [(100_000, -200_000)], "not turned by the 30 deg");
    }

    #[test]
    fn a_footprint_without_offsets_needs_no_readback() {
        let plain = footprint(
            "J1",
            &[pad("1", 0.0, None), pad("2", 3.0, Some((0.0, 0.0)))],
        );
        let expected = FootprintPadOffsets::from_items([&plain]).unwrap();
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
        let expected = FootprintPadOffsets::from_items([&sent]).unwrap();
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

    #[test]
    fn a_footprint_with_a_kiid_is_found_by_it_when_references_repeat() {
        let sent = with_id(&footprint("H1", &[pad("1", 0.0, Some((0.1, 0.0)))]), "a");
        let twin = with_id(&footprint("H1", &[pad("1", 0.0, None)]), "b");
        let expected = FootprintPadOffsets::from_items([&sent]).unwrap();
        expected.verify(&[twin.clone(), sent]).unwrap();
        assert!(expected.verify(&[twin]).is_err());
    }
}
