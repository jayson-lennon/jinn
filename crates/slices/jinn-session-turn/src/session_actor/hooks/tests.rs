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
use jinn_turn_dispatch_msg::DispatchTurn;

use super::runner::{HookRun, RecordingHookRunner};
use super::{HookReply, MessageHoldSettled, SessionPersistenceActor};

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

#[rstest::rstest]
#[tokio::test]
async fn a_held_message_is_not_in_history_until_every_hook_replies() {
    // Given an actor with one hook, and a human-typed message on hold.
    let (actor, _audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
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
    let (actor, _audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);

    // When enqueuing a machine-written message.
    actor
        .handle_enqueue_user_message(&machine(&id, "hello"))
        .await;

    // Then no hook ran, and the message took today's path.
    assert_eq!(runner.arrived(), 0);
    assert_eq!(history_len(&actor, &id), 1);
}

#[rstest::rstest]
#[tokio::test]
async fn a_message_with_no_hook_configured_is_not_held() {
    // Given an actor with no hooks at all.
    let (actor, _audit, runner) = actor_with_hooks("").await;
    let id = session_id(&actor);

    // When enqueuing a human-typed message.
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;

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
    runner.request(0).await;

    // When the hook replies with an empty stdout (proceed).
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    settle(&actor, &audit, &mut delivered).await;

    // Then the message is dispatched exactly as an unhooked one is.
    assert_eq!(history_kinds(&actor, &id), vec!["User"]);
    assert_eq!(audit.of_type::<DispatchTurn>().len(), 1);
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
    let (actor, _audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "review this"))
        .await;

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
    let (actor, _audit, runner) = actor_with_hooks(ONE_HOOK).await;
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
    runner.request(0).await;

    // When the hook aborts (exit 2, stderr as the reason).
    runner
        .answer(0, HookRun::Abort("not here".to_owned()))
        .await;
    settle(&actor, &audit, &mut delivered).await;

    // Then history is the user entry followed by an Error entry, and
    // nothing dispatched.
    assert_eq!(history_kinds(&actor, &id), vec!["User", "Error"]);
    assert_eq!(audit.of_type::<DispatchTurn>().len(), 0);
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
    assert_eq!(audit.of_type::<DispatchTurn>().len(), 0);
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
async fn load_skills_lands_the_skill_tool_result_in_history_before_the_message() {
    let mut delivered = 0;
    // Given a session that discovered a skill, and a held message.
    let (actor, audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    let _tmp = discover_skill(&actor, &id, "code-review", "Review it.");
    actor
        .handle_enqueue_user_message(&human(&id, "hello"))
        .await;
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
    assert_eq!(audit.of_type::<DispatchTurn>().len(), 0);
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
    runner.request(0).await;

    // When a second human-typed message arrives, then the first hook
    // proceeds and its settle is delivered.
    actor
        .handle_enqueue_user_message(&human(&id, "second"))
        .await;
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
    let (actor, _audit, runner) = actor_with_hooks(ONE_HOOK).await;
    let id = session_id(&actor);
    actor
        .handle_enqueue_user_message(&human(&id, "first"))
        .await;
    runner.request(0).await;

    // When a machine-written message arrives during the hold.
    actor
        .handle_enqueue_user_message(&machine(&id, "wake up"))
        .await;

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
    runner.request(0).await;
    actor.on_cancel_message_hold(&id).await;

    // When the hook's reply lands anyway.
    runner.answer(0, HookRun::Replied(HookReply::PROCEED)).await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    // Then nothing is sent: the message is still only in the composer.
    assert_eq!(history_len(&actor, &id), 0);
    assert_eq!(audit.of_type::<DispatchTurn>().len(), 0);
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
