#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unreachable,
    reason = "test assertions need expect, indexed access to a recorded audit, a let-else on a known variant is unreachable by construction, and a let-else that does fall through reports with panic"
)]

//! Behaviour of the inbound dispatch: one test, one observable result.
//!
//! Every test drives a `ClientMsg` through `dispatch` against a handle
//! built over a recording bus, then asserts either the messages published
//! (by name, in order — the terminal's own sequence) or the frames
//! replied to the page.

use std::sync::Arc;

use jinn_chat_input_msg::EnqueueUserMessage;
use jinn_context_assembly_msg::ContextOverrideChanged;
use jinn_core_types::{
    ChatEntry, ChatEntryId, ChatEntryKind, ContextOverride, ModelSelection, PinPosition, SessionId,
};
use jinn_inference_msg::CancelTurn;
use jinn_kernel::State;
use jinn_preferences_config::protocol::app_state_command::{AppStateUpdate, UpdateAppState};
use jinn_provider_selection_msg::ProviderSwitch;
use jinn_session_history_msg::{
    ChatEntryPinChanged, PinChatEntry, ResetSessionContext, SetEntryContextOverride, UnpinChatEntry,
};
use jinn_session_lifecycle_msg::{
    CloseSession, SessionCwdChanged, SessionTeardownFinished, SessionTeardownStarted,
    SetSessionCwd, TeardownSessionTree,
};
use jinn_session_msg::MarkSessionInteracted;
use jinn_session_store_msg::{
    ArchiveSession, ArchiveSessionTree, PersistSession, SessionForkRequested, SessionLoadRequested,
    SetSessionLibrary,
};
use jinn_slices::bus::BusService;
use jinn_webui2_msg::{
    ClientMsg, ClipRefBody, CwdVerdict, EntryEnvelope, ServerMsg, SessionMetaBody, SessionsBody,
    TranscriptTailBody,
};

use crate::{
    actions,
    connections::ConnectionRegistry,
    outbound::OutboundHandle,
    protocol::{Reply, dispatch},
    revision::RevisionTracker,
};

/// A handle over a recording bus and a fresh state, with nothing spawned.
struct Harness {
    handle: OutboundHandle,
    audit: jinn_slices::bus::BusAudit,
    state: State,
    /// The listener-origin slot the dash's canvas link is built from; a
    /// test fills it to stand in for a bound listener.
    origin: std::sync::Arc<std::sync::OnceLock<String>>,
    /// The asking connection's cancel flag. A harness is one connection,
    /// so one flag serves every dispatch the test makes, as the reader
    /// would hand the real one to each of a connection's dispatches.
    jump_cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Delivers an override change the way production does: the handler marks
/// the session dirty, then the flush tick reconciles it once. Tests call
/// this so they exercise the coalesced path rather than the free `reconcile`.
fn override_change_reaches_page(handle: &OutboundHandle, msg: &ContextOverrideChanged) {
    let mut dirty = std::collections::HashSet::new();
    crate::outbound::context_override_changed(&mut dirty, handle, msg);
    for session_id in &dirty {
        crate::outbound::reconcile(handle, session_id);
    }
}

fn harness() -> Harness {
    harness_with_providers(empty_providers())
}

fn harness_with_providers(providers: jinn_provider_config::ProvidersConfig) -> Harness {
    harness_with(providers)
}

/// A harness over a registry seeded with the given providers.
fn harness_with(providers: jinn_provider_config::ProvidersConfig) -> Harness {
    harness_seeded(providers, &Seed::default())
}

/// What a harness pre-loads into the cells the picker rows read.
///
/// Every field is opt-in: a test that does not need personas or a
/// configured MCP server pays nothing for them, and a test that does
/// names exactly what it needs.
#[derive(Debug, Default, Clone)]
struct Seed {
    /// Personas placed in the persona catalog, as `(name, description,
    /// has_handoff_block)`.
    personas: Vec<(&'static str, &'static str, bool)>,
    /// MCP servers placed in the `[mcp]` config section, as `(name,
    /// command)`.
    mcp_servers: Vec<(&'static str, &'static str)>,
    /// Tools placed in the global tool registry, as `(name, description)`.
    tools: Vec<(&'static str, &'static str)>,
    /// Saved applets placed in the applets catalog cell, as `(id, title)`
    /// in the order given — the store actor's recency order is the test's
    /// to arrange.
    applets: Vec<(&'static str, &'static str)>,
    /// The applets server's serving phase folded into the picker cell: the
    /// resolved bind while serving, `None` while offline (the default).
    applets_serving: Option<&'static str>,
    /// Projects placed in `[[project.entry]]`.
    projects: Vec<jinn_preferences_config::schemas::ProjectConfig>,
    /// Lifecycles placed in `[[session_lifecycle.script]]`.
    lifecycles: Vec<jinn_preferences_config::schemas::SessionLifecycle>,
    /// Saved session profiles placed in `[[profile.entry]]`, by name.
    profiles: Vec<&'static str>,
}

/// A harness over a registry, a session store, and a pre-seeded set of
/// cells.
/// Builds the outbound actor's dependencies over a caller-chosen bus: the
/// catalog cells, the seeded config, and the state they read. Shared by
/// the recording harness (a bus that captures) and the spawned fixtures (a
/// real fabric) so both exercise one deps shape.
fn outbound_deps(
    bus: BusService,
    services: jinn_kernel::Services,
    seed: &Seed,
) -> (
    crate::outbound::OutboundActorDeps,
    State,
    std::sync::Arc<std::sync::OnceLock<String>>,
) {
    // One `Slices`, registered with the catalog once, is both the registry
    // the cells are resolved from and the one the state carries: the
    // frontend and the session map each attach it, so `tool_registry()` on
    // the state resolves the very cell the seed writes. A bare
    // `State::new(AppState::default())` reads `None`, and every tool row
    // test would pass vacuously with no rows.
    let slices = jinn_slices::Slices::new();
    jinn_cell_catalog::register_all_cells(&slices);
    let app_state = jinn_kernel::AppState::default();
    app_state.frontend.attach_slices(slices.clone());
    app_state.session.attach_slices(slices.clone());
    let state = State::new(app_state);

    let provider_cell = slices
        .reader::<jinn_provider_selection_msg::ProviderCell>(
            &jinn_provider_selection_msg::provider_state_slot(),
        )
        .expect("the catalog registers the provider slot");
    let work_time_cell = slices
        .reader::<jinn_work_time_msg::WorkingTimeState>(&jinn_work_time_msg::work_time_slot())
        .expect("the catalog registers the work-time slot");
    let personas_cell = slices
        .reader::<jinn_persona_msg::Personas>(&jinn_persona_msg::personas_slot())
        .expect("the catalog registers the persona slot");
    let mcp_runtime_cell = slices
        .reader::<jinn_mcp_msg::McpRuntimeState>(&jinn_mcp_msg::mcp_runtime_slot())
        .expect("the catalog registers the MCP runtime slot");
    let registry_cell = slices
        .reader::<jinn_tools_msg::ToolRegistry>(&jinn_tools_msg::tools_registry_slot())
        .expect("the catalog registers the tool registry slot");
    let applets_catalog_cell = slices
        .reader::<jinn_applets_msg::AppletsCatalog>(&jinn_applets_msg::applets_catalog_slot())
        .expect("the catalog registers the applets catalog slot");
    let applets_picker_cell = slices
        .reader::<jinn_applets_msg::AppletsPickerState>(&jinn_applets_msg::applets_picker_slot())
        .expect("the catalog registers the applets picker slot");
    let market_cell =
        slices
            .reader::<jinn_model_market_msg::MarketDataState>(
                &jinn_model_market_msg::market_data_slot(),
            )
            .expect("the catalog registers the model-market data slot");
    let session_picker_cell = slices
        .reader::<jinn_session_store_msg::SessionPickerState>(
            &jinn_session_store_msg::session_picker_slot(),
        )
        .expect("the catalog registers the session picker slot");

    seed_personas(&personas_cell, &seed.personas);
    seed_tools(&registry_cell, &seed.tools);
    seed_applets(
        &applets_catalog_cell,
        &applets_picker_cell,
        &seed.applets,
        seed.applets_serving,
    );
    // One services: the config the seed writes is the config the handle
    // reads. A second `TestServices` would hand the handle a different
    // layer and every MCP row would read as unconfigured.
    seed_mcp_servers(&services.config, &seed.mcp_servers);
    if !seed.projects.is_empty() {
        services
            .config
            .put_list::<jinn_preferences_config::schemas::ProjectConfig>(&seed.projects)
            .expect("the test config accepts the project list");
    }
    if !seed.lifecycles.is_empty() {
        services
            .config
            .put_list::<jinn_preferences_config::schemas::SessionLifecycle>(&seed.lifecycles)
            .expect("the test config accepts the lifecycle list");
    }
    if !seed.profiles.is_empty() {
        let profiles = seed
            .profiles
            .iter()
            .map(|name| profile_entry(name, "openrouter/a/dear"))
            .collect::<Vec<_>>();
        services
            .config
            .put_list::<jinn_preferences_config::schemas::ProfileEntryConfig>(&profiles)
            .expect("the test config accepts the profile list");
    }

    let origin: std::sync::Arc<std::sync::OnceLock<String>> = std::sync::Arc::default();
    (
        crate::outbound::OutboundActorDeps {
            state: state.clone(),
            bus,
            connections: ConnectionRegistry::default(),
            canvas_connections: crate::connections::CanvasConnectionRegistry::default(),
            revisions: RevisionTracker::default(),
            settles: crate::settle::SettleTracker::default(),
            config: services.config.clone(),
            origin: std::sync::Arc::clone(&origin),
            services,
            provider_cell,
            work_time_cell,
            personas_cell,
            mcp_runtime_cell,
            applets_catalog_cell,
            applets_picker_cell,
            market_cell,
            push: crate::push::notify::PushSender {
                store: crate::push::store::PushStore::in_memory(),
                contact: "mailto:test@example.com".to_owned(),
            },
            session_picker_cell,
        },
        state,
        origin,
    )
}

fn harness_seeded(providers: jinn_provider_config::ProvidersConfig, seed: &Seed) -> Harness {
    let (bus, audit) = BusService::new_recording();
    let services = jinn_kernel::TestServices::builder()
        .providers(providers)
        .build();
    let (deps, state, origin) = outbound_deps(bus, services, seed);
    let handle = OutboundHandle::new(deps);

    Harness {
        handle,
        audit,
        state,
        origin,
        jump_cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

fn seed_applets(
    catalog_cell: &jinn_slices::TypedCell<jinn_applets_msg::AppletsCatalog>,
    picker_cell: &jinn_slices::TypedCell<jinn_applets_msg::AppletsPickerState>,
    applets: &[(&'static str, &'static str)],
    serving: Option<&str>,
) {
    catalog_cell.update(|cell| {
        cell.entries = applets
            .iter()
            .map(|(id, title)| jinn_applets_msg::AppletEntry {
                id: (*id).to_owned(),
                title: (*title).to_owned(),
                created_at: String::new(),
            })
            .collect();
    });
    picker_cell.update(|cell| cell.apply_serving(serving.is_some(), serving.unwrap_or("")));
}

/// A harness with the given saved applets in the catalog and the applets
/// server serving at `bind` (`None` for offline).
fn harness_with_applets(
    applets: &[(&'static str, &'static str)],
    serving: Option<&'static str>,
) -> Harness {
    harness_seeded(
        empty_providers(),
        &Seed {
            applets: applets.to_vec(),
            applets_serving: serving,
            ..Seed::default()
        },
    )
}

/// Seeds the persona catalog with the given personas.
fn seed_personas(
    cell: &jinn_slices::TypedCell<jinn_persona_msg::Personas>,
    entries: &[(&str, &str, bool)],
) {
    if entries.is_empty() {
        return;
    }
    let seeded = personas_entries(entries);
    cell.update(|catalog| catalog.replace_entries(seeded));
}

/// The seeded personas as catalog entries, name-sorted — the order the
/// real scan produces, so a seeded catalog reads like a scanned one.
fn personas_entries(entries: &[(&str, &str, bool)]) -> Vec<jinn_slices::Persona> {
    let mut personas: Vec<jinn_slices::Persona> = entries
        .iter()
        .map(|(name, description, has_block)| jinn_slices::Persona {
            name: (*name).to_owned(),
            description: (*description).to_owned(),
            body: format!("You are {name}."),
            handoff_prompt: if *has_block {
                "<compaction>x</compaction>"
            } else {
                ""
            }
            .to_owned(),
        })
        .collect();
    personas.sort_by(|a, b| a.name.cmp(&b.name));
    personas
}

/// Seeds the global tool registry with the given tools.
fn seed_tools(cell: &jinn_slices::TypedCell<jinn_tools_msg::ToolRegistry>, tools: &[(&str, &str)]) {
    if tools.is_empty() {
        return;
    }
    cell.update(|registry| {
        registry
            .global
            .extend(tools.iter().map(|(name, description)| {
                (
                    (*name).to_owned(),
                    jinn_core_types::ToolDefinition {
                        name: (*name).to_owned(),
                        description: (*description).to_owned(),
                        parameters: serde_json::json!({ "type": "object" }),
                        prompt_snippet: None,
                        prompt_guidelines: Vec::new(),
                        server_tool_type: None,
                    },
                )
            }));
    });
}

/// Seeds the `[mcp]` config section with the given servers.
fn seed_mcp_servers(config: &jinn_config::ConfigLayer, servers: &[(&str, &str)]) {
    if servers.is_empty() {
        return;
    }
    let configured = jinn_preferences_config::schemas::mcp::McpServersConfig(
        servers
            .iter()
            .map(|(name, command)| {
                (
                    (*name).to_owned(),
                    jinn_preferences_config::schemas::mcp::McpServerConfig {
                        command: Some((*command).to_owned()),
                        ..Default::default()
                    },
                )
            })
            .collect(),
    );
    config
        .put::<jinn_preferences_config::schemas::mcp::McpServersConfig>(&configured)
        .expect("the test config accepts the mcp section");
}

fn active_id(state: &State) -> jinn_core_types::SessionId {
    state.read().session.active_session_id().clone()
}

fn push(state: &State, entry: ChatEntry) {
    state.write().session.active_session_mut().push_entry(entry);
}

/// Records the active session's tail as delivered — what a snapshot reply
/// does for the page it answers.
fn mark_tail_delivered(h: &Harness) {
    let session_id = active_id(&h.state);
    let window = {
        let guard = h.state.read();
        let session = guard.session.active_session();
        crate::page::tail(session.history())
    };
    h.handle.mark_delivered(&session_id, &window);
}

// ---------------------------------------------------------------------------
// Send
// ---------------------------------------------------------------------------

/// Sends one message the way the page does, and fails the test when the
/// server refuses it: every caller here is exercising an action that must
/// succeed. The one refusal under test sends its message by hand.
async fn say(h: &Harness, msg: ClientMsg) {
    let reply = dispatch(msg, &h.handle, &h.jump_cancelled).await;
    assert!(
        !reply
            .frames
            .iter()
            .any(|frame| matches!(frame, ServerMsg::Error(_))),
        "the server refused: {reply:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn send_publishes_mark_interacted_before_enqueue() {
    // Given an idle session.
    let h = harness();

    // When the page sends a message.
    say(
        &h,
        ClientMsg::Send {
            text: "hello".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
    )
    .await;

    // Then the session is marked interacted first and the message enqueued second.
    assert_eq!(
        h.audit.names(),
        ["MarkSessionInteracted", "EnqueueUserMessage"]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn send_enqueues_the_text_as_a_user_entry() {
    // Given an idle session.
    let h = harness();

    // When the page sends a message.
    say(
        &h,
        ClientMsg::Send {
            text: "hello".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
    )
    .await;

    // Then the enqueued entry is a user entry carrying that text.
    let enqueued = h.audit.of_type::<EnqueueUserMessage>();
    assert_eq!(enqueued.len(), 1);
    assert_eq!(enqueued[0].entry.prompt_text(), Some("hello"));
}

#[rstest::rstest]
#[tokio::test]
async fn send_enqueues_on_the_active_session() {
    // Given an idle session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page sends a message.
    say(
        &h,
        ClientMsg::Send {
            text: "hello".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
    )
    .await;

    // Then both messages name the active session.
    let ids = h
        .audit
        .of_type::<EnqueueUserMessage>()
        .iter()
        .map(|m| m.session_id.clone())
        .chain(
            h.audit
                .of_type::<MarkSessionInteracted>()
                .iter()
                .map(|m| m.session_id.clone()),
        )
        .collect::<Vec<_>>();
    assert!(ids.iter().all(|published| *published == id));
}

#[rstest::rstest]
#[tokio::test]
async fn send_while_busy_is_refused_with_an_error() {
    // Given a session running a turn.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page sends a message.
    let reply = dispatch(
        ClientMsg::Send {
            text: "hello".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told the session is busy.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
}

#[rstest::rstest]
#[tokio::test]
async fn send_while_busy_publishes_nothing() {
    // Given a session running a turn.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page sends a message — by hand, since this is the one
    // refusal under test and `say` fails on a refused message.
    let reply = dispatch(
        ClientMsg::Send {
            text: "hello".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then nothing reaches the bus: the refusal is a reply to the page, not
    // a message to the session.
    assert_eq!(h.audit.names(), Vec::<&str>::new());
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
}

#[rstest::rstest]
#[tokio::test]
async fn send_of_blank_text_is_refused() {
    // Given an idle session.
    let h = harness();

    // When the page sends only whitespace.
    let reply = dispatch(
        ClientMsg::Send {
            text: "   ".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told the message is empty.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
}

// ---------------------------------------------------------------------------
// Queue
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn queue_while_busy_still_enqueues() {
    // Given a session running a turn.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page queues a message.
    say(
        &h,
        ClientMsg::Queue {
            text: "next".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
    )
    .await;

    // Then the message is enqueued, exactly as an idle send would.
    assert_eq!(
        h.audit.names(),
        ["MarkSessionInteracted", "EnqueueUserMessage"]
    );
}

// ---------------------------------------------------------------------------
// Cancel
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn cancel_publishes_cancel_turn_draining_to_input() {
    // Given a session running a turn.
    let h = harness();

    // When the page cancels.
    say(&h, ClientMsg::Cancel).await;

    // Then the terminal's own cancel is published.
    let cancels = h.audit.of_type::<CancelTurn>();
    assert_eq!(cancels.len(), 1);
    assert!(cancels[0].drain_buffers_to_input);
}

// ---------------------------------------------------------------------------
// Activate
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn activate_switches_the_active_session() {
    // Given two loaded sessions.
    let h = harness();
    let second = jinn_core_types::SessionId::new();
    h.state.write().session.get_or_create(&second);

    // When the page activates the second.
    say(
        &h,
        ClientMsg::ActivateSession {
            session_id: second.clone(),
        },
    )
    .await;

    // Then it is the instance's active session.
    assert_eq!(*h.state.read().session.active_session_id(), second);
}

#[rstest::rstest]
#[tokio::test]
async fn activate_of_a_session_not_in_memory_publishes_the_load_request() {
    // Given an id no in-memory session carries — an archived one, on disk.
    let h = harness();

    // When the page asks to activate it.
    let reply = dispatch(
        ClientMsg::ActivateSession {
            session_id: jinn_core_types::SessionId::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the load is requested for the store to read, and the handler
    // answers nothing itself.
    let loads = h.audit.of_type::<SessionLoadRequested>();
    assert_eq!(loads.len(), 1);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn activate_replies_with_no_frame() {
    // Given two loaded sessions.
    let h = harness();
    let second = jinn_core_types::SessionId::new();
    h.state.write().session.get_or_create(&second);

    // When the page activates the second.
    let reply = dispatch(
        ClientMsg::ActivateSession { session_id: second },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the handler answers nothing: the snapshot is the outbound
    // actor's push, on the store's own event.
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn activate_publishes_a_load_request_without_a_width() {
    // Given two loaded sessions.
    let h = harness();
    let second = jinn_core_types::SessionId::new();
    h.state.write().session.get_or_create(&second);

    // When the page activates the second.
    say(
        &h,
        ClientMsg::ActivateSession {
            session_id: second.clone(),
        },
    )
    .await;

    // Then the store is asked to load it, with no content width.
    let loads = h.audit.of_type::<SessionLoadRequested>();
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0].session_id, second);
    assert_eq!(loads[0].content_width, None);
}

// ---------------------------------------------------------------------------
// Switch model
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn switch_model_publishes_provider_switch_then_last_model() {
    // Given a session.
    let h = harness();

    // When the page picks a model.
    say(
        &h,
        ClientMsg::SwitchModel {
            provider_id: "ollama/llama3".to_owned(),
        },
    )
    .await;

    // Then the switch is requested and the last model recorded, in that order.
    assert_eq!(h.audit.names(), ["ProviderSwitch", "UpdateAppState"]);
}

#[rstest::rstest]
#[tokio::test]
async fn switch_model_does_not_write_the_model_synchronously() {
    // Given a session with no model.
    let h = harness();

    // When the page picks a model.
    say(
        &h,
        ClientMsg::SwitchModel {
            provider_id: "ollama/llama3".to_owned(),
        },
    )
    .await;

    // Then the session's model is unchanged — it arrives with ProviderSwitched.
    assert_eq!(
        h.state.read().session.active_session().model_selection(),
        &ModelSelection::default()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn switch_model_records_the_picked_id_as_a_single_selection() {
    // Given a session.
    let h = harness();

    // When the page picks a model.
    say(
        &h,
        ClientMsg::SwitchModel {
            provider_id: "ollama/llama3".to_owned(),
        },
    )
    .await;

    // Then both messages carry it as a single-model selection.
    let switches = h.audit.of_type::<ProviderSwitch>();
    assert_eq!(
        switches[0].provider_id,
        ModelSelection::Single("ollama/llama3".to_owned())
    );
    assert_eq!(h.audit.of_type::<UpdateAppState>().len(), 1);
}

// ---------------------------------------------------------------------------
// Rename
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn rename_writes_the_trimmed_title() {
    // Given a session.
    let h = harness();

    // When the page renames it.
    say(
        &h,
        ClientMsg::Rename {
            title: "  Road trip  ".to_owned(),
        },
    )
    .await;

    // Then the session's title is the trimmed text.
    assert_eq!(
        h.state.read().session.active_session().title(),
        Some("Road trip")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn rename_replies_with_the_new_title() {
    // Given a session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page renames it.
    let reply = dispatch(
        ClientMsg::Rename {
            title: "  Road trip ".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told the session's new title, trimmed.
    assert!(matches!(
        reply.frames.as_slice(),
        [ServerMsg::Title(body)]
            if body.session_id == id && body.title == "Road trip"
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn rename_publishes_a_persist_for_the_session() {
    // Given a session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page renames it.
    say(
        &h,
        ClientMsg::Rename {
            title: "Road trip".to_owned(),
        },
    )
    .await;

    // Then the store is asked to persist exactly that session.
    let persists = h.audit.of_type::<PersistSession>();
    assert_eq!(persists.len(), 1);
    assert_eq!(persists[0].session_id, id);
}

#[rstest::rstest]
#[tokio::test]
async fn rename_to_blank_is_refused_and_leaves_the_title() {
    // Given a session with a title.
    let h = harness();
    let id = active_id(&h.state);
    if let Some(session) = h.state.write().session.get_mut(&id) {
        session.set_title("Keep".to_owned());
    }

    // When the page renames it to whitespace.
    let reply = dispatch(
        ClientMsg::Rename {
            title: "  ".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and the title is untouched.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(
        h.state.read().session.active_session().title(),
        Some("Keep")
    );
}

// ---------------------------------------------------------------------------
// Hello
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn hello_on_a_fresh_page_answers_a_snapshot() {
    // Given a session with a transcript.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the snapshot's tail carries the transcript.
    let (_, _, tail) = snapshot_parts(&reply.frames);
    let tail = tail.expect("a session is active, so the snapshot carries a tail");
    assert_eq!(tail.entries.len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn hello_on_a_fresh_page_carries_the_context_figure() {
    // Given a session with a transcript, and no tick having run yet.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the header carries the figure, so the bar is whole on arrival
    // with no tick to wait for — the bug left an idle session's bar empty.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_ne!(meta.context_label, "");
}

#[rstest::rstest]
#[tokio::test]
async fn a_snapshot_seeds_the_tick_so_an_idle_tick_is_silent_until_the_figure_changes() {
    // Given a session on a windowed model with an empty prompt, and a page
    // whose hello answered a snapshot carrying the figure.
    let mut page = connected_page();
    seed_window(&page.handle);
    put_session_on_empty_window(&page);
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &page.handle,
        &page.jump_cancelled,
    )
    .await;
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.context_label, "0.0%/200k");

    // When a tick runs with nothing changed, and then the figure changes and
    // another tick runs.
    let idle = flush_frames(&mut page);
    put_session_at_half_window(&page);
    let changed = flush_frames(&mut page);

    // Then the idle tick said nothing and the changed one pushed the new
    // figure: the snapshot seeded the baseline the tick diffs against.
    assert!(
        status_frames(&idle).is_empty(),
        "the snapshot already told the page: {idle:?}"
    );
    let status = status_frames(&changed);
    let [(_, label)] = status.as_slice() else {
        unreachable!("one frame for the changed figure: {changed:?}");
    };
    assert_eq!(label, "50.0%/200k");
}

#[rstest::rstest]
#[tokio::test]
async fn hello_with_a_matching_cursor_and_revision_sends_only_later_entries() {
    // Given a page that saw the first of two entries at the current revision.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));
    let cursor = active_last_entry_id(&h.state);
    let revision = h.handle.revision(&active_id(&h.state));
    push(&h.state, ChatEntry::user("two"));

    // When it reconnects naming both.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: Some(cursor),
            revision: Some(revision),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then it receives the second entry alone, at its live index.
    let [ServerMsg::EntryUpsert(upsert), ..] = reply.frames.as_slice() else {
        unreachable!("a resumable hello answers upserts");
    };
    assert_eq!(upsert.index, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn hello_with_a_cursor_at_the_newest_entry_answers_current() {
    // Given a page that saw the only entry at the current revision, and
    // nothing has arrived since.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));
    let cursor = active_last_entry_id(&h.state);
    let revision = h.handle.revision(&active_id(&h.state));

    // When it reconnects naming both.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: Some(cursor),
            revision: Some(revision),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer is the "current" frame alone, never silence.
    let [ServerMsg::Current, ..] = reply.frames.as_slice() else {
        unreachable!("a hello that missed nothing answers current");
    };
}

#[rstest::rstest]
#[tokio::test]
async fn hello_with_a_gap_answers_upserts_and_no_current_frame() {
    // Given a page that saw the first of two entries at the current revision.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));
    let cursor = active_last_entry_id(&h.state);
    let revision = h.handle.revision(&active_id(&h.state));
    push(&h.state, ChatEntry::user("two"));

    // When it reconnects naming both.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: Some(cursor),
            revision: Some(revision),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer is exactly the missed entry, with no "current" frame.
    let [ServerMsg::EntryUpsert(_), ..] = reply.frames.as_slice() else {
        unreachable!("a hello with a gap answers one upsert per missed entry");
    };
}

#[rstest::rstest]
#[tokio::test]
async fn hello_with_a_stale_revision_answers_a_snapshot() {
    // Given a page whose revision predates an in-place rewrite of the history.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));
    let cursor = active_last_entry_id(&h.state);
    h.handle.bump(&active_id(&h.state));

    // When it reconnects with the old revision.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: Some(cursor),
            revision: Some(0),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then it receives the whole transcript rather than a guess.
    let (_, _, tail) = snapshot_parts(&reply.frames);
    assert!(tail.is_some());
}

#[rstest::rstest]
#[tokio::test]
async fn hello_with_an_unknown_cursor_answers_a_snapshot() {
    // Given a page naming an entry the session no longer holds.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));

    // When it reconnects.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: Some(jinn_core_types::ChatEntryId::new()),
            revision: Some(0),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then it receives the whole transcript.
    let (_, _, tail) = snapshot_parts(&reply.frames);
    assert!(tail.is_some());
}

#[rstest::rstest]
#[tokio::test]
async fn hello_snapshot_reports_hydration_while_startup_loads_are_outstanding() {
    // Given an instance whose startup hydration is still running.
    let h = harness();
    h.state.write().session.begin_startup_hydration();

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the session lists say the saved sessions are still loading.
    let (sessions, _, _) = snapshot_parts(&reply.frames);
    assert!(sessions.hydrating);
}

#[rstest::rstest]
#[tokio::test]
async fn hello_snapshot_reports_hydration_finished_once_it_is() {
    // Given an instance whose startup hydration is not running.
    let h = harness();

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the session lists say nothing is loading.
    let (sessions, _, _) = snapshot_parts(&reply.frames);
    assert!(!sessions.hydrating);
}

/// Pushes `count` user entries onto the active session, so its history
/// runs past one page.
fn push_many(state: &State, count: usize) {
    for i in 0..count {
        push(state, ChatEntry::user(format!("entry {i}")));
    }
}

#[rstest::rstest]
#[tokio::test]
async fn hello_on_a_fresh_page_carries_the_newest_entries_up_to_one_page() {
    // Given a session whose history runs past one page.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 50);

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the tail carries one page of the newest entries.
    let (_, _, tail) = snapshot_parts(&reply.frames);
    let tail = tail.expect("a session is active, so the snapshot carries a tail");
    assert_eq!(tail.entries.len(), jinn_webui2_msg::TAIL_MAX_ENTRIES);
    assert_eq!(tail.entries_before, 50);
}

#[rstest::rstest]
#[tokio::test]
async fn hello_on_a_fresh_page_carries_the_oldest_entry_of_the_tail_at_index_zero_of_the_frame() {
    // Given a session whose history runs past one page.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 50);

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the tail's first entry is history entry 50, and its last is the newest.
    let (_, _, tail) = snapshot_parts(&reply.frames);
    let tail = tail.expect("a session is active, so the snapshot carries a tail");
    let texts = tail
        .entries
        .iter()
        .map(EntryEnvelope::entry_text)
        .collect::<Vec<_>>();
    assert_eq!(texts.first().copied(), Some("entry 50"));
    assert_eq!(texts.last().copied(), Some("entry 249"));
}

#[rstest::rstest]
#[tokio::test]
async fn hello_with_a_cursor_more_than_one_page_behind_answers_a_snapshot() {
    // Given a page that saw the first entry, while the session grew past a page since.
    let h = harness();
    push(&h.state, ChatEntry::user("one"));
    let cursor = active_last_entry_id(&h.state);
    let revision = h.handle.revision(&active_id(&h.state));
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 1);

    // When it reconnects naming the current revision and a cursor now more than a page old.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: Some(cursor),
            revision: Some(revision),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then it receives the bounded tail, never a replay of the gap.
    let (_, _, tail) = snapshot_parts(&reply.frames);
    assert!(tail.is_some());
}

// ---------------------------------------------------------------------------
// Older pages
// ---------------------------------------------------------------------------

/// Sends a `MoreEntries` for the oldest entry the page holds.
async fn more_before(h: &Harness, before: &jinn_core_types::ChatEntryId) -> Reply {
    dispatch(
        ClientMsg::MoreEntries {
            before: before.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await
}

/// The texts of one page reply's entries, in history order, together with
/// how many entries precede the page.
fn page_texts(reply: &Reply) -> (Vec<&str>, usize) {
    let [ServerMsg::EntriesPage(page)] = reply.frames.as_slice() else {
        unreachable!("a MoreEntries reply is one EntriesPage");
    };
    let texts = page.entries.iter().map(EntryEnvelope::entry_text).collect();
    (texts, page.entries_before)
}

#[rstest::rstest]
#[tokio::test]
async fn more_entries_returns_the_page_before_the_oldest_held_entry() {
    // Given a page that holds the tail of a 250-entry history.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 50);

    // When it asks for the entries before history entry 50, the tail's oldest.
    let before = h.state.read().session.active_session().history()[50]
        .id
        .clone();
    let reply = more_before(&h, &before).await;

    // Then it receives entries 0–49, with nothing before them.
    let (texts, before_count) = page_texts(&reply);
    assert_eq!(texts.first().copied(), Some("entry 0"));
    assert_eq!(texts.last().copied(), Some("entry 49"));
    assert_eq!(before_count, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn more_entries_names_how_many_entries_precede_the_page() {
    // Given a page that holds the tail of a 650-entry history.
    let h = harness();
    push_many(&h.state, 3 * jinn_webui2_msg::TAIL_MAX_ENTRIES + 50);

    // When it asks for the entries before history entry 450, the tail's oldest.
    let before = h.state.read().session.active_session().history()[450]
        .id
        .clone();
    let reply = more_before(&h, &before).await;

    // Then the page says 250 entries precede it.
    let (_, before_count) = page_texts(&reply);
    assert_eq!(before_count, 250);
}

#[rstest::rstest]
#[tokio::test]
async fn more_entries_is_refused_for_the_sessions_first_entry() {
    // Given a session whose first entry is what the page names.
    let h = harness();
    push_many(&h.state, 3);

    // When the page asks for entries before history entry 0.
    let first = h.state.read().session.active_session().history()[0]
        .id
        .clone();
    let reply = more_before(&h, &first).await;

    // Then the answer is a refusal, not a page.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected a refusal, got {:?}", reply.frames);
    };
    assert_eq!(error.message, "no older entries");
}

#[rstest::rstest]
#[tokio::test]
async fn more_entries_is_refused_for_an_entry_of_another_session() {
    // Given a session, and an entry that belongs to no session it holds.
    let h = harness();
    push_many(&h.state, 3);

    // When the page asks for entries before that foreign id.
    let reply = more_before(&h, &jinn_core_types::ChatEntryId::new()).await;

    // Then the answer is a refusal.
    let [ServerMsg::Error(_)] = reply.frames.as_slice() else {
        panic!("expected a refusal, got {:?}", reply.frames);
    };
}

fn active_last_entry_id(state: &State) -> jinn_core_types::ChatEntryId {
    state
        .read()
        .session
        .active_session()
        .history()
        .last()
        .map(|e| e.id.clone())
        .expect("history has an entry")
}

// ---------------------------------------------------------------------------
// Stored-session picker
// ---------------------------------------------------------------------------

fn summary(title: &str) -> jinn_session_store_msg::SessionSummary {
    jinn_session_store_msg::SessionSummary {
        session_id: jinn_core_types::SessionId::new(),
        title: title.to_owned(),
        updated_at: jiff::Timestamp::UNIX_EPOCH,
        created_at: jiff::Timestamp::UNIX_EPOCH,
        session_state: jinn_session_store_msg::SessionState::Loaded,
        in_library: false,
        is_bot: false,
        is_snapshot: false,
        parent_session: None,
        project: None,
    }
}

/// A summary forked from `parent`, so the tree nests it.
fn child_of(
    parent: &jinn_core_types::SessionId,
    title: &str,
) -> jinn_session_store_msg::SessionSummary {
    let mut summary = summary(title);
    summary.parent_session = Some(parent.clone());
    summary
}

/// A summary last modified at a given Unix-second offset, so tree order
/// can be pinned rather than left to equal timestamps.
/// A summary with a chosen id, so a child's `parent_session` can name a
/// row that really is in the list.
fn with_id(id: jinn_core_types::SessionId, title: &str) -> jinn_session_store_msg::SessionSummary {
    let mut summary = summary(title);
    summary.session_id = id;
    summary
}

fn at(
    mut summary: jinn_session_store_msg::SessionSummary,
    secs: i64,
) -> jinn_session_store_msg::SessionSummary {
    summary.updated_at = jiff::Timestamp::from_second(secs).expect("a valid second");
    summary
}

/// Builds the tree entries the way the picker's handler does, then asks
/// for the rows a filter yields.
fn tree_rows(
    summaries: Vec<jinn_session_store_msg::SessionSummary>,
    filter: &str,
) -> Vec<jinn_webui2_msg::PickerRowBody> {
    let entries =
        jinn_session_store_msg::session_tree_entries(summaries, &jinn_theme::default_theme());
    crate::actions::session_tree_rows(entries, filter)
}

fn titles(rows: &[jinn_webui2_msg::PickerRowBody]) -> Vec<&str> {
    rows.iter().map(|row| row.title.as_str()).collect()
}

fn depths(rows: &[jinn_webui2_msg::PickerRowBody]) -> Vec<usize> {
    rows.iter().map(|row| row.depth).collect()
}

#[rstest::rstest]
#[test]
fn picker_filter_keeps_only_titles_that_match() {
    // Given stored sessions with mixed titles.
    let stored = vec![
        summary("jinn work"),
        summary("groceries"),
        summary("jinn plans"),
    ];

    // When the picker is filtered to "jinn".
    let rows = tree_rows(stored, "jinn");

    // Then only the jinn titles remain, strongest match first.
    assert_eq!(titles(&rows), ["jinn work", "jinn plans"]);
}

#[rstest::rstest]
#[test]
fn picker_ranks_the_closer_title_match_first() {
    // Given a title that starts with the filter and one that merely contains it.
    let stored = vec![summary("my jinn notes"), summary("jinn work")];

    // When the picker is filtered to "jinn".
    let rows = tree_rows(stored, "jinn");

    // Then the prefix match ranks first.
    assert_eq!(titles(&rows), ["jinn work", "my jinn notes"]);
}

#[rstest::rstest]
#[test]
fn picker_filter_with_a_space_ands_each_term() {
    // Given three sessions, only one of which holds both words.
    let stored = vec![
        summary("jinn work"),
        summary("jinn plans"),
        summary("garden work"),
    ];

    // When the picker is filtered to "jinn work".
    let rows = tree_rows(stored, "jinn work");

    // Then only the session holding both terms is listed.
    assert_eq!(titles(&rows), ["jinn work"]);
}

#[rstest::rstest]
#[test]
fn picker_with_an_empty_filter_keeps_every_session() {
    // Given three stored sessions.
    let stored = vec![summary("one"), summary("two"), summary("three")];

    // When the picker is unfiltered.
    let rows = tree_rows(stored, "");

    // Then all three are listed.
    assert_eq!(rows.len(), 3);
}

#[rstest::rstest]
#[test]
fn picker_row_carries_the_stored_state_and_parent() {
    // Given an archived session forked from another.
    let parent = jinn_core_types::SessionId::new();
    let mut archived = child_of(&parent, "child");
    archived.session_state = jinn_session_store_msg::SessionState::Archived;

    // When the picker lists it.
    let rows = tree_rows(vec![summary("parent"), archived], "");

    // Then the row says so.
    assert!(matches!(
        rows.as_slice(),
        [_, jinn_webui2_msg::PickerRowBody { state, parent_id: Some(p), .. }]
            if *state == jinn_session_store_msg::SessionState::Archived && *p == parent
    ));
}

#[rstest::rstest]
#[test]
fn picker_nests_a_forked_session_under_its_parent() {
    // Given a session forked from another.
    let parent = jinn_core_types::SessionId::new();
    let child = child_of(&parent, "the child");

    // When the picker is unfiltered.
    let rows = tree_rows(vec![child, with_id(parent, "the parent")], "");

    // Then the child is one level under a root, right after its parent.
    assert_eq!(titles(&rows), ["the parent", "the child"]);
    assert_eq!(depths(&rows), [0, 1]);
}

#[rstest::rstest]
#[test]
fn picker_keeps_the_parent_of_a_child_only_match() {
    // Given a child whose title alone matches the filter, under a parent
    // whose title does not.
    let parent = jinn_core_types::SessionId::new();
    let child = child_of(&parent, "needle in a child");
    let mut parent_summary = summary("unrelated parent");
    parent_summary.session_id = parent.clone();

    // When the picker is filtered to the child's word.
    let rows = tree_rows(vec![parent_summary, child], "needle");

    // Then the parent is listed above its matching child, unhighlighted.
    assert_eq!(titles(&rows), ["unrelated parent", "needle in a child"]);
    assert_eq!(depths(&rows), [0, 1]);
    assert!(rows[0].title_runs.iter().all(|run| !run.matched));
}

#[rstest::rstest]
#[test]
fn picker_marks_the_letters_the_filter_hit_in_the_title() {
    // Given one stored session.
    let stored = vec![summary("jinn work")];

    // When the picker is filtered to "work".
    let rows = tree_rows(stored, "work");

    // Then exactly that word is the matched run.
    assert_eq!(
        rows[0]
            .title_runs
            .iter()
            .map(|run| (run.text.as_str(), run.matched))
            .collect::<Vec<_>>(),
        [("jinn ", false), ("work", true)]
    );
}

#[rstest::rstest]
#[test]
fn picker_title_runs_cut_on_grapheme_boundaries() {
    // Given a title with a multi-byte character the filter straddles.
    let stored = vec![summary("café notes")];

    // When the picker is filtered to "café".
    let rows = tree_rows(stored, "café");

    // Then the runs reassemble the title byte for byte.
    let joined: String = rows[0]
        .title_runs
        .iter()
        .map(|run| run.text.as_str())
        .collect();
    assert_eq!(joined, "café notes");
}

#[rstest::rstest]
#[test]
fn picker_ranks_the_tree_with_the_strongest_match_first() {
    // Given two trees whose best matches differ in strength, the weaker
    // one modified more recently.
    let parent_a = jinn_core_types::SessionId::new();
    let parent_b = jinn_core_types::SessionId::new();
    let stored = vec![
        at(with_id(parent_b.clone(), "zzz parent"), 20),
        at(child_of(&parent_b, "my jinn notes"), 20),
        at(with_id(parent_a.clone(), "jinn work"), 10),
        at(child_of(&parent_a, "other"), 10),
    ];

    // When the picker is filtered to "jinn".
    let rows = tree_rows(stored, "jinn");

    // Then the tree holding the prefix match ranks first.
    assert_eq!(titles(&rows), ["jinn work", "zzz parent", "my jinn notes"]);
}

#[rstest::rstest]
#[test]
fn picker_cap_keeps_whole_trees() {
    // Given more trees than the cap holds rows for: roots alternating with
    // one child each, so every tree is two rows.
    let stored: Vec<_> = (0..40)
        .flat_map(|i| {
            let parent = jinn_core_types::SessionId::new();
            let root = at(child_of(&parent, &format!("child {i}")), i + 1);
            let mut root_summary = at(summary(&format!("root {i}")), i + 1);
            root_summary.session_id = parent;
            vec![root_summary, root]
        })
        .collect();

    // When the picker is unfiltered.
    let rows = tree_rows(stored, "");

    // Then the cap lands on a tree boundary: 50 rows, and the last row a
    // root, never a parent shown without its child.
    assert_eq!(rows.len(), crate::actions::PICKER_ROW_CAP);
    // And no tree is cut: every depth-1 row is preceded by a root, so
    // every child kept has its parent kept too.
    assert!(
        rows.windows(2)
            .all(|pair| pair[1].depth == 0 || pair[0].depth == 0)
    );
}

#[rstest::rstest]
#[test]
fn picker_cap_cuts_a_single_tree_larger_than_the_cap() {
    // Given one root with more children than the cap holds.
    let parent = jinn_core_types::SessionId::new();
    let mut root = summary("the root");
    root.session_id = parent.clone();
    let stored: Vec<_> = std::iter::once(root)
        .chain((0..60).map(|i| at(child_of(&parent, &format!("child {i}")), i + 1)))
        .collect();

    // When the picker is unfiltered.
    let rows = tree_rows(stored, "");

    // Then the first cap-many rows of the tree are listed.
    assert_eq!(rows.len(), crate::actions::PICKER_ROW_CAP);
    assert_eq!(titles(&rows)[..2], ["the root", "child 59"]);
}

#[rstest::rstest]
#[test]
fn picker_row_carries_the_last_modified_time() {
    // Given a session modified at a known instant.
    let stored = vec![at(summary("timed"), 1_700_000_000)];

    // When the picker lists it.
    let rows = tree_rows(stored, "");

    // Then the row carries the store's own timestamp.
    assert_eq!(
        rows[0].updated_at,
        jiff::Timestamp::from_second(1_700_000_000).expect("a valid second")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_picker_push_of_an_empty_cell_carries_no_rows() {
    // Given a connected page that asked for rows, and a store that wrote
    // nothing into the picker cell.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    h.handle.remember_picker_filter("");
    install_picker_items(&h, Vec::new());
    crate::outbound::picker_entries_loaded(&h.handle);

    // Then one well-formed rows frame reaches the page, holding no rows.
    let frames = drain(&mut inbox);
    let [ServerMsg::PickerRows(body)] = frames.as_slice() else {
        unreachable!("the announcement pushes one rows frame");
    };
    assert_eq!(body.rows, Vec::new());
}

#[rstest::rstest]
#[tokio::test]
async fn picker_rows_publishes_the_load_command_and_replies_nothing() {
    // Given a page with the Archive picker open on no filter.
    let h = harness();

    // When it asks for rows.
    let reply = dispatch(
        ClientMsg::PickerRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the terminal's own load command is published, and the handler
    // answers nothing: the rows come back as a push.
    let loads = h
        .audit
        .of_type::<jinn_session_store_msg::LoadSessionPickerEntries>();
    assert_eq!(loads.len(), 1);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn picker_rows_remembers_the_filter_it_was_asked_in() {
    // Given a page with the Archive picker open.
    let h = harness();

    // When it asks for rows under a filter.
    let _ = dispatch(
        ClientMsg::PickerRows {
            filter: "notes".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then that filter is the one the store's announcement answers in.
    assert_eq!(h.handle.picker_filter().as_deref(), Some("notes"));
}

/// The entries the store would write into the picker cell for sessions
/// with the given titles — built by the msg crate's own builder, as the
/// store actor builds them.
fn picker_entries(titles: &[&str]) -> Vec<jinn_session_store_msg::SessionTreeEntry> {
    let summaries = titles.iter().map(|t| summary(t)).collect();
    jinn_session_store_msg::session_tree_entries(summaries, &jinn_theme::default_theme())
}

/// Puts entries into the picker cell, as the store actor does, and fires
/// the announcement that follows its write.
fn store_writes_picker_cell(h: &Harness, titles: &[&str]) {
    let entries = picker_entries(titles);
    install_picker_items(h, entries);
    crate::outbound::picker_entries_loaded(&h.handle);
}

/// Puts entries into the picker cell the way the store actor does: each
/// wrapped in the picker's item type, around an empty hook set.
fn install_picker_items(h: &Harness, entries: Vec<jinn_session_store_msg::SessionTreeEntry>) {
    let items = jinn_picker::make_items_with_hooks(entries, jinn_picker::PickerItemHooks::new());
    h.handle.session_picker_cell().update(|picker| {
        picker.tree.set_items(items);
    });
}

#[rstest::rstest]
#[tokio::test]
async fn the_picker_push_answers_in_the_filter_the_page_asked() {
    // Given a connected page that asked for rows under "alpha", and a store
    // that then wrote two sessions into the picker cell.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    h.handle.remember_picker_filter("alpha");
    store_writes_picker_cell(&h, &["alpha notes", "beta notes"]);

    // When the store's announcement is handled.
    // (run inside `store_writes_picker_cell`, right after the write)

    // Then one rows frame reaches the page, naming that filter, holding
    // only the matching session.
    let frames = drain(&mut inbox);
    let [ServerMsg::PickerRows(body)] = frames.as_slice() else {
        unreachable!("the announcement pushes one rows frame");
    };
    assert_eq!(body.filter, "alpha");
    assert_eq!(body.rows.len(), 1);
    assert_eq!(body.rows[0].title, "alpha notes");
}

#[rstest::rstest]
#[tokio::test]
async fn the_picker_push_ignores_the_filter_typed_into_the_terminals_own_tree() {
    // Given a page that asked for every row, and a picker cell whose own
    // tree carries filter text typed in the terminal.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    h.handle.remember_picker_filter("");
    install_picker_items(&h, picker_entries(&["alpha notes", "beta notes"]));
    h.handle
        .session_picker_cell()
        .update(|picker| picker.tree.insert_text("alpha"));

    // When the store's announcement is handled.
    crate::outbound::picker_entries_loaded(&h.handle);

    // Then the push holds every entry — the terminal's filter is not the
    // web's — and the page is not narrowed by it.
    let frames = drain(&mut inbox);
    let [ServerMsg::PickerRows(body)] = frames.as_slice() else {
        unreachable!("the announcement pushes one rows frame");
    };
    assert_eq!(body.rows.len(), 2);
}

#[rstest::rstest]
#[tokio::test]
async fn the_picker_push_stays_silent_while_no_page_has_asked() {
    // Given a connected page that has not opened the Archive picker, and a
    // store that writes the picker cell.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    store_writes_picker_cell(&h, &["alpha notes"]);

    // When the store's announcement is handled.
    // (run inside `store_writes_picker_cell`, right after the write)

    // Then nothing is pushed: there is no filter to answer in.
    assert!(drain(&mut inbox).is_empty());
}

// ---------------------------------------------------------------------------
// Model picker
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn model_rows_with_no_configured_providers_answers_no_rows() {
    // Given a registry with no providers.
    let h = harness();

    // When the page asks for the model picker's rows.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then it gets an empty, well-formed answer.
    let [ServerMsg::ModelRows(body)] = reply.frames.as_slice() else {
        unreachable!("a model-rows request answers model rows");
    };
    assert_eq!(body.rows, Vec::new());
}

/// Two providers whose model names share no letters with each other's
/// provider: a filter for one can only be satisfied by a real match.
/// A registry with nothing in it: the picker has no rows to offer.
fn empty_providers() -> jinn_provider_config::ProvidersConfig {
    jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::new(),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    }
}

fn two_providers() -> jinn_provider_config::ProvidersConfig {
    let entry = |model: &str| jinn_provider_config::ProviderEntry {
        backend: "sample".to_owned(),
        models: vec![model.to_owned()],
        base_url: None,
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    };
    jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::from([
            ("deepseek".to_owned(), entry("deepseek-chat")),
            ("aion".to_owned(), entry("aion-alpha")),
        ]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    }
}

/// The model names in a model-rows reply, in the order the page shows them.
fn model_names(reply: &crate::protocol::Reply) -> Vec<String> {
    let [ServerMsg::ModelRows(body)] = reply.frames.as_slice() else {
        unreachable!("a model-rows request answers model rows");
    };
    body.rows.iter().map(|row| row.model.clone()).collect()
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_with_an_empty_filter_name_every_provider() {
    // Given two configured providers.
    let h = harness_with_providers(two_providers());

    // When the page asks with no filter.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then both are offered.
    let mut names = model_names(&reply);
    names.sort();
    assert_eq!(names, vec!["aion-alpha", "deepseek-chat"]);
}

/// The first row's model runs, as (text, matched) pairs.
fn model_runs(reply: &crate::protocol::Reply) -> Vec<(String, bool)> {
    let [ServerMsg::ModelRows(body)] = reply.frames.as_slice() else {
        unreachable!("a model-rows request answers model rows");
    };
    body.rows[0]
        .model_runs
        .iter()
        .map(|run| (run.text.clone(), run.matched))
        .collect()
}

/// The first row's provider runs, as (text, matched) pairs.
fn provider_runs(reply: &crate::protocol::Reply) -> Vec<(String, bool)> {
    let [ServerMsg::ModelRows(body)] = reply.frames.as_slice() else {
        unreachable!("a model-rows request answers model rows");
    };
    body.rows[0]
        .provider_runs
        .iter()
        .map(|run| (run.text.clone(), run.matched))
        .collect()
}

/// The text of the matched runs in `runs`, concatenated.
fn matched_text(runs: &[(String, bool)]) -> String {
    runs.iter()
        .filter(|(_, matched)| *matched)
        .map(|(text, _)| text.as_str())
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_filter_keeps_only_the_matching_provider() {
    // Given two configured providers.
    let h = harness_with_providers(two_providers());

    // When the page filters for one of them.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: "deepseek".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only that provider's model is offered.
    assert_eq!(model_names(&reply), vec!["deepseek-chat"]);
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_filter_matches_the_provider_name_too() {
    // Given two configured providers, neither model named like its provider.
    let h = harness_with_providers(two_providers());

    // When the page filters by a provider's name.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: "aion".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then that provider's model is the one offered.
    assert_eq!(model_names(&reply), vec!["aion-alpha"]);
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_filter_with_a_space_ands_each_term() {
    // Given two configured providers, one whose model and provider share
    // no letters with the other's.
    let h = harness_with_providers(two_providers());

    // When the page filters for a model name and a provider name, separated
    // by a space — the way the terminal picker reads two terms.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: "aion alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the row satisfying both terms is offered.
    assert_eq!(model_names(&reply), vec!["aion-alpha"]);
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_rank_the_closer_match_first() {
    // Given a title-shaped pair: one model starting with the filter, one
    // merely containing it later.
    let entry = |model: &str| jinn_provider_config::ProviderEntry {
        backend: "sample".to_owned(),
        models: vec![model.to_owned()],
        base_url: None,
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    };
    let providers = jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::from([
            ("one".to_owned(), entry("gpt-4-turbo")),
            ("two".to_owned(), entry("my-gpt-4")),
        ]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let h = harness_with_providers(providers);

    // When the page filters for "gpt 4".
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: "gpt 4".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then both match, and the prefix match ranks first.
    assert_eq!(model_names(&reply), vec!["gpt-4-turbo", "my-gpt-4"]);
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_mark_the_letters_the_filter_hit_in_the_model() {
    // Given two configured providers.
    let h = harness_with_providers(two_providers());

    // When the page filters by part of a model's name.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: "chat".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then exactly those letters are the matched run of the model.
    assert_eq!(
        model_runs(&reply),
        vec![("deepseek-".to_owned(), false), ("chat".to_owned(), true),]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_mark_the_letters_the_filter_hit_in_the_provider() {
    // Given one provider whose name shares no letters with its model.
    let entry = |model: &str| jinn_provider_config::ProviderEntry {
        backend: "sample".to_owned(),
        models: vec![model.to_owned()],
        base_url: None,
        api_key_env: None,
        account: None,
        requires_key: false,
        extra_body: None,
        context_length: None,
        model_info: Vec::new(),
    };
    let providers = jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::from([("zephyr".to_owned(), entry("gpt-4"))]),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![],
    };
    let h = harness_with_providers(providers);

    // When the page filters by the provider's name.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: "zephyr".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the provider's whole name is the matched run, and the model is plain.
    assert_eq!(provider_runs(&reply), vec![("zephyr".to_owned(), true)]);
    assert_eq!(matched_text(&model_runs(&reply)), "");
}

#[rstest::rstest]
#[tokio::test]
async fn model_rows_with_an_empty_filter_carry_plain_runs() {
    // Given two configured providers.
    let h = harness_with_providers(two_providers());

    // When the page asks with no filter.
    let reply = dispatch(
        ClientMsg::ModelRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then every run is plain.
    let [ServerMsg::ModelRows(body)] = reply.frames.as_slice() else {
        unreachable!("a model-rows request answers model rows");
    };
    assert!(
        body.rows
            .iter()
            .all(|row| row.model_runs.iter().all(|run| !run.matched))
    );
}

// ---------------------------------------------------------------------------
// Malformed frames
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[test]
fn a_malformed_frame_is_answered_with_an_error() {
    // Given a frame that is not a ClientMsg.
    let parsed: Result<ClientMsg, _> = serde_json::from_str("{\"type\":\"teleport\"}");

    // When the dispatch is handed the failure.
    let reply = match parsed {
        Err(_) => actions::malformed(),
        Ok(msg) => unreachable!("teleport is not a message: {msg:?}"),
    };

    // Then the page is told, and told in a frame it can read.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
}

// ---------------------------------------------------------------------------
// Streaming: the flush tick is the one reader of streamed text
// ---------------------------------------------------------------------------

/// A connected page over a fresh state: the flush broadcasts to the
/// connection, and the test drains what the page would have received.
struct Page {
    handle: OutboundHandle,
    inbox: tokio::sync::mpsc::UnboundedReceiver<ServerMsg>,
    state: State,
    /// This page's own cancel flag, as a real connection's reader owns one.
    jump_cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Held so the connection stays registered for the page's life: a
    /// dropped guard unregisters at once, and the flush skips a page
    /// nobody is connected to.
    _connection: crate::connections::ConnectionGuard,
}

/// A `hello` reply's snapshot frames, bound by kind: the session lists,
/// the header, and the transcript tail when the reply carries one.
///
/// The reply is `[sessions, meta, tail?, …]` — the tail is absent when no
/// session is active — so the binder takes the first three frames and
/// checks nothing about what follows (`push_info`, among others).
fn snapshot_parts(
    frames: &[ServerMsg],
) -> (SessionsBody, SessionMetaBody, Option<TranscriptTailBody>) {
    let [sessions, meta, rest @ ..] = frames else {
        panic!("a snapshot reply carries its three frames, got {frames:?}");
    };
    let ServerMsg::Sessions(sessions) = sessions else {
        panic!("the first snapshot frame is the session lists, got {sessions:?}");
    };
    let ServerMsg::SessionMeta(meta) = meta else {
        panic!("the second snapshot frame is the header, got {meta:?}");
    };
    let tail = match rest.first() {
        Some(ServerMsg::TranscriptTail(tail)) => Some((**tail).clone()),
        _ => None,
    };
    (sessions.clone(), (*meta.clone()), tail)
}

fn connected_page() -> Page {
    let h = harness();
    let (_id, inbox, connection) = h.handle.register();
    Page {
        handle: h.handle,
        inbox,
        state: h.state,
        jump_cancelled: h.jump_cancelled,
        _connection: connection,
    }
}

/// Puts the active session into its streaming phase, as a live turn does.
fn begin_streaming(page: &Page) {
    page.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();
}

/// Streams `tokens` into the session the way the session actor does when it
/// receives each token: appended to the live assistant entry.
fn stream_tokens(page: &Page, tokens: &[&str]) {
    for token in tokens {
        page.state
            .write()
            .session
            .active_session_mut()
            .append_stream_token(*token, jiff::Timestamp::now())
            .expect("the session is streaming");
    }
}

/// Runs one flush and returns every frame the page received.
fn flush_frames(page: &mut Page) -> Vec<ServerMsg> {
    crate::outbound::flush(&page.handle);
    let mut frames = Vec::new();
    while let Ok(frame) = page.inbox.try_recv() {
        frames.push(frame);
    }
    frames
}

#[rstest::rstest]
#[test]
fn tokens_within_one_window_leave_as_one_delta() {
    // Given a streaming session that has received four tokens.
    let mut page = connected_page();
    begin_streaming(&page);
    stream_tokens(&page, &["This", " is", " a", " sample"]);

    // When the tick flushes.
    let frames = flush_frames(&mut page);

    // Then the text leaves as exactly one delta carrying all four tokens.
    let deltas: Vec<_> = frames
        .iter()
        .filter(|frame| matches!(frame, ServerMsg::EntryDelta(_)))
        .collect();
    assert_eq!(deltas.len(), 1);
    assert!(matches!(
        deltas[0],
        ServerMsg::EntryDelta(body) if body.chunk == "This is a sample"
    ));
}

#[rstest::rstest]
#[test]
fn a_lazily_created_entry_reaches_the_page_before_its_first_delta() {
    // Given a streaming session whose first token created the entry.
    let mut page = connected_page();
    begin_streaming(&page);
    stream_tokens(&page, &["Hello"]);

    // When the tick flushes.
    let frames = flush_frames(&mut page);

    // Then the entry's upsert precedes its delta.
    let upsert_at = frames
        .iter()
        .position(|frame| matches!(frame, ServerMsg::EntryUpsert(_)))
        .expect("the entry is upserted");
    let delta_at = frames
        .iter()
        .position(|frame| matches!(frame, ServerMsg::EntryDelta(_)))
        .expect("the text is sent");
    assert!(
        upsert_at < delta_at,
        "upsert at {upsert_at} must precede delta at {delta_at}"
    );
}

#[rstest::rstest]
#[test]
fn a_refresh_summary_written_without_a_history_event_reaches_the_page() {
    // Given a connected page, shown a session with nothing pending, and then
    // the provider actor writing a refresh summary into history on its own —
    // no history event, the way a real refresh lands.
    let mut page = connected_page();
    let _ = flush_frames(&mut page);
    page.state
        .write()
        .session
        .active_session_mut()
        .push_entry(jinn_core_types::ChatEntry::transient("| ollama | 3 | ✅ |"));

    // When the model cache lands.
    crate::outbound::model_cache_stored(&page.handle);

    // Then the page is sent the summary it was never told about.
    let frames = drain(&mut page.inbox);
    let [ServerMsg::EntryUpsert(upsert)] = frames.as_slice() else {
        panic!("expected one upsert, got {frames:?}");
    };
    // The envelope names the kind itself; the projected entry carries the text.
    assert_eq!(upsert.entry.kind, "transient");
    let text = upsert.entry.entry.as_json()["kind"]["Transient"]
        .as_str()
        .unwrap_or_default();
    assert!(text.contains("ollama"), "summary missing: {text}");
}

/// Puts `count` messages behind the running turn, as the session actor does
/// when it receives an enqueue while busy.
fn queue_messages(page: &Page, texts: &[&str]) {
    let mut guard = page.state.write();
    let session = guard.session.active_session_mut();
    for text in texts {
        session.enqueue(jinn_session_state::QueueItem::UserMessage(Box::new(
            jinn_core_types::ChatEntry::user(*text),
        )));
    }
}

#[rstest::rstest]
#[test]
fn a_queued_message_reaches_the_page_as_the_queue_depth_on_the_next_tick() {
    // Given a streaming session with an empty queue, already flushed once.
    let mut page = connected_page();
    begin_streaming(&page);
    let _ = flush_frames(&mut page);

    // When a message is queued behind the running turn.
    queue_messages(&page, &["behind the turn"]);
    let frames = flush_frames(&mut page);

    // Then the page is told the depth is one.
    let [ServerMsg::Phase(phase)] = frames.as_slice() else {
        panic!("expected one phase frame, got {frames:?}");
    };
    assert_eq!(phase.queue_len, 1);
}

#[rstest::rstest]
#[test]
fn two_queued_messages_report_a_depth_of_two() {
    // Given a streaming session with an empty queue, already flushed once.
    let mut page = connected_page();
    begin_streaming(&page);
    let _ = flush_frames(&mut page);

    // When two messages are queued behind the running turn.
    queue_messages(&page, &["first", "second"]);
    let frames = flush_frames(&mut page);

    // Then the page is told the depth is two.
    let depth = frames
        .iter()
        .find_map(|frame| match frame {
            ServerMsg::Phase(phase) => Some(phase.queue_len),
            _ => None,
        })
        .expect("a phase frame");
    assert_eq!(depth, 2);
}

#[rstest::rstest]
#[test]
fn a_tick_with_an_unchanged_queue_sends_no_phase_frame() {
    // Given a streaming session with one queued message, already told to the page.
    let mut page = connected_page();
    begin_streaming(&page);
    queue_messages(&page, &["waiting"]);
    let _ = flush_frames(&mut page);

    // When the tick runs again and nothing about the queue changed.
    let frames = flush_frames(&mut page);

    // Then no phase frame repeats the depth the page already holds.
    assert!(
        frames
            .iter()
            .all(|frame| !matches!(frame, ServerMsg::Phase(_))),
        "unexpected phase frame in {frames:?}"
    );
}

/// Sets the active session's title, the way a first-message mint does.
fn set_active_title(page: &Page, title: &str) {
    page.state
        .write()
        .session
        .active_session_mut()
        .set_title(title.to_owned());
}

/// Every `Title` frame among `frames`.
fn title_frames(frames: &[ServerMsg]) -> Vec<(&jinn_core_types::SessionId, &str)> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            ServerMsg::Title(body) => Some((&body.session_id, body.title.as_str())),
            _ => None,
        })
        .collect()
}

#[rstest::rstest]
#[test]
fn a_changed_title_reaches_the_page_on_the_next_tick() {
    // Given a connected page whose untitled active session the tick has
    // already seen once.
    let mut page = connected_page();
    let id = active_id(&page.state);
    let _ = flush_frames(&mut page);

    // When the active session's title changes, as a first message mints it.
    set_active_title(&page, "Minted from the first line");
    let frames = flush_frames(&mut page);

    // Then the page is told the new title.
    assert_eq!(
        title_frames(&frames),
        vec![(&id, "Minted from the first line")],
        "unexpected frames: {frames:?}"
    );
}

#[rstest::rstest]
#[test]
fn an_unchanged_title_pushes_no_frame() {
    // Given a connected page whose active session has a title, already
    // seen by one tick.
    let mut page = connected_page();
    set_active_title(&page, "A settled title");
    let _ = flush_frames(&mut page);

    // When the tick runs again and the title is the same.
    let frames = flush_frames(&mut page);

    // Then no title frame repeats what the page already holds.
    assert!(
        title_frames(&frames).is_empty(),
        "unexpected title frame in {frames:?}"
    );
}

#[rstest::rstest]
#[test]
fn a_first_seen_session_records_its_title_without_a_frame() {
    // Given a connected page whose active session has a title, never
    // compared by a tick.
    let mut page = connected_page();
    set_active_title(&page, "Already titled");

    // When the tick sees the session for the first time.
    let frames = flush_frames(&mut page);

    // Then it records the baseline and sends nothing — the page's snapshot
    // header carries the title.
    assert!(
        title_frames(&frames).is_empty(),
        "unexpected title frame in {frames:?}"
    );
}

#[rstest::rstest]
#[test]
fn a_title_changed_after_a_snapshot_is_pushed() {
    // Given a connected page whose snapshot header just delivered the
    // untitled placeholder to it, through the real snapshot path.
    let mut page = connected_page();
    let id = active_id(&page.state);
    {
        let mut frame = crate::snapshot::snapshot(
            &page.state,
            page.handle.revisions(),
            page.handle.settles(),
            &page.handle.tearing_down(),
        );
        crate::outbound::with_status_figure(&page.handle, &mut frame.meta);
    }

    // When the session's title changes before the next tick.
    set_active_title(&page, "Minted after the snapshot");
    let frames = flush_frames(&mut page);

    // Then the change is pushed rather than swallowed as a baseline.
    assert_eq!(
        title_frames(&frames),
        vec![(&id, "Minted after the snapshot")],
        "unexpected frames: {frames:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_rename_reply_is_not_repeated_by_the_tick() {
    // Given a connected page that just renamed the active session, and was
    // answered with the new title.
    let mut page = connected_page();
    let reply = dispatch(
        ClientMsg::Rename {
            title: "  Road trip ".to_owned(),
        },
        &page.handle,
        &page.jump_cancelled,
    )
    .await;
    assert!(
        matches!(reply.frames.as_slice(), [ServerMsg::Title(_)]),
        "the reply carries one title frame: {reply:?}"
    );

    // When the tick runs after the reply.
    let frames = flush_frames(&mut page);

    // Then it sends no second title frame for the rename the reply carried.
    assert!(
        title_frames(&frames).is_empty(),
        "unexpected title frame in {frames:?}"
    );
}

#[rstest::rstest]
#[test]
fn a_flush_with_no_new_text_sends_nothing() {
    // Given a streaming session whose text was already flushed once.
    let mut page = connected_page();
    begin_streaming(&page);
    stream_tokens(&page, &["settled"]);
    let _ = flush_frames(&mut page);

    // When the tick flushes again with nothing new.
    let frames = flush_frames(&mut page);

    // Then the page receives no frame.
    assert_eq!(frames.len(), 0);
}

#[rstest::rstest]
#[test]
fn a_later_flush_sends_only_the_text_arrived_since() {
    // Given a streaming session whose first two tokens were flushed.
    let mut page = connected_page();
    begin_streaming(&page);
    stream_tokens(&page, &["Hello", " world"]);
    let _ = flush_frames(&mut page);

    // When two more tokens arrive and the tick flushes.
    stream_tokens(&page, &["!", " Done"]);
    let frames = flush_frames(&mut page);

    // Then the delta carries only the new text, from where the text already
    // sent ends: the page applies a chunk by its offset, so the offset and
    // the text are one contract and both are pinned here.
    assert!(matches!(
        frames.as_slice(),
        [ServerMsg::EntryDelta(body)]
            if body.chunk == "! Done" && body.offset_bytes == "Hello world".len()
    ));
}

#[rstest::rstest]
#[test]
fn thinking_streams_as_its_own_field() {
    // Given a streaming session that has received a thinking token — which
    // creates the thinking entry first, the way the session actor does.
    let mut page = connected_page();
    begin_streaming(&page);
    {
        let mut guard = page.state.write();
        let session = guard.session.active_session_mut();
        session.begin_thinking(jiff::Timestamp::now());
        session
            .append_thinking_token("let me think")
            .expect("the session is streaming");
    }

    // When the tick flushes.
    let frames = flush_frames(&mut page);

    // Then the delta names the thinking field.
    assert!(matches!(
        frames.as_slice(),
        [_, ServerMsg::EntryDelta(body)] if body.field == jinn_webui2_msg::DeltaField::Thinking
    ));
}

#[rstest::rstest]
#[test]
fn nothing_is_flushed_while_no_page_is_connected() {
    // Given a streaming session with tokens, and no page connected.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();
    h.state
        .write()
        .session
        .active_session_mut()
        .append_stream_token("unread", jiff::Timestamp::now())
        .expect("the session is streaming");

    // When the tick flushes.
    crate::outbound::flush(&h.handle);

    // Then a page connecting afterwards is sent the entry whole — an upsert
    // first, carrying the text the tick never streamed — never a gap.
    let (_id, mut inbox, _connection) = h.handle.register();
    crate::outbound::flush(&h.handle);
    let first = inbox.try_recv().expect("the new page receives the entry");
    assert!(matches!(first, ServerMsg::EntryUpsert(_)));
}

// ---------------------------------------------------------------------------
// Reconcile: a turn that settles between ticks still reaches the page
// ---------------------------------------------------------------------------

/// Puts the active session through a whole turn by hand — begins streaming,
/// appends text, and settles to idle — the way a turn shorter than one
/// flush interval looks to the actor.
fn settle_an_instant_turn(state: &State, text: &str) {
    let mut guard = state.write();
    let session = guard.session.active_session_mut();
    session.begin_streaming();
    session
        .append_stream_token(text, jiff::Timestamp::now())
        .expect("the session is streaming");
    session.settle_to_idle();
}

/// Everything the connected page has received since it was last drained.
fn drain(inbox: &mut tokio::sync::mpsc::UnboundedReceiver<ServerMsg>) -> Vec<ServerMsg> {
    let mut frames = Vec::new();
    while let Ok(frame) = inbox.try_recv() {
        frames.push(frame);
    }
    frames
}

#[rstest::rstest]
#[test]
fn an_instant_turn_reaches_the_page_when_it_settles() {
    // Given a connected page holding one entry, and a turn that began and
    // settled before any tick read it.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("before"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    settle_an_instant_turn(&h.state, "instant reply");

    // When the settle reconciles the history.
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the settled assistant entry is the one frame the page receives.
    let frames = drain(&mut inbox);
    assert!(matches!(
        frames.as_slice(),
        [ServerMsg::EntryUpsert(body)] if body.index == 1
    ));
}

#[rstest::rstest]
#[test]
fn a_settled_turn_that_changed_nothing_sends_no_frame() {
    // Given a connected page that holds every entry the session has.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("held"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);

    // When another reconcile runs with the history unchanged.
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the page receives nothing.
    assert_eq!(drain(&mut inbox).len(), 0);
}

#[rstest::rstest]
#[test]
fn an_entry_that_changed_while_settling_is_sent_again() {
    // Given a connected page that holds one entry as it stood before a turn.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("before"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When the entry is rewritten in place — a pin does that — and a
    // settle reconciles the history.
    h.state
        .write()
        .session
        .active_session_mut()
        .pin_entry(&entry_id, jinn_core_types::PinPosition::Top);
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the rewritten entry is the one frame the page receives.
    assert!(matches!(
        drain(&mut inbox).as_slice(),
        [ServerMsg::EntryUpsert(_)]
    ));
}

/// The signatures the outbound actor holds, as (entry id, bytes per).
fn signature_sizes(h: &Harness) -> Vec<(jinn_core_types::ChatEntryId, usize)> {
    h.handle.signature_sizes()
}

#[rstest::rstest]
#[test]
fn an_image_entries_signature_carries_no_image_bytes() {
    // Given a page, and a session whose one entry carries a 1 MiB image.
    let h = harness();
    let (_id, _inbox, _connection) = h.handle.register();
    push(
        &h.state,
        ChatEntry::user_with_attachments(
            "look at this",
            vec![jinn_core_types::attachment::Attachment::image(
                "image/png".to_owned(),
                vec![0x5a; 1024 * 1024],
            )],
        ),
    );

    // When a reconcile signs the entry.
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the entry's signature is a fraction of the image it describes.
    let sizes = signature_sizes(&h);
    assert_eq!(sizes.len(), 1, "one entry, one signature");
    assert!(
        sizes[0].1 < 1024,
        "a 1 MiB image must not reach the signature; it is {} bytes",
        sizes[0].1
    );
}

#[rstest::rstest]
#[test]
fn an_unchanged_image_entry_is_not_sent_again() {
    // Given a page that holds the session's one entry, an image entry.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(
        &h.state,
        ChatEntry::user_with_attachments(
            "look at this",
            vec![jinn_core_types::attachment::Attachment::image(
                "image/png".to_owned(),
                vec![0x5a; 64 * 1024],
            )],
        ),
    );
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);

    // When the history is reconciled again, the entry unchanged.
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the page receives nothing: the signature still told the difference.
    assert_eq!(drain(&mut inbox).len(), 0);
}

#[rstest::rstest]
#[test]
fn a_changed_image_entry_is_sent_again() {
    // Given a page that holds the session's one entry, an image entry.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(
        &h.state,
        ChatEntry::user_with_attachments(
            "look at this",
            vec![jinn_core_types::attachment::Attachment::image(
                "image/png".to_owned(),
                vec![0x5a; 64 * 1024],
            )],
        ),
    );
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When the entry is rewritten in place — a pin does that — and a
    // reconcile runs.
    h.state
        .write()
        .session
        .active_session_mut()
        .pin_entry(&entry_id, jinn_core_types::PinPosition::Top);
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the rewritten entry is the one frame the page receives.
    assert!(matches!(
        drain(&mut inbox).as_slice(),
        [ServerMsg::EntryUpsert(_)]
    ));
}

#[rstest::rstest]
#[test]
fn a_removed_sessions_bookkeeping_is_dropped() {
    // Given a page that holds two sessions' entries, so two sets of
    // signatures exist.
    let h = harness();
    let (_id, _inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("in the first"));
    let first_id = active_id(&h.state);
    crate::outbound::reconcile(&h.handle, &first_id);
    let second_id = {
        let mut guard = h.state.write();
        let mut second = jinn_session_state::ChatSessionState::new();
        second.set_session_id(jinn_core_types::SessionId::new());
        second.push_entry(ChatEntry::user("in the second"));
        let id = second.session_id().clone();
        guard.session.insert(second);
        id
    };
    crate::outbound::reconcile(&h.handle, &second_id);
    assert_eq!(signature_sizes(&h).len(), 2);

    // When the second session leaves memory and its removal is announced.
    assert!(h.state.write().session.remove(&second_id));
    crate::outbound::session_removed(
        &h.handle,
        &jinn_session_msg::SessionRemoved {
            session_id: second_id.clone(),
            removed_parent: None,
            was_active: false,
        },
    );

    // Then only the first session's entry is still held.
    let held = signature_sizes(&h);
    assert_eq!(held.len(), 1, "one session's entry remains, got {held:?}");
    assert_eq!(held[0].0, first_session_entry_id(&h));
}

#[rstest::rstest]
#[test]
fn a_session_that_left_without_an_announcement_is_still_forgotten() {
    // Given a page that holds one session's entry.
    let h = harness();
    let (_id, _inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("held"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let gone = active_id(&h.state);
    assert_eq!(signature_sizes(&h).len(), 1);

    // When that session is removed with no event, and any later removal
    // announcement arrives for a different session.
    assert!(h.state.write().session.remove(&gone));
    crate::outbound::session_removed(
        &h.handle,
        &jinn_session_msg::SessionRemoved {
            session_id: jinn_core_types::SessionId::new(),
            removed_parent: None,
            was_active: false,
        },
    );

    // Then the unreachable entry is no longer held.
    assert_eq!(signature_sizes(&h).len(), 0);
}

/// The id of the active session's first entry.
fn first_session_entry_id(h: &Harness) -> jinn_core_types::ChatEntryId {
    h.state.read().session.active_session().history()[0]
        .id
        .clone()
}

#[rstest::rstest]
#[test]
fn an_entry_the_snapshot_delivered_is_not_sent_again() {
    // Given a page that connected and was answered with a snapshot.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("in the snapshot"));
    mark_tail_delivered(&h);
    let _ = drain(&mut inbox);

    // When a reconcile runs with the history unchanged.
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then the snapshot's entry is not re-sent.
    assert_eq!(drain(&mut inbox).len(), 0);
}

#[rstest::rstest]
#[test]
fn a_settle_after_a_tail_still_reaches_the_page() {
    // Given a page that holds the tail of a long history, delivered by a snapshot.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 50);
    mark_tail_delivered(&h);
    let _ = drain(&mut inbox);

    // When a turn settles and appends one entry the ticks never streamed.
    push(&h.state, ChatEntry::assistant("settled reply"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then that entry is the one frame the page receives — not the 50 older ones.
    let frames = drain(&mut inbox);
    assert!(matches!(frames.as_slice(), [ServerMsg::EntryUpsert(_)]));
    let ServerMsg::EntryUpsert(upsert) = &frames[0] else {
        unreachable!("matched above");
    };
    assert_eq!(
        upsert.entry.entry.as_json()["kind"]["Assistant"].as_str(),
        Some("settled reply")
    );
}

// ---------------------------------------------------------------------------
// Pin
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_unpinned_entry_publishes_a_relative_pin() {
    // Given a session holding one unpinned user entry.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When the page toggles that entry's pin.
    say(
        &h,
        ClientMsg::TogglePin {
            entry_id: entry_id.clone(),
        },
    )
    .await;

    // Then exactly one pin command is published, at the relative position,
    // naming the entry.
    let pins = h.audit.of_type::<PinChatEntry>();
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].entry_id, entry_id);
    assert_eq!(pins[0].position, PinPosition::Relative);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_pinned_entry_publishes_an_unpin() {
    // Given a session holding one entry already pinned to the top.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();
    h.state
        .write()
        .session
        .active_session_mut()
        .pin_entry(&entry_id, PinPosition::Top);

    // When the page toggles that entry's pin.
    say(
        &h,
        ClientMsg::TogglePin {
            entry_id: entry_id.clone(),
        },
    )
    .await;

    // Then exactly one unpin command is published, naming the entry.
    let unpins = h.audit.of_type::<UnpinChatEntry>();
    assert_eq!(unpins.len(), 1);
    assert_eq!(unpins[0].entry_id, entry_id);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_unknown_entry_is_refused_and_publishes_nothing() {
    // Given a session whose history holds no entry with the id the page names.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));

    // When the page toggles the pin on an id the session does not hold.
    let reply = dispatch(
        ClientMsg::TogglePin {
            entry_id: ChatEntryId::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn forking_an_entry_publishes_the_fork_command_at_its_index() {
    // Given a session whose history holds three entries.
    let h = harness();
    push(&h.state, ChatEntry::user("first"));
    push(&h.state, ChatEntry::user("second"));
    push(&h.state, ChatEntry::user("third"));
    let second_id = h.state.read().session.active_session().history()[1]
        .id
        .clone();

    // When the page forks at the second entry.
    say(
        &h,
        ClientMsg::Fork {
            entry_id: second_id,
        },
    )
    .await;

    // Then one fork command is published, naming the active session and the
    // entry's index in its history — the ordinal the terminal's `f` sends.
    let forks = h.audit.of_type::<SessionForkRequested>();
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0].source_session_id, active_id(&h.state));
    assert_eq!(forks[0].at_ordinal, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn forking_counts_a_leading_transient_as_no_ordinal() {
    // Given a session whose history opens with a transient — skill
    // discovery's table — ahead of a user entry and its reply.
    let h = harness();
    push(&h.state, ChatEntry::transient("skills discovered"));
    push(&h.state, ChatEntry::user("hello"));
    push(&h.state, ChatEntry::assistant("reply"));
    let user_id = h.state.read().session.active_session().history()[1]
        .id
        .clone();

    // When the page forks at the user entry.
    say(&h, ClientMsg::Fork { entry_id: user_id }).await;

    // Then the ordinal is 0 — the entry's place among the persisted entries
    // the store slices, not its place in the live history where the
    // transient counts as a slot.
    let forks = h.audit.of_type::<SessionForkRequested>();
    assert_eq!(forks[0].at_ordinal, 0);
}

#[rstest::rstest]
#[tokio::test]
async fn forking_an_unknown_entry_is_refused_and_publishes_nothing() {
    // Given a session whose history holds no entry with the id the page names.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));

    // When the page forks at an id the session does not hold.
    let reply = dispatch(
        ClientMsg::Fork {
            entry_id: ChatEntryId::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn forking_an_entry_arms_the_loading_guard_for_the_source() {
    // Given a session with one entry to fork at.
    let h = harness();
    push(&h.state, ChatEntry::user("fork from here"));
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When the page forks at that entry.
    say(&h, ClientMsg::Fork { entry_id }).await;

    // Then the loading guard names the source — armed as the terminal arms
    // it, so the store actor re-points it at the child it is about to mint.
    let source = active_id(&h.state);
    let guard = h.state.read();
    let loading = guard.session.session_load_guard().expect("a load is armed");
    assert_eq!(loading.session_id, source);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_tool_result_pins_the_entry_the_page_named() {
    // Given a session whose history holds an assistant step with one tool
    // call and its result — the loop a pin takes whole.
    let h = harness();
    push(&h.state, ChatEntry::assistant("checking the worker"));
    push(
        &h.state,
        ChatEntry::tool_call("call-1", "bash", r#"{"command":"ls"}"#),
    );
    push(
        &h.state,
        ChatEntry::tool_result(
            "call-1",
            "bash",
            "src",
            jinn_core_types::ToolResultStatus::Success,
        ),
    );
    let result_id = h.state.read().session.active_session().history()[2]
        .id
        .clone();

    // When the page toggles the pin on the tool result.
    say(
        &h,
        ClientMsg::TogglePin {
            entry_id: result_id.clone(),
        },
    )
    .await;

    // Then one pin command is published, naming the tool result itself: the
    // session actor's own chunk rule then takes the whole loop, exactly as
    // the terminal's `p` does.
    let pins = h.audit.of_type::<PinChatEntry>();
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].entry_id, result_id);
    assert_eq!(pins[0].position, PinPosition::Relative);
}

#[rstest::rstest]
#[test]
fn a_pin_changed_event_upserts_the_entry_the_page_holds_differently() {
    // Given a connected page that holds one entry as it stood unpinned.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("keep me"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When the entry is pinned — as the terminal's `p` does — and the
    // pin event reaches the outbound actor.
    h.state
        .write()
        .session
        .active_session_mut()
        .pin_entry(&entry_id, PinPosition::Top);
    crate::outbound::pin_changed(
        &h.handle,
        &ChatEntryPinChanged {
            session_id: active_id(&h.state),
        },
    );

    // Then the page receives exactly one upsert, and it carries the pin.
    let frames = drain(&mut inbox);
    assert!(matches!(frames.as_slice(), [ServerMsg::EntryUpsert(_)]));
    let ServerMsg::EntryUpsert(upsert) = &frames[0] else {
        unreachable!("matched above");
    };
    let entry: ChatEntry = serde_json::from_value(upsert.entry.entry.as_json().clone())
        .expect("the projected entry deserializes back");
    assert_eq!(entry.id, entry_id);
    assert!(entry.is_pinned());
}

#[rstest::rstest]
#[test]
fn a_pin_changed_event_for_another_session_sends_nothing() {
    // Given a connected page holding one entry, already delivered.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("keep me"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);

    // When a pin event names a session the page is not viewing.
    crate::outbound::pin_changed(
        &h.handle,
        &ChatEntryPinChanged {
            session_id: jinn_core_types::SessionId::new(),
        },
    );

    // Then the page receives nothing.
    assert_eq!(drain(&mut inbox).len(), 0);
}

// ---------------------------------------------------------------------------
// Context toggle
// ---------------------------------------------------------------------------

/// The single context-override command the page published, with its target.
fn one_override_target(h: &Harness) -> ContextOverride {
    let published = h.audit.of_type::<SetEntryContextOverride>();
    assert_eq!(published.len(), 1, "exactly one override command");
    published[0].value
}

/// Toggles the context of the active session's only entry.
async fn toggle_only_entry(h: &Harness) {
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();
    say(h, ClientMsg::ToggleContext { entry_id }).await;
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_a_default_entry_publishes_forced_exclude() {
    // Given a session holding one user entry at the default override.
    let h = harness();
    push(&h.state, ChatEntry::user("hello"));

    // When the page toggles that entry's context.
    toggle_only_entry(&h).await;

    // Then the override command forces the entry out of context.
    assert_eq!(one_override_target(&h), ContextOverride::ForcedExclude);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_a_default_excluded_kind_publishes_forced_include() {
    // Given a session holding one thinking entry — a kind the context
    // leaves out by default.
    let h = harness();
    push(&h.state, ChatEntry::thinking("let me think"));

    // When the page toggles that entry's context.
    toggle_only_entry(&h).await;

    // Then the override command forces the entry into context.
    assert_eq!(one_override_target(&h), ContextOverride::ForcedInclude);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_a_worker_excluded_entry_publishes_forced_include() {
    // Given a session holding one entry the auto-prune worker excluded.
    let h = harness();
    let mut entry = ChatEntry::user("hello");
    entry.apply_context_override(
        ContextOverride::ForcedExclude,
        jinn_core_types::ChangeSource::Worker {
            name: "trivial_assistant".to_owned(),
        },
    );
    push(&h.state, entry);

    // When the page toggles that entry's context.
    toggle_only_entry(&h).await;

    // Then the override command forces the entry back into context.
    assert_eq!(one_override_target(&h), ContextOverride::ForcedInclude);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_a_forced_include_entry_publishes_forced_exclude() {
    // Given a session holding one entry already forced into context.
    let h = harness();
    let mut entry = ChatEntry::user("hello");
    entry.apply_context_override(
        ContextOverride::ForcedInclude,
        jinn_core_types::ChangeSource::User,
    );
    push(&h.state, entry);

    // When the page toggles that entry's context.
    toggle_only_entry(&h).await;

    // Then the override command forces the entry out of context.
    assert_eq!(one_override_target(&h), ContextOverride::ForcedExclude);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_a_forced_exclude_entry_publishes_forced_include() {
    // Given a session holding one entry already forced out of context.
    let h = harness();
    let mut entry = ChatEntry::user("hello");
    entry.apply_context_override(
        ContextOverride::ForcedExclude,
        jinn_core_types::ChangeSource::User,
    );
    push(&h.state, entry);

    // When the page toggles that entry's context.
    toggle_only_entry(&h).await;

    // Then the override command forces the entry into context.
    assert_eq!(one_override_target(&h), ContextOverride::ForcedInclude);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_a_pinned_entry_is_refused_and_publishes_nothing() {
    // Given a session holding one entry already pinned to the top.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();
    h.state
        .write()
        .session
        .active_session_mut()
        .pin_entry(&entry_id, PinPosition::Top);

    // When the page toggles the context on the pinned entry.
    let reply = dispatch(
        ClientMsg::ToggleContext {
            entry_id: entry_id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_context_on_an_unknown_entry_is_refused_and_publishes_nothing() {
    // Given a session whose history holds no entry with the id the page names.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));

    // When the page toggles the context on an id the session does not hold.
    let reply = dispatch(
        ClientMsg::ToggleContext {
            entry_id: ChatEntryId::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

// ---------------------------------------------------------------------------
// Context toggle: the live push
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn a_context_override_changed_event_upserts_the_entry_the_page_holds_differently() {
    // Given a connected page that holds one entry as it stood in context.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));
    let (_id, mut inbox, _connection) = h.handle.register();
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When the entry is forced out of context — as the terminal's `x`
    // does — and the override event reaches the outbound actor.
    h.state
        .write()
        .session
        .active_session_mut()
        .set_entry_context_override_by_id(&entry_id, ContextOverride::ForcedExclude);
    override_change_reaches_page(
        &h.handle,
        &ContextOverrideChanged {
            session_id: active_id(&h.state),
            entry_id: entry_id.clone(),
        },
    );

    // Then the page receives exactly one upsert, and it reads as out of
    // context with the exclusion carried.
    let frames = drain(&mut inbox);
    assert!(matches!(frames.as_slice(), [ServerMsg::EntryUpsert(_)]));
    let ServerMsg::EntryUpsert(upsert) = &frames[0] else {
        unreachable!("matched above");
    };
    let entry: ChatEntry = serde_json::from_value(upsert.entry.entry.as_json().clone())
        .expect("the projected entry deserializes back");
    assert_eq!(entry.id, entry_id);
    assert_eq!(entry.context_override(), ContextOverride::ForcedExclude);
    assert!(!upsert.entry.in_context);
}

#[rstest::rstest]
#[tokio::test]
async fn a_context_override_changed_event_for_another_session_sends_nothing() {
    // Given a connected page holding one entry, already delivered.
    let h = harness();
    push(&h.state, ChatEntry::user("keep me"));
    let (_id, mut inbox, _connection) = h.handle.register();
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);

    // When an override event names a session the page is not viewing.
    override_change_reaches_page(
        &h.handle,
        &ContextOverrideChanged {
            session_id: jinn_core_types::SessionId::new(),
            entry_id: ChatEntryId::new(),
        },
    );

    // Then the page receives nothing.
    assert_eq!(drain(&mut inbox).len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_context_override_changed_event_upserts_every_member_of_the_tool_loop() {
    // Given a connected page holding a three-entry tool loop, delivered.
    let h = harness();
    push(&h.state, ChatEntry::assistant("checking the worker"));
    push(
        &h.state,
        ChatEntry::tool_call("call-1", "bash", r#"{"command":"ls"}"#),
    );
    push(
        &h.state,
        ChatEntry::tool_result(
            "call-1",
            "bash",
            "file.txt",
            jinn_core_types::ToolResultStatus::Success,
        ),
    );
    let (_id, mut inbox, _connection) = h.handle.register();
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let result_id = h.state.read().session.active_session().history()[2]
        .id
        .clone();

    // When the result is forced out of context — the write takes the whole
    // loop — and the override event names only that result.
    h.state
        .write()
        .session
        .active_session_mut()
        .set_entry_context_override_by_id(&result_id, ContextOverride::ForcedExclude);
    override_change_reaches_page(
        &h.handle,
        &ContextOverrideChanged {
            session_id: active_id(&h.state),
            entry_id: result_id.clone(),
        },
    );

    // Then every member of the loop reaches the page as an upsert.
    let frames = drain(&mut inbox);
    let upserts = frames
        .iter()
        .filter(|f| matches!(f, ServerMsg::EntryUpsert(_)))
        .count();
    assert_eq!(upserts, 3);
}

// ---------------------------------------------------------------------------
// Skills modal: rows
// ---------------------------------------------------------------------------

/// A discovered global skill named `name`, with a description.
fn skill(
    dir: &marked_path::MarkedPathBuf<marked_path::Absolute>,
    name: &str,
) -> jinn_skills_msg::Skill {
    jinn_skills_msg::Skill {
        name: name.to_owned(),
        description: format!("{name} description"),
        body: String::new(),
        file_path: dir
            .join_all([name, "SKILL.md"])
            .expect("typed parent joins bare names"),
        base_dir: dir.join(name).expect("typed parent joins a bare name"),
        source: jinn_skills_msg::SkillSource::Global,
    }
}

/// Seeds the active session's discovered set with the named skills, in
/// the order given. The directory outlives the seeded paths.
fn discover(h: &Harness, names: &[&str]) -> jinn_testutil::JinnTempDir {
    let dir = jinn_testutil::tempdir();
    let skills: Vec<_> = names.iter().map(|name| skill(&dir.path, name)).collect();
    h.state
        .write()
        .session
        .active_session_mut()
        .set_discovered_skills(skills);
    dir
}

/// Every skill row in a reply's one `SkillRows` frame; fails the test
/// when the reply is anything else.
fn skill_rows(reply: &crate::protocol::Reply) -> Vec<jinn_webui2_msg::SkillRowBody> {
    let [ServerMsg::SkillRows(body)] = reply.frames.as_slice() else {
        unreachable!("one skill-rows frame expected: {reply:?}");
    };
    body.rows.clone()
}

/// The names of every skill row in a reply, in order.
fn skill_names(reply: &crate::protocol::Reply) -> Vec<String> {
    skill_rows(reply).into_iter().map(|row| row.name).collect()
}

#[rstest::rstest]
#[tokio::test]
async fn skill_rows_list_the_discovered_skills_sorted_by_name() {
    // Given a session that discovered two skills, in non-sorted order.
    let h = harness();
    let _dir = discover(&h, &["zeta", "alpha"]);

    // When the page asks for the rows with no filter.
    let reply = dispatch(
        ClientMsg::SkillRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then both are listed, alphabetically.
    assert_eq!(skill_names(&reply), ["alpha", "zeta"]);
}

#[rstest::rstest]
#[tokio::test]
async fn skill_rows_match_the_shared_filter() {
    // Given a session that discovered two skills.
    let h = harness();
    let _dir = discover(&h, &["zeta", "alpha"]);

    // When the page asks for the rows with a filter only one name matches.
    let reply = dispatch(
        ClientMsg::SkillRows {
            filter: "zet".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only that skill is listed, and its name's matched run is marked.
    let rows = skill_rows(&reply);
    let [row] = rows.as_slice() else {
        unreachable!("one row expected: {reply:?}");
    };
    assert_eq!(row.name, "zeta");
    assert!(row.name_runs.iter().any(|run| run.matched));
}

#[rstest::rstest]
#[tokio::test]
async fn skill_rows_carry_each_skills_enablement() {
    // Given a session that discovered two skills and withholds one.
    let h = harness();
    let _dir = discover(&h, &["alpha", "beta"]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_skill_filter(Some(jinn_core_types::NameFilter::deny(["beta".to_owned()])));

    // When the page asks for the rows.
    let reply = dispatch(
        ClientMsg::SkillRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the withheld skill is the one row marked disabled.
    let enabled: Vec<_> = skill_rows(&reply)
        .into_iter()
        .map(|row| (row.name, row.enabled))
        .collect();
    assert_eq!(
        enabled,
        [("alpha".to_owned(), true), ("beta".to_owned(), false)]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn skill_rows_mark_a_skill_already_loaded_into_context() {
    // Given a session that discovered one skill and holds the skill's
    // pinned body in its history.
    let h = harness();
    let _dir = discover(&h, &["alpha"]);
    let mut pinned = ChatEntry::tool_result(
        "call-1",
        "skill",
        "<skill name=\"alpha\">body</skill>",
        jinn_core_types::ToolResultStatus::Success,
    );
    pinned.pin_position = Some(jinn_core_types::PinPosition::Relative);
    push(&h.state, pinned);

    // When the page asks for the rows.
    let reply = dispatch(
        ClientMsg::SkillRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then that row is flagged loaded.
    let rows = skill_rows(&reply);
    let [row] = rows.as_slice() else {
        unreachable!("one row expected: {reply:?}");
    };
    assert!(row.loaded);
}

#[rstest::rstest]
#[tokio::test]
async fn a_skill_rows_frame_names_the_session_and_echoes_the_filter() {
    // Given a session that discovered one skill.
    let h = harness();
    let _dir = discover(&h, &["alpha"]);

    // When the page asks for the rows with a filter.
    let reply = dispatch(
        ClientMsg::SkillRows {
            filter: "alp".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the one frame names the active session and echoes the filter.
    let [ServerMsg::SkillRows(body)] = reply.frames.as_slice() else {
        unreachable!("one skill-rows frame expected: {reply:?}");
    };
    assert_eq!(body.session_id, active_id(&h.state));
    assert_eq!(body.filter, "alp");
}

#[rstest::rstest]
#[tokio::test]
async fn a_discovery_scan_pushes_rows_for_its_session_in_the_last_asked_filter() {
    // Given a page connected to a session whose modal asked for a filter,
    // before the session discovered anything.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = dispatch(
        ClientMsg::SkillRows {
            filter: "alp".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;
    let _ = drain(&mut inbox);
    let _dir = discover(&h, &["alpha", "zeta"]);

    // When a discovery scan lands for that session.
    skills_loaded(
        &h,
        &jinn_skills_msg::SkillsLoaded {
            session_id: active_id(&h.state),
            skills: Vec::new(),
            error: None,
        },
    );

    // Then the page receives the fresh rows in the filter it last asked for.
    let frames = drain(&mut inbox);
    let [ServerMsg::SkillRows(body)] = frames.as_slice() else {
        unreachable!("one skill-rows frame expected");
    };
    assert_eq!(body.filter, "alp");
    assert_eq!(body.session_id, active_id(&h.state));
    let names: Vec<_> = body.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["alpha"]);
}

#[rstest::rstest]
#[tokio::test]
async fn a_discovery_scan_for_another_session_pushes_nothing_for_this_one() {
    // Given a page connected to a session that discovered one skill.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let _dir = discover(&h, &["alpha"]);
    let _ = drain(&mut inbox);

    // When a discovery scan lands for a different, unknown session.
    skills_loaded(
        &h,
        &jinn_skills_msg::SkillsLoaded {
            session_id: jinn_core_types::SessionId::new(),
            skills: Vec::new(),
            error: None,
        },
    );

    // Then the frame it pushes names that other session, so a page
    // viewing this one leaves its rows alone.
    let frames = drain(&mut inbox);
    let [ServerMsg::SkillRows(body)] = frames.as_slice() else {
        unreachable!("one skill-rows frame expected");
    };
    assert_ne!(body.session_id, active_id(&h.state));
}

/// Drives the actor's `SkillsLoaded` behaviour with nothing spawned, the
/// way the tick's and the reconcile's tests drive theirs.
fn skills_loaded(h: &Harness, msg: &jinn_skills_msg::SkillsLoaded) {
    crate::outbound::skills_loaded(&h.handle, msg);
}

// ---------------------------------------------------------------------------
// Skills modal: toggle
// ---------------------------------------------------------------------------

/// A harness whose active session discovered the named skills; the
/// returned directory is what their paths name and must outlive the test.
fn harness_with_skills(names: &[&str]) -> (Harness, jinn_testutil::JinnTempDir) {
    let h = harness();
    let dir = discover(&h, names);
    (h, dir)
}

/// Pins `name`'s skill body into the active session's history, as the
/// force-load does: a `skill` tool call followed by a pinned result.
fn pin_loaded(h: &Harness, name: &str) {
    let mut call = ChatEntry::tool_call(
        format!("call-{name}"),
        "skill",
        format!("{{\"name\":\"{name}\"}}"),
    );
    call.pin_position = Some(jinn_core_types::PinPosition::Relative);
    push(&h.state, call);
    let mut result = ChatEntry::tool_result(
        format!("result-{name}"),
        "skill",
        format!("<skill name=\"{name}\">body</skill>"),
        jinn_core_types::ToolResultStatus::Success,
    );
    result.pin_position = Some(jinn_core_types::PinPosition::Relative);
    push(&h.state, result);
}

/// Withholds `name` on the active session's filter, as a deny filter.
fn withhold(h: &Harness, name: &str) {
    h.state
        .write()
        .session
        .active_session_mut()
        .set_skill_filter(Some(jinn_core_types::NameFilter::deny([name.to_owned()])));
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_enabled_skill_withholds_it_on_the_session_filter() {
    // Given a session that discovered one skill and permits it.
    let (h, _dir) = harness_with_skills(&["alpha"]);

    // When the page toggles that skill.
    let reply = dispatch(
        ClientMsg::ToggleSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the session's filter withholds it, and the row says so.
    assert!(
        !h.state
            .read()
            .session
            .active_session()
            .is_skill_enabled("alpha")
    );
    let enabled: Vec<_> = skill_rows(&reply)
        .into_iter()
        .map(|row| (row.name, row.enabled))
        .collect();
    assert_eq!(enabled, [("alpha".to_owned(), false)]);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_disabled_skill_permits_it_again() {
    // Given a session that discovered one skill and withholds it.
    let (h, _dir) = harness_with_skills(&["alpha"]);
    withhold(&h, "alpha");

    // When the page toggles that skill.
    let _ = dispatch(
        ClientMsg::ToggleSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the skill is permitted again.
    assert!(
        h.state
            .read()
            .session
            .active_session()
            .is_skill_enabled("alpha")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_keeps_an_allow_mode_filter_in_allow_mode() {
    // Given a session whose filter is an allow list naming one of its two
    // skills.
    let (h, _dir) = harness_with_skills(&["alpha", "beta"]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_skill_filter(Some(jinn_core_types::NameFilter {
            mode: jinn_core_types::FilterMode::Allow,
            names: ["alpha".to_owned()].into_iter().collect(),
        }));

    // When the page withholds that skill by toggling it.
    let _ = dispatch(
        ClientMsg::ToggleSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the filter is still an allow list — it was not rewritten as a
    // blocklist — and the skill is withheld.
    let state = h.state.read();
    let filter = state
        .session
        .active_session()
        .skill_filter()
        .expect("a filter was written");
    assert_eq!(filter.mode, jinn_core_types::FilterMode::Allow);
    assert!(!filter.permits("alpha"));
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_loaded_skill_changes_nothing() {
    // Given a session that discovered one skill, permits it, and holds
    // its pinned pair.
    let (h, _dir) = harness_with_skills(&["alpha"]);
    pin_loaded(&h, "alpha");

    // When the page toggles that skill.
    let _ = dispatch(
        ClientMsg::ToggleSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the session still has no filter at all — nothing was written.
    assert!(
        h.state
            .read()
            .session
            .active_session()
            .skill_filter()
            .is_none()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_skill_publishes_nothing() {
    // Given a session that discovered one skill.
    let (h, _dir) = harness_with_skills(&["alpha"]);

    // When the page toggles that skill.
    let _ = dispatch(
        ClientMsg::ToggleSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then no bus message was published.
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_undiscovered_skill_is_refused() {
    // Given a session that discovered one skill.
    let (h, _dir) = harness_with_skills(&["alpha"]);

    // When the page toggles a skill the session never discovered.
    let reply = dispatch(
        ClientMsg::ToggleSkill {
            skill: "phantom".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told so, and the filter is untouched.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        unreachable!("one error frame expected: {reply:?}");
    };
    assert_eq!(error.message, "unknown skill");
    assert!(
        h.state
            .read()
            .session
            .active_session()
            .skill_filter()
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// Skills modal: load
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn loading_a_skill_pins_its_body_as_a_tool_call_and_result() {
    // Given a session that discovered one skill.
    let (h, _dir) = harness_with_skills(&["alpha"]);

    // When the page loads that skill.
    let reply = dispatch(
        ClientMsg::LoadSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then history ends with a `skill` call and a pinned `skill` result
    // carrying the body, and the reply upserts both.
    let state = h.state.read();
    let history = state.session.active_session().history();
    let len = history.len();
    let ChatEntryKind::ToolCall { name, .. } = &history[len - 2].kind else {
        unreachable!("a tool call was expected: {:?}", history[len - 2].kind);
    };
    assert_eq!(name, "skill");
    let ChatEntryKind::ToolResult { name, content, .. } = &history[len - 1].kind else {
        unreachable!("a tool result was expected: {:?}", history[len - 1].kind);
    };
    assert_eq!(name, "skill");
    assert!(content.starts_with("<skill name=\"alpha\""));
    assert!(history[len - 1].is_pinned());
    drop(state);
    let upserts: Vec<_> = reply
        .frames
        .iter()
        .filter(|frame| matches!(frame, ServerMsg::EntryUpsert(_)))
        .collect();
    assert_eq!(upserts.len(), 2);
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_disabled_skill_enables_it_first() {
    // Given a session that discovered one skill and withholds it.
    let (h, _dir) = harness_with_skills(&["alpha"]);
    withhold(&h, "alpha");

    // When the page loads that skill.
    let _ = dispatch(
        ClientMsg::LoadSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the skill is permitted on the session's filter.
    assert!(
        h.state
            .read()
            .session
            .active_session()
            .is_skill_enabled("alpha")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_skill_publishes_only_that_the_session_was_interacted_with() {
    // Given a session that discovered one skill.
    let (h, _dir) = harness_with_skills(&["alpha"]);

    // When the page loads that skill.
    let _ = dispatch(
        ClientMsg::LoadSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then exactly one message was published, naming that interaction.
    assert_eq!(h.audit.names(), ["MarkSessionInteracted"]);
}

#[rstest::rstest]
#[tokio::test]
async fn loading_an_already_loaded_skill_appends_a_notice_and_publishes_nothing() {
    // Given a session that discovered one skill and already holds its
    // pinned pair.
    let (h, _dir) = harness_with_skills(&["alpha"]);
    pin_loaded(&h, "alpha");

    // When the page loads that skill again.
    let _ = dispatch(
        ClientMsg::LoadSkill {
            skill: "alpha".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then a transient notice was appended, and nothing was published.
    let state = h.state.read();
    let history = state.session.active_session().history();
    let ChatEntryKind::Transient(text) = &history[history.len() - 1].kind else {
        unreachable!(
            "a transient was expected: {:?}",
            history[history.len() - 1].kind
        );
    };
    assert!(text.contains("already loaded"));
    drop(state);
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn loading_an_undiscovered_skill_is_refused() {
    // Given a session that discovered one skill.
    let (h, _dir) = harness_with_skills(&["alpha"]);

    // When the page loads a skill the session never discovered.
    let reply = dispatch(
        ClientMsg::LoadSkill {
            skill: "phantom".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told so, and nothing was appended or published.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        unreachable!("one error frame expected: {reply:?}");
    };
    assert_eq!(error.message, "unknown skill");
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

// ---------------------------------------------------------------------------
// Tool rows / toggle
// ---------------------------------------------------------------------------

/// A harness with the given tools in the registry.
fn harness_with_tools(tools: &[(&'static str, &'static str)]) -> Harness {
    harness_seeded(
        empty_providers(),
        &Seed {
            tools: tools.to_vec(),
            ..Seed::default()
        },
    )
}

/// The tool names one rows reply carries, in order.
fn tool_names(reply: &crate::protocol::Reply) -> Vec<String> {
    let [ServerMsg::ToolRows(body)] = reply.frames.as_slice() else {
        unreachable!("one tool_rows frame expected: {reply:?}");
    };
    body.rows.iter().map(|row| row.name.clone()).collect()
}

/// Whether the session's filter permits `tool`.
fn tool_permits(state: &State, tool: &str) -> bool {
    let guard = state.read();
    let session = guard.session.active_session();
    session
        .tool_filter()
        .is_none_or(|filter| filter.permits(tool))
}

#[rstest::rstest]
#[tokio::test]
async fn tool_rows_list_the_registry_tools_sorted_case_insensitively() {
    // Given a registry holding two tools whose names differ in case.
    let h = harness_with_tools(&[("get_time", "Tells the time."), ("Bash", "Runs a command.")]);

    // When the page asks for the tools modal's rows.
    let reply = dispatch(
        ClientMsg::ToolRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then both are listed, case-insensitively sorted by name.
    assert_eq!(tool_names(&reply), ["Bash", "get_time"]);
}

#[rstest::rstest]
#[tokio::test]
async fn tool_rows_carry_the_descriptions_first_sentence() {
    // Given a registry tool whose description has two sentences.
    let h = harness_with_tools(&[("get_time", "Tells the time. Also the date.")]);

    // When the page asks for the tools modal's rows.
    let reply = dispatch(
        ClientMsg::ToolRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the row's description is the first sentence alone.
    let [ServerMsg::ToolRows(body)] = reply.frames.as_slice() else {
        unreachable!("one tool_rows frame expected: {reply:?}");
    };
    assert_eq!(body.rows[0].description, "Tells the time.");
}

#[rstest::rstest]
#[tokio::test]
async fn tool_rows_with_no_registry_answer_no_rows() {
    // Given a state whose registry holds nothing.
    let h = harness();

    // When the page asks for the tools modal's rows.
    let reply = dispatch(
        ClientMsg::ToolRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the frame carries no rows and is not a refusal.
    assert_eq!(tool_names(&reply), [] as [String; 0]);
}

#[rstest::rstest]
#[tokio::test]
async fn tool_rows_match_the_shared_filter() {
    // Given a registry holding two tools.
    let h = harness_with_tools(&[("get_time", "Tells the time."), ("bash", "Runs a command.")]);

    // When the page asks for the rows under a filter only one matches.
    let reply = dispatch(
        ClientMsg::ToolRows {
            filter: "time".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only the matching tool is listed.
    assert_eq!(tool_names(&reply), ["get_time"]);
}

#[rstest::rstest]
#[tokio::test]
async fn tool_rows_split_the_matched_run_for_the_filter() {
    // Given a registry holding one tool.
    let h = harness_with_tools(&[("get_time", "Tells the time.")]);

    // When the page asks for the rows under a filter the row matches.
    let reply = dispatch(
        ClientMsg::ToolRows {
            filter: "time".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the row's text is split into runs, at least one of them marked
    // matched — the matcher places its hits wherever they score best
    // across `{name} {description}`, so the field is not pinned here, only
    // that the browser has a stretch to highlight.
    let [ServerMsg::ToolRows(body)] = reply.frames.as_slice() else {
        unreachable!("one tool_rows frame expected: {reply:?}");
    };
    let all_runs = body.rows[0]
        .name_runs
        .iter()
        .chain(body.rows[0].description_runs.iter());
    assert!(
        all_runs
            .clone()
            .any(|run| run.matched && !run.text.is_empty())
    );
    // And the runs still reconstruct the row's two fields.
    let name: String = body.rows[0]
        .name_runs
        .iter()
        .map(|run| run.text.as_str())
        .collect();
    assert_eq!(name, "get_time");
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_enabled_tool_withholds_it_in_a_deny_filter() {
    // Given a registry holding two tools, both permitted.
    let h = harness_with_tools(&[("get_time", "Tells the time."), ("bash", "Runs a command.")]);
    let tool = "get_time";

    // When the page toggles one.
    say(
        &h,
        ClientMsg::ToggleTool {
            tool: tool.to_owned(),
        },
    )
    .await;

    // Then the session's filter is a deny filter naming that tool alone.
    let guard = h.state.read();
    let filter = guard
        .session
        .active_session()
        .tool_filter()
        .expect("a filter");
    assert_eq!(filter.mode, jinn_core_types::FilterMode::Deny);
    assert!(!filter.permits(tool));
    assert!(filter.permits("bash"));
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_disabled_tool_permits_it_again() {
    // Given a registry holding two tools, one already withheld.
    let h = harness_with_tools(&[("get_time", "Tells the time."), ("bash", "Runs a command.")]);
    let tool = "get_time";
    say(
        &h,
        ClientMsg::ToggleTool {
            tool: tool.to_owned(),
        },
    )
    .await;
    assert!(!tool_permits(&h.state, tool));

    // When the page toggles it again.
    say(
        &h,
        ClientMsg::ToggleTool {
            tool: tool.to_owned(),
        },
    )
    .await;

    // Then it is permitted again, and the other still is.
    assert!(tool_permits(&h.state, tool));
    assert!(tool_permits(&h.state, "bash"));
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_tool_replies_with_rows_marking_it_disabled() {
    // Given a registry holding one permitted tool.
    let h = harness_with_tools(&[("get_time", "Tells the time.")]);

    // When the page toggles it.
    let reply = dispatch(
        ClientMsg::ToggleTool {
            tool: "get_time".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the reply's rows mark it disabled.
    let [ServerMsg::ToolRows(body)] = reply.frames.as_slice() else {
        unreachable!("one tool_rows frame expected: {reply:?}");
    };
    assert!(!body.rows[0].enabled);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_tool_publishes_nothing() {
    // Given a registry holding one tool.
    let h = harness_with_tools(&[("get_time", "Tells the time.")]);

    // When the page toggles it.
    say(
        &h,
        ClientMsg::ToggleTool {
            tool: "get_time".to_owned(),
        },
    )
    .await;

    // Then nothing was published.
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_unknown_tool_is_refused() {
    // Given a registry holding one tool.
    let h = harness_with_tools(&[("get_time", "Tells the time.")]);

    // When the page toggles a tool the registry does not offer.
    let reply = dispatch(
        ClientMsg::ToggleTool {
            tool: "phantom".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told so, and the session holds no filter.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        unreachable!("one error frame expected: {reply:?}");
    };
    assert_eq!(error.message, "unknown tool");
    assert!(
        h.state
            .read()
            .session
            .active_session()
            .tool_filter()
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// MCP rows / toggle
// ---------------------------------------------------------------------------

/// A harness with the given servers in the `[mcp]` config section.
fn harness_with_mcp(servers: &[(&'static str, &'static str)]) -> Harness {
    harness_seeded(
        empty_providers(),
        &Seed {
            mcp_servers: servers.to_vec(),
            ..Seed::default()
        },
    )
}

/// The MCP names one rows reply carries, in order.
fn mcp_names(reply: &crate::protocol::Reply) -> Vec<String> {
    let [ServerMsg::McpRows(body)] = reply.frames.as_slice() else {
        unreachable!("one mcp_rows frame expected: {reply:?}");
    };
    body.rows.iter().map(|row| row.name.clone()).collect()
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_list_the_configured_servers_sorted_case_insensitively() {
    // Given a config holding two servers whose names differ in case.
    let h = harness_with_mcp(&[
        ("echo", "jinn lua serve a.lua"),
        ("Browser", "jinn mcp browser"),
    ]);

    // When the page asks for the MCP modal's rows.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then both are listed, case-insensitively sorted by name.
    assert_eq!(mcp_names(&reply), ["Browser", "echo"]);
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_carry_the_launch_summary_as_the_description() {
    // Given a config holding one server.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);

    // When the page asks for the MCP modal's rows.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the row's description is the launch summary.
    let [ServerMsg::McpRows(body)] = reply.frames.as_slice() else {
        unreachable!("one mcp_rows frame expected: {reply:?}");
    };
    assert_eq!(body.rows[0].description, "jinn lua serve a.lua");
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_with_no_configured_servers_answer_no_rows() {
    // Given a config holding no servers.
    let h = harness();

    // When the page asks for the MCP modal's rows.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the frame carries no rows and is not a refusal.
    assert_eq!(mcp_names(&reply), [] as [String; 0]);
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_match_the_shared_filter() {
    // Given a config holding two servers.
    let h = harness_with_mcp(&[
        ("echo", "jinn lua serve a.lua"),
        ("weather", "weather-server"),
    ]);

    // When the page asks for the rows under a filter only one matches.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: "wea".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only the matching server is listed.
    assert_eq!(mcp_names(&reply), ["weather"]);
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_mark_a_disabled_server_off_whatever_the_cell_reports() {
    // Given a config holding one server the session has not enabled, whose
    // runtime cell reports a connection still running.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);
    let session_id = active_id(&h.state);
    h.handle.mcp_runtime_cell().update(|runtime| {
        runtime.set_status(
            &session_id,
            "echo",
            jinn_mcp_msg::McpConnectionStatus::Running,
        );
    });

    // When the page asks for the MCP modal's rows.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the badge reads `off` — the stale report does not surface.
    let [ServerMsg::McpRows(body)] = reply.frames.as_slice() else {
        unreachable!("one mcp_rows frame expected: {reply:?}");
    };
    assert_eq!(body.rows[0].badge, jinn_webui2_msg::McpBadgeBody::Off);
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_mark_an_enabled_server_running_when_the_cell_says_so() {
    // Given a config holding one server the session enabled, whose runtime
    // cell reports the connection running.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);
    let session_id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_enabled_mcp_servers(std::collections::BTreeSet::from(["echo".to_owned()]));
    h.handle.mcp_runtime_cell().update(|runtime| {
        runtime.set_status(
            &session_id,
            "echo",
            jinn_mcp_msg::McpConnectionStatus::Running,
        );
    });

    // When the page asks for the MCP modal's rows.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the badge reads `running`.
    let [ServerMsg::McpRows(body)] = reply.frames.as_slice() else {
        unreachable!("one mcp_rows frame expected: {reply:?}");
    };
    assert_eq!(body.rows[0].badge, jinn_webui2_msg::McpBadgeBody::Running);
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_rows_read_a_singletons_status_for_any_session() {
    // Given a config holding one singleton-like server the session enabled,
    // whose runtime cell reports it running under the singleton bucket.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_enabled_mcp_servers(std::collections::BTreeSet::from(["echo".to_owned()]));
    h.handle.mcp_runtime_cell().update(|runtime| {
        runtime.set_singleton_status("echo", jinn_mcp_msg::McpConnectionStatus::Running);
    });

    // When the page asks for the MCP modal's rows.
    let reply = dispatch(
        ClientMsg::McpRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the badge reads `running`, not a per-session `starting`.
    let [ServerMsg::McpRows(body)] = reply.frames.as_slice() else {
        unreachable!("one mcp_rows frame expected: {reply:?}");
    };
    assert_eq!(body.rows[0].badge, jinn_webui2_msg::McpBadgeBody::Running);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_disabled_server_enables_it() {
    // Given a config holding one server the session has not enabled.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);

    // When the page toggles it.
    say(
        &h,
        ClientMsg::ToggleMcp {
            server: "echo".to_owned(),
        },
    )
    .await;

    // Then the session's enabled set names it.
    let guard = h.state.read();
    assert!(
        guard
            .session
            .active_session()
            .enabled_mcp_servers()
            .contains("echo")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_enabled_server_disables_it() {
    // Given a config holding one server the session already enabled.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_enabled_mcp_servers(std::collections::BTreeSet::from(["echo".to_owned()]));

    // When the page toggles it.
    say(
        &h,
        ClientMsg::ToggleMcp {
            server: "echo".to_owned(),
        },
    )
    .await;

    // Then the session's enabled set no longer names it.
    let guard = h.state.read();
    assert!(
        !guard
            .session
            .active_session()
            .enabled_mcp_servers()
            .contains("echo")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_server_publishes_the_full_desired_set() {
    // Given a config holding two servers, one already enabled.
    let h = harness_with_mcp(&[
        ("echo", "jinn lua serve a.lua"),
        ("weather", "weather-server"),
    ]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_enabled_mcp_servers(std::collections::BTreeSet::from(["echo".to_owned()]));

    // When the page toggles the other one on.
    say(
        &h,
        ClientMsg::ToggleMcp {
            server: "weather".to_owned(),
        },
    )
    .await;

    // Then one message named the full desired set — both servers.
    let published = h.audit.of_type::<jinn_mcp_msg::McpEnablementChanged>();
    assert_eq!(published.len(), 1);
    assert_eq!(
        published[0].enabled,
        std::collections::BTreeSet::from(["echo".to_owned(), "weather".to_owned()])
    );
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_a_server_publishes_nothing_else() {
    // Given a config holding one server.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);

    // When the page toggles it.
    say(
        &h,
        ClientMsg::ToggleMcp {
            server: "echo".to_owned(),
        },
    )
    .await;

    // Then the only message published is the enablement change — no persist.
    assert_eq!(h.audit.names(), ["McpEnablementChanged"]);
}

#[rstest::rstest]
#[tokio::test]
async fn toggling_an_unknown_server_is_refused() {
    // Given a config holding one server.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);

    // When the page toggles a server the config does not hold.
    let reply = dispatch(
        ClientMsg::ToggleMcp {
            server: "phantom".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told so, nothing was published, and the enabled set
    // is untouched.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        unreachable!("one error frame expected: {reply:?}");
    };
    assert_eq!(error.message, "unknown mcp server");
    assert_eq!(h.audit.names(), Vec::<&str>::new());
    assert!(
        h.state
            .read()
            .session
            .active_session()
            .enabled_mcp_servers()
            .is_empty()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_runtime_store_pushes_rows_in_the_last_asked_filter() {
    // Given a config holding one server the session enabled, whose modal
    // last asked for rows under a filter, and a connected page.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_enabled_mcp_servers(std::collections::BTreeSet::from(["echo".to_owned()]));
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = dispatch(
        ClientMsg::McpRows {
            filter: "ec".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;
    drain(&mut inbox);

    // When the runtime cell is written and the coordinator's stored event
    // is handled.
    let session_id = active_id(&h.state);
    h.handle.mcp_runtime_cell().update(|runtime| {
        runtime.set_status(
            &session_id,
            "echo",
            jinn_mcp_msg::McpConnectionStatus::Running,
        );
    });
    crate::outbound::mcp_runtime_stored(&h.handle);

    // Then the page receives fresh rows, in the filter it last asked, with
    // the badge now running.
    let frames = drain(&mut inbox);
    let [ServerMsg::McpRows(body)] = frames.as_slice() else {
        unreachable!("one mcp_rows frame expected: {frames:?}");
    };
    assert_eq!(body.filter, "ec");
    assert_eq!(body.rows[0].badge, jinn_webui2_msg::McpBadgeBody::Running);
}

#[rstest::rstest]
#[tokio::test]
async fn a_runtime_store_for_a_session_with_no_mcp_modal_pushes_nothing() {
    // Given a config holding one server, and a page whose modal never asked.
    let h = harness_with_mcp(&[("echo", "jinn lua serve a.lua")]);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the stored event is handled.
    crate::outbound::mcp_runtime_stored(&h.handle);

    // Then nothing was pushed.
    assert_eq!(drain(&mut inbox).len(), 0);
}

// ---------------------------------------------------------------------------
// Persona rows / switch
// ---------------------------------------------------------------------------

/// A harness with the given personas in the catalog.
fn harness_with_personas(personas: &[(&'static str, &'static str, bool)]) -> Harness {
    harness_seeded(
        empty_providers(),
        &Seed {
            personas: personas.to_vec(),
            ..Seed::default()
        },
    )
}

/// The persona names one rows reply carries, in order.
fn persona_names(reply: &crate::protocol::Reply) -> Vec<String> {
    let [ServerMsg::PersonaRows(body)] = reply.frames.as_slice() else {
        unreachable!("one persona_rows frame expected: {reply:?}");
    };
    body.rows.iter().map(|row| row.name.clone()).collect()
}

#[rstest::rstest]
#[tokio::test]
async fn persona_rows_follow_the_catalogs_order() {
    // Given a catalog seeded in a non-alphabetical order. The catalog is a
    // name-keyed map, so its own order is alphabetical whatever the seed
    // order; the modal must follow the catalog, not re-sort.
    let h = harness_with_personas(&[
        ("brainstorm", "Explores the problem.", true),
        ("reviewer", "Reviews code.", true),
        ("planner", "Plans the work.", true),
    ]);

    // When the page asks for the persona modal's rows.
    let reply = dispatch(
        ClientMsg::PersonaRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then all three are listed, in the catalog's order.
    assert_eq!(persona_names(&reply), ["brainstorm", "planner", "reviewer"]);
}

#[rstest::rstest]
#[tokio::test]
async fn persona_rows_mark_the_sessions_persona_active() {
    // Given a catalog holding two personas, one of them the session's.
    let h = harness_with_personas(&[
        ("brainstorm", "Explores the problem.", true),
        ("reviewer", "Reviews code.", true),
    ]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_persona_name("reviewer".to_owned());

    // When the page asks for the persona modal's rows.
    let reply = dispatch(
        ClientMsg::PersonaRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then exactly that one is marked active.
    let [ServerMsg::PersonaRows(body)] = reply.frames.as_slice() else {
        unreachable!("one persona_rows frame expected: {reply:?}");
    };
    let active: Vec<&str> = body
        .rows
        .iter()
        .filter(|row| row.is_active)
        .map(|row| row.name.as_str())
        .collect();
    assert_eq!(active, ["reviewer"]);
}

#[rstest::rstest]
#[tokio::test]
async fn persona_rows_match_the_shared_filter() {
    // Given a catalog holding two personas.
    let h = harness_with_personas(&[
        ("brainstorm", "Explores the problem.", true),
        ("reviewer", "Reviews code.", true),
    ]);

    // When the page asks for the rows under a filter only one matches.
    let reply = dispatch(
        ClientMsg::PersonaRows {
            filter: "revie".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only the matching persona is listed.
    assert_eq!(persona_names(&reply), ["reviewer"]);
}

#[rstest::rstest]
#[tokio::test]
async fn switching_persona_writes_the_sessions_persona() {
    // Given a catalog holding two personas.
    let h = harness_with_personas(&[
        ("brainstorm", "Explores the problem.", true),
        ("reviewer", "Reviews code.", true),
    ]);

    // When the page switches to one.
    say(
        &h,
        ClientMsg::SwitchPersona {
            persona: "reviewer".to_owned(),
        },
    )
    .await;

    // Then the session's persona is that one.
    let guard = h.state.read();
    assert_eq!(guard.session.active_session().persona_name(), "reviewer");
}

#[rstest::rstest]
#[tokio::test]
async fn switching_persona_publishes_only_the_session_persist() {
    // Given a catalog holding one persona with a handoff block.
    let h = harness_with_personas(&[("reviewer", "Reviews code.", true)]);

    // When the page switches to it.
    say(
        &h,
        ClientMsg::SwitchPersona {
            persona: "reviewer".to_owned(),
        },
    )
    .await;

    // Then only the session persist is published: the page's persona pick
    // is session-only, so no seed is written.
    assert_eq!(h.audit.names(), ["MarkSessionInteracted"]);
}

#[rstest::rstest]
#[tokio::test]
async fn switching_persona_leaves_the_seed_persona_untouched() {
    // Given a seeded persona and a catalog holding another.
    let h = harness_with_personas(&[
        ("brainstorm", "Explores the problem.", true),
        ("reviewer", "Reviews code.", true),
    ]);
    h.state.with_frontend_app_state(|ops| {
        ops.set(jinn_preferences_config::app_state_file::AppStateFile {
            persona_name: Some("brainstorm".to_owned()),
            ..jinn_preferences_config::app_state_file::AppStateFile::default()
        });
    });

    // When the page switches to the other.
    say(
        &h,
        ClientMsg::SwitchPersona {
            persona: "reviewer".to_owned(),
        },
    )
    .await;

    // Then the session carries the pick, and the seed is still the first.
    let guard = h.state.read();
    assert_eq!(guard.session.active_session().persona_name(), "reviewer");
    assert_eq!(
        guard.frontend.app_state.persona_name.as_deref(),
        Some("brainstorm")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn switching_persona_with_a_handoff_block_appends_no_entry() {
    // Given a catalog holding one persona that carries a handoff block.
    let h = harness_with_personas(&[("reviewer", "Reviews code.", true)]);

    // When the page switches to it.
    let reply = dispatch(
        ClientMsg::SwitchPersona {
            persona: "reviewer".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then nothing was appended, and the reply carries no upsert.
    assert_eq!(h.state.read().session.active_session().history().len(), 0);
    assert_eq!(reply.frames.len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn switching_to_a_blockless_persona_appends_the_shared_error_message() {
    // Given a catalog holding one persona with no handoff block.
    let h = harness_with_personas(&[("blockless", "No block here.", false)]);

    // When the page switches to it.
    say(
        &h,
        ClientMsg::SwitchPersona {
            persona: "blockless".to_owned(),
        },
    )
    .await;

    // Then one error entry carries the shared message.
    let guard = h.state.read();
    let history: &[ChatEntry] = guard.session.active_session().history();
    let [entry] = history else {
        unreachable!("one entry expected: {history:?}");
    };
    assert!(matches!(entry.kind, ChatEntryKind::Error(_)));
    let ChatEntryKind::Error(text) = &entry.kind else {
        unreachable!("an error was expected");
    };
    assert_eq!(
        text.as_str(),
        jinn_persona_msg::missing_compaction_block_message("blockless")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn switching_to_a_blockless_persona_delivers_the_entry_in_the_reply() {
    // Given a catalog holding one persona with no handoff block.
    let h = harness_with_personas(&[("blockless", "No block here.", false)]);

    // When the page switches to it.
    let reply = dispatch(
        ClientMsg::SwitchPersona {
            persona: "blockless".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the reply carries the entry's upsert.
    let [ServerMsg::EntryUpsert(upsert)] = reply.frames.as_slice() else {
        unreachable!("one upsert frame expected: {reply:?}");
    };
    assert_eq!(upsert.index, 0);
    assert_eq!(upsert.entry.kind, "error");
}

#[rstest::rstest]
#[tokio::test]
async fn switching_to_an_unknown_persona_is_refused() {
    // Given a catalog holding one persona.
    let h = harness_with_personas(&[("reviewer", "Reviews code.", true)]);

    // When the page switches to one the catalog does not hold.
    let reply = dispatch(
        ClientMsg::SwitchPersona {
            persona: "phantom".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told so, and nothing was written, appended, or
    // published.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        unreachable!("one error frame expected: {reply:?}");
    };
    assert_eq!(error.message, "unknown persona");
    assert_eq!(h.state.read().session.active_session().history().len(), 0);
    assert_eq!(h.audit.names(), Vec::<&str>::new());
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// A 1×1 PNG, as the wire carries it.
const TINY_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

fn upload(name: &str, data_base64: &str) -> jinn_webui2_msg::ImageUploadBody {
    jinn_webui2_msg::ImageUploadBody {
        name: name.to_owned(),
        data_base64: data_base64.to_owned(),
    }
}

/// How many image attachments the last `EnqueueUserMessage` carried.
fn last_enqueued_attachment_count(h: &Harness) -> usize {
    let published = h.audit.of_type::<EnqueueUserMessage>();
    match &published[published.len() - 1].entry.kind {
        ChatEntryKind::User { attachments, .. } => attachments.len(),
        _ => 0,
    }
}

#[rstest::rstest]
#[tokio::test]
async fn send_with_an_image_enqueues_a_user_entry_carrying_it() {
    // Given an idle session.
    let h = harness();

    // When the page sends a message with one image.
    say(
        &h,
        ClientMsg::Send {
            text: "look".to_owned(),
            images: vec![upload("dot.png", TINY_PNG)],
            clips: vec![],
        },
    )
    .await;

    // Then the enqueued user entry carries one image attachment.
    assert_eq!(last_enqueued_attachment_count(&h), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn send_with_an_image_and_no_text_is_accepted() {
    // Given an idle session.
    let h = harness();

    // When the page sends nothing but an image.
    say(
        &h,
        ClientMsg::Send {
            text: String::new(),
            images: vec![upload("dot.png", TINY_PNG)],
            clips: vec![],
        },
    )
    .await;

    // Then the message is enqueued rather than refused as empty.
    assert_eq!(h.audit.of_type::<EnqueueUserMessage>().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn send_of_a_non_image_is_refused_naming_its_position() {
    // Given an idle session.
    let h = harness();

    // When the page sends bytes that are not an image.
    let reply = dispatch(
        ClientMsg::Send {
            text: "look".to_owned(),
            images: vec![upload("notes.txt", "aGVsbG8=")],
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal names the offender's position.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected one error frame, got {reply:?}");
    };
    assert!(
        error
            .message
            .contains("image 0 is not a recognized image format")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_refused_image_send_publishes_nothing() {
    // Given an idle session.
    let h = harness();

    // When the page sends bytes that are not an image.
    let _ = dispatch(
        ClientMsg::Send {
            text: "look".to_owned(),
            images: vec![upload("notes.txt", "aGVsbG8=")],
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then nothing reached the bus.
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn send_with_an_uploaded_clip_enqueues_a_user_entry_carrying_the_clip() {
    // Given an idle session and a clip the upload route staged.
    let h = harness();
    let id = h.handle.uploads().stage(crate::upload::StagedClip {
        attachment: jinn_core_types::attachment::Attachment::video(
            "video/webm".to_owned(),
            vec![9, 9, 9],
            Some(12_000),
        ),
    });

    // When the page sends a message naming the clip by id, with no text.
    say(
        &h,
        ClientMsg::Send {
            text: String::new(),
            images: Vec::new(),
            clips: vec![ClipRefBody {
                id,
                name: "take.webm".to_owned(),
            }],
        },
    )
    .await;

    // Then the enqueued entry is a user entry carrying that video clip —
    // kind, bytes, and duration — and the staging is empty.
    let enqueued = h.audit.of_type::<EnqueueUserMessage>();
    assert_eq!(enqueued.len(), 1);
    let jinn_core_types::ChatEntryKind::User { attachments, .. } = &enqueued[0].entry.kind else {
        panic!("expected a user entry");
    };
    assert_eq!(attachments.len(), 1);
    assert!(attachments[0].is_video());
    assert_eq!(attachments[0].data(), &[9, 9, 9]);
    assert_eq!(attachments[0].duration_ms(), Some(12_000));
    assert!(
        h.handle
            .uploads()
            .take_all(&["anything".to_owned()])
            .is_none()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn send_naming_a_clip_the_server_does_not_hold_is_refused_by_its_name() {
    // Given an idle session and nothing staged.
    let h = harness();

    // When the page sends a message naming a clip id nothing staged.
    let reply = dispatch(
        ClientMsg::Send {
            text: "watch".to_owned(),
            images: Vec::new(),
            clips: vec![ClipRefBody {
                id: "no-such-id".to_owned(),
                name: "gone.webm".to_owned(),
            }],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal names the clip, and nothing reached the bus.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected one error frame, got {reply:?}");
    };
    assert!(error.message.contains("gone.webm"), "{}", error.message);
    assert!(
        error.message.contains("upload it again"),
        "{}",
        error.message
    );
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn send_with_an_oversize_image_is_refused_naming_its_size() {
    // Given an idle session.
    let h = harness();
    // One byte over the cap: 5 MB + 1 of zeroes, base64-encoded.
    let oversize = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .encode(vec![0u8; crate::attachment::MAX_IMAGE_BYTES + 1])
    };

    // When the page sends it.
    let reply = dispatch(
        ClientMsg::Send {
            text: "look".to_owned(),
            images: vec![upload("big.bin", &oversize)],
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal names the size, the cap, and the way out.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected one error frame, got {reply:?}");
    };
    assert!(
        error
            .message
            .contains("the limit is 5242880 — resize it first"),
        "{}",
        error.message
    );
}

#[rstest::rstest]
#[tokio::test]
async fn queue_with_an_image_still_enqueues() {
    // Given a session running a turn.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page queues a message with one image.
    say(
        &h,
        ClientMsg::Queue {
            text: "after".to_owned(),
            images: vec![upload("dot.png", TINY_PNG)],
            clips: vec![],
        },
    )
    .await;

    // Then the enqueued user entry carries one image attachment.
    assert_eq!(last_enqueued_attachment_count(&h), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn send_with_an_image_while_busy_is_refused_before_ingestion() {
    // Given a session running a turn.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page sends an image to the busy session.
    let reply = dispatch(
        ClientMsg::Send {
            text: "look".to_owned(),
            images: vec![upload("dot.png", TINY_PNG)],
            clips: vec![],
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the busy refusal is the answer, and nothing reached the bus.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    // And the session was never marked interacted.
    assert_eq!(h.audit.names().len(), 0);
}

// ---------------------------------------------------------------------------
// Applet rows / push
// ---------------------------------------------------------------------------

/// The one `applet_rows` frame a reply carries.
fn applet_body(reply: &crate::protocol::Reply) -> &jinn_webui2_msg::AppletRowsBody {
    let [ServerMsg::AppletRows(body)] = reply.frames.as_slice() else {
        unreachable!("one applet_rows frame expected: {reply:?}");
    };
    body
}

/// The applet ids one rows body lists, in order.
fn applet_ids(body: &jinn_webui2_msg::AppletRowsBody) -> Vec<&str> {
    body.rows.iter().map(|row| row.id.as_str()).collect()
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_publish_the_rescan_then_the_wake() {
    // Given a harness with a saved applet.
    let h = harness_with_applets(&[("quiz", "Quiz")], Some("http://127.0.0.1:41234"));

    // When the page asks for the applets modal's rows.
    let _ = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the rescan reached the bus first and the wake second — the
    // TUI picker opener's own pair, in its order.
    assert_eq!(h.audit.names(), ["RescanApplets", "WakeAppletsServer"]);
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_answer_one_frame_echoing_the_filter() {
    // Given a harness with a saved applet.
    let h = harness_with_applets(&[("quiz", "Quiz")], Some("http://127.0.0.1:41234"));

    // When the page asks under a filter that matches it.
    let reply = dispatch(
        ClientMsg::AppletRows {
            filter: "qui".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the one reply is the rows frame, in the filter asked.
    assert_eq!(reply.frames.len(), 1);
    let body = applet_body(&reply);
    assert_eq!(body.filter, "qui");
    assert_eq!(applet_ids(body), ["quiz"]);
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_link_each_row_to_the_serving_origin() {
    // Given two applets and a bound web UI.
    let h = harness_with_applets(
        &[("sales", "Sales"), ("quiz", "Quiz")],
        Some("http://127.0.0.1:41234"),
    );

    // When the page asks for the rows.
    let reply = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then each row carries the applets URL — bind, `/applets/<id>/`, the
    // trailing slash — and the body names the serving phase.
    let body = applet_body(&reply);
    let hrefs: Vec<&str> = body
        .rows
        .iter()
        .filter_map(|row| row.href.as_deref())
        .collect();
    assert_eq!(
        hrefs,
        [
            "http://127.0.0.1:41234/applets/sales/",
            "http://127.0.0.1:41234/applets/quiz/"
        ]
    );
    assert!(body.serving);
    assert_eq!(body.origin, "http://127.0.0.1:41234");
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_while_offline_answer_rows_without_an_href() {
    // Given a saved applet and a dormant server.
    let h = harness_with_applets(&[("quiz", "Quiz")], None);

    // When the page asks for the rows.
    let reply = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the row is still listed but carries no href, and the body says
    // the server is offline with an empty origin.
    let body = applet_body(&reply);
    assert_eq!(applet_ids(body), ["quiz"]);
    assert!(body.rows[0].href.is_none());
    assert!(!body.serving);
    assert_eq!(body.origin, "");
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_refuse_an_href_for_an_id_failing_the_gate() {
    // Given a serving server whose catalog carries a traversal id.
    let h = harness_with_applets(&[("../escape", "Escape")], Some("http://127.0.0.1:41234"));

    // When the page asks for the rows.
    let reply = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the row renders without an href even though the server is
    // serving — a hand-edited catalog cannot inject a path.
    let body = applet_body(&reply);
    assert_eq!(applet_ids(body), ["../escape"]);
    assert!(body.rows[0].href.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_with_an_empty_filter_keep_the_catalog_order_unmarked() {
    // Given a catalog already ordered newest-first.
    let h = harness_with_applets(&[("newest", "Newest"), ("older", "Older")], None);

    // When the page asks with an empty filter.
    let reply = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then every row is in the catalog's order, and none is marked.
    let body = applet_body(&reply);
    assert_eq!(applet_ids(body), ["newest", "older"]);
    assert!(
        body.rows
            .iter()
            .all(|row| row.title_runs.iter().all(|run| !run.matched)),
        "an empty filter marks nothing: {:?}",
        body.rows
    );
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_filter_by_title_and_mark_the_matched_run() {
    // Given three applets.
    let h = harness_with_applets(
        &[
            ("alpha", "Alpha Report"),
            ("beta", "Beta Dashboard"),
            ("gamma", "Gamma Quiz"),
        ],
        None,
    );

    // When the page asks under a filter only one title matches.
    let reply = dispatch(
        ClientMsg::AppletRows {
            filter: "alp".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only that row answers, with its matched run marked.
    let body = applet_body(&reply);
    assert_eq!(applet_ids(body), ["alpha"]);
    let matched: Vec<&str> = body.rows[0]
        .title_runs
        .iter()
        .filter(|run| run.matched)
        .map(|run| run.text.as_str())
        .collect();
    assert_eq!(matched, ["Alp"]);
}

#[rstest::rstest]
#[tokio::test]
async fn applet_rows_remember_the_filter_for_a_later_push() {
    // Given a harness with a saved applet.
    let h = harness_with_applets(&[("quiz", "Quiz")], None);

    // When the page asks under a filter.
    let _ = dispatch(
        ClientMsg::AppletRows {
            filter: "qui".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the handle remembers that filter — the one a later push
    // answers in.
    assert_eq!(h.handle.applet_filter().as_deref(), Some("qui"));
}

#[rstest::rstest]
#[tokio::test]
async fn applets_rescanned_pushes_the_events_catalog_not_the_cells() {
    // Given a cell holding row A, while the event carries row B — the
    // republisher has not written the cell yet.
    let h = harness_with_applets(&[("stale", "Stale")], Some("http://127.0.0.1:41234"));
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;
    drain(&mut inbox);
    let event_catalog = jinn_applets_msg::AppletsCatalog {
        entries: vec![jinn_applets_msg::AppletEntry {
            id: "fresh".to_owned(),
            title: "Fresh".to_owned(),
            created_at: String::new(),
        }],
    };

    // When the rescanned event is handled.
    crate::outbound::applets_rescanned(&h.handle, &event_catalog);

    // Then the pushed frame lists B — the event's catalog — never the
    // cell's stale A.
    let frames = drain(&mut inbox);
    let [ServerMsg::AppletRows(body)] = frames.as_slice() else {
        unreachable!("one applet_rows frame expected: {frames:?}");
    };
    assert_eq!(applet_ids(body), ["fresh"]);
}

#[rstest::rstest]
#[tokio::test]
async fn applets_serving_changed_pushes_the_events_phase_over_the_cell_catalog() {
    // Given an open modal whose cell is offline and holds one applet.
    let h = harness_with_applets(&[("quiz", "Quiz")], None);
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = dispatch(
        ClientMsg::AppletRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;
    drain(&mut inbox);

    // When a serving event lands: the web UI bound an origin.
    crate::outbound::applets_serving_changed(&h.handle, true, "http://127.0.0.1:4321");

    // Then the pushed frame carries the event's phase — online, with the
    // event's origin in every href — over the cell's catalog.
    let frames = drain(&mut inbox);
    let [ServerMsg::AppletRows(body)] = frames.as_slice() else {
        unreachable!("one applet_rows frame expected: {frames:?}");
    };
    assert!(body.serving);
    assert_eq!(body.origin, "http://127.0.0.1:4321");
    assert_eq!(
        body.rows[0].href.as_deref(),
        Some("http://127.0.0.1:4321/applets/quiz/")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn applets_rescanned_with_no_modal_open_pushes_nothing() {
    // Given a harness with a saved applet and no modal that ever asked.
    let h = harness_with_applets(&[("quiz", "Quiz")], None);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When a rescanned event is handled.
    crate::outbound::applets_rescanned(&h.handle, &jinn_applets_msg::AppletsCatalog::default());

    // Then nothing was pushed — nobody is looking.
    assert_eq!(drain(&mut inbox).len(), 0);
}

// ---------------------------------------------------------------------------
// Cwd modal
// ---------------------------------------------------------------------------

/// A harness whose active session runs in `dir`, so a relative draft path
/// resolves against it the way a real session's would.
fn harness_in(dir: &marked_path::MarkedPathBuf<marked_path::Absolute>) -> Harness {
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .set_cwd(dir.clone());
    h
}

/// A temp root holding a real subdirectory `sub` and a regular file `a_file`.
/// The second element is the root itself, already typed as absolute.
fn cwd_fixture() -> (
    jinn_testutil::JinnTempDir,
    marked_path::MarkedPathBuf<marked_path::Absolute>,
) {
    let dir = jinn_testutil::tempdir();
    std::fs::create_dir_all(dir.path.join("sub").expect("temp root joins a bare name"))
        .expect("fixture subdirectory is created");
    std::fs::write(
        dir.path
            .join("a_file")
            .expect("temp root joins a bare name"),
        "x",
    )
    .expect("fixture file is written");
    let root = dir.path.clone();
    (dir, root)
}

#[rstest::rstest]
#[tokio::test]
async fn check_cwd_of_an_existing_directory_answers_ok_with_the_canonical_path() {
    // Given a session running in a directory that holds `sub`.
    let (dir, root) = cwd_fixture();
    let h = harness_in(&root);

    // When the page asks about the relative path `sub`.
    let reply = dispatch(
        ClientMsg::CheckCwd {
            text: "sub".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the verdict is ok, carrying the resolved subdirectory.
    let [ServerMsg::CwdCheck(body)] = reply.frames.as_slice() else {
        unreachable!("the check answers one cwd_check frame");
    };
    let sub = dir.path.join("sub").expect("temp root joins a bare name");
    assert_eq!(
        body.verdict,
        CwdVerdict::Ok {
            path: sub.to_string()
        }
    );
    // And the frame names the session the check resolved against.
    assert_eq!(body.session_id, active_id(&h.state));
}

#[rstest::rstest]
#[tokio::test]
async fn check_cwd_echoes_the_text_untrimmed() {
    // Given a session running in a directory that holds `sub`.
    let (_dir, root) = cwd_fixture();
    let h = harness_in(&root);

    // When the page asks about ` sub `, whitespace included.
    let reply = dispatch(
        ClientMsg::CheckCwd {
            text: " sub ".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the reply's text is exactly what was sent — the page matches a
    // reply against its draft by equality.
    let [ServerMsg::CwdCheck(body)] = reply.frames.as_slice() else {
        unreachable!("the check answers one cwd_check frame");
    };
    assert_eq!(body.text, " sub ");
}

#[rstest::rstest]
#[tokio::test]
async fn check_cwd_of_a_file_answers_not_a_directory() {
    // Given a session running in a directory that holds the file `a_file`.
    let (_dir, root) = cwd_fixture();
    let h = harness_in(&root);

    // When the page asks about the file.
    let reply = dispatch(
        ClientMsg::CheckCwd {
            text: "a_file".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the verdict is not_a_directory, naming the file.
    let [ServerMsg::CwdCheck(body)] = reply.frames.as_slice() else {
        unreachable!("the check answers one cwd_check frame");
    };
    assert!(matches!(
        body.verdict,
        CwdVerdict::NotADirectory { ref path } if path.ends_with("a_file")
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn check_cwd_of_whitespace_answers_empty() {
    // Given a session.
    let h = harness();

    // When the page asks about whitespace.
    let reply = dispatch(
        ClientMsg::CheckCwd {
            text: "   ".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the verdict is empty.
    let [ServerMsg::CwdCheck(body)] = reply.frames.as_slice() else {
        unreachable!("the check answers one cwd_check frame");
    };
    assert_eq!(body.verdict, CwdVerdict::Empty);
}

#[rstest::rstest]
#[tokio::test]
async fn check_cwd_with_no_active_session_is_refused() {
    // Given an instance with no active session.
    let h = harness();
    let id = active_id(&h.state);
    h.state.write().session.remove_without_replacement(&id);

    // When the page asks about a path.
    let reply = dispatch(
        ClientMsg::CheckCwd {
            text: "~/code".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
}

#[rstest::rstest]
#[tokio::test]
async fn set_cwd_publishes_set_session_cwd_with_the_resolved_path() {
    // Given a session running in a directory that holds `sub`.
    let (dir, root) = cwd_fixture();
    let h = harness_in(&root);
    let id = active_id(&h.state);

    // When the page accepts the relative path `sub`.
    say(
        &h,
        ClientMsg::SetCwd {
            text: "sub".to_owned(),
        },
    )
    .await;

    // Then exactly one SetSessionCwd is published, naming the session and
    // the resolved subdirectory — the terminal popup's own command.
    let published = h.audit.of_type::<SetSessionCwd>();
    assert_eq!(published.len(), 1);
    let sub = dir.path.join("sub").expect("temp root joins a bare name");
    assert_eq!(published[0].session_id, id);
    assert_eq!(published[0].cwd, sub);
}

#[rstest::rstest]
#[tokio::test]
async fn set_cwd_writes_nothing_to_the_session_itself() {
    // Given a session running in a directory that holds `sub`.
    let (_dir, root) = cwd_fixture();
    let h = harness_in(&root);

    // When the page accepts the relative path `sub`.
    say(
        &h,
        ClientMsg::SetCwd {
            text: "sub".to_owned(),
        },
    )
    .await;

    // Then the session's cwd is untouched: the lifecycle actor applies the
    // command, not the page's handler.
    assert_eq!(h.state.read().session.active_session().cwd(), &root);
}

#[rstest::rstest]
#[tokio::test]
async fn set_cwd_of_a_missing_path_is_refused_and_publishes_nothing() {
    // Given a session running in a directory that holds no `nope`.
    let (_dir, root) = cwd_fixture();
    let h = harness_in(&root);

    // When the page accepts the path `nope`.
    let reply = dispatch(
        ClientMsg::SetCwd {
            text: "nope".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn set_cwd_of_whitespace_is_refused() {
    // Given a session.
    let h = harness();

    // When the page accepts whitespace.
    let reply = dispatch(
        ClientMsg::SetCwd {
            text: "  ".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn set_cwd_with_no_active_session_is_refused() {
    // Given an instance with no active session.
    let h = harness();
    let id = active_id(&h.state);
    h.state.write().session.remove_without_replacement(&id);

    // When the page accepts a path.
    let reply = dispatch(
        ClientMsg::SetCwd {
            text: "~/code".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn session_cwd_changed_pushes_one_session_cwd_frame() {
    // Given a connected page and a session's new cwd.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    let cwd = marked_path::MarkedPathBuf::<marked_path::Absolute>::new("/tmp/somewhere/else")
        .expect("a literal absolute path");

    // When the lifecycle actor announces the change.
    crate::outbound::session_cwd_changed(
        &h.handle,
        &SessionCwdChanged {
            session_id: id.clone(),
            cwd: cwd.clone(),
        },
    );

    // Then one frame reaches the page, naming the session and the shortened path.
    let frames = drain(&mut inbox);
    let [ServerMsg::SessionCwd(body)] = frames.as_slice() else {
        unreachable!("the event pushes one cwd frame");
    };
    assert_eq!(body.session_id, id);
    assert_eq!(body.cwd, jinn_common::shorten_path(&cwd));
}

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn set_theme_publishes_the_app_state_update() {
    // Given a page.
    let h = harness();

    // When the page picks dark.
    say(
        &h,
        ClientMsg::SetTheme {
            theme: "dark".to_owned(),
        },
    )
    .await;

    // Then the app-state actor is asked to persist it.
    let updates = h.audit.of_type::<UpdateAppState>();
    assert_eq!(updates.len(), 1);
    assert!(matches!(
        updates[0].updates.as_slice(),
        [AppStateUpdate::SetWebTheme(Some(theme))] if theme == "dark"
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn set_theme_replies_with_the_chosen_mode() {
    // Given a page.
    let h = harness();

    // When the page picks light.
    let reply = dispatch(
        ClientMsg::SetTheme {
            theme: "light".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the reply carries the mode the page picked.
    assert!(matches!(
        reply.frames.as_slice(),
        [ServerMsg::Theme(theme)] if theme.theme == "light"
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn set_theme_of_an_unknown_mode_is_refused() {
    // Given a page.
    let h = harness();

    // When the page picks a mode outside the vocabulary.
    let reply = dispatch(
        ClientMsg::SetTheme {
            theme: "sepia".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal names the mode and publishes nothing.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn set_library_publishes_the_store_command() {
    // Given a page with one live session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page adds the session to the library.
    say(
        &h,
        ClientMsg::SetLibrary {
            session_id: id.clone(),
            in_library: true,
        },
    )
    .await;

    // Then the store's command is published, with the flag.
    let commands = h.audit.of_type::<SetSessionLibrary>();
    assert_eq!(commands.len(), 1);
    assert!(commands[0].in_library);
}

#[rstest::rstest]
#[tokio::test]
async fn set_library_of_an_id_in_neither_memory_nor_the_store_publishes_anyway() {
    // Given an id no session carries — there is no pre-read to refuse it.
    let h = harness();

    // When the page sets its library flag.
    let reply = dispatch(
        ClientMsg::SetLibrary {
            session_id: jinn_core_types::SessionId::new(),
            in_library: true,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the store's command is published anyway, and nothing is replied.
    let commands = h.audit.of_type::<SetSessionLibrary>();
    assert_eq!(commands.len(), 1);
    assert!(reply.frames.is_empty());
}

// ---------------------------------------------------------------------------
// Archive session
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn archive_session_publishes_the_store_command() {
    // Given a page with one live, idle session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page archives it.
    let reply = dispatch(
        ClientMsg::ArchiveSession {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the store's command is published, naming the session, and
    // nothing is replied.
    let commands = h.audit.of_type::<ArchiveSession>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].session_id, id);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn archive_of_a_session_not_in_memory_publishes_the_archive_command() {
    // Given an id no in-memory session carries — an archived one, on disk.
    let h = harness();

    // When the page archives it.
    let reply = dispatch(
        ClientMsg::ArchiveSession {
            session_id: jinn_core_types::SessionId::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the store's command is published for the store to resolve, and
    // nothing is replied.
    let commands = h.audit.of_type::<ArchiveSession>();
    assert_eq!(commands.len(), 1);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn archive_of_a_busy_session_is_refused_and_publishes_nothing() {
    // Given a session running a turn.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page archives it.
    let reply = dispatch(
        ClientMsg::ArchiveSession {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told the session is busy and nothing was published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn archive_of_a_busy_session_names_the_busy_reason() {
    // Given a session running a turn.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page archives it.
    let reply = dispatch(
        ClientMsg::ArchiveSession {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal tells the user to cancel the turn first.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected one error frame, got {:?}", reply.frames);
    };
    assert_eq!(error.message, "session is busy — cancel the turn first");
}

// ---------------------------------------------------------------------------
// Reset context (the terminal's `R`)
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn reset_session_context_publishes_the_command() {
    // Given an idle session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page resets its context.
    say(
        &h,
        ClientMsg::ResetSessionContext {
            session_id: id.clone(),
        },
    )
    .await;

    // Then exactly one command names that session.
    let commands = h.audit.of_type::<ResetSessionContext>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].session_id, id);
}

#[rstest::rstest]
#[tokio::test]
async fn reset_session_context_of_a_busy_session_is_refused_with_the_busy_sentence() {
    // Given a session running a turn.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page resets its context.
    let reply = dispatch(
        ClientMsg::ResetSessionContext {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal tells the user to cancel the turn first.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("the refusal is one error frame, got {:?}", reply.frames);
    };
    assert_eq!(error.message, "session is busy — cancel the turn first");
}

#[rstest::rstest]
#[tokio::test]
async fn reset_session_context_of_a_busy_session_publishes_nothing() {
    // Given a session running a turn.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page resets its context.
    let _reply = dispatch(
        ClientMsg::ResetSessionContext {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then no reset command is published.
    assert_eq!(h.audit.of_type::<ResetSessionContext>().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn reset_session_context_of_an_unknown_session_is_refused() {
    // Given an id no live session carries.
    let h = harness();
    let unknown = jinn_core_types::SessionId::new();

    // When the page resets that id.
    let reply = dispatch(
        ClientMsg::ResetSessionContext {
            session_id: unknown.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal names it as unknown.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("the refusal is one error frame, got {:?}", reply.frames);
    };
    assert_eq!(error.message, "unknown session");
}

#[rstest::rstest]
#[tokio::test]
async fn reset_session_context_of_a_loaded_inactive_session_publishes_without_activating() {
    // Given a second, loaded session that is not the active one.
    let h = harness();
    let other = {
        let mut guard = h.state.write();
        let mut session = jinn_session_state::ChatSessionState::new();
        session.set_title("inactive-reset-target".to_owned());
        let other = session.session_id().clone();
        guard.session.insert(session);
        other
    };

    // When the page resets the second session by id.
    say(
        &h,
        ClientMsg::ResetSessionContext {
            session_id: other.clone(),
        },
    )
    .await;

    // Then the command names it, and no session is activated.
    let commands = h.audit.of_type::<ResetSessionContext>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].session_id, other);
    assert!(!h.audit.contains_name("ActivateSession"));
}
// ---------------------------------------------------------------------------
// Teardown + archive (the terminal's `x`)
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn teardown_publishes_the_close_command() {
    // Given a page with one live, idle session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page tears it down.
    let reply = dispatch(
        ClientMsg::TeardownSession {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the lifecycle actor's close command is published, naming the
    // session, and nothing is replied.
    let commands = h.audit.of_type::<CloseSession>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].session_id, id);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn teardown_of_a_session_not_in_memory_publishes_the_close_command() {
    // Given an id no in-memory session carries — an archived one, on disk.
    let h = harness();

    // When the page tears it down.
    let reply = dispatch(
        ClientMsg::TeardownSession {
            session_id: jinn_core_types::SessionId::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the close command is published for the store to resolve, and
    // nothing is replied.
    let commands = h.audit.of_type::<CloseSession>();
    assert_eq!(commands.len(), 1);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn teardown_of_a_busy_session_is_refused_and_publishes_nothing() {
    // Given a session running a turn.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page tears it down.
    let reply = dispatch(
        ClientMsg::TeardownSession {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the page is told the session is busy and nothing was published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn teardown_of_a_busy_session_names_the_busy_reason() {
    // Given a session running a turn.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the page tears it down.
    let reply = dispatch(
        ClientMsg::TeardownSession {
            session_id: id.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal is the same sentence an archive is refused with.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected one error frame, got {:?}", reply.frames);
    };
    assert_eq!(error.message, "session is busy — cancel the turn first");
}

// ---------------------------------------------------------------------------
// Archive tree / teardown tree (the terminal's `A` and `X`)
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn archive_tree_publishes_the_store_command() {
    // Given a page with one live, idle session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page archives its tree.
    let reply = dispatch(
        ClientMsg::ArchiveSessionTree { root: id.clone() },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the store actor's tree command is published, naming the root,
    // and nothing is replied.
    let commands = h.audit.of_type::<ArchiveSessionTree>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].root, id);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn teardown_tree_publishes_the_lifecycle_command() {
    // Given a page with one live, idle session.
    let h = harness();
    let id = active_id(&h.state);

    // When the page tears down its tree.
    let reply = dispatch(
        ClientMsg::TeardownSessionTree { root: id.clone() },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the lifecycle actor's tree command is published, naming the
    // root, and nothing is replied.
    let commands = h.audit.of_type::<TeardownSessionTree>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].root, id);
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn teardown_tree_with_a_busy_child_publishes_anyway() {
    // Given a parent whose one child is running a turn.
    let h = harness();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Fork,
        1,
    );
    h.state
        .write()
        .session
        .get_mut(&child)
        .expect("the child was just inserted")
        .begin_streaming();

    // When the page tears down the parent's tree.
    let reply = dispatch(
        ClientMsg::TeardownSessionTree {
            root: parent.clone(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the command is published regardless — the lifecycle actor owns
    // the tree-wide busy check — and nothing is replied.
    let commands = h.audit.of_type::<TeardownSessionTree>();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].root, parent);
    assert!(reply.frames.is_empty());
}

// ---------------------------------------------------------------------------
// Model refresh
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn refresh_models_publishes_one_force_to_each_fetch_actor() {
    // Given a page.
    let h = harness();

    // When the page asks for a refresh.
    say(&h, ClientMsg::RefreshModels).await;

    // Then the catalog fetch is forced and the score fetch is forced —
    // the same two commands the TUI's `<c-r>` sends, nothing else.
    assert_eq!(
        h.audit.names(),
        ["ForceRefreshCatalog", "RefreshScoresForce"]
    );
}

// ---------------------------------------------------------------------------
// New session
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// New session
// ---------------------------------------------------------------------------

/// One `[[project.entry]]` pointing at a scratch directory.
fn demo_project() -> jinn_preferences_config::schemas::ProjectConfig {
    jinn_preferences_config::schemas::ProjectConfig {
        // Built through the marked type so no raw owning path is spelled;
        // the config schema's field is the plain path, taken back out.
        path: marked_path::MarkedPathBuf::<marked_path::Absolute>::new("/tmp/demo-project")
            .expect("an absolute scratch path")
            .into_inner(),
    }
}

/// A lifecycle whose setup takes two positional arguments.
fn two_arg_lifecycle() -> jinn_preferences_config::schemas::SessionLifecycle {
    jinn_preferences_config::schemas::SessionLifecycle {
        name: "kickoff".to_owned(),
        description: None,
        setup: Some(jinn_preferences_config::schemas::LifecycleCommand::Shell(
            "echo $1 $2".to_owned(),
        )),
        teardown: None,
    }
}

/// A harness with one project and one two-argument lifecycle configured.
fn harness_with_project_and_lifecycle() -> Harness {
    harness_seeded(
        empty_providers(),
        &Seed {
            projects: vec![demo_project()],
            lifecycles: vec![two_arg_lifecycle()],
            ..Seed::default()
        },
    )
}

#[rstest::rstest]
#[test]
fn new_session_options_list_the_configured_projects_and_lifecycles() {
    // Given a config with one project and one script lifecycle.
    let h = harness_with_project_and_lifecycle();

    // When the page asks for the form's choices.
    let reply = actions::new_session_options(&h.handle);

    // Then the project and the lifecycle are listed, with how many arguments
    // its setup takes and the template's own spelling of each.
    let [ServerMsg::NewSessionOptions(options)] = reply.frames.as_slice() else {
        panic!("expected options, got {reply:?}");
    };
    assert_eq!(options.projects, ["/tmp/demo-project"]);
    assert_eq!(options.lifecycles[0].name, "kickoff");
    assert_eq!(options.lifecycles[0].param_count, 2);
    assert_eq!(options.lifecycles[0].params, ["$1", "$2"]);
}

#[rstest::rstest]
#[test]
fn new_session_options_name_a_named_placeholder_as_the_template_spells_it() {
    // Given a lifecycle whose setup takes a named argument.
    let h = harness_seeded(
        empty_providers(),
        &Seed {
            projects: vec![demo_project()],
            lifecycles: vec![jinn_preferences_config::schemas::SessionLifecycle {
                name: "kickoff".to_owned(),
                description: None,
                setup: Some(jinn_preferences_config::schemas::LifecycleCommand::Shell(
                    "deploy.sh <branch>".to_owned(),
                )),
                teardown: None,
            }],
            ..Seed::default()
        },
    );

    // When the page asks for the form's choices.
    let reply = actions::new_session_options(&h.handle);

    // Then the argument is named as the template spells it.
    let [ServerMsg::NewSessionOptions(options)] = reply.frames.as_slice() else {
        panic!("expected options, got {reply:?}");
    };
    assert_eq!(options.lifecycles[0].params, ["<branch>"]);
}

#[rstest::rstest]
#[test]
fn new_session_options_with_no_projects_list_none() {
    // Given a config with no `[[project.entry]]`.
    let h = harness();

    // When the page asks for the form's choices.
    let reply = actions::new_session_options(&h.handle);

    // Then the project list is empty, which the modal reads as its refusal.
    let [ServerMsg::NewSessionOptions(options)] = reply.frames.as_slice() else {
        panic!("expected options, got {reply:?}");
    };
    assert_eq!(options.projects.len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn create_session_of_an_unconfigured_project_is_refused() {
    // Given a config with one project.
    let h = harness_with_project_and_lifecycle();

    // When the page names a project the config does not list.
    let reply = dispatch(
        ClientMsg::CreateSession {
            project: "/tmp/not-configured".to_owned(),
            lifecycle: String::new(),
            args: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the request is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn create_session_of_an_unknown_lifecycle_is_refused() {
    // Given a config with one lifecycle named kickoff.
    let h = harness_with_project_and_lifecycle();

    // When the page names a lifecycle the config does not list.
    let reply = dispatch(
        ClientMsg::CreateSession {
            project: "/tmp/demo-project".to_owned(),
            lifecycle: "nope".to_owned(),
            args: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the request is refused and nothing is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert_eq!(h.audit.names().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn create_session_with_too_few_args_is_refused() {
    // Given a config with a lifecycle that takes two arguments.
    let h = harness_with_project_and_lifecycle();

    // When the page sends one.
    let reply = dispatch(
        ClientMsg::CreateSession {
            project: "/tmp/demo-project".to_owned(),
            lifecycle: "kickoff".to_owned(),
            args: "only-one".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the refusal names the minimum it missed.
    let [ServerMsg::Error(error)] = reply.frames.as_slice() else {
        panic!("expected one error frame, got {reply:?}");
    };
    assert!(
        error.message.contains("takes 2 argument(s), got 1"),
        "{}",
        error.message
    );
}

#[rstest::rstest]
#[tokio::test]
async fn create_session_with_the_blank_lifecycle_makes_the_new_session_active() {
    // Given a config with one project.
    let h = harness_with_project_and_lifecycle();
    let before = active_id(&h.state);

    // When the page creates a session with no lifecycle.
    let _ = dispatch(
        ClientMsg::CreateSession {
            project: "/tmp/demo-project".to_owned(),
            lifecycle: String::new(),
            args: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the instance's active session is a new one.
    assert_ne!(active_id(&h.state), before);
}

#[rstest::rstest]
#[tokio::test]
async fn create_session_announces_the_move_and_replies_nothing() {
    // Given a config with one project.
    let h = harness_with_project_and_lifecycle();

    // When the page creates a session with no lifecycle.
    let reply = dispatch(
        ClientMsg::CreateSession {
            project: "/tmp/demo-project".to_owned(),
            lifecycle: String::new(),
            args: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the move is announced for the new session, as every activation
    // path announces it, and nothing is replied.
    let moves = h
        .audit
        .of_type::<jinn_kernel::protocol::system::ActiveSessionChanged>();
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].session_id, active_id(&h.state));
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn a_refused_create_session_announces_nothing() {
    // Given a config with one project.
    let h = harness_with_project_and_lifecycle();

    // When the page creates a session under a project that is not configured.
    let _ = dispatch(
        ClientMsg::CreateSession {
            project: "/tmp/not-configured".to_owned(),
            lifecycle: String::new(),
            args: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then no pointer move is announced: the pointer never moved.
    assert!(
        h.audit
            .of_type::<jinn_kernel::protocol::system::ActiveSessionChanged>()
            .is_empty()
    );
}

#[rstest::rstest]
#[test]
fn elapsed_ms_rounds_up_at_the_half_millisecond() {
    // Given an origin, and a `now` 1500.6 ms after it.
    let origin = jiff::Timestamp::UNIX_EPOCH;
    let now = origin
        .checked_add(jiff::Span::new().milliseconds(1500).microseconds(600))
        .expect("1500.6 ms later");

    // When the elapsed whole milliseconds are computed.
    let elapsed = crate::outbound::elapsed_ms_since(origin, now);

    // Then the fraction rounds up: 1501, not the truncated 1500.
    assert_eq!(elapsed, 1501);
}

#[rstest::rstest]
#[test]
fn elapsed_ms_rounds_down_below_the_half_millisecond() {
    // Given an origin, and a `now` 1500.4 ms after it.
    let origin = jiff::Timestamp::UNIX_EPOCH;
    let now = origin
        .checked_add(jiff::Span::new().milliseconds(1500).microseconds(400))
        .expect("1500.4 ms later");

    // When the elapsed whole milliseconds are computed.
    let elapsed = crate::outbound::elapsed_ms_since(origin, now);

    // Then the fraction rounds down: 1500.
    assert_eq!(elapsed, 1500);
}

// ---------------------------------------------------------------------------
// Outbound pushes: model refresh, library, follow
// ---------------------------------------------------------------------------

/// Drives the actor's `ModelCacheStored` behaviour with nothing spawned.
fn model_cache_stored(h: &Harness) {
    crate::outbound::model_cache_stored(&h.handle);
}

/// A harness with one provider model the picker can list.
fn harness_with_a_model() -> Harness {
    harness_with_providers(two_providers())
}

#[rstest::rstest]
#[tokio::test]
async fn model_cache_stored_pushes_fresh_rows_to_an_open_model_picker() {
    // Given a page whose model picker asked for rows.
    let h = harness_with_a_model();
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = dispatch(
        ClientMsg::ModelRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // When a discovery scan lands.
    model_cache_stored(&h);

    // Then the page receives one model-rows frame in the filter it asked for.
    let frames = drain(&mut inbox);
    assert!(matches!(
        frames.as_slice(),
        [ServerMsg::ModelRows(body)] if body.filter.is_empty()
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn model_cache_stored_pushes_nothing_when_no_picker_asked() {
    // Given a page that never opened the model picker.
    let h = harness_with_a_model();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When a discovery scan lands.
    model_cache_stored(&h);

    // Then the page receives nothing.
    assert_eq!(drain(&mut inbox).len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn model_cache_stored_pushes_rows_naming_the_askers_session() {
    // Given a page whose model picker asked for rows.
    let h = harness_with_a_model();
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = dispatch(
        ClientMsg::ModelRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // When a discovery scan lands.
    model_cache_stored(&h);

    // Then the frame names the session the picker belongs to.
    let frames = drain(&mut inbox);
    let [ServerMsg::ModelRows(body)] = frames.as_slice() else {
        panic!("one model-rows frame expected, got {frames:?}");
    };
    assert_eq!(body.session_id, active_id(&h.state));
}

#[rstest::rstest]
#[test]
fn a_library_member_is_listed_under_library_and_not_sessions() {
    // Given a page with one loaded session marked as a library member.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_in_library(true);

    // When the sidebar's rows are built.
    let (sessions, library, _) = crate::snapshot::session_rows(
        &h.state,
        &crate::settle::SettleTracker::default(),
        &std::collections::HashSet::new(),
    );

    // Then the session is in the library list and not the sessions list.
    assert_eq!(library[0].session_id, id);
    assert_eq!(sessions.len(), 0);
}

#[rstest::rstest]
#[test]
fn a_non_member_is_listed_under_sessions_and_not_library() {
    // Given a page with one loaded session that is not a member.
    let h = harness();

    // When the sidebar's rows are built.
    let (sessions, library, _) = crate::snapshot::session_rows(
        &h.state,
        &crate::settle::SettleTracker::default(),
        &std::collections::HashSet::new(),
    );

    // Then the session is in the sessions list and the library list is empty.
    assert_eq!(sessions[0].session_id, active_id(&h.state));
    assert_eq!(library.len(), 0);
}

#[rstest::rstest]
#[test]
fn membership_changed_pushes_a_sessions_frame() {
    // Given a page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the store actor announces a membership change.
    crate::outbound::library_membership_changed(&h.handle);

    // Then the page receives one sessions frame.
    let frames = drain(&mut inbox);
    assert!(matches!(frames.as_slice(), [ServerMsg::Sessions(_)]));
}

#[rstest::rstest]
#[test]
fn a_sessions_frame_carries_the_hydration_flag() {
    // Given an instance whose startup hydration is still running, and a page.
    let h = harness();
    h.state.write().session.begin_startup_hydration();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When a session-list push is sent.
    crate::outbound::sessions_changed(&h.handle);

    // Then the frame tells the page the saved sessions are still loading.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(body)] = frames.as_slice() else {
        unreachable!("one sessions frame expected, got {frames:?}");
    };
    assert!(body.hydrating);
}

/// A decision node as the seed builds one: automated, its first entry a
/// `decide` tool call, nested under `parent`.
fn decision_node(parent: &jinn_core_types::SessionId) -> jinn_session_state::ChatSessionState {
    let mut node = jinn_session_state::ChatSessionState::new();
    node.set_origin(jinn_session_msg::SessionOrigin::Automated);
    node.set_parent_session(parent.clone());
    node.set_title("decide: is_bug".to_owned());
    node.push_entry(jinn_core_types::chat_entry::ChatEntry::tool_call(
        "tc_1", "decide", "{}",
    ));
    node
}

#[rstest::rstest]
#[test]
fn a_decision_nodes_row_is_read_only() {
    // Given a page, and a decision node nested under the active session.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let node = decision_node(&active_id(&h.state));
    let node_id = node.session_id().clone();
    h.state.write().session.insert(node);

    // When a session-list push is sent.
    crate::outbound::sessions_changed(&h.handle);

    // Then the node's row says it is read-only.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(body)] = frames.as_slice() else {
        unreachable!("one sessions frame expected, got {frames:?}");
    };
    let row = body
        .rows
        .iter()
        .find(|r| r.session_id == node_id)
        .expect("the node is listed");
    assert!(row.read_only);
}

#[rstest::rstest]
#[test]
fn a_chat_sessions_row_is_not_read_only() {
    // Given a page, with the active chat session and nothing else.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When a session-list push is sent.
    crate::outbound::sessions_changed(&h.handle);

    // Then the chat session's row is writable.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(body)] = frames.as_slice() else {
        unreachable!("one sessions frame expected, got {frames:?}");
    };
    let row = body
        .rows
        .iter()
        .find(|r| r.session_id == active_id(&h.state))
        .expect("the active session is listed");
    assert!(!row.read_only);
}

#[rstest::rstest]
#[tokio::test]
async fn a_decision_nodes_header_names_the_model_its_ledger_records() {
    // Given a page whose active session is a decision node: no selected
    // model, one ledger row naming the model that ran.
    let h = harness();
    let parent = active_id(&h.state);
    let mut node = decision_node(&parent);
    let node_id = node.session_id().clone();
    node.push_decision_cost(
        Some(jinn_core_types::DecisionUsage {
            input_tokens: 286,
            output_tokens: 21,
            cost: Some(0.000_012),
            upstream_cost: None,
        }),
        "typesafe/jev-1.14-20261014",
    );
    {
        let mut guard = h.state.write();
        guard.session.insert(node);
        assert!(guard.session.set_active(node_id), "the node becomes active");
    }

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the snapshot's header names the ledger's model.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.model_label, "typesafe/jev-1.14-20261014");
}

#[rstest::rstest]
#[tokio::test]
async fn a_chat_sessions_header_names_its_selected_model() {
    // Given a page whose active session has a selected model and an empty ledger.
    let h = harness();
    h.state.write().session.active_session_mut().set_model(
        jinn_core_types::ModelSelection::Single("openai/gpt-4".to_owned()),
    );

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the snapshot's header names the selected model.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.model_label, "openai/gpt-4");
}

#[rstest::rstest]
#[test]
fn startup_hydration_finished_pushes_one_sessions_frame_that_is_not_hydrating() {
    // Given an instance whose hydration has just ended — the store clears the
    // flag before it publishes the event — and a page.
    let h = harness();
    h.state.write().session.begin_startup_hydration();
    let (_id, mut inbox, _connection) = h.handle.register();
    h.state.write().session.finish_startup_hydration();

    // When the end of hydration reaches the outbound actor.
    crate::outbound::startup_hydration_finished(&h.handle);

    // Then the page receives exactly one sessions frame, and it says nothing
    // is loading — which is what brings the rail's loading row down.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(body)] = frames.as_slice() else {
        unreachable!("one sessions frame expected, got {frames:?}");
    };
    assert!(!body.hydrating);
}

// ---------------------------------------------------------------------------
// The settle time on a session row
// ---------------------------------------------------------------------------

/// A phase change to `new_phase` at a fixed moment, as the session actor
/// publishes it.
fn phase_change(
    session_id: &jinn_core_types::SessionId,
    old_phase: jinn_slices::PhaseView,
    new_phase: jinn_slices::PhaseView,
    at: jiff::Timestamp,
) -> jinn_session_msg::SessionPhaseChanged {
    jinn_session_msg::SessionPhaseChanged {
        session_id: session_id.clone(),
        old_phase,
        new_phase,
        at,
    }
}

/// The one session row a pushed `Sessions` frame carries, in a harness
/// whose state holds exactly one session.
fn only_row(frame: &ServerMsg) -> &jinn_webui2_msg::SessionRowBody {
    let ServerMsg::Sessions(body) = frame else {
        panic!("a sessions frame expected, got {frame:?}");
    };
    let [row] = body.rows.as_slice() else {
        panic!("one row expected, got {:?}", body.rows);
    };
    row
}

/// A fixed moment, so a settle time can be asserted exactly.
fn settled_at() -> jiff::Timestamp {
    moment("2026-11-26T10:00:00Z")
}

/// An RFC 3339 moment, parsed the way the wire round-trip parses one.
fn moment(rfc3339: &str) -> jiff::Timestamp {
    rfc3339.parse().expect("a valid timestamp")
}

#[rstest::rstest]
#[test]
fn a_landing_on_idle_stamps_the_settle_time_on_the_row() {
    // Given a page, and a session in its working phase.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the session lands on Idle.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            settled_at(),
        ),
    );

    // Then the row the page receives carries that moment.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, Some(settled_at()));
}

#[rstest::rstest]
#[test]
fn a_phase_change_that_stays_working_leaves_the_row_unstamped() {
    // Given a page, and a session in its streaming phase.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .active_session_mut()
        .begin_streaming();

    // When the phase changes without landing on Idle.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Idle,
            jinn_slices::PhaseView::Streaming,
            settled_at(),
        ),
    );

    // Then the row carries no settle time.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, None);
}

#[rstest::rstest]
#[test]
fn a_subagent_landing_on_idle_leaves_its_row_unstamped() {
    // Given a page, and a subagent session in its working phase.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    {
        let mut guard = h.state.write();
        let session = guard.session.active_session_mut();
        session.set_origin(jinn_session_msg::SessionOrigin::Subagent);
        session.begin_streaming();
    }

    // When the subagent lands on Idle.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            settled_at(),
        ),
    );

    // Then its row carries no settle time.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, None);
}

#[rstest::rstest]
#[test]
fn a_bot_landing_on_idle_leaves_its_row_unstamped() {
    // Given a page, and a bot session in its working phase.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    {
        let mut guard = h.state.write();
        let session = guard.session.active_session_mut();
        session.set_origin(jinn_session_msg::SessionOrigin::Bot);
        session.begin_streaming();
    }

    // When the bot lands on Idle.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            settled_at(),
        ),
    );

    // Then its row carries no settle time.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, None);
}

#[rstest::rstest]
#[test]
fn an_automated_landing_on_idle_leaves_its_row_unstamped() {
    // Given a page, and an automated session in its working phase.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    {
        let mut guard = h.state.write();
        let session = guard.session.active_session_mut();
        session.set_origin(jinn_session_msg::SessionOrigin::Automated);
        session.begin_streaming();
    }

    // When the automated session lands on Idle.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            settled_at(),
        ),
    );

    // Then its row carries no settle time.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, None);
}

#[rstest::rstest]
#[test]
fn a_fork_landing_on_idle_stamps_the_settle_time_on_the_row() {
    // Given a page, and a forked session in its working phase.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    {
        let mut guard = h.state.write();
        let session = guard.session.active_session_mut();
        session.set_origin(jinn_session_msg::SessionOrigin::Fork);
        session.begin_streaming();
    }

    // When the fork lands on Idle.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            settled_at(),
        ),
    );

    // Then its row carries the settle time — forking promoted it to a
    // session the user opened, whatever it was forked from.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, Some(settled_at()));
}

#[rstest::rstest]
#[test]
fn a_session_that_never_settled_carries_no_settle_time() {
    // Given a page, and a session that has run no turn.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the session list is pushed for an unrelated reason.
    crate::outbound::library_membership_changed(&h.handle);

    // Then the row carries no settle time.
    let frames = drain(&mut inbox);
    assert_eq!(
        only_row(&frames[0]).last_settled_at,
        None,
        "frames: {frames:?}"
    );
}

#[rstest::rstest]
#[test]
fn a_later_settle_replaces_the_rows_earlier_time() {
    // Given a page, and a session that settled once.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);
    let first = moment("2026-11-26T10:00:00Z");
    let later = moment("2026-11-26T10:05:00Z");
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            first,
        ),
    );
    let _ = drain(&mut inbox);

    // When the session settles again.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &id,
            jinn_slices::PhaseView::Streaming,
            jinn_slices::PhaseView::Idle,
            later,
        ),
    );

    // Then the row carries the later moment.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(_)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(only_row(&frames[1]).last_settled_at, Some(later));
}

#[rstest::rstest]
#[test]
fn an_archived_session_pushes_one_sessions_frame() {
    // Given a page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the store actor announces an archive.
    crate::outbound::sessions_changed(&h.handle);

    // Then the page receives one sessions frame.
    let frames = drain(&mut inbox);
    assert!(matches!(frames.as_slice(), [ServerMsg::Sessions(_)]));
}

#[rstest::rstest]
#[test]
fn a_failed_archive_pushes_one_error_frame() {
    // Given a page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the store actor announces a failed archive.
    crate::outbound::archive_failed(
        &h.handle,
        &jinn_session_msg::SessionArchiveFailed {
            session_id: jinn_core_types::SessionId::new(),
            error: "archiving the session write failed".to_owned(),
        },
    );

    // Then the page receives one error frame naming the reason.
    let frames = drain(&mut inbox);
    let [ServerMsg::Error(error)] = frames.as_slice() else {
        panic!("expected one error frame, got {frames:?}");
    };
    assert!(error.message.contains("archiving the session write failed"));
}

// ---------------------------------------------------------------------------
// The teardown busy dot
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[test]
fn a_teardown_started_pushes_one_sessions_frame_with_the_flag_set() {
    // Given a page with one live session.
    let h = harness();
    let id = active_id(&h.state);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the lifecycle actor announces the teardown started.
    crate::outbound::teardown_started(
        &h.handle,
        &SessionTeardownStarted {
            session_id: id.clone(),
        },
    );

    // Then the page receives one sessions frame whose row carries the flag.
    let frames = drain(&mut inbox);
    let [frame] = frames.as_slice() else {
        panic!("expected one frame, got {frames:?}");
    };
    let row = only_row(frame);
    assert_eq!(row.session_id, id);
    assert!(row.is_tearing_down);
}

#[rstest::rstest]
#[test]
fn a_teardown_finished_pushes_one_sessions_frame_with_the_flag_clear() {
    // Given a page whose session is marked as tearing down.
    let h = harness();
    let id = active_id(&h.state);
    h.handle.mark_tearing_down(&id);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the lifecycle actor announces the teardown finished.
    crate::outbound::teardown_finished(
        &h.handle,
        &SessionTeardownFinished {
            session_id: id.clone(),
            error: None,
        },
    );

    // Then the page receives one sessions frame whose row has dropped the flag.
    let frames = drain(&mut inbox);
    let [frame] = frames.as_slice() else {
        panic!("expected one frame, got {frames:?}");
    };
    let row = only_row(frame);
    assert_eq!(row.session_id, id);
    assert!(!row.is_tearing_down);
}

#[rstest::rstest]
#[test]
fn a_finished_teardown_clears_a_flag_that_was_never_set() {
    // Given a page whose session was never marked — a teardown refused
    // before anything spawned publishes a finish and no start.
    let h = harness();
    let id = active_id(&h.state);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the lifecycle actor announces the teardown finished.
    crate::outbound::teardown_finished(
        &h.handle,
        &SessionTeardownFinished {
            session_id: id.clone(),
            error: Some("teardown refused".to_owned()),
        },
    );

    // Then the page receives the sessions frame, with the flag clear.
    let frames = drain(&mut inbox);
    let sessions = frames
        .iter()
        .find_map(|frame| match frame {
            ServerMsg::Sessions(body) => Some(body),
            _ => None,
        })
        .expect("a sessions frame among the pushed frames");
    let [row] = sessions.rows.as_slice() else {
        panic!("one row expected, got {:?}", sessions.rows);
    };
    assert_eq!(row.session_id, id);
    assert!(!row.is_tearing_down);
}

#[rstest::rstest]
#[test]
fn a_failed_teardown_pushes_an_error_frame_after_the_sessions_frame() {
    // Given a page.
    let h = harness();
    let id = active_id(&h.state);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the lifecycle actor announces a failed teardown.
    crate::outbound::teardown_finished(
        &h.handle,
        &SessionTeardownFinished {
            session_id: id.clone(),
            error: Some("a member session is busy".to_owned()),
        },
    );

    // Then the sessions frame lands first and one error frame names the
    // session and the reason after it.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(sessions), ServerMsg::Error(error)] = frames.as_slice() else {
        panic!("expected a sessions frame then an error, got {frames:?}");
    };
    assert_eq!(sessions.rows.len(), 1);
    assert_eq!(
        error.message,
        format!("could not tear down session {id}: a member session is busy")
    );
}

#[rstest::rstest]
#[test]
fn a_successful_teardown_pushes_no_error_frame() {
    // Given a page whose session is marked as tearing down.
    let h = harness();
    let id = active_id(&h.state);
    h.handle.mark_tearing_down(&id);
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the lifecycle actor announces the teardown finished cleanly.
    crate::outbound::teardown_finished(
        &h.handle,
        &SessionTeardownFinished {
            session_id: id,
            error: None,
        },
    );

    // Then the page receives one sessions frame and no error.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(_sessions)] = frames.as_slice() else {
        panic!("expected one sessions frame, got {frames:?}");
    };
}

#[rstest::rstest]
#[test]
fn a_snapshot_built_mid_teardown_carries_the_flag() {
    // Given a session whose teardown command is running.
    let h = harness();
    let id = active_id(&h.state);
    h.handle.mark_tearing_down(&id);

    // When a fresh page's snapshot is built.
    let frame = crate::snapshot::snapshot(
        &h.state,
        h.handle.revisions(),
        h.handle.settles(),
        &h.handle.tearing_down(),
    );

    // Then the row the snapshot carries has the flag set — a page that
    // connects mid-teardown sees the dot from its first frame.
    let [row] = frame.sessions.rows.as_slice() else {
        panic!("one session row expected, got {:?}", frame.sessions.rows);
    };
    assert_eq!(row.session_id, id);
    assert!(row.is_tearing_down);
}

#[rstest::rstest]
#[tokio::test]
async fn active_session_changed_pushes_the_snapshot_frames() {
    // Given a page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the instance's active session moves.
    crate::outbound::follow_active_session(
        &h.handle,
        &jinn_kernel::protocol::system::ActiveSessionChanged {
            session_id: active_id(&h.state),
        },
    );

    // Then the page receives the three snapshot frames, of that session.
    let frames = drain(&mut inbox);
    let (sessions, meta, tail) = snapshot_parts(&frames);
    assert_eq!(meta.session_id, Some(active_id(&h.state)));
    let tail = tail.expect("a session is active, so the snapshot carries a tail");
    assert_eq!(tail.session_id, active_id(&h.state));
    assert!(
        !sessions.rows.is_empty(),
        "a seeded session appears in the list frame: {:?}",
        sessions.rows
    );
}

#[rstest::rstest]
#[tokio::test]
async fn follow_snapshot_marks_the_new_sessions_history_delivered() {
    // Given a page whose active session has one entry.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("already here"));

    // When the instance's active session moves to it.
    crate::outbound::follow_active_session(
        &h.handle,
        &jinn_kernel::protocol::system::ActiveSessionChanged {
            session_id: active_id(&h.state),
        },
    );

    // Then a later flush streams nothing: the snapshot already carried it.
    let _ = drain(&mut inbox);
    let frames = flush_frames_h(&h, &mut inbox);
    assert_eq!(frames.len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn active_session_changed_pushes_the_dash_statistics_after_the_snapshot() {
    // Given a page with one turn on the active session.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("one"));

    // When the instance's active session moves to it.
    crate::outbound::follow_active_session(
        &h.handle,
        &jinn_kernel::protocol::system::ActiveSessionChanged {
            session_id: active_id(&h.state),
        },
    );

    // Then a statistics frame follows the snapshot frames, for that session.
    let frames = drain(&mut inbox);
    assert!(
        matches!(frames.last(), Some(ServerMsg::SessionStats(_))),
        "the snapshot ends with the statistics: {tags:?}",
        tags = frames
            .iter()
            .map(jinn_webui2_msg::server::tag_of)
            .collect::<Vec<_>>()
    );
    let stats = one_stats(&frames).expect("a session_stats frame");
    assert_eq!(stats.session_id, active_id(&h.state));
    assert_eq!(stats.turn_count, 1);
}

/// Runs one flush for a harness and returns every frame its page received.
fn flush_frames_h(
    h: &Harness,
    inbox: &mut tokio::sync::mpsc::UnboundedReceiver<ServerMsg>,
) -> Vec<ServerMsg> {
    crate::outbound::flush(&h.handle);
    let mut frames = Vec::new();
    while let Ok(frame) = inbox.try_recv() {
        frames.push(frame);
    }
    frames
}

// ---------------------------------------------------------------------------
// The Sessions list as a tree
// ---------------------------------------------------------------------------

/// A fixed creation time, so a test's sessions never tie on the instant
/// they were built — the tree orders siblings by creation, and two builds
/// in one tick would otherwise land in hash order.
fn created(minutes_ago: i64) -> jiff::Timestamp {
    moment("2026-11-26T12:00:00Z") - jiff::Span::new().minutes(minutes_ago)
}

/// A harness whose active session is one named "parent", created at a
/// known time, and is ready for children to be linked under it.
fn harness_with_parent() -> Harness {
    let h = harness();
    {
        let mut guard = h.state.write();
        let parent = guard.session.active_session_mut();
        parent.set_title("parent".to_owned());
        parent.restore_created_at(created(10));
    }
    h
}

/// Links one more live session into the harness under `parent`, of `kind`,
/// created `minutes_ago` — later than the parent's own creation, so a child
/// is never mistaken for a newer root.
fn link_session(
    h: &Harness,
    parent: &jinn_core_types::SessionId,
    title: &str,
    kind: jinn_session_msg::SessionOrigin,
    minutes_ago: i64,
) -> jinn_core_types::SessionId {
    let mut session = match kind {
        jinn_session_msg::SessionOrigin::Subagent => {
            jinn_session_state::ChatSessionState::new_child(parent, false)
        }
        jinn_session_msg::SessionOrigin::Bot => {
            let parent_session = h
                .state
                .read()
                .session
                .get(parent)
                .expect("the parent is in the map")
                .clone();
            jinn_session_state::ChatSessionState::new_bot(&parent_session, false)
        }
        kind => {
            let mut fork = jinn_session_state::ChatSessionState::new();
            fork.set_parent_session(parent.clone());
            fork.set_origin(kind);
            fork
        }
    };
    let id = jinn_core_types::SessionId::new();
    session.set_session_id(id.clone());
    session.set_title(title.to_owned());
    session.restore_created_at(created(minutes_ago));
    h.state.write().session.insert(session);
    id
}

/// The `(id, depth)` of every Sessions row, in the order the page receives
/// them — the tree, as a list of positions.
fn session_tree(h: &Harness) -> Vec<(jinn_core_types::SessionId, u32)> {
    let (sessions, _library, _hydrating) = crate::snapshot::session_rows(
        &h.state,
        &crate::settle::SettleTracker::default(),
        &std::collections::HashSet::new(),
    );
    sessions
        .into_iter()
        .map(|row| (row.session_id, row.depth))
        .collect()
}

#[rstest::rstest]
#[test]
fn a_child_is_listed_right_after_its_parent() {
    // Given a parent, and a fork created after it.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Fork,
        5,
    );

    // When the sidebar's rows are built.
    let tree = session_tree(&h);

    // Then the child is one level deeper, directly under its parent.
    assert_eq!(tree, vec![(parent, 0), (child, 1)]);
}

#[rstest::rstest]
#[test]
fn a_grandchild_is_nested_two_levels_deep() {
    // Given a parent, a child of it, and a child of the child.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Fork,
        7,
    );
    let grandchild = link_session(
        &h,
        &child,
        "grandchild",
        jinn_session_msg::SessionOrigin::Fork,
        3,
    );

    // When the sidebar's rows are built.
    let tree = session_tree(&h);

    // Then each generation is one level deeper than the one before it.
    assert_eq!(tree, vec![(parent, 0), (child, 1), (grandchild, 2)]);
}

#[rstest::rstest]
#[test]
fn a_bot_is_nested_under_its_parent() {
    // Given a parent, and a bot attached to it.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let bot = link_session(&h, &parent, "bot", jinn_session_msg::SessionOrigin::Bot, 5);

    // When the sidebar's rows are built.
    let tree = session_tree(&h);

    // Then the bot nests like any other child: what nests a row is its
    // parent link, not how it was made.
    assert_eq!(tree, vec![(parent, 0), (bot, 1)]);
}

#[rstest::rstest]
#[test]
fn an_orphan_whose_parent_is_not_listed_becomes_a_root() {
    // Given a grandparent, a child of it, and a grandchild of the child —
    // and then the child archived away, so the grandchild's parent is gone
    // while its grandparent is still listed.
    //
    // This is the one place this list and the terminal's disagree. The
    // terminal walks an orphan to its loaded grandparent through a repair
    // map in its own sidebar cell, which this slice cannot read; the shared
    // builder, handed an empty map, roots the row instead. A later repair
    // that changes this must change this test on purpose.
    let h = harness_with_parent();
    let grandparent = active_id(&h.state);
    let middle = link_session(
        &h,
        &grandparent,
        "middle",
        jinn_session_msg::SessionOrigin::Fork,
        7,
    );
    let orphan = link_session(
        &h,
        &middle,
        "grandchild",
        jinn_session_msg::SessionOrigin::Fork,
        3,
    );
    assert!(h.state.write().session.remove(&middle));

    // When the sidebar's rows are built.
    let tree = session_tree(&h);

    // Then the grandchild is a root beside its grandparent, not nested
    // under it.
    assert_eq!(tree, vec![(orphan, 0), (grandparent, 0)]);
}

#[rstest::rstest]
#[test]
fn a_library_member_is_listed_flat_with_depth_zero() {
    // Given a parent with a child, and the child moved into the Library.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Fork,
        5,
    );
    h.state
        .write()
        .session
        .get_mut(&child)
        .expect("the child is in the map")
        .set_in_library(true);

    // When the sidebar's rows are built.
    let (_sessions, library, _hydrating) = crate::snapshot::session_rows(
        &h.state,
        &crate::settle::SettleTracker::default(),
        &std::collections::HashSet::new(),
    );

    // Then the Library lists it at the top level, whatever its parent.
    assert_eq!(
        library
            .iter()
            .map(|row| (row.session_id.clone(), row.depth))
            .collect::<Vec<_>>(),
        vec![(child, 0)]
    );
}

#[rstest::rstest]
#[test]
fn a_row_carries_its_parent_and_origin() {
    // Given a parent with a subagent child.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Subagent,
        5,
    );

    // When the sidebar's rows are built.
    let (sessions, _library, _hydrating) = crate::snapshot::session_rows(
        &h.state,
        &crate::settle::SettleTracker::default(),
        &std::collections::HashSet::new(),
    );

    // Then the child's row names its parent and says what kind it is.
    let row = sessions
        .iter()
        .find(|row| row.session_id == child)
        .expect("the child is listed");
    assert_eq!(
        (row.parent_session.clone(), row.origin),
        (Some(parent), jinn_webui2_msg::SessionRowOrigin::Subagent)
    );
}

#[rstest::rstest]
#[test]
fn a_sessions_frame_carries_tree_order() {
    // Given a parent with a child, and a page listening.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Fork,
        5,
    );
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the list is pushed — the real path, whatever asked for it.
    crate::outbound::sessions_changed(&h.handle);

    // Then the frame's rows arrive in tree order, each at its depth.
    let frames = drain(&mut inbox);
    let [ServerMsg::Sessions(body)] = frames.as_slice() else {
        panic!("one sessions frame expected, got {frames:?}");
    };
    assert_eq!(
        body.rows
            .iter()
            .map(|row| (row.session_id.clone(), row.depth))
            .collect::<Vec<_>>(),
        vec![(parent, 0), (child, 1)]
    );
}

#[rstest::rstest]
#[test]
fn a_phase_change_pushes_the_child_through_the_sessions_frame() {
    // Given a parent with a child, and a page listening.
    //
    // The child reaches the page with no refresh on `SessionCreated`: a
    // spawn starts a turn at once, and the phase change pushes the list.
    let h = harness_with_parent();
    let parent = active_id(&h.state);
    let child = link_session(
        &h,
        &parent,
        "child",
        jinn_session_msg::SessionOrigin::Subagent,
        5,
    );
    let (_id, mut inbox, _connection) = h.handle.register();

    // When the child's phase changes, as a spawn's first turn does.
    crate::outbound::phase_changed(
        &h.handle,
        &phase_change(
            &child,
            jinn_slices::PhaseView::Idle,
            jinn_slices::PhaseView::Streaming,
            moment("2026-11-26T12:00:05Z"),
        ),
    );

    // Then the sessions frame that follows lists the child under its parent.
    let frames = drain(&mut inbox);
    let [_, ServerMsg::Sessions(body)] = frames.as_slice() else {
        panic!("a phase frame then a sessions frame expected, got {frames:?}");
    };
    assert_eq!(
        body.rows
            .iter()
            .map(|row| (row.session_id.clone(), row.depth))
            .collect::<Vec<_>>(),
        vec![(parent, 0), (child, 1)]
    );
}

/// Spawns the listener on a real trouper bus over an OS-assigned port,
/// with a recorder for the dashboard note registered first, and returns
/// every note the launch published together with the bound address.
///
/// The listener must publish through a real bus: the recording bus
/// captures a `publish` call without broadcasting it, and the dashboard
/// consumes the broadcast.
async fn spawn_listener_and_collect_notes() -> (Vec<jinn_slices::ServiceStatusUpdate>, String) {
    let fabric = jinn_testutil::bus_harness::TestHarness::new().await;
    let notes = fabric
        .spawn_recorder::<jinn_slices::ServiceStatusUpdate>()
        .await;

    // The handle the listener's shared state is built over. Its bus is
    // not the one the note rides; nothing in these tests dispatches.
    let h = harness();
    let deps = crate::listener::ListenerDeps {
        bind: "127.0.0.1:0".to_owned(),
        shared: Arc::new(crate::server::ServerShared {
            outbound: h.handle.clone(),
            version: "test".to_owned(),
            health: crate::health::WebUi2Health::new(fabric.bus()),
            canvas_registry: jinn_canvas_msg::CanvasRegistry::new(),
        }),
        mounted: axum::Router::new(),
        bus: fabric.bus(),
    };
    let (bound, _outbound) = crate::listener::spawn(fabric.system(), &deps)
        .await
        .expect("the listener binds an OS-assigned port");

    let notes =
        jinn_testutil::bus_harness::await_recorded(&notes, 1, std::time::Duration::from_secs(2))
            .await;
    (notes, bound.connection_note())
}

#[rstest::rstest]
#[tokio::test]
async fn a_bound_listener_publishes_one_launch_note_on_its_own_row() {
    // Given a recorder for the dashboard note, registered before the bind.
    // When the listener binds.
    let (notes, _note) = spawn_listener_and_collect_notes().await;

    // Then exactly one note was published, addressed to the listener's row.
    assert_eq!(notes.len(), 1, "one bind publishes one note: {notes:?}");
    assert_eq!(
        notes[0].name,
        crate::listener::WEBUI2_ACTOR_NAME,
        "the note must land on the row the census created"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_launch_note_names_the_port_that_was_actually_bound() {
    // Given a listener bound to an OS-assigned port, so only the bound
    // address can know the port.
    // When it publishes its note.
    let (notes, note) = spawn_listener_and_collect_notes().await;

    // Then the note is the bound address alone, the same string the
    // caller logs: no path, the page is the root.
    assert_eq!(
        notes[0].status_message.as_deref(),
        Some(note.as_str()),
        "the row and the log read one string"
    );
    assert!(
        note.strip_prefix("serving on http://127.0.0.1:")
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())),
        "a specific loopback bind names its own address and nothing after the port: {note}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_launch_note_describes_the_row() {
    // Given a recorder for the dashboard note.
    // When the listener binds.
    let (notes, _note) = spawn_listener_and_collect_notes().await;

    // Then the note carries the row's description.
    assert_eq!(
        notes[0].description.as_deref(),
        Some("Web UI (browser transcript, send, cancel)"),
        "the row is told what the slice is"
    );
}

// ---------------------------------------------------------------------------
// Prompt templates: the composer's `#` popup
// ---------------------------------------------------------------------------

/// Seeds the active session's prompt store with one template per
/// `(name, description)`, in the order given.
fn seed_prompts(h: &Harness, templates: &[(&str, &str)]) {
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .get_mut(&id)
        .expect("the active session is in memory")
        .set_discovered_prompt_templates(jinn_kernel::PromptTemplateStore::from_vec(
            templates
                .iter()
                .map(|(name, description)| jinn_kernel::PromptTemplate {
                    name: (*name).to_owned(),
                    description: (*description).to_owned(),
                    body: format!("{name} body"),
                })
                .collect(),
        ));
}

/// Runs the real `PromptTemplatesLoaded` push, as the actor would.
fn templates_loaded(h: &Harness, session_id: &jinn_core_types::SessionId) {
    crate::outbound::prompt_templates_loaded(
        &h.handle,
        &jinn_session_init_msg::PromptTemplatesLoaded {
            session_id: session_id.clone(),
            templates: Vec::new(),
            error: None,
        },
    );
}

#[rstest::rstest]
#[test]
fn a_templates_scan_pushes_the_sessions_templates_to_every_page() {
    // Given a connected page, and an active session whose store holds two
    // templates in a known order.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    seed_prompts(&h, &[("task", "plan it"), ("gap-analysis", "judge it")]);
    let _ = drain(&mut inbox);

    // When a prompt scan lands for that session.
    templates_loaded(&h, &active_id(&h.state));

    // Then the page receives one frame naming the session, with both
    // templates in store order.
    let frames = drain(&mut inbox);
    let [ServerMsg::PromptTemplates(body)] = frames.as_slice() else {
        unreachable!("one prompt-templates frame expected");
    };
    assert_eq!(body.session_id, active_id(&h.state));
    let names: Vec<_> = body.templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["task", "gap-analysis"]);
}

#[rstest::rstest]
#[test]
fn a_templates_scan_pushes_the_store_never_the_event() {
    // Given a session whose store holds one template.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    seed_prompts(&h, &[("task", "plan it")]);
    let _ = drain(&mut inbox);

    // When the event arrives carrying a template the store does not hold.
    crate::outbound::prompt_templates_loaded(
        &h.handle,
        &jinn_session_init_msg::PromptTemplatesLoaded {
            session_id: active_id(&h.state),
            templates: vec![jinn_kernel::PromptTemplate {
                name: "ghost".to_owned(),
                description: String::new(),
                body: String::new(),
            }],
            error: None,
        },
    );

    // Then the frame carries the store's template, not the event's.
    let frames = drain(&mut inbox);
    let [ServerMsg::PromptTemplates(body)] = frames.as_slice() else {
        unreachable!("one prompt-templates frame expected");
    };
    let names: Vec<_> = body.templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["task"]);
}

#[rstest::rstest]
#[test]
fn a_templates_scan_for_an_unknown_session_pushes_an_empty_list() {
    // Given a connected page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = drain(&mut inbox);

    // When a prompt scan lands for a session that is not in memory.
    let stranger = jinn_core_types::SessionId::new();
    templates_loaded(&h, &stranger);

    // Then the frame names that session and carries no templates.
    let frames = drain(&mut inbox);
    let [ServerMsg::PromptTemplates(body)] = frames.as_slice() else {
        unreachable!("one prompt-templates frame expected");
    };
    assert_eq!(body.session_id, stranger);
    assert_eq!(body.templates, Vec::new());
}

#[rstest::rstest]
#[test]
fn a_templates_scan_pushes_to_every_connected_page() {
    // Given two connected pages.
    let h = harness();
    let (_a, mut inbox_a, _conn_a) = h.handle.register();
    let (_b, mut inbox_b, _conn_b) = h.handle.register();
    seed_prompts(&h, &[("task", "plan it")]);
    let _ = drain(&mut inbox_a);
    let _ = drain(&mut inbox_b);

    // When a prompt scan lands for the active session.
    templates_loaded(&h, &active_id(&h.state));

    // Then each page receives one prompt-templates frame.
    assert_eq!(drain(&mut inbox_a).len(), 1);
    assert_eq!(drain(&mut inbox_b).len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn snapshot_carries_the_active_sessions_prompt_templates() {
    // Given an active session whose store holds a template.
    let h = harness();
    seed_prompts(&h, &[("task", "Discuss and plan.")]);
    let (_id, _inbox, _connection) = h.handle.register();

    // When the page connects and is answered with a snapshot.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the header carries the template with its name and description.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    let [template] = meta.prompt_templates.as_slice() else {
        unreachable!("one template expected");
    };
    assert_eq!(template.name, "task");
    assert_eq!(template.description, "Discuss and plan.");
}

#[rstest::rstest]
#[tokio::test]
async fn hello_snapshot_of_no_active_session_carries_no_prompt_templates() {
    // Given an instance with no active session.
    let h = harness();
    let (_id, _inbox, _connection) = h.handle.register();
    // The harness always has an active session; removing it without a
    // replacement leaves the active id naming a session that is no longer
    // in memory — the one route to the no-session snapshot. (`remove`
    // would mint a fresh session instead.)
    let id = active_id(&h.state);
    h.state.write().session.remove_without_replacement(&id);

    // When the page connects.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the header carries an empty template list, and no session means
    // no tail follows it.
    let (sessions, meta, tail) = snapshot_parts(&reply.frames);
    assert_eq!(meta.prompt_templates, Vec::new());
    assert!(tail.is_none());
    drop(sessions);
}

#[rstest::rstest]
#[tokio::test]
async fn a_sent_hash_token_from_the_web_expands() {
    // Given a session whose store holds `plan`, with a body of its own.
    let h = harness();
    let id = active_id(&h.state);
    h.state
        .write()
        .session
        .get_mut(&id)
        .expect("the active session is in memory")
        .set_discovered_prompt_templates(jinn_kernel::PromptTemplateStore::from_vec(vec![
            jinn_kernel::PromptTemplate {
                name: "task".to_owned(),
                description: String::new(),
                body: "TASK_BODY_MARKER".to_owned(),
            },
        ]));

    // When the page sends `#task` as its message.
    say(
        &h,
        ClientMsg::Send {
            text: "#task".to_owned(),
            images: Vec::new(),
            clips: vec![],
        },
    )
    .await;

    // Then the enqueued entry, run through the same expansion `push_entry`
    // applies, reads as the template body.
    let mut entry = h.audit.of_type::<EnqueueUserMessage>().remove(0).entry;
    h.state
        .read()
        .session
        .get(&id)
        .expect("still in memory")
        .expand_entry(&mut entry);
    assert_eq!(entry.prompt_text(), Some("TASK_BODY_MARKER"));
}

// The session status bar: the persona and the context figure, pushed on change
// ---------------------------------------------------------------------------

/// The model the status-bar tests run against: one whose window the cache
/// records, so the figure has a denominator.
const WINDOWED_MODEL: &str = "openrouter/anthropic/claude-sonnet-4";

/// Stamps a 200k window for [`WINDOWED_MODEL`] into the provider cell, the
/// way a model refresh leaves it, so a session on that model has a figure.
fn seed_window(handle: &OutboundHandle) {
    handle.provider_cell().update(|cell| {
        cell.model_cache = Some(jinn_provider_config::ModelCache {
            entries: [(
                "openrouter".to_owned(),
                vec![jinn_provider_config::ModelInfo {
                    id: "anthropic/claude-sonnet-4".to_owned(),
                    context_length: Some(200_000),
                    input_modalities: jinn_provider_config::InputModalities::text(),
                    output_modalities: jinn_provider_config::OutputModalities::text(),
                }],
            )]
            .into_iter()
            .collect(),
            last_updated_at: None,
        });
    });
}

/// Puts the active session on [`WINDOWED_MODEL`] with a 100k assembled
/// prompt, so its figure reads `50.0%/200k`.
fn put_session_at_half_window(page: &Page) {
    page.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single(WINDOWED_MODEL.to_owned()));
    page.state
        .write()
        .session
        .active_session_mut()
        .set_context_sizes(100_000, 0);
}

/// Puts the active session on [`WINDOWED_MODEL`] with an empty prompt, so
/// its figure reads `0.0%/200k` — the state a fresh session is in.
fn put_session_on_empty_window(page: &Page) {
    page.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single(WINDOWED_MODEL.to_owned()));
    page.state
        .write()
        .session
        .active_session_mut()
        .set_context_sizes(0, 0);
}

/// The `ContextUsage` frames among `frames`, as their `(persona, label)`.
fn status_frames(frames: &[ServerMsg]) -> Vec<(String, String)> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            ServerMsg::ContextUsage(body) => Some((body.persona.clone(), body.label.clone())),
            _ => None,
        })
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn hello_answers_a_snapshot_naming_the_sessions_persona() {
    // Given a session running the reviewer persona.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .set_persona_name("reviewer".to_owned());

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the header names it.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.persona, "reviewer");
}

#[rstest::rstest]
#[tokio::test]
async fn hello_answers_the_dash_statistics_after_the_snapshot() {
    // Given a session with one turn, idle.
    let h = harness();
    push(&h.state, ChatEntry::user("hello"));

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the reply carries the statistics frame after the snapshot
    // frames, for the active session.
    let tags: Vec<&str> = reply
        .frames
        .iter()
        .map(jinn_webui2_msg::server::tag_of)
        .collect();
    let stats_at = tags
        .iter()
        .position(|tag| *tag == "session_stats")
        .unwrap_or_else(|| panic!("the snapshot reply carries the statistics: {tags:?}"));
    assert!(
        stats_at
            > tags
                .iter()
                .position(|tag| *tag == "transcript_tail")
                .expect("a tail"),
        "the statistics follow the snapshot: {tags:?}"
    );
    let stats = one_stats(&reply.frames).expect("a session_stats frame");
    assert_eq!(stats.session_id, active_id(&h.state));
    assert_eq!(stats.turn_count, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn hello_answers_the_active_models_input_modalities_on_the_header() {
    // Given a session on a windowed, text-only model.
    let h = harness();
    seed_window(&h.handle);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single(WINDOWED_MODEL.to_owned()));

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the header and the statistics both carry text alone, the same list.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.input_modalities, ["text"]);
    assert_eq!(
        one_stats(&reply.frames)
            .expect("a session_stats frame")
            .input_modalities,
        ["text"]
    );
}

#[rstest::rstest]
#[test]
fn a_snapshot_of_no_session_carries_no_persona() {
    // Given a state whose active session has been removed from the map,
    // leaving its id active and nothing behind it.
    let h = harness();
    let orphan = active_id(&h.state);
    h.state.write().session.remove_without_replacement(&orphan);

    // When a snapshot is taken of it.
    let frame = crate::snapshot::snapshot(
        &h.state,
        &crate::revision::RevisionTracker::default(),
        &crate::settle::SettleTracker::default(),
        &h.handle.tearing_down(),
    );

    // Then the header carries no persona — there is no session to name — and
    // there is no tail to send.
    assert_eq!(frame.meta.persona, "");
    assert!(frame.tail.is_none());
}

#[rstest::rstest]
#[test]
fn an_idle_connection_receives_no_status_frame() {
    // Given a connected page and nothing changed between two ticks.
    let mut page = connected_page();

    // When the tick runs twice.
    let first = flush_frames(&mut page);
    let second = flush_frames(&mut page);

    // Then neither pushes: the first records a baseline, and the second has
    // nothing new to say.
    assert!(
        status_frames(&first).is_empty(),
        "the baseline tick is silent: {first:?}"
    );
    assert!(
        status_frames(&second).is_empty(),
        "an idle tick is silent: {second:?}"
    );
}

#[rstest::rstest]
#[test]
fn a_changed_figure_is_pushed_on_the_next_tick() {
    // Given a connected page whose baseline tick has been drained, and then
    // the session put on a windowed model with a half-full prompt.
    let mut page = connected_page();
    seed_window(&page.handle);
    let baseline = flush_frames(&mut page);
    assert!(
        status_frames(&baseline).is_empty(),
        "the baseline tick is silent: {baseline:?}"
    );

    // When the session's figure changes and the next tick runs.
    put_session_at_half_window(&page);
    let frames = flush_frames(&mut page);

    // Then exactly one frame arrives, carrying the new figure.
    let status = status_frames(&frames);
    let [(_, label)] = status.as_slice() else {
        unreachable!("one frame for the changed figure: {frames:?}");
    };
    assert_eq!(label, "50.0%/200k");
}

#[rstest::rstest]
#[test]
fn a_persona_change_is_pushed_on_the_next_tick() {
    // Given a connected page whose baseline tick has been drained.
    let mut page = connected_page();
    let baseline = flush_frames(&mut page);
    assert!(
        status_frames(&baseline).is_empty(),
        "the baseline tick is silent: {baseline:?}"
    );

    // When the session's persona changes and the next tick runs.
    page.state
        .write()
        .session
        .active_session_mut()
        .set_persona_name("reviewer".to_owned());
    let frames = flush_frames(&mut page);

    // Then exactly one frame arrives, naming the new persona.
    let status = status_frames(&frames);
    let [(persona, _)] = status.as_slice() else {
        unreachable!("one frame for the changed persona: {frames:?}");
    };
    assert_eq!(persona, "reviewer");
}

#[rstest::rstest]
#[test]
fn a_provider_switch_pushes_the_model_and_the_figure_at_once() {
    // Given a connected page whose baseline tick has been drained, a session
    // on a windowed model, and then a figure that differs from the baseline.
    let mut page = connected_page();
    seed_window(&page.handle);
    let baseline = flush_frames(&mut page);
    assert!(
        status_frames(&baseline).is_empty(),
        "the baseline tick is silent: {baseline:?}"
    );
    let session_id = active_id(&page.state);
    put_session_at_half_window(&page);

    // When the provider switch lands, outside the tick.
    crate::outbound::provider_switched(
        &page.handle,
        &jinn_provider_selection_msg::ProviderSwitched {
            session_id: session_id.clone(),
            provider_name: "openrouter".to_owned(),
        },
    );

    // Then one model frame and one figure frame arrive together, without
    // waiting for the next tick.
    let frames = drain(&mut page.inbox);
    assert_eq!(
        frames
            .iter()
            .filter(|frame| matches!(frame, ServerMsg::Model(_)))
            .count(),
        1,
        "one model frame: {frames:?}"
    );
    let status = status_frames(&frames);
    let [(_, label)] = status.as_slice() else {
        unreachable!("one figure frame beside the model frame: {frames:?}");
    };
    assert_eq!(label, "50.0%/200k");
}

#[rstest::rstest]
#[test]
fn a_provider_switch_pushes_the_new_models_input_modalities() {
    // Given a connected page on a windowed, text-only model, drained.
    let mut page = connected_page();
    seed_window(&page.handle);
    put_session_at_half_window(&page);
    let _ = flush_frames(&mut page);
    let session_id = active_id(&page.state);
    // And a cache recording the model switched to as text and image.
    page.handle.provider_cell().update(|cell| {
        let cache = cell
            .model_cache
            .as_mut()
            .expect("seed_window wrote a cache");
        cache.entries.insert(
            "openrouter".to_owned(),
            vec![jinn_provider_config::ModelInfo {
                id: "gpt-4o".to_owned(),
                context_length: Some(200_000),
                input_modalities: {
                    let mut m = jinn_provider_config::InputModalities::text();
                    m.insert(jinn_provider_config::Modality::Image);
                    m
                },
                output_modalities: jinn_provider_config::OutputModalities::text(),
            }],
        );
    });
    page.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single("openrouter/gpt-4o".to_owned()));

    // When the provider switch lands.
    crate::outbound::provider_switched(
        &page.handle,
        &jinn_provider_selection_msg::ProviderSwitched {
            session_id: session_id.clone(),
            provider_name: "openrouter/gpt-4o".to_owned(),
        },
    );

    // Then the model frame carries the switched-to model's inputs.
    let frames = drain(&mut page.inbox);
    let [ServerMsg::Model(body)] = frames
        .iter()
        .filter(|f| matches!(f, ServerMsg::Model(_)))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one model frame: {frames:?}");
    };
    assert_eq!(body.input_modalities, ["text", "image"]);
}

// ---------------------------------------------------------------------------
// The dash
// ---------------------------------------------------------------------------

/// A connected page, with whatever its connection already delivered drained.
fn dash_page(
    h: &Harness,
) -> (
    tokio::sync::mpsc::UnboundedReceiver<ServerMsg>,
    crate::connections::ConnectionGuard,
) {
    let (_id, inbox, connection) = h.handle.register();
    let mut inbox = inbox;
    let _ = drain(&mut inbox);
    (inbox, connection)
}

/// The `session_stats` frame among the frames, if one was pushed.
///
/// A tick may push other frames alongside it (the status bar's own figure,
/// a drifted entry); the dash tests care only that the statistics came.
fn one_stats(frames: &[ServerMsg]) -> Option<&jinn_webui2_msg::SessionStatsBody> {
    frames.iter().find_map(|frame| match frame {
        ServerMsg::SessionStats(body) => Some(body.as_ref()),
        _ => None,
    })
}

/// The dash frames an opened dash was answered with.
fn dash_open_frames(h: &Harness) -> Vec<ServerMsg> {
    actions::dash_open(&h.handle).frames
}

#[rstest::rstest]
#[test]
fn dash_stats_are_not_pushed_while_no_dash_is_open() {
    // Given a connected page with no dash open.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);

    // When a tick runs.
    crate::outbound::flush(&h.handle);

    // Then the page receives no statistics.
    let frames = drain(&mut inbox);
    assert!(one_stats(&frames).is_none());
}

#[rstest::rstest]
#[test]
fn opening_a_dash_is_answered_with_the_statistics_for_the_active_session() {
    // Given a session with one turn, idle, and nothing else written.
    let h = harness();
    push(&h.state, ChatEntry::user("hello"));

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the reply carries one statistics frame, for the active session,
    // with the turn counted.
    let body = one_stats(&frames).expect("one session_stats frame");
    assert_eq!(body.session_id, active_id(&h.state));
    assert_eq!(body.turn_count, 1);
}

#[rstest::rstest]
#[test]
fn opening_a_dash_is_answered_with_the_canvas_link_while_the_session_has_a_canvas() {
    // Given a bound listener and a canvas registry holding the active
    // session's canvas.
    let h = harness();
    let session = active_id(&h.state);
    let _ = h.origin.set("http://127.0.0.1:4000".to_owned());
    let registry = jinn_canvas_msg::CanvasRegistry::new();
    let (reload_tx, _keep) = tokio::sync::broadcast::channel(1);
    let artifact =
        jinn_canvas::server::canonical_artifact(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("the crate directory resolves");
    registry.insert(
        session.clone(),
        jinn_canvas_msg::CanvasRecord {
            artifact,
            reload_tx,
            metrics: std::sync::Arc::new(
                parking_lot::Mutex::new(std::collections::VecDeque::new()),
            ),
        },
    );
    let _ = h
        .handle
        .services()
        .canvas_registry
        .set(std::sync::Arc::new(registry));

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the statistics frame carries the canvas's URL.
    let body = one_stats(&frames).expect("one session_stats frame");
    assert_eq!(
        body.canvas.as_deref(),
        Some(format!("http://127.0.0.1:4000/canvas/{session}").as_str())
    );
}

#[rstest::rstest]
#[test]
fn opening_a_dash_is_answered_without_a_canvas_link_while_the_session_has_none() {
    // Given a bound listener and an empty canvas registry.
    let h = harness();
    let _ = h.origin.set("http://127.0.0.1:4000".to_owned());
    let _ = h
        .handle
        .services()
        .canvas_registry
        .set(std::sync::Arc::new(jinn_canvas_msg::CanvasRegistry::new()));

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the statistics frame carries no canvas.
    let body = one_stats(&frames).expect("one session_stats frame");
    assert!(body.canvas.is_none());
}

#[rstest::rstest]
#[test]
fn opening_a_dash_is_answered_with_four_frames_in_the_dashs_draw_order() {
    // Given a session in memory.
    let h = harness();

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the reply is four frames in the dash's draw order, each naming
    // the active session.
    let tags: Vec<&str> = frames.iter().map(jinn_webui2_msg::server::tag_of).collect();
    assert_eq!(
        tags,
        [
            "session_stats",
            "dash_pin_rows",
            "dash_tasks",
            "dash_mcp_rows"
        ]
    );
    let session_id = active_id(&h.state);
    for frame in &frames {
        let named = match frame {
            ServerMsg::SessionStats(body) => Some(&body.session_id),
            ServerMsg::DashPinRows(body) => Some(&body.session_id),
            ServerMsg::DashTasks(body) => Some(&body.session_id),
            ServerMsg::DashMcpRows(body) => Some(&body.session_id),
            _ => None,
        };
        assert_eq!(named, Some(&session_id), "every frame names the session");
    }
}

#[rstest::rstest]
#[test]
fn the_flush_after_a_dash_opens_pushes_the_whole_dash_again() {
    // Given a connected page whose dash opened and was answered.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut inbox);

    // When a flush runs.
    crate::outbound::flush(&h.handle);

    // Then the page receives every dash frame again: an open dash is
    // pushed on every flush, and nothing is diffed against the reply.
    let frames = drain(&mut inbox);
    assert!(one_stats(&frames).is_some());
    assert!(one_pin_rows(&frames).is_some());
    assert!(one_tasks(&frames).is_some());
    assert!(one_mcp_rows(&frames).is_some());
}

#[rstest::rstest]
#[test]
fn opening_a_dash_rings_no_redraw_bell() {
    // Given a session in memory, with any pending bell taken.
    let h = harness();
    let state_id = h.state.id();
    let targets = [jinn_slices::redraw::Target::State(state_id)];
    let _ = jinn_slices::redraw::take_rings(&targets);

    // When the dash opens.
    let _ = actions::dash_open(&h.handle);

    // Then the state's doorbell holds no ring: the reply read the state
    // and wrote nothing, so no flush is armed on the dash's account.
    assert_eq!(jinn_slices::redraw::take_rings(&targets), 0);
}

#[rstest::rstest]
#[test]
fn the_dash_open_reply_reaches_only_the_page_that_opened_it() {
    // Given two connected pages, one of which opens a dash.
    let h = harness();
    let (_asking, _asking_connection) = dash_page(&h);
    let (_id, mut other, _other_connection) = h.handle.register();
    let _ = drain(&mut other);
    let reply = actions::dash_open(&h.handle);
    assert_eq!(reply.frames.len(), 4);

    // When the reply is built, before any flush runs.
    // Then the other page received nothing: the reply is the asking
    // page's alone.
    assert!(drain(&mut other).is_empty());
}

#[rstest::rstest]
#[test]
fn an_open_dash_is_pushed_to_every_page_on_every_flush() {
    // Given two connected pages, one of which opened a dash, both drained.
    let h = harness();
    let (mut asking, _asking_connection) = dash_page(&h);
    let (_id, mut other, _other_connection) = h.handle.register();
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut asking);
    let _ = drain(&mut other);

    // When a flush runs with nothing about the session changed.
    crate::outbound::flush(&h.handle);

    // Then both pages receive the statistics: the dash is broadcast, and
    // an open dash is pushed on every flush, changed or not.
    assert!(one_stats(&drain(&mut asking)).is_some());
    assert!(one_stats(&drain(&mut other)).is_some());
}

#[rstest::rstest]
#[test]
fn a_decision_records_stats_frame_says_it_is_a_record() {
    // Given a decision node active.
    let h = harness();
    let node = decision_node(&active_id(&h.state));
    let node_id = node.session_id().clone();
    h.state.write().session.insert(node);
    h.state.write().session.set_active(node_id.clone());

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the frame describes the node and says it is a record.
    let body = one_stats(&frames).expect("one session_stats frame");
    assert_eq!(body.session_id, node_id);
    assert!(body.is_record);
}

#[rstest::rstest]
#[test]
fn a_chat_sessions_stats_frame_is_not_a_record() {
    // Given a chat session active.
    let h = harness();
    push(&h.state, ChatEntry::user("hello"));

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the frame says it is a conversation.
    let body = one_stats(&frames).expect("one session_stats frame");
    assert!(!body.is_record);
}

#[rstest::rstest]
#[test]
fn an_open_dash_is_pushed_when_no_figure_changed() {
    // Given an open dash that has already received its statistics.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut inbox);

    // When a flush runs and nothing about the session changed.
    crate::outbound::flush(&h.handle);

    // Then the page receives the statistics again regardless.
    assert!(one_stats(&drain(&mut inbox)).is_some());
}

#[rstest::rstest]
#[test]
fn a_working_time_the_session_accrued_is_pushed_to_an_open_dash() {
    // Given an open dash that has already received its statistics, for a
    // session with no working time yet.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut inbox);

    // When the session accrues an hour of working time, and a flush runs.
    let id = active_id(&h.state);
    let start = jiff::Timestamp::from_second(1_000_000).expect("a timestamp");
    let end = jiff::Timestamp::from_second(1_003_600).expect("a timestamp");
    let work_time = h.handle.work_time_cell();
    work_time.update(|cell| {
        cell.restore(
            id,
            vec![jinn_core_types::WorkingInterval::closed(start, end)],
        );
    });
    crate::outbound::flush(&h.handle);

    // Then the page receives the statistics again, with the clock advanced.
    let frames = drain(&mut inbox);
    let body = one_stats(&frames).expect("a session_stats frame");
    assert_eq!(body.working, "01:00:00");
}

#[rstest::rstest]
#[test]
fn a_changed_figure_is_pushed_to_an_open_dash() {
    // Given an open dash that has already received its statistics.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut inbox);

    // When the session gains a turn and a flush runs.
    push(&h.state, ChatEntry::user("one more"));
    crate::outbound::flush(&h.handle);

    // Then the page receives the statistics again, carrying the new count.
    let frames = drain(&mut inbox);
    assert_eq!(
        one_stats(&frames)
            .expect("a session_stats frame")
            .turn_count,
        1
    );
}

#[rstest::rstest]
#[test]
fn closing_a_dash_stops_the_pushes() {
    // Given a dash that was open and is now closed.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = actions::dash_close(&h.handle);
    let _ = drain(&mut inbox);
    push(&h.state, ChatEntry::user("after the close"));

    // When a flush runs.
    crate::outbound::flush(&h.handle);

    // Then the page receives no statistics.
    let frames = drain(&mut inbox);
    assert!(one_stats(&frames).is_none());
}

#[rstest::rstest]
#[test]
fn dash_stats_for_a_lone_session_carry_no_tree() {
    // Given a session with no children.
    let h = harness();

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the statistics frame's tree is absent.
    assert!(
        one_stats(&frames)
            .expect("a session_stats frame")
            .tree
            .is_none()
    );
}

// --- the jump ---

/// Every entry text across a reply's pages, in arrival order.
fn jumped_texts(reply: &Reply) -> Vec<String> {
    reply
        .frames
        .iter()
        .flat_map(|frame| match frame {
            ServerMsg::EntriesPage(page) => page
                .entries
                .iter()
                .map(|entry| entry.entry_text().to_owned())
                .collect::<Vec<_>>(),
            other => unreachable!(
                "a jump replies in pages, got {:?}",
                jinn_webui2_msg::server::tag_of(other)
            ),
        })
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn a_jump_to_a_far_back_entry_streams_every_page_up_to_it() {
    // Given a history of four pages, and a pin on the first entry of the
    // third — two whole pages precede it, and the tail holds only the
    // last two, so the jump has pages to load.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES * 3 + 10);
    let target = active_entry_id_at(&h, jinn_webui2_msg::TAIL_MAX_ENTRIES * 2);

    // When the page asks to jump to it.
    let reply = actions::jump_to_entry(&h.handle, &target, &h.jump_cancelled);

    // Then the reply is three pages, oldest first, ending at the pinned entry.
    assert_eq!(reply.frames.len(), 3);
    let texts = jumped_texts(&reply);
    assert_eq!(texts.len(), jinn_webui2_msg::TAIL_MAX_ENTRIES * 2 + 1);
    assert_eq!(texts.last().map(String::as_str), Some("entry 400"));
    assert_eq!(texts.first().map(String::as_str), Some("entry 0"));
}

#[rstest::rstest]
#[tokio::test]
async fn a_jump_to_the_newest_entry_sends_nothing() {
    // Given a history past one page, and a pin on the last entry.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 10);
    let target = active_last_entry_id(&h.state);

    // When the page asks to jump to it.
    let reply = actions::jump_to_entry(&h.handle, &target, &h.jump_cancelled);

    // Then nothing is sent: the page's tail already holds the entry.
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn a_jump_to_an_unknown_entry_is_refused() {
    // Given a session with history.
    let h = harness();
    push_many(&h.state, 3);

    // When the page asks to jump to an entry that is not in it.
    let reply = actions::jump_to_entry(
        &h.handle,
        &jinn_core_types::ChatEntryId::new(),
        &h.jump_cancelled,
    );

    // Then the reply is one refusal.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
}

/// The id of the active session's history entry at `index`.
fn active_entry_id_at(h: &Harness, index: usize) -> jinn_core_types::ChatEntryId {
    h.state.read().session.active_session().history()[index]
        .id
        .clone()
}

// --- cancelling a jump ---

/// Drains a reply the way the connection's reader does: a page goes out
/// only if the cancel flag is clear when its turn comes. Returns the texts
/// the page would receive.
fn drained_texts(reply: &Reply, flag: &std::sync::atomic::AtomicBool) -> Vec<String> {
    reply
        .frames
        .iter()
        .take_while(|_| !flag.load(std::sync::atomic::Ordering::Acquire))
        .flat_map(|frame| match frame {
            ServerMsg::EntriesPage(page) => page
                .entries
                .iter()
                .map(|entry| entry.entry_text().to_owned())
                .collect::<Vec<_>>(),
            other => unreachable!(
                "a jump replies in pages, got {:?}",
                jinn_webui2_msg::server::tag_of(other)
            ),
        })
        .collect()
}

#[rstest::rstest]
#[test]
fn a_jump_to_an_entry_the_page_already_holds_sends_nothing() {
    // Given a short history the newest page holds whole, and a pin in it.
    let h = harness();
    push_many(&h.state, 3);
    let target = active_entry_id_at(&h, 1);

    // When the page asks to jump to it.
    let reply = actions::jump_to_entry(&h.handle, &target, &h.jump_cancelled);

    // Then nothing is sent: the page already holds the entry, and a page
    // would prepend a second copy of it.
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[test]
fn a_jumps_reply_carries_the_cancel_flag() {
    // Given a history and a pin in it.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 10);

    // When the page asks to jump to an entry before the tail.
    let reply = actions::jump_to_entry(&h.handle, &active_entry_id_at(&h, 0), &h.jump_cancelled);

    // Then the reply carries this connection's flag, for the reader to check.
    assert!(reply.cancel_flag.is_some());
}

#[rstest::rstest]
#[test]
fn every_other_reply_carries_no_cancel_flag() {
    // Given a page with a session.
    let h = harness();

    // When it asks for something that is not a jump.
    let reply = actions::more_entries(&h.handle, &jinn_core_types::ChatEntryId::new());

    // Then the reply drains whole: it carries no flag.
    assert!(reply.cancel_flag.is_none());
}

#[rstest::rstest]
#[test]
fn a_cancel_set_before_the_drain_stops_every_page() {
    // Given a three-page jump whose flag was set before any page was sent.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES * 2 + 10);
    let reply = actions::jump_to_entry(
        &h.handle,
        &active_entry_id_at(&h, jinn_webui2_msg::TAIL_MAX_ENTRIES * 2),
        &h.jump_cancelled,
    );
    h.jump_cancelled
        .store(true, std::sync::atomic::Ordering::Release);

    // When the reader drains it.
    let texts = drained_texts(&reply, &h.jump_cancelled);

    // Then not one page reaches the page.
    assert_eq!(texts, Vec::<String>::new());
}

#[rstest::rstest]
#[test]
fn a_cancel_set_mid_drain_keeps_the_pages_already_sent() {
    // Given a three-page jump, drained page by page the way the reader does:
    // four pages of history, a pin two pages back, the tail holding the rest.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES * 3 + 10);
    let reply = actions::jump_to_entry(
        &h.handle,
        &active_entry_id_at(&h, jinn_webui2_msg::TAIL_MAX_ENTRIES * 2),
        &h.jump_cancelled,
    );
    let flag = &*h.jump_cancelled;
    let mut sent = Vec::new();
    let pages = reply.frames.iter();

    // When the first page goes out, then a cancel lands before the next.
    for (n, frame) in pages.enumerate() {
        if n == 1 {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        if flag.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        sent.push(frame);
    }

    // Then exactly the first page got through: the oldest, whole.
    assert_eq!(sent.len(), 1);
    let [ServerMsg::EntriesPage(first)] = sent.as_slice() else {
        unreachable!("a jump replies in pages");
    };
    assert!(
        !first.entries.is_empty(),
        "the page that got through is whole"
    );
}

#[rstest::rstest]
#[test]
fn a_cancel_leaves_the_flag_set_for_the_reader() {
    // Given a page's cancel flag, clear.
    let h = harness();
    assert!(!h.jump_cancelled.load(std::sync::atomic::Ordering::Acquire));

    // When the page cancels its jump.
    let reply = actions::cancel_jump(&h.jump_cancelled);

    // Then the flag is set, and nothing is sent back.
    assert!(h.jump_cancelled.load(std::sync::atomic::Ordering::Acquire));
    assert!(reply.frames.is_empty());
}

#[rstest::rstest]
#[test]
fn a_jump_clears_a_flag_a_late_cancel_left_set() {
    // Given a cancel that arrived after an earlier jump had finished.
    let h = harness();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES + 10);
    actions::cancel_jump(&h.jump_cancelled);

    // When the page jumps again, to an entry before the tail.
    let reply = actions::jump_to_entry(&h.handle, &active_entry_id_at(&h, 0), &h.jump_cancelled);

    // Then the new jump runs from a clear flag: every page gets through.
    // The pin is the very first entry, so the jump is one page of one entry.
    let texts = drained_texts(&reply, &h.jump_cancelled);
    assert_eq!(texts.len(), 1);
}

#[rstest::rstest]
#[test]
fn a_cancelled_jumps_pages_are_still_marked_delivered() {
    // Given a page connected to a long history, whose jump was cancelled
    // before it received a single page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push_many(&h.state, jinn_webui2_msg::TAIL_MAX_ENTRIES * 3 + 10);
    let _ = actions::jump_to_entry(
        &h.handle,
        &active_entry_id_at(&h, jinn_webui2_msg::TAIL_MAX_ENTRIES * 2),
        &h.jump_cancelled,
    );
    actions::cancel_jump(&h.jump_cancelled);
    let _ = drain(&mut inbox);

    // When a reconcile runs with the history unchanged.
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));

    // Then none of the pages the jump marked is re-sent, though they never
    // arrived: only entries after the target are offered, as to any page.
    let texts = drain(&mut inbox)
        .into_iter()
        .filter_map(|frame| match frame {
            ServerMsg::EntryUpsert(upsert) => Some(upsert.entry.entry_text().to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(texts.iter().all(|t| t != "entry 400" && t != "entry 0"));
}

// --- the dash's rows, on the tick ---

/// The `dash_pin_rows` frame among the frames, if one was pushed.
fn one_pin_rows(frames: &[ServerMsg]) -> Option<&jinn_webui2_msg::DashPinRowsBody> {
    frames.iter().find_map(|frame| match frame {
        ServerMsg::DashPinRows(body) => Some(body.as_ref()),
        _ => None,
    })
}

/// The `dash_tasks` frame among the frames, if one was pushed.
fn one_tasks(frames: &[ServerMsg]) -> Option<&jinn_webui2_msg::DashTasksBody> {
    frames.iter().find_map(|frame| match frame {
        ServerMsg::DashTasks(body) => Some(body.as_ref()),
        _ => None,
    })
}

/// The `dash_mcp_rows` frame among the frames, if one was pushed.
fn one_mcp_rows(frames: &[ServerMsg]) -> Option<&jinn_webui2_msg::DashMcpRowsBody> {
    frames.iter().find_map(|frame| match frame {
        ServerMsg::DashMcpRows(body) => Some(body),
        _ => None,
    })
}

#[rstest::rstest]
#[test]
fn opening_a_dash_is_answered_with_the_pins_in_the_sidebar_labels() {
    // Given a session that already has a user entry pinned to the top.
    let h = harness();
    let mut pinned = ChatEntry::user("show me the weather");
    let id = pinned.id.clone();
    pinned.pin_position = Some(jinn_core_types::PinPosition::Top);
    push(&h.state, pinned);

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the reply carries one pin row, labeled as the sidebar labels it.
    let body = one_pin_rows(&frames).expect("one dash_pin_rows frame");
    assert_eq!(body.rows.len(), 1);
    assert_eq!(body.rows[0].entry_id, id);
    assert_eq!(body.rows[0].text, "[TOP] > show me the weather");
}

#[rstest::rstest]
#[test]
fn opening_a_dash_is_answered_with_the_task_list_the_session_holds() {
    // Given a session whose task list has two phases.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .task_list_mut()
        .set_from_inputs(&[
            jinn_tools_msg::PhaseInput {
                description: "Build".to_owned(),
                tasks: vec![
                    ("write it".to_owned(), jinn_tools_msg::TaskStatus::Completed),
                    ("test it".to_owned(), jinn_tools_msg::TaskStatus::Pending),
                ],
            },
            jinn_tools_msg::PhaseInput {
                description: "Ship".to_owned(),
                tasks: vec![("release".to_owned(), jinn_tools_msg::TaskStatus::Pending)],
            },
        ]);

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the reply carries both phases with their tasks, and the counts.
    let body = one_tasks(&frames).expect("one dash_tasks frame");
    assert_eq!(body.phases.len(), 2);
    assert_eq!(body.phases[0].tasks.len(), 2);
    assert_eq!(body.done, 1);
    assert_eq!(body.total, 3);
}

#[rstest::rstest]
#[test]
fn a_dash_lists_the_enabled_mcp_servers_only() {
    // Given two configured servers, one of them enabled for the session.
    let h = harness();
    seed_mcp_servers(
        h.handle.config(),
        &[("fs", "filesystem"), ("git", "git tools")],
    );
    let mut enabled = std::collections::BTreeSet::new();
    enabled.insert("fs".to_owned());
    h.state
        .write()
        .session
        .active_session_mut()
        .set_enabled_mcp_servers(enabled);

    // When the dash opens.
    let frames = dash_open_frames(&h);

    // Then the reply carries one MCP row: the enabled server, with its badge.
    let body = one_mcp_rows(&frames).expect("one dash_mcp_rows frame");
    assert_eq!(body.rows.len(), 1);
    assert_eq!(body.rows[0].name, "fs");
}

#[rstest::rstest]
#[test]
fn an_unchanged_dash_pushes_its_rows_on_the_next_tick() {
    // Given an open dash that has already received its rows.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut inbox);

    // When a flush runs and no pin, task, or server changed.
    crate::outbound::flush(&h.handle);

    // Then the page receives every dash row frame again regardless.
    let frames = drain(&mut inbox);
    assert!(one_pin_rows(&frames).is_some());
    assert!(one_tasks(&frames).is_some());
    assert!(one_mcp_rows(&frames).is_some());
}

#[rstest::rstest]
#[test]
fn a_changed_pin_set_is_pushed_to_an_open_dash() {
    // Given an open dash that has already received its (empty) rows.
    let h = harness();
    let (mut inbox, _connection) = dash_page(&h);
    let _ = actions::dash_open(&h.handle);
    let _ = drain(&mut inbox);

    // When an entry is pinned while the dash is open, and a flush runs.
    let mut pinned = ChatEntry::user("show me the weather");
    pinned.pin_position = Some(jinn_core_types::PinPosition::Top);
    push(&h.state, pinned);
    crate::outbound::flush(&h.handle);

    // Then the page receives the new pin row.
    let frames = drain(&mut inbox);
    let body = one_pin_rows(&frames).expect("one dash_pin_rows frame");
    assert_eq!(body.rows.len(), 1);
}

// ---------------------------------------------------------------------------
// Model market
// ---------------------------------------------------------------------------

/// A market view asking for the default: no filter, PROJ ascending, the
/// fixed mix.
fn default_market_view() -> jinn_webui2_msg::MarketViewBody {
    jinn_webui2_msg::MarketViewBody {
        filter: String::new(),
        sort: jinn_webui2_msg::MarketSortBody::Proj,
        dir: jinn_webui2_msg::MarketDirBody::Asc,
        mix: jinn_webui2_msg::MarketMixBody::Fixed,
    }
}

/// Writes two priced listings into the market data cell.
fn seed_market_rows(h: &Harness) {
    h.handle
        .market_cell()
        .update(|cell: &mut jinn_model_market_msg::MarketDataState| {
            cell.rows = vec![
                jinn_model_market_msg::MarketRow {
                    id: "openrouter/a/cheap".to_owned(),
                    author: "a".to_owned(),
                    slug: "cheap".to_owned(),
                    variant: None,
                    prompt_price: 1e-6,
                    completion_price: 1e-6,
                    cache_read_price: None,
                    has_overrides: false,
                    context_length: Some(200_000),
                    eci: Some(50.0),
                    eci_ci: None,
                    vals: None,
                    is_free: false,
                },
                jinn_model_market_msg::MarketRow {
                    id: "openrouter/a/dear".to_owned(),
                    author: "a".to_owned(),
                    slug: "dear".to_owned(),
                    variant: Some("free".to_owned()),
                    prompt_price: 3e-6,
                    completion_price: 15e-6,
                    cache_read_price: Some(3e-7),
                    has_overrides: true,
                    context_length: None,
                    eci: None,
                    eci_ci: None,
                    vals: Some(61.5),
                    is_free: true,
                },
            ];
        });
}

/// The single frame a market request answers, as its rows body.
fn market_rows_frame(reply: &Reply) -> &jinn_webui2_msg::MarketRowsBody {
    let [ServerMsg::MarketRows(body)] = reply.frames.as_slice() else {
        unreachable!("a market request answers market rows, got {reply:?}");
    };
    body
}

#[rstest::rstest]
#[tokio::test]
async fn market_open_on_an_empty_catalog_publishes_the_models_fetch() {
    // Given no listings in the cell.
    let h = harness();

    // When the page opens the market.
    say(
        &h,
        ClientMsg::MarketOpen {
            view: default_market_view(),
        },
    )
    .await;

    // Then the popup's own fetch is published.
    assert_eq!(
        h.audit
            .of_type::<jinn_model_market_msg::FetchModels>()
            .len(),
        1
    );
}

#[rstest::rstest]
#[tokio::test]
async fn market_open_on_a_loaded_catalog_publishes_nothing() {
    // Given two listings.
    let h = harness();
    seed_market_rows(&h);

    // When the page opens the market.
    say(
        &h,
        ClientMsg::MarketOpen {
            view: default_market_view(),
        },
    )
    .await;

    // Then no fetch is published: the cell already answers.
    assert!(
        h.audit
            .of_type::<jinn_model_market_msg::FetchModels>()
            .is_empty()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn market_rows_answer_in_the_asked_view() {
    // Given two listings and a view sorted by ECI descending.
    let h = harness();
    seed_market_rows(&h);
    let mut view = default_market_view();
    view.sort = jinn_webui2_msg::MarketSortBody::Eci;
    view.dir = jinn_webui2_msg::MarketDirBody::Desc;

    // When the page asks for that view.
    let reply = dispatch(
        ClientMsg::MarketRows { view: view.clone() },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the frame echoes the view, and the ECI-valued row leads.
    let body = market_rows_frame(&reply);
    assert_eq!(body.view, view);
    assert_eq!(body.rows[0].id, "openrouter/a/cheap");
}

#[rstest::rstest]
#[tokio::test]
async fn market_rows_format_the_cells_through_the_contract_formatters() {
    // Given a listing with every column set.
    let h = harness();
    seed_market_rows(&h);

    // When the page asks for rows sorted by name descending, so `dear` leads.
    let mut view = default_market_view();
    view.sort = jinn_webui2_msg::MarketSortBody::Model;
    view.dir = jinn_webui2_msg::MarketDirBody::Desc;
    let reply = dispatch(ClientMsg::MarketRows { view }, &h.handle, &h.jump_cancelled).await;

    // Then the row carries the terminal's own cell strings.
    let row = &market_rows_frame(&reply).rows[0];
    assert_eq!(row.in_m, "$3.0000/M");
    assert_eq!(row.out_m, "$15.0000/M");
    assert_eq!(row.cache_m, "$0.3000/M");
    assert_eq!(row.eci, "-");
    assert_eq!(row.vals, "61.50");
}

#[rstest::rstest]
#[tokio::test]
async fn market_rows_mark_the_active_model() {
    // Given the session on one of the two listings.
    let h = harness();
    seed_market_rows(&h);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single("openrouter/a/dear".to_owned()));

    // When the page asks for rows.
    let reply = dispatch(
        ClientMsg::MarketRows {
            view: default_market_view(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then that row alone is marked, and the frame names it.
    let body = market_rows_frame(&reply);
    assert_eq!(body.active_id.as_deref(), Some("openrouter/a/dear"));
    assert_eq!(body.rows.iter().filter(|row| row.is_active).count(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn market_rows_remember_the_view_for_a_push() {
    // Given two listings and a view sorted by ECI descending.
    let h = harness();
    seed_market_rows(&h);
    let mut view = default_market_view();
    view.sort = jinn_webui2_msg::MarketSortBody::Eci;
    view.dir = jinn_webui2_msg::MarketDirBody::Desc;
    say(&h, ClientMsg::MarketRows { view: view.clone() }).await;

    // When a catalog load lands.
    crate::market::rows_changed(&h.handle);

    // Then the remembered view is the one the push answers in.
    assert_eq!(h.handle.market_view().map(|(v, _)| v), Some(view));
}

#[rstest::rstest]
#[tokio::test]
async fn market_rows_flag_a_usage_mix_that_fell_back_to_the_constant() {
    // Given a session tree with no measured usage, and a view asking
    // for the tree's usage.
    let h = harness();
    seed_market_rows(&h);
    let mut view = default_market_view();
    view.mix = jinn_webui2_msg::MarketMixBody::Usage;

    // When the rows are asked for.
    let reply = dispatch(ClientMsg::MarketRows { view }, &h.handle, &h.jump_cancelled).await;

    // Then the frame says the mix degraded, while the label reads fixed.
    let body = market_rows_frame(&reply);
    assert!(body.mix_degraded);
    assert!(body.mix_label.starts_with("fixed"));
}

#[rstest::rstest]
#[tokio::test]
async fn market_rows_do_not_flag_a_fixed_mix() {
    // Given a view under the fixed mix.
    let h = harness();
    seed_market_rows(&h);

    // When the rows are asked for.
    let reply = dispatch(
        ClientMsg::MarketRows {
            view: default_market_view(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then nothing degraded.
    let body = market_rows_frame(&reply);
    assert!(!body.mix_degraded);
}

#[rstest::rstest]
#[tokio::test]
async fn market_detail_for_an_unknown_model_is_refused() {
    // Given a catalog without that listing.
    let h = harness();
    seed_market_rows(&h);

    // When the page asks for another model's detail.
    let reply = dispatch(
        ClientMsg::MarketDetail {
            model_id: "openrouter/a/missing".to_owned(),
            view: jinn_webui2_msg::DetailViewBody::default(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the request is refused, and no fetch is published.
    assert!(matches!(reply.frames.as_slice(), [ServerMsg::Error(_)]));
    assert!(
        h.audit
            .of_type::<jinn_model_market_msg::FetchEndpoints>()
            .is_empty()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn market_detail_for_an_uncached_model_publishes_the_fetch_at_the_max_sequence() {
    // Given a listing whose detail the cell does not hold.
    let h = harness();
    seed_market_rows(&h);

    // When the page asks for its detail.
    let reply = dispatch(
        ClientMsg::MarketDetail {
            model_id: "openrouter/a/cheap".to_owned(),
            view: jinn_webui2_msg::DetailViewBody::default(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the fetch rides at the maximum sequence, and the reply is loading.
    let fetches = h.audit.of_type::<jinn_model_market_msg::FetchEndpoints>();
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].seq, u64::MAX);
    let [ServerMsg::MarketDetail(body)] = reply.frames.as_slice() else {
        unreachable!("a detail request answers a detail frame");
    };
    assert!(body.loading);
}

#[rstest::rstest]
#[tokio::test]
async fn market_detail_for_a_cached_model_answers_from_the_cell() {
    // Given the cell already holding this model's detail.
    let h = harness();
    seed_market_rows(&h);
    h.handle
        .market_cell()
        .update(|cell: &mut jinn_model_market_msg::MarketDataState| {
            cell.detail = Some(jinn_model_market_msg::MarketDetail {
                model_id: "openrouter/a/cheap".to_owned(),
                endpoints: vec![jinn_model_market_msg::MarketEndpointRow {
                    tag: "azure/us-east".to_owned(),
                    provider_name: "Azure".to_owned(),
                    prompt_price: 1.2e-6,
                    completion_price: 4.5e-6,
                    cache_read_price: Some(0.9e-7),
                    latency_p50_ms: Some(1159.0),
                    throughput_p50: Some(38.0),
                    uptime_1d: Some(0.992),
                    quantization: None,
                    overrides: Vec::new(),
                }],
                pinned_endpoint: None,
            });
        });

    // When the page asks for its detail.
    let reply = dispatch(
        ClientMsg::MarketDetail {
            model_id: "openrouter/a/cheap".to_owned(),
            view: jinn_webui2_msg::DetailViewBody::default(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the reply is loaded, the sentinel leads, and no fetch is published.
    assert!(
        h.audit
            .of_type::<jinn_model_market_msg::FetchEndpoints>()
            .is_empty()
    );
    let [ServerMsg::MarketDetail(body)] = reply.frames.as_slice() else {
        unreachable!("a detail request answers a detail frame");
    };
    assert!(!body.loading);
    assert_eq!(body.endpoints.len(), 2);
    assert!(body.endpoints[0].is_default);
    assert_eq!(body.endpoints[1].name, "Azure (azure/us-east)");
}

#[rstest::rstest]
#[tokio::test]
async fn market_detail_sorts_the_endpoints_under_the_asked_view() {
    // Given a cell holding two endpoints whose natural order is not
    // their latency order.
    let h = harness();
    seed_market_rows(&h);
    h.handle
        .market_cell()
        .update(|cell: &mut jinn_model_market_msg::MarketDataState| {
            cell.detail = Some(jinn_model_market_msg::MarketDetail {
                model_id: "openrouter/a/cheap".to_owned(),
                endpoints: vec![
                    detail_endpoint("slow", 900.0),
                    detail_endpoint("fast", 100.0),
                ],
                pinned_endpoint: None,
            });
        });

    // When the page asks by latency descending.
    let reply = dispatch(
        ClientMsg::MarketDetail {
            model_id: "openrouter/a/cheap".to_owned(),
            view: jinn_webui2_msg::DetailViewBody {
                sort: jinn_webui2_msg::DetailSortBody::Lat,
                dir: jinn_webui2_msg::MarketDirBody::Desc,
            },
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the sentinel leads and the slow endpoint comes first.
    let [ServerMsg::MarketDetail(body)] = reply.frames.as_slice() else {
        unreachable!("a detail request answers a detail frame");
    };
    assert!(body.endpoints[0].is_default);
    let names: Vec<&str> = body.endpoints.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Default", "slow (slow)", "fast (fast)"]);
    assert_eq!(body.view.sort, jinn_webui2_msg::DetailSortBody::Lat);
}

/// One endpoint for the detail tests: named for its tag, with the
/// given latency.
fn detail_endpoint(tag: &str, latency: f64) -> jinn_model_market_msg::MarketEndpointRow {
    jinn_model_market_msg::MarketEndpointRow {
        tag: tag.to_owned(),
        provider_name: tag.to_owned(),
        prompt_price: 1e-6,
        completion_price: 4e-6,
        cache_read_price: None,
        latency_p50_ms: Some(latency),
        throughput_p50: Some(40.0),
        uptime_1d: Some(0.99),
        quantization: None,
        overrides: Vec::new(),
    }
}

#[rstest::rstest]
#[tokio::test]
async fn market_detail_names_the_models_pinned_endpoint() {
    // Given a config pinning this model to an endpoint, and the cell
    // holding its detail.
    let h = harness_with_providers(jinn_provider_config::ProvidersConfig {
        providers: std::collections::BTreeMap::new(),
        aliases: vec![],
        default_provider: None,
        endpoint_defaults: vec![jinn_provider_config::EndpointDefault {
            model: "openrouter/a/cheap".to_owned(),
            tag: "azure/us-east".to_owned(),
        }],
    });
    seed_market_rows(&h);
    h.handle
        .market_cell()
        .update(|cell: &mut jinn_model_market_msg::MarketDataState| {
            cell.detail = Some(jinn_model_market_msg::MarketDetail {
                model_id: "openrouter/a/cheap".to_owned(),
                endpoints: Vec::new(),
                pinned_endpoint: None,
            });
        });

    // When the page asks for its detail.
    let reply = dispatch(
        ClientMsg::MarketDetail {
            model_id: "openrouter/a/cheap".to_owned(),
            view: jinn_webui2_msg::DetailViewBody::default(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the frame carries the pinned tag.
    let [ServerMsg::MarketDetail(body)] = reply.frames.as_slice() else {
        unreachable!("a detail request answers a detail frame");
    };
    assert_eq!(body.pinned_tag.as_deref(), Some("azure/us-east"));
}

#[rstest::rstest]
#[tokio::test]
async fn market_use_publishes_switch_then_last_model_then_the_endpoint_pin() {
    // Given a loaded catalog.
    let h = harness();
    seed_market_rows(&h);

    // When the page uses a model and pins one of its endpoints.
    say(
        &h,
        ClientMsg::MarketUse {
            model_id: "openrouter/a/cheap".to_owned(),
            tag: Some("azure/us-east".to_owned()),
        },
    )
    .await;

    // Then the terminal's confirm sequence is published in order.
    assert_eq!(
        h.audit.names(),
        ["ProviderSwitch", "UpdateAppState", "SetEndpointDefault"]
    );
    let pins = h
        .audit
        .of_type::<jinn_provider_selection_msg::SetEndpointDefault>();
    assert_eq!(pins[0].model, "openrouter/a/cheap");
    assert_eq!(pins[0].tag.as_deref(), Some("azure/us-east"));
}

#[rstest::rstest]
#[tokio::test]
async fn market_use_without_a_tag_clears_the_pin() {
    // Given a loaded catalog.
    let h = harness();
    seed_market_rows(&h);

    // When the page uses a model with no endpoint tag.
    say(
        &h,
        ClientMsg::MarketUse {
            model_id: "openrouter/a/cheap".to_owned(),
            tag: None,
        },
    )
    .await;

    // Then the pin command carries no tag — auto-route.
    let pins = h
        .audit
        .of_type::<jinn_provider_selection_msg::SetEndpointDefault>();
    assert_eq!(pins[0].tag, None);
}

#[rstest::rstest]
#[tokio::test]
async fn market_refresh_publishes_the_popup_refresh() {
    // Given a harness.
    let h = harness();

    // When the page presses refresh.
    say(&h, ClientMsg::MarketRefresh).await;

    // Then one force goes to each fetch actor — the catalog re-lists
    // OpenRouter, the score actor drops its caches — and nothing else.
    assert_eq!(
        h.audit
            .of_type::<jinn_provider_selection_msg::ForceRefreshCatalog>()
            .len(),
        1
    );
    assert_eq!(
        h.audit
            .of_type::<jinn_model_market_msg::RefreshScoresForce>()
            .len(),
        1
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_refresh_pushes_a_stale_frame_to_an_open_market() {
    // Given an open market and a connected page.
    let h = harness();
    seed_market_rows(&h);
    say(
        &h,
        ClientMsg::MarketOpen {
            view: default_market_view(),
        },
    )
    .await;
    let (_id, mut inbox, _connection) = h.handle.register();

    // When a refresh step fails.
    crate::market::refresh_failed(&h.handle, "models fetch failed");

    // Then the page is told, with the failure's own text.
    let frames = drain(&mut inbox);
    assert!(matches!(
        frames.as_slice(),
        [ServerMsg::MarketStale(body)] if body.message == "models fetch failed"
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn a_failed_refresh_pushes_nothing_with_no_market_open() {
    // Given no market open and a connected page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();

    // When a refresh step fails.
    crate::market::refresh_failed(&h.handle, "models fetch failed");

    // Then the page hears nothing.
    assert!(drain(&mut inbox).is_empty());
}

#[rstest::rstest]
#[tokio::test]
async fn a_catalog_load_pushes_fresh_rows_to_an_open_market() {
    // Given an open market on an empty catalog, and a connected page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    say(
        &h,
        ClientMsg::MarketOpen {
            view: default_market_view(),
        },
    )
    .await;
    let _ = drain(&mut inbox);
    seed_market_rows(&h);

    // When the catalog load lands.
    crate::market::rows_changed(&h.handle);

    // Then the page receives the rows in its view.
    let frames = drain(&mut inbox);
    let [ServerMsg::MarketRows(body)] = frames.as_slice() else {
        unreachable!("a catalog load pushes market rows");
    };
    assert_eq!(body.rows.len(), 2);
    assert_eq!(body.view, default_market_view());
}

#[rstest::rstest]
#[tokio::test]
async fn an_endpoints_load_pushes_the_detail_only_to_the_pinned_model() {
    // Given a detail page open on `cheap`, and a connected page.
    let h = harness();
    seed_market_rows(&h);
    say(
        &h,
        ClientMsg::MarketDetail {
            model_id: "openrouter/a/cheap".to_owned(),
            view: jinn_webui2_msg::DetailViewBody::default(),
        },
    )
    .await;
    let (_id, mut inbox, _connection) = h.handle.register();
    let _ = drain(&mut inbox);

    // When the cell's detail lands for another model.
    h.handle
        .market_cell()
        .update(|cell: &mut jinn_model_market_msg::MarketDataState| {
            cell.detail = Some(jinn_model_market_msg::MarketDetail {
                model_id: "openrouter/a/dear".to_owned(),
                endpoints: Vec::new(),
                pinned_endpoint: None,
            });
        });
    crate::market::detail_changed(&h.handle);

    // Then nothing is pushed: the page is still on its spinner.
    assert!(drain(&mut inbox).is_empty());
}

// ── Override-change coalescing and inbox decoupling ─────────────────
//
// The session actor fans out one `ContextOverrideChanged` per changed
// entry and awaits each publish. Troupe's default `Block` inbox parks the
// SENDER on a full queue, so a slow outbound actor — one whose flush is
// parked on the state lock, as it is during a prune burst — froze every
// session's input and cancel. These tests spawn the real actor on a real
// fabric and assert what the publisher sees.

/// How long to pause between publish batches, so the burst is still
/// arriving when the armed flush fires: the flush's reconcile is what
/// parks on the held lock, so the flood must outlast the window boundary.
const PACE: std::time::Duration = std::time::Duration::from_millis(2);
/// Publish this many events between pauses.
const PACE_EVERY: usize = 20;

/// How long the publisher gets to push the whole burst. Generous over the
/// ~700 ms a parked publisher needs, so CI load cannot turn a pass into a
/// timeout. Only the blocking case, which must finish *after* the hold, is
/// bounded by this; the unbounded case is judged against the release
/// instant, not against a wall-clock budget.
const FLOOD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the state lock is held. The two cases are told apart by
/// *when the flood finished relative to the release*, never by a budget:
/// an unbounded inbox finishes before the release, a blocking one after.
/// Any hold long enough for the burst to be published against a parked
/// actor works, so this is not a machine-calibrated number.
const RELEASE_AT: std::time::Duration = std::time::Duration::from_millis(500);

/// The burst size: a prune round on a long session fans out hundreds.
const BURST: usize = 2_000;

/// A spawned outbound actor on a real fabric, with the harness deps, and
/// the session the burst targets.
struct SpawnedOutbound {
    fabric: jinn_testutil::bus_harness::TestHarness,
    services: jinn_kernel::Services,
    state: State,
    session_id: SessionId,
    handle: OutboundHandle,
}

impl SpawnedOutbound {
    /// Tears the fabric down. Mandatory at the end of every spawned test:
    /// a `Block` actor left parked on a held lock, or a self-perpetuating
    /// tick left running, keeps the test runtime from ever going idle.
    fn shutdown(self) {
        self.fabric.system().shutdown();
    }
}

async fn spawned_outbound(mailbox: crate::outbound::OutboundMailbox) -> SpawnedOutbound {
    use jinn_kernel::common::bus::HarnessServices as _;
    let fabric = jinn_testutil::bus_harness::TestHarness::new().await;
    let services = fabric.services().await;
    let (deps, state, _origin) = outbound_deps(fabric.bus(), services.clone(), &Seed::default());
    let session_id = active_id(&state);
    let handle = crate::outbound::spawn_with_mailbox(fabric.system(), deps, mailbox);
    SpawnedOutbound {
        fabric,
        services,
        state,
        session_id,
        handle,
    }
}

fn override_burst(session_id: &SessionId, count: usize) -> Vec<ContextOverrideChanged> {
    std::iter::repeat_with(|| ContextOverrideChanged {
        session_id: session_id.clone(),
        entry_id: ChatEntryId::new(),
    })
    .take(count)
    .collect()
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_override_burst_never_parks_the_publisher() {
    // Given an unbounded outbound actor whose flush tick's reconcile is
    // parked on a held state lock, and the burst published across it.
    let flood = time_flood(crate::outbound::OutboundMailbox::Unbounded).await;

    // Then the publisher finished before the lock was ever released: an
    // unbounded inbox never pushes back, parked consumer or not. Judged
    // against the release instant itself, so no machine's speed can turn a
    // pass into a fail.
    assert!(
        flood.completed,
        "the flood must complete: {:?}",
        flood.duration
    );
    assert!(
        flood.finished_at < flood.released_at,
        "the publisher waited on the outbound actor: finished {:?} after the lock released",
        flood.finished_at.duration_since(flood.released_at)
    );
}

#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocking_outbound_inbox_parks_the_publisher() {
    // Given trouper's default inbox. The handler is O(1); it is the armed
    // FLUSH's reconcile that parks on the state read lock, and a parked
    // actor with a 64-slot Block inbox fills it and then holds the sender.
    let flood = time_flood(crate::outbound::OutboundMailbox::BlockingDefault).await;

    // Then the publisher could not finish until the lock was released: it
    // was parked for the whole hold. Measured, not inferred from a hang —
    // the flood always completes, so no parked task survives teardown.
    assert!(
        flood.completed,
        "the flood must complete once the lock is released: {:?}",
        flood.duration
    );
    assert!(
        flood.finished_at >= flood.released_at,
        "a blocking inbox must park the publisher until the lock releases: finished {:?} before the release",
        flood.released_at.duration_since(flood.finished_at)
    );
}

/// The debounce window is 150 ms; long enough for a few windows to have
/// passed if anything were firing on a timer.
const IDLE_WATCH: std::time::Duration = std::time::Duration::from_millis(600);

/// Waits until the actor has run one more flush, so the test's own write
/// lands against a settled baseline rather than racing the first-sight
/// seed. The flush count is the observable: it only moves when a flush
/// ran, whatever else the binary is doing.
async fn await_next_flush(handle: &OutboundHandle) -> u64 {
    let before = handle.flushes();
    let ran = tokio::time::timeout(crate::outbound::FLUSH_INTERVAL * 4, async {
        loop {
            if handle.flushes() > before {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        ran.is_ok(),
        "a flush must land within two windows of a write"
    );
    handle.flushes()
}

/// Drives one flush through the actor's own trigger, so a page's baselines
/// are seeded before the test's write lands.
///
/// The first flush after a page connects records what it reads and pushes
/// nothing — the page is answered by its snapshot, and a frame racing
/// ahead of that would describe a session it has not been shown. A test
/// that then writes a title needs that baseline in place, or its write is
/// swallowed as the first sight. Connecting is not a state write, so it
/// arms nothing; this does.
async fn seed_baselines(spawned: &SpawnedOutbound) {
    spawned
        .handle
        .deps_bus()
        .publish(crate::outbound::StateWritten)
        .await;
    await_next_flush(&spawned.handle).await;
}

/// An idle actor with no page connected never flushes.
///
/// The flush used to run on a 150 ms timer whether or not anything had
/// been written. Now nothing arms one but a state write, and a freshly
/// spawned actor has had none: over several windows the count stays at
/// zero, which is the whole point of removing the timer.
#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_actor_with_no_page_never_flushes() {
    // Given a spawned actor and no write since it started.
    let spawned = spawned_outbound(crate::outbound::OutboundMailbox::Unbounded).await;
    tokio::time::sleep(IDLE_WATCH).await;

    // Then it has run no flush.
    assert_eq!(spawned.handle.flushes(), 0, "an idle actor must not flush");
    spawned.shutdown();
}

/// An idle actor with a page connected never flushes.
///
/// A browser tab left open on an idle jinn is the common case. The old tick
/// ran for it six times a second forever; now the connection changes
/// nothing — only a write does — so the tab costs nothing.
#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_actor_with_a_page_connected_never_flushes() {
    // Given a spawned actor with one page connected. Connecting is a
    // write, so it arms one flush that seeds the page's baselines — the
    // same first-read the old tick performed. Let it land, then start.
    let spawned = spawned_outbound(crate::outbound::OutboundMailbox::Unbounded).await;
    let _connection = spawned.handle.register();
    seed_baselines(&spawned).await;
    let before = spawned.handle.flushes();

    // When nothing is written for several windows.
    tokio::time::sleep(IDLE_WATCH).await;

    // Then it has run no further flush.
    assert_eq!(
        spawned.handle.flushes(),
        before,
        "an idle page must cost nothing"
    );
    spawned.shutdown();
}

/// A state write arms exactly one flush.
///
/// Every state write rings the redraw doorbell; the actor hears it and
/// arms one flush at the next window boundary. A page connected, the
/// flush is observable as the frames it pushes — here a title change, the
/// one fact written as plain state with no event of its own.
#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_write_arms_one_flush() {
    // Given a spawned actor with a page connected, its baselines seeded by
    // the flush that connecting armed.
    let spawned = spawned_outbound(crate::outbound::OutboundMailbox::Unbounded).await;
    let (_page, mut inbox, _connection) = spawned.handle.register();
    seed_baselines(&spawned).await;
    let before = spawned.handle.flushes();

    // When a title is written — the terminal's rename, with no event.
    spawned
        .state
        .write()
        .session
        .get_mut(&spawned.session_id)
        .expect("the session is loaded")
        .set_title("renamed by the terminal".to_owned());
    await_next_flush(&spawned.handle).await;

    // Then exactly one flush ran, and the page holds the new title.
    assert_eq!(
        spawned.handle.flushes(),
        before + 1,
        "one write must arm exactly one flush"
    );
    let mut titles = Vec::new();
    while let Ok(frame) = inbox.try_recv() {
        if let jinn_webui2_msg::ServerMsg::Title(body) = frame {
            titles.push(body.title);
        }
    }
    assert_eq!(titles, ["renamed by the terminal".to_owned()]);
    spawned.shutdown();
}

/// A burst of writes inside one window is one flush.
///
/// The debounce: a token fan-out or a prune burst is many writes in a few
/// milliseconds, and each must not cost a flush. The first write arms;
/// the rest land before the window ends and are absorbed by that flush.
#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_of_writes_inside_a_window_is_one_flush() {
    // Given a spawned actor with no write pending.
    let spawned = spawned_outbound(crate::outbound::OutboundMailbox::Unbounded).await;
    seed_baselines(&spawned).await;
    let before = spawned.handle.flushes();

    // When twenty writes land back to back.
    for i in 0..20 {
        spawned
            .state
            .write()
            .session
            .get_mut(&spawned.session_id)
            .expect("the session is loaded")
            .set_title(format!("burst {i}"));
    }
    await_next_flush(&spawned.handle).await;

    // Then one flush ran for all of them.
    assert_eq!(
        spawned.handle.flushes(),
        before + 1,
        "a burst inside one window must be one flush"
    );
    spawned.shutdown();
}

/// A write is on a page within one window.
///
/// The bound the periodic tick gave: a change was on the wire within
/// 150 ms of being written. The window-aligned flush keeps it — a write
/// waits only for the remainder of the window it landed in, never a whole
/// window on top.
#[rstest::rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_reaches_the_page_within_one_window() {
    // Given a spawned actor with a page connected, its baselines seeded.
    let spawned = spawned_outbound(crate::outbound::OutboundMailbox::Unbounded).await;
    let (_page, mut inbox, _connection) = spawned.handle.register();
    seed_baselines(&spawned).await;

    // When a title is written, and we wait one window plus scheduling slack.
    spawned
        .state
        .write()
        .session
        .get_mut(&spawned.session_id)
        .expect("the session is loaded")
        .set_title("prompt".to_owned());
    let bound = crate::outbound::FLUSH_INTERVAL + std::time::Duration::from_millis(50);
    let arrived = tokio::time::timeout(bound, async {
        loop {
            match inbox.try_recv() {
                Ok(jinn_webui2_msg::ServerMsg::Title(_)) => break,
                Ok(_) => {}
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
    })
    .await;

    // Then the title frame landed inside the window.
    assert!(arrived.is_ok(), "the page must be told within one window");
    spawned.shutdown();
}

/// What one flood run observed.
struct Flood {
    /// When the last publish returned.
    finished_at: std::time::Instant,
    /// When the held state lock was released.
    released_at: std::time::Instant,
    /// How long the flood took, start to last publish.
    duration: std::time::Duration,
    /// Whether the flood finished inside `FLOOD_DEADLINE`.
    completed: bool,
}

/// Runs the burst against a spawned outbound actor with the state lock
/// held, releasing the lock from an independent OS thread at `RELEASE_AT`
/// so a parked publisher resumes and completes normally. The two cases are
/// told apart by comparing `finished_at` with `released_at`, so the result
/// does not depend on how fast the machine publishes. Never cancels a
/// publish mid-send: a cancelled kanal sender inside trouper's broadcast
/// orphans the actor's wake and keeps the test runtime alive.
async fn time_flood(mailbox: crate::outbound::OutboundMailbox) -> Flood {
    let spawned = spawned_outbound(mailbox).await;
    // The hold is released on its own OS thread at RELEASE_AT. Nothing the
    // test runtime owns can strand it: a tokio-owned releaser is dropped
    // with the runtime, and the lock thread would then block the multi-
    // thread runtime's own drop forever. The thread records the instant it
    // released, which is the line both cases are judged against.
    let released_at = Arc::new(parking_lot::Mutex::new(None));
    let release_thread = hold_state_lock(spawned.state.clone(), RELEASE_AT, &released_at);
    // A flush is armed as the hold begins, so the reconcile parks on the
    // held lock for the rest of it. The flush is write-driven now — no
    // tick fires on its own — so this is what puts the actor in the
    // parked state the burst then arrives against.
    spawned
        .handle
        .deps_bus()
        .publish(crate::outbound::StateWritten)
        .await;
    let burst = override_burst(&spawned.session_id, BURST);

    let started = std::time::Instant::now();
    let published = tokio::time::timeout(FLOOD_DEADLINE, flood(&spawned, burst)).await;
    let finished_at = std::time::Instant::now();
    let duration = started.elapsed();

    spawned.shutdown();
    release_thread.join().expect("the lock thread exits");
    let released_at = released_at
        .lock()
        .expect("the lock thread recorded its release before exiting");

    Flood {
        finished_at,
        released_at,
        duration,
        completed: published.is_ok(),
    }
}

/// Holds the state write lock on a dedicated OS thread for `hold`, then
/// releases it, records the release instant in `released_at`, and exits.
/// The actor's reconcile takes the read lock, so this is what parks it.
/// Returns the thread so the test can join it.
fn hold_state_lock(
    state: State,
    hold: std::time::Duration,
    released_at: &Arc<parking_lot::Mutex<Option<std::time::Instant>>>,
) -> std::thread::JoinHandle<()> {
    let released_at = Arc::clone(released_at);
    std::thread::spawn(move || {
        {
            let _guard = state.write();
            std::thread::sleep(hold);
        }
        *released_at.lock() = Some(std::time::Instant::now());
    })
}

/// Publishes the burst paced so it spans at least one flush tick.
///
/// The pause is a wall-clock busy-yield, never `tokio::time::sleep`. The
/// tick's reconcile parks a worker *synchronously* on the held state lock,
/// and a tokio timer sleeping across that park is starved with it: the
/// 2 ms sleep at event 0 then takes the whole 500 ms hold, and the test
/// measures the timer, not the publisher. A busy-yield reads the clock
/// and yields the task — it needs no timer driver, so no parked worker
/// can stretch it. Yielding every event would make scheduler overhead
/// dominate; pace every `PACE_EVERY` events instead.
async fn flood(spawned: &SpawnedOutbound, burst: Vec<ContextOverrideChanged>) {
    for (n, event) in burst.into_iter().enumerate() {
        spawned.services.bus.publish(event).await;
        if n % PACE_EVERY == 0 {
            busy_yield(PACE).await;
        }
    }
}

/// Spins on the wall clock for `pause`, yielding the task each round so
/// the publisher's own worker stays available to the runtime.
async fn busy_yield(pause: std::time::Duration) {
    let until = std::time::Instant::now() + pause;
    while std::time::Instant::now() < until {
        tokio::task::yield_now().await;
    }
}

#[rstest::rstest]
#[test]
fn an_override_burst_reconciles_once_per_tick() {
    // Given a session with three entries, a connected page, and 50
    // override events arriving inside one tick.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("one"));
    push(&h.state, ChatEntry::user("two"));
    push(&h.state, ChatEntry::user("three"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let mut dirty = std::collections::HashSet::new();

    // When 50 events mark the session dirty.
    for event in override_burst(&active_id(&h.state), 50) {
        crate::outbound::context_override_changed(&mut dirty, &h.handle, &event);
    }

    // Then exactly one session is queued for one reconcile — the set
    // collapsed the burst.
    assert_eq!(dirty.len(), 1);
}

#[rstest::rstest]
#[test]
fn a_single_override_still_reconciles() {
    // Given a page holding one entry.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    push(&h.state, ChatEntry::user("before"));
    crate::outbound::reconcile(&h.handle, &active_id(&h.state));
    let _ = drain(&mut inbox);
    let entry_id = h.state.read().session.active_session().history()[0]
        .id
        .clone();

    // When one override changes and the tick drains.
    h.state
        .write()
        .session
        .active_session_mut()
        .set_entry_context_override_by_id(&entry_id, ContextOverride::ForcedExclude);
    override_change_reaches_page(
        &h.handle,
        &ContextOverrideChanged {
            session_id: active_id(&h.state),
            entry_id: entry_id.clone(),
        },
    );

    // Then exactly one upsert reaches the page.
    let frames = drain(&mut inbox);
    assert!(matches!(frames.as_slice(), [ServerMsg::EntryUpsert(_)]));
}

#[rstest::rstest]
#[test]
fn an_override_after_the_tick_marks_dirty_again() {
    // Given a tick has just drained the dirty set.
    let h = harness();
    let mut dirty = std::collections::HashSet::new();
    crate::outbound::context_override_changed(
        &mut dirty,
        &h.handle,
        &ContextOverrideChanged {
            session_id: active_id(&h.state),
            entry_id: ChatEntryId::new(),
        },
    );
    let drained = std::mem::take(&mut dirty);
    assert_eq!(drained.len(), 1);

    // When a later event arrives for the same session.
    crate::outbound::context_override_changed(
        &mut dirty,
        &h.handle,
        &ContextOverrideChanged {
            session_id: active_id(&h.state),
            entry_id: ChatEntryId::new(),
        },
    );

    // Then it is queued again — draining does not silence the session.
    assert_eq!(dirty.len(), 1);
}

#[rstest::rstest]
#[test]
fn a_settled_hold_that_sent_the_message_reaches_the_page_with_no_reason() {
    // Given a page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);

    // When the session's message hold settles with the message sent.
    crate::outbound::hold_ended(
        &h.handle,
        &jinn_chat_input_msg::MessageHoldEnded {
            session_id: id.clone(),
            error: None,
        },
    );

    // Then the page receives one hold-ended frame for it, with no reason.
    let frames = drain(&mut inbox);
    let [ServerMsg::HoldEnded(body)] = frames.as_slice() else {
        panic!("one hold-ended frame expected, got {frames:?}");
    };
    assert_eq!(body.session_id, id);
    assert_eq!(body.error, None);
}

#[rstest::rstest]
#[test]
fn a_settled_hold_that_aborted_reaches_the_page_with_the_reason() {
    // Given a page.
    let h = harness();
    let (_id, mut inbox, _connection) = h.handle.register();
    let id = active_id(&h.state);

    // When the session's message hold settles with nothing sent.
    crate::outbound::hold_ended(
        &h.handle,
        &jinn_chat_input_msg::MessageHoldEnded {
            session_id: id.clone(),
            error: Some("hook refused".to_owned()),
        },
    );

    // Then the frame carries the reason, for the page to show.
    let frames = drain(&mut inbox);
    let [ServerMsg::HoldEnded(body)] = frames.as_slice() else {
        panic!("one hold-ended frame expected, got {frames:?}");
    };
    assert_eq!(body.error.as_deref(), Some("hook refused"));
}

// ---------------------------------------------------------------------------
// Session profiles
// ---------------------------------------------------------------------------

/// A saved profile called `name`, on the "dear" model, carrying every key a
/// load needs and a tool filter naming `bash`.
fn profile_entry(name: &str, model: &str) -> jinn_preferences_config::schemas::ProfileEntryConfig {
    jinn_preferences_config::schemas::ProfileEntryConfig {
        name: name.to_owned(),
        model: Some(ModelSelection::Single(model.to_owned())),
        persona_name: Some("coding-assistant".to_owned()),
        system_template: Some("behavioral".to_owned()),
        tool_filter: Some(jinn_core_types::NameFilter {
            mode: jinn_core_types::FilterMode::Allow,
            names: std::collections::BTreeSet::from(["bash".to_owned()]),
        }),
        ..Default::default()
    }
}

/// A harness with the given profiles saved in `jinn.toml`, two tools in the
/// registry, and the active session on a real model.
fn harness_with_profiles(profiles: &[&'static str]) -> Harness {
    let h = harness_seeded(
        empty_providers(),
        &Seed {
            profiles: profiles.to_vec(),
            tools: vec![
                ("bash", "Runs a command."),
                ("read_image", "Reads an image."),
            ],
            ..Seed::default()
        },
    );
    h.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single("openrouter/a/other".to_owned()));
    h
}

/// The one profile result a reply carries.
fn profile_result(reply: &crate::protocol::Reply) -> &jinn_webui2_msg::ProfileResultBody {
    let [ServerMsg::ProfileResult(body)] = reply.frames.as_slice() else {
        unreachable!("one profile_result frame expected: {reply:?}");
    };
    body
}

/// The names of every profile saved in the harness's `jinn.toml`.
fn saved_profile_names(h: &Harness) -> Vec<String> {
    jinn_profiles_msg::store::read(h.handle.config())
        .expect("the test config's profile list parses")
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn profile_rows_list_every_saved_profile() {
    // Given two saved profiles.
    let h = harness_with_profiles(&["review", "bare"]);

    // When the page asks for the picker's rows.
    let reply = dispatch(
        ClientMsg::ProfileRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then both are listed, in the saved order.
    let [ServerMsg::ProfileRows(body)] = reply.frames.as_slice() else {
        unreachable!("one profile_rows frame expected: {reply:?}");
    };
    let names: Vec<&str> = body.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["review", "bare"]);
}

#[rstest::rstest]
#[tokio::test]
async fn profile_rows_match_the_shared_filter() {
    // Given two saved profiles whose names share no letter run.
    let h = harness_with_profiles(&["review", "bare"]);

    // When the page asks for the rows matching `rev`.
    let reply = dispatch(
        ClientMsg::ProfileRows {
            filter: "rev".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then only the one that matches is listed.
    let [ServerMsg::ProfileRows(body)] = reply.frames.as_slice() else {
        unreachable!("one profile_rows frame expected: {reply:?}");
    };
    assert_eq!(body.rows.len(), 1);
    assert_eq!(body.rows[0].name, "review");
}

#[rstest::rstest]
#[tokio::test]
async fn profile_rows_mark_the_sessions_profile_active() {
    // Given a saved profile, and a session last loaded from it.
    let h = harness_with_profiles(&["review"]);
    h.state
        .write()
        .session
        .active_session_mut()
        .set_profile_name(Some("review".to_owned()));

    // When the page asks for the rows.
    let reply = dispatch(
        ClientMsg::ProfileRows {
            filter: String::new(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then that profile is marked active.
    let [ServerMsg::ProfileRows(body)] = reply.frames.as_slice() else {
        unreachable!("one profile_rows frame expected: {reply:?}");
    };
    assert!(body.rows[0].is_active);
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_writes_the_session_and_records_its_name() {
    // Given a saved profile and a session on none of it.
    let h = harness_with_profiles(&["review"]);

    // When the page loads it.
    say(
        &h,
        ClientMsg::LoadProfile {
            name: "review".to_owned(),
        },
    )
    .await;

    // Then the session carries the profile's persona, tools, and name.
    let guard = h.state.read();
    let session = guard.session.active_session();
    assert_eq!(session.profile().persona_name, "coding-assistant");
    let filter = session
        .tool_filter()
        .expect("the profile carries a tool filter");
    assert_eq!(
        filter.names.iter().map(String::as_str).collect::<Vec<_>>(),
        ["bash"]
    );
    assert_eq!(session.profile_name(), Some("review"));
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_publishes_the_model_and_template_switches() {
    // Given a saved profile on another model.
    let h = harness_with_profiles(&["review"]);

    // When the page loads it.
    say(
        &h,
        ClientMsg::LoadProfile {
            name: "review".to_owned(),
        },
    )
    .await;

    // Then both switches are published, and the session is persisted.
    let names = h.audit.names();
    assert!(names.iter().any(|name| name == "ProviderSwitch"));
    assert!(names.iter().any(|name| name == "SetSystemTemplate"));
    assert!(names.iter().any(|name| name == "MarkSessionInteracted"));
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_answers_with_no_refusal() {
    // Given a saved profile.
    let h = harness_with_profiles(&["review"]);

    // When the page loads it.
    let reply = dispatch(
        ClientMsg::LoadProfile {
            name: "review".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer says the load stood.
    let body = profile_result(&reply);
    assert_eq!(body.request, "load");
    assert_eq!(body.message, "");
}

#[rstest::rstest]
#[tokio::test]
async fn loading_an_unsaved_profile_is_refused_with_nothing_written() {
    // Given no saved profiles, and a session on a known persona.
    let h = harness_with_profiles(&[]);
    let persona = h
        .state
        .read()
        .session
        .active_session()
        .profile()
        .persona_name
        .clone();

    // When the page loads a profile that does not exist.
    let reply = dispatch(
        ClientMsg::LoadProfile {
            name: "ghost".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer says so, and the session is untouched.
    let body = profile_result(&reply);
    assert_eq!(body.request, "load");
    assert_eq!(body.message, "no saved profile named \"ghost\"");
    let guard = h.state.read();
    assert_eq!(
        guard.session.active_session().profile().persona_name,
        persona
    );
    assert_eq!(guard.session.active_session().profile_name(), None);
}

#[rstest::rstest]
#[tokio::test]
async fn saving_writes_the_sessions_settings_under_the_name() {
    // Given a session on a real model, with the registry's two tools.
    let h = harness_with_profiles(&[]);

    // When the page saves it as `mine`.
    say(
        &h,
        ClientMsg::SaveProfile {
            name: "mine".to_owned(),
        },
    )
    .await;

    // Then the saved profile carries the session's model and both tools.
    let saved = jinn_profiles_msg::store::read(h.handle.config()).expect("the list parses");
    let [entry] = saved.as_slice() else {
        unreachable!("one profile expected: {saved:?}");
    };
    assert_eq!(entry.name, "mine");
    assert_eq!(
        entry.model,
        Some(ModelSelection::Single("openrouter/a/other".to_owned()))
    );
    let tools = entry
        .tool_filter
        .as_ref()
        .expect("tools are always captured");
    assert_eq!(
        tools.names.iter().collect::<Vec<_>>(),
        vec!["bash", "read_image"]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn saving_keeps_every_other_saved_profile() {
    // Given two saved profiles.
    let h = harness_with_profiles(&["review", "bare"]);

    // When the page saves a third.
    say(
        &h,
        ClientMsg::SaveProfile {
            name: "mine".to_owned(),
        },
    )
    .await;

    // Then all three are saved.
    let mut names = saved_profile_names(&h);
    names.sort();
    assert_eq!(names, vec!["bare", "mine", "review"]);
}

#[rstest::rstest]
#[tokio::test]
async fn saving_over_an_existing_name_replaces_it() {
    // Given one saved profile, `review`, on the "dear" model.
    let h = harness_with_profiles(&["review"]);

    // When the page saves the session, on another model, as `review`.
    say(
        &h,
        ClientMsg::SaveProfile {
            name: "review".to_owned(),
        },
    )
    .await;

    // Then one profile of that name is saved, and it carries the session's model.
    assert_eq!(saved_profile_names(&h), vec!["review"]);
    let saved = jinn_profiles_msg::store::read(h.handle.config()).expect("the list parses");
    assert_eq!(
        saved[0].model,
        Some(ModelSelection::Single("openrouter/a/other".to_owned()))
    );
}

#[rstest::rstest]
#[tokio::test]
async fn saving_a_blank_name_is_refused_with_nothing_written() {
    // Given no saved profiles.
    let h = harness_with_profiles(&[]);

    // When the page saves under a blank name.
    let reply = dispatch(
        ClientMsg::SaveProfile {
            name: "   ".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer says so, and nothing was written.
    let body = profile_result(&reply);
    assert_eq!(body.request, "save");
    assert_eq!(body.message, "the profile needs a name");
    assert_eq!(saved_profile_names(&h), Vec::<String>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn saving_a_session_with_no_model_is_refused_with_nothing_written() {
    // Given a session still on the no-provider placeholder.
    let h = harness();
    h.state
        .write()
        .session
        .active_session_mut()
        .set_model(ModelSelection::Single(
            jinn_core_types::NO_PROVIDER_ID.to_owned(),
        ));

    // When the page saves it.
    let reply = dispatch(
        ClientMsg::SaveProfile {
            name: "mine".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer says why, and nothing was written.
    let body = profile_result(&reply);
    assert_eq!(body.request, "save");
    assert_eq!(
        body.message,
        "this session has no model to save — pick a model first"
    );
    assert_eq!(saved_profile_names(&h), Vec::<String>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn deleting_a_profile_keeps_every_other_one() {
    // Given two saved profiles.
    let h = harness_with_profiles(&["review", "bare"]);

    // When the page deletes one.
    say(
        &h,
        ClientMsg::DeleteProfile {
            name: "review".to_owned(),
        },
    )
    .await;

    // Then only the other is saved.
    assert_eq!(saved_profile_names(&h), vec!["bare"]);
}

#[rstest::rstest]
#[tokio::test]
async fn deleting_answers_with_the_rows_that_remain() {
    // Given two saved profiles.
    let h = harness_with_profiles(&["review", "bare"]);

    // When the page deletes one.
    let reply = dispatch(
        ClientMsg::DeleteProfile {
            name: "review".to_owned(),
        },
        &h.handle,
        &h.jump_cancelled,
    )
    .await;

    // Then the answer lists only the other, with no refusal.
    let body = profile_result(&reply);
    assert_eq!(body.request, "delete");
    assert_eq!(body.message, "");
    assert_eq!(body.rows.len(), 1);
    assert_eq!(body.rows[0].name, "bare");
}

#[rstest::rstest]
#[tokio::test]
async fn the_session_header_carries_the_sessions_profile_name() {
    // Given a session last loaded from a profile.
    let page = connected_page();
    page.state
        .write()
        .session
        .active_session_mut()
        .set_profile_name(Some("review".to_owned()));

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &page.handle,
        &page.jump_cancelled,
    )
    .await;

    // Then the header names the profile, so the bar is whole on arrival.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.profile_name, "review");
}

#[rstest::rstest]
#[tokio::test]
async fn a_profile_name_that_changes_alone_is_pushed_to_the_page() {
    // Given a connected page on a session naming no profile, with an idle
    // tick having run so the baseline is seeded.
    let mut page = connected_page();
    let _ = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &page.handle,
        &page.jump_cancelled,
    )
    .await;
    flush_frames(&mut page);

    // When the session is loaded from a profile, changing nothing else, and
    // a tick runs.
    page.state
        .write()
        .session
        .active_session_mut()
        .set_profile_name(Some("review".to_owned()));
    let frames = flush_frames(&mut page);

    // Then one status frame is pushed, and it carries the name.
    let [ServerMsg::ContextUsage(body)] = frames.as_slice() else {
        unreachable!("one status frame expected, got {frames:?}");
    };
    assert_eq!(body.profile_name, "review");
}

#[rstest::rstest]
#[tokio::test]
async fn the_session_header_carries_no_name_for_a_session_on_no_profile() {
    // Given a session that names no profile.
    let page = connected_page();

    // When a page connects holding nothing.
    let reply = dispatch(
        ClientMsg::Hello {
            last_entry_id: None,
            revision: None,
        },
        &page.handle,
        &page.jump_cancelled,
    )
    .await;

    // Then the header's name is empty, so the bar shows none.
    let (_, meta, _) = snapshot_parts(&reply.frames);
    assert_eq!(meta.profile_name, "");
}
