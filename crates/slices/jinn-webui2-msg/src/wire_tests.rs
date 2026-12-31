//! The wire contract's tests: every variant of both enums round-trips
//! through JSON with its `type` tag, and every entry kind survives the
//! trip inside a snapshot.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unreachable,
    reason = "test assertions need expect, an index into the decoded JSON is itself the claim that the field is there, and a let-else on a known variant is unreachable by construction"
)]

use jinn_core_types::chat_entry::ChatEntryKind;
use jinn_core_types::{
    ChatEntry, ChatEntryId, ContextOverride, PinPosition, ReasoningItem, SessionId,
    ToolResultStatus,
};
use jinn_slices::PhaseView;
use rstest::rstest;

use crate::payload::{
    AppletRowBody, AppletRowsBody, ContextUsageBody, CwdBody, CwdCheckBody, CwdVerdict,
    DashMcpRowBody, DashMcpRowsBody, DashPinRowBody, DashPinRowsBody, DashTaskPhaseBody,
    DashTaskRowBody, DashTasksBody, DeltaField, DetailSortBody, DetailViewBody, EntryDeltaBody,
    EntryEnvelope, EntryUpsertBody, ErrorBody, ImageUploadBody, LifecycleOptionBody,
    MarketDetailBody, MarketDirBody, MarketEndpointBody, MarketMixBody, MarketRowBody,
    MarketRowsBody, MarketSortBody, MarketStaleBody, MarketViewBody, McpBadgeBody, McpRowBody,
    McpRowsBody, ModelBody, ModelRowBody, ModelRowsBody, NewSessionOptionsBody, PersonaRowBody,
    PersonaRowsBody, PhaseBody, PickerRowBody, PickerRowsBody, PromptTemplateBody,
    PromptTemplatesBody, PushInfoBody, PushKeysBody, PushSubscriptionBody, SessionMetaBody,
    SessionRowBody, SessionRowOrigin, SessionStatsBody, SessionsBody, SkillRowBody, SkillRowsBody,
    TextRunBody, ThemeBody, TitleBody, ToolRowBody, ToolRowsBody, TranscriptTailBody,
    TreeStatsBody,
};
use crate::{
    ClientMsg, ProfileRowBody, ProfileRowsBody, ServerMsg, WEBUI2_PROTOCOL_VERSION, wire_entry,
};
use jinn_tools_msg::TaskStatus;

fn roundtrip(msg: &ClientMsg) -> ClientMsg {
    let json = serde_json::to_string(msg).expect("client msg serializes");
    serde_json::from_str(&json).expect("client msg deserializes")
}

fn roundtrip_server(msg: &ServerMsg) -> ServerMsg {
    let json = serde_json::to_string(msg).expect("server msg serializes");
    serde_json::from_str(&json).expect("server msg deserializes")
}

/// Serializes a message to its JSON value — how round-trips of
/// entry-carrying messages are compared, since `ChatEntry` has no
/// `PartialEq` and the wire form is the observable behavior.
fn json_of(msg: &ServerMsg) -> serde_json::Value {
    serde_json::to_value(msg).expect("server msg serializes")
}

fn json_of_client(msg: &ClientMsg) -> serde_json::Value {
    serde_json::to_value(msg).expect("client msg serializes")
}

fn row(title: &str) -> SessionRowBody {
    SessionRowBody {
        session_id: SessionId::new(),
        title: title.to_owned(),
        is_active: false,
        is_busy: false,
        is_tearing_down: false,
        in_library: false,
        last_settled_at: None,
        parent_session: None,
        origin: SessionRowOrigin::User,
        depth: 0,
        read_only: false,
    }
}

/// Builds one stored-session picker row: a child row, its title split into
/// a matched and a plain run, so a round trip proves the tree depth, the
/// timestamp, and the split all survive.
fn picker_row(title: &str) -> PickerRowBody {
    PickerRowBody {
        session_id: SessionId::new(),
        title: title.to_owned(),
        state: jinn_session_store_msg::SessionState::Archived,
        parent_id: Some(SessionId::new()),
        project: Some("jinn".to_owned()),
        depth: 1,
        updated_at: jiff::Timestamp::UNIX_EPOCH,
        title_runs: vec![
            TextRunBody {
                text: "jinn".to_owned(),
                matched: true,
            },
            TextRunBody {
                text: title.strip_prefix("jinn").unwrap_or_default().to_owned(),
                matched: false,
            },
        ],
    }
}

/// Builds one skills-modal row: one matched run and one plain run in
/// each field, so a round trip proves the split survives.
fn skill_row(name: &str) -> SkillRowBody {
    SkillRowBody {
        name: name.to_owned(),
        description: "does a thing".to_owned(),
        enabled: true,
        loaded: false,
        is_project: true,
        name_runs: matched_name_runs(name),
        description_runs: plain_runs("does a thing"),
    }
}

/// A name's runs: `matched` highlighted, the rest plain.
fn matched_name_runs(name: &str) -> Vec<TextRunBody> {
    vec![
        TextRunBody {
            text: "web".to_owned(),
            matched: true,
        },
        TextRunBody {
            text: name.strip_prefix("web").unwrap_or(name).to_owned(),
            matched: false,
        },
    ]
}

/// One whole-text plain run.
fn plain_runs(text: &str) -> Vec<TextRunBody> {
    vec![TextRunBody {
        text: text.to_owned(),
        matched: false,
    }]
}

/// Builds one tools-modal row with a matched name run.
fn tool_row(name: &str) -> ToolRowBody {
    ToolRowBody {
        name: name.to_owned(),
        description: "does a thing".to_owned(),
        enabled: true,
        name_runs: matched_name_runs(name),
        description_runs: plain_runs("does a thing"),
    }
}

/// Builds one MCP-servers row with a matched name run and a running badge.
fn mcp_row(name: &str) -> McpRowBody {
    McpRowBody {
        name: name.to_owned(),
        description: "jinn lua serve x.lua".to_owned(),
        enabled: true,
        badge: McpBadgeBody::Running,
        name_runs: matched_name_runs(name),
        description_runs: plain_runs("jinn lua serve x.lua"),
    }
}

/// Builds one persona row with a matched name run.
fn persona_row(name: &str) -> PersonaRowBody {
    PersonaRowBody {
        name: name.to_owned(),
        description: "does a thing".to_owned(),
        is_active: true,
        name_runs: matched_name_runs(name),
        description_runs: plain_runs("does a thing"),
    }
}

/// Builds one profile row: the name split into matched and plain runs.
fn profile_row(name: &str, is_active: bool) -> ProfileRowBody {
    ProfileRowBody {
        name: name.to_owned(),
        is_active,
        name_runs: matched_name_runs(name),
    }
}

/// Builds one applets row: the title as one plain run, linked when `href`
/// is `Some` and disabled when `None`.
fn applet_row(id: &str, title: &str, href: Option<&str>) -> AppletRowBody {
    AppletRowBody {
        id: id.to_owned(),
        title: title.to_owned(),
        title_runs: plain_runs(title),
        href: href.map(str::to_owned),
    }
}

/// Builds one entry of every `ChatEntryKind` variant, in the enum's order.
/// One market view, as a request and a frame echo carry it.
fn market_view() -> MarketViewBody {
    MarketViewBody {
        filter: "claude".to_owned(),
        sort: MarketSortBody::Eci,
        dir: MarketDirBody::Desc,
        mix: MarketMixBody::Usage,
    }
}

/// One market row with every string column filled.
fn market_row() -> MarketRowBody {
    MarketRowBody {
        id: "openrouter/anthropic/claude-sonnet-4.5".to_owned(),
        author: "anthropic".to_owned(),
        slug: "claude-sonnet-4.5".to_owned(),
        variant: None,
        name_runs: vec![TextRunBody {
            text: "anthropic/claude-sonnet-4.5".to_owned(),
            matched: false,
        }],
        variant_runs: Vec::new(),
        proj: "$0.5100".to_owned(),
        in_m: "$3.0000/M".to_owned(),
        out_m: "$15.0000/M".to_owned(),
        cache_m: "$0.3000/M".to_owned(),
        eci: "58.3".to_owned(),
        vals: "-".to_owned(),
        is_active: true,
    }
}

/// One endpoint row, the auto-route sentinel.
fn market_endpoint() -> MarketEndpointBody {
    MarketEndpointBody {
        tag: None,
        name: "Default".to_owned(),
        proj: "$0.5100".to_owned(),
        in_m: "$3.0000/M".to_owned(),
        out_m: "$15.0000/M".to_owned(),
        cache_m: "$0.3000/M".to_owned(),
        latency: "-".to_owned(),
        throughput: "-".to_owned(),
        uptime: "-".to_owned(),
        is_default: true,
    }
}

fn every_kind() -> Vec<EntryEnvelope> {
    let compaction = ChatEntryKind::Compaction {
        summary: "summary".to_owned(),
        tokens_before: 100,
        tokens_after: 10,
        entries_compacted: 5,
        model_used: "m".to_owned(),
    };
    let intersession = ChatEntryKind::Intersession {
        source_session: SessionId::new(),
        source_name: Some("src".to_owned()),
        target_session: SessionId::new(),
        text: "hello".to_owned(),
    };
    let literal = |kind: ChatEntryKind| ChatEntry {
        id: ChatEntryId::new(),
        timing: jinn_core_types::entry_timing::EntryTiming::instant_now(),
        kind,
        pin_position: None,
        context_override: ContextOverride::default(),
        context_history: Vec::new(),
        token_count: None,
        model_used: None,
        model_requested: None,
    };
    [
        ChatEntry::user("hi"),
        ChatEntry::system("sys"),
        ChatEntry::error("err"),
        ChatEntry::assistant("answer"),
        ChatEntry::actor("bot", "report"),
        ChatEntry::thinking("hmm"),
        ChatEntry::tool_call("c1", "bash", "{}"),
        ChatEntry::tool_result("c1", "bash", "out", ToolResultStatus::Success),
        ChatEntry::transient("note"),
        literal(compaction),
        ChatEntry::annotation(Vec::new()),
        ChatEntry::rule_interrupt("rule", "body"),
        literal(intersession),
        ChatEntry::continuation("Continue session x.", 7),
    ]
    .iter()
    .map(EntryEnvelope::new)
    .collect()
}

#[rstest]
#[test]
fn client_hello_with_cursor_round_trips() {
    // Given a hello naming the newest entry the page holds.
    let id = ChatEntryId::new();
    let msg = ClientMsg::Hello {
        last_entry_id: Some(id),
        revision: None,
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_hello_without_cursor_round_trips() {
    // Given a hello from a fresh page.
    let msg = ClientMsg::Hello {
        last_entry_id: None,
        revision: None,
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the cursor is still absent.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_hello_without_cursor_carries_an_explicit_null_tag() {
    // Given a hello from a fresh page.
    let msg = ClientMsg::Hello {
        last_entry_id: None,
        revision: None,
    };

    // When serialized.
    let json = serde_json::to_value(&msg).expect("serializes");

    // Then the tag is `hello` and the cursor is an explicit null.
    assert_eq!(json.get("type"), Some(&serde_json::json!("hello")));
    assert_eq!(json.get("last_entry_id"), Some(&serde_json::Value::Null));
}

#[rstest]
#[test]
fn client_send_round_trips() {
    // Given a send.
    let msg = ClientMsg::Send {
        text: "hello".to_owned(),
        images: Vec::new(),
        clips: vec![],
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the text is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_queue_round_trips() {
    // Given a queue.
    let msg = ClientMsg::Queue {
        text: "later".to_owned(),
        images: Vec::new(),
        clips: vec![],
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_cancel_round_trips() {
    // Given a cancel.
    let msg = ClientMsg::Cancel;

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_activate_session_round_trips() {
    // Given an activate.
    let msg = ClientMsg::ActivateSession {
        session_id: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_switch_model_round_trips() {
    // Given a model switch.
    let msg = ClientMsg::SwitchModel {
        provider_id: "ollama/llama3".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the row id is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_rename_round_trips() {
    // Given a rename.
    let msg = ClientMsg::Rename {
        title: "new name".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_picker_rows_round_trips() {
    // Given a picker-rows request.
    let msg = ClientMsg::PickerRows {
        filter: "jinn".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the filter is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_model_rows_round_trips() {
    // Given a model-rows request.
    let msg = ClientMsg::ModelRows {
        filter: "llama".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the filter is unchanged.
    assert_eq!(back, msg);
}

#[rstest::rstest]
#[test]
fn client_market_open_round_trips() {
    // Given a market-open request with every view field set.
    let msg = ClientMsg::MarketOpen {
        view: market_view(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the view is unchanged.
    assert_eq!(back, msg);
}

#[rstest::rstest]
#[test]
fn client_market_use_round_trips_with_a_tag() {
    // Given a market-use request pinning an endpoint.
    let msg = ClientMsg::MarketUse {
        model_id: "openrouter/a/b".to_owned(),
        tag: Some("azure/us-east".to_owned()),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the tag survives.
    assert_eq!(back, msg);
}

#[rstest::rstest]
#[test]
fn client_market_use_round_trips_without_a_tag() {
    // Given a market-use request clearing the pin (auto-route).
    let msg = ClientMsg::MarketUse {
        model_id: "openrouter/a/b".to_owned(),
        tag: None,
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the absent tag stays absent.
    assert_eq!(back, msg);
}

#[rstest::rstest]
#[test]
fn server_market_rows_round_trips() {
    // Given a market-rows frame carrying a row.
    let msg = ServerMsg::MarketRows(MarketRowsBody {
        session_id: SessionId::new(),
        view: market_view(),
        rows: vec![market_row()],
        total: 1,
        loading: false,
        updated: Some("3h ago".to_owned()),
        mix_label: "tree 1.2M·94%·9k".to_owned(),
        active_id: Some("openrouter/anthropic/claude-sonnet-4.5".to_owned()),
        mix_degraded: false,
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the frame is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest::rstest]
#[test]
fn server_market_detail_round_trips() {
    // Given a market-detail frame with the sentinel and one endpoint.
    let msg = ServerMsg::MarketDetail(MarketDetailBody {
        session_id: SessionId::new(),
        model_id: "openrouter/anthropic/claude-sonnet-4.5".to_owned(),
        view: DetailViewBody::default(),
        context_length: Some(200_000),
        is_free: false,
        has_overrides: true,
        endpoints: vec![
            market_endpoint(),
            MarketEndpointBody {
                tag: Some("azure/us-east".to_owned()),
                name: "Azure (azure/us-east)".to_owned(),
                proj: "$0.6120".to_owned(),
                in_m: "$3.6000/M".to_owned(),
                out_m: "$18.0000/M".to_owned(),
                cache_m: "$0.3600/M".to_owned(),
                latency: "1159ms".to_owned(),
                throughput: "38 tok/s".to_owned(),
                uptime: "99.2%".to_owned(),
                is_default: false,
            },
        ],
        loading: false,
        pinned_tag: Some("azure/us-east".to_owned()),
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the frame is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest::rstest]
#[test]
fn client_market_detail_round_trips_with_a_detail_sort() {
    // Given a detail request under a non-default sort: uptime descending.
    let msg = ClientMsg::MarketDetail {
        model_id: "openrouter/anthropic/claude-sonnet-4.5".to_owned(),
        view: DetailViewBody {
            sort: DetailSortBody::Up,
            dir: MarketDirBody::Desc,
        },
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the request is unchanged, sort and direction included.
    assert_eq!(back, msg);
}

#[rstest::rstest]
#[test]
fn server_market_stale_round_trips() {
    // Given a stale frame.
    let msg = ServerMsg::MarketStale(MarketStaleBody {
        message: "models fetch failed".to_owned(),
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the message is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_session_meta_round_trips() {
    // Given a session header with every field set.
    let session = SessionId::new();
    let msg = ServerMsg::SessionMeta(Box::new(SessionMetaBody {
        protocol: WEBUI2_PROTOCOL_VERSION,
        session_id: Some(session.clone()),
        phase: PhaseBody {
            session_id: session,
            phase: PhaseView::Streaming,
            queue_len: 0,
        },
        model_label: "ollama/llama3".to_owned(),
        input_modalities: Vec::new(),
        title: "title".to_owned(),
        persona: "coding-assistant".to_owned(),
        context_label: "12.0%/200k".to_owned(),
        profile_name: "review".to_owned(),
        revision: 7,
        theme: "dark".to_owned(),
        prompt_templates: Vec::new(),
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_transcript_tail_round_trips() {
    // Given a transcript tail with two entries for one session.
    let session = SessionId::new();
    let msg = ServerMsg::TranscriptTail(Box::new(TranscriptTailBody {
        session_id: session,
        entries_before: 0,
        entries: [ChatEntry::user("hi"), ChatEntry::assistant("yo")]
            .iter()
            .map(EntryEnvelope::new)
            .collect(),
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_session_meta_without_active_session_round_trips() {
    // Given a session header for an instance with no active session.
    let session = SessionId::new();
    let msg = ServerMsg::SessionMeta(Box::new(SessionMetaBody {
        protocol: WEBUI2_PROTOCOL_VERSION,
        session_id: None,
        phase: PhaseBody {
            session_id: session,
            phase: PhaseView::Idle,
            queue_len: 0,
        },
        model_label: String::new(),
        input_modalities: Vec::new(),
        title: String::new(),
        persona: String::new(),
        context_label: String::new(),
        profile_name: "review".to_owned(),
        revision: 0,
        theme: String::new(),
        prompt_templates: Vec::new(),
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the absent session is still absent.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_entry_upsert_round_trips() {
    // Given an upsert of a tool result.
    let msg = ServerMsg::EntryUpsert(Box::new(EntryUpsertBody {
        session_id: SessionId::new(),
        index: 7,
        entry: EntryEnvelope::new(&ChatEntry::tool_result(
            "c1",
            "bash",
            "out",
            ToolResultStatus::Pending,
        )),
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the position and the entry are unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_entry_delta_round_trips() {
    // Given a delta for a tool call's arguments, from the fourth byte.
    let msg = ServerMsg::EntryDelta(EntryDeltaBody {
        session_id: SessionId::new(),
        entry_id: ChatEntryId::new(),
        field: DeltaField::Args,
        offset_bytes: 4,
        chunk: "{\"cmd\":".to_owned(),
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn an_entry_delta_names_its_offset_on_the_wire() {
    // Given a delta carrying text from its fourth byte.
    let msg = ServerMsg::EntryDelta(EntryDeltaBody {
        session_id: SessionId::new(),
        entry_id: ChatEntryId::new(),
        field: DeltaField::Text,
        offset_bytes: 4,
        chunk: " is".to_owned(),
    });

    // When it is serialized for the page.
    let json = json_of(&msg);

    // Then the offset is under the one key the page reads it by. The
    // client's type is mirrored by hand from this struct, so the key is the
    // contract: a round trip would still pass under another name, and the
    // page would read `undefined` and apply every chunk at offset zero.
    assert_eq!(json["offset_bytes"], 4);
}

#[rstest]
#[test]
fn server_phase_round_trips() {
    // Given a phase change to cancelling.
    let session = SessionId::new();
    let msg = ServerMsg::Phase(PhaseBody {
        session_id: session,
        phase: PhaseView::Cancelling,
        queue_len: 0,
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_sessions_round_trips() {
    // Given a session list.
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: vec![row("one"), row("two")],
        hydrating: false,
        library: vec![row("kept")],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the rows are unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_sessions_carries_a_rows_settle_time() {
    // Given a session list whose row settled at a known time.
    let settled = "2026-11-26T10:00:00Z".parse().expect("a valid timestamp");
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: vec![SessionRowBody {
            last_settled_at: Some(settled),
            ..row("one")
        }],
        hydrating: false,
        library: vec![],
    });

    // When it is serialized.
    let json = json_of(&msg);

    // Then the row's settle time rides as that RFC 3339 string.
    assert_eq!(json["rows"][0]["last_settled_at"], "2026-11-26T10:00:00Z");
}

#[rstest]
#[test]
fn server_sessions_carries_an_unsettle_rows_time_as_null() {
    // Given a session list whose row never settled.
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: vec![row("one")],
        hydrating: false,
        library: vec![],
    });

    // When it is serialized.
    let json = json_of(&msg);

    // Then the field is JSON null, not an absent key.
    assert_eq!(json["rows"][0]["last_settled_at"], serde_json::Value::Null);
}

#[rstest]
#[test]
fn server_sessions_carries_a_rows_parent_origin_and_depth() {
    // Given a subagent row one level under its parent.
    let parent = SessionId::new();
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: vec![SessionRowBody {
            parent_session: Some(parent.clone()),
            origin: SessionRowOrigin::Subagent,
            depth: 1,
            ..row("child")
        }],
        hydrating: false,
        library: vec![],
    });

    // When it is serialized.
    let json = json_of(&msg);

    // Then the row names its parent, its kind, and its depth.
    assert_eq!(json["rows"][0]["parent_session"], parent.to_string());
    // And the kind is the core origin's own snake_case spelling.
    assert_eq!(json["rows"][0]["origin"], "subagent");
    // And the depth is the tree's.
    assert_eq!(json["rows"][0]["depth"], 1);
}

#[rstest]
#[test]
fn server_sessions_without_the_tree_fields_still_reads() {
    // Given a session list frame from before the row carried a parent, a
    // kind, or a depth — exactly the fields it used to have, and no more.
    let frame = format!(
        r#"{{"type":"sessions","hydrating":false,"library":[],"rows":[{{"session_id":"{}","title":"one","is_active":false,"is_busy":false,"in_library":false,"last_settled_at":null}}]}}"#,
        SessionId::new()
    );

    // When it is read.
    let back: ServerMsg = serde_json::from_str(&frame).expect("an old frame still reads");

    // Then the row lands with every tree field at its default.
    let ServerMsg::Sessions(body) = &back else {
        unreachable!("the frame's own tag names a sessions message");
    };
    assert_eq!(
        (
            body.rows[0].parent_session.clone(),
            body.rows[0].origin,
            body.rows[0].depth
        ),
        (None, SessionRowOrigin::User, 0)
    );
}

#[rstest]
#[case(SessionRowOrigin::User, "user")]
#[case(SessionRowOrigin::Fork, "fork")]
#[case(SessionRowOrigin::Subagent, "subagent")]
#[case(SessionRowOrigin::Bot, "bot")]
#[case(SessionRowOrigin::Automated, "automated")]
fn row_origin_reads_and_writes_the_core_origins_spelling(
    #[case] origin: SessionRowOrigin,
    #[case] wire: &str,
) {
    // Given a row of one kind, and the core origin's own spelling of it.
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: vec![SessionRowBody {
            origin,
            ..row("one")
        }],
        hydrating: false,
        library: vec![],
    });
    let same_spelling = format!(
        r#"{{"type":"sessions","hydrating":false,"library":[],"rows":[{{"session_id":"{}","title":"one","is_active":false,"is_busy":false,"in_library":false,"last_settled_at":null,"origin":"{wire}"}}]}}"#,
        SessionId::new()
    );

    // When it is written, and the spelling is read back.
    let written = json_of(&msg)["rows"][0]["origin"].clone();
    let read: ServerMsg = serde_json::from_str(&same_spelling).expect("the spelling reads");

    // Then the twin writes that spelling and reads it, so the two cannot disagree.
    assert_eq!(written, wire);
    assert!(matches!(
        read,
        ServerMsg::Sessions(body) if body.rows[0].origin == origin
    ));
}

#[rstest]
#[test]
fn server_model_round_trips() {
    // Given a model change.
    let msg = ServerMsg::Model(ModelBody {
        session_id: SessionId::new(),
        label: "openai/gpt".to_owned(),
        input_modalities: vec!["text".to_owned(), "image".to_owned()],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the label and the input list are unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
    let ServerMsg::Model(body) = back else {
        unreachable!("the frame's own tag names a model message");
    };
    assert_eq!(body.input_modalities, ["text", "image"]);
}

#[rstest]
#[test]
fn server_title_round_trips() {
    // Given a title change.
    let msg = ServerMsg::Title(TitleBody {
        session_id: SessionId::new(),
        title: "renamed".to_owned(),
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the title is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_context_usage_round_trips_with_its_fields_flattened() {
    // Given a status-bar push carrying a persona and a formatted figure.
    let msg = ServerMsg::ContextUsage(ContextUsageBody {
        session_id: SessionId::new(),
        persona: "reviewer".to_owned(),
        label: "50.0%/200k".to_owned(),
        profile_name: "review".to_owned(),
    });

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("context usage serializes");
    let back = roundtrip_server(&msg);

    // Then the frame is the tag with its four fields beside it, and the
    // figure is the server's own string — nothing for the page to derive.
    assert_eq!(
        json,
        serde_json::json!({
            "type": "context_usage",
            "session_id": json_of(&back)["session_id"],
            "persona": "reviewer",
            "label": "50.0%/200k",
            "profile_name": "review",
        })
    );
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_picker_rows_round_trips() {
    // Given picker rows answering a filter.
    let msg = ServerMsg::PickerRows(PickerRowsBody {
        filter: "ji".to_owned(),
        rows: vec![picker_row("jinn work")],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_model_rows_round_trips() {
    // Given model rows answering a filter — the model split into a matched
    // and a plain run, the provider wholly plain.
    let msg = ServerMsg::ModelRows(ModelRowsBody {
        session_id: SessionId::new(),
        filter: "ll".to_owned(),
        rows: vec![ModelRowBody {
            provider_id: "ollama/llama3".to_owned(),
            model: "llama3".to_owned(),
            provider_name: "ollama".to_owned(),
            is_available: true,
            is_active: true,
            model_runs: vec![
                TextRunBody {
                    text: "ll".to_owned(),
                    matched: true,
                },
                TextRunBody {
                    text: "ama3".to_owned(),
                    matched: false,
                },
            ],
            provider_runs: vec![TextRunBody {
                text: "ollama".to_owned(),
                matched: false,
            }],
        }],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn client_skill_rows_round_trips() {
    // Given a skills-rows request carrying a filter.
    let msg = ClientMsg::SkillRows {
        filter: "we".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_toggle_skill_round_trips() {
    // Given a toggle naming one skill.
    let msg = ClientMsg::ToggleSkill {
        skill: "web-coder".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_load_skill_round_trips() {
    // Given a load naming one skill.
    let msg = ClientMsg::LoadSkill {
        skill: "web-coder".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn server_skill_rows_round_trips() {
    // Given skill rows answering a filter, with their matched runs.
    let msg = ServerMsg::SkillRows(SkillRowsBody {
        session_id: SessionId::new(),
        filter: "we".to_owned(),
        rows: vec![skill_row("web-coder")],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn prompt_templates_round_trips_with_its_session_and_templates() {
    // Given a session's two templates, each with a name and a description.
    let session = SessionId::new();
    let msg = ServerMsg::PromptTemplates(PromptTemplatesBody {
        session_id: session.clone(),
        templates: vec![
            PromptTemplateBody {
                name: "task".to_owned(),
                description: "Turn a goal into a task.".to_owned(),
            },
            PromptTemplateBody {
                name: "gap-analysis".to_owned(),
                description: "Check for gaps.".to_owned(),
            },
        ],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the session and both templates survive.
    let ServerMsg::PromptTemplates(body) = back else {
        unreachable!("a prompt-templates frame expected");
    };
    assert_eq!(body.session_id, session);
    let names: Vec<_> = body.templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["task", "gap-analysis"]);
}

#[rstest]
#[test]
fn session_meta_carries_prompt_templates() {
    // Given a session header whose session has one template.
    let msg = ServerMsg::SessionMeta(Box::new(SessionMetaBody {
        protocol: WEBUI2_PROTOCOL_VERSION,
        session_id: Some(SessionId::new()),
        phase: PhaseBody {
            session_id: SessionId::new(),
            phase: PhaseView::Idle,
            queue_len: 0,
        },
        model_label: String::new(),
        input_modalities: Vec::new(),
        title: String::new(),
        revision: 0,
        theme: String::new(),
        persona: String::new(),
        context_label: String::new(),
        profile_name: "review".to_owned(),
        prompt_templates: vec![PromptTemplateBody {
            name: "plan".to_owned(),
            description: "Discuss and plan software implementation.".to_owned(),
        }],
    }));

    // When serialized to its wire form.
    let json = json_of(&msg);

    // Then the template rides the header with its name and description.
    let templates = json["prompt_templates"]
        .as_array()
        .expect("templates are an array on the wire");
    assert_eq!(templates[0]["name"], "plan");
    assert_eq!(
        templates[0]["description"],
        "Discuss and plan software implementation."
    );
}

#[rstest]
#[test]
fn client_tool_rows_round_trips() {
    // Given a tools-rows request carrying a filter.
    let msg = ClientMsg::ToolRows {
        filter: "ge".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_toggle_tool_round_trips() {
    // Given a toggle naming one tool.
    let msg = ClientMsg::ToggleTool {
        tool: "get_time".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_mcp_rows_round_trips() {
    // Given an MCP-rows request carrying a filter.
    let msg = ClientMsg::McpRows {
        filter: "ec".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_toggle_mcp_round_trips() {
    // Given a toggle naming one server.
    let msg = ClientMsg::ToggleMcp {
        server: "e2e-echo".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_persona_rows_round_trips() {
    // Given a persona-rows request carrying a filter.
    let msg = ClientMsg::PersonaRows {
        filter: "br".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn client_switch_persona_round_trips() {
    // Given a switch naming one persona.
    let msg = ClientMsg::SwitchPersona {
        persona: "brainstorm".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(json_of_client(&back), json_of_client(&msg));
}

#[rstest]
#[test]
fn server_tool_rows_round_trips() {
    // Given tool rows answering a filter, with their matched runs.
    let msg = ServerMsg::ToolRows(ToolRowsBody {
        session_id: SessionId::new(),
        filter: "ge".to_owned(),
        rows: vec![tool_row("get_time")],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_mcp_rows_round_trips() {
    // Given MCP rows answering a filter, with their matched runs and badge.
    let msg = ServerMsg::McpRows(McpRowsBody {
        session_id: SessionId::new(),
        filter: "ec".to_owned(),
        rows: vec![mcp_row("e2e-echo")],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_persona_rows_round_trips() {
    // Given persona rows answering a filter, with their matched runs.
    let msg = ServerMsg::PersonaRows(PersonaRowsBody {
        session_id: SessionId::new(),
        filter: "br".to_owned(),
        rows: vec![persona_row("brainstorm")],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_profile_rows_round_trips() {
    // Given the profile picker's rows answering a filter: one active, one not.
    let msg = ServerMsg::ProfileRows(ProfileRowsBody {
        filter: "re".to_owned(),
        rows: vec![profile_row("review", true), profile_row("refactor", false)],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_profile_rows_carry_no_session() {
    // Given the profile picker's rows.
    let msg = ServerMsg::ProfileRows(ProfileRowsBody {
        filter: String::new(),
        rows: vec![profile_row("review", false)],
    });

    // When serialized.
    let json = json_of(&msg);

    // Then the frame names no session: saved profiles are the instance's,
    // not one session's.
    assert_eq!(json.get("session_id"), None);
}

#[rstest]
#[test]
fn client_profile_messages_round_trip() {
    // Given each of the picker's four requests.
    let messages = [
        ClientMsg::ProfileRows {
            filter: "re".to_owned(),
        },
        ClientMsg::LoadProfile {
            name: "review".to_owned(),
        },
        ClientMsg::SaveProfile {
            name: "review".to_owned(),
        },
        ClientMsg::DeleteProfile {
            name: "review".to_owned(),
        },
    ];

    // When each round-trips.
    // Then each is unchanged, under its own wire name.
    let names = [
        "profile_rows",
        "load_profile",
        "save_profile",
        "delete_profile",
    ];
    for (message, name) in messages.iter().zip(names) {
        assert_eq!(crate::client::tag_of(message), name);
        assert_eq!(json_of_client(&roundtrip(message)), json_of_client(message));
    }
}

#[rstest]
#[test]
fn client_applet_rows_round_trips() {
    // Given a rows ask under a filter.
    let msg = ClientMsg::AppletRows {
        filter: "qui".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn server_applet_rows_round_trips() {
    // Given serving rows answering a filter: one linked, one disabled.
    let msg = ServerMsg::AppletRows(AppletRowsBody {
        filter: String::new(),
        serving: true,
        origin: "http://127.0.0.1:41234".to_owned(),
        rows: vec![
            applet_row("quiz", "Quiz", Some("http://127.0.0.1:41234/applets/quiz/")),
            applet_row("escape", "Escape", None),
        ],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged — the linked row keeps its href, the disabled
    // row keeps its explicit null, and no session rides on the frame.
    assert_eq!(json_of(&back), json_of(&msg));
    let json = json_of(&back);
    assert!(json.get("session_id").is_none(), "{json}");
}

#[rstest]
#[test]
fn mcp_badge_serializes_as_its_lowercase_word() {
    // Given one row carrying each badge state.
    let badges = [
        McpBadgeBody::Off,
        McpBadgeBody::Starting,
        McpBadgeBody::Running,
        McpBadgeBody::Dead,
    ];

    // When each is serialized on its own.
    let words = badges
        .iter()
        .map(|badge| serde_json::to_value(badge).expect("badge serializes"))
        .collect::<Vec<_>>();

    // Then each is the lowercase word the page renders.
    assert_eq!(
        words,
        [
            serde_json::json!("off"),
            serde_json::json!("starting"),
            serde_json::json!("running"),
            serde_json::json!("dead"),
        ]
    );
}

#[rstest]
#[test]
fn server_error_round_trips() {
    // Given a refusal.
    let msg = ServerMsg::Error(ErrorBody {
        message: "session is busy".to_owned(),
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the message is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_ping_round_trips_as_a_bare_tag() {
    // Given a heartbeat.
    let msg = ServerMsg::Ping;

    // When it is serialized.
    let json = serde_json::to_value(&msg).expect("ping serializes");

    // Then it is the type tag alone, and reads back unchanged.
    assert_eq!(json, serde_json::json!({ "type": "ping" }));
    assert_eq!(json_of(&roundtrip_server(&msg)), json_of(&msg));
}

#[rstest]
#[test]
fn server_current_round_trips_as_a_bare_tag() {
    // Given the answer to a `hello` that missed nothing.
    let msg = ServerMsg::Current;

    // When it is serialized.
    let json = serde_json::to_value(&msg).expect("current serializes");

    // Then it is the type tag alone, and reads back unchanged.
    assert_eq!(json, serde_json::json!({ "type": "current" }));
    assert_eq!(json_of(&roundtrip_server(&msg)), json_of(&msg));
}

#[rstest]
#[test]
fn server_variant_carries_its_snake_case_tag() {
    // Given one message of every server variant.
    let session = SessionId::new();
    let phase = PhaseBody {
        session_id: session.clone(),
        phase: PhaseView::Idle,
        queue_len: 0,
    };
    let messages = [
        (
            ServerMsg::SessionMeta(Box::new(SessionMetaBody {
                protocol: WEBUI2_PROTOCOL_VERSION,
                session_id: None,
                phase: phase.clone(),
                model_label: String::new(),
                input_modalities: Vec::new(),
                title: String::new(),
                persona: String::new(),
                context_label: String::new(),
                profile_name: "review".to_owned(),
                revision: 0,
                theme: String::new(),
                prompt_templates: Vec::new(),
            })),
            "session_meta",
        ),
        (
            ServerMsg::TranscriptTail(Box::new(TranscriptTailBody {
                session_id: SessionId::new(),
                entries_before: 0,
                entries: Vec::new(),
            })),
            "transcript_tail",
        ),
        (
            ServerMsg::EntryUpsert(Box::new(EntryUpsertBody {
                session_id: SessionId::new(),
                index: 0,
                entry: EntryEnvelope::new(&ChatEntry::user("hi")),
            })),
            "entry_upsert",
        ),
        (
            ServerMsg::EntryDelta(EntryDeltaBody {
                session_id: SessionId::new(),
                entry_id: ChatEntryId::new(),
                field: DeltaField::Text,
                offset_bytes: 0,
                chunk: "x".to_owned(),
            }),
            "entry_delta",
        ),
        (ServerMsg::Phase(phase.clone()), "phase"),
        (
            ServerMsg::Sessions(SessionsBody {
                rows: Vec::new(),
                hydrating: false,
                library: Vec::new(),
            }),
            "sessions",
        ),
        (
            ServerMsg::Model(ModelBody {
                session_id: session.clone(),
                label: String::new(),
                input_modalities: Vec::new(),
            }),
            "model",
        ),
        (
            ServerMsg::Title(TitleBody {
                session_id: session.clone(),
                title: String::new(),
            }),
            "title",
        ),
        (
            ServerMsg::PickerRows(PickerRowsBody {
                filter: String::new(),
                rows: Vec::new(),
            }),
            "picker_rows",
        ),
        (
            ServerMsg::ModelRows(ModelRowsBody {
                session_id: SessionId::new(),
                filter: String::new(),
                rows: Vec::new(),
            }),
            "model_rows",
        ),
        (
            ServerMsg::SkillRows(SkillRowsBody {
                session_id: SessionId::new(),
                filter: String::new(),
                rows: Vec::new(),
            }),
            "skill_rows",
        ),
        (
            ServerMsg::ToolRows(ToolRowsBody {
                session_id: SessionId::new(),
                filter: String::new(),
                rows: Vec::new(),
            }),
            "tool_rows",
        ),
        (
            ServerMsg::McpRows(McpRowsBody {
                session_id: SessionId::new(),
                filter: String::new(),
                rows: Vec::new(),
            }),
            "mcp_rows",
        ),
        (
            ServerMsg::PersonaRows(PersonaRowsBody {
                session_id: SessionId::new(),
                filter: String::new(),
                rows: Vec::new(),
            }),
            "persona_rows",
        ),
        (
            ServerMsg::AppletRows(AppletRowsBody {
                filter: String::new(),
                serving: false,
                origin: String::new(),
                rows: Vec::new(),
            }),
            "applet_rows",
        ),
        (
            ServerMsg::PromptTemplates(PromptTemplatesBody {
                session_id: SessionId::new(),
                templates: Vec::new(),
            }),
            "prompt_templates",
        ),
        (
            ServerMsg::NewSessionOptions(NewSessionOptionsBody {
                projects: Vec::new(),
                lifecycles: Vec::new(),
            }),
            "new_session_options",
        ),
        (
            ServerMsg::Theme(ThemeBody {
                theme: String::new(),
            }),
            "theme",
        ),
        (
            ServerMsg::ContextUsage(ContextUsageBody {
                session_id: session.clone(),
                persona: String::new(),
                label: String::new(),
                profile_name: String::new(),
            }),
            "context_usage",
        ),
        (
            ServerMsg::MarketRows(MarketRowsBody {
                session_id: SessionId::new(),
                view: market_view(),
                rows: vec![market_row()],
                total: 1,
                loading: false,
                updated: Some("3h ago".to_owned()),
                mix_label: "fixed 10M·98%·50k".to_owned(),
                active_id: None,
                mix_degraded: false,
            }),
            "market_rows",
        ),
        (
            ServerMsg::MarketDetail(MarketDetailBody {
                session_id: SessionId::new(),
                model_id: "openrouter/anthropic/claude-sonnet-4.5".to_owned(),
                view: DetailViewBody::default(),
                context_length: Some(200_000),
                is_free: false,
                has_overrides: false,
                endpoints: vec![market_endpoint()],
                loading: false,
                pinned_tag: None,
            }),
            "market_detail",
        ),
        (
            ServerMsg::MarketStale(MarketStaleBody {
                message: "models fetch failed".to_owned(),
            }),
            "market_stale",
        ),
        (
            ServerMsg::CwdCheck(CwdCheckBody {
                session_id: SessionId::new(),
                text: String::new(),
                verdict: CwdVerdict::Empty,
            }),
            "cwd_check",
        ),
        (
            ServerMsg::SessionCwd(CwdBody {
                session_id: SessionId::new(),
                cwd: String::new(),
            }),
            "session_cwd",
        ),
        (
            ServerMsg::Error(ErrorBody {
                message: String::new(),
            }),
            "error",
        ),
        (ServerMsg::Current, "current"),
        (ServerMsg::Ping, "ping"),
    ];

    // Then every variant's wire tag matches its snake_case name.
    for (msg, tag) in messages {
        let json = serde_json::to_value(&msg).expect("serializes");
        assert_eq!(json.get("type"), Some(&serde_json::json!(tag)));
        assert_eq!(crate::server::tag_of(&msg), tag);
    }
}

#[rstest]
#[test]
fn client_variant_carries_its_snake_case_tag() {
    // Given one message of every client variant.
    let messages = [
        (
            ClientMsg::Hello {
                last_entry_id: None,
                revision: None,
            },
            "hello",
        ),
        (
            ClientMsg::Send {
                text: String::new(),
                images: Vec::new(),
                clips: vec![],
            },
            "send",
        ),
        (
            ClientMsg::Queue {
                text: String::new(),
                images: Vec::new(),
                clips: vec![],
            },
            "queue",
        ),
        (ClientMsg::Cancel, "cancel"),
        (
            ClientMsg::ActivateSession {
                session_id: SessionId::new(),
            },
            "activate_session",
        ),
        (
            ClientMsg::SwitchModel {
                provider_id: String::new(),
            },
            "switch_model",
        ),
        (
            ClientMsg::Rename {
                title: String::new(),
            },
            "rename",
        ),
        (
            ClientMsg::PickerRows {
                filter: String::new(),
            },
            "picker_rows",
        ),
        (
            ClientMsg::ModelRows {
                filter: String::new(),
            },
            "model_rows",
        ),
        (
            ClientMsg::SkillRows {
                filter: String::new(),
            },
            "skill_rows",
        ),
        (
            ClientMsg::ToggleSkill {
                skill: String::new(),
            },
            "toggle_skill",
        ),
        (
            ClientMsg::LoadSkill {
                skill: String::new(),
            },
            "load_skill",
        ),
        (
            ClientMsg::ToolRows {
                filter: String::new(),
            },
            "tool_rows",
        ),
        (
            ClientMsg::ToggleTool {
                tool: String::new(),
            },
            "toggle_tool",
        ),
        (
            ClientMsg::McpRows {
                filter: String::new(),
            },
            "mcp_rows",
        ),
        (
            ClientMsg::ToggleMcp {
                server: String::new(),
            },
            "toggle_mcp",
        ),
        (
            ClientMsg::PersonaRows {
                filter: String::new(),
            },
            "persona_rows",
        ),
        (
            ClientMsg::SwitchPersona {
                persona: String::new(),
            },
            "switch_persona",
        ),
        (
            ClientMsg::AppletRows {
                filter: String::new(),
            },
            "applet_rows",
        ),
        (ClientMsg::RefreshModels, "refresh_models"),
        (
            ClientMsg::SetTheme {
                theme: String::new(),
            },
            "set_theme",
        ),
        (
            ClientMsg::SetLibrary {
                session_id: SessionId::new(),
                in_library: true,
            },
            "set_library",
        ),
        (
            ClientMsg::ArchiveSession {
                session_id: SessionId::new(),
            },
            "archive_session",
        ),
        (
            ClientMsg::ResetSessionContext {
                session_id: SessionId::new(),
            },
            "reset_session_context",
        ),
        (
            ClientMsg::TeardownSession {
                session_id: SessionId::new(),
            },
            "teardown_session",
        ),
        (
            ClientMsg::ArchiveSessionTree {
                root: SessionId::new(),
            },
            "archive_session_tree",
        ),
        (
            ClientMsg::TeardownSessionTree {
                root: SessionId::new(),
            },
            "teardown_session_tree",
        ),
        (ClientMsg::NewSessionOptions, "new_session_options"),
        (
            ClientMsg::CreateSession {
                project: String::new(),
                lifecycle: String::new(),
                args: String::new(),
            },
            "create_session",
        ),
        (
            ClientMsg::MarketOpen {
                view: market_view(),
            },
            "market_open",
        ),
        (
            ClientMsg::MarketRows {
                view: market_view(),
            },
            "market_rows",
        ),
        (
            ClientMsg::MarketDetail {
                model_id: String::new(),
                view: DetailViewBody::default(),
            },
            "market_detail",
        ),
        (
            ClientMsg::MarketUse {
                model_id: String::new(),
                tag: None,
            },
            "market_use",
        ),
        (ClientMsg::MarketRefresh, "market_refresh"),
        (
            ClientMsg::CheckCwd {
                text: String::new(),
            },
            "check_cwd",
        ),
        (
            ClientMsg::SetCwd {
                text: String::new(),
            },
            "set_cwd",
        ),
    ];

    // Then every variant's wire tag matches its snake_case name.
    for (msg, tag) in messages {
        let json = json_of_client(&msg);
        assert_eq!(json.get("type"), Some(&serde_json::json!(tag)));
        assert_eq!(crate::client::tag_of(&msg), tag);
    }
}

#[rstest]
#[test]
fn every_entry_kind_round_trips_inside_a_transcript_tail() {
    // Given a transcript tail carrying all fourteen entry kinds.
    let session = SessionId::new();
    let sent = every_kind();
    let msg = ServerMsg::TranscriptTail(Box::new(TranscriptTailBody {
        session_id: session,
        entries_before: 0,
        entries: sent.clone(),
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);
    let ServerMsg::TranscriptTail(snapshot) = &back else {
        unreachable!("a round-tripped tail is a tail");
    };

    // Then every entry keeps its kind name and its id.
    let describe = |envelope: &EntryEnvelope| (envelope.kind.clone(), envelope.id());
    let kept = snapshot.entries.iter().map(describe).collect::<Vec<_>>();
    let sent = sent.iter().map(describe).collect::<Vec<_>>();
    assert_eq!(kept, sent);
}

#[rstest]
#[test]
fn a_round_tripped_transient_entry_reads_back_as_a_system_entry() {
    // Given the core persisted form's one deliberate asymmetry: a
    // transient is never persisted, so its map has no deserializer arm.
    let transient = EntryEnvelope::new(&ChatEntry::transient("note"));

    // When only the inner entry round-trips, without the envelope.
    let json = serde_json::to_string(&transient.entry).expect("serializes");
    let entry: ChatEntry = serde_json::from_str(&json).expect("deserializes");

    // Then the core reads it back as a system entry — the reason the
    // envelope carries the kind name the browser dispatches on.
    assert_eq!(entry.kind_str(), "system");
}

#[rstest]
#[test]
fn every_entry_kind_serializes_as_the_frozen_persisted_map_tag() {
    // Given all fourteen entry kinds.
    let entries = every_kind();

    // When each is serialized on its own.
    let tags = entries
        .iter()
        .map(|envelope| {
            // The persisted map is externally tagged: its single key is
            // the PascalCase variant name, under the entry's `kind`.
            envelope.entry.as_json()["kind"]
                .as_object()
                .and_then(|map| map.keys().next())
                .cloned()
                .expect("a persisted entry map has one key")
        })
        .collect::<Vec<_>>();

    // Then each entry is the session store's frozen externally-tagged map,
    // named by its PascalCase variant name.
    assert_eq!(
        tags,
        [
            "User",
            "System",
            "Error",
            "Assistant",
            "Actor",
            "Thinking",
            "ToolCall",
            "ToolResult",
            "Transient",
            "Compaction",
            "Annotation",
            "RuleInterrupt",
            "Intersession",
            "Continuation",
        ]
    );
}

#[rstest]
#[test]
fn entry_envelope_names_every_kind_in_snake_case() {
    // Given one entry of every kind, wrapped for the wire.
    let envelopes = every_kind();

    // When each envelope's explicit kind name is read.
    let names = envelopes
        .iter()
        .map(|envelope| envelope.kind.as_str())
        .collect::<Vec<_>>();

    // Then they are the fourteen snake_case names, in order.
    assert_eq!(
        names,
        [
            "user",
            "system",
            "error",
            "assistant",
            "actor",
            "thinking",
            "tool_call",
            "tool_result",
            "transient",
            "compaction",
            "annotation",
            "rule_interrupt",
            "intersession",
            "continuation",
        ]
    );
}

#[rstest]
#[test]
fn an_envelope_is_in_context_for_a_default_user_entry() {
    // Given a user entry at the default override — a kind the context keeps.
    let envelope = EntryEnvelope::new(&ChatEntry::user("hello"));

    // Then the envelope reads as in context.
    assert!(envelope.in_context);
}

#[rstest]
#[test]
fn an_envelope_is_out_of_context_for_a_forced_exclude_entry() {
    // Given a user entry forced out of context.
    let entry = ChatEntry::user("hello").with_context_override(ContextOverride::ForcedExclude);

    // When it is wrapped for the wire.
    let envelope = EntryEnvelope::new(&entry);

    // Then the envelope reads as out of context.
    assert!(!envelope.in_context);
}

#[rstest]
#[test]
fn an_envelope_is_in_context_for_a_pinned_forced_exclude_entry() {
    // Given a user entry that is both forced out of context and pinned —
    // the pin wins, exactly as the core's `is_in_context` decides.
    let entry = ChatEntry::user("hello")
        .with_context_override(ContextOverride::ForcedExclude)
        .with_pin(PinPosition::Relative);

    // When it is wrapped for the wire.
    let envelope = EntryEnvelope::new(&entry);

    // Then the envelope reads as in context.
    assert!(envelope.in_context);
}

#[rstest]
#[test]
fn an_envelope_without_the_field_reads_as_in_context() {
    // Given an upsert frame whose envelope predates the `in_context` field.
    let json = serde_json::json!({
        "type": "entry_upsert",
        "session_id": SessionId::new(),
        "index": 0,
        "entry": {
            "kind": "user",
            "entry": serde_json::to_value(ChatEntry::user("hello")).expect("serialize")
        }
    });

    // When it is deserialized.
    let msg: ServerMsg = serde_json::from_value(json).expect("deserialize");

    // Then the entry reads as in context, not as a parse failure.
    let ServerMsg::EntryUpsert(body) = &msg else {
        unreachable!("an entry_upsert deserializes as an upsert");
    };
    assert!(body.entry.in_context);
}

#[rstest]
#[test]
fn a_transient_entry_keeps_its_kind_name_through_the_wire() {
    // Given a transient entry — the one kind the core's persisted
    // deserializer deliberately has no arm for.
    let msg = ServerMsg::EntryUpsert(Box::new(EntryUpsertBody {
        session_id: SessionId::new(),
        index: 0,
        entry: EntryEnvelope::new(&ChatEntry::transient("welcome")),
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);
    let ServerMsg::EntryUpsert(body) = &back else {
        unreachable!("a round-tripped upsert is an upsert");
    };

    // Then the envelope still names it a transient.
    assert_eq!(body.entry.kind, "transient");
}

#[rstest]
#[test]
fn delta_field_has_exactly_four_values() {
    // Given every delta field name.
    let names = [
        DeltaField::Text,
        DeltaField::Thinking,
        DeltaField::Args,
        DeltaField::Output,
    ]
    .map(|field| serde_json::to_value(field).expect("field serializes"));

    // When serialized.
    // Then they are the four streamed fields and nothing else.
    assert_eq!(
        names,
        [
            serde_json::json!("text"),
            serde_json::json!("thinking"),
            serde_json::json!("args"),
            serde_json::json!("output"),
        ]
    );
}

#[rstest]
#[test]
fn a_frame_with_an_unknown_type_tag_is_rejected() {
    // Given a frame whose tag names no client variant.
    let json = r#"{"type":"teleport"}"#;

    // When it is parsed as a client message.
    let result: Result<ClientMsg, _> = serde_json::from_str(json);

    // Then parsing fails rather than guessing a variant.
    assert!(result.is_err());
}

#[rstest]
#[test]
fn phase_serializes_in_snake_case() {
    // Given every phase.
    let phases = [
        PhaseView::Idle,
        PhaseView::Streaming,
        PhaseView::Working,
        PhaseView::Cancelling,
    ];

    // When each is serialized.
    let names = phases
        .iter()
        .map(|phase| serde_json::to_value(phase).expect("phase serializes"))
        .collect::<Vec<_>>();

    // Then the names are snake_case.
    assert_eq!(
        names,
        [
            serde_json::json!("Idle"),
            serde_json::json!("Streaming"),
            serde_json::json!("Working"),
            serde_json::json!("Cancelling"),
        ]
    );
}

#[rstest]
#[test]
fn client_send_carries_its_images() {
    // Given a send with one pasted image.
    let msg = ClientMsg::Send {
        text: String::new(),
        images: vec![ImageUploadBody {
            name: "pasted image".to_owned(),
            data_base64: "aGVsbG8=".to_owned(),
        }],
        clips: vec![],
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the image survives the trip.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_queue_carries_its_images() {
    // Given a queue with one picked file.
    let msg = ClientMsg::Queue {
        text: "later".to_owned(),
        images: vec![ImageUploadBody {
            name: "photo.png".to_owned(),
            data_base64: "aGVsbG8=".to_owned(),
        }],
        clips: vec![],
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the image survives the trip.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_refresh_models_round_trips() {
    // Given a refresh request.
    let msg = ClientMsg::RefreshModels;

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_set_theme_round_trips() {
    // Given a theme change to light.
    let msg = ClientMsg::SetTheme {
        theme: "light".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the mode is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_set_library_round_trips() {
    // Given a library toggle.
    let msg = ClientMsg::SetLibrary {
        session_id: SessionId::new(),
        in_library: true,
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_archive_session_round_trips() {
    // Given an archive request.
    let msg = ClientMsg::ArchiveSession {
        session_id: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_reset_session_context_round_trips() {
    // Given a request to reset a session's context.
    let msg = ClientMsg::ResetSessionContext {
        session_id: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_teardown_session_round_trips() {
    // Given a request to tear down and archive a session.
    let msg = ClientMsg::TeardownSession {
        session_id: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_archive_session_tree_round_trips() {
    // Given a request to archive a session's whole subtree.
    let msg = ClientMsg::ArchiveSessionTree {
        root: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_teardown_session_tree_round_trips() {
    // Given a request to tear down a subtree's root, then archive the subtree.
    let msg = ClientMsg::TeardownSessionTree {
        root: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_new_session_options_round_trips() {
    // Given a request for the form's choices.
    let msg = ClientMsg::NewSessionOptions;

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_create_session_round_trips() {
    // Given a creation naming a project, a lifecycle, and args.
    let msg = ClientMsg::CreateSession {
        project: "~/proj".to_owned(),
        lifecycle: "setup".to_owned(),
        args: "a b".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_push_subscribe_round_trips_with_its_keys() {
    // Given a subscription as a push manager issues it.
    let msg = ClientMsg::PushSubscribe(Box::new(PushSubscriptionBody {
        endpoint: "https://push.example/send/abc".to_owned(),
        keys: PushKeysBody {
            p256dh: "BP…".to_owned(),
            auth: "secret".to_owned(),
        },
    }));

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the endpoint and both keys survive, under the `push_subscribe` tag.
    assert_eq!(back, msg);
    assert_eq!(json_of_client(&back)["type"], "push_subscribe");
}

#[rstest]
#[test]
fn client_push_unsubscribe_round_trips() {
    // Given an unsubscribe naming one endpoint.
    let msg = ClientMsg::PushUnsubscribe {
        endpoint: "https://push.example/send/abc".to_owned(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it is unchanged.
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_notification_opened_round_trips() {
    // Given a tap naming one session.
    let msg = ClientMsg::NotificationOpened {
        session_id: SessionId::new(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the session survives, under the `notification_opened` tag.
    assert_eq!(back, msg);
    assert_eq!(json_of_client(&back)["type"], "notification_opened");
}

#[rstest]
#[test]
fn server_push_info_carries_the_public_key_when_supported() {
    // Given a server that holds a key pair.
    let msg = ServerMsg::PushInfo(PushInfoBody {
        supported: true,
        public_key: Some("BPublic".to_owned()),
    });

    // When it is serialized.
    let json = json_of(&msg);

    // Then the key rides as that string.
    assert_eq!(json["supported"], true);
    assert_eq!(json["public_key"], "BPublic");
}

#[rstest]
#[test]
fn server_push_info_carries_a_null_key_when_unsupported() {
    // Given a server with no key pair.
    let msg = ServerMsg::PushInfo(PushInfoBody {
        supported: false,
        public_key: None,
    });

    // When it is serialized.
    let json = json_of(&msg);

    // Then the key is JSON null, not an absent key.
    assert_eq!(json["supported"], false);
    assert_eq!(json["public_key"], serde_json::Value::Null);
}

#[rstest]
#[test]
fn client_toggle_pin_round_trips() {
    // Given a pin toggle naming one entry.
    let entry_id = ChatEntryId::new();
    let msg = ClientMsg::TogglePin {
        entry_id: entry_id.clone(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the entry id survives and the wire tag is `toggle_pin`.
    assert_eq!(back, msg);
    assert_eq!(json_of_client(&back)["type"], "toggle_pin");
}

#[rstest]
#[test]
fn client_toggle_context_round_trips() {
    // Given a context toggle naming one entry.
    let entry_id = ChatEntryId::new();
    let msg = ClientMsg::ToggleContext {
        entry_id: entry_id.clone(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the entry id survives and the wire tag is `toggle_context`.
    assert_eq!(back, msg);
    assert_eq!(json_of_client(&back)["type"], "toggle_context");
}

#[rstest]
#[test]
fn client_fork_round_trips() {
    // Given a fork naming one entry.
    let entry_id = ChatEntryId::new();
    let msg = ClientMsg::Fork {
        entry_id: entry_id.clone(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then the entry id survives and the wire tag is `fork`.
    assert_eq!(back, msg);
    assert_eq!(json_of_client(&back)["type"], "fork");
}

#[rstest]
#[test]
fn server_new_session_options_round_trips() {
    // Given the form's choices: two projects and a lifecycle taking one named arg.
    let msg = ServerMsg::NewSessionOptions(NewSessionOptionsBody {
        projects: vec!["~/a".to_owned(), "~/b".to_owned()],
        lifecycles: vec![LifecycleOptionBody {
            name: "setup".to_owned(),
            param_count: 1,
            params: vec!["<name>".to_owned()],
        }],
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the choices are unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_theme_round_trips() {
    // Given a theme change to system.
    let msg = ServerMsg::Theme(ThemeBody {
        theme: "system".to_owned(),
    });

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the mode is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn session_meta_carries_the_theme() {
    // Given a session header for an instance on the dark theme.
    let msg = ServerMsg::SessionMeta(Box::new(SessionMetaBody {
        protocol: WEBUI2_PROTOCOL_VERSION,
        session_id: Some(SessionId::new()),
        phase: PhaseBody {
            session_id: SessionId::new(),
            phase: PhaseView::Idle,
            queue_len: 0,
        },
        model_label: String::new(),
        input_modalities: Vec::new(),
        title: String::new(),
        persona: String::new(),
        context_label: String::new(),
        profile_name: "review".to_owned(),
        revision: 0,
        theme: "dark".to_owned(),
        prompt_templates: Vec::new(),
    }));

    // When it round-trips.
    let json = json_of(&roundtrip_server(&msg));

    // Then the theme is on the wire, for the page to apply before its
    // transcript's first paint.
    assert_eq!(json["theme"], "dark");
}

#[rstest]
#[test]
fn sessions_frame_carries_its_library_rows() {
    // Given a sessions frame with a member.
    let mut member = row("kept");
    member.in_library = true;
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: Vec::new(),
        hydrating: false,
        library: vec![member],
    });

    // When it round-trips.
    let json = json_of(&roundtrip_server(&msg));

    // Then the member row carries its flag.
    assert_eq!(json["library"][0]["in_library"], true);
}

#[rstest]
#[test]
fn sessions_frame_carries_its_hydrating_flag() {
    // Given a session-list frame sent while startup hydration is still running.
    let msg = ServerMsg::Sessions(SessionsBody {
        rows: vec![row("one")],
        library: Vec::new(),
        hydrating: true,
    });

    // When it is serialized.
    let json = json_of(&msg);

    // Then the flag rides the wire as true, beside the rows it describes.
    assert_eq!(json["hydrating"], true);
}

// ---------------------------------------------------------------------------
// The wire projection: full tool output and attachment bytes stay off the wire
// ---------------------------------------------------------------------------

/// A tool result carrying a full, untruncated output — the heavy field.
fn truncated_result() -> ChatEntry {
    ChatEntry::tool_result_truncated(
        "c1",
        "bash",
        "out".to_owned(),
        "the whole 250 kilobytes".to_owned(),
        ToolResultStatus::Success,
        jinn_core_types::tool_types::TruncationMeta {
            truncated_by: jinn_core_types::tool_types::TruncatedBy::Bytes,
            total_lines: 500,
            total_bytes: 24,
            output_lines: 1,
            output_bytes: 3,
        },
    )
}

/// The projected entry's tool-result body, as JSON.
fn tool_result_body(entry: &ChatEntry) -> serde_json::Value {
    wire_entry(entry)["kind"]["ToolResult"].clone()
}

/// A tool call carrying a reasoning item — the blob the page never reads.
fn tool_call_with_reasoning_item() -> ChatEntry {
    let entry = ChatEntry::tool_call("call_1", "read_file", r#"{"path":"a.rs"}"#);
    let ChatEntryKind::ToolCall {
        id,
        name,
        arguments,
        ..
    } = entry.kind
    else {
        unreachable!("a tool call entry")
    };
    ChatEntry {
        kind: ChatEntryKind::ToolCall {
            id,
            name,
            arguments,
            child_session: None,
            reasoning_item: Some(
                ReasoningItem::new(
                    r#"{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA"}"#,
                )
                .expect("a JSON object"),
            ),
        },
        ..entry
    }
}

#[rstest]
#[test]
fn a_tool_calls_reasoning_item_does_not_cross_the_wire() {
    // Given a tool call carrying a reasoning item.
    let entry = tool_call_with_reasoning_item();

    // When it is projected for the wire.
    let body = wire_entry(&entry)["kind"]["ToolCall"].clone();

    // Then the page sees exactly the three fields it reads.
    let mut fields = body
        .as_object()
        .expect("a tool call body")
        .keys()
        .map(String::from)
        .collect::<Vec<_>>();
    fields.sort_unstable();
    assert_eq!(fields, ["arguments", "id", "name"]);

    // And the item itself is nowhere in the frame.
    assert!(!body.to_string().contains("encrypted_content"));
    assert!(!body.to_string().contains("has_reasoning_item"));
}

#[rstest]
#[test]
fn a_tool_results_full_output_does_not_cross_the_wire() {
    // Given a tool result with a full untruncated output.
    let entry = truncated_result();

    // When it is projected for the wire.
    let body = tool_result_body(&entry);

    // Then the full output is absent, and the truncated content stays.
    assert!(body.get("full_content").is_none());
    assert_eq!(body["content"], "out");
}

#[rstest]
#[test]
fn a_tool_results_truncation_meta_crosses_the_wire() {
    // Given a tool result with a full untruncated output.
    let entry = truncated_result();

    // When it is projected for the wire.
    let body = tool_result_body(&entry);

    // Then the truncation meta stays: its presence is how the page knows
    // there is a full output to fetch.
    assert!(body.get("truncation").is_some());
}

#[rstest]
#[test]
fn a_user_entries_attachment_bytes_do_not_cross_the_wire() {
    // Given a user entry carrying one image.
    let entry = ChatEntry::user_with_attachments(
        "look",
        vec![jinn_core_types::attachment::Attachment::image(
            "image/png".to_owned(),
            vec![0x89, 0x50, 0x4e, 0x47],
        )],
    );

    // When it is projected for the wire.
    let attachments = wire_entry(&entry)["kind"]["User"]["attachments"].clone();

    // Then the attachment is still listed, with its media type, but without its bytes.
    assert_eq!(attachments.as_array().map(Vec::len), Some(1));
    assert_eq!(attachments[0]["media_type"], "image/png");
    assert!(attachments[0].get("data").is_none());
}

#[rstest]
#[test]
fn a_tool_results_attachment_bytes_do_not_cross_the_wire() {
    // Given a tool result carrying one image, the way `read_image` returns one.
    let entry = ChatEntry::tool_result_with_attachments(
        "c1",
        "read_image",
        "a picture".to_owned(),
        ToolResultStatus::Success,
        vec![jinn_core_types::attachment::Attachment::image(
            "image/png".to_owned(),
            vec![0x89],
        )],
    );

    // When it is projected for the wire.
    let attachments = wire_entry(&entry)["kind"]["ToolResult"]["attachments"].clone();

    // Then the attachment is listed without its bytes.
    assert_eq!(attachments.as_array().map(Vec::len), Some(1));
    assert!(attachments[0].get("data").is_none());
}

#[rstest]
#[test]
fn a_user_entries_attachment_carries_its_kind_on_the_wire() {
    // Given a user entry carrying one image.
    let entry = ChatEntry::user_with_attachments(
        "look",
        vec![jinn_core_types::attachment::Attachment::image(
            "image/jpeg".to_owned(),
            vec![1, 2, 3],
        )],
    );

    // When it is projected for the wire.
    let attachment = wire_entry(&entry)["kind"]["User"]["attachments"][0].clone();

    // Then the attachment is the media type alone, spelled as the page reads it.
    assert_eq!(attachment["kind"], "image");
    assert_eq!(attachment["media_type"], "image/jpeg");
    assert_eq!(attachment.as_object().map(serde_json::Map::len), Some(2));
}

#[rstest]
#[test]
fn a_clip_attachment_crosses_the_wire_as_its_kind_and_type_and_no_bytes() {
    // Given a user entry carrying one video clip and one audio clip.
    let entry = ChatEntry::user_with_attachments(
        "watch and listen",
        vec![
            jinn_core_types::attachment::Attachment::video(
                "video/webm".to_owned(),
                vec![1; 1024],
                Some(12_000),
            ),
            jinn_core_types::attachment::Attachment::audio(
                "audio/webm".to_owned(),
                vec![2; 512],
                Some(90_000),
            ),
        ],
    );

    // When it is projected for the wire.
    let attachments = wire_entry(&entry)["kind"]["User"]["attachments"].clone();

    // Then each clip is listed by its kind and media type, and neither
    // carries a byte of itself — the page fetches a clip from the route.
    let clips = attachments.as_array().expect("an array");
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0]["kind"], "video");
    assert_eq!(clips[0]["media_type"], "video/webm");
    assert_eq!(clips[0].as_object().map(serde_json::Map::len), Some(2));
    assert_eq!(clips[1]["kind"], "audio");
    assert_eq!(clips[1]["media_type"], "audio/webm");
    assert_eq!(clips[1].as_object().map(serde_json::Map::len), Some(2));
}

#[rstest]
#[test]
fn the_wire_form_of_every_entry_kind_is_the_persisted_form_minus_the_stripped_fields() {
    // Given one entry of every kind, including a user entry with an image
    // and a tool result with both an image and a full output — the entries
    // that carry a heavy field.
    for entry in every_kind_as_entries_with_heavy_fields() {
        // When the entry is projected for the wire.
        let projected = wire_entry(&entry);

        // Then it equals the entry's own persisted serialization with the
        // heavy fields removed: nothing else about the page's entry changed.
        assert_eq!(projected, persisted_minus_heavy_fields(&entry), "{entry:?}");
    }
}

/// The entry's persisted serialization with exactly the heavy fields the
/// wire leaves out removed: a tool result's full output, and every
/// attachment's bytes.
fn persisted_minus_heavy_fields(entry: &ChatEntry) -> serde_json::Value {
    let mut persisted = serde_json::to_value(entry).expect("persists");
    for body in persisted["kind"]
        .as_object_mut()
        .into_iter()
        .flat_map(|kind| kind.values_mut())
    {
        let Some(body) = body.as_object_mut() else {
            continue;
        };
        body.remove("full_content");
        for attachment in body
            .get_mut("attachments")
            .and_then(serde_json::Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let Some(attachment) = attachment.as_object_mut() else {
                continue;
            };
            attachment.remove("data");
        }
    }
    persisted
}

/// Every kind as core entries, with the heavy-carrying ones carrying their
/// heavy field.
fn every_kind_as_entries_with_heavy_fields() -> Vec<ChatEntry> {
    [
        ChatEntry::user_with_attachments(
            "look",
            vec![jinn_core_types::attachment::Attachment::image(
                "image/png".to_owned(),
                vec![1, 2, 3],
            )],
        ),
        truncated_result(),
        truncated_result_with_an_image(),
    ]
    .to_vec()
}

/// A tool result carrying both a full output and an image.
fn truncated_result_with_an_image() -> ChatEntry {
    let mut entry = truncated_result();
    let ChatEntryKind::ToolResult { attachments, .. } = &mut entry.kind else {
        unreachable!("a truncated result is a tool result");
    };
    attachments.push(jinn_core_types::attachment::Attachment::image(
        "image/png".to_owned(),
        vec![4, 5, 6],
    ));
    entry
}

#[rstest]
#[test]
fn every_outer_field_reaches_the_wire_with_its_value() {
    // Given an entry whose every outer field holds a non-default value, so a
    // dropped or renamed field would show.
    let entry = ChatEntry {
        id: ChatEntryId::new(),
        timing: jinn_core_types::entry_timing::EntryTiming::Instant {
            at: jiff::Timestamp::from_second(1_700_000_000).expect("valid time"),
        },
        kind: ChatEntryKind::Assistant("answer".to_owned()),
        pin_position: Some(PinPosition::Top),
        context_override: ContextOverride::ForcedExclude,
        context_history: Vec::new(),
        token_count: Some(4321),
        model_used: Some("the-used-model".to_owned()),
        model_requested: Some("the-requested-model".to_owned()),
    };

    // When it is projected for the wire.
    let projected = wire_entry(&entry);

    // Then it is exactly the entry's own persisted serialization.
    assert_eq!(projected, serde_json::to_value(&entry).expect("persists"));
}

#[rstest]
#[test]
fn a_large_image_is_never_visited_on_the_way_to_the_wire() {
    // Given a user entry carrying one image of 4 MiB, every byte the same
    // value — any leak of the bytes into the projection would be unmissable.
    let entry = ChatEntry::user_with_attachments(
        "look",
        vec![jinn_core_types::attachment::Attachment::image(
            "image/png".to_owned(),
            vec![0x7f; 4 * 1024 * 1024],
        )],
    );

    // When it is projected for the wire.
    let projected = wire_entry(&entry);

    // Then the whole entry on the wire is a few hundred bytes, not megabytes.
    let wire_bytes = serde_json::to_string(&projected).expect("serializes").len();
    assert!(wire_bytes < 2_048, "wire form is {wire_bytes} bytes");
}

#[rstest]
#[test]
fn client_more_entries_round_trips() {
    // Given a request for the page before one entry.
    let before = ChatEntryId::new();
    let msg = ClientMsg::MoreEntries {
        before: before.clone(),
    };

    // When it round-trips.
    let back = roundtrip(&msg);

    // Then it names the same entry.
    assert_eq!(back, msg);
    assert_eq!(crate::client::tag_of(&back), "more_entries");
}

#[rstest]
#[test]
fn server_entries_page_round_trips() {
    // Given one page of two older entries with three before them.
    let session = SessionId::new();
    let msg = ServerMsg::EntriesPage(Box::new(crate::EntriesPageBody {
        session_id: session.clone(),
        entries: [ChatEntry::user("old"), ChatEntry::user("older")]
            .iter()
            .map(EntryEnvelope::new)
            .collect(),
        entries_before: 3,
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
    assert_eq!(crate::server::tag_of(&back), "entries_page");
}

// ---------------------------------------------------------------------------
// The dash
// ---------------------------------------------------------------------------

fn tree_stats() -> TreeStatsBody {
    TreeStatsBody {
        session_count: 2,
        cache_hit_percent: Some(96),
        tokens_sent: "1.2k".to_owned(),
        tokens_received: "850".to_owned(),
        cost: "$0.01500".to_owned(),
        turn_count: 4,
        working: "00:00:10".to_owned(),
    }
}

#[rstest]
#[test]
fn client_dash_open_round_trips_with_its_tag() {
    // Given a dash open.
    let msg = ClientMsg::DashOpen;

    // When it is serialized and read back.
    let json = json_of_client(&msg);
    let back = roundtrip(&msg);

    // Then it is the bare tag, unchanged.
    assert_eq!(json, serde_json::json!({ "type": "dash_open" }));
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_dash_close_round_trips_with_its_tag() {
    // Given a dash close.
    let msg = ClientMsg::DashClose;

    // When it is serialized and read back.
    let json = json_of_client(&msg);
    let back = roundtrip(&msg);

    // Then it is the bare tag, unchanged.
    assert_eq!(json, serde_json::json!({ "type": "dash_close" }));
    assert_eq!(back, msg);
}

#[rstest]
#[test]
fn client_jump_to_entry_round_trips_with_its_entry() {
    // Given a jump naming an entry.
    let msg = ClientMsg::JumpToEntry {
        entry_id: ChatEntryId::new(),
    };

    // When it is serialized and read back.
    let json = json_of_client(&msg);
    let back = roundtrip(&msg);

    // Then the entry it names survives.
    assert_eq!(back, msg);
    assert_eq!(json["type"], "jump_to_entry");
    assert_eq!(json["entry_id"], json_of_client(&back)["entry_id"]);
}

#[rstest]
#[test]
fn client_cancel_jump_round_trips_as_a_bare_tag() {
    // Given a cancel for the page's jump.
    let msg = ClientMsg::CancelJump;

    // When it is serialized and read back.
    let json = json_of_client(&msg);
    let back = roundtrip(&msg);

    // Then it is the bare tag, unchanged.
    assert_eq!(back, msg);
    assert_eq!(json, serde_json::json!({ "type": "cancel_jump" }));
}

#[rstest]
#[test]
fn server_session_stats_round_trips_with_its_fields_flattened() {
    // Given a dash push carrying every figure, tree included.
    let msg = ServerMsg::SessionStats(Box::new(SessionStatsBody {
        session_id: SessionId::new(),
        is_record: false,
        cwd: "~/code".to_owned(),
        cache_hit_percent: Some(90),
        tokens_sent: "17.0k".to_owned(),
        tokens_received: "5.0k".to_owned(),
        context_label: "50.0%/200k".to_owned(),
        cost: "$0.01900".to_owned(),
        turn_count: 3,
        working: "01:02:03".to_owned(),
        model: "(openrouter)/m [high] <ti>".to_owned(),
        input_modalities: vec!["text".to_owned(), "image".to_owned()],
        tree: Some(tree_stats()),
        canvas: None,
    }));

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("session stats serialize");
    let back = roundtrip_server(&msg);

    // Then the frame is the tag with its fields beside it, every figure a
    // server-formatted string.
    assert_eq!(
        json,
        serde_json::json!({
            "type": "session_stats",
            "session_id": json_of(&back)["session_id"],
            "is_record": false,
            "cwd": "~/code",
            "cache_hit_percent": 90,
            "tokens_sent": "17.0k",
            "tokens_received": "5.0k",
            "context_label": "50.0%/200k",
            "cost": "$0.01900",
            "turn_count": 3,
            "working": "01:02:03",
            "model": "(openrouter)/m [high] <ti>",
            "input_modalities": ["text", "image"],
            "tree": {
                "session_count": 2,
                "cache_hit_percent": 96,
                "tokens_sent": "1.2k",
                "tokens_received": "850",
                "cost": "$0.01500",
                "turn_count": 4,
                "working": "00:00:10",
            },
            "canvas": null,
        })
    );
    assert_eq!(crate::server::tag_of(&back), "session_stats");
}

#[rstest]
#[test]
fn server_session_stats_carries_an_absent_tree_as_null() {
    // Given a dash push for a lone session, with no tree and no cache hits.
    let msg = ServerMsg::SessionStats(Box::new(SessionStatsBody {
        session_id: SessionId::new(),
        is_record: false,
        cwd: "~/code".to_owned(),
        cache_hit_percent: None,
        tokens_sent: "0".to_owned(),
        tokens_received: "0".to_owned(),
        context_label: "0.0%".to_owned(),
        cost: "$0.00000".to_owned(),
        turn_count: 0,
        working: "00:00:00".to_owned(),
        model: "no model selected".to_owned(),
        input_modalities: Vec::new(),
        tree: None,
        canvas: None,
    }));

    // When it is serialized.
    let json = serde_json::to_value(&msg).expect("session stats serialize");

    // Then both absent figures are explicit nulls the page can test.
    assert_eq!(json["tree"], serde_json::Value::Null);
    assert_eq!(json["cache_hit_percent"], serde_json::Value::Null);
}

#[rstest]
#[test]
fn a_decision_records_stats_frame_says_it_is_a_record() {
    // Given a stats frame for a decision record.
    let msg = ServerMsg::SessionStats(Box::new(SessionStatsBody {
        session_id: SessionId::new(),
        is_record: true,
        cwd: "~/code".to_owned(),
        cache_hit_percent: None,
        tokens_sent: "286".to_owned(),
        tokens_received: "21".to_owned(),
        context_label: String::new(),
        cost: "$0.00001".to_owned(),
        turn_count: 0,
        working: "00:00:00".to_owned(),
        model: "(typesafe)/jev-1.14-20261014 <t>".to_owned(),
        input_modalities: Vec::new(),
        tree: None,
        canvas: None,
    }));

    // When it is serialized.
    let json = serde_json::to_value(&msg).expect("session stats serialize");

    // Then the frame carries the flag the page branches on.
    assert_eq!(json["is_record"], serde_json::Value::Bool(true));
}

#[rstest]
#[test]
fn an_older_servers_stats_frame_without_the_flag_reads_as_a_conversation() {
    // Given a stats frame from a server that predates `is_record`.
    let json = serde_json::json!({
        "type": "session_stats",
        "session_id": SessionId::new(),
        "cwd": "~/code",
        "cache_hit_percent": null,
        "tokens_sent": "17.0k",
        "tokens_received": "5.0k",
        "context_label": "50.0%/200k",
        "cost": "$0.01900",
        "turn_count": 3,
        "working": "01:02:03",
        "model": "(openrouter)/m <t>",
        "tree": null
    });

    // When the page reads it.
    let msg: ServerMsg = serde_json::from_value(json).expect("the frame deserializes");

    // Then it is a conversation: absent means not a record.
    let ServerMsg::SessionStats(body) = msg else {
        unreachable!("the frame's own tag names a session_stats message");
    };
    assert!(!body.is_record);
}

#[rstest]
#[test]
fn server_dash_pin_rows_round_trip_with_their_text() {
    // Given the dash's pin rows as the sidebar labels them.
    let msg = ServerMsg::DashPinRows(Box::new(DashPinRowsBody {
        session_id: SessionId::new(),
        rows: vec![
            DashPinRowBody {
                entry_id: ChatEntryId::new(),
                text: "[TOP] > show me".to_owned(),
            },
            DashPinRowBody {
                entry_id: ChatEntryId::new(),
                text: "[REL] \u{2692} read(...)".to_owned(),
            },
        ],
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then the rows are unchanged, labels intact.
    assert_eq!(json_of(&back), json_of(&msg));
    assert_eq!(crate::server::tag_of(&back), "dash_pin_rows");
}

#[rstest]
#[test]
fn server_dash_tasks_carry_the_task_vocabulary_status_words() {
    // Given a task list with one task in each status.
    let msg = ServerMsg::DashTasks(Box::new(DashTasksBody {
        session_id: SessionId::new(),
        phases: vec![DashTaskPhaseBody {
            description: "Build".to_owned(),
            tasks: vec![
                DashTaskRowBody {
                    description: "a".to_owned(),
                    status: TaskStatus::Pending,
                },
                DashTaskRowBody {
                    description: "b".to_owned(),
                    status: TaskStatus::Completed,
                },
                DashTaskRowBody {
                    description: "c".to_owned(),
                    status: TaskStatus::Postponed,
                },
                DashTaskRowBody {
                    description: "d".to_owned(),
                    status: TaskStatus::Cancelled,
                },
            ],
            is_active: true,
            has_pending_work: true,
        }],
        done: 1,
        total: 4,
    }));

    // When it is serialized.
    let json = serde_json::to_value(&msg).expect("dash tasks serialize");

    // Then each status is the task vocabulary's own word — the same one the
    // todo tool writes, `Deferred` for a postponed task.
    let words: Vec<&str> = json["phases"][0]["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|t| t["status"].as_str().expect("a status word"))
        .collect();
    assert_eq!(words, ["Pending", "Completed", "Deferred", "Cancelled"]);
}

#[rstest]
#[test]
fn server_dash_tasks_round_trip_unchanged() {
    // Given a dash task push.
    let msg = ServerMsg::DashTasks(Box::new(DashTasksBody {
        session_id: SessionId::new(),
        phases: vec![DashTaskPhaseBody {
            description: "Build".to_owned(),
            tasks: vec![DashTaskRowBody {
                description: "a".to_owned(),
                status: TaskStatus::Completed,
            }],
            is_active: false,
            has_pending_work: false,
        }],
        done: 1,
        total: 1,
    }));

    // When it round-trips.
    let back = roundtrip_server(&msg);

    // Then it is unchanged.
    assert_eq!(json_of(&back), json_of(&msg));
    assert_eq!(crate::server::tag_of(&back), "dash_tasks");
}

#[rstest]
#[test]
fn server_dash_mcp_rows_round_trip_with_their_badges() {
    // Given the dash's MCP rows: the enabled servers with live status.
    let msg = ServerMsg::DashMcpRows(DashMcpRowsBody {
        session_id: SessionId::new(),
        rows: vec![
            DashMcpRowBody {
                name: "fs".to_owned(),
                badge: McpBadgeBody::Running,
            },
            DashMcpRowBody {
                name: "git".to_owned(),
                badge: McpBadgeBody::Dead,
            },
        ],
    });

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("mcp rows serialize");
    let back = roundtrip_server(&msg);

    // Then the badges are their snake-case words and the frame is unchanged.
    assert_eq!(json["rows"][0]["badge"], "running");
    assert_eq!(json["rows"][1]["badge"], "dead");
    assert_eq!(json_of(&back), json_of(&msg));
    assert_eq!(crate::server::tag_of(&back), "dash_mcp_rows");
}

#[rstest]
#[test]
fn client_check_cwd_round_trips_with_its_text() {
    // Given a check for a path with whitespace the page may still hold.
    let msg = ClientMsg::CheckCwd {
        text: "  ~/code ".to_owned(),
    };

    // When it is serialized and read back.
    let json = json_of_client(&msg);
    let back = roundtrip(&msg);

    // Then the text survives verbatim, and the tag is the bare snake_case name.
    assert_eq!(back, msg);
    assert_eq!(
        json,
        serde_json::json!({ "type": "check_cwd", "text": "  ~/code " })
    );
}

#[rstest]
#[test]
fn client_set_cwd_round_trips_with_its_text() {
    // Given an accept for a path.
    let msg = ClientMsg::SetCwd {
        text: "~/code".to_owned(),
    };

    // When it is serialized and read back.
    let json = json_of_client(&msg);
    let back = roundtrip(&msg);

    // Then the path survives verbatim, and the tag is the bare snake_case name.
    assert_eq!(back, msg);
    assert_eq!(
        json,
        serde_json::json!({ "type": "set_cwd", "text": "~/code" })
    );
}

#[rstest]
#[test]
fn server_cwd_check_round_trips_with_an_ok_verdict() {
    // Given an ok verdict: the resolved directory's canonical path.
    let msg = ServerMsg::CwdCheck(CwdCheckBody {
        session_id: SessionId::new(),
        text: "~/code".to_owned(),
        verdict: CwdVerdict::Ok {
            path: "/home/me/code".to_owned(),
        },
    });

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("cwd check serializes");
    let back = roundtrip_server(&msg);

    // Then the verdict is internally tagged and its path flattened beside it.
    assert_eq!(json["type"], "cwd_check");
    assert_eq!(json["text"], "~/code");
    assert_eq!(
        json["verdict"],
        serde_json::json!({ "kind": "ok", "path": "/home/me/code" })
    );
    assert_eq!(json_of(&back), json_of(&msg));
    assert_eq!(crate::server::tag_of(&back), "cwd_check");
}

#[rstest]
#[test]
fn server_cwd_check_round_trips_with_a_not_a_directory_verdict() {
    // Given a not-a-directory verdict: the offending path.
    let msg = ServerMsg::CwdCheck(CwdCheckBody {
        session_id: SessionId::new(),
        text: "nope".to_owned(),
        verdict: CwdVerdict::NotADirectory {
            path: "/home/me/nope".to_owned(),
        },
    });

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("cwd check serializes");
    let back = roundtrip_server(&msg);

    // Then the verdict's tag is its snake_case word, and the frame is unchanged.
    assert_eq!(
        json["verdict"],
        serde_json::json!({ "kind": "not_a_directory", "path": "/home/me/nope" })
    );
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_cwd_check_round_trips_with_an_empty_verdict() {
    // Given an empty verdict: nothing typed yet.
    let msg = ServerMsg::CwdCheck(CwdCheckBody {
        session_id: SessionId::new(),
        text: String::new(),
        verdict: CwdVerdict::Empty,
    });

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("cwd check serializes");
    let back = roundtrip_server(&msg);

    // Then the verdict carries its tag as a bare object with no path beside
    // it, and the frame is unchanged.
    assert_eq!(json["verdict"], serde_json::json!({ "kind": "empty" }));
    assert_eq!(json_of(&back), json_of(&msg));
}

#[rstest]
#[test]
fn server_session_cwd_round_trips_with_the_shortened_path() {
    // Given a cwd change pushed to every page.
    let msg = ServerMsg::SessionCwd(CwdBody {
        session_id: SessionId::new(),
        cwd: "~/code/jinn".to_owned(),
    });

    // When it is serialized and read back.
    let json = serde_json::to_value(&msg).expect("session cwd serializes");
    let back = roundtrip_server(&msg);

    // Then the path is flattened beside the tag, and the frame is unchanged.
    assert_eq!(json["cwd"], serde_json::json!("~/code/jinn"));
    assert_eq!(json_of(&back), json_of(&msg));
    assert_eq!(crate::server::tag_of(&back), "session_cwd");
}
