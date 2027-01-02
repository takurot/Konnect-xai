use super::pad_spec::{
    PadFabProperty, PadKind, PadShape, PadSpec, PadZoneConnect, CHAMFER_CORNERS,
    PAD_FAB_PROPERTIES, PAD_KINDS, PAD_SHAPES, PAD_ZONE_CONNECTS,
};
use konnect_sexp::parse_sexp;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug)]
enum Outcome {
    Placed(String),
    Refused { clause: String, message: String },
}

fn modelled(pad_text: &str) -> Outcome {
    let node = parse_sexp(pad_text).unwrap();
    let result = PadSpec::from_sexp(&node).and_then(|(spec, unmodelled)| spec.to_ipc(&unmodelled));
    match result {
        Ok(pad) => Outcome::Placed(format!("{pad:?}")),
        Err(refusal) => Outcome::Refused {
            clause: refusal.clause().to_string(),
            message: refusal.to_string(),
        },
    }
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn footprint_fixtures(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            footprint_fixtures(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "kicad_mod") {
            found.push(path);
        }
    }
}

fn pad_texts(source: &str) -> Vec<&str> {
    konnect_sexp::writer::find_direct_child_blocks(source, "footprint")
        .into_iter()
        .map(|(start, end)| &source[start..end])
        .filter(|block| parse_sexp(block).unwrap().head() == Some("pad"))
        .collect()
}

/// Every committed KiCad-saved pad either places or is refused on a clause
/// the typed rebuild cannot carry. P1b compared this, pad by pad, with the
/// two legacy live pad readers it replaced: 91 identical, 44
/// refused by both on the same clause.
#[test]
fn every_committed_footprint_pad_places_or_is_refused_on_a_clause_live_cannot_carry() {
    let mut fixtures = Vec::new();
    footprint_fixtures(&fixture_root(), &mut fixtures);
    fixtures.sort();
    assert!(fixtures.len() >= 13, "fixture scan found {fixtures:?}");

    let (mut placed, mut refused, mut oval_holes) = (0, BTreeSet::new(), 0);
    for path in &fixtures {
        let source = std::fs::read_to_string(path).unwrap();
        let pads = pad_texts(&source);
        assert!(!pads.is_empty(), "{} has no pads", path.display());
        for pad in pads {
            match modelled(pad) {
                Outcome::Placed(new) => {
                    placed += 1;
                    oval_holes += usize::from(new.contains("drill_oval: true"));
                }
                Outcome::Refused { clause, .. } => {
                    refused.insert(clause);
                }
            }
        }
    }
    assert!(
        placed >= 91 && oval_holes > 0,
        "{placed} placed, {oval_holes} oval"
    );
    assert_eq!(
        refused,
        BTreeSet::from(["property", "shape", "zone_connect"].map(String::from)),
    );
}

fn pad(body: &str) -> String {
    format!("(pad \"1\" {body})")
}

const FULL: &str = "(at 0 0) (size 1 1) (layers \"F.Cu\")";

/// The #14 placement refusal matrix (`pcb_components.rs`,
/// `placement_boundary_rejects_malformed_library_pads_before_live_writes`) and the
/// pad cases of `library_footprint.rs`, completed into whole pads. P1b showed
/// the legacy readers gave the same diagnostics.
#[test]
fn the_live_refusal_matrix_refuses_through_to_ipc_with_the_same_diagnostics() {
    let refusals = [
        (pad(&format!("smd future {FULL}")), "shape"),
        (
            "(pad (bad) smd rect (at 0 0) (size 1 1) (layers \"F.Cu\"))".to_string(),
            "number",
        ),
        (
            "(pad \"1\" (bad) rect (at 0 0) (size 1 1) (layers \"F.Cu\"))".to_string(),
            "type",
        ),
        (
            pad("smd rect (at x 0) (size 1 1) (layers \"F.Cu\")"),
            "X position",
        ),
        (
            pad("smd rect (at 0 y) (size 1 1) (layers \"F.Cu\")"),
            "Y position",
        ),
        (pad("smd rect (size 1 1) (layers \"F.Cu\")"), "position"),
        (pad("smd rect (at 0 0) (layers \"F.Cu\")"), "size"),
        (
            pad("smd rect (at 0 0) (size x 1) (layers \"F.Cu\")"),
            "width",
        ),
        (
            pad("smd rect (at 0 0) (size 1 y) (layers \"F.Cu\")"),
            "height",
        ),
        (pad("smd rect (at 0 0) (size 1 1)"), "layer set"),
        (
            pad(&format!("smd chamfered_rect {FULL} (chamfer_ratio bad)")),
            "chamfer_ratio",
        ),
        (
            pad(&format!("smd chamfered_rect {FULL} (chamfer_ratio 0.6)")),
            "between 0 and 0.5",
        ),
        (
            pad(&format!("smd chamfered_rect {FULL} (chamfer middle)")),
            "unsupported corner",
        ),
        (
            pad(&format!("smd rect {FULL} (chamfer_ratio 0.2)")),
            "cannot carry chamfer",
        ),
        (
            pad(&format!("smd trapezoid {FULL}")),
            "pad shape 'trapezoid' is not supported",
        ),
        (pad("smd"), "missing its shape"),
        (
            pad(&format!(
                "smd rect {FULL} (solder_mask_margin 0.1) (zone_connect 2)"
            )),
            "pad clause 'zone_connect' is not supported",
        ),
        (
            pad(&format!(
                "thru_hole circle {FULL} (drill 0.8) (remove_unused_layers yes)"
            )),
            "remove_unused_layers yes' is not supported",
        ),
        (
            pad(&format!(
                "thru_hole circle {FULL} (drill 0.8) (remove_unused_layers)"
            )),
            "remove_unused_layers yes' is not supported",
        ),
        (
            pad(&format!(
                "thru_hole rect {FULL} (drill 1) (property pad_prop_heatsink)"
            )),
            "pad clause 'property' is not supported",
        ),
        (
            pad(&format!("smd rect {FULL} (zone_connect 2)")),
            "pad clause 'zone_connect' is not supported",
        ),
        (
            pad(&format!("smd rect {FULL} (clearance 0.1) (zone_connect 2)")),
            "pad clause 'clearance' is not supported",
        ),
        (
            pad(&format!(
                "smd rect {FULL} (property pad_prop_testpoint) (solder_mask_margin 0.1)"
            )),
            "pad clause 'property' is not supported",
        ),
    ];
    for (text, diagnostic) in refusals {
        match modelled(&text) {
            Outcome::Refused { message, .. } => {
                assert!(message.contains(diagnostic), "{text}: {message}")
            }
            Outcome::Placed(pad) => panic!("placed {text}: {pad}"),
        }
    }

    for body in [
        format!("thru_hole circle {FULL} (drill 0.8) (remove_unused_layers no)"),
        format!("thru_hole oval {FULL} (drill oval 0.8 1.2)"),
        format!("thru_hole circle {FULL} (drill 0.8 0.8)"),
        format!("thru_hole oval {FULL} (drill oval 0.8 1.2 (offset 0.1 0))"),
        format!("smd rect {FULL} (drill (offset 0.1 0))"),
        format!("smd rect stray_atom {FULL} (uuid \"u\")"),
    ] {
        let text = pad(&body);
        assert!(matches!(modelled(&text), Outcome::Placed(_)), "{text}");
    }
}

fn read(text: &str) -> PadSpec {
    PadSpec::from_sexp(&parse_sexp(text).unwrap()).unwrap().0
}

fn refused_clause(text: &str) -> String {
    PadSpec::from_sexp(&parse_sexp(text).unwrap())
        .unwrap_err()
        .clause()
        .to_string()
}

fn library_schema_enum(tool: &str, pointer: &str) -> BTreeSet<String> {
    let tool = super::library::tools()
        .into_iter()
        .find(|candidate| candidate.name == tool)
        .unwrap();
    tool.input_schema
        .pointer(pointer)
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("{pointer}"))
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect()
}

fn names<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    names.into_iter().map(str::to_string).collect()
}

#[test]
fn every_pad_kind_in_the_table_reads_and_no_other() {
    for (kind, json, token) in PAD_KINDS {
        assert_eq!(
            read(&format!("(pad \"1\" {token} rect {FULL})")).kind,
            *kind
        );
        assert_eq!((kind.token(), *json), (*token, *token));
    }
    assert_eq!(
        refused_clause(&format!("(pad \"1\" smt rect {FULL})")),
        "type"
    );
    let advertised = library_schema_enum(
        "create_footprint",
        "/properties/pads/items/properties/type/enum",
    );
    assert!(advertised.is_subset(&names(PAD_KINDS.iter().map(|entry| entry.1))));
}

#[test]
fn every_pad_shape_in_the_table_reads_and_no_other() {
    for token in PAD_SHAPES {
        assert_eq!(
            read(&pad(&format!("smd {token} {FULL}"))).shape.token(),
            *token
        );
    }
    assert_eq!(refused_clause(&pad(&format!("smd future {FULL}"))), "shape");
    let table = names(PAD_SHAPES.iter().copied());
    for (tool, pointer) in [
        (
            "create_footprint",
            "/properties/pads/items/properties/shape/enum",
        ),
        ("edit_footprint_pad", "/properties/shape/enum"),
    ] {
        assert!(
            library_schema_enum(tool, pointer).is_subset(&table),
            "{tool}"
        );
    }
}

#[test]
fn every_chamfer_corner_in_the_table_reads_and_no_other() {
    for token in CHAMFER_CORNERS {
        let spec = read(&pad(&format!("smd roundrect {FULL} (chamfer {token})")));
        let PadShape::RoundRect {
            chamfer: Some(chamfer),
            ..
        } = spec.shape
        else {
            panic!("{token}: {:?}", spec.shape);
        };
        let corners = chamfer.corners.unwrap();
        let set = [
            ("top_left", corners.top_left),
            ("top_right", corners.top_right),
            ("bottom_left", corners.bottom_left),
            ("bottom_right", corners.bottom_right),
        ];
        assert_eq!(
            set.iter()
                .filter(|(_, on)| *on)
                .map(|(name, _)| *name)
                .collect::<Vec<_>>(),
            vec![*token]
        );
    }
    assert_eq!(
        refused_clause(&pad(&format!("smd roundrect {FULL} (chamfer middle)"))),
        "chamfer"
    );
}

#[test]
fn every_fab_property_in_the_table_reads_and_no_other() {
    for (property, _, token) in PAD_FAB_PROPERTIES {
        let spec = read(&pad(&format!("smd rect {FULL} (property {token})")));
        assert_eq!(spec.fab_property, Some(*property));
        assert_eq!(property.token(), *token);
    }
    assert_eq!(
        refused_clause(&pad(&format!(
            "smd rect {FULL} (property pad_prop_unknown)"
        ))),
        "property"
    );
    assert_eq!(read(&pad(&format!("smd rect {FULL}"))).fab_property, None);
}

#[test]
fn every_zone_connection_in_the_table_reads_and_the_schema_advertises_exactly_them() {
    for (connection, json, token) in PAD_ZONE_CONNECTS {
        let clause = token.map_or(String::new(), |token| format!("(zone_connect {token})"));
        let spec = read(&pad(&format!("smd rect {FULL} {clause}")));
        assert_eq!(spec.zone_connect, *connection);
        assert_eq!(PadZoneConnect::parse(json), Some(*connection));
        assert_eq!((connection.as_str(), connection.token()), (*json, *token));
    }
    assert_eq!(
        refused_clause(&pad(&format!("smd rect {FULL} (zone_connect 3)"))),
        "zone_connect"
    );
    assert_eq!(
        library_schema_enum("edit_footprint_pad", "/properties/zone_connect/enum"),
        names(PAD_ZONE_CONNECTS.iter().map(|entry| entry.1)),
    );
}

#[test]
fn a_kicad_saved_drill_offset_and_oval_hole_read_in_nanometres() {
    let source =
        std::fs::read_to_string(fixture_root().join("pad_drill_shapes_kicad10.kicad_mod")).unwrap();
    let drills: Vec<_> = pad_texts(&source)
        .into_iter()
        .map(|text| read(text).drill.unwrap())
        .map(|drill| (drill.hole.unwrap(), drill.offset_nm))
        .collect();
    use super::pad_spec::Hole::{Oval, Round};
    assert_eq!(
        drills,
        [
            (
                Round {
                    diameter_nm: 1_000_000
                },
                Some((500_000, 0))
            ),
            (
                Oval {
                    width_nm: 1_000_000,
                    height_nm: 2_000_000
                },
                None
            ),
            (
                Oval {
                    width_nm: 1_000_000,
                    height_nm: 2_000_000
                },
                Some((0, 1_000_000))
            ),
            (
                Round {
                    diameter_nm: 1_000_000
                },
                None
            ),
        ]
    );
}

/// KiCad 10.0.8 drops the hole of an smd or connect pad on load, and keeps
/// its offset.
#[test]
fn a_hole_on_a_pad_type_without_one_is_not_read() {
    for kind in ["smd", "connect"] {
        let drill = |clause: &str| read(&pad(&format!("{kind} rect {FULL} {clause}"))).drill;
        assert_eq!(drill("(drill 0.8)"), None);
        let offset = drill("(drill 0.8 (offset 0.1 0))").unwrap();
        assert_eq!((offset.hole, offset.offset_nm), (None, Some((100_000, 0))));
    }
}

#[test]
fn an_equal_drill_pair_reads_as_a_round_hole() {
    use super::pad_spec::Hole::Round;
    for (drill, offset_nm) in [
        ("(drill 0.8 0.8)", None),
        ("(drill 0.8 0.8 (offset 0.1 0))", Some((100_000, 0))),
    ] {
        let spec = read(&pad(&format!("thru_hole circle {FULL} {drill}"))).drill;
        assert_eq!(
            spec.map(|drill| (drill.hole.unwrap(), drill.offset_nm)),
            Some((
                Round {
                    diameter_nm: 800_000
                },
                offset_nm
            )),
            "{drill}"
        );
    }
}

#[test]
fn margins_and_kind_read_from_their_clauses() {
    let spec = read(&pad(&format!(
        "np_thru_hole circle {FULL} (drill oval 1.5) (solder_mask_margin -0.05) \
         (solder_paste_margin 0.1) (solder_paste_margin_ratio -0.2)"
    )));
    assert_eq!(spec.kind, PadKind::NpThruHole);
    assert_eq!(
        (
            spec.margins.solder_mask_nm,
            spec.margins.solder_paste_nm,
            spec.margins.solder_paste_ratio
        ),
        (Some(-50_000), Some(100_000), Some(-0.2))
    );
    assert_eq!(
        spec.drill.unwrap().hole.unwrap(),
        super::pad_spec::Hole::Oval {
            width_nm: 1_500_000,
            height_nm: 1_500_000
        }
    );
    assert!(!spec.remove_unused_layers);
    assert_ne!(spec.fab_property, Some(PadFabProperty::Bga));
}

/// Values the legacy reader defaulted or kept ambiguous are refused on the
/// clause that holds them.
#[test]
fn malformed_or_repeated_modelled_clauses_are_refused_by_name() {
    for (body, clause) in [
        ("smd rect (at 0 0 spin) (size 1 1) (layers \"F.Cu\")", "at"),
        ("smd rect (at 0 0) (at 1 1) (size 1 1) (layers \"F.Cu\")", "at"),
        ("smd rect (at 0 0) (size 0.0000001 1) (layers \"F.Cu\")", "size"),
        ("smd rect (at 0 0) (size 1 1) (layers \"F.Cu\") (roundrect_rratio 0.25)", "roundrect_rratio"),
        ("smd roundrect (at 0 0) (size 1 1) (layers \"F.Cu\") (roundrect_rratio x)", "roundrect_rratio"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill x) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1 2) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1 2 (offset 0 0)) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 0) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill (offset 1 0)) (layers \"*.Cu\")", "drill"),
        ("np_thru_hole circle (at 0 0) (size 1 1) (drill (offset 1 0)) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1 (offset 0 3000)) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1 (offset 0 -2147.483648)) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1 (offset 0 0) (offset 1 1)) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1 (offset x 0)) (layers \"*.Cu\")", "drill"),
        ("thru_hole circle (at 0 0) (size 1 1) (drill 1) (layers \"*.Cu\") (remove_unused_layers maybe)", "remove_unused_layers"),
        ("smd rect (at 0 0) (size 1 1) (layers \"F.Cu\") (solder_mask_margin wide)", "solder_mask_margin"),
        ("smd rect (at 0 0) (size 1 1) (layers \"F.Cu\") (solder_paste_margin_ratio inf)", "solder_paste_margin_ratio"),
        ("smd rect (at 0 0) (size 1 1) (layers \"F.Cu\") (property pad_prop_bga pad_prop_bga)", "property"),
    ] {
        assert_eq!(refused_clause(&pad(body)), clause, "{body}");
    }
}

#[test]
fn a_layer_list_with_a_nested_or_blank_entry_or_no_entries_is_refused() {
    for layers in [
        "(layers \"F.Cu\" (\"B.Cu\"))",
        "(layers)",
        "(layers \"\")",
        "(layers \"F.Cu\" \"\")",
        "(layers \"\" \"F.Cu\")",
    ] {
        assert_eq!(
            refused_clause(&pad(&format!("smd rect (at 0 0) (size 1 1) {layers}"))),
            "layers",
            "{layers}"
        );
    }
    assert_eq!(
        read(&pad(
            "smd rect (at 0 0) (size 1 1) (layers \"F.Cu\" F.Mask)"
        ))
        .layers,
        ["F.Cu", "F.Mask"]
    );
}

#[test]
fn a_modelled_clause_with_a_trailing_argument_is_refused() {
    let base = "thru_hole roundrect (at 0 0 90) (size 1 1) (layers \"*.Cu\")";
    for (extra, clause) in [
        ("(drill 1)", None),
        ("(drill oval 1 2 (offset 0 1))", None),
        ("(drill 1) (remove_unused_layers)", None),
        ("(drill 1 (offset 0 1 2))", Some("drill")),
        (
            "(drill 1) (roundrect_rratio 0.25 0.1)",
            Some("roundrect_rratio"),
        ),
        ("(drill 1) (chamfer_ratio 0.25 0.1)", Some("chamfer_ratio")),
        (
            "(drill 1) (solder_mask_margin 0.1 0.2)",
            Some("solder_mask_margin"),
        ),
        (
            "(drill 1) (solder_paste_margin 0.1 0.2)",
            Some("solder_paste_margin"),
        ),
        (
            "(drill 1) (solder_paste_margin_ratio 0.1 0.2)",
            Some("solder_paste_margin_ratio"),
        ),
        (
            "(drill 1) (remove_unused_layers no yes)",
            Some("remove_unused_layers"),
        ),
        ("(drill 1) (zone_connect 2 1)", Some("zone_connect")),
    ] {
        let text = pad(&format!("{base} {extra}"));
        let outcome = PadSpec::from_sexp(&parse_sexp(&text).unwrap()).map(|_| ());
        assert_eq!(
            outcome
                .map_err(|refusal| refusal.clause().to_string())
                .err(),
            clause.map(str::to_string),
            "{extra}"
        );
    }
    for (clause, malformed) in [
        ("size", "smd rect (at 0 0) (size 1 2 3) (layers \"F.Cu\")"),
        ("at", "smd rect (at 0 0 90 1) (size 1 1) (layers \"F.Cu\")"),
    ] {
        assert_eq!(refused_clause(&pad(malformed)), clause, "{malformed}");
    }
}

#[test]
fn a_repeated_chamfer_corner_is_refused() {
    assert_eq!(
        refused_clause(&pad(&format!(
            "smd roundrect {FULL} (chamfer top_left top_left)"
        ))),
        "chamfer"
    );
}

#[test]
fn identity_clauses_place_and_every_other_unmodelled_clause_is_refused_live() {
    let text = pad(&format!("smd rect {FULL} (uuid \"a\") (tstamp \"b\")"));
    assert!(matches!(modelled(&text), Outcome::Placed(_)));
    for clause in [
        "(teardrops (enabled no))",
        "(die_length 1)",
        "(future_clause)",
    ] {
        let text = pad(&format!("smd rect {FULL} {clause}"));
        match modelled(&text) {
            Outcome::Refused { message, .. } => {
                assert!(
                    message.contains("is not supported by typed IPC"),
                    "{message}"
                )
            }
            Outcome::Placed(pad) => panic!("{text}: {pad}"),
        }
    }
}

/// `None` is a pad that follows the footprint and the board; zero is an
/// override, which KiCad reads only from format 20240202 on.
#[test]
fn the_live_payload_carries_each_margin_and_reads_zero_as_kicad_does() {
    let live = |format: &str, clauses: &str| {
        let source = format!(
            "(footprint \"F\" {format} (layer \"F.Cu\") (pad \"1\" smd rect {FULL} {clauses}))"
        );
        let margins = super::pad_spec::ipc_pad_definitions(&source)
            .unwrap()
            .remove(0)
            .margins;
        (
            margins.solder_mask_mm,
            margins.solder_paste_mm,
            margins.solder_paste_ratio,
        )
    };
    const ZEROS: &str =
        "(solder_mask_margin 0) (solder_paste_margin 0) (solder_paste_margin_ratio 0)";
    const KICAD_10: &str = "(version 20260206)";
    assert_eq!(live(KICAD_10, ""), (None, None, None));
    assert_eq!(
        live(KICAD_10, "(solder_mask_margin 0.05)"),
        (Some(0.05), None, None)
    );
    assert_eq!(
        live(KICAD_10, "(solder_paste_margin -0.03)"),
        (None, Some(-0.03), None)
    );
    assert_eq!(
        live(KICAD_10, "(solder_paste_margin_ratio -0.1)"),
        (None, None, Some(-0.1))
    );
    let zeros = (Some(0.0), Some(0.0), Some(0.0));
    assert_eq!(live(KICAD_10, ZEROS), zeros);
    assert_eq!(live("(version 20240202)", ZEROS), zeros);
    for old in ["(version 20240201)", ""] {
        assert_eq!(live(old, ZEROS), (None, None, None), "{old}");
        assert_eq!(
            live(old, "(solder_mask_margin 0.05) (solder_paste_margin 0)"),
            (Some(0.05), None, None),
            "{old}"
        );
    }
}

/// KiCad saves a ratio with 10 digits. Sending more would make a refresh see
/// a change after each reload of the board.
#[test]
fn a_live_paste_ratio_has_the_digits_kicad_saves() {
    let source = format!(
        "(footprint \"F\" (pad \"1\" smd rect {FULL} (solder_paste_margin_ratio -0.3333333333333333)))"
    );
    let pad = super::pad_spec::ipc_pad_definitions(&source)
        .unwrap()
        .remove(0);
    assert_eq!(pad.margins.solder_paste_ratio, Some(-0.3333333333));
}
