//! #37: `edit_tracks_and_vias` on a board that KiCad holds, against a double
//! that keeps the board as text. What KiCad itself does is in the ignored test
//! `bulk_track_and_via_edits_are_one_step_in_kicad` (`live_kicad_tools.rs`).

use super::pcb_board::board_mock::{board_document, ctx_talking_to};
use super::pcb_zones::BoardText;
use super::pcb_zones_tests::{assert_kind, board, body, id, kiid, ok, read};
use super::routing_edit::{differences, NewItem, Plan, Shape};
use super::routing_edit_tests::{block, call, edit, list, FIXTURE, ODD_NET};
use super::*;
use crate::test_support::MockIpcServer;
use kiapi::board::types::{Arc as TrackArc, Net, Track, Via};
use kiapi::common::commands as messages;
use kiapi::common::{ApiRequest, ApiResponse, ApiResponseStatus, ApiStatusCode};
use konnect_ipc::builders::{layer_name, pack_any};
use konnect_ipc::gen::kiapi;
use prost::Message;
use prost_types::Any;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const OK: i32 = kiapi::common::types::ItemRequestStatus::IrsOk as i32;

/// The double's own field in every item, which our bindings do not know: the
/// item's block. An item sent back without it loses what it had.
#[derive(Clone, PartialEq, prost::Message)]
struct Unknown {
    #[prost(string, tag = "99")]
    block: String,
}

/// What the double does besides what it is told.
#[derive(Clone, Default)]
struct Habits {
    version: Option<(u32, u32, u32)>,
    /// UUID and net: copper on a pad, which gets this net at every publication.
    on_pads: Vec<(String, &'static str)>,
    /// Replaced in the board when the commit with this number begins.
    edited_by_user: Option<(usize, &'static str, &'static str)>,
    /// Replaced in the board when the commit with this number is published.
    also_changes: Option<(usize, &'static str, &'static str)>,
    drops_empty_groups: bool,
    rejects_updates: bool,
    /// Publishes the commit with this number and sends no status.
    loses_answer: Option<usize>,
    refuses_to_drop: bool,
    /// Sends no text after the first commit.
    sends_no_text: bool,
}

#[derive(Default)]
struct Held {
    text: String,
    staged: Option<String>,
    published: usize,
    /// The commands that change something, one list for each commit.
    commits: Vec<Vec<&'static str>>,
}

struct Live {
    held: Arc<Mutex<Held>>,
    ctx: Arc<ToolContext>,
    _server: MockIpcServer,
}

impl Live {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap()
    }

    fn text(&self) -> String {
        self.held().text.clone()
    }
}

fn message_of(block: &str) -> Any {
    let node = konnect_sexp::parse_sexp(block).unwrap();
    let id = kiid(node.find_str("uuid").unwrap());
    let net = Some(Net {
        code: None,
        name: node.find_str("net").unwrap().to_string(),
    });
    let mut item = match node.head().unwrap() {
        "segment" => pack_any(
            &Track {
                id,
                net,
                ..Default::default()
            },
            "kiapi.board.types.Track",
        ),
        "arc" => pack_any(
            &TrackArc {
                id,
                net,
                ..Default::default()
            },
            "kiapi.board.types.Arc",
        ),
        _ => pack_any(
            &Via {
                id,
                net,
                ..Default::default()
            },
            "kiapi.board.types.Via",
        ),
    };
    let block = block.to_string();
    item.value.extend(Unknown { block }.encode_to_vec());
    item
}

fn mm(at: &Option<kiapi::common::types::Vector2>) -> String {
    let at = at.as_ref().unwrap();
    format!("{} {}", at.x_nm as f64 / 1e6, at.y_nm as f64 / 1e6)
}

/// The UUID of a message and the block it makes.
fn block_of(item: &Any) -> (String, String) {
    let bytes = item.value.as_slice();
    let old = Unknown::decode(bytes).unwrap().block;
    let (id, net, new) = match item.type_url.rsplit('.').next().unwrap() {
        "Track" => {
            let track = Track::decode(bytes).unwrap();
            let new = track.start.is_some().then(|| {
                format!(
                    "(start {})\n\t\t(end {})\n\t\t(width {})\n\t\t(layer \"{}\")",
                    mm(&track.start),
                    mm(&track.end),
                    track.width.unwrap().value_nm as f64 / 1e6,
                    layer_name(track.layer.try_into().unwrap()).unwrap()
                )
            });
            (track.id, track.net, new.map(|body| ("segment", body)))
        }
        "Arc" => {
            let arc = TrackArc::decode(bytes).unwrap();
            (arc.id, arc.net, None)
        }
        _ => {
            let via = Via::decode(bytes).unwrap();
            let new = via.pad_stack.as_ref().map(|stack| {
                let size = stack.copper_layers[0].size.unwrap().x_nm as f64 / 1e6;
                let drill = stack.drill.unwrap().diameter.unwrap().x_nm as f64 / 1e6;
                format!(
                    "(at {})\n\t\t(size {size})\n\t\t(drill {drill})\n\t\t\
                     (layers \"F.Cu\" \"B.Cu\")",
                    mm(&via.position)
                )
            });
            (via.id, via.net, new.map(|body| ("via", body)))
        }
    };
    let id = id.unwrap().value;
    let net = konnect_sexp::quoted(&net.unwrap().name);
    let block = match new {
        Some((head, body)) => {
            format!("\t({head}\n\t\t{body}\n\t\t(net {net})\n\t\t(uuid \"{id}\")\n\t)\n")
        }
        None if old.is_empty() => {
            format!("\t(segment\n\t\t(net {net})\n\t\t(uuid \"{id}\")\n\t)\n")
        }
        None => with_net(&old, &net),
    };
    (id, block)
}

fn with_net(block: &str, net: &str) -> String {
    let start = block.find("\t\t(net ").unwrap();
    let end = start + block[start..].find('\n').unwrap();
    format!("{}\t\t(net {net}){}", &block[..start], &block[end..])
}

/// `text` with `item` at its end. KiCad writes items in its own order too.
fn append(text: &str, item: &str) -> String {
    let end = text.rfind(')').unwrap();
    format!("{}{item}{}", &text[..end], &text[end..])
}

fn without_item(text: &str, uuid: &str, drops_empty_groups: bool) -> String {
    let text = text.replacen(&block(text, uuid), "", 1);
    let text = text
        .replace(&format!("\"{uuid}\" "), "")
        .replace(&format!("(members \"{uuid}\")"), "(members)");
    match text.find("(members)") {
        Some(_) if drops_empty_groups => {
            let group = format!(
                "\t(group \"solo\"\n\t\t(uuid \"{}\")\n\t\t(members)\n\t)\n",
                id(31)
            );
            assert!(text.contains(&group), "{text}");
            text.replace(&group, "")
        }
        _ => text,
    }
}

fn item_status(code: messages::ItemStatusCode) -> Option<messages::ItemStatus> {
    Some(messages::ItemStatus {
        code: code as i32,
        error_message: "mock".to_string(),
    })
}

impl Held {
    fn change(&mut self, command: &'static str, edit: impl FnOnce(String) -> String) {
        self.commits.last_mut().unwrap().push(command);
        let staged = self.staged.take().expect("inside a commit");
        self.staged = Some(edit(staged));
    }

    fn publish(&mut self, habits: &Habits) {
        self.published += 1;
        let mut text = self.staged.take().expect("inside a commit");
        for (uuid, net) in &habits.on_pads {
            if text.contains(&format!("\t\t(uuid \"{uuid}\")")) {
                let old = block(&text, uuid);
                let new = with_net(&old, &konnect_sexp::quoted(net));
                text = text.replacen(&old, &new, 1);
            }
        }
        if let Some((commit, from, to)) = habits.also_changes {
            if commit == self.published {
                assert!(text.contains(from));
                text = text.replacen(from, to, 1);
            }
        }
        self.text = text;
    }

    /// The answer, or `None` for an item request that is refused.
    fn answer(&mut self, command: &Any, habits: &Habits) -> Option<Any> {
        let bytes = command.value.as_slice();
        match command.type_url.rsplit('.').next().unwrap() {
            "GetVersion" => {
                let (major, minor, patch) = habits.version.unwrap_or((10, 0, 8));
                let version = Some(kiapi::common::types::KiCadVersion {
                    major,
                    minor,
                    patch,
                    full_version: format!("{major}.{minor}.{patch}-mock"),
                });
                Some(pack_any(
                    &messages::GetVersionResponse { version },
                    "kiapi.common.commands.GetVersionResponse",
                ))
            }
            "BeginCommit" => {
                self.commits.push(Vec::new());
                if let Some((commit, from, to)) = habits.edited_by_user {
                    if commit == self.commits.len() {
                        assert!(self.text.contains(from));
                        self.text = self.text.replacen(from, to, 1);
                    }
                }
                self.staged = Some(self.text.clone());
                Some(pack_any(
                    &messages::BeginCommitResponse { id: kiid("c") },
                    "kiapi.common.commands.BeginCommitResponse",
                ))
            }
            "EndCommit" => {
                let action = messages::EndCommit::decode(bytes).unwrap().action;
                if action == messages::CommitAction::CmaCommit as i32 {
                    self.publish(habits);
                } else {
                    self.staged = None;
                }
                Some(pack_any(
                    &messages::EndCommitResponse {},
                    "kiapi.common.commands.EndCommitResponse",
                ))
            }
            "GetItems" => {
                let nodes = self.text.split_inclusive("\n\t)\n");
                let items = nodes
                    .filter(|block| {
                        ["\t(segment\n", "\t(arc\n", "\t(via\n"]
                            .iter()
                            .any(|head| block.starts_with(head))
                    })
                    .map(message_of)
                    .collect();
                let response = messages::GetItemsResponse {
                    header: None,
                    status: OK,
                    items,
                };
                Some(pack_any(
                    &response,
                    "kiapi.common.commands.GetItemsResponse",
                ))
            }
            "DeleteItems" => {
                let request = messages::DeleteItems::decode(bytes).unwrap();
                self.change("delete", |text| {
                    request.item_ids.iter().fold(text, |text, id| {
                        without_item(&text, &id.value, habits.drops_empty_groups)
                    })
                });
                let response = messages::DeleteItemsResponse {
                    header: None,
                    status: OK,
                    deleted_items: Vec::new(),
                };
                Some(pack_any(
                    &response,
                    "kiapi.common.commands.DeleteItemsResponse",
                ))
            }
            "UpdateItems" => {
                let request = messages::UpdateItems::decode(bytes).unwrap();
                let code = if habits.rejects_updates {
                    messages::ItemStatusCode::IscInvalidData
                } else {
                    messages::ItemStatusCode::IscOk
                };
                let result = messages::ItemUpdateResult {
                    status: item_status(code),
                    item: None,
                };
                let updated_items = vec![result; request.items.len()];
                self.change("update", |text| {
                    request.items.iter().fold(text, |text, item| {
                        let (uuid, new) = block_of(item);
                        text.replacen(&block(&text, &uuid), &new, 1)
                    })
                });
                let response = messages::UpdateItemsResponse {
                    header: None,
                    status: OK,
                    updated_items,
                };
                Some(pack_any(
                    &response,
                    "kiapi.common.commands.UpdateItemsResponse",
                ))
            }
            "CreateItems" => {
                let request = messages::CreateItems::decode(bytes).unwrap();
                let result = messages::ItemCreationResult {
                    status: item_status(messages::ItemStatusCode::IscOk),
                    item: None,
                };
                let created_items = vec![result; request.items.len()];
                self.change("create", |text| {
                    request
                        .items
                        .iter()
                        .fold(text, |text, item| append(&text, &block_of(item).1))
                });
                let response = messages::CreateItemsResponse {
                    header: None,
                    status: OK,
                    created_items,
                };
                Some(pack_any(
                    &response,
                    "kiapi.common.commands.CreateItemsResponse",
                ))
            }
            other => panic!("unexpected {other}"),
        }
    }
}

/// A KiCad that holds `path` open with `text` as its unsaved state.
fn live(path: &Path, text: &str, habits: Habits) -> Live {
    let document = board_document(&path.to_string_lossy());
    let held = Arc::new(Mutex::new(Held {
        text: text.to_string(),
        ..Held::default()
    }));
    let board = held.clone();
    let server = MockIpcServer::spawn("routing", move |request: ApiRequest| {
        let command = request.message.expect("a command");
        let mut held = board.lock().unwrap();
        let name = command.type_url.rsplit('.').next().unwrap().to_string();
        let message = match name.as_str() {
            "GetOpenDocuments" => Some(pack_any(
                &messages::GetOpenDocumentsResponse {
                    documents: vec![document.clone()],
                },
                "kiapi.common.commands.GetOpenDocumentsResponse",
            )),
            "SaveDocumentToString" if habits.sends_no_text && held.published > 0 => None,
            "SaveDocumentToString" => Some(pack_any(
                &messages::SavedDocumentResponse {
                    document: Some(document.clone()),
                    contents: held.text.clone(),
                },
                "kiapi.common.commands.SavedDocumentResponse",
            )),
            _ => held.answer(&command, &habits),
        };
        let status = if name == "EndCommit" && habits.refuses_to_drop {
            ApiStatusCode::AsBadRequest
        } else {
            ApiStatusCode::AsOk
        };
        let lost = name == "EndCommit" && habits.loses_answer == Some(held.published);
        ApiResponse {
            status: (!lost).then(|| ApiResponseStatus {
                status: status as i32,
                error_message: String::new(),
            }),
            header: None,
            message,
        }
    });
    Live {
        held,
        ctx: Arc::new(ctx_talking_to(server.address().to_string())),
        _server: server,
    }
}

/// Every operation at once: a grouped and a free item go, three kinds of item
/// change their net.
fn everything() -> Value {
    json!({
        "add_tracks": [{ "net_name": ODD_NET, "layer": "In1.Cu", "width": 0.3, "x1": 105, "y1": 130, "x2": 110.5, "y2": 130 }],
        "add_vias": [{ "net_name": "VCC", "x": 105, "y": 130, "pad_size": 0.6, "drill": 0.3 }],
        "delete": [id(6), id(11), id(12)],
        "set_net": [{ "net_name": "VCC", "uuids": [id(14), id(5), id(7)] }]
    })
}

fn message(result: &CallToolResult) -> String {
    body(result)["message"].as_str().unwrap().to_string()
}

/// Compare as the tool does: KiCad orders the items itself.
fn other_than(before: &str, after: &str) -> Vec<String> {
    let before = BoardText::read_live(before).unwrap();
    let after = BoardText::read_live(after).unwrap();
    differences(&before, &after, &Plan::default()).all()
}

#[tokio::test]
async fn a_live_edit_is_one_commit_and_the_file_is_left_alone() {
    // The track is only on the board that KiCad holds.
    let unsaved = FIXTURE.replace("(end 155 125)", "(end 156 125)");
    for drops_empty_groups in [false, true] {
        let (_dir, path) = board(FIXTURE);
        let habits = Habits {
            drops_empty_groups,
            ..Habits::default()
        };
        let live = live(&path, &unsaved, habits);
        let listed = list(&path, json!({}), &live.ctx).await;
        assert_eq!(listed["source"], "ipc");
        assert!(listed["routing_revision"]
            .as_str()
            .unwrap()
            .starts_with("live:"));

        let result = ok(edit(&path, everything(), &live.ctx).await);
        assert_eq!(result["source"], "ipc");
        assert_eq!(result["deleted_count"], 3);
        assert_eq!(result["net_changed_count"], 3);
        assert_eq!(result["removed_from_groups"].as_array().unwrap().len(), 2);
        assert!(result.get("warning").is_none(), "{result}");
        assert_eq!(live.held().commits, [["delete", "update", "create"]]);

        let text = live.text();
        for n in [14, 5, 7] {
            let was = block(&unsaved, &id(n));
            assert_eq!(block(&text, &id(n)), with_net(&was, "\"VCC\""));
        }
        let track = result["added_tracks"][0]["uuid"].as_str().unwrap();
        assert!(block(&text, track).contains("(net \"A\\\"(net \\\\é\")"));
        let listed = list(&path, json!({}), &live.ctx).await;
        assert_eq!(listed["routing_revision"], result["routing_revision"]);
        assert_eq!(listed["matched"], 14);
        assert_eq!(read(&path), FIXTURE);
    }
}

#[tokio::test]
async fn nothing_to_do_sends_nothing() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, Habits::default());
    let args = json!({
        "add_vias": [{ "net_name": "SIG", "x": 120, "y": 120, "pad_size": 0.8, "drill": 0.4 }],
        "set_net": [{ "net_name": "GND", "uuids": [id(1)] }]
    });
    let result = ok(edit(&path, args, &live.ctx).await);
    assert_eq!(result["changed"], false);
    assert_eq!(result["added_vias"][0]["already_present"], true);
    assert!(live.held().commits.is_empty());
}

#[tokio::test]
async fn refusals_come_before_a_commit() {
    let delete = json!({ "delete": [id(1)] });
    let old = Habits {
        version: Some((10, 0, 7)),
        ..Habits::default()
    };
    for (habits, args, kind) in [
        (
            Habits::default(),
            json!({ "delete": [id(13)] }),
            "plan_blocked",
        ),
        (
            Habits::default(),
            json!({ "delete": [id(99)] }),
            "stale_target",
        ),
        (old, delete.clone(), "unsupported_capability"),
    ] {
        let (_dir, path) = board(FIXTURE);
        let live = live(&path, FIXTURE, habits);
        let result = edit(&path, args, &live.ctx).await;
        assert_kind(&result, kind);
        assert!(message(&result).contains("Nothing was changed"));
        assert!(live.held().commits.is_empty());
        assert_eq!(read(&path), FIXTURE);
    }

    // A revision of the saved file is not one of the live board.
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, Habits::default());
    let saved = list(&path, json!({ "board_source": "saved" }), &live.ctx).await;
    let mut args = delete;
    args["expected_routing_revision"] = saved["routing_revision"].clone();
    let result = call("edit_tracks_and_vias", &path, args, &live.ctx).await;
    assert_kind(&result, "stale_target");
    assert!(message(&result).contains("board_source='live'"));
}

#[tokio::test]
async fn a_board_that_changes_before_the_commit_is_stale() {
    // Not a track, so the revision alone would not show it.
    let habits = Habits {
        edited_by_user: Some((1, "(at 130 110)", "(at 131 110)")),
        ..Habits::default()
    };
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, habits);
    let result = edit(&path, everything(), &live.ctx).await;
    assert_kind(&result, "stale_target");
    let held = live.held();
    assert_eq!(held.commits, [Vec::<&str>::new()]);
    assert_eq!((held.published, held.staged.is_some()), (0, false));
}

#[tokio::test]
async fn a_stale_commit_that_cannot_be_dropped_is_uncertain() {
    let habits = Habits {
        edited_by_user: Some((1, "(at 130 110)", "(at 131 110)")),
        refuses_to_drop: true,
        ..Habits::default()
    };
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, habits);
    let result = edit(&path, everything(), &live.ctx).await;
    assert_kind(&result, "mutation_outcome_uncertain");
}

#[tokio::test]
async fn an_edit_kicad_rejects_is_dropped() {
    let habits = Habits {
        rejects_updates: true,
        ..Habits::default()
    };
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, habits);
    let result = edit(&path, everything(), &live.ctx).await;
    assert!(result.is_error);
    let text = body(&result).to_string();
    assert!(text.contains("was not modified"), "{text}");
    assert_eq!(live.held().published, 0);
    assert_eq!(live.text(), FIXTURE);
    assert_eq!(read(&path), FIXTURE);
}

/// Segment 1 and a new track are on the pad of P1, which has the net GND.
fn against_the_pad(delete: Value) -> Value {
    json!({
        "delete": delete,
        "add_vias": [{ "net_name": "SIG", "x": 105, "y": 130, "pad_size": 0.6, "drill": 0.3 }],
        "set_net": [{ "net_name": "VCC", "uuids": [id(1), id(2)] }]
    })
}

fn on_pad() -> Habits {
    Habits {
        on_pads: vec![(id(1), "GND")],
        ..Habits::default()
    }
}

#[tokio::test]
async fn a_net_that_kicad_puts_back_reverses_the_whole_edit() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, on_pad());
    let result = edit(&path, against_the_pad(json!([id(4), id(7)])), &live.ctx).await;
    assert_kind(&result, "plan_blocked");
    let reasons = body(&result)["error"]["reasons"].clone();
    assert_eq!(reasons.as_array().unwrap().len(), 1, "{reasons}");
    assert!(reasons[0].as_str().unwrap().contains(&id(1)), "{reasons}");
    let message = message(&result);
    assert!(message.contains("published and then reversed"), "{message}");
    assert!(!message.contains("Nothing was changed"), "{message}");
    assert_eq!(live.held().commits, [["delete", "update", "create"]; 2]);
    assert_eq!(other_than(FIXTURE, &live.text()), Vec::<String>::new());
    let now = list(&path, json!({}), &live.ctx).await;
    assert_eq!(now["matched"], 15);
    assert_eq!(read(&path), FIXTURE);
}

#[tokio::test]
async fn an_edit_that_deletes_a_group_member_is_not_reversed() {
    let (_dir, path) = board(FIXTURE);
    let live = live(&path, FIXTURE, on_pad());
    let result = edit(&path, against_the_pad(json!([id(11)])), &live.ctx).await;
    assert_kind(&result, "mutation_outcome_uncertain");
    let message = message(&result);
    assert!(message.contains(&id(1)), "{message}");
    assert!(message.contains("was in a group"), "{message}");
    assert!(message.contains("New items have these UUIDs"), "{message}");
    assert_eq!(live.held().commits.len(), 1, "no second commit");
}

#[tokio::test]
async fn what_cannot_be_proved_after_the_commit_is_uncertain() {
    let moved = (1, "(at 130 110)", "(at 131 110)");
    for (habits, commits) in [
        // The user's own edit, or something else that KiCad did.
        (
            Habits {
                also_changes: Some(moved),
                ..Habits::default()
            },
            1,
        ),
        (
            Habits {
                also_changes: Some(moved),
                ..on_pad()
            },
            1,
        ),
        (
            Habits {
                sends_no_text: true,
                ..Habits::default()
            },
            1,
        ),
        (
            Habits {
                loses_answer: Some(1),
                ..Habits::default()
            },
            1,
        ),
        // The reversal goes wrong.
        (
            Habits {
                also_changes: Some((2, "(at 130 110)", "(at 131 110)")),
                ..on_pad()
            },
            2,
        ),
        (
            Habits {
                edited_by_user: Some((2, "(at 130 110)", "(at 131 110)")),
                ..on_pad()
            },
            2,
        ),
        (
            Habits {
                loses_answer: Some(2),
                ..on_pad()
            },
            2,
        ),
    ] {
        let (_dir, path) = board(FIXTURE);
        let user_edits = habits.edited_by_user.is_some();
        let live = live(&path, FIXTURE, habits);
        let result = edit(&path, against_the_pad(json!([id(4)])), &live.ctx).await;
        assert_kind(&result, "mutation_outcome_uncertain");
        let message = message(&result);
        assert!(message.contains("may have changed"), "{message}");
        assert!(message.contains("undo history"), "{message}");
        assert!(message.contains("New items have these UUIDs"), "{message}");
        assert_eq!(live.held().commits.len(), commits, "{message}");
        if user_edits {
            assert!(live.held().commits[1].is_empty(), "nothing is reversed");
        }
        assert_eq!(read(&path), FIXTURE);
    }
}

#[test]
fn every_other_change_of_the_board_counts() {
    let group = format!("\"{}\" ", id(11));
    let doubled = append(FIXTURE, &block(FIXTURE, &id(1)));
    let without = FIXTURE.replacen(&block(FIXTURE, &id(1)), "", 1);
    for changed in [
        FIXTURE.replacen("(width 0.25)", "(width 0.2)", 1),
        FIXTURE.replacen("(net \"GND\")\n\t\t(uuid", "(net \"SIG\")\n\t\t(uuid", 1),
        FIXTURE.replacen("(at 130 110)", "(at 131 110)", 1),
        FIXTURE.replacen("(thickness 1.6)", "(thickness 1)", 1),
        FIXTURE.replacen(&group, "", 1),
        FIXTURE.replacen("(free yes)", "", 1),
        doubled,
        without,
    ] {
        assert_ne!(changed, FIXTURE);
        assert!(!other_than(FIXTURE, &changed).is_empty());
    }
    let refilled = FIXTURE.replace("(xy 118 110)", "(xy 118 111)");
    assert_ne!(refilled, FIXTURE);
    assert!(other_than(FIXTURE, &refilled).is_empty());
}

#[test]
fn a_plan_that_was_not_carried_out_counts() {
    let before = BoardText::read_live(FIXTURE).unwrap();
    let found = |plan: &Plan, after: &str| {
        let after = BoardText::read_live(after).unwrap();
        let found = differences(&before, &after, plan);
        (found.nets.len(), found.other.len())
    };
    let mut deletes = Plan::default();
    deletes.deletes.insert(id(1));
    assert_eq!(found(&deletes, FIXTURE), (0, 1));
    let gone = FIXTURE.replacen(&block(FIXTURE, &id(1)), "", 1);
    assert_eq!(found(&deletes, &gone), (0, 0));

    let mut moves = Plan::default();
    moves.nets.insert(id(1), "VCC".to_string());
    assert_eq!(found(&moves, FIXTURE), (1, 0));
    let was = block(FIXTURE, &id(1));
    let now = with_net(&was, "\"VCC\"");
    assert_eq!(found(&moves, &FIXTURE.replacen(&was, &now, 1)), (0, 0));
    let wider = now.replace("(width 0.25)", "(width 0.3)");
    assert_eq!(found(&moves, &FIXTURE.replacen(&was, &wider, 1)), (0, 1));

    let mut adds = Plan::default();
    let item = NewItem {
        net: "VCC".to_string(),
        shape: Shape::Via {
            at: (1_000_000, 2_000_000),
            size: 600_000,
            drill: 300_000,
        },
    };
    adds.adds.push((id(99), item));
    assert_eq!(found(&adds, FIXTURE), (0, 1));
    let via = |size: &str, net: &str| {
        let uuid = id(99);
        let via = format!(
            "\t(via\n\t\t(at 1 2)\n\t\t(size {size})\n\t\t(drill 0.3)\n\t\t\
             (layers \"F.Cu\" \"B.Cu\")\n\t\t(net \"{net}\")\n\t\t(uuid \"{uuid}\")\n\t)\n"
        );
        append(FIXTURE, &via)
    };
    assert_eq!(found(&adds, &via("0.6", "VCC")), (0, 0));
    assert_eq!(found(&adds, &via("0.6", "GND")), (1, 0));
    assert_eq!(found(&adds, &via("0.7", "VCC")), (0, 1));
    // Somebody locked it, so a reversal must not delete it.
    let locked = via("0.6", "GND").replace("(at 1 2)", "(at 1 2)\n\t\t(locked yes)");
    assert_eq!(found(&adds, &locked), (0, 1));
}
