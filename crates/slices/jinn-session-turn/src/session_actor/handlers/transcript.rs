//! Freehand transcript adoption and the status footer — the two things a
//! continuation does before it dispatches.
//!
//! The model was told it may edit `transcript.json` with the shell while a
//! tool call ran. This module is the harness's half of that bargain: read
//! the file back, and either take the model's version as the context or
//! tell it, in an `Error` entry it will read, why the edit was refused.
//! Either way the turn continues on a well-formed history, and a one-line
//! footer says where things stand in place of the auto-compaction Freehand
//! mode does not run.

use jinn_core_types::{ChatEntry, SessionId};
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_llm_support::transcript_export::{
    TranscriptExport, backend_uses_transcript, hash_bytes, read_transcript, transcript_path,
    write_transcript,
};
use jinn_llm_support::transcript_import::{import_transcript, rejection_message};
use jinn_session_state::{ChatSessionState, splice_over_span};

use super::super::SessionPersistenceActor;

/// The one status line appended after every adoption check, in the paper's
/// shape minus cost.
#[must_use]
pub fn status_footer(
    turn: u32,
    context_tokens: u32,
    totals: TokenTotals,
    elapsed_min: i64,
) -> String {
    format!(
        "[harness] turn {turn} | context {context_tokens} tokens | total in {} (cached {}) out {} | {elapsed_min} min elapsed",
        totals.input, totals.cached, totals.output
    )
}

/// Cumulative provider-reported token counts over the session's ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenTotals {
    /// Sum of `prompt_tokens`.
    pub input: u64,
    /// Sum of `cached_tokens`.
    pub cached: u64,
    /// Sum of `tokens_received`.
    pub output: u64,
}

impl TokenTotals {
    /// Sums the ledger. Records the provider has not reported yet
    /// (`None`) contribute nothing, the same way the status bar reads them.
    #[must_use]
    pub fn from_ledger(records: &[jinn_token_count_msg::TokenRecord]) -> Self {
        records.iter().fold(Self::default(), |totals, record| Self {
            input: totals.input + u64::from(record.prompt_tokens.unwrap_or_default()),
            cached: totals.cached + u64::from(record.cached_tokens.unwrap_or_default()),
            output: totals.output + u64::from(record.tokens_received),
        })
    }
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
    pub(in crate::session_actor) async fn adopt_transcript_edit(&self, session_id: &SessionId) {
        let staged = self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            if !transcript_active(session, &self.services.provider_registry) {
                return None;
            }
            let path = transcript_path(session.cwd()).ok();
            let outcome = match path.as_ref() {
                None => Some(Adoption::Rejected(
                    "transcript path is not representable".to_owned(),
                )),
                Some(path) => read_and_decide(session, path.as_ref()),
            };
            Some((path, outcome))
        });
        let Some((path, outcome)) = staged else {
            return;
        };
        if let Some(outcome) = outcome {
            self.record_outcome(session_id, path.as_ref(), outcome)
                .await;
        }
        self.append_status_footer(session_id);
    }

    /// Pushes the entry an adoption outcome produced (if any) and re-writes
    /// the file when the edit was refused.
    async fn record_outcome(
        &self,
        session_id: &SessionId,
        path: Option<&marked_path::MarkedPathBuf<marked_path::Absolute>>,
        outcome: Adoption,
    ) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            let path = path.map(marked_path::MarkedPathBuf::as_ref);
            match outcome {
                Adoption::Adopted(hash) => session.transcript_mut().record_adopted(hash),
                Adoption::Rejected(reason) => {
                    session.push_entry(ChatEntry::error(reason));
                    revert_file(session, path);
                }
                Adoption::Missing => {
                    session.push_entry(ChatEntry::error(
                        "transcript.json is missing; the previous context was kept",
                    ));
                    revert_file(session, path);
                }
            }
        });
        super::super::helpers::emit_history_appended(self.bus(), session_id).await;
    }

    /// Writes the one-line status footer for Freehand sessions: the previous
    /// footer is retired first, so the context carries exactly one — the
    /// meter's current reading, not a tape of past ones. The turn index
    /// excludes footers, which are not turns.
    pub(in crate::session_actor) fn append_status_footer(&self, session_id: &SessionId) {
        self.state.with_session(|view| {
            let session = view.session.map().get_or_create(session_id);
            if !session.profile().freehand {
                return;
            }
            let _ = session.edit_history().remove_status_footers();
            let turn = jinn_session_state::turn_count_excluding_footers(
                session.history(),
                session.fork_ordinal(),
            );
            let context_tokens = session.context_size().unwrap_or_default();
            let totals = TokenTotals::from_ledger(session.token_ledger());
            let elapsed_min = session.token_ledger().first().map_or(0, |record| {
                super::streaming::elapsed_ms(record.timestamp) / 60_000
            });
            session.push_entry(ChatEntry::user(status_footer(
                turn,
                context_tokens,
                totals,
                elapsed_min,
            )));
        });
    }
}

/// Rewrites the file from the last export and records its hash, so the
/// next continuation does not read the refused edit again.
fn revert_file(session: &mut ChatSessionState, path: Option<&std::path::Path>) {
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

/// Reads the file and decides what to do with it: nothing when its bytes
/// are the last export's, adopt when they differ and parse, reject when
/// they differ and do not.
fn read_and_decide(session: &mut ChatSessionState, path: &std::path::Path) -> Option<Adoption> {
    match read_transcript(path) {
        Ok(None) => Some(Adoption::Missing),
        Ok(Some(current)) => {
            if Some(&current.hash) == session.transcript().hash.as_ref() {
                None
            } else {
                Some(adopt(session, current))
            }
        }
        Err(error) => Some(Adoption::Rejected(format!("{error}"))),
    }
}

/// What reading the file decided.
enum Adoption {
    /// The edit was valid; the hash is the adopted file's.
    Adopted(String),
    /// The file is gone.
    Missing,
    /// The edit was invalid; the string is the reason.
    Rejected(String),
}

/// Whether adoption applies to this session right now.
fn transcript_active(
    session: &ChatSessionState,
    registry: &jinn_kernel::ProviderRegistryService,
) -> bool {
    let profile = session.profile();
    if !profile.freehand {
        return false;
    }
    let model = match &profile.model {
        jinn_core_types::ModelSelection::Single(model) => Some(model.clone()),
        jinn_core_types::ModelSelection::Alloy { models, .. } => models.first().cloned(),
    };
    backend_uses_transcript(model.as_deref(), registry)
}

/// Reads the edited file into entries and splices them over the exported
/// span; on a rejected edit, records the reason and leaves history alone.
fn adopt(session: &mut ChatSessionState, current: TranscriptExport) -> Adoption {
    match import_transcript(&current.text) {
        Ok(entries) => {
            let history = session.history().to_vec();
            let span = session.transcript().span_or_whole(history.len());
            session.restore_history(splice_over_span(&history, span, entries));
            Adoption::Adopted(current.hash)
        }
        Err(error) => {
            // The restore above did not run: history is exactly what the
            // last dispatch sent.
            Adoption::Rejected(rejection_message(&error))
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
        let (actor, audit) = super::super::super::helpers::test_actor_recording().await;
        let actor = SessionPersistenceActor { ..actor };
        let registry = jinn_provider_config::ProviderRegistry::from_config(ProvidersConfig {
            providers: BTreeMap::from([(
                "test".to_owned(),
                ProviderEntry {
                    model_info: Vec::new(),
                    backend: backend.to_owned(),
                    models: vec![model.to_owned()],
                    base_url: None,
                    api_key_env: None,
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
        state.with_session(|view| {
            let session = view.session.map().get_or_create(&session_id);
            session.profile_mut().freehand = freehand;
            session.profile_mut().model =
                jinn_core_types::ModelSelection::Single(format!("test/{model}"));
            session.set_cwd(dir.path.clone());
        });
        (actor, state, audit, dir)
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
    fn footer_carries_turn_context_totals_and_minutes_without_cost() {
        // Given one completed round of numbers.
        let totals = TokenTotals {
            input: 1_200,
            cached: 800,
            output: 340,
        };

        // When rendering the footer.
        let line = status_footer(3, 9_100, totals, 12);

        // Then every figure is present and there is no dollar sign.
        assert_eq!(
            line,
            "[harness] turn 3 | context 9100 tokens | total in 1200 (cached 800) out 340 | 12 min elapsed"
        );
        assert!(!line.contains('$'));
    }

    #[rstest::rstest]
    fn totals_sum_only_provider_reported_fields() {
        // Given two records, one with usage not yet reported.
        let records = vec![record(Some(100), Some(40), 10), record(None, None, 5)];

        // When summing.
        let totals = TokenTotals::from_ledger(&records);

        // Then `None` contributes nothing and received tokens still count.
        assert_eq!(
            totals,
            TokenTotals {
                input: 100,
                cached: 40,
                output: 15
            }
        );
    }

    #[rstest::rstest]
    fn footer_entry_is_an_in_context_user_entry() {
        // Given the footer text.
        let entry = ChatEntry::user(status_footer(1, 10, TokenTotals::default(), 0));

        // When checking how it reads.
        // Then it is a user entry, so the next export carries it.
        assert!(matches!(entry.kind, ChatEntryKind::User { .. }));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn edited_transcript_replaces_the_exported_span() {
        // Given a Freehand session whose exported tool result reads "ok".
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", true).await;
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
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", true).await;
        let (session_id, _path) = seeded(&state, &dir);
        let before = texts(state.read().session.active_session().history());

        // When the continuation checks for an edit.
        actor.adopt_transcript_edit(&session_id).await;

        // Then no entry was added or changed besides the footer.
        let after = texts(state.read().session.active_session().history());
        assert_eq!(after[..before.len()], before);
        assert!(
            after.len() == before.len() + 1,
            "only the footer: {after:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn malformed_edit_keeps_history_appends_error_and_rewrites_file() {
        // Given a Freehand session whose file the model broke.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", true).await;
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

    #[rstest::rstest]
    #[tokio::test]
    async fn missing_transcript_appends_error_and_rewrites_file() {
        // Given a Freehand session whose file was deleted.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", true).await;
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
    async fn behavioral_session_appends_no_error_and_no_footer() {
        // Given a behavioral session with the same seeded file.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", false).await;
        let (session_id, path) = seeded(&state, &dir);
        std::fs::write(&path, "garbage").expect("the file is irrelevant here");
        let before = state.read().session.active_session().history().len();

        // When the continuation runs its adoption step.
        actor.adopt_transcript_edit(&session_id).await;

        // Then nothing changed: no error entry, no footer, file untouched.
        let session = state.read().session.active_session().clone();
        assert_eq!(session.history().len(), before);
        assert_eq!(std::fs::read_to_string(&path).expect("file"), "garbage");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn anthropic_backend_session_is_left_alone() {
        // Given a Freehand session on the Anthropic adapter.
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
    #[tokio::test]
    async fn continuation_appends_exactly_one_status_footer() {
        // Given a Freehand session that already carries a stale footer.
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", true).await;
        let (session_id, _path) = seeded(&state, &dir);
        state.write().active_session_mut().push_entry(ChatEntry::user(
            "[harness] turn 1 | context 10 tokens | total in 0 (cached 0) out 0 | 0 min elapsed",
        ));

        // When the continuation writes the footer.
        actor.adopt_transcript_edit(&session_id).await;

        // Then exactly one footer is in context — the stale one was retired.
        let history = state.read().session.active_session().history().to_vec();
        let footers: Vec<&ChatEntry> = history
            .iter()
            .filter(|entry| entry.is_status_footer())
            .collect();
        assert_eq!(footers.len(), 1, "got {:?}", texts(&history));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn footer_turn_index_is_not_inflated_by_footers() {
        // Given a Freehand session with two real user turns and one stale
        // footer already in context (the seeded tool loop plus a user turn).
        let (actor, state, _audit, dir) = freehand_actor("gpt", "openai", true).await;
        let (session_id, _path) = seeded(&state, &dir);
        state.write().active_session_mut().push_entry(ChatEntry::user(
            "[harness] turn 1 | context 10 tokens | total in 0 (cached 0) out 0 | 0 min elapsed",
        ));
        state
            .write()
            .active_session_mut()
            .push_entry(ChatEntry::user("second"));

        // When the continuation writes the footer.
        actor.adopt_transcript_edit(&session_id).await;

        // Then the footer's turn index counts only the real turns.
        let history = state.read().session.active_session().history().to_vec();
        let last = texts(&history).pop().expect("a footer");
        assert!(last.starts_with("[harness] turn 2 |"), "got {last:?}");
    }
}
