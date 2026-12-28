//! The message hold, through the session actor.
//!
//! Every test here runs the real gate and the real settle path; only the
//! child process is replaced, by a recording runner whose replies each test
//! answers by hand — so a hold stays open exactly as long as a test needs.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code"
)]

use std::sync::Arc;

use jinn_chat_input_msg::{EnqueueUserMessage, MessageHoldBegan, MessageHoldEnded};
use jinn_kernel::common::services::BusAudit;
use jinn_kernel::protocol::{ChatEntry, ChatEntryKind};
use jinn_skills_msg::{Skill, SkillSource};
use jinn_slices::PhaseView;
use jinn_turn_coordinator_msg::DispatchPrepared;

use super::runner::{HookRun, RecordingHookRunner};
use super::{
    HookLandPosition, HookLandRequest, HookReply, MessageHoldSettled, SessionPersistenceActor,
};

const ONE_HOOK: &str =
    "[[hooks]]\nevent = \"user_prompt_submit\"\ncommand = \"choose-skills\"\ntimeout_secs = 0\n";
const TWO_HOOKS: &str = "[[hooks]]\nevent = \"user_prompt_submit\"\ncommand = \"a\"\n\n\
                        [[hooks]]\nevent = \"user_prompt_submit\"\ncommand = \"b\"\n";

/// An actor with `config`'s hooks and a recording runner.
async fn actor_with_hooks(
    config: &str,
) -> (SessionPersistenceActor, BusAudit, Arc<RecordingHookRunner>) {
    let (mut actor, audit) = super::super::helpers::test_actor_recording().await;
    // The composer's cell, so the held presentation is observable.
    {
        let slices = jinn_slices::Slices::new();
        jinn_cell_catalog::register_all_cells(&slices);
        actor.state.read().session.attach_slices(slices);
    }
    actor.services.config = jinn_config::testutil::config_layer(config);
    let runner = Arc::new(RecordingHookRunner::default());
    actor.hook_runner = runner.clone();
    (actor, audit, runner)
}

fn human(session_id: &jinn_core_types::SessionId, text: &str) -> EnqueueUserMessage {
    EnqueueUserMessage::human(session_id.clone(), ChatEntry::user(text))
}

fn machine(session_id: &jinn_core_types::SessionId, text: &str) -> EnqueueUserMessage {
    EnqueueUserMessage::machine(session_id.clone(), ChatEntry::user(text))
}

fn session_id(actor: &SessionPersistenceActor) -> jinn_core_types::SessionId {
    actor.state.read().session.active_session_id().clone()
}

fn history_kinds(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
) -> Vec<&'static str> {
    let guard = actor.state.read();
    guard
        .session
        .get(id)
        .expect("session")
        .history()
        .iter()
        .map(|entry| match &entry.kind {
            ChatEntryKind::User { .. } => "User",
            ChatEntryKind::Error(_) => "Error",
            ChatEntryKind::ToolCall { .. } => "ToolCall",
            ChatEntryKind::ToolResult { .. } => "ToolResult",
            ChatEntryKind::Assistant(_) => "Assistant",
            ChatEntryKind::Transient(_) => "Transient",
            ChatEntryKind::System(_) => "System",
            _ => "Other",
        })
        .collect()
}

fn history_len(actor: &SessionPersistenceActor, id: &jinn_core_types::SessionId) -> usize {
    let guard = actor.state.read();
    guard.session.get(id).expect("session").history().len()
}

/// The display text and pin state of the history entry at `index`.
fn user_entry_at(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
    index: usize,
) -> (String, Option<jinn_core_types::PinPosition>) {
    let guard = actor.state.read();
    match &guard.session.get(id).expect("session").history()[index].kind {
        ChatEntryKind::User { display, .. } => (
            display.clone(),
            guard.session.get(id).expect("session").history()[index].pin_position,
        ),
        other => panic!("expected a user entry at {index}, found {other:?}"),
    }
}

/// A landed-entry request whose position is `before`, as every one is today.
fn land(text: &str, pinned: bool) -> HookLandRequest {
    HookLandRequest {
        text: text.to_owned(),
        pinned,
        position: HookLandPosition::Before,
    }
}

fn phase(actor: &SessionPersistenceActor, id: &jinn_core_types::SessionId) -> PhaseView {
    let guard = actor.state.read();
    guard.session.get(id).expect("session").phase()
}

/// Waits for the spawned hook task to hand its `MessageHoldSettled` to the
/// bus, then delivers it to the actor the way the actor runtime would.
///
/// The recording bus captures publishes rather than routing them, so the
/// harness plays the one hop the real system makes for free. `delivered`
/// counts the settles this test has already delivered, so a test that
/// settles two holds delivers each one once.
async fn settle(actor: &SessionPersistenceActor, audit: &BusAudit, delivered: &mut usize) {
    let settled = loop {
        let all = audit.of_type::<MessageHoldSettled>();
        if all.len() > *delivered {
            let next = all[*delivered].clone();
            *delivered += 1;
            break next;
        }
        tokio::time::sleep(std::time::Duration::from_millis(4)).await;
    };
    actor.on_message_hold_settled(&settled).await;
    // The proceed path hands a prepared turn to the coordinator; the
    // entry lands through its bridge command, as it does on the bus.
    crate::session_actor::helpers::deliver_bridge(actor, audit).await;
}

/// Writes a skill to a temp dir and registers it as the session discovered it.
fn discover_skill(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
    name: &str,
    body: &str,
) -> jinn_testutil::JinnTempDir {
    let tmp = jinn_testutil::tempdir();
    let skill_dir = tmp
        .path
        .join_all([".agents", "skills", name])
        .expect("temp root joins a bare name");
    std::fs::create_dir_all(&skill_dir).expect("create skill dir");
    let skill_file = skill_dir.join("SKILL.md").expect("join");
    std::fs::write(
        &skill_file,
        format!("---\nname: {name}\ndescription: Reviews code.\n---\n{body}\n"),
    )
    .expect("write skill");
    actor.state.with_session(|view| {
        view.session
            .map()
            .get_or_create(id)
            .set_discovered_skills(vec![Skill {
                name: name.to_owned(),
                description: "Reviews code.".to_owned(),
                body: String::new(),
                file_path: skill_file,
                base_dir: skill_dir,
                source: SkillSource::Project {
                    dir: tmp.path.clone(),
                },
            }]);
    });
    tmp
}

/// Registers a skill beside the ones the session already discovered, as the
/// scan would find another in the same tree. The skill's file lives under
/// `dir`, the temp tree an earlier [`discover_skill`] made.
fn add_discovered_skill(
    actor: &SessionPersistenceActor,
    dir: &jinn_testutil::JinnTempDir,
    id: &jinn_core_types::SessionId,
    name: &str,
    description: &str,
) {
    let skill_dir = dir
        .path
        .join_all([".agents", "skills", name])
        .expect("temp root joins a bare name");
    std::fs::create_dir_all(&skill_dir).expect("create skill dir");
    let skill_file = skill_dir.join("SKILL.md").expect("join");
    std::fs::write(
        &skill_file,
        format!("---\nname: {name}\ndescription: {description}\n---\n"),
    )
    .expect("write skill");
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(id);
        let mut skills = session.discovered_skills().to_vec();
        skills.push(Skill {
            name: name.to_owned(),
            description: description.to_owned(),
            body: String::new(),
            file_path: skill_file,
            base_dir: skill_dir,
            source: SkillSource::Project {
                dir: dir.path.clone(),
            },
        });
        session.set_discovered_skills(skills);
    });
}

/// The stdin the first hook run received, as JSON.
async fn stdin_of_first_run(runner: &RecordingHookRunner) -> serde_json::Value {
    serde_json::from_str(&runner.request(0).await.stdin_json()).expect("json")
}

/// The names under an array key of the hook's stdin.
fn names_of(stdin: &serde_json::Value, key: &str) -> Vec<String> {
    stdin[key]
        .as_array()
        .unwrap_or_else(|| panic!("`{key}` is an array"))
        .iter()
        .map(|name| {
            name.as_str()
                .unwrap_or_else(|| panic!("`{key}` holds strings"))
                .to_owned()
        })
        .collect()
}

/// Registers built-in tools under the names given, as the orchestrator
/// would for a session: the registry the session's prompt reads.
fn register_tools(actor: &SessionPersistenceActor, names: &[&str]) {
    let cell = actor
        .state
        .read()
        .tool_registry()
        .expect("registry cell attached");
    cell.update(|registry| {
        for name in names {
            registry.global.insert(
                (*name).to_owned(),
                jinn_core_types::ToolDefinition {
                    name: (*name).to_owned(),
                    description: String::new(),
                    parameters: serde_json::json!({}),
                    prompt_snippet: None,
                    prompt_guidelines: vec![],
                    server_tool_type: None,
                },
            );
        }
    });
}

/// Registers one tool the named MCP server contributes, the way a connected
/// server registers its tools: under the session, not globally.
fn register_session_tool(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
    name: &str,
) {
    let cell = actor
        .state
        .read()
        .tool_registry()
        .expect("registry cell attached");
    cell.update(|registry| {
        registry.session.entry(id.clone()).or_default().insert(
            name.to_owned(),
            jinn_core_types::ToolDefinition {
                name: name.to_owned(),
                description: String::new(),
                parameters: serde_json::json!({}),
                prompt_snippet: None,
                prompt_guidelines: vec![],
                server_tool_type: None,
            },
        );
    });
}

/// Registers one tool that only `openrouter` can run.
fn register_openrouter_only_tool(actor: &SessionPersistenceActor, name: &str) {
    let cell = actor
        .state
        .read()
        .tool_registry()
        .expect("registry cell attached");
    cell.update(|registry| {
        registry.global.insert(
            name.to_owned(),
            jinn_core_types::ToolDefinition {
                name: name.to_owned(),
                description: String::new(),
                parameters: serde_json::json!({}),
                prompt_snippet: None,
                prompt_guidelines: vec![],
                server_tool_type: Some(jinn_core_types::ServerToolType::OpenrouterWebSearch),
            },
        );
    });
}

/// The session's model, as `provider/model`: the provider gate reads its prefix.
fn set_session_model(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
    model: &str,
) {
    actor.state.with_session(|view| {
        view.session.map().get_or_create(id).set_model(
            jinn_core_types::ModelSelection::from_single(model.to_owned()),
        );
    });
}

/// Puts a skill's body in history the way a load does: its `skill` call and
/// the pinned result beside it.
async fn pin_skill_body(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
    name: &str,
) {
    let skill = actor
        .state
        .read()
        .session
        .get(id)
        .expect("session")
        .discovered_skills()
        .iter()
        .find(|skill| skill.name == name)
        .cloned()
        .expect("the skill is discovered");
    let call_id = jinn_core_types::ToolCallId::from(format!("pin_{name}"));
    let result = jinn_tools::skill::load_skill_result(&call_id, "skill", &skill)
        .await
        .expect("the skill loads");
    let mut result_entry = ChatEntry::tool_result(
        call_id.clone(),
        "skill",
        result.content,
        jinn_kernel::protocol::ToolResultStatus::Success,
    );
    result_entry.pin_position = Some(jinn_core_types::PinPosition::Relative);
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(id);
        session.push_entry(ChatEntry::tool_call(
            call_id,
            "skill",
            serde_json::json!({ "name": name }).to_string(),
        ));
        session.push_entry(result_entry);
    });
}

/// How many pinned skill bodies in history carry the given skill's name.
fn pinned_bodies_of(
    actor: &SessionPersistenceActor,
    id: &jinn_core_types::SessionId,
    name: &str,
) -> usize {
    actor
        .state
        .read()
        .session
        .get(id)
        .expect("session")
        .history()
        .iter()
        .filter(|entry| {
            matches!(
                &entry.kind,
                ChatEntryKind::ToolResult { name: tool, content, .. }
                    if tool == "skill" && content.starts_with(&format!("<skill name=\"{name}\""))
            )
        })
        .count()
}

/// The hook config with one `[mcp.<name>]` table added.
fn with_mcp_server(hooks: &str, name: &str) -> String {
    format!("{hooks}\n[mcp.{name}]\ncommand = \"some-server\"\n")
}

#[rstest::rstest]
#[tokio::test]
async fn a_held_message_is_not_in_history_until_every_hook_replies() {
    // Given an actor with one hook, and a human-typed message on hold.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook has not yet replied.

    // Then nothing is in history, and the phase is Idle.
    assert_eq!(history_len(&actor, &id), 0);
    assert_eq!(phase(&actor, &id), PhaseView::Idle);
}

#[rstest::rstest]
#[tokio::test]
async fn the_hold_publishes_no_working_state_and_no_phase_change() {
    let mut delivered = 0;
    // Given an actor with one hook.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);

    // When a human-typed message is held, and the hook then proceeds.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;
    let working_during_hold = audit.of_type::<jinn_session_msg::WorkStateChanged>().len();
    let phase_changes_during_hold = audit
        .of_type::<jinn_session_msg::SessionPhaseChanged>()
        .len();
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;

    // Then during the hold no working state was announced and no phase
    // changed — the only such messages come after the hooks replied.
    assert_eq!(working_during_hold, 0);
    assert_eq!(phase_changes_during_hold, 0);
    assert_eq!(audit.of_type::<MessageHoldBegan>().len(), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn an_unmarked_message_spawns_no_child() {
    // Given an actor with one hook.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);

    // When enqueuing a machine-written message.
    actor
        .handle_enqueue_user_message(&machine(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // Then no hook ran, and the message took today's path.
    assert_eq!(runner.arrived(), 0);
    assert_eq!(history_len(&actor, &id), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn a_message_with_no_hook_configured_is_not_held() {
    // Given an actor with no hooks at all.
    let (actor, audit, runner) = actor_with_hooks("").await;
    let id = session_id(&actor);

    // When enqueuing a human-typed message.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // Then no hook ran, and the message took today's path.
    assert_eq!(runner.arrived(), 0);
    assert_eq!(history_len(&actor, &id), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn a_proceeding_hook_sends_the_message_through_todays_path() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook replies with an empty stdout (proceed).
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the message is dispatched exactly as an unhooked one is.
    assert_eq!(history_kinds(&actor, &id), vec!["User"]);
    assert_eq!(
        audit
            .of_type::<jinn_inference_msg::SendToLlmProvider>()
            .len(),
        1,
        "the message reached the provider"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_proceeding_hook_releases_the_composer() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook replies proceed.
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the composer is no longer held: the box left the HOOK state.
    assert!(!composer_held(&actor, &id));
}

#[rstest::rstest]
#[tokio::test]
async fn an_aborting_hook_releases_the_composer() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook aborts.
    runner
        .answer(0, HookRun::Abort("not here".to_owned()))
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the composer is no longer held: the box left the HOOK state.
    assert!(!composer_held(&actor, &id));
}

#[rstest::rstest]
#[tokio::test]
async fn the_hook_sees_the_prompt_the_session_and_the_skills() {
    // Given a session that discovered a skill.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "review this"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // When the hook's request arrives.
    let request = runner.request(0).await;

    // Then its stdin carries the prompt, the session, and the skills.
    let stdin: serde_json::Value = serde_json::from_str(&request.stdin_json()).expect("json");
    assert_eq!(stdin["prompt"], "review this");
    assert_eq!(stdin["session_id"], id.to_string());
    assert_eq!(stdin["hook_event_name"], "UserPromptSubmit");
    assert_eq!(stdin["skills"][0]["name"], "code-review");
    assert_eq!(stdin["enabled_skills"][0], "code-review");
}

#[rstest::rstest]
#[tokio::test]
async fn a_withheld_skill_is_absent_from_enabled_skills() {
    // Given a session that discovered two skills, with a filter withholding
    // one of them.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    add_discovered_skill(&actor, &tmp, &id, "that-voice", "A voice.");
    actor.state.with_session(|view| {
        view.session.map().get_or_create(&id).set_skill_filter(Some(
            jinn_core_types::NameFilter::deny(["that-voice".to_owned()]),
        ));
    });
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // When the hook's request arrives.
    let request = runner.request(0).await;

    // Then the withheld skill is in `skills` and not in `enabled_skills`.
    let stdin: serde_json::Value = serde_json::from_str(&request.stdin_json()).expect("json");
    let skills: Vec<&str> = stdin["skills"]
        .as_array()
        .expect("skills array")
        .iter()
        .map(|skill| skill["name"].as_str().expect("name"))
        .collect();
    let enabled: Vec<&str> = stdin["enabled_skills"]
        .as_array()
        .expect("enabled_skills array")
        .iter()
        .map(|name| name.as_str().expect("name"))
        .collect();
    assert!(skills.contains(&"that-voice"));
    assert!(!enabled.contains(&"that-voice"));
    assert_eq!(enabled, vec!["code-review"]);
}

#[rstest::rstest]
#[tokio::test]
async fn an_aborting_hook_pushes_the_user_entry_and_an_error_and_dispatches_nothing() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook aborts (exit 2, stderr as the reason).
    runner
        .answer(0, HookRun::Abort("not here".to_owned()))
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then history is the user entry followed by an Error entry, and
    // nothing dispatched.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "Error"]);
    assert_eq!(audit.of_type::<DispatchPrepared>().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_failing_hook_aborts_naming_the_cause() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook fails (any other exit, a signal, a timeout).
    runner
        .answer(
            0,
            HookRun::Failed("hook exited with code 1: boom".to_owned()),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the error entry carries the cause, and nothing dispatched.
    let error_text = {
        let guard = actor.state.read();
        match &guard.session.get(&id).expect("session").history()[1].kind {
            ChatEntryKind::Error(text) => text.clone(),
            other => panic!("expected an error entry, found {other:?}"),
        }
    };
    assert_eq!(error_text, "hook exited with code 1: boom");
    assert_eq!(audit.of_type::<DispatchPrepared>().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn replace_text_sends_the_rewritten_message() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "original"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook replaces the text and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                replace_text: Some("rewritten".to_owned()),
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the user entry in history is the replacement.
    let display = {
        let guard = actor.state.read();
        match &guard.session.get(&id).expect("session").history()[0].kind {
            ChatEntryKind::User { display, .. } => display.clone(),
            other => panic!("expected a user entry, found {other:?}"),
        }
    };
    assert_eq!(display, "rewritten");
}

#[rstest::rstest]
#[tokio::test]
async fn a_pin_reply_pins_the_message_at_relative() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook asks to pin the message and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                pin: Some(true),
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the user entry in history is pinned at relative.
    let (_, pin) = user_entry_at(&actor, &id, 0);
    assert_eq!(pin, Some(jinn_core_types::PinPosition::Relative));
}

#[rstest::rstest]
#[tokio::test]
async fn a_land_reply_lands_a_pinned_entry_before_the_message() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook lands one pinned entry and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                land: vec![land("keep this", true)],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then history is the pinned entry, then the unpinned message.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "User"]);
    let (text, pin) = user_entry_at(&actor, &id, 0);
    assert_eq!(text, "keep this");
    assert_eq!(pin, Some(jinn_core_types::PinPosition::Relative));
}

#[rstest::rstest]
#[tokio::test]
async fn a_land_reply_lands_an_unpinned_entry_before_the_message() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook lands one unpinned entry and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                land: vec![land("for now", false)],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the landed entry is unpinned, and the message is too.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "User"]);
    let (_, landed_pin) = user_entry_at(&actor, &id, 0);
    assert_eq!(landed_pin, None);
    let (_, message_pin) = user_entry_at(&actor, &id, 1);
    assert_eq!(message_pin, None);
}

#[rstest::rstest]
#[tokio::test]
async fn a_reply_pinning_the_message_and_landing_an_entry_does_both() {
    let mut delivered = 0;
    // Given a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook pins the message and lands one unpinned entry.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                pin: Some(true),
                land: vec![land("for now", false)],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the landed entry is unpinned, before a message that is pinned.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "User"]);
    let (_, landed_pin) = user_entry_at(&actor, &id, 0);
    assert_eq!(landed_pin, None);
    let (_, message_pin) = user_entry_at(&actor, &id, 1);
    assert_eq!(message_pin, Some(jinn_core_types::PinPosition::Relative));
}

#[rstest::rstest]
#[tokio::test]
async fn an_aborting_hook_lands_no_entry_and_pins_nothing() {
    let mut delivered = 0;
    // Given a held message, and a hook whose earlier reply asked to land
    // one entry and pin the message.
    let (actor, audit, runner) = actor_with_hooks(TWO_HOOKS).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                pin: Some(true),
                land: vec![land("keep this", true)],
                ..HookReply::PROCEED
            }),
        )
        .await;

    // When the second entry aborts the run.
    let second = runner.request(1).await;
    assert_eq!(second.prompt, "hello");
    runner
        .answer(1, HookRun::Abort("not here".to_owned()))
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then history is the user entry and the error alone: nothing landed
    // and nothing was pinned.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "Error"]);
    let (_, pin) = user_entry_at(&actor, &id, 0);
    assert_eq!(pin, None);
}

#[rstest::rstest]
#[tokio::test]
async fn a_failing_skill_load_lands_no_entry_and_pins_nothing() {
    let mut delivered = 0;
    // Given a held message, and a hook that lands an entry, pins the
    // message, and names a skill the session never discovered.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook replies.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                pin: Some(true),
                land: vec![land("keep this", true)],
                load_skills: vec!["never-discovered".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the send aborted: the entry did not land and nothing is pinned.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "Error"]);
    let (_, pin) = user_entry_at(&actor, &id, 0);
    assert_eq!(pin, None);
    assert_eq!(audit.of_type::<DispatchPrepared>().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_hook_written_entry_never_mints_the_session_title() {
    let mut delivered = 0;
    // Given a held message, in a session that has no title yet.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "the real question"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook lands an entry and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                land: vec![land("a hook wrote this", true)],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the session's title is the message's words, not the landed
    // entry's.
    let title = actor
        .state
        .read()
        .session
        .get(&id)
        .expect("session")
        .title()
        .map(ToOwned::to_owned);
    assert_eq!(title.as_deref(), Some("the real question"));
}

#[rstest::rstest]
#[tokio::test]
async fn load_skills_lands_the_skill_tool_result_in_history_before_the_message() {
    let mut delivered = 0;
    // Given a session that discovered a skill, and a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook asks to load the skill and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then history is the skill's call and pinned result, then the message.
    let guard = actor.state.read();
    let history = guard.session.get(&id).expect("session").history();
    assert_eq!(history.len(), 3);
    let ChatEntryKind::ToolResult { name, content, .. } = &history[1].kind else {
        panic!("expected a tool result at index 1");
    };
    assert_eq!(name, "skill");
    assert!(
        content.starts_with("<skill name=\"code-review\""),
        "{content}"
    );
    assert_eq!(
        history[1].pin_position,
        Some(jinn_core_types::PinPosition::Relative)
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_hook_loaded_skill_has_the_skill_tools_shape() {
    // Given a session that discovered a skill, and a held message whose
    // hook loads it.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let mut delivered = 0;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // When `execute`'s own builder — `load_skill_result`, the one call it
    // ends with — builds the result for the same skill.
    let skill = actor
        .state
        .read()
        .session
        .get(&id)
        .expect("session")
        .discovered_skills()[0]
        .clone();
    let tool_result = jinn_tools::skill::load_skill_result(
        &jinn_core_types::ToolCallId::new("tool_call"),
        "skill",
        &skill,
    )
    .await
    .expect("the tool loads it");

    // Then the hook's history entry is the tool's result: same name, same
    // `<skill>` body, a success — and pinned relative, as the tool pins it.
    let hook_entry = {
        let guard = actor.state.read();
        let history = guard.session.get(&id).expect("session").history();
        let entry = &history[1];
        match &entry.kind {
            ChatEntryKind::ToolResult {
                name,
                content,
                status,
                ..
            } => (
                name.clone(),
                content.clone(),
                format!("{status:?}"),
                entry.pin_position,
            ),
            other => panic!("expected a tool result, found {other:?}"),
        }
    };
    assert_eq!(hook_entry.0, tool_result.name);
    assert_eq!(hook_entry.1, tool_result.content);
    assert!(hook_entry.1.starts_with("<skill name=\"code-review\""));
    assert_eq!(hook_entry.2, "Success");
    assert_eq!(hook_entry.3, Some(jinn_core_types::PinPosition::Relative));
}

#[rstest::rstest]
#[tokio::test]
async fn an_unknown_skill_aborts_naming_it() {
    let mut delivered = 0;
    // Given a session that discovered one skill, and a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook asks to load a skill the session does not know.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["no-such-skill".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the send aborts, and the error entry names the skill.
    let error_text = {
        let guard = actor.state.read();
        match &guard.session.get(&id).expect("session").history()[1].kind {
            ChatEntryKind::Error(text) => text.clone(),
            other => panic!("expected an error entry, found {other:?}"),
        }
    };
    assert!(error_text.contains("no-such-skill"), "{error_text}");
    assert_eq!(audit.of_type::<DispatchPrepared>().len(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn a_second_message_queues_behind_the_held_one_and_is_hooked_in_order() {
    let mut delivered = 0;
    // Given one held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "first"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When a second human-typed message arrives, then the first hook
    // proceeds and its settle is delivered.
    actor
        .handle_enqueue_user_message(&human(&id, "second"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    assert_eq!(runner.arrived(), 1, "the second message must not spawn yet");
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the second message's hook runs only now, and sees "second".
    let second = runner.request(1).await;
    assert_eq!(second.prompt, "second");
    runner.answer(1, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;

    // And it then took today's path: the first turn is still streaming, so
    // the second message waits in the session's queue as any message would.
    let queue_len = actor
        .state
        .read()
        .session
        .get(&id)
        .expect("session")
        .queue_len();
    assert_eq!(queue_len, 1);
}

#[rstest::rstest]
#[tokio::test]
async fn an_unmarked_message_during_a_hold_takes_todays_path() {
    // Given one held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "first"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When a machine-written message arrives during the hold.
    actor
        .handle_enqueue_user_message(&machine(&id, "wake up"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // Then it is not held: it went straight to today's path.
    assert_eq!(runner.arrived(), 1);
    assert_eq!(history_kinds(&actor, &id), vec!["User"]);
}

#[rstest::rstest]
#[tokio::test]
async fn entries_run_in_array_order_and_a_later_entry_sees_the_earlier_replacement() {
    let mut delivered = 0;
    // Given an actor with two hooks and a held message.
    let (actor, audit, runner) = actor_with_hooks(TWO_HOOKS).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "original"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // When the first entry replaces the text, and the second then runs.
    let first = runner.request(0).await;
    assert_eq!(first.entry.command, "a");
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                replace_text: Some("rewritten".to_owned()),
                ..HookReply::PROCEED
            }),
        )
        .await;
    let second = runner.request(1).await;

    // Then the second entry is `b`, and its prompt is the replaced text.
    assert_eq!(second.entry.command, "b");
    assert_eq!(second.prompt, "rewritten");
    runner.answer(1, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;
}

#[rstest::rstest]
#[tokio::test]
async fn the_first_abort_ends_the_run() {
    let mut delivered = 0;
    // Given an actor with two hooks and a held message.
    let (actor, audit, runner) = actor_with_hooks(TWO_HOOKS).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the first entry aborts.
    runner.answer(0, HookRun::Abort("no".to_owned())).await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the second entry never ran.
    assert_eq!(runner.arrived(), 1);
    assert_eq!(history_kinds(&actor, &id), vec!["User", "Error"]);
}

#[rstest::rstest]
#[tokio::test]
async fn cancelling_a_hold_pushes_no_history_and_restores_the_composer() {
    // Given a held message, its text now in the composer's held state.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hold is cancelled.
    actor.on_cancel_message_hold(&id).await;

    // Then nothing is in history, and the composer holds the message again.
    assert_eq!(history_len(&actor, &id), 0);
    assert_eq!(composer_text(&actor, &id), "hello");
    assert!(!composer_held(&actor, &id));
    assert!(audit.of_type::<MessageHoldEnded>()[0].error.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn a_late_settle_after_a_cancel_is_ignored() {
    // Given a hold that was cancelled while its hook was still running.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;
    actor.on_cancel_message_hold(&id).await;

    // When the hook's reply lands anyway.
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    // Then nothing is sent: the message is still only in the composer.
    assert_eq!(history_len(&actor, &id), 0);
    assert_eq!(audit.of_type::<DispatchPrepared>().len(), 0);
}

fn composer_text(actor: &SessionPersistenceActor, id: &jinn_core_types::SessionId) -> String {
    actor
        .state
        .read()
        .session
        .get(id)
        .expect("session")
        .with_input(|input| input.text().to_owned(), String::new)
}

fn composer_held(actor: &SessionPersistenceActor, id: &jinn_core_types::SessionId) -> bool {
    actor
        .state
        .read()
        .session
        .get(id)
        .expect("session")
        .with_input(jinn_chat_input_msg::ChatInputBoxState::is_held, || false)
}

// ---------------------------------------------------------------------------
// The session's capabilities in the hook's input
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn loaded_skills_names_a_skill_whose_body_is_pinned() {
    // Given a session with one skill discovered and enabled, and a hook.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    pin_skill_body(&actor, &id, "code-review").await;

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then `loaded_skills` names the pinned skill.
    assert_eq!(names_of(&stdin, "loaded_skills"), vec!["code-review"]);
}

#[rstest::rstest]
#[tokio::test]
async fn loaded_skills_is_empty_when_nothing_is_pinned() {
    // Given a session with one skill discovered and enabled, nothing pinned.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then `loaded_skills` is present and empty.
    assert_eq!(names_of(&stdin, "loaded_skills"), Vec::<String>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn loaded_skills_omits_a_pinned_skill_the_filter_withholds() {
    // Given a session whose pinned skill the filter has since withheld.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    pin_skill_body(&actor, &id, "code-review").await;
    actor.state.with_session(|view| {
        view.session.map().get_or_create(&id).set_skill_filter(Some(
            jinn_core_types::NameFilter::deny(["code-review".to_owned()]),
        ));
    });

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then the skill is in neither list: not loadable, and not reported loaded.
    assert_eq!(names_of(&stdin, "loaded_skills"), Vec::<String>::new());
    assert_eq!(names_of(&stdin, "enabled_skills"), Vec::<String>::new());
}

#[rstest::rstest]
#[tokio::test]
async fn tools_lists_the_registered_tools_sorted_by_name() {
    // Given a session whose registry holds three tools, registered out of order.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    register_tools(&actor, &["bash", "decide", "canvas"]);

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then `tools` names all three, sorted case-insensitively.
    assert_eq!(names_of(&stdin, "tools"), vec!["bash", "canvas", "decide"]);
}

#[rstest::rstest]
#[tokio::test]
async fn tools_omits_a_tool_the_provider_gate_refuses() {
    // Given a session not on openrouter, and a tool only openrouter runs.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    set_session_model(&actor, &id, "zai/glm-4.6");
    register_tools(&actor, &["bash"]);
    register_openrouter_only_tool(&actor, "web-search");

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then the refused tool is not offered.
    assert_eq!(names_of(&stdin, "tools"), vec!["bash"]);
}

#[rstest::rstest]
#[tokio::test]
async fn tools_includes_a_registered_mcp_tool() {
    // Given a session whose registry holds a tool an MCP server registered.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    register_tools(&actor, &["bash"]);
    register_session_tool(&actor, &id, "mcp__github__create_pr");

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then the tool is among `tools`.
    assert_eq!(
        names_of(&stdin, "tools"),
        vec!["bash", "mcp__github__create_pr"]
    );
}

#[rstest::rstest]
#[tokio::test]
async fn enabled_tools_omits_a_tool_the_filter_withholds() {
    // Given a session whose tool filter withholds one registered tool.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    register_tools(&actor, &["bash", "decide"]);
    actor.state.with_session(|view| {
        view.session.map().get_or_create(&id).set_tool_filter(Some(
            jinn_core_types::NameFilter::deny(["decide".to_owned()]),
        ));
    });

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then the withheld tool is in `tools` and not in `enabled_tools`.
    assert_eq!(names_of(&stdin, "tools"), vec!["bash", "decide"]);
    assert_eq!(names_of(&stdin, "enabled_tools"), vec!["bash"]);
}

#[rstest::rstest]
#[tokio::test]
async fn mcp_servers_lists_every_configured_server_sorted_by_name() {
    // Given a config with two servers, and a session with neither enabled.
    let (actor, audit, runner) =
        actor_with_hooks(with_mcp_server(&with_mcp_server(ONE_HOOK, "zeta"), "Alpha").as_str())
            .await;
    let id = session_id(&actor);

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then `mcp_servers` names both, sorted case-insensitively, and none is enabled.
    assert_eq!(names_of(&stdin, "mcp_servers"), vec!["Alpha", "zeta"]);
    assert_eq!(
        names_of(&stdin, "enabled_mcp_servers"),
        Vec::<String>::new()
    );
}

#[rstest::rstest]
#[tokio::test]
async fn enabled_mcp_servers_names_the_servers_the_session_enabled() {
    // Given a config with two servers, one of them enabled for the session.
    let (actor, audit, runner) =
        actor_with_hooks(with_mcp_server(&with_mcp_server(ONE_HOOK, "zeta"), "alpha").as_str())
            .await;
    let id = session_id(&actor);
    actor.state.with_session(|view| {
        let session = view.session.map().get_or_create(&id);
        session.enable_mcp_server("alpha");
        session.enable_mcp_server("removed-from-config");
    });

    // When a human-typed message is held.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    let stdin = stdin_of_first_run(&runner).await;

    // Then `enabled_mcp_servers` is the enabled set, restricted to configured names.
    assert_eq!(names_of(&stdin, "enabled_mcp_servers"), vec!["alpha"]);
}

// ---------------------------------------------------------------------------
// `load_skills` and a skill already in the session
// ---------------------------------------------------------------------------

#[rstest::rstest]
#[tokio::test]
async fn load_skills_naming_a_loaded_skill_pins_nothing_new() {
    let mut delivered = 0;
    // Given a session that already holds a skill's body, and a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    pin_skill_body(&actor, &id, "code-review").await;
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook names the loaded skill and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the session still holds exactly one body for the skill.
    assert_eq!(pinned_bodies_of(&actor, &id, "code-review"), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn load_skills_naming_a_loaded_skill_sends_the_message() {
    let mut delivered = 0;
    // Given a session that already holds a skill's body, and a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    pin_skill_body(&actor, &id, "code-review").await;
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook names the loaded skill and proceeds.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the message was sent: it is in history, followed by no error, and
    // a turn was dispatched for it.
    assert_eq!(
        history_kinds(&actor, &id),
        vec!["ToolCall", "ToolResult", "User"]
    );
    assert_eq!(
        audit
            .of_type::<jinn_inference_msg::SendToLlmProvider>()
            .len(),
        1,
        "the message reached the provider"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_skill_named_by_two_entries_loads_once() {
    let mut delivered = 0;
    // Given two hook entries, and a held message.
    let (actor, audit, runner) = actor_with_hooks(TWO_HOOKS).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // When both entries name the same skill.
    runner.request(0).await;
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    runner.request(1).await;
    runner
        .answer(
            1,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the session holds one body for the skill.
    assert_eq!(pinned_bodies_of(&actor, &id, "code-review"), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn a_skill_named_twice_in_one_reply_loads_once() {
    let mut delivered = 0;
    // Given one hook entry, and a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;

    // When the reply names the same skill twice.
    runner.request(0).await;
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned(), "code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the session holds one body for the skill.
    assert_eq!(pinned_bodies_of(&actor, &id, "code-review"), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn load_skills_naming_a_pinned_skill_the_filter_withholds_aborts() {
    let mut delivered = 0;
    // Given a session holding a skill's body that its filter has since withheld.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    pin_skill_body(&actor, &id, "code-review").await;
    actor.state.with_session(|view| {
        view.session.map().get_or_create(&id).set_skill_filter(Some(
            jinn_core_types::NameFilter::deny(["code-review".to_owned()]),
        ));
    });
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
    crate::session_actor::helpers::deliver_bridge(&actor, &audit).await;
    runner.request(0).await;

    // When the hook names that skill.
    runner
        .answer(
            0,
            HookRun::Replied(HookReply {
                load_skills: vec!["code-review".to_owned()],
                ..HookReply::PROCEED
            }),
        )
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the send stops, and the error names the filter.
    assert_eq!(
        history_kinds(&actor, &id),
        vec!["ToolCall", "ToolResult", "User", "Error"]
    );
    let error_text = {
        let guard = actor.state.read();
        match &guard.session.get(&id).expect("session").history()[3].kind {
            ChatEntryKind::Error(text) => text.clone(),
            other => panic!("expected an error entry, found {other:?}"),
        }
    };
    assert!(error_text.contains("withheld"), "{error_text}");
    assert_eq!(audit.of_type::<DispatchPrepared>().len(), 0);
}
