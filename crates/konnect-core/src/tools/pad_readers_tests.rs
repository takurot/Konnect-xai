use super::library::handle_get_footprint_info;
use super::pad_spec::{ipc_pad_definitions, PadFabProperty, PadSpec};
use crate::router::ToolRouter;
use crate::tools::{ServerConfig, ToolContext};
use konnect_sexp::{parse_sexp, SexpNode};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn kicad_fixtures(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            kicad_fixtures(&path, found);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "kicad_mod" || ext == "kicad_pcb")
        {
            found.push(path);
        }
    }
}

fn footprint_pads<'a>(node: &'a SexpNode, pads: &mut Vec<&'a SexpNode>) {
    for child in node.children().unwrap_or_default() {
        match child.head() {
            Some("pad") if node.head() == Some("footprint") => pads.push(child),
            Some(_) => footprint_pads(child, pads),
            None => {}
        }
    }
}

/// Every pad KiCad saved in a committed board or footprint, with its file.
fn committed_pads() -> Vec<(PathBuf, SexpNode)> {
    let mut fixtures = Vec::new();
    kicad_fixtures(&fixture_root(), &mut fixtures);
    fixtures.sort();
    let mut found = Vec::new();
    for path in fixtures {
        let Ok(tree) = parse_sexp(&std::fs::read_to_string(&path).unwrap()) else {
            continue;
        };
        let mut pads = Vec::new();
        footprint_pads(&tree, &mut pads);
        found.extend(pads.into_iter().map(|pad| (path.clone(), pad.clone())));
    }
    found
}

#[test]
fn every_pad_in_a_committed_board_or_footprint_reads_through_the_model() {
    let pads = committed_pads();
    assert!(pads.len() > 135, "{} pads", pads.len());
    let refused: Vec<String> = pads
        .iter()
        .filter_map(|(path, pad)| {
            PadSpec::from_sexp(pad)
                .err()
                .map(|refusal| format!("{}: {refusal} ({pad:?})", path.display()))
        })
        .collect();
    assert!(refused.is_empty(), "{refused:#?}");
}

#[test]
fn a_kicad_press_fit_pad_reads_its_fabrication_property() {
    let source =
        std::fs::read_to_string(fixture_root().join("pad_fab_properties_kicad10.kicad_mod"))
            .unwrap();
    let tree = parse_sexp(&source).unwrap();
    let tokens: Vec<_> = tree
        .find_all("pad")
        .into_iter()
        .map(|pad| {
            PadSpec::from_sexp(pad)
                .map(|(spec, _)| spec.fab_property.map(PadFabProperty::token))
                .map_err(|refusal| refusal.to_string())
        })
        .collect();
    let expected = [
        "bga",
        "fiducial_glob",
        "fiducial_loc",
        "testpoint",
        "heatsink",
        "castellated",
        "mechanical",
        "pressfit",
    ]
    .map(|name| Ok(Some(format!("pad_prop_{name}"))));
    let tokens: Vec<_> = tokens
        .into_iter()
        .map(|token| token.map(|token| token.map(str::to_string)))
        .collect();
    assert_eq!(tokens, expected);
}

/// `repair_corrupted_footprints` rebuilds each pad from this payload, so a
/// clause the payload cannot carry must stop the rebuild, not vanish from it.
#[test]
fn the_live_pad_payload_refuses_a_kicad_pad_clause_it_cannot_carry() {
    for (fixture, clause) in [
        ("pad_zone_connect_kicad10.kicad_mod", "zone_connect"),
        ("pad_drill_shapes_kicad10.kicad_mod", "nested drill"),
        ("pad_fab_properties_kicad10.kicad_mod", "'property'"),
    ] {
        let source = std::fs::read_to_string(fixture_root().join(fixture)).unwrap();
        let error = ipc_pad_definitions(&source)
            .map(|pads| format!("{} pads placed", pads.len()))
            .expect_err(fixture)
            .to_string();
        assert!(error.contains(clause), "{fixture}: {error}");
    }
}

fn ctx() -> ToolContext {
    ToolContext::new(ServerConfig::default(), Arc::new(ToolRouter::new()))
}

async fn footprint_info(pads: &str) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("X.kicad_mod");
    std::fs::write(
        &path,
        format!("(footprint \"X\" (version 20260206) (layer \"F.Cu\")\n{pads}\n)\n"),
    )
    .unwrap();
    let result = handle_get_footprint_info(
        &json!({"footprint_path": path.display().to_string(), "include_pads": true}),
        &ctx(),
    )
    .await
    .unwrap();
    let text = match result.content.first() {
        Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
        other => panic!("{other:?}"),
    };
    (result.is_error, text)
}

#[tokio::test]
async fn a_saved_pad_the_model_refuses_is_refused_naming_its_clause() {
    for (pad, clause) in [
        (
            "(pad \"1\" smt rect (at 0 0) (size 1 1) (layers \"F.Cu\"))",
            "pad type 'smt'",
        ),
        (
            "(pad \"1\" smd rect (at 0 0) (layers \"F.Cu\"))",
            "missing its size",
        ),
        (
            "(pad \"1\" thru_hole circle (at 0 0) (size 1 1) (drill 1 2) (layers \"*.Cu\"))",
            "pad drill is invalid",
        ),
    ] {
        let (is_error, text) = footprint_info(pad).await;
        assert!(is_error, "{pad}: {text}");
        assert!(text.contains(clause), "{pad}: {text}");
    }
}

#[tokio::test]
async fn an_absent_ratio_reads_as_null_not_zero() {
    let (is_error, text) = footprint_info(
        "(pad \"1\" smd roundrect (at 0 0) (size 2 1) (layers \"F.Cu\"))\n\
         (pad \"2\" smd roundrect (at 3 0) (size 2 1) (layers \"F.Cu\") (chamfer top_left))",
    )
    .await;
    assert!(!is_error, "{text}");
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    let copper = |pad: usize| body["pads"][pad]["copper_layers"][0].clone();
    assert!(copper(0)["corner_rounding_ratio"].is_null(), "{body}");
    assert!(copper(1)["corner_rounding_ratio"].is_null(), "{body}");
    assert!(copper(1)["chamfer_ratio"].is_null(), "{body}");
    assert_eq!(body["pads"][1]["shape"], "chamfered_rect", "{body}");
}
