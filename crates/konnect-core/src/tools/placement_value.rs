use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub(super) const NETLIST_EXPORT_LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PlacementValue {
    Argument(String),
    Schematic(String),
    Library { warning: String },
}

impl PlacementValue {
    pub(super) fn explicit(&self) -> Option<&str> {
        match self {
            Self::Argument(value) | Self::Schematic(value) => Some(value),
            Self::Library { .. } => None,
        }
    }

    pub(super) fn source(&self) -> &'static str {
        match self {
            Self::Argument(_) => "argument",
            Self::Schematic(_) => "schematic",
            Self::Library { .. } => "library",
        }
    }

    pub(super) fn warning(&self) -> Option<&str> {
        match self {
            Self::Library { warning } => Some(warning),
            _ => None,
        }
    }
}

/// The Value a placement writes: the argument, else the schematic symbol
/// with the same reference (KiCad's own netlist export, so child sheet
/// instances and symbols with no Footprint count), else the library name.
pub(super) async fn resolve(
    cli: &str,
    board: &Path,
    reference: &str,
    argument: Option<String>,
    limit: Duration,
) -> PlacementValue {
    if let Some(value) = argument {
        return PlacementValue::Argument(value);
    }
    let schematic = board.with_extension("kicad_sch");
    if schematic.to_str().is_none() {
        return library(format!(
            "the schematic path {} is not valid UTF-8, so kicad-cli cannot be given it; the footprint's library name was used as the Value",
            schematic.display()
        ));
    }
    if !schematic.is_file() {
        return library(format!(
            "no schematic at {}; the footprint's library name was used as the Value",
            schematic.display()
        ));
    }
    let values = match exported_values(cli, &schematic, limit).await {
        Ok(values) => values,
        Err(error) => {
            return library(format!(
                "schematic netlist export failed, so the footprint's library name was used as the Value: {error:#}"
            ))
        }
    };
    let Some(value) = values.get(reference) else {
        return library(format!(
            "{} has no symbol with reference {reference}; the footprint's library name was used as the Value",
            schematic.display()
        ));
    };
    if value.is_empty() {
        return library(format!(
            "the schematic Value of {reference} is empty; the footprint's library name was used as the Value"
        ));
    }
    match super::pcb_saved_reads::validate_value(value) {
        Ok(()) => PlacementValue::Schematic(value.clone()),
        Err(reason) => library(format!(
            "the schematic Value of {reference} cannot be written ({reason}); the footprint's library name was used as the Value"
        )),
    }
}

fn library(warning: String) -> PlacementValue {
    PlacementValue::Library { warning }
}

async fn exported_values(
    cli: &str,
    schematic: &Path,
    limit: Duration,
) -> anyhow::Result<HashMap<String, String>> {
    let staged = tempfile::tempdir()?;
    let netlist = staged.path().join("components.net");
    if netlist.to_str().is_none() {
        anyhow::bail!(
            "the temporary netlist path {} is not valid UTF-8",
            netlist.display()
        );
    }
    tokio::time::timeout(
        limit,
        super::cli::export_netlist(cli, schematic, &netlist, "kicadsexpr"),
    )
    .await
    .map_err(|_| anyhow::anyhow!("kicad-cli timed out after {limit:?}"))??;
    let exported = tokio::fs::read_to_string(&netlist).await?;
    super::pcb_sync::netlist_values(&exported)
}
