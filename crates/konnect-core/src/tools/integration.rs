//! `integration` toolset — JLCPCB parts database, datasheet enrichment, and Freerouting discovery.
//!
//! JLCPCB tools query a local SQLite cache of the JLCPCB parts database.
//! Freerouting discovery locates the JAR and verifies the Java runtime. Konnect
//! does not advertise an autorouter until it has a real PCB-editor bridge.
//! Datasheet enrichment uses the LCSC HTTP API.
//!
//! The three network calls (JLCPCB database download, LCSC datasheet lookups)
//! go through `get_with_backoff`, which retries transient failures (network
//! errors, 429, 5xx) with exponential backoff before giving up.
//!
//! The three JLCPCB query tools (`search_jlcpcb_parts`, `get_jlcpcb_part`,
//! `suggest_jlcpcb_alternatives`) cache results in `ToolContext::jlcpcb_cache`
//! (5-minute TTL) to avoid re-running an identical SQLite query for repeated
//! lookups within a session. Responses carry a `"cached"` field so callers
//! can see whether a given result came from cache.

use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tool;
use crate::tools::{get_path, lcsc_packages, require_str, ToolContext, ToolDef};
use konnect_sexp::{
    command::{commit_command, prepare_command, ItemId, SchematicCommand},
    parse_sexp,
    writer::{find_direct_child_blocks, read_consistent},
    SexpError, SexpNode,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

const JLCPCB_FEED_BASE_URL: &str = "https://bouni.github.io/kicad-jlcpcb-tools";
const JLCPCB_FEED_SENTINEL: &str = "chunk_num_current_parts_fts5.txt";
const JLCPCB_FEED_ARCHIVE: &str = "current-parts-fts5.db.zip";
const JLCPCB_MAX_CHUNKS: usize = 64;
const JLCPCB_MAX_ARCHIVE_BYTES: u64 = 1_073_741_824;
const JLCPCB_MAX_DATABASE_BYTES: u64 = 8_589_934_592;

// ─── Tool definitions ─────────────────────────────────────────────────────────

pub fn tools() -> Vec<ToolDef> {
    vec![
        tool!(
            "download_jlcpcb_database",
            "Download or update the local JLCPCB component parts database cache (SQLite).",
            json!({
                "type": "object",
                "properties": {
                    "output_path": { "type": "string", "description": "Local path to store the SQLite database file (optional, uses config default)" },
                    "force": { "type": "boolean", "description": "Force re-download even if cache exists", "default": false }
                },
                "required": []
            }),
            |args, ctx| async move { handle_download_jlcpcb(args, ctx).await }
        ),
        tool!(
            "search_jlcpcb_parts",
            "Search the local JLCPCB component database by keyword, value, or category. The query is split on whitespace and a part matches only if every word appears, in any order, in its LCSC number, MPN, package, manufacturer or description; case-insensitive. Electrical values match whole tokens; missing fields are null. The results include the categories on the returned page.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search words, separated by spaces. A part must contain every word, in any order, in its LCSC number, MPN, package, manufacturer or description (case-insensitive; electrical values match whole tokens; % and _ are literal)" },
                    "category": { "type": "string", "description": "Component category filter (optional)" },
                    "basic_only": { "type": "boolean", "description": "Restrict to JLCPCB Basic Library parts only", "default": false },
                    "in_stock": { "type": "boolean", "description": "Only return parts currently in stock", "default": true },
                    "limit": { "type": "integer", "description": "Maximum number of results", "default": 20 }
                },
                "required": ["query"]
            }),
            |args, ctx| async move { handle_search_jlcpcb_parts(args, ctx).await }
        ),
        tool!(
            "get_jlcpcb_part",
            "Retrieve full details for a single JLCPCB part by its LCSC part number.",
            json!({
                "type": "object",
                "properties": {
                    "lcsc_id": { "type": "string", "description": "LCSC part number (e.g. 'C14663')" }
                },
                "required": ["lcsc_id"]
            }),
            |args, ctx| async move { handle_get_jlcpcb_part(args, ctx).await }
        ),
        tool!(
            "suggest_jlcpcb_alternatives",
            "Suggest JLCPCB-stocked parts with the same value in the package a KiCad footprint uses. The footprint is mapped to LCSC's package names, the value must match as a whole value, and parts below a stock floor are excluded. Results rank Basic, then Preferred, then Extended parts, then known price and stock; the response states the package names matched, the ranking, and what was excluded.",
            json!({
                "type": "object",
                "properties": {
                    "value": { "type": "string", "description": "Component value or part number, matched case-insensitively as a whole value (no digit or '.' directly before or after) against the part description and manufacturer part number, e.g. '100nF', '10k', 'AMS1117-3.3'. Unit spellings are not converted: '100nF' does not find '0.1uF'" },
                    "footprint": { "type": "string", "description": "KiCad footprint ID such as 'Capacitor_SMD:C_0402_1005Metric', or LCSC's own package name without a library prefix, such as '0402' or 'LQFP-48(7x7)'. A library footprint with no known LCSC package is refused" },
                    "max_price_usd": { "type": "number", "description": "Keep only parts whose known unit price is at or below this, in USD (optional). Parts with an unknown price are excluded when it is set" },
                    "min_stock_count": { "type": "integer", "minimum": 0, "description": "Exclude parts with fewer units in stock. Raise it to the build quantity", "default": 100 },
                    "prefer_basic": { "type": "boolean", "description": "Rank JLCPCB Basic parts first, then Preferred, then Extended, before price. Extended parts add a setup fee per unique part", "default": true },
                    "limit": { "type": "integer", "description": "Maximum number of suggestions", "default": 5 }
                },
                "required": ["value", "footprint"]
            }),
            |args, ctx| async move { handle_suggest_alternatives(args, ctx).await }
        ),
        tool!(
            "get_jlcpcb_database_stats",
            "Return statistics about the local JLCPCB database cache: part count, last updated, file size.",
            json!({
                "type": "object",
                "properties": {},
                "required": []
            }),
            |args, ctx| async move { handle_jlcpcb_stats(args, ctx).await }
        ),
        tool!(
            "enrich_datasheets",
            "Fetch and cache datasheet URLs for all components in a schematic using the LCSC API.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "overwrite_existing": { "type": "boolean", "description": "Replace existing Datasheet fields", "default": false }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_enrich_datasheets(args, ctx).await }
        ),
        tool!(
            "get_datasheet_url",
            "Retrieve the datasheet URL for a component by MPN or LCSC ID.",
            json!({
                "type": "object",
                "properties": {
                    "mpn": { "type": "string", "description": "Manufacturer part number (optional)" },
                    "lcsc_id": { "type": "string", "description": "LCSC part number (optional)" }
                },
                "required": []
            }),
            |args, ctx| async move { handle_get_datasheet_url(args, ctx).await }
        ),
        tool!(
            "check_freerouting",
            "Locate a Freerouting installation, including KiCad PCM plugin directories, and verify that its Java runtime is available.",
            json!({
                "type": "object",
                "properties": {
                    "jar_path": { "type": "string", "description": freerouting_jar_path_description() }
                },
                "required": []
            }),
            |args, ctx| async move { handle_check_freerouting(args, ctx).await }
        ),
        tool!(
            "route_specctra_dsn",
            "Route an existing Specctra DSN through the local Freerouting JAR's native headless MCP server and create a new SES file. Uses the documented session/job state machine, never sends board data to a cloud service, and never replaces an existing output.",
            json!({
                "type": "object",
                "properties": {
                    "dsn_path": { "type": "string", "description": "Existing Specctra .dsn input" },
                    "ses_output_path": { "type": "string", "description": "New .ses output path; existing files are never replaced" },
                    "jar_path": { "type": "string", "description": freerouting_jar_path_description() },
                    "max_passes": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "optimizer_enabled": { "type": "boolean" },
                    "job_timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 86400 },
                    "overall_timeout_seconds": { "type": "integer", "minimum": 10, "maximum": 86400, "default": 900 }
                },
                "required": ["dsn_path", "ses_output_path"]
            }),
            |args, ctx| async move { handle_route_specctra_dsn(args, ctx).await }
        ),
    ]
}

// ─── JLCPCB database path helper ─────────────────────────────────────────────

fn default_jlcpcb_db_path() -> anyhow::Result<PathBuf> {
    use konnect_sexp::state::{self, StateDir};

    let state = StateDir::resolve().map_err(anyhow::Error::msg)?;
    Ok(state.existing_or_default("jlcpcb.db", || {
        #[cfg(windows)]
        let old = state::legacy_roaming_dir();
        #[cfg(not(windows))]
        let old = state::legacy_home_dir();
        old.map(|dir| dir.join("jlcpcb.db"))
    }))
}

pub(super) fn resolve_db_path(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<PathBuf> {
    if let Some(p) = args["output_path"].as_str() {
        return Ok(PathBuf::from(p));
    }
    if let Some(p) = &ctx.config.jlcpcb_db_path {
        return Ok(p.clone());
    }
    default_jlcpcb_db_path()
}

#[cfg(test)]
mod configured_db_path_tests {
    use super::*;
    use crate::mcp::handler::McpHandler;
    use crate::tools::ServerConfig;

    #[tokio::test]
    async fn blank_database_configuration_uses_the_default_through_served_tools() {
        const CHILD: &str = "KONNECT_TEST_JLCPCB_PATH_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Isolate platform path environment from other tests and user caches.
            let dir = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tools::integration::configured_db_path_tests::blank_database_configuration_uses_the_default_through_served_tools",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("KONNECT_STATE_DIR", dir.path().join("state"))
                .env("APPDATA", dir.path())
                .env("HOME", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let default = default_jlcpcb_db_path().unwrap();
        std::fs::create_dir_all(default.parent().unwrap()).unwrap();
        let configured = default.with_file_name(" configured.db");
        let override_path = default.with_file_name("override.db");
        for path in [&default, &configured, &override_path] {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch("CREATE TABLE components (LCSC TEXT, MFR_Part TEXT, Package TEXT, Manufacturer TEXT, Library_Type TEXT, Description TEXT, Datasheet TEXT, Price REAL, Stock INTEGER, Category TEXT);")
                .unwrap();
            conn.execute("INSERT INTO components VALUES ('C678', ?1, '0603', 'Test', 'Basic', 'path probe', '', 0.1, 10, 'Test')", [path.to_str().unwrap()]).unwrap();
        }
        for (setting, expected) in [
            (None, default.clone()),
            (Some(PathBuf::new()), default.clone()),
            (Some(PathBuf::from(" \t\n ")), default.clone()),
            (Some(configured.clone()), configured.clone()),
        ] {
            let config = ServerConfig {
                jlcpcb_db_path: setting.clone(),
                eager_toolsets: true,
                ..Default::default()
            };
            let direct = ToolContext::new(
                config.clone(),
                std::sync::Arc::new(crate::router::ToolRouter::new()),
            );
            assert_eq!(resolve_db_path(&json!({}), &direct).unwrap(), expected);
            let handler = McpHandler::new(config).await.unwrap();
            for selected in [&expected, &override_path] {
                for (name, mut arguments) in [
                    ("download_jlcpcb_database", json!({})),
                    ("search_jlcpcb_parts", json!({"query": "path probe"})),
                ] {
                    if selected == &override_path {
                        if name == "search_jlcpcb_parts" {
                            continue;
                        }
                        arguments["output_path"] = json!(override_path);
                    }
                    let response = handler
                        .handle_message(json!({
                            "jsonrpc": "2.0", "id": 678, "method": "tools/call",
                            "params": {"name": name, "arguments": arguments}
                        }))
                        .await
                        .unwrap()
                        .result
                        .unwrap();
                    assert_ne!(response["isError"], true, "{name}: {response}");
                    let body: serde_json::Value =
                        serde_json::from_str(response["content"][0]["text"].as_str().unwrap())
                            .unwrap();
                    if name == "download_jlcpcb_database" {
                        assert_eq!(body["status"], "already_exists");
                        assert_eq!(body["path"], json!(selected));
                    } else {
                        assert_eq!(body["results"][0]["mpn"], json!(selected));
                    }
                }
            }
        }
    }
}

// ─── Retry/backoff for external HTTP calls ────────────────────────────────────
//
// JLCPCB database download and LCSC datasheet lookups are the only genuinely
// networked calls in this toolset (everything else queries the local SQLite
// cache). Both are prone to transient failures — timeouts, connection resets,
// rate limiting — that a simple retry clears up without any user action.

/// Retry policy: 3 attempts total, exponential backoff starting at 300ms
/// (300ms, then 600ms between attempts).
const RETRY_MAX_ATTEMPTS: u32 = 3;
const RETRY_BASE_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// Whether an HTTP status is worth retrying. 429 (rate limited) and 5xx
/// (server-side) are transient; other 4xx (404, 401, ...) are not — retrying
/// a "not found" or "unauthorized" wastes time and won't change the outcome.
fn is_transient_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Delay before the next attempt, given the attempt number just made (1-based).
fn backoff_delay(attempt: u32) -> std::time::Duration {
    RETRY_BASE_DELAY * 2u32.pow(attempt.saturating_sub(1))
}

/// GET `url` with retry/backoff for transient failures (network-level errors,
/// 429, and 5xx). Returns the last response/error once attempts are exhausted.
async fn get_with_backoff(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<reqwest::Response> {
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status();
                if !is_transient_status(status) || attempt >= RETRY_MAX_ATTEMPTS {
                    return Ok(resp);
                }
                tracing::warn!(
                    "[BETA] {} returned {} (attempt {}/{}), retrying",
                    url,
                    status,
                    attempt,
                    RETRY_MAX_ATTEMPTS
                );
            }
            Err(e) => {
                if attempt >= RETRY_MAX_ATTEMPTS {
                    return Err(e.into());
                }
                tracing::warn!(
                    "[BETA] request to {} failed (attempt {}/{}): {}, retrying",
                    url,
                    attempt,
                    RETRY_MAX_ATTEMPTS,
                    e
                );
            }
        }
        tokio::time::sleep(backoff_delay(attempt)).await;
    }
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

fn parse_jlcpcb_chunk_count(value: &str) -> anyhow::Result<usize> {
    let chunk_count = value
        .trim()
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!("Invalid JLCPCB feed chunk count: {value:?}"))?;
    if !(1..=JLCPCB_MAX_CHUNKS).contains(&chunk_count) {
        anyhow::bail!(
            "JLCPCB feed chunk count {chunk_count} is outside the supported range 1..={JLCPCB_MAX_CHUNKS}"
        );
    }
    Ok(chunk_count)
}

async fn download_jlcpcb_archive(
    client: &reqwest::Client,
    archive_path: &Path,
) -> anyhow::Result<(usize, u64)> {
    let sentinel_url = format!("{JLCPCB_FEED_BASE_URL}/{JLCPCB_FEED_SENTINEL}");
    let sentinel_response = get_with_backoff(client, &sentinel_url).await?;
    if !sentinel_response.status().is_success() {
        anyhow::bail!(
            "Failed to read JLCPCB feed manifest: HTTP {}",
            sentinel_response.status()
        );
    }
    let chunk_count = parse_jlcpcb_chunk_count(&sentinel_response.text().await?)?;

    let mut archive = tokio::fs::File::create(archive_path).await?;
    let mut downloaded_bytes = 0u64;
    for chunk_number in 1..=chunk_count {
        let chunk_url = format!("{JLCPCB_FEED_BASE_URL}/{JLCPCB_FEED_ARCHIVE}.{chunk_number:03}");
        let mut response = get_with_backoff(client, &chunk_url).await?;
        if !response.status().is_success() {
            anyhow::bail!(
                "Failed to download JLCPCB database chunk {chunk_number}/{chunk_count}: HTTP {}",
                response.status()
            );
        }

        while let Some(bytes) = response.chunk().await? {
            downloaded_bytes = downloaded_bytes
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| anyhow::anyhow!("JLCPCB archive size overflow"))?;
            if downloaded_bytes > JLCPCB_MAX_ARCHIVE_BYTES {
                anyhow::bail!(
                    "JLCPCB archive exceeds the {} byte safety limit",
                    JLCPCB_MAX_ARCHIVE_BYTES
                );
            }
            archive.write_all(&bytes).await?;
        }
    }
    archive.sync_all().await?;
    Ok((chunk_count, downloaded_bytes))
}

fn extract_jlcpcb_database(
    archive_path: &Path,
    output_path: &Path,
    max_database_bytes: u64,
) -> anyhow::Result<()> {
    let archive_file = std::fs::File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(archive_file)?;
    if archive.len() != 1 {
        anyhow::bail!(
            "JLCPCB archive must contain exactly one database file; found {} entries",
            archive.len()
        );
    }

    let mut database = archive.by_index(0)?;
    if database.is_dir() || database.enclosed_name().is_none() {
        anyhow::bail!("JLCPCB archive does not contain a safe database file");
    }
    if database.size() > max_database_bytes {
        anyhow::bail!(
            "JLCPCB database exceeds the {} byte safety limit",
            max_database_bytes
        );
    }

    let output_file = std::fs::File::create(output_path)?;
    let mut output = BufWriter::new(output_file);
    io::copy(&mut database, &mut output)?;
    output.into_inner()?.sync_all()?;
    Ok(())
}

fn validate_upstream_schema(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    let mut statement = conn.prepare("PRAGMA table_info(parts)")?;
    let columns: HashSet<String> = statement
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<_>>()?;
    let required = [
        "LCSC Part",
        "First Category",
        "Second Category",
        "MFR.Part",
        "Package",
        "Manufacturer",
        "Library Type",
        "Description",
        "Datasheet",
        "Price",
        "Stock",
    ];
    let missing: Vec<&str> = required
        .into_iter()
        .filter(|column| !columns.contains(*column))
        .collect();
    if !missing.is_empty() {
        anyhow::bail!(
            "JLCPCB feed schema is missing required columns: {}",
            missing.join(", ")
        );
    }
    Ok(())
}

fn build_konnect_jlcpcb_database(upstream_path: &Path, output_path: &Path) -> anyhow::Result<u64> {
    let upstream = rusqlite::Connection::open_with_flags(
        upstream_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    validate_upstream_schema(&upstream)?;
    drop(upstream);

    let mut output = rusqlite::Connection::open(output_path)?;
    output.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;",
    )?;
    let upstream_path = upstream_path.to_string_lossy().into_owned();
    output.execute(
        "ATTACH DATABASE ?1 AS upstream",
        rusqlite::params![upstream_path],
    )?;

    let flags = rusqlite::functions::FunctionFlags::SQLITE_UTF8
        | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC;
    output.create_scalar_function("unit_price", 1, flags, |ctx| {
        let raw = ctx.get_raw(0);
        let price = raw
            .as_str()
            .ok()
            .and_then(|text| {
                let first = text.split(',').next().unwrap_or_default();
                first.rsplit(':').next()?.trim().parse::<f64>().ok()
            })
            .or_else(|| raw.as_f64().ok())
            .or_else(|| raw.as_i64().ok().map(|value| value as f64));
        Ok(price.filter(|value| value.is_finite() && *value > 0.0))
    })?;
    output.create_scalar_function("known_stock", 1, flags, |ctx| {
        let raw = ctx.get_raw(0);
        let stock = raw
            .as_i64()
            .ok()
            .or_else(|| raw.as_str().ok()?.trim().parse().ok());
        Ok(stock.filter(|value| *value >= 0))
    })?;
    let transaction = output.transaction()?;
    transaction.execute_batch(
        "CREATE TABLE components (
             LCSC TEXT NOT NULL PRIMARY KEY,
             MFR_Part TEXT NOT NULL,
             Package TEXT NOT NULL,
             Manufacturer TEXT NOT NULL,
             Library_Type TEXT NOT NULL,
             Description TEXT NOT NULL,
             Datasheet TEXT NOT NULL,
             Price REAL,
             Stock INTEGER,
             Category TEXT NOT NULL
         );
         PRAGMA user_version = 2;",
    )?;
    let imported = transaction.execute(
        "INSERT INTO components (
             LCSC, MFR_Part, Package, Manufacturer, Library_Type,
             Description, Datasheet, Price, Stock, Category
         )
         SELECT
             COALESCE(\"LCSC Part\", ''),
             COALESCE(\"MFR.Part\", ''),
             COALESCE(\"Package\", ''),
             COALESCE(\"Manufacturer\", ''),
             COALESCE(\"Library Type\", ''),
             COALESCE(\"Description\", ''),
             COALESCE(\"Datasheet\", ''),
             unit_price(\"Price\"),
             known_stock(\"Stock\"),
             CASE
                 WHEN COALESCE(\"First Category\", '') = '' THEN COALESCE(\"Second Category\", '')
                 WHEN COALESCE(\"Second Category\", '') = '' THEN \"First Category\"
                 ELSE \"First Category\" || ' / ' || \"Second Category\"
             END
         FROM upstream.parts",
        [],
    )?;
    transaction.execute_batch(
        "CREATE INDEX components_mfr_part_idx ON components(MFR_Part);
         CREATE INDEX components_package_idx ON components(Package);
         CREATE INDEX components_library_stock_idx ON components(Library_Type, Stock);
         CREATE INDEX components_category_idx ON components(Category);",
    )?;
    transaction.commit()?;
    output.execute_batch("DETACH DATABASE upstream; PRAGMA synchronous = FULL;")?;

    let part_count: i64 =
        output.query_row("SELECT COUNT(*) FROM components", [], |row| row.get(0))?;
    if imported == 0 || part_count <= 0 {
        anyhow::bail!("JLCPCB feed did not contain any components");
    }
    let quick_check: String = output.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if quick_check != "ok" {
        anyhow::bail!("Generated JLCPCB database failed validation: {quick_check}");
    }
    drop(output);
    Ok(part_count.try_into()?)
}

struct JlcpcbDownloadWork {
    directory: Option<tempfile::TempDir>,
}

impl JlcpcbDownloadWork {
    fn path(&self) -> &Path {
        self.directory
            .as_ref()
            .expect("live download work owns its directory")
            .path()
    }
}

impl Drop for JlcpcbDownloadWork {
    fn drop(&mut self) {
        let Some(directory) = self.directory.as_ref() else {
            return;
        };
        // A backup can be the only remaining copy after cancellation, panic,
        // or a failed restore. Follow no symlinks and keep on unknown state.
        if matches!(std::fs::symlink_metadata(directory.path().join("previous.db")),
            Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            return;
        }
        if let Some(directory) = self.directory.take() {
            let recovery_path = directory.keep();
            tracing::warn!(recovery_path = %recovery_path.display(),
                "retained JLCPCB work directory because backup absence was not established");
        }
    }
}

fn database_install_uncertain(
    destination: &Path,
    backup_path: &Path,
    staged_path: &Path,
    reason: impl std::fmt::Display,
) -> anyhow::Error {
    SexpError::MutationOutcomeUncertain {
        path: destination.to_path_buf(),
        reason: format!("{reason}; recovery locations: work directory {}, previous-database backup {}, staged database {}. Available backup entries are retained; inspect these paths before retrying",
            backup_path.parent().unwrap_or_else(|| Path::new(".")).display(),
            backup_path.display(), staged_path.display()),
    }.into()
}

fn replace_jlcpcb_database(
    staged_path: &Path,
    destination: &Path,
    backup_path: &Path,
    after_backup: impl FnOnce(),
) -> anyhow::Result<()> {
    let existing = match std::fs::symlink_metadata(destination) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if existing.is_none() {
        konnect_sexp::rename_noreplace(staged_path, destination)?;
        return Ok(());
    }
    anyhow::ensure!(
        existing.is_some_and(|metadata| metadata.is_file()),
        "JLCPCB database destination {} must be absent or a regular file",
        destination.display()
    );
    konnect_sexp::rename_noreplace(destination, backup_path)?;
    if !std::fs::symlink_metadata(backup_path).is_ok_and(|metadata| metadata.is_file()) {
        if let Err(restore_error) = konnect_sexp::rename_noreplace(backup_path, destination) {
            return Err(database_install_uncertain(destination, backup_path, staged_path,
                format!("database destination changed to a non-regular entry and restoration failed ({restore_error})")));
        }
        anyhow::bail!("database destination changed to a non-regular entry; restored it without installing a database");
    }
    after_backup();
    if let Err(install_error) = konnect_sexp::rename_noreplace(staged_path, destination) {
        if let Err(restore_error) = konnect_sexp::rename_noreplace(backup_path, destination) {
            return Err(database_install_uncertain(destination, backup_path, staged_path,
                format!("failed to install the new JLCPCB database ({install_error}) and restore the previous database ({restore_error})")));
        }
        return Err(install_error.into());
    }
    if let Err(cleanup_error) = std::fs::remove_file(backup_path) {
        return Err(database_install_uncertain(destination, backup_path, staged_path,
            format!("new database installed, but previous-database backup cleanup failed ({cleanup_error})")));
    }
    Ok(())
}

async fn finalize_jlcpcb_download(
    work_dir: tempfile::TempDir,
    db_path: PathBuf,
    after_backup: impl FnOnce() + Send + 'static,
) -> anyhow::Result<(u64, u64)> {
    crate::tools::blocking_work::spawn_tracked_blocking(move || {
        // Move ownership into the closure before scheduling; dropping the
        // async waiter cannot remove the running worker's staged/backup files.
        let work = JlcpcbDownloadWork {
            directory: Some(work_dir),
        };
        let archive_path = work.path().join(JLCPCB_FEED_ARCHIVE);
        let upstream_path = work.path().join("upstream.db");
        let staged_path = work.path().join("konnect.db");
        let backup_path = work.path().join("previous.db");
        extract_jlcpcb_database(&archive_path, &upstream_path, JLCPCB_MAX_DATABASE_BYTES)?;
        let part_count = build_konnect_jlcpcb_database(&upstream_path, &staged_path)?;
        let size_bytes = std::fs::metadata(&staged_path)?.len();
        replace_jlcpcb_database(&staged_path, &db_path, &backup_path, after_backup)?;
        Ok::<_, anyhow::Error>((part_count, size_bytes))
    })
    .await?
}

async fn handle_download_jlcpcb(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let db_path = resolve_db_path(args, ctx)?;
    let force = args["force"].as_bool().unwrap_or(false);

    if db_path.exists() && !force {
        let meta = tokio::fs::metadata(&db_path).await?;
        return Ok(CallToolResult::text(
            serde_json::to_string(&json!({
                "status": "already_exists",
                "path": db_path.to_str().unwrap_or(""),
                "size_bytes": meta.len(),
                "note": "Use force=true to re-download"
            }))
            .unwrap(),
        ));
    }

    if let Some(parent) = db_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()?;

    let db_parent = db_path.parent().unwrap_or_else(|| Path::new("."));
    let work_dir = tempfile::Builder::new()
        .prefix("konnect-jlcpcb-")
        .tempdir_in(db_parent)?;
    let archive_path = work_dir.path().join(JLCPCB_FEED_ARCHIVE);

    let (chunk_count, downloaded_bytes) = download_jlcpcb_archive(&client, &archive_path).await?;
    let (part_count, size_bytes) =
        finalize_jlcpcb_download(work_dir, db_path.clone(), || {}).await?;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "success": true,
            "path": db_path.to_str().unwrap_or(""),
            "size_bytes": size_bytes,
            "part_count": part_count,
            "source": JLCPCB_FEED_BASE_URL,
            "downloaded_chunks": chunk_count,
            "downloaded_bytes": downloaded_bytes
        }))
        .unwrap(),
    ))
}

/// Build a deterministic cache key from a tool name, the resolved DB path
/// (so pointing at a different `output_path` never serves stale results),
/// and the query parameters that affect the result set.
fn cache_key(tool: &str, db_path: &std::path::Path, parts: &[&str]) -> String {
    serde_json::to_string(&(tool, db_path.to_string_lossy(), parts)).unwrap()
}

/// Columns `search_jlcpcb_parts` matches every query word against, in the
/// order they appear in the SQL and in the response's `search_fields`.
const JLCPCB_SEARCH_FIELDS: [&str; 5] =
    ["Description", "MFR_Part", "LCSC", "Package", "Manufacturer"];

/// The query words a part must all contain: the single source for both the
/// SQL and the `tokens` evidence in the response.
fn jlcpcb_search_tokens(query: &str) -> Vec<String> {
    query.split_whitespace().map(String::from).collect()
}

fn catalog_like(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

struct ElectricalValue {
    negative: bool,
    digits: String,
    scale: i32,
    unit: Option<&'static str>,
}

fn electrical_value(token: &str) -> Option<ElectricalValue> {
    let token = token.trim_end_matches('.');
    let negative = token.starts_with('-');
    let token = token.strip_prefix(['-', '+']).unwrap_or(token);
    let split = token.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let (number, suffix) = token.split_at(split);
    let (scale, unit) = match suffix.chars().next()? {
        'p' | 'P' => (-12, &suffix[1..]),
        'n' | 'N' => (-9, &suffix[1..]),
        'u' | 'U' => (-6, &suffix[1..]),
        'µ' | 'μ' => (-6, &suffix[2..]),
        'm' => (-3, &suffix[1..]),
        'k' | 'K' => (3, &suffix[1..]),
        'M' => (6, &suffix[1..]),
        'G' => (9, &suffix[1..]),
        _ => (0, suffix),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let (fraction, unit) = if scale != 0
        && !unit.is_empty()
        && unit.bytes().all(|c| c.is_ascii_digit())
        && !number.contains('.')
    {
        (unit, None)
    } else {
        let unit = match unit {
            "" if scale != 0 => None,
            "F" | "f" => Some("F"),
            "Ω" | "Ω" | "R" | "r" | "ohm" | "Ohm" => Some("ohm"),
            "H" | "h" => Some("H"),
            "Hz" | "hz" => Some("Hz"),
            "V" | "v" => Some("V"),
            _ => return None,
        };
        (fraction, unit)
    };
    if !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let trimmed = digits.trim_start_matches('0').trim_end_matches('0');
    let scale = scale - i32::try_from(fraction.len()).ok()?
        + i32::try_from(digits.len() - digits.trim_end_matches('0').len()).ok()?;
    Some(ElectricalValue {
        negative: negative && !trimmed.is_empty(),
        digits: trimmed.to_string(),
        scale: if trimmed.is_empty() { 0 } else { scale },
        unit,
    })
}

fn matches_electrical_value(text: &str, expected: &ElectricalValue) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '+'))
        .filter_map(electrical_value)
        .any(|actual| {
            actual.negative == expected.negative
                && actual.digits == expected.digits
                && actual.scale == expected.scale
                && match expected.unit {
                    Some(unit) => actual.unit == Some(unit),
                    None => matches!(actual.unit, None | Some("ohm")),
                }
        })
}

pub(super) fn open_jlcpcb_catalog(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
}

async fn handle_search_jlcpcb_parts(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    // Arguments before environment: a missing `query` is the caller's
    // mistake and is theirs to fix, whereas a missing database is transient
    // and unrelated. Checking the database first told someone who had simply
    // forgotten the query to go and download a 2.5M-part catalogue (#218).
    let query = match require_str(args, "query") {
        Ok(v) => v.to_string(),
        Err(e) => return Ok(e),
    };

    let db_path = resolve_db_path(args, ctx)?;
    if !db_path.exists() {
        return Ok(CallToolResult::error(
            "JLCPCB database not found. Run download_jlcpcb_database first.",
        ));
    }
    let basic_only = args["basic_only"].as_bool().unwrap_or(false);
    let in_stock = args["in_stock"].as_bool().unwrap_or(true);
    let limit = args["limit"].as_u64().unwrap_or(20) as usize;
    let category = args["category"].as_str().map(String::from);

    let key = cache_key(
        "search_jlcpcb_parts",
        &db_path,
        &[
            &query,
            category.as_deref().unwrap_or(""),
            &basic_only.to_string(),
            &in_stock.to_string(),
            &limit.to_string(),
        ],
    );
    if let Some(cached) = ctx.jlcpcb_cache.get(&key) {
        let mut body = cached;
        body["cached"] = json!(true);
        return Ok(CallToolResult::text(serde_json::to_string(&body).unwrap()));
    }

    let tokens = jlcpcb_search_tokens(&query);
    let sql_tokens = tokens.clone();
    let (results, categories) = crate::tools::blocking_work::spawn_tracked_blocking(move || {
        let conn = open_jlcpcb_catalog(&db_path)?;
        let legacy_stock = uses_legacy_stock(&conn)?;
        let mut sql = String::from(
            "SELECT LCSC, MFR_Part, Package, Manufacturer, Library_Type, Description, Datasheet, Price, Stock, Category \
             FROM components WHERE 1=1",
        );
        let mut params = Vec::new();
        let mut exact_values = Vec::new();
        for (index, token) in sql_tokens.iter().enumerate() {
            let n = params.len() + 1;
            if let Some(value) = electrical_value(token) {
                let function = format!("whole_value_{index}");
                conn.create_scalar_function(
                    function.as_str(),
                    JLCPCB_SEARCH_FIELDS.len() as i32,
                    rusqlite::functions::FunctionFlags::SQLITE_UTF8
                        | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
                    move |values| {
                        Ok((0..values.len()).any(|index| {
                            values.get_raw(index).as_str().is_ok_and(|text| {
                                matches_electrical_value(text, &value)
                            })
                        }))
                    },
                )?;
                exact_values.push(format!(" AND {function}({})", JLCPCB_SEARCH_FIELDS.join(", ")));
            } else {
                params.push(catalog_like(token));
                sql.push_str(&format!(
                    " AND (Description LIKE ?{n} ESCAPE '\\' OR MFR_Part LIKE ?{n} ESCAPE '\\' \
                     OR LCSC LIKE ?{n} ESCAPE '\\' OR Package LIKE ?{n} ESCAPE '\\' \
                     OR Manufacturer LIKE ?{n} ESCAPE '\\')"
                ));
            }
        }
        if basic_only {
            sql.push_str(" AND Library_Type = 'Basic'");
        }
        if in_stock {
            sql.push_str(" AND typeof(Stock) = 'integer' AND Stock > 0");
        }
        if let Some(cat) = category {
            params.push(catalog_like(&cat));
            sql.push_str(&format!(" AND Category LIKE ?{} ESCAPE '\\'", params.len()));
        }
        sql.extend(exact_values);
        sql.push_str(&format!(" ORDER BY LCSC LIMIT {}", limit.min(i64::MAX as usize)));

        let mut stmt = conn.prepare(&sql)?;
        let mut categories = std::collections::BTreeSet::new();
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            let category = catalog_text(row, 9);
            categories.extend(category.as_deref().map(str::to_owned));
            let mut part = row_to_part_json(row, legacy_stock);
            part["category"] = json!(category);
            Ok(part)
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((rows, categories))
    }).await??;

    let body = json!({
        "query": query,
        "count": results.len(),
        "results": results,
        "categories": categories,
        "tokens": tokens,
        "search_fields": JLCPCB_SEARCH_FIELDS
    });
    ctx.jlcpcb_cache.put(key, body.clone());

    let mut body = body;
    body["cached"] = json!(false);
    Ok(CallToolResult::text(serde_json::to_string(&body).unwrap()))
}

fn catalog_text(row: &rusqlite::Row, column: usize) -> Option<String> {
    row.get::<_, String>(column)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

pub(super) fn catalog_price(row: &rusqlite::Row, column: usize) -> Option<f64> {
    row.get::<_, f64>(column)
        .ok()
        .filter(|price| price.is_finite() && *price > 0.0)
}

fn uses_legacy_stock(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
    // Catalog schema 1 replaced both missing and measured stock with zero.
    conn.pragma_query_value(None, "user_version", |row| Ok(row.get::<_, u32>(0)? == 1))
}

fn catalog_stock(row: &rusqlite::Row, column: usize, legacy_stock: bool) -> Option<i64> {
    row.get::<_, i64>(column)
        .ok()
        .filter(|stock| *stock >= 0 && (!legacy_stock || *stock != 0))
}

fn row_to_part_json(row: &rusqlite::Row, legacy_stock: bool) -> serde_json::Value {
    json!({
        "lcsc": catalog_text(row, 0),
        "mpn": catalog_text(row, 1),
        "package": catalog_text(row, 2),
        "manufacturer": catalog_text(row, 3),
        "library_type": catalog_text(row, 4),
        "description": catalog_text(row, 5),
        "datasheet_url": catalog_text(row, 6),
        "price": catalog_price(row, 7),
        "stock": catalog_stock(row, 8, legacy_stock)
    })
}

async fn handle_get_jlcpcb_part(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let db_path = resolve_db_path(args, ctx)?;
    if !db_path.exists() {
        return Ok(CallToolResult::error(
            "JLCPCB database not found. Run download_jlcpcb_database first.",
        ));
    }
    let lcsc_id = require_str(args, "lcsc_id")
        .map_err(|e| anyhow::anyhow!("{:?}", e))?
        .to_string();

    let key = cache_key("get_jlcpcb_part", &db_path, &[&lcsc_id]);
    if let Some(mut cached) = ctx.jlcpcb_cache.get(&key) {
        cached["cached"] = json!(true);
        return Ok(CallToolResult::text(
            serde_json::to_string(&cached).unwrap(),
        ));
    }

    let result =
        crate::tools::blocking_work::spawn_tracked_blocking(move || -> anyhow::Result<Option<serde_json::Value>> {
            let conn = open_jlcpcb_catalog(&db_path)?;
            let legacy_stock = uses_legacy_stock(&conn)?;
            let mut stmt = conn.prepare(
            "SELECT LCSC, MFR_Part, Package, Manufacturer, Library_Type, Description, Datasheet, Price, Stock \
             FROM components WHERE LCSC = ?1 LIMIT 1"
        )?;
            let mut rows = stmt.query_map(rusqlite::params![lcsc_id], |row| Ok(row_to_part_json(row, legacy_stock)))?;
            Ok(rows.next().transpose()?)
        })
        .await??;

    match result {
        Some(part) => {
            ctx.jlcpcb_cache.put(key, part.clone());
            let mut part = part;
            part["cached"] = json!(false);
            Ok(CallToolResult::text(serde_json::to_string(&part).unwrap()))
        }
        None => Ok(CallToolResult::error(format!(
            "Part not found in database: {}",
            args["lcsc_id"].as_str().unwrap_or("")
        ))),
    }
}

/// JLCPCB library types in order of preference. Basic parts carry no setup
/// fee, Preferred parts none for economic assembly, and every unique Extended
/// part adds one.
const LIBRARY_TYPE_ORDER: [&str; 3] = ["Basic", "Preferred", "Extended"];

const SUGGEST_DEFAULT_MIN_STOCK_COUNT: u64 = 100;

/// A part that matched both the value and the package, with the columns the
/// stock floor, price limit and ranking read.
#[derive(Debug, Clone)]
struct AlternativeCandidate {
    part: serde_json::Value,
    lcsc_id: String,
    library_type: String,
    price: f64,
    stock_count: i64,
}

impl AlternativeCandidate {
    /// The import stores a price the feed did not give as 0 (#582), and no
    /// part is free, so 0 or less means the price is unknown.
    fn price_known(&self) -> bool {
        self.price > 0.0
    }

    fn library_rank(&self) -> usize {
        LIBRARY_TYPE_ORDER
            .iter()
            .position(|kind| *kind == self.library_type)
            .unwrap_or(LIBRARY_TYPE_ORDER.len())
    }
}

#[derive(Debug, Clone, Copy)]
struct AlternativePolicy {
    min_stock_count: u64,
    prefer_basic: bool,
    max_price: Option<f64>,
    limit: usize,
}

impl AlternativePolicy {
    fn criteria(&self) -> Vec<&'static str> {
        let mut criteria = Vec::new();
        if self.prefer_basic {
            criteria.push("library_type: Basic, Preferred, Extended");
        }
        criteria.extend([
            "known price before unknown price",
            "price ascending",
            "stock descending",
            "LCSC number",
        ]);
        criteria
    }
}

/// What filtering removed and what was returned, so an empty or short result
/// says why.
#[derive(Debug, Default, PartialEq, Eq)]
struct AlternativeCounts {
    matched: usize,
    below_min_stock: usize,
    unknown_price: usize,
    above_max_price: usize,
    returned: usize,
}

/// Apply the stock floor and price limit, then rank. Ranking by price alone
/// put Extended parts with a dozen units in stock, and parts whose price was
/// unknown, ahead of the Basic part with millions (#785).
fn rank_alternatives(
    candidates: Vec<AlternativeCandidate>,
    policy: &AlternativePolicy,
) -> (Vec<AlternativeCandidate>, AlternativeCounts) {
    let mut counts = AlternativeCounts {
        matched: candidates.len(),
        ..AlternativeCounts::default()
    };
    let min_stock_count = i64::try_from(policy.min_stock_count).unwrap_or(i64::MAX);
    let mut kept: Vec<AlternativeCandidate> = Vec::new();
    for candidate in candidates {
        if candidate.stock_count < min_stock_count {
            counts.below_min_stock += 1;
        } else if let Some(max_price) = policy.max_price {
            if !candidate.price_known() {
                counts.unknown_price += 1;
            } else if candidate.price > max_price {
                counts.above_max_price += 1;
            } else {
                kept.push(candidate);
            }
        } else {
            kept.push(candidate);
        }
    }

    let tier = |candidate: &AlternativeCandidate| {
        if policy.prefer_basic {
            candidate.library_rank()
        } else {
            0
        }
    };
    kept.sort_by(|a, b| {
        tier(a)
            .cmp(&tier(b))
            .then(b.price_known().cmp(&a.price_known()))
            .then(a.price.total_cmp(&b.price))
            .then(b.stock_count.cmp(&a.stock_count))
            .then(a.lcsc_id.cmp(&b.lcsc_id))
    });
    kept.truncate(policy.limit);
    counts.returned = kept.len();
    (kept, counts)
}

/// Read every part in one of `packages` whose description or part number
/// contains `value` as a whole value. SQL narrows by substring; the
/// whole-value test, which SQLite's LIKE cannot express, runs here.
fn query_alternative_candidates(
    db_path: &Path,
    value: &str,
    packages: &[String],
) -> anyhow::Result<Vec<AlternativeCandidate>> {
    let conn = open_jlcpcb_catalog(db_path)?;
    let legacy_stock = uses_legacy_stock(&conn)?;
    let placeholders = (1..=packages.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let like = packages.len() + 1;
    let sql = format!(
        "SELECT LCSC, MFR_Part, Package, Manufacturer, Library_Type, Description, Datasheet, Price, Stock \
         FROM components WHERE Package COLLATE NOCASE IN ({placeholders}) \
         AND (Description LIKE ?{like} ESCAPE '\\' OR MFR_Part LIKE ?{like} ESCAPE '\\')"
    );
    let escaped = value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let mut params: Vec<String> = packages.to_vec();
    params.push(format!("%{escaped}%"));

    let mut statement = conn.prepare(&sql)?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(params.iter()), |row| {
            let mpn: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let description: String = row.get::<_, Option<String>>(5)?.unwrap_or_default();
            Ok((
                mpn,
                description,
                AlternativeCandidate {
                    part: row_to_part_json(row, legacy_stock),
                    lcsc_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    library_type: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    price: catalog_price(row, 7).unwrap_or(0.0),
                    stock_count: catalog_stock(row, 8, legacy_stock).unwrap_or(-1),
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(mpn, description, _)| {
            lcsc_packages::contains_whole_value(description, value)
                || lcsc_packages::contains_whole_value(mpn, value)
        })
        .map(|(_, _, candidate)| candidate)
        .collect())
}

async fn handle_suggest_alternatives(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    // Arguments before environment — see `handle_search_jlcpcb_parts`.
    let value = match require_str(args, "value") {
        Ok(v) => v.trim().to_string(),
        Err(e) => return Ok(e),
    };
    let footprint = match require_str(args, "footprint") {
        Ok(v) => v.trim().to_string(),
        Err(e) => return Ok(e),
    };
    if value.is_empty() {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: "value".into(),
                reason: "empty".into(),
            },
            "value is empty; give the component value or part number to match",
        ));
    }
    // The package used to be the footprint ID's last `_` segment, which for
    // every standard KiCad footprint (`C_0402_1005Metric` → `1005Metric`) is
    // a name LCSC never uses, so the search silently matched nothing (#785).
    let Some(package_match) = lcsc_packages::lcsc_packages(&footprint) else {
        return Ok(CallToolResult::error_kind(
            ToolErrorKind::InvalidArgument {
                field: "footprint".into(),
                reason: "no known LCSC package for this footprint".into(),
            },
            format!(
                "No LCSC package name is known for footprint '{footprint}'. Pass LCSC's own \
                 package name without a library prefix instead, for example '0402', 'SOT-23' \
                 or 'LQFP-48(7x7)'."
            ),
        ));
    };

    let db_path = resolve_db_path(args, ctx)?;
    if !db_path.exists() {
        return Ok(CallToolResult::error(
            "JLCPCB database not found. Run download_jlcpcb_database first.",
        ));
    }
    let policy = AlternativePolicy {
        min_stock_count: args["min_stock_count"]
            .as_u64()
            .unwrap_or(SUGGEST_DEFAULT_MIN_STOCK_COUNT),
        prefer_basic: args["prefer_basic"].as_bool().unwrap_or(true),
        max_price: args["max_price_usd"].as_f64(),
        limit: args["limit"].as_u64().unwrap_or(5) as usize,
    };

    let key = cache_key(
        "suggest_jlcpcb_alternatives",
        &db_path,
        &[
            &value,
            &footprint,
            &policy.max_price.map(|v| v.to_string()).unwrap_or_default(),
            &policy.limit.to_string(),
            &policy.min_stock_count.to_string(),
            &policy.prefer_basic.to_string(),
        ],
    );
    if let Some(cached) = ctx.jlcpcb_cache.get(&key) {
        let mut body = cached;
        body["cached"] = json!(true);
        return Ok(CallToolResult::text(serde_json::to_string(&body).unwrap()));
    }

    let packages = package_match.packages.clone();
    let query_value = value.clone();
    let candidates = crate::tools::blocking_work::spawn_tracked_blocking(move || {
        query_alternative_candidates(&db_path, &query_value, &packages)
    })
    .await??;
    let (alternatives, counts) = rank_alternatives(candidates, &policy);

    let body = json!({
        "value": value,
        "footprint": footprint,
        "package_match": {
            "rule": package_match.rule.name(),
            "lcsc_packages": package_match.packages,
            "note": "Matched by LCSC's package name, which does not record pitch or exposed-pad size; check the land pattern against the datasheet."
        },
        "value_match": {
            "columns": ["Description", "MFR_Part"],
            "rule": "whole_value",
            "note": "Case-insensitive, with no digit or '.' directly before or after the value. Unit spellings are not converted: '100nF' does not find '0.1uF'."
        },
        "ranking": {
            "criteria": policy.criteria(),
            "prefer_basic": policy.prefer_basic,
            "min_stock_count": policy.min_stock_count,
            "max_price_usd": policy.max_price
        },
        "count": counts.returned,
        "matched_count": counts.matched,
        "exclusions": {
            "below_min_stock_count": counts.below_min_stock,
            "unknown_price_count": counts.unknown_price,
            "above_max_price_count": counts.above_max_price
        },
        "alternatives": alternatives.into_iter().map(|candidate| candidate.part).collect::<Vec<_>>()
    });
    ctx.jlcpcb_cache.put(key, body.clone());

    let mut body = body;
    body["cached"] = json!(false);
    Ok(CallToolResult::text(serde_json::to_string(&body).unwrap()))
}

async fn handle_jlcpcb_stats(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let db_path = resolve_db_path(args, ctx)?;
    if !db_path.exists() {
        return Ok(CallToolResult::text(
            serde_json::to_string(&json!({
                "exists": false,
                "note": "Run download_jlcpcb_database to fetch the parts database"
            }))
            .unwrap(),
        ));
    }

    let meta = tokio::fs::metadata(&db_path).await?;
    let size_bytes = meta.len();

    let count = crate::tools::blocking_work::spawn_tracked_blocking({
        let db_path = db_path.clone();
        move || -> anyhow::Result<i64> {
            let conn = rusqlite::Connection::open(&db_path)?;
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM components", [], |r| r.get(0))?;
            Ok(count)
        }
    })
    .await??;

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "exists": true,
            "path": db_path.to_str().unwrap_or(""),
            "size_bytes": size_bytes,
            "part_count": count
        }))
        .unwrap(),
    ))
}

async fn handle_enrich_datasheets(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let overwrite = args["overwrite_existing"].as_bool().unwrap_or(false);

    let read_path = sch_path.clone();
    let content =
        crate::tools::blocking_work::spawn_tracked_blocking(move || read_consistent(&read_path))
            .await??;

    // Only placed, top-level symbol instances are enrichment targets. Library
    // definitions, quoted text, and nested decoys must not enter the target
    // set merely because they contain the same property spelling.
    let symbols = match validated_datasheet_symbols(&content) {
        Ok(symbols) => symbols,
        Err(error) => return Ok(error.into_result()),
    };
    let mut lcsc_ids: Vec<String> = symbols
        .iter()
        .map(|symbol| symbol.lcsc_id.clone())
        .collect();
    lcsc_ids.sort();
    lcsc_ids.dedup();

    if lcsc_ids.is_empty() {
        return Ok(CallToolResult::text(
            serde_json::to_string(&json!({
                "updated": 0,
                "note": "No LCSC property found in schematic components"
            }))
            .unwrap(),
        ));
    }

    let client = lcsc_datasheet_client(30).build()?;
    let mut urls = HashMap::new();
    let mut lookups = std::collections::BTreeMap::new();

    for lcsc_id in &lcsc_ids {
        let lookup = fetch_lcsc_datasheet(&client, LCSC_PRODUCT_ENDPOINT, lcsc_id).await;
        lookups.insert(lcsc_id, datasheet_lookup_evidence("lcsc_api", &lookup));
        if let Ok(Some(url)) = lookup {
            urls.insert(lcsc_id.clone(), url);
        }
    }

    let plan = match plan_datasheet_enrichment(&content, &urls, overwrite) {
        Ok(plan) => plan,
        Err(error) => return Ok(error.into_result()),
    };

    let observed_updates = if let Some((command, planned)) = plan {
        match commit_datasheet_plan_with(&sch_path, &command, &planned, read_consistent)? {
            Ok(observed) => observed,
            Err(result) => return Ok(result),
        }
    } else {
        Vec::new()
    };

    Ok(CallToolResult::text(
        serde_json::to_string(&json!({
            "lcsc_ids_found": lcsc_ids.len(),
            "datasheets_enriched": observed_updates.len(),
            "schematic": sch_path.to_str().unwrap_or(""),
            "lookups": lookups
        }))
        .unwrap(),
    ))
}

#[derive(Debug, Clone)]
struct DatasheetSymbolTarget {
    uuid: String,
    reference: String,
    unit: u32,
    lcsc_id: String,
    datasheet: Option<String>,
}

#[derive(Debug, Clone)]
struct PlannedDatasheetUpdate {
    target: DatasheetSymbolTarget,
    datasheet_url: String,
}

#[derive(Debug)]
enum DatasheetTargetError {
    Ambiguous {
        target: String,
        candidates: Vec<String>,
    },
    Stale {
        target: String,
        reason: String,
    },
}

impl DatasheetTargetError {
    fn stale(target: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Stale {
            target: target.into(),
            reason: reason.into(),
        }
    }

    fn from_sexp(target: impl Into<String>, error: SexpError) -> Self {
        Self::stale(target, error.to_string())
    }

    fn into_result(self) -> CallToolResult {
        match self {
            Self::Ambiguous { target, candidates } => {
                let reason = format!(
                    "more than one candidate was observed: {}",
                    candidates.join(", ")
                );
                CallToolResult::error_kind(
                    ToolErrorKind::StaleTarget {
                        target: target.clone(),
                        reason: reason.clone(),
                    },
                    format!("cannot safely enrich {target}: {reason}"),
                )
            }
            Self::Stale { target, reason } => CallToolResult::error_kind(
                ToolErrorKind::StaleTarget {
                    target: target.clone(),
                    reason: reason.clone(),
                },
                format!("cannot safely enrich {target}: {reason}"),
            ),
        }
    }
}

fn direct_property_values(node: &SexpNode, name: &str) -> Vec<String> {
    node.find_all("property")
        .into_iter()
        .filter(|property| property.get(1).and_then(SexpNode::as_str) == Some(name))
        .filter_map(|property| property.get(2).and_then(SexpNode::as_str))
        .map(ToOwned::to_owned)
        .collect()
}

fn one_identity_value(
    values: Vec<String>,
    field: &str,
    item: &str,
) -> Result<String, DatasheetTargetError> {
    match values.as_slice() {
        [value] if !value.trim().is_empty() => Ok(value.clone()),
        [] | [_] => Err(DatasheetTargetError::stale(
            item,
            format!("{field} is missing or empty"),
        )),
        _ => Err(DatasheetTargetError::Ambiguous {
            target: format!("{field} on {item}"),
            candidates: values,
        }),
    }
}

fn validated_datasheet_symbols(
    content: &str,
) -> Result<Vec<DatasheetSymbolTarget>, DatasheetTargetError> {
    let ranges = find_direct_child_blocks(content, "kicad_sch");
    if ranges.is_empty() {
        return Err(DatasheetTargetError::stale(
            "schematic document",
            "the kicad_sch root is missing or malformed",
        ));
    }

    let mut uuid_owners: HashMap<String, Vec<String>> = HashMap::new();
    let mut symbols = Vec::new();
    for (start, end) in ranges {
        let node = parse_sexp(&content[start..end])
            .map_err(|error| DatasheetTargetError::from_sexp("schematic item", error))?;
        let kind = node.head().unwrap_or("unknown");
        if let Some(uuid) = node
            .find("uuid")
            .and_then(|uuid| uuid.get(1))
            .and_then(SexpNode::as_str)
        {
            uuid_owners
                .entry(uuid.to_owned())
                .or_default()
                .push(format!("{kind} at byte {start}"));
        }
        if kind != "symbol" {
            continue;
        }

        let lcsc = direct_property_values(&node, "LCSC");
        if lcsc.is_empty() {
            continue;
        }
        let item = format!("symbol at byte {start}");
        let lcsc_id = one_identity_value(lcsc, "LCSC", &item)?;
        let reference = one_identity_value(
            direct_property_values(&node, "Reference"),
            "Reference",
            &item,
        )?;
        let uuid = node
            .find("uuid")
            .and_then(|uuid| uuid.get(1))
            .and_then(SexpNode::as_str)
            .filter(|uuid| !uuid.trim().is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| DatasheetTargetError::stale(&item, "UUID is missing or empty"))?;
        let units = node.find_all("unit");
        let unit = match units.as_slice() {
            [] => 1,
            [unit] => unit
                .get(1)
                .and_then(SexpNode::as_str)
                .and_then(|unit| unit.parse::<u32>().ok())
                .filter(|unit| *unit > 0)
                .ok_or_else(|| DatasheetTargetError::stale(&item, "unit is invalid"))?,
            _ => {
                return Err(DatasheetTargetError::Ambiguous {
                    target: format!("unit on {item}"),
                    candidates: units
                        .iter()
                        .filter_map(|unit| unit.get(1).and_then(SexpNode::as_str))
                        .map(ToOwned::to_owned)
                        .collect(),
                })
            }
        };
        let datasheets = direct_property_values(&node, "Datasheet");
        let datasheet = match datasheets.as_slice() {
            [] => None,
            [value] => Some(value.clone()),
            _ => {
                return Err(DatasheetTargetError::Ambiguous {
                    target: format!("Datasheet on {reference} unit {unit}"),
                    candidates: datasheets,
                })
            }
        };
        symbols.push(DatasheetSymbolTarget {
            uuid,
            reference,
            unit,
            lcsc_id,
            datasheet,
        });
    }

    for symbol in &symbols {
        if let Some(owners) = uuid_owners
            .get(&symbol.uuid)
            .filter(|owners| owners.len() > 1)
        {
            return Err(DatasheetTargetError::Ambiguous {
                target: format!("schematic UUID {}", symbol.uuid),
                candidates: owners.clone(),
            });
        }
    }

    let mut placed: HashMap<(String, u32), Vec<String>> = HashMap::new();
    for symbol in &symbols {
        placed
            .entry((symbol.reference.clone(), symbol.unit))
            .or_default()
            .push(symbol.uuid.clone());
    }
    if let Some(((reference, unit), uuids)) = placed.iter().find(|(_, uuids)| uuids.len() > 1) {
        return Err(DatasheetTargetError::Ambiguous {
            target: format!("symbol {reference} unit {unit}"),
            candidates: uuids.clone(),
        });
    }

    Ok(symbols)
}

fn plan_datasheet_enrichment(
    content: &str,
    urls: &HashMap<String, String>,
    overwrite: bool,
) -> Result<Option<(SchematicCommand, Vec<PlannedDatasheetUpdate>)>, DatasheetTargetError> {
    let symbols = validated_datasheet_symbols(content)?;
    let mut edited = content.to_owned();
    let mut planned = Vec::new();
    let path = Path::new("datasheet-enrichment.kicad_sch");

    for symbol in symbols {
        let Some(datasheet_url) = urls.get(&symbol.lcsc_id) else {
            continue;
        };
        let Some(existing) = &symbol.datasheet else {
            continue;
        };
        if (!overwrite && existing != "~" && !existing.is_empty()) || existing == datasheet_url {
            continue;
        }
        let id = ItemId::new(symbol.uuid.clone())
            .map_err(|error| DatasheetTargetError::from_sexp(&symbol.reference, error))?;
        let command = SchematicCommand::set_property(
            &edited,
            id,
            "Datasheet",
            datasheet_url,
            format!(
                "enrich datasheet for {} unit {}",
                symbol.reference, symbol.unit
            ),
        )
        .map_err(|error| DatasheetTargetError::from_sexp(&symbol.reference, error))?;
        edited = prepare_command(path, &edited, &command)
            .map_err(|error| DatasheetTargetError::from_sexp(&symbol.reference, error))?
            .0;
        planned.push(PlannedDatasheetUpdate {
            target: symbol,
            datasheet_url: datasheet_url.clone(),
        });
    }

    if planned.is_empty() {
        return Ok(None);
    }
    let ids = planned
        .iter()
        .map(|update| ItemId::new(update.target.uuid.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| DatasheetTargetError::from_sexp("datasheet targets", error))?;
    let command = SchematicCommand::replace_items_from_document(
        content,
        &edited,
        ids,
        "enrich schematic datasheets",
    )
    .map_err(|error| DatasheetTargetError::from_sexp("datasheet targets", error))?
    .requiring_unchanged_document();
    Ok(Some((command, planned)))
}

fn observe_datasheet_updates(
    content: &str,
    planned: &[PlannedDatasheetUpdate],
) -> Result<Vec<serde_json::Value>, DatasheetTargetError> {
    let symbols = validated_datasheet_symbols(content)?;
    let mut observed = Vec::with_capacity(planned.len());
    for update in planned {
        let target = symbols
            .iter()
            .find(|symbol| symbol.uuid == update.target.uuid)
            .ok_or_else(|| {
                DatasheetTargetError::stale(
                    format!("symbol UUID {}", update.target.uuid),
                    "the committed symbol is missing",
                )
            })?;
        if target.reference != update.target.reference
            || target.unit != update.target.unit
            || target.lcsc_id != update.target.lcsc_id
        {
            return Err(DatasheetTargetError::stale(
                format!("symbol UUID {}", update.target.uuid),
                "committed identity differs from the planned reference, unit, or LCSC ID",
            ));
        }
        if target.datasheet.as_deref() != Some(&update.datasheet_url) {
            return Err(DatasheetTargetError::stale(
                format!("symbol {} unit {}", target.reference, target.unit),
                format!(
                    "committed Datasheet was {:?}, expected {}",
                    target.datasheet, update.datasheet_url
                ),
            ));
        }
        observed.push(json!({
            "uuid": target.uuid,
            "reference": target.reference,
            "unit": target.unit,
            "lcsc_id": target.lcsc_id,
            "datasheet_url": target.datasheet
        }));
    }
    Ok(observed)
}

/// Commit a planned enrichment and prove it from the saved file.
///
/// After the commit, the file already holds the new datasheets, so a failed or
/// disagreeing readback is uncertain rather than a refusal that wrote nothing.
fn commit_datasheet_plan_with(
    path: &Path,
    command: &SchematicCommand,
    planned: &[PlannedDatasheetUpdate],
    readback: impl FnOnce(&Path) -> Result<String, SexpError>,
) -> anyhow::Result<Result<Vec<serde_json::Value>, CallToolResult>> {
    if let Err(error) = commit_command(path, command) {
        if let Some(refusal) = datasheet_commit_refusal(path, &error) {
            return Ok(Err(refusal));
        }
        return Err(error.into());
    }
    let uncertain = |reason: String| {
        let result = crate::tools::mutation_outcome_uncertain(path, "enrich_datasheets", reason);
        Ok(Err(crate::outcome::uncertain_saved_file(
            result,
            path.display().to_string(),
        )))
    };
    let committed = match readback(path) {
        Ok(committed) => committed,
        Err(error) => return uncertain(format!("post-write readback failed: {error}")),
    };
    match observe_datasheet_updates(&committed, planned) {
        Ok(observed) => Ok(Ok(observed)),
        Err(DatasheetTargetError::Stale { target, reason }) => {
            uncertain(format!("post-write readback of {target}: {reason}"))
        }
        Err(DatasheetTargetError::Ambiguous { target, candidates }) => uncertain(format!(
            "post-write readback of {target} found more than one candidate: {}",
            candidates.join(", ")
        )),
    }
}

fn datasheet_commit_refusal(path: &Path, error: &SexpError) -> Option<CallToolResult> {
    let reason = match error {
        SexpError::Conflict { .. } => "the schematic changed after enrichment was planned",
        SexpError::ItemConflict { reason, .. } => reason,
        SexpError::KiCadEditorLocked { .. } => {
            "KiCad owns the schematic; use a live editor mutation or close the document"
        }
        _ => return None,
    };
    Some(CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target: path.display().to_string(),
            reason: reason.to_owned(),
        },
        format!(
            "cannot commit datasheet enrichment for {}: {reason}",
            path.display()
        ),
    ))
}

/// The datasheet URL from the local JLCPCB catalog, keyed by LCSC ID or MPN.
/// The database Konnect already downloads carries the exact LCSC PDF URL in
/// its `Datasheet` column for most parts, so a hit here answers without a
/// network round trip. `Ok(None)` is an ordinary miss; `Err` means the
/// database could not be read at all.
async fn datasheet_from_catalog(
    args: &serde_json::Value,
    ctx: &ToolContext,
    lcsc_id: Option<&str>,
    mpn: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let db_path = resolve_db_path(args, ctx)?;
    if !db_path.exists() {
        return Ok(None);
    }
    let lcsc_id = lcsc_id.map(String::from);
    let mpn = mpn.map(String::from);
    crate::tools::blocking_work::spawn_tracked_blocking(
        move || -> anyhow::Result<Option<String>> {
            let conn = rusqlite::Connection::open(&db_path)?;
            let (sql, param): (&str, String) = match (&lcsc_id, &mpn) {
                // An LCSC ID is the primary key shape, so it wins when both are
                // given — same precedence the web path used.
                (Some(id), _) => (
                    "SELECT Datasheet FROM components WHERE LCSC = ?1 LIMIT 1",
                    id.clone(),
                ),
                (None, Some(mpn)) => (
                    "SELECT Datasheet FROM components WHERE MFR_Part = ?1 LIMIT 1",
                    mpn.clone(),
                ),
                // Unreachable: the caller rejects both-absent before calling.
                (None, None) => return Ok(None),
            };
            let mut stmt = conn.prepare(sql)?;
            let mut rows =
                stmt.query_map(rusqlite::params![param], |row| row.get::<_, String>(0))?;
            Ok(rows.next().transpose()?.filter(|url| !url.is_empty()))
        },
    )
    .await?
}

const LCSC_PRODUCT_ENDPOINT: &str = "https://wmsc.lcsc.com/ftps/wm/product/detail";

fn lcsc_datasheet_client(timeout_seconds: u64) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_seconds))
        .user_agent(concat!(
            "Konnect/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/takurot/Konnect-xai)"
        ))
}

async fn fetch_lcsc_datasheet(
    client: &reqwest::Client,
    endpoint: &str,
    lcsc_id: &str,
) -> anyhow::Result<Option<String>> {
    let mut url = reqwest::Url::parse(endpoint)?;
    url.query_pairs_mut().append_pair("productCode", lcsc_id);
    let response = get_with_backoff(client, url.as_str())
        .await
        .map_err(|_| anyhow::anyhow!("LCSC request failed"))?;
    let status = response.status();
    anyhow::ensure!(
        status.is_success(),
        "LCSC returned HTTP {}",
        status.as_u16()
    );
    let payload: serde_json::Value = response
        .json()
        .await
        .map_err(|_| anyhow::anyhow!("LCSC returned invalid JSON"))?;
    parse_lcsc_datasheet(&payload, lcsc_id)
}

fn parse_lcsc_datasheet(
    payload: &serde_json::Value,
    lcsc_id: &str,
) -> anyhow::Result<Option<String>> {
    anyhow::ensure!(
        payload["code"].as_u64() == Some(200) && payload["ok"].as_bool() == Some(true),
        "LCSC returned an invalid or unsuccessful product envelope"
    );
    if payload
        .get("result")
        .is_some_and(serde_json::Value::is_null)
    {
        return Ok(None);
    }
    let product = payload["result"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("LCSC returned invalid product details"))?;
    if let Some(product_code) = product.get("productCode") {
        anyhow::ensure!(
            product_code
                .as_str()
                .is_some_and(|code| code.eq_ignore_ascii_case(lcsc_id)),
            "LCSC returned details for a different or invalid product code"
        );
    }

    for field in ["pdfUrl", "dataManualUrl"] {
        let Some(value) = product.get(field).filter(|value| !value.is_null()) else {
            continue;
        };
        let link = value
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("LCSC returned a non-text datasheet link"))?;
        anyhow::ensure!(
            !link.chars().any(char::is_control),
            "LCSC returned control characters in a datasheet link"
        );
        let link = link.trim();
        if link.is_empty() {
            continue;
        }
        let url = reqwest::Url::parse(link)
            .map_err(|_| anyhow::anyhow!("LCSC returned an invalid datasheet URL"))?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https") && url.has_host(),
            "LCSC returned an unsupported datasheet URL"
        );
        return Ok(Some(link.to_owned()));
    }
    anyhow::ensure!(
        product.contains_key("productCode"),
        "LCSC returned incomplete product details"
    );
    Ok(None)
}

fn datasheet_lookup_evidence(
    source: &str,
    lookup: &anyhow::Result<Option<String>>,
) -> serde_json::Value {
    let (status, error) = match lookup {
        Ok(Some(_)) => ("found", None),
        Ok(None) => ("not_found", None),
        Err(error) => ("error", Some(error.to_string())),
    };
    json!({ "source": source, "status": status, "error": error })
}

async fn handle_get_datasheet_url(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    get_datasheet_url_at(args, ctx, LCSC_PRODUCT_ENDPOINT, lcsc_datasheet_client(15)).await
}

async fn get_datasheet_url_at(
    args: &serde_json::Value,
    ctx: &ToolContext,
    endpoint: &str,
    client: reqwest::ClientBuilder,
) -> anyhow::Result<CallToolResult> {
    let mpn = args["mpn"].as_str();
    let lcsc_id = args["lcsc_id"].as_str();

    if mpn.is_none() && lcsc_id.is_none() {
        return Ok(CallToolResult::error("Provide either 'mpn' or 'lcsc_id'"));
    }

    // A local hit needs no network access. An LCSC ID can still be resolved
    // online when the local catalog misses or is unavailable.
    let from_catalog = datasheet_from_catalog(args, ctx, lcsc_id, mpn)
        .await
        .map_err(|_| anyhow::anyhow!("local catalog lookup failed"));
    let (source, lookup) = match (from_catalog, lcsc_id) {
        (result @ Ok(Some(_)), _) | (result, None) => ("local_catalog", result),
        (_, Some(id)) => {
            let client = client.build()?;
            (
                "lcsc_api",
                fetch_lcsc_datasheet(&client, endpoint, id).await,
            )
        }
    };

    let url = lookup.as_ref().ok().and_then(Option::as_deref);
    let mut response = json!({
        "mpn": mpn,
        "lcsc_id": lcsc_id,
        "datasheet_url": url,
        "lookup": datasheet_lookup_evidence(source, &lookup)
    });
    match lookup {
        Ok(Some(_)) => response["source"] = json!(source),
        Ok(None) => {
            // Keep the established source note for a genuine miss (#255).
            let local = if resolve_db_path(args, ctx).is_ok_and(|path| path.exists()) {
                "local catalog"
            } else {
                "local catalog (database not downloaded)"
            };
            let tried = if lcsc_id.is_some() {
                format!("{local} or LCSC API")
            } else {
                local.to_owned()
            };
            response["note"] = json!(format!("Datasheet not found via {tried}"));
        }
        Err(_) => response["note"] = json!("Datasheet lookup failed; see lookup.error"),
    }
    Ok(CallToolResult::json(&response))
}

// ─── Freerouting ──────────────────────────────────────────────────────────────

fn is_freerouting_jar(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"))
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.to_ascii_lowercase().contains("freerouting"))
}

fn find_freerouting_jar_below(root: &Path, remaining_depth: usize) -> Option<PathBuf> {
    if is_freerouting_jar(root) {
        return Some(root.to_path_buf());
    }
    if remaining_depth == 0 || !root.is_dir() {
        return None;
    }

    let mut entries = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    entries.sort();

    entries
        .iter()
        .find(|path| is_freerouting_jar(path))
        .cloned()
        .or_else(|| {
            entries.into_iter().find_map(|path| {
                let file_type = std::fs::symlink_metadata(&path).ok()?.file_type();
                file_type
                    .is_dir()
                    .then(|| find_freerouting_jar_below(&path, remaining_depth - 1))
                    .flatten()
            })
        })
}

/// Where Freerouting discovery looks when the caller passes no `jar_path`, in
/// the order it looks. The concrete places come from the tables below, and
/// both the search and the `jar_path` description are built from those tables,
/// so what the schema says and what the search does cannot drift apart. There
/// is no configuration setting: the schema once said "uses config default" for
/// one that never existed (#787).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FreeroutingLocation {
    KicadThirdPartyVariable,
    KicadPluginFolder,
    WorkingDirectory,
    SystemDirectory,
    PathDirectory,
}

/// Environment roots and their versioned KiCad documents directories.
const FREEROUTING_PLUGIN_FOLDERS: [(&str, &str, bool); 4] = [
    ("KICAD_DOCUMENTS_HOME", "", false),
    ("HOME", "Documents/KiCad", false),
    ("HOME", ".local/share/kicad", false),
    ("USERPROFILE", "Documents/KiCad", true),
];

/// The JAR looked for in the server's working directory.
const FREEROUTING_WORKING_DIRECTORY_JAR: &str = "freerouting.jar";

/// System install directories.
const FREEROUTING_SYSTEM_DIRECTORIES: [&str; 2] =
    ["/usr/local/lib/freerouting", "/opt/freerouting"];

/// The variable whose directories are searched last.
const FREEROUTING_PATH_VARIABLE: &str = "PATH";

impl FreeroutingLocation {
    /// Every location, in search order.
    const ALL: [Self; 5] = [
        Self::KicadThirdPartyVariable,
        Self::KicadPluginFolder,
        Self::WorkingDirectory,
        Self::SystemDirectory,
        Self::PathDirectory,
    ];

    fn kind(self) -> &'static str {
        match self {
            Self::KicadThirdPartyVariable => "kicad_3rd_party_variable",
            Self::KicadPluginFolder => "kicad_plugin_folder",
            Self::WorkingDirectory => "working_directory",
            Self::SystemDirectory => "system_directory",
            Self::PathDirectory => "path_directory",
        }
    }

    /// How many directory levels below one of these roots are searched.
    fn depth(self) -> usize {
        match self {
            Self::KicadThirdPartyVariable | Self::KicadPluginFolder => 5,
            Self::WorkingDirectory => 0,
            Self::SystemDirectory => 3,
            Self::PathDirectory => 1,
        }
    }

    fn description(self) -> String {
        match self {
            Self::KicadThirdPartyVariable => {
                "the directories named by KICAD<major>_3RD_PARTY, newest major first".to_string()
            }
            Self::KicadPluginFolder => format!(
                "existing KiCad <major>.<minor> plugin folders (newest first) {}",
                english_list(FREEROUTING_PLUGIN_FOLDERS.iter().map(
                    |(home, folder, windows_only)| {
                        let base = if folder.is_empty() {
                            format!("${home}")
                        } else {
                            format!("${home}/{folder}")
                        };
                        let place = format!("{base}/<version>/3rdparty/plugins");
                        if *windows_only {
                            format!("{place} (Windows only)")
                        } else {
                            place
                        }
                    }
                ))
            ),
            Self::WorkingDirectory => {
                format!("{FREEROUTING_WORKING_DIRECTORY_JAR} in the server's working directory")
            }
            Self::SystemDirectory => {
                english_list(FREEROUTING_SYSTEM_DIRECTORIES.iter().map(|d| d.to_string()))
            }
            Self::PathDirectory => format!("every directory on {FREEROUTING_PATH_VARIABLE}"),
        }
    }
}

/// `a`, `a and b`, or `a, b and c`.
fn english_list(items: impl Iterator<Item = String>) -> String {
    let items: Vec<String> = items.collect();
    match items.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn freerouting_jar_path_description() -> String {
    let locations = FreeroutingLocation::ALL
        .iter()
        .map(|location| location.description())
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "Path to a Freerouting JAR (optional). When omitted, Konnect searches, in order: \
         {locations}. Relative paths are taken from the server's working directory. \
         There is no configuration setting for it."
    )
}

/// One place discovery looked, and how many directory levels below it.
#[derive(Debug, Clone, PartialEq)]
struct FreeroutingSearchRoot {
    location: FreeroutingLocation,
    /// Always absolute: a relative value from the environment is taken from
    /// the server's working directory, which is where the search reads it.
    path: PathBuf,
    depth: usize,
}

impl FreeroutingSearchRoot {
    fn evidence(&self) -> serde_json::Value {
        json!({
            "kind": self.location.kind(),
            "location_path": self.path,
            "max_depth": self.depth,
            "exists": self.path.exists(),
        })
    }
}

fn freerouting_search_roots() -> Vec<FreeroutingSearchRoot> {
    freerouting_search_roots_from(
        &std::env::vars_os().collect(),
        &std::env::current_dir().unwrap_or_default(),
    )
}

/// The search roots for a given environment, so a test can supply one without
/// touching the process's own.
fn freerouting_search_roots_from(
    env: &std::collections::HashMap<std::ffi::OsString, std::ffi::OsString>,
    working_directory: &Path,
) -> Vec<FreeroutingSearchRoot> {
    let var = |name: &str| {
        let name = std::ffi::OsStr::new(name);
        env.get(name).or_else(|| {
            if cfg!(windows) {
                env.iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value)
            } else {
                None
            }
        })
    };
    let mut roots: Vec<FreeroutingSearchRoot> = Vec::new();
    let mut push = |location: FreeroutingLocation, path: PathBuf| {
        let path = if path.is_absolute() {
            path
        } else {
            working_directory.join(path)
        };
        // `HOME` and `USERPROFILE` are often the same directory (Git Bash on
        // Windows sets both), and searching a root twice only repeats it in
        // the evidence.
        if !roots.iter().any(|root| root.path == path) {
            roots.push(FreeroutingSearchRoot {
                location,
                depth: location.depth(),
                path,
            })
        }
    };
    for (_, path) in crate::kicad_install::versioned_environment(
        env.iter().map(|(key, value)| (key.clone(), value.clone())),
        "3RD_PARTY",
    ) {
        push(
            FreeroutingLocation::KicadThirdPartyVariable,
            PathBuf::from(path),
        );
    }

    let mut plugin_bases = Vec::new();
    for (variable, folder, windows_only) in FREEROUTING_PLUGIN_FOLDERS {
        if windows_only && !cfg!(target_os = "windows") {
            continue;
        }
        if let Some(home) = var(variable).filter(|value| !value.is_empty()) {
            plugin_bases.push(working_directory.join(home).join(folder));
        }
    }
    for directory in crate::kicad_install::version_directories_in(&plugin_bases) {
        push(
            FreeroutingLocation::KicadPluginFolder,
            directory.join("3rdparty").join("plugins"),
        );
    }

    push(
        FreeroutingLocation::WorkingDirectory,
        PathBuf::from(FREEROUTING_WORKING_DIRECTORY_JAR),
    );
    for directory in FREEROUTING_SYSTEM_DIRECTORIES {
        push(
            FreeroutingLocation::SystemDirectory,
            PathBuf::from(directory),
        );
    }
    if let Some(path) = var(FREEROUTING_PATH_VARIABLE) {
        for directory in std::env::split_paths(path) {
            push(FreeroutingLocation::PathDirectory, directory);
        }
    }
    roots
}

/// What looking for the Freerouting JAR found.
#[derive(Debug, PartialEq)]
enum FreeroutingJar {
    Found(PathBuf),
    /// The caller passed `jar_path`, and it is not a file.
    SuppliedPathIsNotAFile(PathBuf),
    /// Discovery searched every root and found no JAR.
    NotFound(Vec<FreeroutingSearchRoot>),
}

fn resolve_freerouting_jar(args: &serde_json::Value) -> FreeroutingJar {
    if let Some(path) = args["jar_path"].as_str() {
        let path = PathBuf::from(path);
        return if path.is_file() {
            FreeroutingJar::Found(path)
        } else {
            FreeroutingJar::SuppliedPathIsNotAFile(path)
        };
    }

    let roots = freerouting_search_roots();
    match roots
        .iter()
        .find_map(|root| find_freerouting_jar_below(&root.path, root.depth))
    {
        Some(jar) => FreeroutingJar::Found(jar),
        None => FreeroutingJar::NotFound(roots),
    }
}

fn command_output(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod datasheet_enrichment_tests {
    use super::*;
    use crate::mcp::error::extract_error_kind;
    use std::io::Write;

    const KICAD_STRUCTURAL_FIXTURE: &str =
        include_str!("../../tests/fixtures/structural_scans_kicad10.kicad_sch");

    fn symbol(reference: &str, unit: u32, uuid: Option<&str>, lcsc: &str) -> String {
        let uuid = uuid
            .map(|uuid| format!("\r\n\t\t(uuid \"{uuid}\")"))
            .unwrap_or_default();
        format!(
            "\t(symbol\r\n\t\t(lib_id \"Device:R\")\r\n\t\t(at 10 20 0)\r\n\t\t(unit {unit})\r\n\t\t(property \"Reference\" \"{reference}\")\r\n\t\t(property \"Datasheet\" \"~\")\r\n\t\t(property \"Notes\" \"decoy\"\r\n\t\t\t(property \"LCSC\" \"C-DECOY\")\r\n\t\t)\r\n\t\t(property \"LCSC\" \"{lcsc}\"){uuid}\r\n\t)\r\n"
        )
    }

    fn schematic(body: &str) -> String {
        format!("(kicad_sch\r\n\t(version 20231120)\r\n{body})\r\n")
    }

    fn urls(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(id, url)| ((*id).to_owned(), (*url).to_owned()))
            .collect()
    }

    #[test]
    fn tab_crlf_multi_unit_symbols_update_atomically_and_read_back() {
        let decoy = "\t(lib_symbols\r\n\t\t(symbol \"decoy\"\r\n\t\t\t(property \"LCSC\" \"C-LIBRARY\")\r\n\t\t)\r\n\t)\r\n";
        let original = schematic(&format!(
            "{decoy}{}{}",
            symbol("U1", 1, Some("unit-1"), "C1"),
            symbol("U1", 2, Some("unit-2"), "C1")
        ));
        let Some((command, planned)) = plan_datasheet_enrichment(
            &original,
            &urls(&[("C1", "https://example.com/u1.pdf")]),
            false,
        )
        .unwrap() else {
            panic!("expected enrichment plan");
        };
        assert_eq!(planned.len(), 2);

        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        file.write_all(original.as_bytes()).unwrap();
        file.flush().unwrap();
        let outcome = commit_command(file.path(), &command).unwrap();
        assert!(outcome.changed);

        let committed = std::fs::read_to_string(file.path()).unwrap();
        let observed = observe_datasheet_updates(&committed, &planned).unwrap();
        assert_eq!(observed.len(), 2);
        assert_eq!(observed[0]["reference"], "U1");
        assert_eq!(observed[0]["unit"], 1);
        assert_eq!(observed[1]["unit"], 2);
        assert!(observed
            .iter()
            .all(|update| update["datasheet_url"] == "https://example.com/u1.pdf"));
        assert!(committed.contains("\r\n\t\t(property \"Notes\" \"decoy\"\r\n"));
        assert!(committed.contains("(property \"LCSC\" \"C-LIBRARY\")"));
        assert!(committed.contains("(property \"LCSC\" \"C-DECOY\")"));
    }

    #[test]
    fn kicad_authored_symbol_is_enriched_structurally_and_read_back() {
        let Some((command, planned)) = plan_datasheet_enrichment(
            KICAD_STRUCTURAL_FIXTURE,
            &urls(&[("C25804", "https://example.com/c25804.pdf")]),
            false,
        )
        .unwrap() else {
            panic!("expected enrichment plan");
        };
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].target.reference, "R1");

        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        file.write_all(KICAD_STRUCTURAL_FIXTURE.as_bytes()).unwrap();
        file.flush().unwrap();
        let outcome = commit_command(file.path(), &command).unwrap();
        assert!(outcome.changed);

        let committed = std::fs::read_to_string(file.path()).unwrap();
        let observed = observe_datasheet_updates(&committed, &planned).unwrap();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0]["reference"], "R1");
        assert_eq!(observed[0]["lcsc_id"], "C25804");
        assert_eq!(
            observed[0]["datasheet_url"],
            "https://example.com/c25804.pdf"
        );
        parse_sexp(&committed).expect("enriched KiCad fixture must still parse");
    }

    fn structural_enrichment() -> (
        tempfile::NamedTempFile,
        SchematicCommand,
        Vec<PlannedDatasheetUpdate>,
    ) {
        let Some((command, planned)) = plan_datasheet_enrichment(
            KICAD_STRUCTURAL_FIXTURE,
            &urls(&[("C25804", "https://example.com/c25804.pdf")]),
            false,
        )
        .unwrap() else {
            panic!("expected enrichment plan");
        };
        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        file.write_all(KICAD_STRUCTURAL_FIXTURE.as_bytes()).unwrap();
        file.flush().unwrap();
        (file, command, planned)
    }

    fn uncertain_body(result: &CallToolResult) -> serde_json::Value {
        assert!(result.is_error);
        assert_eq!(
            crate::mcp::error::extract_error_kind(result).as_deref(),
            Some("mutation_outcome_uncertain")
        );
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected a text body")
        };
        let body: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["outcome"]["status"], "uncertain");
        assert_eq!(body["outcome"]["retry"]["safe"], false);
        assert_eq!(body["outcome"]["retry"]["scope"], "inspect_target");
        body
    }

    #[test]
    fn a_failed_readback_after_enrichment_is_uncertain_and_the_file_was_written() {
        let (file, command, planned) = structural_enrichment();

        let Err(result) = commit_datasheet_plan_with(file.path(), &command, &planned, |_| {
            Err(std::io::Error::other("injected readback failure").into())
        })
        .unwrap() else {
            panic!("an unreadable committed file must not be reported as enriched");
        };

        let body = uncertain_body(&result);
        assert!(body["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("injected readback failure"));
        assert!(std::fs::read_to_string(file.path())
            .unwrap()
            .contains("https://example.com/c25804.pdf"));
    }

    #[test]
    fn a_committed_enrichment_that_reads_back_differently_is_uncertain_not_stale() {
        let (file, command, planned) = structural_enrichment();

        let Err(result) = commit_datasheet_plan_with(file.path(), &command, &planned, |_| {
            Ok(KICAD_STRUCTURAL_FIXTURE.to_owned())
        })
        .unwrap() else {
            panic!("a readback without the datasheet must not be reported as enriched");
        };

        uncertain_body(&result);
        assert_ne!(
            std::fs::read_to_string(file.path()).unwrap(),
            KICAD_STRUCTURAL_FIXTURE
        );
    }

    #[test]
    fn a_stale_enrichment_is_refused_before_any_write() {
        let (file, command, planned) = structural_enrichment();
        let newer = KICAD_STRUCTURAL_FIXTURE.replace("(paper \"A4\")", "(paper \"A3\")");
        std::fs::write(file.path(), &newer).unwrap();

        let Err(result) = commit_datasheet_plan_with(file.path(), &command, &planned, |_| {
            panic!("a refused commit never reads back")
        })
        .unwrap() else {
            panic!("a stale plan must be refused");
        };

        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("stale_target")
        );
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), newer);
    }

    #[test]
    fn nested_or_library_lcsc_text_is_not_a_symbol_target() {
        let content = schematic(
            "\t(lib_symbols\n\t\t(symbol \"X\" (property \"LCSC\" \"C1\"))\n\t)\n\t(text \"(property LCSC C1)\" (at 0 0) (uuid \"text-1\"))\n",
        );
        assert!(validated_datasheet_symbols(&content).unwrap().is_empty());
        assert!(plan_datasheet_enrichment(
            &content,
            &urls(&[("C1", "https://example.com/decoy.pdf")]),
            false
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn missing_uuid_is_a_stale_target() {
        let content = schematic(&symbol("R1", 1, None, "C1"));
        let error = validated_datasheet_symbols(&content).unwrap_err();
        assert!(matches!(error, DatasheetTargetError::Stale { .. }));
    }

    #[test]
    fn duplicate_reference_and_unit_is_a_stale_refusal() {
        let content = schematic(&format!(
            "{}{}",
            symbol("U1", 1, Some("first"), "C1"),
            symbol("U1", 1, Some("second"), "C2")
        ));
        let error = validated_datasheet_symbols(&content).unwrap_err();
        assert!(matches!(&error, DatasheetTargetError::Ambiguous { .. }));
        assert_eq!(
            extract_error_kind(&error.into_result()).as_deref(),
            Some("stale_target")
        );
    }

    #[test]
    fn duplicate_uuid_is_a_stale_refusal_even_across_item_kinds() {
        let content = schematic(&format!(
            "{}\t(junction (at 1 2) (uuid \"shared\"))\r\n",
            symbol("R1", 1, Some("shared"), "C1")
        ));
        let error = validated_datasheet_symbols(&content).unwrap_err();
        assert!(matches!(&error, DatasheetTargetError::Ambiguous { .. }));
        assert_eq!(
            extract_error_kind(&error.into_result()).as_deref(),
            Some("stale_target")
        );
    }

    #[test]
    fn stale_document_revision_refuses_without_overwriting() {
        let original = schematic(&symbol("R1", 1, Some("r1"), "C1"));
        let Some((command, _)) = plan_datasheet_enrichment(
            &original,
            &urls(&[("C1", "https://example.com/r1.pdf")]),
            false,
        )
        .unwrap() else {
            panic!("expected enrichment plan");
        };
        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        let newer = original.replace("(at 10 20 0)", "(at 11 20 0)");
        file.write_all(newer.as_bytes()).unwrap();
        file.flush().unwrap();

        let error = commit_command(file.path(), &command).unwrap_err();
        let refusal = datasheet_commit_refusal(file.path(), &error).unwrap();
        assert_eq!(
            extract_error_kind(&refusal).as_deref(),
            Some("stale_target")
        );
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), newer);
    }

    #[test]
    fn overwrite_policy_and_noop_counts_are_truthful() {
        let original = schematic(&symbol("R1", 1, Some("r1"), "C1")).replace(
            "(property \"Datasheet\" \"~\")",
            "(property \"Datasheet\" \"https://existing.example/r1.pdf\")",
        );
        let replacements = urls(&[("C1", "https://new.example/r1.pdf")]);
        assert!(plan_datasheet_enrichment(&original, &replacements, false)
            .unwrap()
            .is_none());
        assert!(plan_datasheet_enrichment(&original, &replacements, true)
            .unwrap()
            .is_some());

        let same = urls(&[("C1", "https://existing.example/r1.pdf")]);
        assert!(plan_datasheet_enrichment(&original, &same, true)
            .unwrap()
            .is_none());
    }
}

async fn run_java_command(
    command: &mut tokio::process::Command,
) -> Result<std::process::Output, String> {
    command.kill_on_drop(true);
    match tokio::time::timeout(std::time::Duration::from_secs(10), command.output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("Java command timed out after 10 seconds".to_string()),
    }
}

async fn handle_check_freerouting(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    match resolve_freerouting_jar(args) {
        FreeroutingJar::SuppliedPathIsNotAFile(path) => Ok(CallToolResult::json(&json!({
            "available": false,
            "engine_found": false,
            "native_mcp_available": false,
            "bridge_available": false,
            "checked_path": path,
            "note": format!("jar_path is not a file: {}", path.display())
        }))),
        FreeroutingJar::NotFound(roots) => Ok(CallToolResult::json(&json!({
            "available": false,
            "engine_found": false,
            "native_mcp_available": false,
            "bridge_available": false,
            "searched_locations": roots.iter().map(FreeroutingSearchRoot::evidence).collect::<Vec<_>>(),
            "note": "No Freerouting JAR was found in any searched location. Install Freerouting \
                     (KiCad's Plugin and Content Manager, or \
                     https://github.com/freerouting/freerouting/releases), or pass jar_path."
        }))),
        FreeroutingJar::Found(jar_path) => {
            let mut java_command = tokio::process::Command::new("java");
            java_command.arg("-version");
            let java = match run_java_command(&mut java_command).await {
                Ok(output) => output,
                Err(error) => {
                    return Ok(CallToolResult::json(&json!({
                        "available": false,
                        "engine_found": true,
                        "native_mcp_available": false,
                        "bridge_available": false,
                        "jar_path": jar_path,
                        "java_available": false,
                        "note": error
                    })));
                }
            };
            if !java.status.success() {
                return Ok(CallToolResult::json(&json!({
                    "available": false,
                    "engine_found": true,
                    "native_mcp_available": false,
                    "bridge_available": false,
                    "jar_path": jar_path,
                    "java_available": false,
                    "java_output": command_output(&java),
                    "note": "Freerouting was found, but Java did not start successfully"
                })));
            }

            let mut freerouting_command = tokio::process::Command::new("java");
            freerouting_command.args(["-jar", jar_path.to_str().unwrap_or(""), "--version"]);
            let freerouting = run_java_command(&mut freerouting_command).await;
            let (version_checked, version_output) = match freerouting {
                Ok(output) => (output.status.success(), command_output(&output)),
                Err(error) => (false, error),
            };

            let bridge = crate::freerouting_mcp::probe_local(&jar_path).await;
            Ok(CallToolResult::json(&json!({
                "available": true,
                "engine_found": true,
                "native_mcp_available": bridge.native_mcp_available,
                "bridge_available": bridge.bridge_available,
                "jar_path": jar_path,
                "java_available": true,
                "java_output": command_output(&java),
                "version_checked": version_checked,
                "version_output": version_output,
                "server_protocol_version": bridge.server_protocol_version,
                "native_mcp_tool_count": bridge.tool_count,
                "native_mcp_diagnostics": bridge.diagnostics,
                "bridge_error": bridge.error
            })))
        }
    }
}

async fn handle_route_specctra_dsn(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let dsn = get_path(args, "dsn_path")?;
    let ses_output = get_path(args, "ses_output_path")?;
    let jar = match resolve_freerouting_jar(args) {
        FreeroutingJar::Found(jar) => jar,
        FreeroutingJar::SuppliedPathIsNotAFile(path) => {
            return Ok(CallToolResult::error_kind(
                ToolErrorKind::FileNotFound {
                    path: path.display().to_string(),
                },
                format!("jar_path is not a file: {}", path.display()),
            ));
        }
        FreeroutingJar::NotFound(roots) => {
            return Ok(CallToolResult::error(format!(
                "Freerouting JAR not found in {} searched locations; install Freerouting or \
                 pass jar_path. check_freerouting lists every location searched.",
                roots.len()
            )));
        }
    };
    let max_passes = args["max_passes"]
        .as_u64()
        .map(u32::try_from)
        .transpose()
        .map_err(|_| anyhow::anyhow!("max_passes is too large"))?;
    let job_timeout_seconds = args["job_timeout_seconds"].as_u64();
    let overall_timeout_seconds = args["overall_timeout_seconds"].as_u64().unwrap_or(900);
    let settings = crate::freerouting_mcp::RouteSettings {
        max_passes,
        optimizer_enabled: args["optimizer_enabled"].as_bool(),
        job_timeout_seconds,
        poll_interval: std::time::Duration::from_secs(3),
        overall_timeout: std::time::Duration::from_secs(overall_timeout_seconds),
    };
    let evidence = crate::freerouting_mcp::route_local(&jar, &dsn, &ses_output, &settings)
        .await
        .map_err(|error| anyhow::anyhow!("Freerouting MCP routing failed: {error:#}"))?;
    Ok(CallToolResult::json(&json!({
        "success": true,
        "method": "local_freerouting_native_mcp",
        "engine": {
            "name": "Freerouting",
            "jar_path": jar,
            "execution": "local"
        },
        "native_mcp": {
            "used": true,
            "server_protocol_version": evidence.server_protocol_version
        },
        "bridge": {
            "mode": "dsn_ses_file_round_trip",
            "cloud_used": false
        },
        "artifacts": {
            "dsn_path": dsn,
            "ses_output_path": ses_output,
            "diagnostics_path": evidence.diagnostics_path
        },
        "session_id": evidence.session_id,
        "job_id": evidence.job_id,
        "final_state": evidence.final_state,
        "poll_count": evidence.poll_count,
        "elapsed_seconds": evidence.elapsed_seconds,
        "ses_bytes": evidence.ses_bytes
    })))
}

#[cfg(test)]
mod freerouting_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    fn test_ctx() -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    fn response_json(result: &CallToolResult) -> serde_json::Value {
        match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => serde_json::from_str(text).unwrap(),
            _ => panic!("expected text content"),
        }
    }

    #[test]
    fn finds_versioned_jar_inside_pcm_plugin_tree() {
        let temp = tempfile::tempdir().unwrap();
        let plugin = temp.path().join("app_freerouting_kicad-plugin").join("lib");
        std::fs::create_dir_all(&plugin).unwrap();
        let jar = plugin.join("freerouting-2.3.0.jar");
        std::fs::write(&jar, b"fixture").unwrap();

        assert_eq!(find_freerouting_jar_below(temp.path(), 5), Some(jar));
    }

    #[tokio::test]
    async fn explicit_missing_jar_reports_each_readiness_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing.jar");
        assert_eq!(
            resolve_freerouting_jar(&json!({ "jar_path": missing })),
            FreeroutingJar::SuppliedPathIsNotAFile(missing.clone())
        );

        let result = handle_check_freerouting(&json!({ "jar_path": missing }), &test_ctx())
            .await
            .unwrap();
        let body = response_json(&result);
        assert_eq!(body["available"], false);
        assert_eq!(body["engine_found"], false);
        assert_eq!(body["native_mcp_available"], false);
        assert_eq!(body["bridge_available"], false);
        // The caller's path is what was checked; discovery never ran, so
        // there is no search to report and no download advice to give.
        assert_eq!(body["checked_path"], json!(missing));
        assert_eq!(
            body["note"],
            json!(format!("jar_path is not a file: {}", missing.display()))
        );
        assert!(body.get("searched_locations").is_none(), "{body}");
    }

    /// A full environment, so every location the search can visit is present.
    fn every_location_environment(root: &Path) -> HashMap<std::ffi::OsString, std::ffi::OsString> {
        let path = std::env::join_paths([root.join("bin-a"), root.join("bin-b")]).unwrap();
        let env = HashMap::from([
            ("KICAD11_3RD_PARTY", root.join("k11").into_os_string()),
            ("KICAD10_3RD_PARTY", root.join("k10").into_os_string()),
            ("KICAD9_3RD_PARTY", root.join("k9").into_os_string()),
            ("KICAD8_3RD_PARTY", root.join("k8").into_os_string()),
            ("HOME", root.join("home").into_os_string()),
            ("USERPROFILE", root.join("profile").into_os_string()),
            (
                "KICAD_DOCUMENTS_HOME",
                root.join("documents").into_os_string(),
            ),
            ("PATH", path),
        ]);
        for (home, folder, _) in FREEROUTING_PLUGIN_FOLDERS {
            for version in ["11.0", "10.99", "9.0"] {
                std::fs::create_dir_all(PathBuf::from(&env[home]).join(folder).join(version))
                    .unwrap();
            }
        }
        env.into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect()
    }

    /// #787: the `jar_path` description is the documentation of the search.
    /// The search visits locations in the order the description lists them,
    /// visits every location it lists, and the description promises no
    /// configuration setting.
    #[test]
    fn the_search_visits_the_documented_locations_in_the_documented_order() {
        let temp = tempfile::tempdir().unwrap();
        let env = every_location_environment(temp.path());
        let roots = freerouting_search_roots_from(&env, &temp.path().join("cwd"));

        let visited: Vec<FreeroutingLocation> = roots.iter().map(|root| root.location).collect();
        assert!(
            visited.windows(2).all(|pair| pair[0] <= pair[1]),
            "search order differs from the documented order: {visited:?}"
        );
        let mut distinct = visited.clone();
        distinct.dedup();
        assert_eq!(distinct, FreeroutingLocation::ALL);

        let description = freerouting_jar_path_description();
        let positions: Vec<usize> = FreeroutingLocation::ALL
            .iter()
            .map(|location| {
                description
                    .find(location.description().as_str())
                    .unwrap_or_else(|| panic!("{location:?} is not documented: {description}"))
            })
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{description}"
        );
        assert!(!description.contains("config default"), "{description}");
        assert!(description.contains("There is no configuration setting"));

        // The working-directory root is absolute, so `searched` names the
        // file that was actually checked.
        assert!(roots.contains(&FreeroutingSearchRoot {
            location: FreeroutingLocation::WorkingDirectory,
            path: temp.path().join("cwd").join("freerouting.jar"),
            depth: 0,
        }));
        assert_eq!(
            roots
                .iter()
                .filter(|root| root.location == FreeroutingLocation::PathDirectory)
                .map(|root| root.path.clone())
                .collect::<Vec<_>>(),
            [temp.path().join("bin-a"), temp.path().join("bin-b")]
        );
    }

    #[test]
    fn future_third_party_variables_and_plugin_versions_are_discovered_newest_first() {
        let temp = tempfile::tempdir().unwrap();
        let env = every_location_environment(temp.path());
        let roots = freerouting_search_roots_from(&env, temp.path());
        let observed = |location| {
            roots
                .iter()
                .filter(move |root| root.location == location)
                .map(|root| &root.path)
        };
        assert_eq!(
            observed(FreeroutingLocation::KicadThirdPartyVariable)
                .take(2)
                .cloned()
                .collect::<Vec<_>>(),
            [temp.path().join("k11"), temp.path().join("k10")]
        );
        let plugin_paths: Vec<_> = observed(FreeroutingLocation::KicadPluginFolder)
            .cloned()
            .collect();
        let plugin_path = |base: &str, version: &str| {
            temp.path()
                .join(base)
                .join(version)
                .join("3rdparty/plugins")
        };
        assert_eq!(plugin_paths[0], plugin_path("documents", "11.0"));
        assert_eq!(plugin_paths[1], plugin_path("home/Documents/KiCad", "11.0"));
        let position = |path| {
            plugin_paths
                .iter()
                .position(|candidate| *candidate == path)
                .unwrap()
        };
        assert!(
            position(plugin_path("home/.local/share/kicad", "11.0"))
                < position(plugin_path("documents", "10.99"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_discovery_matches_environment_names_case_insensitively() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("bin");
        let third_party = temp.path().join("third-party");
        let env = HashMap::from([
            ("Path".into(), std::env::join_paths([&path]).unwrap()),
            (
                "kicad11_3rd_party".into(),
                third_party.clone().into_os_string(),
            ),
        ]);
        let roots = freerouting_search_roots_from(&env, temp.path());
        assert!(roots
            .iter()
            .any(|root| root.path == path && root.location == FreeroutingLocation::PathDirectory));
        assert!(roots.iter().any(|root| root.path == third_party
            && root.location == FreeroutingLocation::KicadThirdPartyVariable));
    }

    /// Every searched location is reported as an absolute path. A relative value
    /// from the environment is taken from the server's working directory, which
    /// is where the search reads it.
    #[test]
    fn every_searched_location_is_absolute() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("cwd");
        let env = HashMap::from([
            ("KICAD10_3RD_PARTY", std::ffi::OsString::from("third-party")),
            ("HOME", std::ffi::OsString::from("home")),
            ("USERPROFILE", std::ffi::OsString::from("profile")),
            (
                "PATH",
                std::env::join_paths([PathBuf::from("bin"), PathBuf::from(".")]).unwrap(),
            ),
        ]);
        let env = env
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect();
        let roots = freerouting_search_roots_from(&env, &cwd);
        for root in &roots {
            assert!(root.path.is_absolute(), "{root:?}");
        }
        assert!(roots
            .iter()
            .any(|root| root.path == cwd.join("third-party")));
        assert!(roots.iter().any(|root| root.path == cwd.join("bin")));
        let evidence = roots[0].evidence();
        assert_eq!(evidence["location_path"], json!(cwd.join("third-party")));
        assert!(evidence.get("path").is_none(), "{evidence}");
    }

    /// `check_freerouting` with a `jar_path` that is not a file, through the
    /// served `tools/call`: the path checked is named, and no search ran.
    #[tokio::test]
    async fn served_check_freerouting_reports_a_jar_path_that_is_not_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing.jar");
        let handler = crate::mcp::handler::McpHandler::new(ServerConfig {
            kicad_cli: String::new(),
            kicad_binary: String::new(),
            ipc_address: String::new(),
            project_dir: None,
            jlcpcb_db_path: None,
            auto_load_toolsets: true,
            eager_toolsets: true,
        })
        .await
        .expect("handler builds");
        let response = handler
            .handle_message(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "check_freerouting",
                    "arguments": { "jar_path": missing.display().to_string() }
                }
            }))
            .await
            .expect("tools/call receives a response");
        let result = response.result.expect("result");
        assert_ne!(result["isError"], json!(true), "{result}");
        let body: serde_json::Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["engine_found"], false, "{body}");
        assert_eq!(body["available"], false, "{body}");
        assert_eq!(body["checked_path"], json!(missing), "{body}");
        assert_eq!(
            body["note"],
            json!(format!("jar_path is not a file: {}", missing.display()))
        );
        assert!(body.get("searched_locations").is_none(), "{body}");
    }

    /// A directory reached twice is searched, and reported, once, under the
    /// location that reached it first.
    #[test]
    fn a_root_reached_twice_is_searched_once() {
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("shared").into_os_string();
        let path = std::env::join_paths([
            temp.path().join("bin"),
            temp.path().join("bin"),
            PathBuf::from(&shared),
        ])
        .unwrap();
        let env = HashMap::from([
            ("KICAD10_3RD_PARTY", shared.clone()),
            ("KICAD9_3RD_PARTY", shared.clone()),
            ("PATH", path),
        ]);
        let env = env
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect();
        let roots = freerouting_search_roots_from(&env, temp.path());

        let mut paths: Vec<&PathBuf> = roots.iter().map(|root| &root.path).collect();
        let total = paths.len();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), total, "{roots:?}");
        assert_eq!(
            roots
                .iter()
                .find(|root| root.path.as_os_str() == shared)
                .map(|root| root.location),
            Some(FreeroutingLocation::KicadThirdPartyVariable)
        );
        assert_eq!(
            roots
                .iter()
                .filter(|root| root.location == FreeroutingLocation::PathDirectory)
                .count(),
            1
        );
    }

    /// Both tools that take `jar_path` describe it the same way, through the
    /// served `tools/list`.
    #[tokio::test]
    async fn served_jar_path_descriptions_state_the_search() {
        let handler = crate::mcp::handler::McpHandler::new(ServerConfig {
            kicad_cli: String::new(),
            kicad_binary: String::new(),
            ipc_address: String::new(),
            project_dir: None,
            jlcpcb_db_path: None,
            auto_load_toolsets: false,
            eager_toolsets: true,
        })
        .await
        .expect("handler builds");
        let response = handler
            .handle_message(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .await
            .expect("tools/list receives a response");
        let tools = response.result.expect("result")["tools"].clone();
        for name in ["check_freerouting", "route_specctra_dsn"] {
            let tool = tools
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("{name} is not listed"));
            assert_eq!(
                tool["inputSchema"]["properties"]["jar_path"]["description"],
                json!(freerouting_jar_path_description()),
                "{name}"
            );
        }
    }

    /// `route_specctra_dsn` names the missing file instead of telling a caller
    /// who passed `jar_path` to pass `jar_path`.
    #[tokio::test]
    async fn served_route_refuses_a_jar_path_that_is_not_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing.jar");
        let handler = crate::mcp::handler::McpHandler::new(ServerConfig {
            kicad_cli: String::new(),
            kicad_binary: String::new(),
            ipc_address: String::new(),
            project_dir: None,
            jlcpcb_db_path: None,
            auto_load_toolsets: true,
            eager_toolsets: true,
        })
        .await
        .expect("handler builds");
        let response = handler
            .handle_message(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "route_specctra_dsn",
                    "arguments": {
                        "dsn_path": temp.path().join("board.dsn").display().to_string(),
                        "ses_output_path": temp.path().join("board.ses").display().to_string(),
                        "jar_path": missing.display().to_string()
                    }
                }
            }))
            .await
            .expect("tools/call receives a response");
        let result = response.result.expect("result");
        assert_eq!(result["isError"], json!(true), "{result}");
        let body: serde_json::Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["error"]["kind"], "file_not_found", "{body}");
        assert_eq!(body["error"]["path"], json!(missing.display().to_string()));
        assert_eq!(
            body["message"],
            json!(format!("jar_path is not a file: {}", missing.display()))
        );
    }

    #[test]
    fn ignores_unrelated_jars() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("other.jar"), b"fixture").unwrap();
        assert_eq!(find_freerouting_jar_below(temp.path(), 5), None);
    }

    #[tokio::test]
    #[ignore = "requires Java and FREEROUTING_JAR"]
    async fn installed_engine_reports_each_observed_readiness_boundary() {
        let jar = PathBuf::from(std::env::var_os("FREEROUTING_JAR").expect("set FREEROUTING_JAR"));
        let result = handle_check_freerouting(&json!({ "jar_path": jar }), &test_ctx())
            .await
            .unwrap();
        let body = response_json(&result);
        assert_eq!(body["available"], true);
        assert_eq!(body["engine_found"], true);
        assert_eq!(body["native_mcp_available"], true);
        assert_eq!(body["bridge_available"], true);
        assert!(body["native_mcp_tool_count"].as_u64().unwrap() >= 6);
        assert!(body["server_protocol_version"].as_str().is_some());
    }
}

#[cfg(test)]
mod retry_backoff_tests {
    use super::*;

    /// End-to-end check against a real (hand-rolled) flaky HTTP server: two
    /// 503s followed by a 200 should be retried through to success, with
    /// real backoff delays elapsed in between — not just the status-code
    /// decision logic in isolation.
    #[tokio::test]
    async fn get_with_backoff_recovers_after_transient_failures() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for resp in [
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = reqwest::Client::new();
        let url = format!("http://{}/x", addr);

        let start = std::time::Instant::now();
        let resp = get_with_backoff(&client, &url).await.unwrap();
        let elapsed = start.elapsed();

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        // Two retries at 300ms + 600ms = 900ms minimum before the 3rd (successful) attempt.
        assert!(
            elapsed >= std::time::Duration::from_millis(900),
            "expected backoff delays to have elapsed, got {:?}",
            elapsed
        );
    }

    /// A persistent (non-transient) failure should return immediately after
    /// the first attempt — no wasted retries on a 404.
    #[tokio::test]
    async fn get_with_backoff_does_not_retry_client_errors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            // If get_with_backoff retried, it would try to accept() again here
            // and this task would hang until the test times out.
        });

        let client = reqwest::Client::new();
        let url = format!("http://{}/x", addr);

        let start = std::time::Instant::now();
        let resp = get_with_backoff(&client, &url).await.unwrap();
        let elapsed = start.elapsed();

        assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "expected no retry delay for a 404, took {:?}",
            elapsed
        );
    }

    #[test]
    fn transient_on_rate_limit_and_server_errors() {
        assert!(is_transient_status(reqwest::StatusCode::TOO_MANY_REQUESTS));
        assert!(is_transient_status(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        ));
        assert!(is_transient_status(reqwest::StatusCode::BAD_GATEWAY));
        assert!(is_transient_status(
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        ));
        assert!(is_transient_status(reqwest::StatusCode::GATEWAY_TIMEOUT));
    }

    #[test]
    fn not_transient_on_client_errors() {
        // Retrying a 404/401/403/400 wastes time — the request itself is
        // wrong, not the server having a bad moment.
        assert!(!is_transient_status(reqwest::StatusCode::BAD_REQUEST));
        assert!(!is_transient_status(reqwest::StatusCode::UNAUTHORIZED));
        assert!(!is_transient_status(reqwest::StatusCode::FORBIDDEN));
        assert!(!is_transient_status(reqwest::StatusCode::NOT_FOUND));
    }

    #[test]
    fn not_transient_on_success() {
        assert!(!is_transient_status(reqwest::StatusCode::OK));
        assert!(!is_transient_status(reqwest::StatusCode::NO_CONTENT));
    }

    #[test]
    fn backoff_delay_doubles_each_attempt() {
        assert_eq!(backoff_delay(1), std::time::Duration::from_millis(300));
        assert_eq!(backoff_delay(2), std::time::Duration::from_millis(600));
        assert_eq!(backoff_delay(3), std::time::Duration::from_millis(1200));
    }

    #[test]
    fn backoff_delay_never_panics_on_zero_attempt() {
        // attempt is 1-based in normal use, but the saturating_sub guards
        // against an accidental 0 causing an underflow panic.
        assert_eq!(backoff_delay(0), std::time::Duration::from_millis(300));
    }
}

#[cfg(test)]
mod jlcpcb_database_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn linked_sqlite_includes_the_wal_page_size_security_fix() {
        // RUSTSEC-2026-0459: SQLite before 3.54.0 can expose page-cache
        // memory when an existing catalog has a mismatched sibling WAL.
        // Check the engine actually linked into Konnect, not just Cargo.lock.
        assert!(
            rusqlite::version_number() >= 3_054_000,
            "RUSTSEC-2026-0459 requires SQLite >= 3.54.0; linked {}",
            rusqlite::version()
        );
    }

    fn seed_upstream_database(path: &Path) {
        let conn = rusqlite::Connection::open(path).expect("open upstream database");
        conn.execute_batch(
            "CREATE VIRTUAL TABLE parts USING fts5 (
                 \"LCSC Part\",
                 \"First Category\",
                 \"Second Category\",
                 \"MFR.Part\",
                 \"Package\",
                 \"Manufacturer\",
                 \"Library Type\",
                 \"Description\",
                 \"Datasheet\",
                 \"Price\",
                 \"Stock\"
             );
             INSERT INTO parts VALUES (
                 'C14663', 'Resistors', 'Chip Resistor - Surface Mount',
                 'RC0402FR-0710KL', '0402', 'YAGEO', 'Basic',
                 '10k resistor 0402', 'https://example.com/datasheet.pdf',
                 '1-9:0.012,10-99:0.008', '5000'
             );",
        )
        .expect("seed upstream database");
    }

    #[test]
    fn parses_bounded_chunk_count() {
        assert_eq!(parse_jlcpcb_chunk_count("3\n").unwrap(), 3);
        assert!(parse_jlcpcb_chunk_count("0").is_err());
        assert!(parse_jlcpcb_chunk_count("65").is_err());
        assert!(parse_jlcpcb_chunk_count("not-a-number").is_err());
    }

    enum Entry<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
    }

    fn write_feed_archive(path: &Path, entries: &[Entry]) {
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for entry in entries {
            match entry {
                Entry::File(name, bytes) => {
                    archive.start_file(*name, options).unwrap();
                    archive.write_all(bytes).unwrap();
                }
                Entry::Dir(name) => archive.add_directory(*name, options).unwrap(),
            }
        }
        archive.finish().unwrap();
    }

    fn extract_error(entries: &[Entry], max_database_bytes: u64) -> String {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("parts.db.zip");
        let output_path = dir.path().join("upstream.db");
        write_feed_archive(&archive_path, entries);

        let error = extract_jlcpcb_database(&archive_path, &output_path, max_database_bytes)
            .unwrap_err()
            .to_string();
        assert!(
            !output_path.exists(),
            "a rejected archive must not leave an output file"
        );
        error
    }

    #[test]
    fn extracts_single_database_from_feed_archive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("parts.db.zip");
        let output_path = dir.path().join("upstream.db");
        write_feed_archive(
            &archive_path,
            &[Entry::File(
                "current-parts-fts5.db",
                b"SQLite database bytes",
            )],
        );

        extract_jlcpcb_database(&archive_path, &output_path, JLCPCB_MAX_DATABASE_BYTES).unwrap();

        assert_eq!(
            std::fs::read(output_path).unwrap(),
            b"SQLite database bytes"
        );
    }

    #[test]
    fn rejects_feed_archive_without_entries() {
        let error = extract_error(&[], JLCPCB_MAX_DATABASE_BYTES);
        assert!(error.contains("found 0 entries"), "{error}");
    }

    #[test]
    fn rejects_feed_archive_with_two_entries() {
        let error = extract_error(
            &[Entry::File("a.db", b"one"), Entry::File("b.db", b"two")],
            JLCPCB_MAX_DATABASE_BYTES,
        );
        assert!(error.contains("found 2 entries"), "{error}");
    }

    #[test]
    fn rejects_feed_archive_whose_only_entry_is_a_directory() {
        let error = extract_error(
            &[Entry::Dir("current-parts-fts5.db/")],
            JLCPCB_MAX_DATABASE_BYTES,
        );
        assert!(error.contains("safe database file"), "{error}");
    }

    #[test]
    fn rejects_feed_archive_entry_that_escapes_the_extraction_root() {
        let error = extract_error(
            &[Entry::File("../escaped.db", b"SQLite database bytes")],
            JLCPCB_MAX_DATABASE_BYTES,
        );
        assert!(error.contains("safe database file"), "{error}");
    }

    #[test]
    fn rejects_feed_archive_entry_larger_than_the_limit() {
        let error = extract_error(&[Entry::File("current-parts-fts5.db", b"12345")], 4);
        assert!(error.contains("4 byte safety limit"), "{error}");
    }

    #[test]
    fn builds_stable_components_database_from_current_feed_schema() {
        let dir = tempfile::tempdir().expect("tempdir");
        let upstream_path = dir.path().join("upstream.db");
        let output_path = dir.path().join("konnect.db");
        seed_upstream_database(&upstream_path);

        let part_count = build_konnect_jlcpcb_database(&upstream_path, &output_path).unwrap();
        assert_eq!(part_count, 1);

        let conn = rusqlite::Connection::open(output_path).expect("open generated database");
        let row: (String, f64, i64, String) = conn
            .query_row(
                "SELECT LCSC, Price, Stock, Category FROM components",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(row.0, "C14663");
        assert!((row.1 - 0.012).abs() < f64::EPSILON);
        assert_eq!(row.2, 5000);
        assert_eq!(row.3, "Resistors / Chip Resistor - Surface Mount");
    }

    #[test]
    fn issue34_import_keeps_unknown_stock_distinct_from_zero() {
        let dir = tempfile::tempdir().unwrap();
        let upstream = dir.path().join("upstream.db");
        let catalog = dir.path().join("catalog.db");
        seed_upstream_database(&upstream);
        rusqlite::Connection::open(upstream.clone()).unwrap().execute_batch(
            "INSERT INTO parts VALUES ('C1', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
             INSERT INTO parts VALUES ('C2', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 'not a price', '0');
             INSERT INTO parts VALUES ('C3', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, '5', 'invalid');"
        ).unwrap();
        assert_eq!(
            build_konnect_jlcpcb_database(&upstream, &catalog).unwrap(),
            4
        );
        let conn = open_jlcpcb_catalog(&catalog).unwrap();
        assert!(!uses_legacy_stock(&conn).unwrap());
        let mut query = conn
            .prepare("SELECT Price, Stock FROM components WHERE LCSC = ?")
            .unwrap();
        for (id, expected) in [
            ("C1", (None, None)),
            ("C2", (None, Some(0))),
            ("C3", (Some(5.0), None)),
        ] {
            assert_eq!(
                query
                    .query_row([id], |row| Ok((
                        catalog_price(row, 0),
                        catalog_stock(row, 1, false)
                    )))
                    .unwrap(),
                expected
            );
        }
        assert_eq!(
            query
                .query_row(["C2"], |row| Ok(catalog_stock(row, 1, true)))
                .unwrap(),
            None
        );
    }

    #[test]
    fn rejects_an_upstream_schema_missing_required_columns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let upstream_path = dir.path().join("upstream.db");
        let output_path = dir.path().join("konnect.db");
        let conn = rusqlite::Connection::open(&upstream_path).expect("open upstream database");
        conn.execute("CREATE TABLE parts (\"LCSC Part\" TEXT)", [])
            .unwrap();
        drop(conn);

        let error = build_konnect_jlcpcb_database(&upstream_path, &output_path)
            .unwrap_err()
            .to_string();
        assert!(error.contains("missing required columns"));
    }

    #[test]
    fn replaces_existing_database_and_removes_temporary_backup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let destination = dir.path().join("jlcpcb.db");
        let staged = dir.path().join("new.db");
        let backup = dir.path().join("previous.db");
        std::fs::write(&destination, b"old").unwrap();
        std::fs::write(&staged, b"new").unwrap();

        replace_jlcpcb_database(&staged, &destination, &backup, || {}).unwrap();

        assert_eq!(std::fs::read(destination).unwrap(), b"new");
        assert!(!backup.exists());
    }
    fn ready_download(parent: &Path) -> tempfile::TempDir {
        let work = tempfile::tempdir_in(parent).unwrap();
        let seed = work.path().join("seed.db");
        seed_upstream_database(&seed);
        let bytes = std::fs::read(seed).unwrap();
        write_feed_archive(
            &work.path().join(JLCPCB_FEED_ARCHIVE),
            &[Entry::File("current-parts-fts5.db", &bytes)],
        );
        work
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_database_install_keeps_work_and_previous_database_until_worker_finishes() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("jlcpcb.db");
        std::fs::write(&destination, b"original database").unwrap();
        let work = ready_download(directory.path());
        let work_path = work.path().to_path_buf();
        let backup = work_path.join("previous.db");
        let tracker = crate::tools::blocking_work::BlockingWorkTracker::default();
        let tracked = tracker.clone();
        let output = destination.clone();
        let paused = std::sync::Arc::new(tokio::sync::Notify::new());
        let observed = paused.clone();
        let (release, receive) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            tracked
                .scope(finalize_jlcpcb_download(work, output, move || {
                    observed.notify_one();
                    receive.recv().unwrap();
                }))
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), paused.notified())
            .await
            .unwrap();
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        let retained = std::fs::read(&backup).is_ok_and(|bytes| bytes == b"original database");
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), tracker.wait_idle())
            .await
            .unwrap();
        assert!(
            retained,
            "cancelled waiter deleted the running worker's sole previous-database backup"
        );
        let database = rusqlite::Connection::open(&destination).unwrap();
        assert_eq!(
            database
                .query_row("SELECT COUNT(*) FROM components", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(database);
        assert!(!work_path.exists());
    }

    #[tokio::test]
    async fn database_failed_install_and_restore_preserve_previous_and_staged_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("jlcpcb.db");
        std::fs::write(&destination, b"original database").unwrap();
        let work = ready_download(directory.path());
        let backup = work.path().join("previous.db");
        let staged = work.path().join("konnect.db");
        let obstruction = destination.clone();
        let error = finalize_jlcpcb_download(work, destination.clone(), move || {
            std::fs::create_dir(&obstruction).unwrap();
        })
        .await
        .unwrap_err();
        assert_eq!(std::fs::read(&backup).unwrap(), b"original database");
        let database = rusqlite::Connection::open(staged).unwrap();
        assert_eq!(
            database
                .query_row("SELECT COUNT(*) FROM components", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(destination.is_dir());
        assert!(matches!(
            error.downcast_ref::<SexpError>(),
            Some(SexpError::MutationOutcomeUncertain { .. })
        ));
        assert!(error.to_string().contains(&backup.display().to_string()));
    }

    #[tokio::test]
    async fn database_install_refuses_directory_destination_without_losing_contents() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("jlcpcb.db");
        std::fs::create_dir(&destination).unwrap();
        let sentinel = destination.join("user-data");
        std::fs::write(&sentinel, b"must survive").unwrap();
        let work = ready_download(directory.path());
        assert!(finalize_jlcpcb_download(work, destination.clone(), || {})
            .await
            .is_err());
        assert!(destination.is_dir());
        assert_eq!(std::fs::read(sentinel).unwrap(), b"must survive");
    }
}

#[cfg(test)]
mod jlcpcb_cache_tests {
    use super::*;
    use crate::router::ToolRouter;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    fn test_ctx() -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            Arc::new(ToolRouter::new()),
        )
    }

    /// Builds a temp SQLite file with a `components` table matching the
    /// schema the handlers query, seeded with one part.
    fn seed_test_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("jlcpcb.db");
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute(
            "CREATE TABLE components (
                LCSC TEXT, MFR_Part TEXT, Package TEXT, Manufacturer TEXT,
                Library_Type TEXT, Description TEXT, Datasheet TEXT,
                Price REAL, Stock INTEGER, Category TEXT
            )",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO components VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                "C14663",
                "RC0402FR-0710KL",
                "0402",
                "YAGEO",
                "Basic",
                "10k resistor 0402",
                "https://www.lcsc.com/datasheet/C14663.pdf",
                0.01,
                5000,
                "Resistors / Chip Resistor - Surface Mount"
            ],
        )
        .unwrap();
        (dir, db_path)
    }

    #[tokio::test]
    async fn search_jlcpcb_parts_caches_repeated_query() {
        let (_dir, db_path) = seed_test_db();
        let ctx = test_ctx();
        let args = json!({
            "query": "10k",
            "output_path": db_path.to_str().unwrap()
        });

        let first = handle_search_jlcpcb_parts(&args, &ctx).await.unwrap();
        let second = handle_search_jlcpcb_parts(&args, &ctx).await.unwrap();

        let first_body = response_json(&first);
        let second_body = response_json(&second);
        assert_eq!(first_body["cached"], json!(false));
        assert_eq!(second_body["cached"], json!(true));
        assert_eq!(first_body["results"], second_body["results"]);
        assert_eq!(first_body["count"], json!(1));
    }

    #[tokio::test]
    async fn search_jlcpcb_parts_different_query_is_a_cache_miss() {
        let (_dir, db_path) = seed_test_db();
        let ctx = test_ctx();

        let args_a = json!({ "query": "10k", "output_path": db_path.to_str().unwrap() });
        let args_b = json!({ "query": "100nF", "output_path": db_path.to_str().unwrap() });

        handle_search_jlcpcb_parts(&args_a, &ctx).await.unwrap();
        let second = handle_search_jlcpcb_parts(&args_b, &ctx).await.unwrap();

        assert_eq!(response_json(&second)["cached"], json!(false));
    }

    #[tokio::test]
    async fn get_jlcpcb_part_caches_repeated_lookup() {
        let (_dir, db_path) = seed_test_db();
        let ctx = test_ctx();
        let args = json!({
            "lcsc_id": "C14663",
            "output_path": db_path.to_str().unwrap()
        });

        let first = handle_get_jlcpcb_part(&args, &ctx).await.unwrap();
        let second = handle_get_jlcpcb_part(&args, &ctx).await.unwrap();

        assert_eq!(response_json(&first)["cached"], json!(false));
        assert_eq!(response_json(&second)["cached"], json!(true));
        assert_eq!(response_json(&first)["lcsc"], json!("C14663"));
    }

    #[tokio::test]
    async fn suggest_alternatives_caches_repeated_query() {
        let (_dir, db_path) = seed_test_db();
        let ctx = test_ctx();
        let args = json!({
            "value": "10k",
            "footprint": "Resistor_SMD:R_0402",
            "output_path": db_path.to_str().unwrap()
        });

        let first = handle_suggest_alternatives(&args, &ctx).await.unwrap();
        let second = handle_suggest_alternatives(&args, &ctx).await.unwrap();

        assert_eq!(response_json(&first)["cached"], json!(false));
        assert_eq!(response_json(&second)["cached"], json!(true));
    }

    /// Seeds parts whose search words are spread over different columns.
    fn seed_multi_word_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let (dir, db_path) = seed_test_db();
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        for (lcsc, mpn, package, mfr, desc) in [
            (
                "C1001",
                "PH-1x7",
                "2.54mm",
                "BOOMELE",
                "Pin Header 1x7 Through Hole Male",
            ),
            (
                "C1002",
                "PH-1x40",
                "2.54mm",
                "BOOMELE",
                "40P Pin Header Through Hole",
            ),
            (
                "C1003",
                "CAP-50",
                "0603",
                "Samsung",
                "50% duty_cycle capacitor",
            ),
            (
                "C1004",
                "CAP-51",
                "0603",
                "Samsung",
                "50 duty cycle capacitor",
            ),
        ] {
            conn.execute(
                "INSERT INTO components VALUES (?1, ?2, ?3, ?4, 'Extended', ?5, '', 0.1, 10, 'Misc')",
                rusqlite::params![lcsc, mpn, package, mfr, desc],
            )
            .unwrap();
        }
        (dir, db_path)
    }

    async fn search_lcsc_ids(db_path: &std::path::Path, query: &str) -> Vec<String> {
        let ctx = test_ctx();
        let args = json!({ "query": query, "output_path": db_path.to_str().unwrap() });
        let result = handle_search_jlcpcb_parts(&args, &ctx).await.unwrap();
        let mut ids: Vec<String> = response_json(&result)["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["lcsc"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    }

    /// The defect in #432: the whole query was bound as one `LIKE '%query%'`
    /// phrase against Description/MFR_Part, so reordering, trimming or adding
    /// a word that is not in that exact order flipped a hit into zero results.
    #[tokio::test]
    async fn search_jlcpcb_parts_matches_every_token_in_any_order() {
        let (_dir, db_path) = seed_multi_word_db();
        assert_eq!(
            search_lcsc_ids(&db_path, "Pin Header 1x7").await,
            vec!["C1001"]
        );
        assert_eq!(
            search_lcsc_ids(&db_path, "  1x7   header pin ").await,
            vec!["C1001"]
        );
        assert_eq!(
            search_lcsc_ids(&db_path, "through hole pin header").await,
            vec!["C1001", "C1002"]
        );
        assert_eq!(
            search_lcsc_ids(&db_path, "40P Pin Header Through Hole").await,
            vec!["C1002"]
        );
    }

    #[tokio::test]
    async fn search_jlcpcb_parts_tokens_may_span_columns() {
        let (_dir, db_path) = seed_multi_word_db();
        // Package, Manufacturer, LCSC and MFR_Part are all searchable.
        assert_eq!(
            search_lcsc_ids(&db_path, "boomele 2.54mm 1x7").await,
            vec!["C1001"]
        );
        assert_eq!(
            search_lcsc_ids(&db_path, "C1002 header").await,
            vec!["C1002"]
        );
        assert_eq!(
            search_lcsc_ids(&db_path, "PH-1x40 boomele").await,
            vec!["C1002"]
        );
    }

    #[tokio::test]
    async fn search_jlcpcb_parts_absent_token_returns_no_row() {
        let (_dir, db_path) = seed_multi_word_db();
        assert!(search_lcsc_ids(&db_path, "pin header 1x7 nonexistentword")
            .await
            .is_empty());
    }

    /// The filters and LIMIT keep working alongside the tokenised match.
    /// (The query has no ORDER BY, before or after the fix.)
    #[tokio::test]
    async fn search_jlcpcb_parts_preserves_stock_basic_category_and_limit_filters() {
        let (_dir, db_path) = seed_multi_word_db();
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        for (lcsc, lib, desc, stock, cat) in [
            ("C2001", "Basic", "Widget gadget alpha", 10, "Gadgets"),
            ("C2002", "Extended", "Widget gadget beta", 10, "Gadgets"),
            ("C2003", "Basic", "Widget gadget gamma", 0, "Gadgets"),
            ("C2004", "Basic", "Widget gadget delta", 10, "Other"),
        ] {
            conn.execute(
                "INSERT INTO components VALUES (?1, 'MPN', 'PKG', 'MFR', ?2, ?3, '', 0.1, ?4, ?5)",
                rusqlite::params![lcsc, lib, desc, stock, cat],
            )
            .unwrap();
        }
        let ctx = test_ctx();
        let run = |extra: serde_json::Value| {
            let mut args =
                json!({ "query": "gadget widget", "output_path": db_path.to_str().unwrap() });
            for (k, v) in extra.as_object().unwrap() {
                args[k] = v.clone();
            }
            let ctx = &ctx;
            async move {
                let result = handle_search_jlcpcb_parts(&args, ctx).await.unwrap();
                let mut ids: Vec<String> = response_json(&result)["results"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["lcsc"].as_str().unwrap().to_string())
                    .collect();
                ids.sort();
                ids
            }
        };
        // in_stock defaults to true: C2003 (stock 0) is excluded.
        assert_eq!(run(json!({})).await, vec!["C2001", "C2002", "C2004"]);
        assert_eq!(
            run(json!({ "in_stock": false })).await,
            vec!["C2001", "C2002", "C2003", "C2004"]
        );
        assert_eq!(
            run(json!({ "basic_only": true })).await,
            vec!["C2001", "C2004"]
        );
        assert_eq!(
            run(json!({ "category": "Gadgets" })).await,
            vec!["C2001", "C2002"]
        );
        assert_eq!(
            run(json!({ "category": "Gadgets", "basic_only": true, "in_stock": false })).await,
            vec!["C2001", "C2003"]
        );
        assert_eq!(run(json!({ "limit": 2 })).await.len(), 2);
    }

    #[tokio::test]
    async fn search_jlcpcb_parts_like_metacharacters_are_literal() {
        let (_dir, db_path) = seed_multi_word_db();
        assert_eq!(search_lcsc_ids(&db_path, "50%").await, vec!["C1003"]);
        assert_eq!(search_lcsc_ids(&db_path, "duty_cycle").await, vec!["C1003"]);
        assert!(search_lcsc_ids(&db_path, "%").await.len() == 1);
    }

    #[test]
    fn issue34_electrical_units_and_boundaries() {
        for (query, text, matches) in [
            ("10k", "thin film ±1% 10kΩ", true),
            ("1k", "11k 10k 1k5 0.1k 1kV 1kHz", false),
            ("4.7kΩ", "4.7Kohm", true),
            ("100nF", "0.1uF", true),
            ("500nF", ".5uF", true),
            ("5nF", "5µF", false),
            ("0.0V", "-0V", true),
            ("5V", "5VF -5V", false),
            ("5V", "+5V", true),
            ("-5V", "5V, -5V", true),
            ("-5V", "5V", false),
            ("5v", "5V.", true),
            ("1MHz", "1000kHz", true),
            ("2mH", "2MH", false),
            ("16G", "16G", true),
            ("3.0pF", "3pH", false),
            ("1uF", "foo1uFbar", false),
            ("1.2pF", "1.2.3pF", false),
        ] {
            let value = electrical_value(query).unwrap();
            assert_eq!(
                matches_electrical_value(text, &value),
                matches,
                "{query} against {text}"
            );
        }
        for non_value in ["", "0402", "1x7", "50%", ".k", "1.2.3V", "4.7k5"] {
            assert!(electrical_value(non_value).is_none(), "{non_value}");
        }
    }

    #[tokio::test]
    async fn issue34_missing_catalog_and_invalid_numeric_values_are_explicit() {
        let (dir, path) = seed_test_db();
        let missing = dir.path().join("missing.db");
        let ctx = test_ctx();
        let search =
            handle_search_jlcpcb_parts(&json!({"query":"20pF","output_path":missing}), &ctx)
                .await
                .unwrap();
        let lookup = handle_get_jlcpcb_part(&json!({"lcsc_id":"C901","output_path":missing}), &ctx)
            .await
            .unwrap();
        for result in [search, lookup] {
            assert!(result.is_error);
        }
        assert!(!missing.exists());

        rusqlite::Connection::open(&path).unwrap().execute_batch(
            "INSERT INTO components VALUES ('C901', '', '', '', 'Basic', 'bad inventory', '', 1e500, -3, 'Cap');
             INSERT INTO components VALUES ('C902', '', '', '', 'Basic', 'bad inventory', '', -0.5, -1, 'Cap');",
        ).unwrap();
        for id in ["C901", "C902"] {
            let result = handle_get_jlcpcb_part(&json!({"lcsc_id":id,"output_path":path}), &ctx)
                .await
                .unwrap();
            let part = response_json(&result);
            assert_eq!(part["lcsc"], id);
            assert!(part["price"].is_null());
            assert!(part["stock"].is_null());
        }
    }

    #[tokio::test]
    async fn issue34_legacy_stock_and_delimited_cache_keys() {
        let (_dir, path) = seed_test_db();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "PRAGMA user_version = 1;
             INSERT INTO components VALUES ('C901', '', '', '', 'Basic', 'a|b', '', 0, 0, 'c');
             INSERT INTO components VALUES ('C902', '', '', '', 'Basic', 'a', '', 0.1, 2, 'b|c');",
            )
            .unwrap();
        let ctx = test_ctx();
        let first = handle_search_jlcpcb_parts(
            &json!({"query":"a|b","category":"c","output_path":path,"in_stock":false}),
            &ctx,
        )
        .await
        .unwrap();
        let first = response_json(&first);
        assert_eq!(first["results"][0]["lcsc"], "C901");
        assert!(first["results"][0]["stock"].is_null());
        assert!(first["results"][0]["price"].is_null());
        let second = handle_search_jlcpcb_parts(
            &json!({"query":"a","category":"b|c","output_path":path,"in_stock":false}),
            &ctx,
        )
        .await
        .unwrap();
        let second = response_json(&second);
        assert_eq!(second["cached"], false);
        assert_eq!(second["results"][0]["stock"], 2);
        assert_eq!(second["results"][0]["lcsc"], "C902");
        let part = handle_get_jlcpcb_part(&json!({"lcsc_id":"C901","output_path":path}), &ctx)
            .await
            .unwrap();
        assert!(response_json(&part)["stock"].is_null());
    }

    #[tokio::test]
    async fn issue34_values_categories_and_unknown_columns() {
        let (_dir, path) = seed_test_db();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "INSERT INTO components VALUES
              ('C7201', NULL, '0402', NULL, NULL, '220pF ceramic', NULL, NULL, NULL, 'A_B'),
              ('C7202', NULL, '0402', NULL, NULL, '20pF ceramic', NULL, NULL, NULL, 'A_B'),
              ('C7203', NULL, '0402', NULL, NULL, '20pF ceramic', NULL, NULL, 0, 'ACB'),
              ('C7204', NULL, '0402', NULL, NULL, '4.7kΩ resistor', NULL, NULL, NULL, 'Resistors'),
              ('C7205', NULL, '0402', NULL, NULL, '2.2µF ceramic', NULL, NULL, NULL, 'A_B');",
        )
        .unwrap();
        let ctx = test_ctx();
        for (query, id) in [
            ("20pF 0402", "C7202"),
            ("4k7 0402", "C7204"),
            ("2.2uF 0402", "C7205"),
        ] {
            let result = handle_search_jlcpcb_parts(
                &json!({"query":query,"output_path":path,"in_stock":false,"limit":1}),
                &ctx,
            )
            .await
            .unwrap();
            let body = response_json(&result);
            assert_eq!(body["results"][0]["lcsc"], id, "{body}");
            assert!(body["results"][0]["price"].is_null());
            assert!(body["results"][0]["stock"].is_null());
            assert!(body["results"][0]["mpn"].is_null());
        }
        let filtered = handle_search_jlcpcb_parts(
            &json!({"query":"ceramic","output_path":path,"in_stock":false,"category":"A_B"}),
            &ctx,
        )
        .await
        .unwrap();
        let body = response_json(&filtered);
        assert_eq!(body["count"], 3);
        assert_eq!(body["categories"], json!(["A_B"]));
        let part = handle_get_jlcpcb_part(&json!({"lcsc_id":"C7203","output_path":path}), &ctx)
            .await
            .unwrap();
        let part = response_json(&part);
        assert!(part["price"].is_null());
        assert_eq!(part["stock"], 0);
    }

    fn response_json(result: &CallToolResult) -> serde_json::Value {
        match &result.content[0] {
            crate::mcp::protocol::ToolContent::Text { text } => serde_json::from_str(text).unwrap(),
            _ => panic!("expected text content"),
        }
    }

    /// The defect in #255: the local catalog holds exact datasheet URLs, but
    /// get_datasheet_url only ever asked the live LCSC API and returned null.
    /// A catalog hit must answer directly — no network involved.
    #[tokio::test]
    async fn get_datasheet_url_answers_from_the_local_catalog() {
        let (_dir, db_path) = seed_test_db();
        let ctx = test_ctx();

        let by_lcsc = handle_get_datasheet_url(
            &json!({ "lcsc_id": "C14663", "output_path": db_path.to_str().unwrap() }),
            &ctx,
        )
        .await
        .unwrap();
        let body = response_json(&by_lcsc);
        assert_eq!(
            body["datasheet_url"],
            json!("https://www.lcsc.com/datasheet/C14663.pdf")
        );
        assert_eq!(body["source"], json!("local_catalog"));

        let by_mpn = handle_get_datasheet_url(
            &json!({ "mpn": "RC0402FR-0710KL", "output_path": db_path.to_str().unwrap() }),
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(
            response_json(&by_mpn)["datasheet_url"],
            json!("https://www.lcsc.com/datasheet/C14663.pdf")
        );
    }

    /// The catalog projections hid the column too — a caller could not get a
    /// URL from part lookup either.
    #[tokio::test]
    async fn catalog_lookups_carry_the_datasheet_url() {
        let (_dir, db_path) = seed_test_db();
        let ctx = test_ctx();

        let part = handle_get_jlcpcb_part(
            &json!({ "lcsc_id": "C14663", "output_path": db_path.to_str().unwrap() }),
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(
            response_json(&part)["datasheet_url"],
            json!("https://www.lcsc.com/datasheet/C14663.pdf")
        );

        let search = handle_search_jlcpcb_parts(
            &json!({ "query": "10k", "output_path": db_path.to_str().unwrap() }),
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(
            response_json(&search)["results"][0]["datasheet_url"],
            json!("https://www.lcsc.com/datasheet/C14663.pdf")
        );
    }

    #[tokio::test]
    async fn search_jlcpcb_parts_limit_page_is_ordered_by_lcsc() {
        let (_dir, db_path) = seed_multi_word_db();
        let ctx = test_ctx();
        // Insert out of LCSC order so rowid order differs from LCSC order.
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        for lcsc in ["C3003", "C3001", "C3002"] {
            conn.execute(
                "INSERT INTO components VALUES (?1, 'ORD-1', '0805', 'Acme', 'Basic', 'ordercheck part', '', 0.1, 10, 'Misc')",
                rusqlite::params![lcsc],
            )
            .unwrap();
        }
        let args = json!({
            "query": "ordercheck",
            "limit": 2,
            "output_path": db_path.to_str().unwrap()
        });
        let body = response_json(&handle_search_jlcpcb_parts(&args, &ctx).await.unwrap());
        let ids: Vec<&str> = body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["lcsc"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["C3001", "C3002"]);
    }

    #[tokio::test]
    async fn served_tools_call_reports_tokens_and_fields_on_miss_and_cache_hit() {
        let (_dir, db_path) = seed_multi_word_db();
        let handler = crate::mcp::handler::McpHandler::new(ServerConfig {
            kicad_cli: String::new(),
            kicad_binary: String::new(),
            ipc_address: String::new(),
            project_dir: None,
            jlcpcb_db_path: Some(db_path.clone()),
            auto_load_toolsets: true,
            eager_toolsets: true,
        })
        .await
        .expect("handler builds");
        let call = || async {
            let response = handler
                .handle_message(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "search_jlcpcb_parts",
                        "arguments": {
                            "query": "  header   Pin 1x7 ",
                            "limit": 5
                        }
                    }
                }))
                .await
                .expect("response");
            let result = response.result.expect("result");
            serde_json::from_str::<serde_json::Value>(
                result["content"][0]["text"].as_str().expect("text"),
            )
            .expect("json body")
        };
        let fresh = call().await;
        let hit = call().await;
        assert_eq!(fresh["cached"], json!(false));
        assert_eq!(hit["cached"], json!(true));
        for body in [&fresh, &hit] {
            assert_eq!(body["tokens"], json!(["header", "Pin", "1x7"]));
            assert_eq!(
                body["search_fields"],
                json!(["Description", "MFR_Part", "LCSC", "Package", "Manufacturer"])
            );
            assert_eq!(body["query"], json!("  header   Pin 1x7 "));
        }
        assert_eq!(fresh["results"], hit["results"]);
        assert!(fresh["count"].as_u64().unwrap() >= 1);
    }

    #[tokio::test]
    #[ignore = "requires the public LCSC API"]
    async fn live_lcsc_datasheet_url_reports_the_observed_pdf_link() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx();
        ctx.config.jlcpcb_db_path = Some(dir.path().join("absent.db"));
        let result = handle_get_datasheet_url(&json!({"lcsc_id": "C25804"}), &ctx)
            .await
            .unwrap();
        let body = response_json(&result);
        assert_eq!(body["lookup"]["status"], "found", "{body}");
        let url = body["datasheet_url"].as_str().unwrap();
        assert!(url.starts_with("https://datasheet.lcsc.com/"));
        assert!(url.contains(".pdf"));
    }

    #[test]
    fn lcsc_product_envelope_distinguishes_pdf_fallback_missing_and_malformed() {
        let observed: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/lcsc_product_c25804.json"
        ))
        .unwrap();
        let url = observed["result"]["pdfUrl"].as_str().unwrap();
        assert_eq!(
            parse_lcsc_datasheet(&observed, "C25804")
                .unwrap()
                .as_deref(),
            Some(url)
        );

        let success = |result| json!({ "code": 200, "ok": true, "result": result });
        let fallback = success(json!({
            "productCode": "C25804", "pdfUrl": "", "dataManualUrl": url,
        }));
        assert_eq!(
            parse_lcsc_datasheet(&fallback, "C25804")
                .unwrap()
                .as_deref(),
            Some(url)
        );
        for product in [
            json!(null),
            json!({"productCode": "C25804", "pdfUrl": null}),
        ] {
            assert_eq!(
                parse_lcsc_datasheet(&success(product), "C25804").unwrap(),
                None
            );
        }

        for malformed in [
            json!({"code": 200, "ok": true}),
            json!({"code": 500, "ok": false, "result": null}),
            success(json!({})),
            success(json!({"productCode": "C123", "pdfUrl": url})),
            success(json!({"productCode": "C25804", "pdfUrl": 42})),
            success(json!({"productCode": "C25804", "pdfUrl": "/no-host.pdf"})),
            success(
                json!({"productCode": "C25804", "pdfUrl": "https://datasheet.lcsc.com/a\n.pdf"}),
            ),
        ] {
            assert!(
                parse_lcsc_datasheet(&malformed, "C25804").is_err(),
                "{malformed}"
            );
        }
    }

    #[tokio::test]
    async fn lcsc_lookup_distinguishes_a_catalog_miss_from_http_failure() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx();
        ctx.config.jlcpcb_db_path = Some(dir.path().join("absent.db"));
        let args = json!({"lcsc_id": "C99999999"});
        let cases = [
            (
                "200 OK",
                r#"{"code":200,"ok":true,"result":null}"#,
                1,
                "not_found",
            ),
            ("500 Internal Server Error", "", RETRY_MAX_ATTEMPTS, "error"),
        ];
        for (status, payload, attempts, outcome) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/product/detail", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                for _ in 0..attempts {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut socket = BufReader::new(socket);
                    let mut line = String::new();
                    let mut identified = false;
                    loop {
                        line.clear();
                        assert!(socket.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                        identified |= line
                            .to_ascii_lowercase()
                            .starts_with("user-agent: konnect/");
                    }
                    assert!(identified);
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    socket
                        .get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .unwrap();
                }
            });
            let client = lcsc_datasheet_client(5).no_proxy();
            let result = get_datasheet_url_at(&args, &ctx, &endpoint, client)
                .await
                .unwrap();
            let body = response_json(&result);
            assert_eq!(body["datasheet_url"], serde_json::Value::Null);
            assert_eq!(body["lookup"]["source"], "lcsc_api");
            assert_eq!(body["lookup"]["status"], outcome, "{body}");
            if outcome == "error" {
                assert_eq!(body["lookup"]["error"], "LCSC returned HTTP 500");
            } else {
                assert!(body["note"].as_str().unwrap().contains("local catalog"));
                assert!(body["lookup"]["error"].is_null());
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }
    }
}

#[cfg(test)]
mod suggest_alternatives_tests {
    use super::*;
    use crate::tools::ServerConfig;

    /// Real rows of the Konnect-built catalogue (`components` table), copied
    /// verbatim from a `download_jlcpcb_database` run on 2026-10-03. The
    /// README beside it records the source and how the rows were chosen.
    const FIXTURE: &str = include_str!("../../tests/fixtures/jlcpcb/suggest_alternatives.tsv");

    fn fixture_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jlcpcb.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        // The table `build_konnect_jlcpcb_database` creates.
        conn.execute_batch(
            "CREATE TABLE components (
                 LCSC TEXT NOT NULL PRIMARY KEY, MFR_Part TEXT NOT NULL,
                 Package TEXT NOT NULL, Manufacturer TEXT NOT NULL,
                 Library_Type TEXT NOT NULL, Description TEXT NOT NULL,
                 Datasheet TEXT NOT NULL, Price REAL NOT NULL,
                 Stock INTEGER NOT NULL, Category TEXT NOT NULL
             );",
        )
        .unwrap();
        let mut lines = FIXTURE.lines();
        assert_eq!(
            lines.next().unwrap(),
            "LCSC\tMFR_Part\tPackage\tManufacturer\tLibrary_Type\tDescription\tDatasheet\tPrice\tStock\tCategory"
        );
        for line in lines.filter(|line| !line.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            assert_eq!(f.len(), 10, "{line}");
            conn.execute(
                "INSERT INTO components VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    f[0],
                    f[1],
                    f[2],
                    f[3],
                    f[4],
                    f[5],
                    f[6],
                    f[7].parse::<f64>().unwrap(),
                    f[8].parse::<i64>().unwrap(),
                    f[9]
                ],
            )
            .unwrap();
        }
        (dir, path)
    }

    async fn served(db: &Path, arguments: serde_json::Value) -> (bool, serde_json::Value) {
        let handler = crate::mcp::handler::McpHandler::new(ServerConfig {
            kicad_cli: String::new(),
            kicad_binary: String::new(),
            ipc_address: String::new(),
            project_dir: None,
            jlcpcb_db_path: Some(db.to_path_buf()),
            auto_load_toolsets: false,
            eager_toolsets: true,
        })
        .await
        .expect("handler builds");
        let response = handler
            .handle_message(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "suggest_jlcpcb_alternatives", "arguments": arguments }
            }))
            .await
            .expect("tools/call receives a response");
        let result = response.result.expect("result");
        let body = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        (result["isError"] == json!(true), body)
    }

    fn lcsc(body: &serde_json::Value) -> Vec<&str> {
        body["alternatives"]
            .as_array()
            .unwrap_or_else(|| panic!("no alternatives: {body}"))
            .iter()
            .map(|part| part["lcsc"].as_str().unwrap())
            .collect()
    }

    /// #785: real KiCad 10 footprint IDs reach real parts, the value matches
    /// as a whole value, and the Basic part with millions in stock comes
    /// first. On `main` every one of these returned `[]`.
    #[tokio::test]
    async fn standard_kicad_footprints_find_the_value_with_the_basic_part_first() {
        let (_dir, db) = fixture_db();
        for (value, footprint, expected) in [
            (
                "100nF",
                "Capacitor_SMD:C_0402_1005Metric",
                vec!["C1525", "C307331", "C285038", "C359190", "C285045"],
            ),
            (
                "10k",
                "Resistor_SMD:R_0402_1005Metric",
                vec!["C25744", "C22356213", "C174175"],
            ),
            (
                "20pF",
                "Capacitor_SMD:C_0402_1005Metric",
                vec!["C1554", "C107000"],
            ),
            (
                "AMS1117-3.3",
                "Package_TO_SOT_SMD:SOT-223-3_TabPin2",
                vec!["C6186", "C2992570"],
            ),
            (
                "STM32F411CEU6",
                "Package_DFN_QFN:QFN-48-1EP_7x7mm_P0.5mm_EP5.6x5.6mm",
                vec!["C60420"],
            ),
            (
                "LM358",
                "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
                vec!["C7950", "C5252902", "C5423"],
            ),
        ] {
            let (is_error, body) =
                served(&db, json!({ "value": value, "footprint": footprint })).await;
            assert!(!is_error, "{value} / {footprint}: {body}");
            assert_eq!(lcsc(&body), expected, "{value} / {footprint}: {body}");
            assert_eq!(body["count"], expected.len(), "{body}");
        }
    }

    /// The evidence for the first case: which packages were searched, how
    /// the value was matched, the ranking, and what the stock floor removed
    /// (four parts with 8 to 19 in stock, which used to lead the list).
    #[tokio::test]
    async fn the_response_states_the_package_match_ranking_and_exclusions() {
        let (_dir, db) = fixture_db();
        let (_, body) = served(
            &db,
            json!({ "value": "100nF", "footprint": "Capacitor_SMD:C_0402_1005Metric" }),
        )
        .await;
        assert_eq!(body["package_match"]["rule"], "chip_imperial");
        assert_eq!(body["package_match"]["lcsc_packages"], json!(["0402"]));
        assert_eq!(
            body["value_match"]["columns"],
            json!(["Description", "MFR_Part"])
        );
        assert_eq!(
            body["ranking"]["criteria"],
            json!([
                "library_type: Basic, Preferred, Extended",
                "known price before unknown price",
                "price ascending",
                "stock descending",
                "LCSC number"
            ])
        );
        assert_eq!(body["ranking"]["min_stock_count"], 100);
        assert_eq!(body["ranking"]["prefer_basic"], true);
        assert_eq!(body["count"], 5);
        assert_eq!(body["matched_count"], 9);
        assert_eq!(
            body["exclusions"],
            json!({
                "below_min_stock_count": 4,
                "unknown_price_count": 0,
                "above_max_price_count": 0
            })
        );
    }

    /// `10k` used to match `110kΩ` and `510kΩ`, and `0402` used to match the
    /// `0402x4` resistor arrays. Neither is counted as a match now.
    #[tokio::test]
    async fn neighbouring_values_and_array_packages_are_not_matches() {
        let (_dir, db) = fixture_db();
        let (_, body) = served(
            &db,
            json!({
                "value": "10k",
                "footprint": "Resistor_SMD:R_0402_1005Metric",
                "min_stock_count": 0,
                "limit": 50
            }),
        )
        .await;
        assert_eq!(lcsc(&body), ["C25744", "C22356213", "C174175"], "{body}");
        assert_eq!(body["matched_count"], 3, "{body}");
        for part in body["alternatives"].as_array().unwrap() {
            assert_eq!(part["package"], "0402", "{part}");
            assert!(
                part["description"].as_str().unwrap().contains(" 10kΩ "),
                "{part}"
            );
        }
    }

    /// Preferred parts rank between Basic and Extended; turning the
    /// preference off ranks by price.
    #[tokio::test]
    async fn library_type_ranks_before_price_unless_turned_off() {
        let (_dir, db) = fixture_db();
        let args = |prefer_basic: bool| {
            json!({
                "value": "510k",
                "footprint": "Resistor_SMD:R_0402_1005Metric",
                "prefer_basic": prefer_basic
            })
        };
        let (_, preferred) = served(&db, args(true)).await;
        assert_eq!(lcsc(&preferred), ["C11616", "C25564"], "{preferred}");
        // C170418 has 6 in stock and an unknown price; the floor removes it.
        assert_eq!(preferred["exclusions"]["below_min_stock_count"], 1);

        let (_, by_price) = served(&db, args(false)).await;
        assert_eq!(lcsc(&by_price), ["C25564", "C11616"], "{by_price}");
        assert_eq!(by_price["ranking"]["prefer_basic"], false);
        assert_eq!(
            by_price["ranking"]["criteria"][0],
            "known price before unknown price"
        );
    }

    /// #582's stored zero is an unknown price: it sorts after every known
    /// price, and a price limit excludes it rather than admitting it as free.
    #[tokio::test]
    async fn an_unknown_price_never_sorts_as_the_cheapest() {
        let (_dir, db) = fixture_db();
        let (_, body) = served(
            &db,
            json!({ "value": "1.5M", "footprint": "Resistor_SMD:R_0402_1005Metric" }),
        )
        .await;
        assert_eq!(lcsc(&body), ["C22369344", "C138034", "C11812"], "{body}");

        let (_, limited) = served(
            &db,
            json!({
                "value": "1.5M",
                "footprint": "Resistor_SMD:R_0402_1005Metric",
                "max_price_usd": 0.0015
            }),
        )
        .await;
        assert_eq!(lcsc(&limited), ["C22369344"], "{limited}");
        assert_eq!(limited["exclusions"]["unknown_price_count"], 1, "{limited}");
        assert_eq!(
            limited["exclusions"]["above_max_price_count"], 1,
            "{limited}"
        );
    }

    /// With both overrides relaxed, the old cheapest-first order comes back,
    /// so a caller who wants it can still have it.
    #[tokio::test]
    async fn the_stock_floor_and_preference_are_overridable() {
        let (_dir, db) = fixture_db();
        let (_, body) = served(
            &db,
            json!({
                "value": "100nF",
                "footprint": "0402",
                "min_stock_count": 0,
                "prefer_basic": false
            }),
        )
        .await;
        assert_eq!(
            lcsc(&body),
            ["C285038", "C2932181", "C2838746", "C3152530", "C18255880"],
            "{body}"
        );
        assert_eq!(body["package_match"]["rule"], "lcsc_name");
        assert_eq!(body["exclusions"]["below_min_stock_count"], 0);
    }

    /// A library footprint the table does not cover is refused, naming the
    /// argument, instead of returning an empty list that reads as "no
    /// alternatives exist".
    #[tokio::test]
    async fn an_unmapped_footprint_and_an_empty_value_are_refused() {
        let (_dir, db) = fixture_db();
        let (is_error, body) = served(
            &db,
            json!({
                "value": "100nF",
                "footprint": "Connector_PinHeader_2.54mm:PinHeader_1x02_P2.54mm_Vertical"
            }),
        )
        .await;
        assert!(is_error, "{body}");
        assert_eq!(body["error"]["kind"], "invalid_argument");
        assert_eq!(body["error"]["field"], "footprint");

        let (is_error, body) = served(
            &db,
            json!({ "value": "  ", "footprint": "Capacitor_SMD:C_0402_1005Metric" }),
        )
        .await;
        assert!(is_error, "{body}");
        assert_eq!(body["error"]["field"], "value");
    }
}

#[cfg(test)]
mod datasheet_boundary_tests {
    use super::*;

    fn symbol() -> String {
        "(symbol (uuid \"symbol-1\") (unit 1) (property \"Reference\" \"R1\") (property \"LCSC\" \"C25804\") (property \"Datasheet\" \"~\"))".into()
    }

    fn document(symbol: &str) -> String {
        format!("(kicad_sch (uuid \"root\") {symbol})")
    }

    #[test]
    fn enrichment_refuses_missing_and_ambiguous_symbol_identity() {
        assert!(validated_datasheet_symbols("").is_err());
        let good = symbol();
        let targets = validated_datasheet_symbols(&document(&good)).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].reference, "R1");
        let cases = [
            good.replace("(property \"LCSC\" \"C25804\")", "(property \"LCSC\" \"\")"),
            good.replace("(property \"Reference\" \"R1\")", ""),
            good.replace(
                "(property \"Reference\" \"R1\")",
                "(property \"Reference\" \"\")",
            ),
            good.replace("(uuid \"symbol-1\")", ""),
            good.replace("(uuid \"symbol-1\")", "(uuid \" \")"),
            good.replace("(unit 1)", "(unit 0)"),
            good.replace("(unit 1)", "(unit invalid)"),
            good.replace("(unit 1)", "(unit 1) (unit 2)"),
            good.replace(
                "(property \"Reference\" \"R1\")",
                "(property \"Reference\" \"R1\") (property \"Reference\" \"R2\")",
            ),
            good.replace(
                "(property \"LCSC\" \"C25804\")",
                "(property \"LCSC\" \"C25804\") (property \"LCSC\" \"C1\")",
            ),
            good.replace(
                "(property \"Datasheet\" \"~\")",
                "(property \"Datasheet\" \"~\") (property \"Datasheet\" \"url\")",
            ),
        ];
        for source in cases {
            let result = validated_datasheet_symbols(&document(&source));
            assert!(result.is_err(), "accepted {source}");
            assert!(result.unwrap_err().into_result().is_error);
        }
        let default_unit =
            validated_datasheet_symbols(&document(&good.replace("(unit 1)", ""))).unwrap();
        assert_eq!(default_unit[0].unit, 1);
        let without_lcsc = good.replace("(property \"LCSC\" \"C25804\")", "");
        assert!(validated_datasheet_symbols(&document(&without_lcsc))
            .unwrap()
            .is_empty());
        let no_datasheet = good.replace("(property \"Datasheet\" \"~\")", "");
        assert!(
            validated_datasheet_symbols(&document(&no_datasheet)).unwrap()[0]
                .datasheet
                .is_none()
        );
    }

    #[test]
    fn enrichment_rejects_duplicate_uuids_and_reference_units_but_allows_multiple_units() {
        let first = symbol();
        let uuid_collision = first.replace("\"R1\"", "\"R2\"");
        assert!(
            validated_datasheet_symbols(&document(&format!("{first} {uuid_collision}"))).is_err()
        );
        let reference_collision = first.replace("symbol-1", "symbol-2");
        assert!(
            validated_datasheet_symbols(&document(&format!("{first} {reference_collision}")))
                .is_err()
        );
        let second_unit = reference_collision.replace("(unit 1)", "(unit 2)");
        assert_eq!(
            validated_datasheet_symbols(&document(&format!("{first} {second_unit}")))
                .unwrap()
                .len(),
            2
        );
        assert!(validated_datasheet_symbols(&document(&format!(
            "{first} (wire (uuid \"symbol-1\"))"
        )))
        .is_err());
    }

    #[test]
    fn datasheet_readback_requires_the_planned_identity_and_url() {
        let source = document(&symbol());
        let target = validated_datasheet_symbols(&source).unwrap().remove(0);
        let planned = vec![PlannedDatasheetUpdate {
            target,
            datasheet_url: "https://example.test/datasheet.pdf".into(),
        }];
        let committed = source.replace("\"~\"", "\"https://example.test/datasheet.pdf\"");
        assert_eq!(
            observe_datasheet_updates(&committed, &planned).unwrap()[0]["reference"],
            "R1"
        );
        for bad in [
            source,
            committed.replace("symbol-1", "symbol-2"),
            committed.replace("\"R1\"", "\"R2\""),
            committed.replace("(unit 1)", "(unit 2)"),
            committed.replace("C25804", "C1"),
        ] {
            assert!(observe_datasheet_updates(&bad, &planned).is_err());
        }
    }

    #[test]
    fn enrichment_noop_keeps_author_owned_datasheets_and_missing_targets() {
        let source = document(&symbol());
        let urls = HashMap::from([("C25804".into(), "https://example.test/datasheet.pdf".into())]);
        assert!(plan_datasheet_enrichment(&source, &HashMap::new(), false)
            .unwrap()
            .is_none());
        let existing = source.replace("\"~\"", "\"https://author.test/datasheet\"");
        assert!(plan_datasheet_enrichment(&existing, &urls, false)
            .unwrap()
            .is_none());
        let missing = source.replace("(property \"Datasheet\" \"~\")", "");
        assert!(plan_datasheet_enrichment(&missing, &urls, true)
            .unwrap()
            .is_none());
        let equal = source.replace("\"~\"", "\"https://example.test/datasheet.pdf\"");
        assert!(plan_datasheet_enrichment(&equal, &urls, true)
            .unwrap()
            .is_none());
    }

    #[test]
    fn catalog_feed_refuses_invalid_chunk_counts_and_missing_required_schema() {
        for source in [
            "",
            "-1",
            "0",
            "not a number",
            "99999999999999999999999999999",
        ] {
            assert!(parse_jlcpcb_chunk_count(source).is_err());
        }
        assert_eq!(parse_jlcpcb_chunk_count(" 1\n").unwrap(), 1);
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        assert!(validate_upstream_schema(&conn).is_err());
        conn.execute_batch("CREATE TABLE parts (\"LCSC Part\" TEXT);")
            .unwrap();
        let error = validate_upstream_schema(&conn).unwrap_err().to_string();
        assert!(error.contains("Datasheet") && error.contains("Stock"));
    }
}

#[cfg(test)]
mod coverage_local_catalog_boundaries {
    use super::*;
    use crate::tools::pcb_board::board_mock::ctx_talking_to;

    fn body(result: &CallToolResult) -> serde_json::Value {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("text expected")
        };
        serde_json::from_str(text).unwrap()
    }

    #[tokio::test]
    async fn local_catalog_stats_and_existing_download_preserve_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("parts.db");
        let mut ctx = ctx_talking_to(String::new());
        ctx.config.jlcpcb_db_path = Some(database.clone());
        assert_eq!(
            body(&handle_jlcpcb_stats(&json!({}), &ctx).await.unwrap())["exists"],
            false
        );
        {
            let connection = rusqlite::Connection::open(&database).unwrap();
            connection.execute_batch("CREATE TABLE components (LCSC TEXT, MFR_Part TEXT, Datasheet TEXT); INSERT INTO components VALUES ('C1','P1',''),('C2','P2','https://example.test/part.pdf');").unwrap();
        }
        let before = std::fs::read(&database).unwrap();
        let stats = body(&handle_jlcpcb_stats(&json!({}), &ctx).await.unwrap());
        assert_eq!(stats["exists"], true);
        assert_eq!(stats["part_count"], 2);
        let download = handle_download_jlcpcb(&json!({}), &ctx).await.unwrap();
        assert_eq!(body(&download)["status"], "already_exists");
        assert_eq!(std::fs::read(&database).unwrap(), before);
        assert!(datasheet_from_catalog(&json!({}), &ctx, Some("C1"), None)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            datasheet_from_catalog(&json!({}), &ctx, None, Some("P2"))
                .await
                .unwrap(),
            Some("https://example.test/part.pdf".into())
        );
        assert!(
            handle_get_datasheet_url(&json!({}), &ctx)
                .await
                .unwrap()
                .is_error
        );
        assert_eq!(std::fs::read(database).unwrap(), before);
    }

    #[tokio::test]
    async fn datasheet_enrichment_without_placed_lcsc_targets_preserves_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let schematic = dir.path().join("board.kicad_sch");
        let source = "(kicad_sch (version 20250114) (uuid root) (lib_symbols))";
        std::fs::write(&schematic, source).unwrap();
        let result = handle_enrich_datasheets(
            &json!({"schematic":schematic}),
            &ctx_talking_to(String::new()),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{result:?}");
        assert_eq!(body(&result)["updated"], 0);
        assert_eq!(std::fs::read_to_string(schematic).unwrap(), source);
    }
}
