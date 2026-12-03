# KiCad Integration

Konnect uses direct KiCad file editing, KiCad IPC, and `kicad-cli`. The correct
path depends on the operation and whether KiCad currently owns the document.

## Schematic File Editing

Schematic handlers under `crates/konnect-core/src/tools/sch_*.rs` operate on
saved `.kicad_sch` files through `konnect-schematic-editor` and
`konnect-sexp`. These paths work without a running KiCad process and preserve
the embedded library definitions, UUIDs, and instance information needed by
KiCad.

Existing-file writes use the atomic/conflict-aware machinery in
`konnect-sexp/src/writer.rs`. Multi-file changes use
`konnect-sexp/src/transaction.rs`; a source revision change must become a
conflict rather than an overwrite.

## KiCad IPC

`crates/konnect-ipc` sends typed protobuf requests over NNG. The socket comes
from `ipc_address`, then `KICAD_API_SOCKET`, then discovery of KiCad's default
endpoint by `konnect-ipc/src/socket.rs`; KiCad-provided credentials such as
`KICAD_API_TOKEN` are carried in the IPC client request metadata.

Discovery is per-platform because the endpoint is: a Unix socket is a
filesystem entry whose metadata is read and whose owner must be this user,
while NNG's `ipc://` on Windows is a named pipe with no filesystem presence, so
the candidate path is looked up in the pipe namespace instead. Neither branch
opens the endpoint — a stream connect that does not complete NNG's handshake
wedges KiCad's server for every client (#498), and on Windows opening the pipe
would also consume a server instance. Liveness stays the job of the bounded
`Ping` in `client.rs`.

The three board-write gates are:

- `KiCadIpcClient::ensure_board_is_active` in `konnect-ipc/src/client.rs`
  prevents a request naming one board from changing another open board.
- `attempt_ipc_write` in `konnect-core/src/tools/pcb_board.rs` permits a file
  fallback only when IPC is unreachable. A response from KiCad, including a
  rejection, fails closed.
- `refuse_if_board_open_in_kicad` in the same module protects file-only tools
  from edits KiCad would discard on its next save.

Closed-board move, rotate, and flip in `tools/pcb_components.rs` are narrowly
scoped exceptions with explicit geometry checks. They are not a general license
to edit a live board file.

`flip_component` on an *open* board no longer falls into that closed-board
exception: KiCad 10.0.6 added a native `FlipItems` IPC command, so
`handle_flip_component` drives it through `attempt_ipc_write` like the other
live-preferred-with-fallback tools, using the same `FlipItems`-transform KiCad's
own **F** key applies (including the footprint's 3D-model offset/rotation).
Older or unsupported KiCad answers `AS_UNHANDLED`, which is reported as a
structured `unsupported_capability` result rather than falling back to editing
the file — the file fallback only ever fires when no live KiCad holds the named
board at all. The closed-board file-fallback path is unchanged and keeps
refusing any footprint whose 3D model has a non-zero `offset.y`/`rotate.x`/
`rotate.y`, since reproducing KiCad's own 3D-model flip math for that path
remains out of scope (issue #604).

### Editor observation

`konnect-ipc::KiCadIpcClient::observe_editor_state` queries the running KiCad
version and schematic/PCB `GetOpenDocuments` surfaces on the configured
endpoint. `tools/editor_navigation.rs` exposes that typed observation through
the provisional `editor_navigation` toolset while design issue #395 is under
review.

The observation preserves project and `DocumentSpecifier` sheet/board identity
and labels its evidence as live IPC. KiCad 10 has no stable typed query for the
foreground frame, active document, or active schematic sheet, so those fields
remain unavailable; Konnect does not infer active state from open-document
order. The same capability record reports stable typed activation and reveal
as unsupported rather than routing callers through arbitrary `RunAction`
strings.

`KiCadIpcClient::observe_selection` accepts one exact editor/document identity
from that observation, matches it before issuing `GetSelection`, and repeats
the open-document read afterward because KiCad's `SelectionResponse` carries
no response header. Every returned item is dispatched by its full protobuf
type URL and must contain a non-empty KIID; an unknown or malformed selected
item fails the entire observation rather than being dropped. The vendored
schematic protobuf currently decodes line and label selections. Schematic
symbols and other unmodelled types remain explicitly unsupported until KiCad
provides stable typed serialization for them.

Navigation target resolution keeps two evidence channels in the same result
without merging them. `GetOpenDocuments` proves that the exact requested live
project/document/sheet context is still addressable; the saved `.kicad_sch` or
`.kicad_pcb` structure proves object KIID and human-reference identity. Stable
KIID lookup is primary. A reference such as `C10` is accepted only when one
object matches in the exact document and sheet instance; duplicates return
structured candidates, and stale project ownership or symbol-instance paths
fail closed before any editor mutation.

Selection mutation uses KiCad's typed `ClearSelection`, `AddToSelection`, and
`RemoveFromSelection` commands only after every non-clear KIID resolves in the
explicit saved project/document/sheet. The transport response is not treated
as success: Konnect performs a fresh exact-context `GetSelection`, compares the
entire observed set with the expected before/after transition, and returns a
structured `readback_mismatch` if KiCad did not make precisely that change.
Duplicate or empty KIID requests are rejected before IPC.

`resolve_cross_probe_target` maps an exact schematic symbol to its PCB
footprint, or the footprint back to the symbol, from KiCad's saved footprint
symbol-path linkage. It requires the explicit project, both saved documents,
the schematic hierarchy instance, and the source KIID; reference agreement is
checked as an additional consistency guard. Both requested editor documents
must also be proven open through typed `GetOpenDocuments` readback. Missing,
duplicate, malformed, or instance-inconsistent links return a structured
`unresolved_cross_probe_destination` instead of guessing. The operation is
resolve-only: it does not activate an editor or mutate selection, and pin/pad/
net expansion remains unsupported until one stable destination can be proven.

## Schematic-To-Board Sync

`update_pcb_from_schematic` in `tools/pcb_sync.rs` is live-IPC-only. It uses
`tools/cli.rs` to export a netlist from the saved hierarchy, plans against a live
snapshot, requires the current plan revision for apply, performs one IPC commit,
and reads the affected footprint shapes back.

The read-back is a correctness boundary, not merely a diagnostic convenience.
In earlier releases, protobuf `Any` values carrying footprint graphics decoded
as empty pads because unknown proto fields are skipped; KiCad accepted the
mutation. The v0.7 path discriminates the declared type and verifies the board
after commit.

## `kicad-cli`

`crates/konnect-core/src/tools/cli.rs` is the shared subprocess and result parser
for ERC, DRC, exports, and rendering. Callers should use it rather than build
ad-hoc command lines.

The DRC result model preserves design-rule violations, unconnected items, and
schematic parity. `verification.rs`, `pcb_export.rs`, `design_review.rs`, and
`manufacturing.rs` consume that complete result; unavailable categories or a
failed CLI run cannot be treated as a clean board. Parity is opt-in on the
kicad-cli side (`--schematic-parity`), so `run_drc` always requests it; and
because KiCad writes an empty parity array — while stating on stderr that it
failed to fetch the schematic netlist — when the board's project has no root
schematic, `run_drc` reads that statement and reports the category as
unchecked, with a diagnostic naming the root it would have read, rather than
as zero. A non-empty parity array is kept as KiCad's evidence regardless.

Konnect's Freerouting bridge keeps the KiCad and routing responsibilities
separate: `export_specctra_dsn` snapshots the live board and writes a
revision-bound DSN job, `route_specctra_dsn` drives the discovered local JAR
through Freerouting's native headless MCP server, and
`plan_specctra_ses_import` / `apply_specctra_ses` validate and apply the result
through one KiCad undo transaction. Board data stays local, output files are
created without replacement, and the Freerouting child process is bounded and
owned by Konnect. Freerouting can write tracks narrower than the DSN width
rule (0.15 mm against 0.20 mm with Freerouting 2.3.0). Before any live change,
both SES tools compare every SES track and arc with the board minimum track
width saved in the project (`board.design_settings.rules.min_track_width`).
The dry run reports each narrower primitive with its net, layer and width.
The import refuses the session. The candidate's KiCad DRC remains the final
check and reports its findings by rule. kicad-cli reads the rules from the
candidate's own project file. Without one it applies KiCad's defaults
(0.2 mm minimum track width on KiCad 10.0.8), which can differ from the
source project.

On KiCad 10, `export_specctra_dsn` can optionally use the legacy Python
ActionPlugin as a deliberately narrow native-export bridge. The plugin calls
KiCad's own `pcbnew.ExportSpecctraDSN` on the UI thread and returns a
plugin-owned temporary file over an authenticated loopback endpoint. Rust
captures the immutable IPC snapshot, rejects a board revision change, and
checks the native DSN against the captured components, pins, layers, and
net membership. For the supported SES profile it also checks pad geometry
and routing rules, then writes a revision-bound reverse manifest. Native
exports beyond that profile, including boards with custom DRC rules or
unavailable effective routing rules, receive an export receipt with
`ses_importable: false`. For those exports, identity checks include both
component sides and the signal pins. KiCad represents mechanical holes as
keepouts. Konnect's SES planner rejects the receipt. The temporary native DSN
is consumed and deleted.

The `native_bridge_mode` argument defaults to `disable` for deterministic Rust
export. `prefer` tries the enabled native bridge first and falls back to Rust
only when its profile is supported. `require` requires a valid native export.
The Rust exporter uses footprint-relative pad rotations and handles oval
pads as stroked paths and roundrect pads as outward tangent polygons with a
0.5 µm tessellation bound plus at most 1 nm of radius rounding. It refuses
padstacks with per-layer overrides and identifies the affected pad in the error.

Native export is disabled in the plugin settings by default. This bridge is a
KiCad 10 compatibility path, not a substitute for the executable IPC plugin or
the KiCad 11 architecture; strict SES planning and atomic IPC apply never pass
through Python.

## Configuration

The optional `kicad_config_dir` setting is the absolute path to the directory
containing KiCad's global `sym-lib-table`, `fp-lib-table`, and `kicad_common.json`.
Set it when the KiCad instance whose libraries you want to use has a different
configuration directory from the CLI that Konnect runs.

By default, Konnect selects the settings directory using the major and minor
version reported by `kicad-cli --version`. For instance, KiCad 10.99 uses the
`10.99` directory even if an older `10.0` directory exists. The base is
`KICAD_CONFIG_HOME` when set, or the platform KiCad settings base otherwise.
If the CLI version is unavailable, Konnect uses the numerically newest existing
`<major>.<minor>` directory, falling back to `10.0` when there are none.
On Windows, the standard install roots also discover versioned KiCad installs,
including nightlies. Stock-library path discovery considers exported
`KICAD<major>_SYMBOL_DIR`, `KICAD<major>_FOOTPRINT_DIR`, and
`KICAD<major>_3DMODEL_DIR` variables in descending major version order.


Konnect selects the first existing server configuration file in the order below
and loads only that file. It does not merge settings from later locations. Call
`get_installation_info` to see which file configured the running process and
which later files were shadowed.

So a value present only in a lower-priority file has no effect while a
higher-priority file exists.

1. `settings.json` at the root of a recognized KiCad PCM plugin layout. The
   executable's resolved location must be in `bin/` and match the native
   server action in `plugin.json`.
2. `config.toml` in the [Konnect state directory](#konnect-state-directory).
3. When `KONNECT_STATE_DIR` is unset, the previous `konnect/config.toml` under
   `~/.config` on Linux or `%APPDATA%` on Windows. macOS kept the same default.

Konnect ignores configuration files in the project working directory during
automatic discovery. Pass `--config <path>` to select a project configuration
you trust. The KiCad Python ActionPlugin supplies its settings explicitly.

Call **`get_installation_info`** to see which file configured the running
process: its `configuration` block reports `source`
(`explicit_path` | `search_path` | `defaults`), the absolute `selected_path`, the
`search_policy`, and `skipped_existing_paths` — the later files that exist and
were shadowed. The values are captured at startup, so a file created afterwards
is not reported. The server also logs one INFO line naming the selection at
startup, for when no tool call is possible yet.

Note that `load_user_config` is a different plane: it reads a user
design-preferences file (`config.json`), not the server startup configuration
described here, so its path does not answer "which file configured the server".

`--config <path>` loads an explicit file and bypasses the search entirely; the
list above is not consulted, and `get_installation_info` reports
`source: "explicit_path"` with no skipped candidates. Relevant fields include `kicad_cli`,
`kicad_binary`, `ipc_address`, `transport`, `http_address`, `jlcpcb_db_path`,
`log_level`, `auto_load_toolsets`, and `eager_toolsets`. The legacy
`ipc_socket_path` alias is accepted by the serde definition in `config.rs`.

A blank or whitespace-only configured `jlcpcb_db_path` means unset for all
JLCPCB database tools. They use the platform default (`%APPDATA%/konnect/jlcpcb.db`
on Windows, `$HOME/.konnect/jlcpcb.db` elsewhere) unless a nonblank configured
path is supplied. Nonblank configured paths are preserved without trimming;
the download tool's per-call `output_path` takes precedence. This normalization does not rewrite
your settings file or download a database at startup.

## Konnect state directory

An absolute `KONNECT_STATE_DIR` selects the state root for the server and
plugin. If unset, Konnect uses the platform's local data directory.
A relative override disables optional persistent state and explicit operations
that need state return an error. Files are never resolved against the project cwd.

| Platform | Default state root |
| --- | --- |
| Linux | `$XDG_DATA_HOME/konnect` or `~/.local/share/konnect` |
| macOS | `~/Library/Application Support/konnect` |
| Windows | Local AppData Known Folder, typically `%LOCALAPPDATA%\konnect` |

| State | Path within the root |
| --- | --- |
| Startup config and user design preferences | `config.toml`, `config.json` |
| JLCPCB catalog and user templates | `jlcpcb.db`, `templates/` |
| Cooperative document locks and running server records | `locks/`, `run/` |
| Install markers and guidance checks | `.installed-*`, `.guidance-checked-*` |
| Call diagnostics | `logs/calls.jsonl`, `logs/calls.jsonl.1` |
| Native bridge registration | `native-bridge/`, subject to an absolute `KONNECT_BRIDGE_DIR` |
| Python plugin cache and PID | `cache/` with the override or on Windows, `~/.cache/konnect/cache/` otherwise |

A valid state override isolates both reads and writes. The explicit `--config`
option, PCM `settings.json`, and `jlcpcb_db_path` take precedence for their
respective settings. Without a state override, Konnect keeps using existing
legacy preferences, catalogs, templates and markers when no file exists at the
new location. Claude and Codex keep their own home directories for guidance.
Project preferences stay in the project's `.konnect/project.json`.

The standalone and embedded servers rotate their JSONL call log at 5 MiB per
file. Stop older Konnect processes that share the same log path before
upgrading so all writers honor the rotation lock. Oversized historical logs
found at those paths are preserved in sibling
`calls-legacy-*` directories. Add `call_log = false` to server TOML to keep only
in-memory counters and recent calls. Rotating and disabling the log do not
remove existing historical files.

## Plugin, Viewer, And Packaging

`plugin` contains the legacy KiCad 10 Python ActionPlugin for settings/server
control and the optional native Specctra bridge. `plugin.json` declares the
separate executable IPC integration that is the forward path. The standalone viewer in
`crates/schematic-viewer` watches schematic files and renders through
`kicad-cli`; it is built and tested separately from the Rust workspace.

The PCM assembly scripts in `packaging/build-pcm.ps1` and `build-pcm.sh` stage
only metadata, plugin files, icons, and binaries. Repository developer
documentation under `docs/` is intentionally not part of the install zip.

### Schematic Viewer acceptance

The viewer passes each `kicad-cli` export to the browser image decoder and
displays the result as an SVG image. The app CSP permits local scripts and
styles, SVG data images, and Tauri IPC endpoints. Startup and drop requests require a
schematic file with the `.kicad_sch` extension.

On Windows, macOS, and Linux, launch a packaged viewer with a disposable copy
of a hierarchical KiCad project. Check that the root sheet renders, a child
sheet can be selected, and a saved change to the child updates the displayed
image. Switch the theme, pan and zoom, use **Fit** and **Refresh**, and confirm
**Open in KiCAD** opens the project. Record the KiCad and viewer versions with
the result on each OS.

To verify that SVG load handlers stay inert, use a debug build of the viewer.
In its developer console, pass an SVG with a green rectangle and an `onload`
handler that changes the rectangle to red to `setSvg`. The displayed rectangle
must stay green in the light theme. Inspect `#schematic-image` and confirm that
it is an HTML image and that the sheet's SVG elements are absent from the
viewer document. The Rust viewer tests also validate the static CSP and reject
non-schematic startup paths.

### KiCad startup and PCB readiness

Call **launch_kicad_ui** with **project** to start the KiCad Project Manager.
With **wait_ready** enabled, generic project launch waits for IPC. A child
that exits during startup returns **launched: false**, its **exit_status**
when available, and a bounded **stderr_tail**. Konnect reaps the child even
if the caller stops waiting.

Supply an exact **board** path to wait for that PCB in the configured IPC
endpoint. **ipc_ready** describes the endpoint. **requested_open** describes
whether that PCB was observed there. When only **board** is supplied, Konnect
observes the existing endpoint without spawning a project manager. Open the
board in PCB Editor if it is absent, then call **open_project** to confirm the
same path. A timeout reports the most recent observation.
