//! Freehand transcript adoption, and the text of the status footer.
//!
//! The model was told it may edit `transcript.json` with the shell while a
//! tool call ran. This module is the harness's half of that bargain: read
//! the file back, and either take the model's version as the context or
//! tell it, in an `Error` entry it will read, why the edit was refused.
//! Either way the turn continues on a well-formed history. The status line
//! itself is written by the continuation's dispatch step into the last tool
//! result; this module only supplies its text and the gate both share.

use jinn_core_types::{ChatEntry, SessionId};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_llm_support::transcript_export::{
    TranscriptExport, backend_uses_transcript, hash_bytes, read_transcript, transcript_path,
    write_transcript,
};
use jinn_llm_support::transcript_import::{import_transcript, rejection_message};
use jinn_session_state::{ChatSessionState, EditKind, splice_over_span};
use jinn_session_store_msg::TranscriptSnapshotsChanged;

use super::super::SessionPersistenceActor;
/// The harness note that rides the first dispatch after an edit is adopted:
/// that the model changed the file, how many entries it went from and to,
/// and that the tool round the model is about to see is its own edit being
/// performed. Counts only — never the kind of edit, which the model's own
/// tool calls already show.
#[must_use]
pub fn change_notice(before: usize, after: usize) -> String {
    let tail = jinn_llm_support::status_footer_decoration::NOTICE_TAIL;
    format!("you changed transcript.json: {before} entries → {after} entries{tail}")
}

/// The harness note for an edit that did not load, in the same voice.
#[must_use]
pub fn refused_notice(reason: &str) -> String {
    let tail = jinn_llm_support::status_footer_decoration::REFUSAL_TAIL;
    format!("you changed transcript.json but it could not be loaded: {reason}{tail}")
}

pub fn status_footer(turn: u32, context_tokens: u32, elapsed_min: i64) -> String {
    format!("turn {turn} | context {context_tokens} tokens | {elapsed_min} min elapsed")
}

impl SessionPersistenceActor {
    /// Adopts an edited `transcript.json` into the session's history, or
    /// reverts the file and surfaces the reason. A no-op unless the session
    /// is in Freehand mode on an OpenAI-compatible model and the file's
    /// bytes differ from what the last dispatch wrote.
    ///
    /// Runs at the top of the continuation, before queued history mutations
    /// are drained: those are keyed by entry id, so a restore that lands
    /// first leaves a stale id a harmless no-op.
    ///
    /// An edit that changes or drops something already in the file is
    /// snapshotted first: the pre-edit history is saved as a child session
    /// before the splice is applied, and a save that fails refuses the edit.
    /// The snapshot is built under the lock and written outside it, so the
    /// store's I/O never holds the session map.
    pub(in crate::session_actor) async fn adopt_transcript_edit(&self, session_id: &SessionId) {
        // Derived before the lock is taken: the answer is read from the
        // template cell, and is fresh for this continuation.
        let self_edit =
            jinn_system_templates::session::session_self_edits_locked(&self.state, session_id);
        let staged = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            if !transcript_active(self_edit, session, &self.services.provider_registry) {
                return None;
            }
            let path = transcript_path(session.cwd()).ok();
            let plan = match path.as_ref() {
                None => Some(Plan::Reject(
                    "transcript path is not representable".to_owned(),
                )),
                Some(path) => read_and_plan(session, path.as_ref()),
            };
            Some((path, plan))
        });
        let Some((path, plan)) = staged else {
            return;
        };
        let Some(plan) = plan else {
            return;
        };
        let plan = self.snapshot_first(session_id, plan).await;
        let path: Option<&std::path::Path> = path
            .as_ref()
            .map(marked_path::MarkedPathBuf::<marked_path::Absolute>::as_ref);
        self.apply(session_id, path, plan);
        super::super::helpers::emit_history_appended(self.bus(), session_id).await;
    }

    /// Writes the snapshot a rewrite needs before the rewrite is applied.
    /// A failed save turns the plan into a refusal, so the edit is never
    /// adopted without its record of what preceded it.
    async fn snapshot_first(&self, session_id: &SessionId, plan: Plan) -> Plan {
        let Some(snapshot) = plan
            .adoption()
            .and_then(|adopted| adopted.snapshot.as_ref())
        else {
            return plan;
        };
        if let Err(error) = self.save_session_snapshot(snapshot).await {
            tracing::warn!(?error, %session_id, "transcript snapshot save failed; edit refused");
            return Plan::Reject(
                "the snapshot of the previous context could not be saved; the edit was refused"
                    .to_owned(),
            );
        }
        // The save went straight to the store, so the store actor did not see
        // it: this fact is how it learns the set of snapshots grew, and
        // refreshes the counts the sidebar's marker reads. Published only
        // after the write succeeded — a refused edit changes nothing.
        self.publish(TranscriptSnapshotsChanged).await;
        plan
    }

    /// Applies a decided plan to the session: the splice for an adoption,
    /// the entry and file revert for a refusal.
    fn apply(&self, session_id: &SessionId, path: Option<&std::path::Path>, plan: Plan) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            match plan {
                Plan::Adopt(adopted) => {
                    session
                        .transcript_mut()
                        .record_adopted_edit(adopted.pre_edit);
                    let (before, after) = (adopted.before, adopted.after);
                    session.restore_history(adopted.spliced);
                    session.transcript_mut().record_adopted(adopted.hash);
                    session.transcript_mut().pending_notice = Some(change_notice(before, after));
                }
                Plan::Reject(reason) => {
                    session.push_entry(ChatEntry::transcript_rejected(reason.clone()));
                    revert_file(session, path);
                    session.transcript_mut().pending_notice = Some(refused_notice(&reason));
                }
                Plan::Missing => {
                    session.push_entry(ChatEntry::transcript_rejected(
                        "the file is missing; the previous context was kept",
                    ));
                    revert_file(session, path);
                    session.transcript_mut().pending_notice =
                        Some(refused_notice("the file is missing"));
                }
            }
        });
    }
}

/// Rewrites the file from the last export and records its hash, so the
/// next continuation does not read the refused edit again. Called for a
/// malformed edit at adoption, and for an API-rejected one at the error
/// settle.
pub(super) fn revert_file(session: &mut ChatSessionState, path: Option<&std::path::Path>) {
    let (Some(path), Some(last)) = (path, session.transcript().last_export.clone()) else {
        return;
    };
    let export = TranscriptExport {
        hash: hash_bytes(last.as_bytes()),
        text: last,
    };
    if let Err(error) = write_transcript(path, &export) {
        tracing::warn!(%error, "freehand transcript revert failed");
    }
    session.transcript_mut().record_adopted(export.hash);
}

/// Reads the file and plans what to do with it: nothing when its bytes are
/// the last export's, an adoption when they differ and parse, a rejection
/// when they differ and do not. Plans only — the session is not changed
/// here, because an adoption may need a snapshot written first.
fn read_and_plan(session: &mut ChatSessionState, path: &std::path::Path) -> Option<Plan> {
    match read_transcript(path) {
        Ok(None) => Some(Plan::Missing),
        Ok(Some(current)) => {
            if Some(&current.hash) == session.transcript().hash.as_ref() {
                None
            } else {
                Some(plan_adoption(session, current))
            }
        }
        Err(error) => Some(Plan::Reject(format!("{error}"))),
    }
}

/// What reading the file decided, ready to apply.
/// What a valid edit carries into the apply step.
struct Adopted {
    /// The adopted file's hash.
    hash: String,
    /// The history with the edit spliced in.
    spliced: Vec<ChatEntry>,
    /// The history as it stood before the edit.
    pre_edit: Vec<ChatEntry>,
    /// How many entries the last export covered: the "before" count.
    before: usize,
    /// How many entries the edited file holds: the "after" count.
    after: usize,
    /// The pre-edit history as a child session, for a rewrite.
    snapshot: Option<jinn_session_state::SessionSnapshot>,
}

enum Plan {
    /// The edit was valid. [`Adopted::snapshot`] is set when the edit
    /// rewrote something that already existed and must be recorded before
    /// the splice lands. Boxed: it holds three copies of the history, and
    /// the other variants are a word or two.
    Adopt(Box<Adopted>),
    /// The file is gone.
    Missing,
    /// The edit was invalid; the string is the reason.
    Reject(String),
}

impl Plan {
    /// The adoption this plan carries, if it is one.
    fn adoption(&self) -> Option<&Adopted> {
        match self {
            Plan::Adopt(adopted) => Some(adopted),
            Plan::Missing | Plan::Reject(_) => None,
        }
    }
}

/// Whether adoption applies to this session right now.
///
/// `self_edit` is the caller's on-demand answer for the session — the
/// template's, derived fresh each call, never a stored flag.
pub(super) fn transcript_active(
    self_edit: bool,
    session: &ChatSessionState,
    registry: &jinn_kernel::ProviderRegistryService,
) -> bool {
    if !self_edit {
        return false;
    }
    let profile = session.profile();
    let model = match &profile.model {
        jinn_core_types::ModelSelection::Single(model) => Some(model.clone()),
        jinn_core_types::ModelSelection::Alloy { models, .. } => models.first().cloned(),
    };
    backend_uses_transcript(model.as_deref(), registry)
}

/// Reads the edited file into entries and plans the splice over the
/// exported span; on a rejected edit, records the reason and leaves history
/// alone.
///
/// The edit is classified against the last export. An append — the export
/// with messages added at the end — needs no record: nothing that existed
/// changed. Anything else is a rewrite, and the history as it stands now is
/// captured as a snapshot so the apply step can write it before splicing.
///
/// A well-formed edit is also held provisionally: the history as it stood
/// before the splice is kept until the provider's verdict on the edited
/// array, so [`revert_rejected_edit`](SessionPersistenceActor::revert_rejected_edit)
/// can put it back if the API refuses. The settle that does so is the
/// error arm of the completion fold (`streaming.rs`).
fn plan_adoption(session: &mut ChatSessionState, current: TranscriptExport) -> Plan {
    match import_transcript(&current.text) {
        Ok(entries) => {
            let history = session.history().to_vec();
            let span = session.transcript().span_or_whole(history.len());
            let after = entries.len();
            let spliced = splice_over_span(&history, span, entries);
            let edited =
                serde_json::from_str::<Vec<serde_json::Value>>(&current.text).unwrap_or_default();
            let snapshot =
                (session.transcript().classify_edit(&edited) == EditKind::Edit).then(|| {
                    session
                        .capture_snapshot()
                        .snapshot_before_edit(SessionId::new())
                });
            Plan::Adopt(Box::new(Adopted {
                hash: current.hash,
                spliced,
                pre_edit: history,
                before: span.end.saturating_sub(span.start),
                after,
                snapshot,
            }))
        }
        Err(error) => {
            // Nothing was planned: history is exactly what the last
            // dispatch sent.
            Plan::Reject(rejection_message(&error))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use std::collections::BTreeMap;

    use jinn_core_types::ChatEntryKind;
    use jinn_kernel::common::state::State;
    use jinn_provider_config::{ProviderEntry, ProvidersConfig};

    use super::*;

    /// An actor whose registry knows `test/<model>` on `backend`, with the
    /// active session pointed at it in Freehand mode, working in a scratch
    /// directory. The directory is bound by the caller: it is removed on drop.
    async fn freehand_actor(
        model: &str,
        backend: &str,
        freehand: bool,
    ) -> (
        SessionPersistenceActor,
        State,
        jinn_kernel::common::services::BusAudit,
        jinn_testutil::JinnTempDir,
    ) {
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store(model, backend, freehand).await;
        (actor, state, audit, dir)
    }

    /// [`freehand_actor`] with the fake store in hand, for tests that read
    /// what was saved or make a save fail.
    async fn freehand_actor_with_store(
        model: &str,
        backend: &str,
        freehand: bool,
    ) -> (
        SessionPersistenceActor,
        State,
        std::sync::Arc<super::super::super::helpers::PopulatedFakeStore>,
        jinn_kernel::common::services::BusAudit,
        jinn_testutil::JinnTempDir,
    ) {
        // Built on the recording actor, not the store fixture: the store
        // fixture pre-mints a turn, and a test that drives a continuation
        // mints its own. Only the store is swapped in.
        let (actor, audit) = super::super::super::helpers::test_actor_recording().await;
        let store = std::sync::Arc::new(super::super::super::helpers::PopulatedFakeStore::new(&[]));
        let actor = SessionPersistenceActor {
            services: jinn_kernel::common::services::Services {
                session_store: jinn_session_state::SessionStoreService::new(store.clone()),
                ..actor.services
            },
            ..actor
        };
        let registry = jinn_provider_config::ProviderRegistry::from_config(ProvidersConfig {
            providers: BTreeMap::from([(
                "test".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: backend.to_owned(),
                    models: vec![model.to_owned()],
                    base_url: Some("http://localhost:11434/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                },
            )]),
            aliases: Vec::new(),
            default_provider: None,
            endpoint_defaults: Vec::new(),
        })
        .expect("a one-provider config resolves");
        let actor = SessionPersistenceActor {
            services: jinn_kernel::common::services::Services {
                provider_registry: jinn_kernel::ProviderRegistryService::new(registry),
                ..actor.services
            },
            ..actor
        };
        let dir = jinn_testutil::tempdir();
        let state = actor.state.clone();
        let session_id = state.read().session.active_session_id().clone();
        // The catalog decides whether the session self-edits, so the fixture
        // seeds both shipped templates and names one per `freehand`.
        {
            let slices = state
                .read()
                .frontend
                .slices()
                .expect("slices attached")
                .clone();
            let cell = slices
                .reader::<jinn_system_templates_msg::SystemTemplates>(
                    &jinn_system_templates_msg::system_templates_slot(),
                )
                .expect("the catalog registers the template cell");
            cell.update(|slot| {
                slot.replace_templates(vec![
                    jinn_system_templates_msg::SystemTemplate {
                        name: jinn_system_templates::DEFAULT_SYSTEM_TEMPLATE.to_owned(),
                        description: String::new(),
                        source: String::new(),
                        self_edit: false,
                    },
                    jinn_system_templates_msg::SystemTemplate {
                        name: "freehand".to_owned(),
                        description: String::new(),
                        source: String::new(),
                        self_edit: true,
                    },
                ]);
            });
        }
        state.with_session(|view| {
            let session = view.session.map().get_or_create(&session_id);
            session.profile_mut().system_template = if freehand {
                "freehand".to_owned()
            } else {
                jinn_system_templates::DEFAULT_SYSTEM_TEMPLATE.to_owned()
            };
            session.profile_mut().model =
                jinn_core_types::ModelSelection::Single(format!("test/{model}"));
            session.set_cwd(dir.path.clone());
        });
        (actor, state, store, audit, dir)
    }

    /// Drives a Freehand session through one real continuation: seeds the
    /// history, mints a live turn, applies the tool-use edge, and runs the
    /// dispatch — returning what was published.
    async fn continue_once(
        actor: &SessionPersistenceActor,
        state: &State,
        audit: &jinn_kernel::common::services::BusAudit,
        dir: &jinn_testutil::JinnTempDir,
    ) -> jinn_inference_msg::SendToLlmProvider {
        let (session_id, _path) = seeded(state, dir);
        actor
            .services
            .turn_ledger
            .mint(
                &session_id,
                jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            )
            .expect("a fresh turn's mint must be admitted");
        let live = actor
            .services
            .turn_ledger
            .live(&session_id)
            .expect("live turn");
        let token = live.turn;
        let stream = live.stream.expect("live stream");
        actor
            .services
            .turn_ledger
            .ack_stream_ended(
                &session_id,
                &token,
                &stream,
                jinn_kernel::common::turn_ledger::Next::Continue,
            )
            .expect("the tool-use edge must be admitted");
        let coordinator = crate::session_actor::helpers::coordinator_for(actor);
        coordinator
            .test_continue_tool_loop(&session_id, actor.services.live_turn_token(&session_id))
            .await;
        crate::session_actor::helpers::deliver_bridge(actor, audit).await;
        audit
            .of_type::<jinn_inference_msg::SendToLlmProvider>()
            .pop()
            .expect("a continuation was published")
    }

    /// Drives one continuation after the model changed the file: mints the
    /// turn, writes `edited` over `transcript.json`, then runs the real
    /// continuation path — adopt the edit, then dispatch, so the footer and
    /// the export see the adopted history, exactly as the tool-call handler
    /// orders them.
    async fn continue_after_edit(
        actor: &SessionPersistenceActor,
        audit: &jinn_kernel::common::services::BusAudit,
        dir: &jinn_testutil::JinnTempDir,
        edited: &str,
    ) -> jinn_inference_msg::SendToLlmProvider {
        // Seed only a session that has no history yet: a test that primed
        // the session with `continue_once` already holds the exported
        // history, and seeding again would double it.
        let session_id = actor.state.read().session.active_session_id().clone();
        let path = transcript_path(&dir.path).expect("a bare file name joins");
        if actor.state.read().active_session().history().is_empty() {
            let _ = seeded(&actor.state, dir);
        }
        actor
            .services
            .turn_ledger
            .mint(
                &session_id,
                jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            )
            .expect("a fresh turn's mint must be admitted");
        let live = actor
            .services
            .turn_ledger
            .live(&session_id)
            .expect("live turn");
        let token = live.turn;
        let stream = live.stream.expect("live stream");
        actor
            .services
            .turn_ledger
            .ack_stream_ended(
                &session_id,
                &token,
                &stream,
                jinn_kernel::common::turn_ledger::Next::Continue,
            )
            .expect("the tool-use edge must be admitted");
        std::fs::write(&path, edited).expect("the model edits the file");
        actor.adopt_transcript_edit(&session_id).await;
        let coordinator = crate::session_actor::helpers::coordinator_for(actor);
        coordinator
            .test_continue_tool_loop(&session_id, actor.services.live_turn_token(&session_id))
            .await;
        crate::session_actor::helpers::deliver_bridge(actor, audit).await;
        audit
            .of_type::<jinn_inference_msg::SendToLlmProvider>()
            .pop()
            .expect("a continuation was published")
    }

    fn tool_content(message: &jinn_core_types::LlmMessage) -> &str {
        match message {
            jinn_core_types::LlmMessage::Tool { content, .. } => content,
            other => panic!("not a tool message: {other:?}"),
        }
    }

    fn texts(history: &[ChatEntry]) -> Vec<String> {
        history
            .iter()
            .map(|entry| match &entry.kind {
                ChatEntryKind::User { expanded, .. } => expanded.clone(),
                ChatEntryKind::Assistant(text) => text.clone(),
                ChatEntryKind::ToolResult { content, .. } => content.clone(),
                ChatEntryKind::Error(text) => format!("[error] {text}"),
                _ => String::new(),
            })
            .collect()
    }

    /// Seeds the session with a user turn and a completed bash call whose
    /// result is `ok`, exports it as the last dispatch would have, and
    /// returns the session id and the transcript path.
    fn seeded(
        state: &State,
        dir: &jinn_testutil::JinnTempDir,
    ) -> (
        jinn_core_types::SessionId,
        marked_path::MarkedPathBuf<marked_path::Absolute>,
    ) {
        let session_id = state.read().session.active_session_id().clone();
        let path = transcript_path(&dir.path).expect("a bare file name joins");
        state.with_session(|view| {
            let session = view.session.map().get_or_create(&session_id);
            for entry in [
                ChatEntry::user("run it"),
                ChatEntry::tool_call("c1", "bash", "{}"),
                ChatEntry::tool_result(
                    "c1",
                    "bash",
                    "ok",
                    jinn_core_types::ToolResultStatus::Success,
                ),
            ] {
                session.push_entry(entry);
            }
            let history = session.history().to_vec();
            let export = jinn_llm_support::transcript_export::serialize_history(
                &jinn_llm_support::entries_to_messages::entries_to_messages(&history),
            );
            write_transcript(path.as_ref(), &export).expect("seed export writes");
            session.record_transcript_export(
                export.hash.clone(),
                export.text.clone(),
                jinn_session_state::exported_span(&history),
            );
        });
        (session_id, path)
    }

    fn record(
        prompt: Option<u32>,
        cached: Option<u32>,
        received: u32,
    ) -> jinn_token_count_msg::TokenRecord {
        jinn_token_count_msg::TokenRecord {
            timestamp: jiff::Timestamp::UNIX_EPOCH,
            tokens_sent: 0,
            tokens_received: received,
            cost: None,
            model_used: None,
            prompt_tokens: prompt,
            cached_tokens: cached,
        }
    }

    #[rstest::rstest]
    fn footer_carries_turn_context_and_minutes() {
        // Given any turn.
        // When rendering the footer.
        let line = status_footer(3, 9_100, 12);

        // Then the three figures the session tracks are present, with no
        // cumulative token totals and no dollar sign.
        assert_eq!(line, "turn 3 | context 9100 tokens | 12 min elapsed");
        assert!(!line.contains("total in"));
        assert!(!line.contains('$'));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn edited_transcript_replaces_the_exported_span() {
        // Given a Freehand session whose exported tool result reads "ok".
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        let edited = r#"[{"role":"user","content":"run it"},{"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"shortened"}]"#;
        std::fs::write(&path, edited).expect("the model edits the file");

        // When the continuation adopts the edit.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the tool result the next request carries is the shortened one.
        let history = state.read().session.active_session().history().to_vec();
        let ChatEntryKind::ToolResult { content, .. } = &history[2].kind else {
            panic!(
                "expected the tool result at index 2, got {:?}",
                texts(&history)
            );
        };
        assert_eq!(content, "shortened");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn unedited_transcript_leaves_history_alone() {
        // Given a Freehand session whose file still holds the last export.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, _path) = seeded(&state, &dir);
        let before = texts(state.read().session.active_session().history());

        // When the continuation checks for an edit.
        actor.adopt_transcript_edit(&session_id).await;

        // Then history is exactly what it was — nothing added, nothing changed.
        let after = texts(state.read().session.active_session().history());
        assert_eq!(after, before);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn malformed_edit_keeps_history_appends_error_and_rewrites_file() {
        // Given a Freehand session whose file the model broke.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        let last_export = state
            .read()
            .session
            .active_session()
            .transcript()
            .last_export
            .clone();
        std::fs::write(&path, "[{role: user").expect("the model breaks the file");

        // When the continuation adopts the edit.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the file is back to the last export and an Error entry says why.
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            last_export.expect("an export was recorded")
        );
        let history = state.read().session.active_session().history().to_vec();
        assert!(
            matches!(&history[3].kind, ChatEntryKind::Error(text) if text.starts_with("transcript.json rejected"))
        );
    }

    /// A completion for the session's live turn, stamped `retryable` or not.
    fn completion(
        actor: &SessionPersistenceActor,
        session_id: &jinn_core_types::SessionId,
        reason: jinn_inference_msg::StreamCompletedReason,
        retryable: bool,
    ) -> jinn_inference_msg::StreamCompleted {
        let live = actor
            .services
            .turn_ledger
            .live(session_id)
            .expect("a live turn");
        jinn_inference_msg::StreamCompleted {
            session_id: session_id.clone(),
            reason,
            retryable,
            assistant_content: None,
            tool_calls: None,
            cost: None,
            provider_completion_tokens: None,
            provider_prompt_tokens: None,
            cached_tokens: None,
            thinking_content: None,
            dispatched_at: jiff::Timestamp::now(),
            model_used: None,
            turn: live.turn,
            stream: live.stream.unwrap_or_default(),
        }
    }

    /// Pushes the error entry the inference actor pushes before a
    /// `StreamCompleted(Error)`: the gate reads this text.
    fn push_provider_error(state: &State, text: &str) {
        let session_id = state.read().session.active_session_id().clone();
        state.with_session(|view| {
            let session = view.session.map().get_or_create(&session_id);
            session.push_entry(ChatEntry::error(text));
        });
    }

    /// Drives the session to a streaming turn whose file carries an adopted
    /// edit (the tool result shortened to "short"), with the pre-edit
    /// history held. Returns the session id, the file path, and the
    /// pre-edit texts.
    async fn adopted_edit_awaiting_verdict(
        actor: &SessionPersistenceActor,
        state: &State,
        dir: &jinn_testutil::JinnTempDir,
    ) -> (
        jinn_core_types::SessionId,
        marked_path::MarkedPathBuf<marked_path::Absolute>,
        Vec<String>,
    ) {
        let (session_id, path) = seeded(state, dir);
        let before = texts(state.read().session.active_session().history());
        let live = actor
            .services
            .turn_ledger
            .mint(
                &session_id,
                jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            )
            .expect("a fresh turn's mint must be admitted");
        let _ = live;
        std::fs::write(&path, r#"[{"role":"user","content":"run it"},{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"short"}]"#)
            .expect("the model shortens the tool result");
        actor.adopt_transcript_edit(&session_id).await;
        assert!(
            state
                .read()
                .session
                .active_session()
                .transcript()
                .pre_edit
                .is_some(),
            "the adopted edit is held pending the provider's verdict"
        );
        (session_id, path, before)
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn api_rejection_restores_the_pre_edit_history() {
        // Given a Freehand session whose adopted edit the provider refused.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, _path, before) = adopted_edit_awaiting_verdict(&actor, &state, &dir).await;
        push_provider_error(
            &state,
            "LLM stream error: Provider… test HTTP 400… bad tool_call_id",
        );
        let event = completion(
            &actor,
            &session_id,
            jinn_inference_msg::StreamCompletedReason::Error,
            false,
        );

        // When the non-retryable error settles.
        actor.on_stream_completed(&event).await;

        // Then history is the pre-edit history, above the revert's error
        // entry. The provider's own error entry sat after the exported span,
        // so the restore replaces it too: the model reads one line, the
        // revert's, which says what happened.
        let history = state.read().session.active_session().history().to_vec();
        let tail = history.len() - 1;
        assert_eq!(texts(&history[..tail]), before, "{history:?}");
        assert_eq!(history.len(), before.len() + 1, "{history:?}");
        assert!(
            matches!(&history[history.len() - 1].kind, ChatEntryKind::Error(text) if text.contains("the provider refused the edited context"))
        );
        assert!(
            state
                .read()
                .session
                .active_session()
                .transcript()
                .pre_edit
                .is_none(),
            "the held copy is consumed, not restored twice"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn api_rejection_rewrites_the_file_to_the_last_export() {
        // Given a Freehand session whose adopted edit the provider refused.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path, _before) = adopted_edit_awaiting_verdict(&actor, &state, &dir).await;
        let last_export = state
            .read()
            .session
            .active_session()
            .transcript()
            .last_export
            .clone()
            .expect("an export was recorded");
        push_provider_error(&state, "LLM stream error: context_length_exceeded");
        let event = completion(
            &actor,
            &session_id,
            jinn_inference_msg::StreamCompletedReason::Error,
            false,
        );

        // When the non-retryable error settles.
        actor.on_stream_completed(&event).await;

        // Then the file is back to the last export, byte for byte.
        assert_eq!(std::fs::read_to_string(&path).expect("file"), last_export);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_finished_completion_accepts_the_adopted_edit() {
        // Given a Freehand session whose adopted edit the provider answered.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, _path, before) = adopted_edit_awaiting_verdict(&actor, &state, &dir).await;
        let event = completion(
            &actor,
            &session_id,
            jinn_inference_msg::StreamCompletedReason::Finished,
            false,
        );

        // When the completion settles.
        actor.on_stream_completed(&event).await;

        // Then the edited history stands (the shortened result is in it)
        // and nothing is held any more.
        let history = texts(state.read().session.active_session().history());
        assert!(history.iter().any(|t| t == "short"), "{history:?}");
        assert_ne!(history, before);
        assert!(
            state
                .read()
                .session
                .active_session()
                .transcript()
                .pre_edit
                .is_none()
        );
    }

    #[rstest::rstest]
    #[case("LLM stream error: Provider… test HTTP 401… invalid_api_key")]
    #[case("LLM stream error: insufficient_quota")]
    #[case("LLM stream error: test HTTP 404… model not found")]
    #[case("LLM stream error: LLM provider error")]
    #[tokio::test]
    async fn an_account_or_transport_error_leaves_the_adopted_edit_alone(#[case] error: &str) {
        // Given a Freehand session whose adopted edit is awaiting the verdict.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path, _before) = adopted_edit_awaiting_verdict(&actor, &state, &dir).await;
        let edited_file = std::fs::read_to_string(&path).expect("file");
        push_provider_error(&state, error);
        let event = completion(
            &actor,
            &session_id,
            jinn_inference_msg::StreamCompletedReason::Error,
            false,
        );

        // When the non-retryable error settles.
        actor.on_stream_completed(&event).await;

        // Then the edit stands: history still edited, file untouched, no revert entry.
        let state = state.read();
        let session = state.session.active_session();
        assert!(
            texts(session.history()).iter().any(|t| t == "short"),
            "{:?}",
            texts(session.history())
        );
        assert!(
            !std::fs::read_to_string(&path)
                .expect("file")
                .ne(&edited_file)
        );
        assert!(
            !texts(session.history())
                .iter()
                .any(|t| t.contains("the provider refused the edited context")),
            "no revert entry: {:?}",
            texts(session.history())
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_error_without_an_adopted_edit_reverts_nothing() {
        // Given a Freehand session with no edit adopted since the last export.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, _path) = seeded(&state, &dir);
        let before = texts(state.read().session.active_session().history());
        actor
            .services
            .turn_ledger
            .mint(
                &session_id,
                jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            )
            .expect("a fresh turn's mint must be admitted");
        let event = completion(
            &actor,
            &session_id,
            jinn_inference_msg::StreamCompletedReason::Error,
            false,
        );

        // When the non-retryable error settles.
        actor.on_stream_completed(&event).await;

        // Then history is unchanged — no revert entry, no restore.
        assert_eq!(
            texts(state.read().session.active_session().history()),
            before
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_retryable_error_defers_without_reverting() {
        // Given a Freehand session whose adopted edit is awaiting the verdict,
        // streaming with an in-flight generation (the shape a deferral needs).
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path, _before) = adopted_edit_awaiting_verdict(&actor, &state, &dir).await;
        let edited_file = std::fs::read_to_string(&path).expect("file");
        // Arm the in-flight guard the deferral gate reads, the way a real
        // dispatch does: the stamped mint registers the stream.
        let grant = jinn_kernel::common::turn_ledger::mint_dispatch_with_stamp(
            &actor.services,
            &actor.state,
            &session_id,
            jinn_kernel::common::turn_ledger::MintKind::FreshTurn,
            jiff::Timestamp::now(),
        )
        .await
        .expect("the stamped mint registers the stream");
        let _ = grant;
        {
            let mut state = actor.state.write();
            state
                .active_session_mut()
                .append_stream_token("partial", jiff::Timestamp::now())
                .expect("a streaming index");
        }
        let event = completion(
            &actor,
            &session_id,
            jinn_inference_msg::StreamCompletedReason::Error,
            true,
        );

        // When the retryable error arrives.
        let deferred = crate::session_actor::helpers::coordinator_for(&actor)
            .test_defer_provider_error_settle(&event);

        // Then the turn is held for the watchdog, and the edit is untouched:
        // history still edited, file still edited, snapshot still held.
        assert!(deferred, "a live streaming turn's retryable error defers");
        assert_eq!(std::fs::read_to_string(&path).expect("file"), edited_file);
        let state = state.read();
        let session = state.session.active_session();
        assert!(
            texts(session.history()).iter().any(|t| t == "short"),
            "the edited history stands while the retry is pending"
        );
        assert!(
            session.transcript().pre_edit.is_some(),
            "the pre-edit copy is still held for the verdict"
        );
    }

    /// The exported file with its tool result's content rewritten to `new`.
    fn export_with_result(new: &str) -> String {
        serde_json::to_string(&[
            serde_json::json!({"role": "user", "content": "run it"}),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{
                "id": "c1", "type": "function",
                "function": {"name": "bash", "arguments": "{}"}
            }]}),
            serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": new}),
        ])
        .expect("serializes")
    }

    /// The exported file with one more user message appended.
    fn export_with_append() -> String {
        serde_json::to_string(&[
            serde_json::json!({"role": "user", "content": "run it"}),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{
                "id": "c1", "type": "function",
                "function": {"name": "bash", "arguments": "{}"}
            }]}),
            serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}),
            serde_json::json!({"role": "user", "content": "and then some"}),
        ])
        .expect("serializes")
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_edit_snapshots_the_pre_edit_history() {
        // Given a Freehand session whose file the model rewrote in place.
        let (actor, state, store, _audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_result("shortened")).expect("the model rewrites");

        // When the continuation adopts it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then a child session holds the pre-edit history, marked as a snapshot.
        let children = store.saved_children_of(&session_id);
        assert_eq!(children.len(), 1, "one snapshot per rewrite");
        let snapshot = &children[0];
        assert_eq!(
            snapshot.metadata.origin,
            jinn_session_msg::SessionOrigin::SelfEdit
        );
        assert_eq!(snapshot.metadata.parent_session, Some(session_id.clone()));
        assert_eq!(texts(&snapshot.entries), ["run it", "", "ok"]);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_snapshot_is_written_before_the_edit_is_adopted() {
        // Given a Freehand session whose file the model rewrote in place.
        let (actor, state, store, _audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_result("shortened")).expect("the model rewrites");

        // When the continuation adopts it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the snapshot is the pre-edit history, not the spliced one.
        let snapshot = store
            .saved_children_of(&session_id)
            .pop()
            .expect("a snapshot");
        assert_eq!(texts(&snapshot.entries), ["run it", "", "ok"]);
        let live = state.read().session.active_session().history().to_vec();
        assert_eq!(texts(&live), ["run it", "", "shortened"]);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_append_adopts_without_a_snapshot() {
        // Given a Freehand session whose file the model only appended to.
        let (actor, state, store, _audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_append()).expect("the model appends");

        // When the continuation adopts it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the append is in history and no snapshot was written.
        let live = state.read().session.active_session().history().to_vec();
        assert_eq!(texts(&live), ["run it", "", "ok", "and then some"]);
        assert!(store.saved_children_of(&session_id).is_empty());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_adopted_rewrite_announces_that_snapshots_changed() {
        // Given a Freehand session whose file the model rewrote in place.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_result("shortened")).expect("the model rewrites");
        audit.clear();

        // When the continuation adopts it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the store is told the set of snapshots changed.
        assert_eq!(
            audit
                .of_type::<jinn_session_store_msg::TranscriptSnapshotsChanged>()
                .len(),
            1
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_refused_rewrite_announces_no_snapshot_change() {
        // Given a Freehand session with a rewritten file and a store that cannot save.
        let (actor, state, store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_result("shortened")).expect("the model rewrites");
        store.set_fail_save(true);
        audit.clear();

        // When the continuation tries to adopt it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then nothing claims the set changed: no snapshot was written.
        assert!(
            audit
                .of_type::<jinn_session_store_msg::TranscriptSnapshotsChanged>()
                .is_empty()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_adopted_append_announces_no_snapshot_change() {
        // Given a Freehand session whose file the model only appended to.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_append()).expect("the model appends");
        audit.clear();

        // When the continuation adopts it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then nothing claims the set changed: an append writes no snapshot.
        assert!(
            audit
                .of_type::<jinn_session_store_msg::TranscriptSnapshotsChanged>()
                .is_empty()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_snapshot_save_refuses_the_edit() {
        // Given a Freehand session with a rewritten file and a store that cannot save.
        let (actor, state, store, _audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        let before = state.read().session.active_session().history().to_vec();
        std::fs::write(&path, export_with_result("shortened")).expect("the model rewrites");
        store.set_fail_save(true);

        // When the continuation tries to adopt it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then history is unchanged, the model is told why, and the file is reverted.
        let live = state.read().session.active_session().history().to_vec();
        let last = live.last().expect("an entry was pushed");
        assert!(
            matches!(&last.kind, ChatEntryKind::Error(text) if text.contains("snapshot")),
            "{:?}",
            last.kind
        );
        assert_eq!(texts(&live[..live.len() - 1]), texts(&before));
        let on_disk = std::fs::read_to_string(path.as_ref()).expect("file present");
        assert!(
            on_disk.contains("\"ok\""),
            "the reverted file is the last export: {on_disk}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_refused_edit_writes_no_snapshot() {
        // Given a Freehand session with a rewritten file and a store that cannot save.
        let (actor, state, store, _audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_result("shortened")).expect("the model rewrites");
        store.set_fail_save(true);

        // When the continuation tries to adopt it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then no child session exists for the refused edit.
        assert!(store.saved_children_of(&session_id).is_empty());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn abehavioral_session_adopts_nothing_and_snapshots_nothing() {
        // Given a behavioral session whose file was rewritten anyway.
        let (actor, state, store, _audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", false).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, export_with_result("shortened")).expect("the file changes");

        // When the continuation runs.
        actor.adopt_transcript_edit(&session_id).await;

        // Then history and the store are both untouched.
        let live = state.read().session.active_session().history().to_vec();
        assert_eq!(texts(&live), ["run it", "", "ok"]);
        assert!(store.saved_children_of(&session_id).is_empty());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_malformed_edit_rejection_is_in_context() {
        // Given a Freehand session whose file the model broke.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, "[{role: user").expect("the model breaks the file");

        // When the continuation refuses the edit.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the rejection entry is in context, so the model reads it.
        let history = state.read().session.active_session().history().to_vec();
        let last = history.last().expect("an entry was pushed");
        assert!(
            matches!(&last.kind, ChatEntryKind::Error(text) if text.starts_with("transcript.json rejected")),
            "{:?}",
            last.kind
        );
        assert!(
            last.is_in_context(),
            "the model must see why its edit was refused"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_ordinary_error_entry_stays_out_of_context() {
        // Given a Freehand session with a plain provider error in history.
        let (_actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        seeded(&state, &dir);
        push_provider_error(&state, "provider unreachable");

        // When reading it back.
        let history = state.read().session.active_session().history().to_vec();
        let last = history.last().expect("an entry was pushed");

        // Then it is excluded, exactly as before.
        assert!(!last.is_in_context());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn missing_transcript_appends_error_and_rewrites_file() {
        // Given a Freehand session whose file was deleted.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::remove_file(&path).expect("the model deletes the file");

        // When the continuation looks for it.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the file is restored and an Error entry names the absence.
        assert!(std::path::Path::new(path.as_ref()).exists());
        let history = state.read().session.active_session().history().to_vec();
        assert!(matches!(&history[3].kind, ChatEntryKind::Error(text) if text.contains("missing")));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn behavioral_session_adoption_changes_nothing() {
        // Given a behavioral session with the same seeded file.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", false).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, "garbage").expect("the file is irrelevant here");
        let before = state.read().session.active_session().history().len();

        // When the continuation runs its adoption step.
        actor.adopt_transcript_edit(&session_id).await;

        // Then nothing changed: no error entry, history untouched.
        let session = state.read().session.active_session().clone();
        assert_eq!(session.history().len(), before);
        assert_eq!(std::fs::read_to_string(&path).expect("file"), "garbage");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_registered_model_on_a_skipped_backend_is_left_alone() {
        // Given a Freehand session on a model whose backend the registry skipped.
        let (actor, state, _audit, dir) = freehand_actor("claude", "anthropic", true).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, "[{role: user").expect("a broken file would be rejected if read");
        let before = state.read().session.active_session().history().len();

        // When the continuation runs its adoption step.
        actor.adopt_transcript_edit(&session_id).await;

        // Then no adoption ran: history unchanged, file untouched.
        assert_eq!(
            state.read().session.active_session().history().len(),
            before
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            "[{role: user"
        );
    }

    #[rstest::rstest]
    fn footer_has_no_harness_prefix_inside_the_block() {
        // Given the footer text for any turn.
        let line = status_footer(2, 10, 0);

        // When reading its start.
        // Then it begins with the turn index: the block tag is the only marker.
        assert!(line.starts_with("turn 2 |"), "got {line:?}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_adopted_edit_announces_itself_once_as_the_first_harness_line() {
        // Given a self-editing session whose file the model rewrote during
        // its last tool call.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let _ = continue_once(&actor, &state, &audit, &dir).await;
        audit.clear();

        // When the continuation is dispatched.
        let published =
            continue_after_edit(&actor, &audit, &dir, &export_with_result("shortened")).await;

        // Then the change notice is the first line of the harness block, with
        // the before and after entry counts, ahead of the footer.
        let content = tool_content(published.messages.last().expect("a last message"));
        let block = content
            .split("<harness>")
            .nth(1)
            .expect("a harness block rides");
        let first = block.trim_start().lines().next().expect("a first line");
        assert!(
            first.starts_with("you changed transcript.json: ")
                && first.contains(" entries → ")
                && first.ends_with(" entries; your current tool call follows this note."),
            "got {first:?}"
        );
        assert!(
            block.contains("turn "),
            "the footer follows the notice: {block}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_change_notice_is_gone_on_the_dispatch_after_it_rode() {
        // Given a session whose edit was adopted and announced once.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let _ = continue_once(&actor, &state, &audit, &dir).await;
        let first =
            continue_after_edit(&actor, &audit, &dir, &export_with_result("shortened")).await;
        assert!(
            tool_content(first.messages.last().expect("a last message"))
                .contains("you changed transcript.json")
        );
        audit.clear();

        // When the next continuation is dispatched.
        let published = continue_once(&actor, &state, &audit, &dir).await;

        // Then no notice rides — the footer alone.
        let content = tool_content(published.messages.last().expect("a last message"));
        assert!(
            !content.contains("you changed transcript.json"),
            "{content}"
        );
        assert!(content.contains("turn "), "{content}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_count_preserving_edit_still_announces() {
        // Given a session whose file the model rewrote in place: the same
        // number of entries, one of them changed.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let _ = continue_once(&actor, &state, &audit, &dir).await;
        audit.clear();

        // When the continuation is dispatched.
        let published =
            continue_after_edit(&actor, &audit, &dir, &export_with_result("shortened")).await;

        // Then the notice reports equal counts — an edit keyed on bytes, not
        // on the count moving.
        let content = tool_content(published.messages.last().expect("a last message"));
        let counts = content
            .split("you changed transcript.json: ")
            .nth(1)
            .and_then(|rest| rest.split(" entries;").next())
            .expect("a notice with counts");
        let (before, after) = counts.split_once(" entries → ").expect("before → after");
        assert_eq!(
            before, after,
            "a same-length rewrite still announces: {counts}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_malformed_edit_announces_the_reason_once() {
        // Given a session whose file the model wrote malformed JSON into.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let _ = continue_once(&actor, &state, &audit, &dir).await;
        audit.clear();

        // When the continuation is dispatched.
        let published = continue_after_edit(&actor, &audit, &dir, "not json").await;

        // Then the refusal rides in the same voice and names that the
        // previous context was kept — on the last tool result in the request.
        let content = published
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                jinn_core_types::LlmMessage::Tool { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .expect("a tool result rides");
        assert!(
            content.contains("you changed transcript.json but it could not be loaded: ")
                && content.contains("; the previous context was kept."),
            "{content}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn neither_the_notice_nor_the_footer_is_a_chat_entry() {
        // Given a session whose edit was adopted and announced.
        let (actor, state, _store, audit, dir) =
            freehand_actor_with_store("gpt", "openai-compat", true).await;
        let _ = continue_once(&actor, &state, &audit, &dir).await;
        let _ = continue_after_edit(&actor, &audit, &dir, &export_with_result("shortened")).await;

        // When reading the persisted history.
        let live = state.read().session.active_session().history().to_vec();

        // Then no entry carries the notice or the footer text.
        let all = texts(&live).join("\n");
        assert!(!all.contains("you changed transcript.json"), "{all}");
        assert!(!all.contains("min elapsed"), "{all}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn continuation_request_ends_with_a_decorated_tool_message() {
        // Given a Freehand session on an OpenAI-compatible model.
        let (actor, state, audit, dir) = freehand_actor("gpt", "openai-compat", true).await;

        // When the continuation dispatches.
        let published = continue_once(&actor, &state, &audit, &dir).await;

        // Then the last message is the tool result carrying the block, and
        // no user message is a footer.
        let last = published.messages.last().expect("a last message");
        assert!(matches!(last, jinn_core_types::LlmMessage::Tool { .. }));
        assert!(tool_content(last).ends_with("</harness>"), "got {last:?}");
        assert!(
            !published.messages.iter().any(|m| matches!(m,
                jinn_core_types::LlmMessage::User { content, .. } if content.starts_with("[harness]"))),
            "no user-role footer may ride"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn footer_turn_index_is_the_dispatch_count() {
        // Given a Freehand session that has already made one dispatch, and
        // whose history holds three user turns — so a user-turn count would
        // read far higher than the dispatch count.
        let (actor, state, audit, dir) = freehand_actor("gpt", "openai-compat", true).await;
        let session_id = state.read().session.active_session_id().clone();
        state.with_session(|view| {
            view.session
                .map()
                .get_or_create(&session_id)
                .push_token_record(record(Some(10), None, 1));
        });

        // When the continuation — the second dispatch — runs.
        let published = continue_once(&actor, &state, &audit, &dir).await;

        // Then the block reads the dispatch count, not the user-turn count.
        let last = published.messages.last().expect("a last message");
        let content = tool_content(last);
        assert!(content.contains("<harness>\nturn 2 |"), "got {content:?}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn continuation_transcript_matches_the_published_request() {
        // Given a Freehand session.
        let (actor, state, audit, dir) = freehand_actor("gpt", "openai-compat", true).await;

        // When the continuation dispatches.
        let published = continue_once(&actor, &state, &audit, &dir).await;

        // Then the staged export's tool content equals the published one.
        let last = published.messages.last().expect("a last message");
        let text = state
            .read()
            .session
            .active_session()
            .transcript()
            .last_export
            .clone()
            .expect("an export was staged");
        let export: serde_json::Value = serde_json::from_str(&text).expect("json");
        let tools: Vec<&serde_json::Value> = export
            .as_array()
            .expect("an array")
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        let exported = tools.last().expect("a tool object")["content"]
            .as_str()
            .expect("string content");
        assert_eq!(exported, tool_content(last));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn behavioral_session_is_undecorated() {
        // Given a behavioral session on the same backend.
        let (actor, state, audit, dir) = freehand_actor("gpt", "openai", false).await;

        // When the continuation dispatches.
        let published = continue_once(&actor, &state, &audit, &dir).await;

        // Then nothing carries the block.
        assert!(
            !format!("{:?}", published.messages).contains("</harness>"),
            "behavioral requests must be untouched"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_session_on_a_skipped_backend_is_undecorated() {
        // Given a Freehand session on a model whose backend the registry skipped.
        let (actor, state, audit, dir) = freehand_actor("claude", "anthropic", true).await;

        // When the continuation dispatches.
        let published = continue_once(&actor, &state, &audit, &dir).await;

        // Then nothing carries the block.
        assert!(
            !format!("{:?}", published.messages).contains("</harness>"),
            "only transcript-capable backends carry the footer"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn no_footer_entry_is_ever_persisted() {
        // Given a Freehand session.
        let (actor, state, audit, dir) = freehand_actor("gpt", "openai-compat", true).await;

        // When the continuation dispatches.
        let _ = continue_once(&actor, &state, &audit, &dir).await;

        // Then no history entry carries the block or the old prefix.
        let history = state.read().session.active_session().history().to_vec();
        for entry in &history {
            let text = entry.text();
            assert!(
                !text.contains("<harness>") && !text.starts_with("[harness]"),
                "got {text:?}"
            );
        }
    }
}
