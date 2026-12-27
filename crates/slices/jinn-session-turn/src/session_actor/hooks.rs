//! The message hold: a human-typed message waits, outside history, while its
//! `user_prompt_submit` hooks run.
//!
//! The gate is the first thing the enqueue path does. A marked message for
//! which `jinn.toml` names a matching hook enters a hold instead of the
//! transcript: nothing of it is written, no turn is minted, and the phase
//! stays `Idle` — abort and replace then have nothing to undo. A later
//! marked message queues behind the held one; an unmarked one takes today's
//! path untouched.
//!
//! The child process is never awaited inside a handler. `begin_hold`
//! snapshots what the hooks need, publishes `MessageHoldBegan`, and spawns
//! a task that runs the entries and publishes `MessageHoldSettled` — a
//! command back to this actor, whose handler applies the outcome and either
//! re-enters the enqueue path (proceed, unmarked) or pushes the user entry
//! and an `Error` (abort).

pub mod reply;
pub mod runner;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use jinn_chat_input_msg::{
    ChatInputBoxState, EnqueueUserMessage, MessageHoldBegan, MessageHoldEnded,
};
use jinn_core_types::{ChatEntry, PinPosition, SessionId, ToolCallId};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::protocol::{ChatEntryKind, ToolResultStatus};
use jinn_session_state::ChatSessionState;
use jinn_skills_msg::SKILL_TOOL_NAME;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use super::SessionPersistenceActor;

pub use reply::{HookInputSkill, HookLandPosition, HookLandRequest, HookReply};
pub use runner::{
    HookRun, HookRunOutcome, HookRunRequest, HookRunner, HookSessionCapabilities,
    ProcessHookRunner, SharedHookRunner,
};

/// The message a hold kept, settled: what the hooks decided about it.
///
/// A command the spawned hook task publishes back to the session actor.
/// Carries the hold's id, so the settle of a hold that was cancelled in the
/// meantime is recognised as stale and ignored.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Command)]
#[schema(description = "A session's message hold settled; apply the hooks' outcome.")]
pub struct MessageHoldSettled {
    /// The session whose hold settled.
    pub session_id: SessionId,
    /// The hold this settles, as it was begun.
    pub hold_id: u64,
    /// What the hooks left: the text to send and the skills to load first.
    /// `Err` sends nothing.
    pub outcome: Result<HoldProceed, HoldAbort>,
}

impl jinn_slices::BusMessage for MessageHoldSettled {}

/// Why a settled hold sends nothing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HoldAbort {
    /// A hook said no, or failed. The user entry and an `Error` entry land.
    Error(String),
}

/// A hold that ended in a proceed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HoldProceed {
    /// The message's text as the hooks left it.
    pub text: String,
    /// Skills to load before the message, in the order the hooks named them.
    pub load_skills: Vec<String>,
    /// Whether the hooks asked to pin the message.
    pub pin: bool,
    /// Entries the hooks asked to land before the message, in order.
    pub land: Vec<HookLandRequest>,
}

/// One `[[hooks]]` entry as the runner reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HooksConfigEntry {
    /// The shell command to run.
    pub command: String,
    /// How long it may run; `0` disables the limit.
    pub timeout_secs: u64,
}

impl From<&jinn_preferences_config::HookConfig> for HooksConfigEntry {
    fn from(hook: &jinn_preferences_config::HookConfig) -> Self {
        Self {
            command: hook.command.clone(),
            timeout_secs: hook.timeout_secs,
        }
    }
}

/// One session's in-flight hold.
struct Hold {
    /// This hold's id; the settle must quote it.
    id: u64,
    /// The message, as typed.
    message: EnqueueUserMessage,
    /// Marked messages that arrived during the hold, hooked in order after.
    queue: Vec<EnqueueUserMessage>,
    /// Cancels the running child.
    cancel: CancellationToken,
}

/// Every session's in-flight hold, keyed by session. Written only by the
/// session actor; at most one hold per session at a time.
#[derive(Default)]
pub struct Holds {
    holds: Mutex<HashMap<SessionId, Hold>>,
}

/// The next hold id, process-wide, so two actor instances in one test
/// process never mint the same id for different holds.
fn next_hold_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Holds {
    /// Opens a hold for `message`, returning its id and cancel token.
    fn open(&self, message: EnqueueUserMessage) -> (u64, CancellationToken) {
        let id = next_hold_id();
        let cancel = CancellationToken::new();
        self.holds.lock().insert(
            message.session_id.clone(),
            Hold {
                id,
                message,
                queue: Vec::new(),
                cancel: cancel.clone(),
            },
        );
        (id, cancel)
    }

    /// Whether `session_id` has a message on hold.
    pub fn is_held(&self, session_id: &SessionId) -> bool {
        self.holds.lock().contains_key(session_id)
    }

    /// Puts `message` behind the session's held message. No-op when the
    /// session holds nothing.
    fn push_behind(&self, message: EnqueueUserMessage) {
        let mut holds = self.holds.lock();
        if let Some(hold) = holds.get_mut(&message.session_id) {
            hold.queue.push(message);
        }
    }

    /// Cancels the session's hold and takes it, if any. A settle arriving
    /// for it afterwards finds nothing and is ignored.
    fn take_and_cancel(&self, session_id: &SessionId) -> Option<Hold> {
        let hold = self.holds.lock().remove(session_id)?;
        hold.cancel.cancel();
        Some(hold)
    }

    /// Takes the session's hold when it is the one `hold_id` names.
    fn take_current(&self, session_id: &SessionId, hold_id: u64) -> Option<Hold> {
        let mut holds = self.holds.lock();
        match holds.get(session_id).map(|hold| hold.id == hold_id) {
            Some(true) => holds.remove(session_id),
            _ => None,
        }
    }

    /// The message a held session is holding, if any.
    pub fn message(&self, session_id: &SessionId) -> Option<EnqueueUserMessage> {
        self.holds
            .lock()
            .get(session_id)
            .map(|hold| hold.message.clone())
    }
}

impl SessionPersistenceActor {
    /// The first thing the enqueue path does: hold a marked message whose
    /// hooks are configured, and return `true` so the caller stops there.
    ///
    /// Returns `false` for an unmarked message, or when no hook matches, so
    /// the caller continues on today's path. A marked message that arrives
    /// while the session already holds one queues behind it.
    pub(in crate::session_actor) async fn hold_for_hooks(&self, msg: &EnqueueUserMessage) -> bool {
        let Some(hooks) = self.matching_hooks(msg) else {
            return false;
        };
        if self.holds.is_held(&msg.session_id) {
            tracing::debug!(
                session_id = %msg.session_id,
                "message hold: a second message queues behind the held one"
            );
            self.holds.push_behind(msg.clone());
            return true;
        }

        // Snapshot everything the hooks need under one read, before the
        // composer is touched: the session's directory and, from the same
        // state, what it has and may use. Every list of the hook's input is
        // derived under this one guard, so no two of them can disagree about
        // what the session knew at this moment.
        let (cwd, capabilities) = {
            let guard = self.state.read();
            let session = guard.session.get(&msg.session_id);
            let cwd = session.map_or_else(
                || self.services.paths.home_dir().to_string(),
                |session| session.cwd().to_string(),
            );
            let capabilities = session.map_or_else(HookSessionCapabilities::default, |session| {
                session_capabilities(session, guard.tool_registry(), &self.services.config)
            });
            (cwd, capabilities)
        };
        let (hold_id, cancel) = self.holds.open(msg.clone());
        let prompt = user_display_text(&msg.entry).unwrap_or_default();
        tracing::debug!(
            session_id = %msg.session_id,
            hooks = hooks.len(),
            "message hold: hold started"
        );

        // The held presentation: the composer keeps the text, dimmed, until
        // the hold ends.
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&msg.session_id);
            session.update_input(|input| input.begin_hold(&prompt));
        });

        self.publish(MessageHoldBegan {
            session_id: msg.session_id.clone(),
        })
        .await;

        // The run happens on a spawned task: this handler body never awaits
        // a child, and the actor's mailbox keeps draining stream tokens.
        let runner = self.hook_runner.clone();
        let bus = self.bus().clone();
        let session_id = msg.session_id.clone();
        let remote_port = self.services.remote_port.get().copied();
        let hooks: Vec<HooksConfigEntry> = hooks;
        tokio::spawn(async move {
            let outcome = runner::run_entries(
                runner.as_ref(),
                &hooks,
                &prompt,
                &session_id,
                &cwd,
                capabilities,
                remote_port,
                &cancel,
            )
            .await;
            let outcome = match outcome {
                Ok(run) => Ok(HoldProceed {
                    text: run.text,
                    load_skills: run.load_skills,
                    pin: run.pin,
                    land: run.land,
                }),
                Err(reason) => Err(HoldAbort::Error(reason)),
            };
            bus.publish(MessageHoldSettled {
                session_id,
                hold_id,
                outcome,
            })
            .await;
        });
        true
    }

    /// The hooks a message runs, or `None` when it runs none.
    fn matching_hooks(&self, msg: &EnqueueUserMessage) -> Option<Vec<HooksConfigEntry>> {
        if !msg.human_typed {
            return None;
        }
        let hooks: Vec<HooksConfigEntry> =
            jinn_preferences_config::schemas::hooks::user_prompt_submit_hooks(
                &self.services.config,
            )
            .iter()
            .map(HooksConfigEntry::from)
            .collect();
        (!hooks.is_empty()).then_some(hooks)
    }

    /// `MessageHoldSettled`: apply the hooks' outcome to the held message.
    pub(in crate::session_actor) async fn on_message_hold_settled(
        &self,
        settled: &MessageHoldSettled,
    ) {
        let Some(hold) = self
            .holds
            .take_current(&settled.session_id, settled.hold_id)
        else {
            tracing::debug!(
                session_id = %settled.session_id,
                "message hold: settle for a hold that is gone; ignoring"
            );
            return;
        };
        // Both outcomes clear the composer themselves (the message went on,
        // or landed in history with an error).
        let error = match &settled.outcome {
            Ok(proceed) => {
                self.proceed_held(&hold.message, proceed).await;
                None
            }
            Err(HoldAbort::Error(reason)) => {
                self.abort_held_message(&hold.message, reason).await;
                Some(reason.clone())
            }
        };
        self.finish_hold(&settled.session_id, error, hold.queue, true)
            .await;
    }

    /// `CancelMessageHold`: kill the child, send nothing, push nothing, and
    /// give the message back to the composer as it was.
    pub(in crate::session_actor) async fn on_cancel_message_hold(&self, session_id: &SessionId) {
        let Some(hold) = self.holds.take_and_cancel(session_id) else {
            return;
        };
        tracing::debug!(
            session_id = %session_id,
            "message hold: cancelled"
        );
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            session.update_input(ChatInputBoxState::end_hold_restore);
        });
        // The composer already holds the restored draft; only a queued
        // message may take it over.
        self.finish_hold(session_id, None, hold.queue, true).await;
    }

    /// Ends the composer's held state and publishes the fact; a queued
    /// marked message then begins its own hold.
    async fn finish_hold(
        &self,
        session_id: &SessionId,
        error: Option<String>,
        queue: Vec<EnqueueUserMessage>,
        composer_settled: bool,
    ) {
        // Clear the composer unless an outcome already settled it (the
        // message went on, or a cancel restored the draft), and no queued
        // message is about to take it over with its own hold.
        if !composer_settled && queue.is_empty() {
            self.state.with_session(|view| {
                let session = view.session.map().get_or_create(session_id);
                session.update_input(ChatInputBoxState::end_hold);
            });
        }
        tracing::debug!(session_id = %session_id, "message hold: released");
        self.publish(MessageHoldEnded {
            session_id: session_id.clone(),
            error,
        })
        .await;
        for message in queue {
            self.hold_for_hooks(&message).await;
        }
    }

    /// A proceed: load the skills, land the hook-written entries, then send
    /// the message — as amended, and pinned if a hook asked — through
    /// today's path, with the mark off so nothing re-hooks it.
    ///
    /// The landed entries come after the skill loop on purpose: a skill
    /// that fails to load aborts the send, and an abort must leave none of
    /// them in history.
    async fn proceed_held(&self, message: &EnqueueUserMessage, proceed: &HoldProceed) {
        let entry = {
            let mut entry = message.entry.clone();
            if let ChatEntryKind::User {
                display, expanded, ..
            } = &mut entry.kind
            {
                // `display` is the text the push re-expands from; `expanded`
                // follows so the entry is coherent before that.
                display.clone_from(&proceed.text);
                expanded.clone_from(&proceed.text);
            }
            // Set on the entry before the push: the message has no id in
            // history yet, so `pin_entry` has nothing to find, while the
            // push re-expands the text and leaves `pin_position` alone.
            if proceed.pin {
                entry.pin_position = Some(PinPosition::Relative);
            }
            entry
        };
        let session_id = message.session_id.clone();
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&session_id);
            session.update_input(ChatInputBoxState::end_hold);
        });
        for name in &proceed.load_skills {
            if let Err(reason) = self.load_skill_into_history(&session_id, name).await {
                self.abort_held_message(message, &reason).await;
                return;
            }
        }
        self.land_hook_entries(&session_id, &proceed.land);
        self.handle_enqueue_user_message(&EnqueueUserMessage {
            session_id,
            entry,
            human_typed: false,
        })
        .await;
    }

    /// Pushes each hook-written entry into history, in the order the
    /// replies named them, each pinned at `Relative` or unpinned as it
    /// asked. Every one lands before the message, which is enqueued after.
    fn land_hook_entries(&self, session_id: &SessionId, land: &[HookLandRequest]) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            for request in land {
                let mut entry = ChatEntry::user(request.text.clone());
                if request.pinned {
                    entry.pin_position = Some(PinPosition::Relative);
                }
                session.push_entry(entry);
            }
        });
    }

    /// An abort: the user entry followed by an `Error` entry — the shape
    /// the attachment gate produces. The session stays `Idle`.
    async fn abort_held_message(&self, message: &EnqueueUserMessage, reason: &str) {
        let session_id = message.session_id.clone();
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(&session_id);
            session.update_input(ChatInputBoxState::end_hold);
            session.push_entry(message.entry.clone());
            session.push_entry(ChatEntry::error(reason));
        });
        super::helpers::emit_history_appended(self.bus(), &session_id).await;
        self.save_active_session(&session_id).await;
    }

    /// Loads a skill the way the `skill` tool does: a `skill` tool call
    /// and its pinned result, landing in history before the message.
    ///
    /// A skill whose body is already pinned is left as it is, so a hook that
    /// names a loaded skill — or the same skill twice — pins one body.
    ///
    /// # Errors
    ///
    /// Returns the reason when the session has not discovered the skill or
    /// its filter withholds it; the caller aborts the send with it.
    async fn load_skill_into_history(
        &self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<(), String> {
        let skill = {
            let guard = self.state.read();
            let Some(session) = guard.session.get(session_id) else {
                return Err(format!("cannot load skill '{name}': session not found"));
            };
            if !session.is_skill_enabled(name) {
                return Err(format!(
                    "skill '{name}' is withheld by this session's filter"
                ));
            }
            // A body already in context is not pinned again. The filter
            // check stays first: a pinned skill the filter has since
            // withheld is refused, not quietly counted as loaded.
            if session.loaded_skills().contains(name) {
                return Ok(());
            }
            session
                .discovered_skills()
                .iter()
                .find(|skill| skill.name == name)
                .cloned()
                .ok_or_else(|| format!("skill '{name}' was not discovered for this session"))?
        };
        let call_id = ToolCallId::from(format!("hook_skill_{}", skill.name));
        let result = jinn_tools::skill::load_skill_result(&call_id, SKILL_TOOL_NAME, &skill)
            .await
            .map_err(|report| report.to_string())?;

        let call = ChatEntry::tool_call(
            call_id.clone(),
            SKILL_TOOL_NAME,
            serde_json::json!({ "name": skill.name }).to_string(),
        );
        let mut result_entry = ChatEntry::tool_result(
            call_id,
            SKILL_TOOL_NAME,
            result.content,
            ToolResultStatus::Success,
        );
        result_entry.pin_position = Some(PinPosition::Relative);

        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            session.push_entry(call);
            session.push_entry(result_entry);
        });
        Ok(())
    }
}

/// What one session has and may use, for a hook's input.
///
/// Each family is read as the catalog the session sees and the part of it
/// the session permits, so a hook can tell "the session has this" from "the
/// session will let me use it". The lists and their gates are the ones the
/// session's own prompt and pickers read:
///
/// - skills are the discovered set, gated by `is_skill_enabled`; the loaded
///   ones are those of the enabled whose body is pinned in history.
/// - tools are the session's registered definitions that pass the provider
///   gate and the bot gate — the list its prompt offers — sorted
///   case-insensitively, then gated by `is_tool_enabled`.
/// - MCP servers are the configured `[mcp.<name>]` tables, sorted
///   case-insensitively, gated by the session's enabled set.
///
/// Each enabled list keeps its catalog's order. A session with no registry
/// attached offers no tools, and one with no servers configured names none:
/// an empty list is an honest answer.
fn session_capabilities(
    session: &ChatSessionState,
    registry: Option<jinn_slices::cell::TypedCell<jinn_tools_msg::ToolRegistry>>,
    config: &jinn_config::ConfigLayer,
) -> HookSessionCapabilities {
    let skills: Vec<HookInputSkill> = session
        .discovered_skills()
        .iter()
        .map(|skill| HookInputSkill {
            name: skill.name.clone(),
            description: skill.description.clone(),
        })
        .collect();

    let pinned = session.loaded_skills();
    let enabled_skills: Vec<String> = session
        .discovered_skills()
        .iter()
        .filter(|skill| session.is_skill_enabled(&skill.name))
        .map(|skill| skill.name.clone())
        .collect();
    let loaded_skills: Vec<String> = enabled_skills
        .iter()
        .filter(|name| pinned.contains(*name))
        .cloned()
        .collect();

    let tools = offered_tools(session, registry);
    let enabled_tools: Vec<String> = tools
        .iter()
        .filter(|name| session.is_tool_enabled(name))
        .cloned()
        .collect();

    let mcp_servers = configured_mcp_servers(config);
    let enabled_mcp_servers: Vec<String> = mcp_servers
        .iter()
        .filter(|name| session.is_mcp_server_enabled(name))
        .cloned()
        .collect();

    HookSessionCapabilities {
        skills,
        enabled_skills,
        loaded_skills,
        tools,
        enabled_tools,
        mcp_servers,
        enabled_mcp_servers,
    }
}

/// The tools the session's prompt offers — its registered definitions that
/// pass the provider gate and the bot gate — sorted case-insensitively by
/// name. No registry attached means no tools.
fn offered_tools(
    session: &ChatSessionState,
    registry: Option<jinn_slices::cell::TypedCell<jinn_tools_msg::ToolRegistry>>,
) -> Vec<String> {
    let mut names: Vec<String> = registry
        .map_or_else(Vec::new, |registry| {
            registry.read().tools_for_session(session.session_id())
        })
        .into_iter()
        .filter(|def| def.available_for_provider(session.model_selection().provider_name()))
        .filter(|def| {
            jinn_tools_msg::bot_sees_tool(session.is_bot(), session.parent_session().is_some(), def)
        })
        .map(|def| def.name)
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// The `[mcp.<name>]` tables of the config, sorted case-insensitively by name.
fn configured_mcp_servers(config: &jinn_config::ConfigLayer) -> Vec<String> {
    let mut names: Vec<String> = config
        .get::<jinn_preferences_config::schemas::mcp::McpServersConfig>()
        .unwrap_or_default()
        .keys()
        .cloned()
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// The display text of a user entry, if it is one.
fn user_display_text(entry: &ChatEntry) -> Option<String> {
    match &entry.kind {
        ChatEntryKind::User { display, .. } => Some(display.clone()),
        _ => None,
    }
}
