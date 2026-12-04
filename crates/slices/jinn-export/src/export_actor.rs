//! The export actor — writes a session to one self-contained file.
//!
//! Handles [`ExportSessionToFile`]. The handler captures a
//! [`SessionSnapshot`] of the target session under the state **read** lock,
//! drops the guard, and only then resolves the path, renders, and writes —
//! all of it inside `tokio::task::spawn_blocking`.
//!
//! The ordering is load-bearing rather than tidy. Path resolution stats the
//! filesystem (to climb the default-name ladder) and rendering walks every
//! entry including base64-encoding any attached images; doing either under
//! the lock would block the render thread for the length of a large session.
//! The `spawn_blocking` closure owns its snapshot and its arguments outright —
//! it cannot borrow the guard, and must not.
//!
//! The session to render comes from [`crate::snapshot`]: live state first,
//! then the session store, so an archived chat exports without being
//! activated.
//!
//! The outcome is always visible twice. In the chat: success pushes a
//! transient notice naming the written file, and every failure — no exporter
//! for the extension, unknown session, unwritable directory — pushes an
//! `Error` entry naming the reason. On the bus: exactly one of
//! [`ExportCompleted`] or [`ExportFailed`], the latter carrying the stage
//! that failed so a caller that is not reading the chat (the remote slice's
//! `POST /export`) can map the outcome without parsing a sentence. Nothing is
//! written when the export fails, and nothing is reported from inside the
//! blocking closure.

use error_stack::{IntoReport as _, Report};
use jinn_core_types::SessionId;
use jinn_core_types::chat_entry::ChatEntry;
use jinn_export_msg::ExportCompleted;
use jinn_export_msg::ExportFailed;
use jinn_export_msg::ExportFailureReason;
use jinn_export_msg::ExportSessionToFile;
use jinn_export_msg::lookup::LookupError;
use jinn_kernel::Services;
use jinn_kernel::common::state::State;
use jinn_session_history_msg::PushChatEntry;
use jinn_session_state::snapshot::SessionSnapshot;
use tracing::warn;
use trouper::actor::ActorPath;
use trouper::actor::MsgHandler;
use trouper::actor::ServiceActor;
use trouper::context::MsgCtx;
use trouper::inbox::OverloadPolicy;
use trouper::registry::RegistryError;
use trouper::system::ActorSystem;

use crate::document::project_document;
use crate::format::format_for_path;
use crate::format::unsupported_extension_error;
use crate::path::resolve_export_path;
use crate::snapshot::snapshot;
use marked_path::{Absolute, MarkedPathAccess, MarkedPathBuf};

/// The export actor's static trouper path.
pub const EXPORT_PATH: &str = "export";

/// Why an export could not be written.
///
/// Variants carry everything the chat entry renders in their message: the
/// actor pushes the `Report`'s `Display` into the failure entry, and it
/// prints only the outermost context.
#[derive(Debug, wherror::Error)]
pub enum ExportWriteError {
    /// No loaded session and no stored session carries the id.
    #[error("cannot export: no session with id {session_id}")]
    UnknownSession {
        /// The id neither live state nor the store knows.
        session_id: String,
    },
    /// The session store could not be read, so whether the session exists is
    /// unknown.
    #[error("cannot read the session store: {0}")]
    Store(String),
    /// The destination argument could not be resolved to a path.
    #[error("cannot resolve export destination: {reason}")]
    ResolvePath {
        /// What the user can do about it, in one sentence.
        reason: String,
    },
    /// The destination's extension names no writer this slice has.
    #[error("{reason}")]
    UnsupportedExtension {
        /// A ready-to-render sentence naming the supported extensions.
        reason: String,
    },
    /// The rendered file could not be written.
    #[error("cannot write {path}: {detail}")]
    Write {
        /// The destination path.
        path: String,
        /// The filesystem's complaint.
        detail: String,
    },
    /// The blocking worker panicked before producing a result.
    #[error("export worker panicked: {detail}")]
    WorkerPanicked {
        /// The panic payload.
        detail: String,
    },
}

impl ExportWriteError {
    /// The stage that failed, as [`ExportFailed`] carries it to a bus
    /// listener that is not reading the chat.
    #[must_use]
    pub const fn reason(&self) -> ExportFailureReason {
        match self {
            Self::UnknownSession { .. } | Self::Store(_) => ExportFailureReason::UnknownSession,
            Self::ResolvePath { .. } => ExportFailureReason::ResolvePath,
            Self::UnsupportedExtension { .. } => ExportFailureReason::UnsupportedExtension,
            Self::Write { .. } => ExportFailureReason::Write,
            Self::WorkerPanicked { .. } => ExportFailureReason::WorkerPanicked,
        }
    }
}

/// Dependencies for [`ExportActor`].
#[derive(Clone)]
pub struct ExportActorDeps {
    /// Shared application state, for snapshotting a loaded session.
    pub state: State,
    /// The services container, for the session store a session that is not
    /// in memory (archived or unloaded) is read from. The read never inserts
    /// it into live state.
    pub services: Services,
}

/// The export actor.
pub struct ExportActor {
    state: State,
    services: Services,
}

impl ServiceActor for ExportActor {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "trait contract: init is never called (spawn uses init_with)"
    )]
    async fn init(_args: &trouper::json::Json) -> Result<Self, error_stack::Report<RegistryError>> {
        // Never called: the spawn helper injects the deps via `init_with`.
        Err(
            error_stack::IntoReport::into_report(RegistryError::InvalidSpec)
                .attach("ExportActor is spawned via init_with"),
        )
    }
}

impl ExportActor {
    /// Spawns the actor at its static trouper path and returns the path.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "port convention: spawn takes owned deps and clones into init_with"
    )]
    pub fn spawn(system: &ActorSystem, deps: ExportActorDeps) -> ActorPath {
        let path = ActorPath::new(EXPORT_PATH);
        trouper::builder::spawn_service_builder::<Self>(system)
            .at(path.clone())
            .init_with({
                let deps = deps.clone();
                move || {
                    let deps = deps.clone();
                    Box::pin(async move {
                        Ok(Self {
                            state: deps.state,
                            services: deps.services,
                        })
                    })
                }
            })
            .handles::<ExportSessionToFile>()
            // trouper enforces an emit gate: an outbound message that the
            // actor has not declared here is dead-lettered at flush and
            // never routes. Without these two lines the export writes its
            // file and then says nothing at all.
            .emits::<PushChatEntry>()
            .emits::<ExportCompleted>()
            // Without this the failure event is dropped at flush, and a
            // caller awaiting it (`POST /export`) waits out its deadline.
            .emits::<ExportFailed>()
            .mailbox(16, OverloadPolicy::Block)
            .start();
        path
    }

    /// Handles an export request end to end.
    ///
    /// The snapshot is taken under the state read lock (or read from the
    /// store), and the guard is released before anything slow runs. Every
    /// failure — an unknown session as much as an unwritable destination —
    /// leaves through one path that reports it in the chat and on the bus.
    pub async fn handle_export(&self, msg: &ExportSessionToFile, ctx: &mut MsgCtx<'_>) {
        let result = match snapshot(&self.services, &self.state, &msg.session_id).await {
            Ok(snapshot) => self.render_and_write(msg, snapshot).await,
            Err(report) => Err(report
                .downcast_ref::<LookupError>()
                .map_or_else(
                    || ExportWriteError::Store(report.to_string()),
                    lookup_write_error,
                )
                .into_report()),
        };

        match result {
            Ok(path) => {
                if msg.report_in_chat {
                    Self::report_written(&msg.session_id, &path, ctx);
                }
                ctx.publish(ExportCompleted {
                    session_id: msg.session_id.clone(),
                    path,
                });
            }
            Err(report) => Self::report_error(&msg.session_id, &report, msg.report_in_chat, ctx),
        }
    }

    /// Resolves the path, renders the document, and writes the file.
    ///
    /// Everything here runs on a blocking worker: it stats the filesystem,
    /// walks every entry, and base64-encodes any attached images. The
    /// closure owns the snapshot and the requested path outright.
    async fn render_and_write(
        &self,
        msg: &ExportSessionToFile,
        snapshot: SessionSnapshot,
    ) -> Result<MarkedPathBuf<Absolute>, Report<ExportWriteError>> {
        let requested = msg.path.clone();
        let job = RenderJob {
            argument: requested.to_string(),
            cwd: snapshot.metadata.cwd.clone(),
            document: project_document(&snapshot),
        };
        tokio::task::spawn_blocking(move || render_and_write_blocking(&job))
            .await
            .map_err(|e| {
                ExportWriteError::WorkerPanicked {
                    detail: e.to_string(),
                }
                .into_report()
            })?
    }

    /// Pushes a transient entry naming the written file.
    ///
    /// Transient rather than `System`: the export result is a UI-only notice,
    /// never part of the conversation. A `System` entry would be persisted
    /// with the session and re-read on every load, and a second export of
    /// the same session would accumulate one more each time.
    fn report_written(
        session_id: &SessionId,
        path: &MarkedPathBuf<Absolute>,
        ctx: &mut MsgCtx<'_>,
    ) {
        ctx.publish(PushChatEntry {
            session_id: session_id.clone(),
            entry: ChatEntry::transient(written_notice(path)),
            pin: None,
        });
    }

    /// Reports a failure in the chat and on the bus.
    ///
    /// The chat gets a transient notice the user reads; the bus gets
    /// [`ExportFailed`] with the stage that failed, for the caller that is
    /// not reading the chat. Both name the same sentence. Transient for the
    /// same reason the success notice is: an export result is a UI notice,
    /// never part of the conversation, and a failing one repeated by a
    /// script must not accumulate persisted `Error` entries.
    fn report_error(
        session_id: &SessionId,
        report: &Report<ExportWriteError>,
        report_in_chat: bool,
        ctx: &mut MsgCtx<'_>,
    ) {
        let sentence = report.to_string();
        warn!(%sentence, "session export failed");
        if report_in_chat {
            ctx.publish(PushChatEntry {
                session_id: session_id.clone(),
                entry: ChatEntry::transient(format!("Export failed: {sentence}")),
                pin: None,
            });
        }
        ctx.publish(ExportFailed {
            session_id: session_id.clone(),
            reason: report.current_context().reason(),
            sentence,
        });
    }
}

/// The write error a failed lookup maps to.
///
/// The report's context is the `LookupError` the snapshot helper attached;
/// a report carrying anything else is a programming error and reads as a
/// store failure rather than panicking inside an actor.
fn lookup_write_error(error: &LookupError) -> ExportWriteError {
    match error {
        LookupError::UnknownSession(id) => ExportWriteError::UnknownSession {
            session_id: id.to_string(),
        },
        LookupError::Store(report) => ExportWriteError::Store(report.to_string()),
    }
}

/// Everything the blocking write needs, owned so it can cross the thread
/// boundary without borrowing the state guard.
struct RenderJob {
    /// The destination, as typed.
    argument: String,
    /// The session's working directory, used to resolve a relative or
    /// default destination.
    cwd: MarkedPathBuf<Absolute>,
    /// The projected document.
    document: crate::document::ExportDocument,
}

/// The chat notice shown after a successful export.
///
/// Names the file, not the full path: the file was written beside the
/// session the user is already looking at, so the directory is redundant and
/// would wrap badly in a narrow terminal. The fallback covers a destination
/// that is a bare directory.
fn written_notice(path: &MarkedPathBuf<Absolute>) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    format!("Exported to {name}")
}

/// Renders and writes one export. Runs on a blocking worker.
///
/// # Errors
///
/// Returns [`ExportWriteError`] naming the failed stage: path resolution,
/// an unwritable extension, or the write itself.
fn render_and_write_blocking(
    job: &RenderJob,
) -> Result<MarkedPathBuf<Absolute>, Report<ExportWriteError>> {
    let path = resolve_export_path(&job.argument, &job.cwd)
        .map_err(|e| Report::new(ExportWriteError::ResolvePath { reason: e.reason }))?;
    let Some(format) = format_for_path(&path) else {
        // Refused before any write: no partial file is left behind.
        let unsupported = unsupported_extension_error(&path);
        return Err(Report::new(ExportWriteError::UnsupportedExtension {
            reason: unsupported.reason,
        }));
    };
    let rendered = format.render(&job.document);
    // Missing parent directories are created rather than refused, so a
    // relative destination like `notes/chat.md` works in a session whose
    // cwd has no `notes/` yet. A parent that cannot be made (a path
    // component is a file) is reported like any other write failure: naming
    // the destination, not the component.
    if let Some(parent) = path.as_path().parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            ExportWriteError::Write {
                path: path.to_string(),
                detail: e.to_string(),
            }
            .into_report()
        })?;
    }
    std::fs::write(path.as_path(), rendered).map_err(|e| {
        ExportWriteError::Write {
            path: path.to_string(),
            detail: e.to_string(),
        }
        .into_report()
    })?;
    Ok(path)
}

impl MsgHandler<ExportSessionToFile> for ExportActor {
    async fn handle(&mut self, msg: &ExportSessionToFile, ctx: &mut MsgCtx<'_>) {
        self.handle_export(msg, ctx).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;
    use crate::document::ExportDocument;
    use crate::document::ExportEntry;
    use jiff::Timestamp;

    fn job(argument: &str, cwd: &MarkedPathBuf<Absolute>) -> RenderJob {
        RenderJob {
            argument: argument.to_owned(),
            cwd: cwd.clone(),
            document: ExportDocument {
                title: "Smoke".to_owned(),
                model: "m".to_owned(),
                cwd: cwd.clone(),
                created_at: Timestamp::UNIX_EPOCH,
                updated_at: Timestamp::UNIX_EPOCH,
                session_id: "s".to_owned(),
                entries: vec![ExportEntry {
                    class: "assistant",
                    body: "## Heading".to_owned(),
                    summary: None,
                    is_disclosure: false,
                    images: Vec::new(),
                    citations: Vec::new(),
                    tool_status: None,
                    line_count: None,
                    token_count: None,
                    timestamp: Timestamp::UNIX_EPOCH,
                }],
            },
        }
    }

    #[rstest::rstest]
    fn writes_an_html_file_to_the_typed_path() {
        // Given a job targeting a markdown-ineligible html path in a temp dir.
        let dir = jinn_testutil::tempdir();

        // When running the blocking write.
        let path = render_and_write_blocking(&job("out.html", &dir.path)).expect("write succeeds");

        // Then the file exists at that path and holds rendered HTML.
        assert_eq!(
            path,
            dir.path
                .join("out.html")
                .expect("temp root joins a bare name")
        );
        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(written.starts_with("<!DOCTYPE html>"));
        assert!(written.contains("<h2>Heading</h2>"));
    }

    #[rstest::rstest]
    fn writes_a_markdown_file_when_the_extension_says_so() {
        // Given a job targeting a `.md` path.
        let dir = jinn_testutil::tempdir();

        // When running the blocking write.
        let path = render_and_write_blocking(&job("out.md", &dir.path)).expect("write succeeds");

        // Then markdown is written, not HTML.
        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(written.starts_with("# Smoke"));
        assert!(!written.contains("<!DOCTYPE"));
    }

    #[rstest::rstest]
    fn unsupported_extension_writes_no_file() {
        // Given a job targeting a `.pdf` path.
        let dir = jinn_testutil::tempdir();

        // When running the blocking write.
        let result = render_and_write_blocking(&job("out.pdf", &dir.path));

        // Then it is refused with the exporter wording, and nothing is written.
        let reason = result
            .expect_err("pdf is not a supported export format")
            .to_string();
        assert!(reason.starts_with("no exporter for .pdf"), "was: {reason}");
        assert!(
            !dir.path
                .join("out.pdf")
                .expect("temp root joins a bare name")
                .exists()
        );
    }

    #[rstest::rstest]
    fn the_success_notice_names_the_written_file() {
        // Given a written path inside a session directory.
        let dir = jinn_testutil::tempdir();
        let path = dir
            .path
            .join("dev/project/chat-export.html")
            .expect("temp root joins a bare name");

        // When building the chat notice.
        let notice = written_notice(&path);

        // Then it names the file, not the whole path.
        assert_eq!(notice, "Exported to chat-export.html");
    }

    #[rstest::rstest]
    fn the_success_notice_survives_a_directory_destination() {
        // Given a destination that names a directory.
        let dir = jinn_testutil::tempdir();
        let path = dir
            .path
            .join("dev/project")
            .expect("temp root joins a bare name");

        // When building the chat notice.
        let notice = written_notice(&path);

        // Then it still renders a name rather than an empty one.
        assert_eq!(notice, "Exported to project");
    }

    #[rstest::rstest]
    fn a_text_file_is_refused_with_the_exporter_wording() {
        // Given a job targeting a `.txt` path.
        let dir = jinn_testutil::tempdir();

        // When running the blocking write.
        let result = render_and_write_blocking(&job("chat.txt", &dir.path));

        // Then the user is told there is no exporter for it.
        let reason = result.expect_err("txt has no exporter").to_string();
        assert!(reason.starts_with("no exporter for .txt"), "was: {reason}");
        assert!(
            !dir.path
                .join("chat.txt")
                .expect("temp root joins a bare name")
                .exists()
        );
    }

    #[rstest::rstest]
    fn empty_argument_writes_the_default_filename() {
        // Given a job with no typed path.
        let dir = jinn_testutil::tempdir();

        // When running the blocking write.
        let path = render_and_write_blocking(&job("", &dir.path)).expect("write succeeds");

        // Then the default filename is used.
        assert_eq!(
            path,
            dir.path
                .join("chat-export.html")
                .expect("temp root joins a bare name")
        );
        assert!(path.exists());
    }

    #[rstest::rstest]
    fn missing_parent_directories_are_created() {
        // Given a job whose destination sits under a subdirectory that does
        // not exist yet.
        let dir = jinn_testutil::tempdir();
        let argument = "notes/deep/chat.md";

        // When running the write.
        let path = render_and_write_blocking(&job(argument, &dir.path))
            .expect("a destination under missing directories is written");

        // Then every missing directory was created, and the file is there.
        let written = dir
            .path
            .join_all(["notes", "deep", "chat.md"])
            .expect("bare-name joins keep the base absolute");
        assert_eq!(path, written);
        assert!(written.as_path().is_file());
    }

    #[rstest::rstest]
    fn unwritable_destination_reports_the_reason() {
        // Given a job targeting a path inside a file, not a directory. The
        // relative argument and the failure needle are both derived from
        // one constructed destination, so the message names the path in
        // whatever spelling this platform resolves it to.
        let dir = jinn_testutil::tempdir();
        let blocker = dir
            .path
            .join("blocker")
            .expect("temp root joins a bare name");
        std::fs::write(&blocker, "i am a file").expect("write");
        let destination = dir
            .path
            .join_all(["blocker", "out.html"])
            .expect("bare-name joins keep the base absolute");
        let argument = destination
            .as_path()
            .strip_prefix(dir.path.as_path())
            .expect("the destination is inside the cwd")
            .to_string_lossy()
            .into_owned();

        // When running the blocking write.
        let result = render_and_write_blocking(&job(&argument, &dir.path));

        // Then the failure names the path that could not be written.
        let reason = result
            .expect_err("writing under a file must fail")
            .to_string();
        let needle = destination.to_string();
        assert!(reason.contains(&needle), "was: {reason}");
    }
}

#[cfg(test)]
mod bus_tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;
    use jinn_kernel::AppState;
    use jinn_kernel::TestServices;
    use jinn_session_state::SessionSnapshot;
    use jinn_session_state::SessionStore;
    use jinn_session_state::SessionStoreError;
    use jinn_session_state::SessionStoreService;
    use jinn_testutil::bus_harness::Recorder;
    use jinn_testutil::bus_harness::TestHarness;

    /// A store holding one optional snapshot, counting every write so a test
    /// can assert an export left the store alone. The counter is shared with
    /// the test, which keeps a handle while the store moves into `Services`.
    #[derive(Default)]
    struct FakeStore {
        snapshot: parking_lot::Mutex<Option<SessionSnapshot>>,
        writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FakeStore {
        fn with(snapshot: SessionSnapshot) -> Self {
            Self {
                snapshot: parking_lot::Mutex::new(Some(snapshot)),
                ..Self::default()
            }
        }
    }

    #[async_trait::async_trait]
    impl SessionStore for FakeStore {
        fn name(&self) -> &'static str {
            "export-actor-fake"
        }

        async fn save(&self, _snapshot: &SessionSnapshot) -> Result<(), Report<SessionStoreError>> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn set_archived(
            &self,
            _session_id: &SessionId,
            _archived: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn load_session(
            &self,
            _session_id: &SessionId,
        ) -> Result<Option<SessionSnapshot>, Report<SessionStoreError>> {
            Ok(self.snapshot.lock().clone())
        }

        async fn load_unarchived_summaries(
            &self,
        ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>>
        {
            Ok(Vec::new())
        }

        async fn dirty_session_ids(&self) -> Result<Vec<SessionId>, Report<SessionStoreError>> {
            Ok(Vec::new())
        }

        async fn load_summaries(
            &self,
        ) -> Result<Vec<jinn_session_store_msg::SessionSummary>, Report<SessionStoreError>>
        {
            Ok(Vec::new())
        }

        async fn delete(&self, _session_id: &SessionId) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }

        async fn fork(
            &self,
            _source_session_id: &SessionId,
            _at_ordinal: usize,
        ) -> Result<SessionId, Report<SessionStoreError>> {
            Ok(SessionId::new())
        }

        async fn set_archived_many(
            &self,
            _session_ids: &[SessionId],
            _archived: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }

        async fn set_in_library(
            &self,
            _session_id: &SessionId,
            _in_library: bool,
        ) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }

        async fn reindex_session_chunk(
            &self,
            _session_id: &SessionId,
            _max_entries: usize,
        ) -> Result<bool, Report<SessionStoreError>> {
            Ok(false)
        }

        async fn pending_dirty_count(&self) -> Result<usize, Report<SessionStoreError>> {
            Ok(0)
        }

        async fn search(
            &self,
            _params: jinn_session_store_msg::SearchParams,
        ) -> Result<jinn_session_store_msg::SearchOutcome, Report<SessionStoreError>> {
            Err(Report::new(SessionStoreError))
        }

        async fn fetch_window(
            &self,
            _session_id: &SessionId,
            _anchor: &jinn_core_types::ChatEntryId,
            _context: usize,
        ) -> Result<Option<jinn_session_store_msg::TranscriptWindow>, Report<SessionStoreError>>
        {
            Ok(None)
        }

        async fn fetch_tail(
            &self,
            _session_id: &SessionId,
            _limit: usize,
        ) -> Result<Option<jinn_session_store_msg::TranscriptWindow>, Report<SessionStoreError>>
        {
            Ok(None)
        }

        async fn shutdown(&self) -> Result<(), Report<SessionStoreError>> {
            Ok(())
        }
    }

    /// A snapshot of a fresh session whose cwd is `dir`.
    fn stored_snapshot(dir: &MarkedPathBuf<Absolute>) -> SessionSnapshot {
        let mut session = jinn_session_state::ChatSessionState::new();
        session.set_cwd(dir.clone());
        session.capture_snapshot()
    }

    /// Spawns an actor over `app` and `store`; returns the harness and the
    /// state, so a test can read live state afterwards.
    async fn actor_over_with(app: AppState, store: FakeStore) -> (TestHarness, State) {
        let harness = TestHarness::new().await;
        let services = TestServices::builder()
            .session_store(SessionStoreService::new(std::sync::Arc::new(store)))
            .build();
        let state = State::new(app);
        let _ = ExportActor::spawn(
            harness.system(),
            ExportActorDeps {
                state: state.clone(),
                services,
            },
        );
        (harness, state)
    }

    /// Spawns an actor over one loaded session whose cwd is `dir`; returns
    /// the harness plus that session's id, over an empty store.
    async fn actor_over(dir: &MarkedPathBuf<Absolute>) -> (TestHarness, SessionId) {
        let mut session = jinn_session_state::ChatSessionState::new();
        session.set_cwd(dir.clone());
        // The map keys by the session's own id, so the request must name
        // that id — exactly what the chat-input slice sends.
        let session_id = session.session_id().clone();
        let mut app = AppState::default();
        app.session.insert(session);
        app.session.set_active(session_id.clone());
        let (harness, _state) = actor_over_with(app, FakeStore::default()).await;
        (harness, session_id)
    }

    /// Waits until `target` exists, under a bounded poll — the same wait the
    /// first bus test uses, since the write lands on a blocking worker.
    async fn await_file(target: &marked_path::MarkedPathBuf<Absolute>) -> bool {
        for _ in 0..200 {
            if target.exists() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        false
    }

    /// The one failure event the recorder has seen, waited for.
    async fn the_failure(rec: &Recorder<ExportFailed>) -> ExportFailed {
        jinn_testutil::wait::wait_for_messages(rec, 1, std::time::Duration::from_secs(5))
            .await
            .into_iter()
            .next()
            .expect("one ExportFailed")
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_silent_export_publishes_completion_without_a_chat_notice() {
        // Given a spawned export actor over a real bus, with recorders on
        // the chat push and the completion event.
        let dir = jinn_testutil::tempdir();
        let (harness, session_id) = actor_over(&dir.path).await;
        let pushes = harness.spawn_recorder::<PushChatEntry>().await;
        let completions = harness.spawn_recorder::<ExportCompleted>().await;

        // When publishing a silent export — the control surface's form.
        let msg = ExportSessionToFile::silent(
            session_id.clone(),
            dir.path
                .join("out.html")
                .expect("temp root joins a bare name"),
        );
        harness.publish(msg).await;

        // Then the outcome is published: the completion is what the route awaits.
        let done = jinn_testutil::wait::wait_for_messages(
            &completions,
            1,
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].session_id, session_id);
        // And nothing was pushed into the session's chat — a later read of
        // the recorder stays empty once the export has completed.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(pushes.is_empty(), "a silent export pushed a chat entry");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_failed_chat_export_reports_a_transient_notice_never_a_persisted_error() {
        // Given a spawned actor over a temp-dir session.
        let dir = jinn_testutil::tempdir();
        let (harness, session_id) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<PushChatEntry>().await;

        // When publishing a chat-reported export to an unsupported extension.
        let msg = ExportSessionToFile::in_chat(
            session_id,
            dir.path
                .join("chat.txt")
                .expect("temp root joins a bare name"),
        );
        harness.publish(msg).await;

        // Then the chat notice is transient, so the persistence layer drops
        // it and a script's repeated failures never accumulate in the session.
        let pushed =
            jinn_testutil::wait::wait_for_messages(&rec, 1, std::time::Duration::from_secs(5))
                .await;
        assert!(matches!(
            pushed[0].entry.kind,
            jinn_core_types::ChatEntryKind::Transient(_)
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_published_export_command_writes_a_file() {
        // Given a spawned export actor over a real bus, and a session whose
        // working directory is a temp dir.
        let dir = jinn_testutil::tempdir();
        let (harness, session_id) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<PushChatEntry>().await;

        // When publishing an export request for that directory.
        let msg = ExportSessionToFile::in_chat(
            session_id,
            dir.path
                .join("out.html")
                .expect("temp root joins a bare name"),
        );
        harness.publish(msg).await;

        // Then the chat carries a notice naming the written file. The wait
        // is on the notice itself — the recorder proves the export was
        // processed, and a fixed sleep would only guess at it.
        let pushed =
            jinn_testutil::wait::wait_for_messages(&rec, 1, std::time::Duration::from_secs(5))
                .await
                .into_iter()
                .map(|e| e.entry.text())
                .collect::<Vec<String>>();
        assert_eq!(pushed, vec!["Exported to out.html".to_owned()]);

        // Then the file appears (eventually) on disk.
        let target = dir
            .path
            .join("out.html")
            .expect("temp root joins a bare name");
        for _ in 0..200 {
            if target.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(target.exists(), "no file was written by the actor");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unsupported_extension_reports_an_error_in_the_chat() {
        // Given a spawned actor over a temp-dir session.
        let dir = jinn_testutil::tempdir();
        let (harness, session_id) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<PushChatEntry>().await;

        // When publishing a request for an extension with no exporter.
        harness
            .publish(ExportSessionToFile::in_chat(
                session_id,
                dir.path
                    .join("chat.txt")
                    .expect("temp root joins a bare name"),
            ))
            .await;

        // Then the chat carries an error naming the missing exporter. The
        // wait is on the recorder — a fixed sleep would only guess at when
        // the actor's reply was dispatched, and the read could land
        // before it, leaving the assertion to pass on an empty recorder.
        let pushed =
            jinn_testutil::wait::wait_for_messages(&rec, 1, std::time::Duration::from_secs(5))
                .await
                .into_iter()
                .map(|e| e.entry.text())
                .collect::<Vec<String>>();
        assert_eq!(pushed.len(), 1, "expected one error, got {pushed:?}");
        assert!(
            pushed
                .first()
                .is_some_and(|t| t.contains("no exporter for .txt")),
            "was: {pushed:?}"
        );
        // And no file was created.
        assert!(
            !dir.path
                .join("chat.txt")
                .expect("temp root joins a bare name")
                .exists()
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unknown_session_reports_an_error_in_the_chat() {
        // Given a spawned actor over a temp-dir session.
        let dir = jinn_testutil::tempdir();
        let (harness, _) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<PushChatEntry>().await;

        // When publishing a request naming a session that is not loaded.
        harness
            .publish(ExportSessionToFile::in_chat(
                SessionId::new(),
                dir.path
                    .join("out.html")
                    .expect("temp root joins a bare name"),
            ))
            .await;

        // Then the chat says so rather than staying silent. The wait is on
        // the recorder — a fixed sleep would only guess at when the actor's
        // reply was dispatched, and the read could land before it, leaving
        // the assertion to pass on an empty recorder.
        let pushed =
            jinn_testutil::wait::wait_for_messages(&rec, 1, std::time::Duration::from_secs(5))
                .await
                .into_iter()
                .map(|e| e.entry.text())
                .collect::<Vec<String>>();
        assert_eq!(pushed.len(), 1, "expected one error, got {pushed:?}");
        assert!(
            pushed
                .first()
                .is_some_and(|t| t.contains("no session with id")),
            "was: {pushed:?}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unloaded_session_in_the_store_exports_without_entering_live_state() {
        // Given an actor over empty live state and a store holding one
        // session whose cwd is a temp dir.
        let dir = jinn_testutil::tempdir();
        let snapshot = stored_snapshot(&dir.path);
        let session_id = snapshot.session_id().clone();
        let store = FakeStore::with(snapshot);
        let writes = std::sync::Arc::clone(&store.writes);
        let (harness, state) = actor_over_with(AppState::default(), store).await;
        let target = dir
            .path
            .join("out.html")
            .expect("temp root joins a bare name");

        // When publishing an export request for that stored session.
        harness
            .publish(ExportSessionToFile::in_chat(
                session_id.clone(),
                target.clone(),
            ))
            .await;

        // Then the file is written from the stored snapshot.
        assert!(
            await_file(&target).await,
            "no file was written for the stored session"
        );
        // And the export never loaded the session into live state.
        assert!(state.read().session.get(&session_id).is_none());
        // And nothing was written back to the store.
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unknown_session_publishes_the_failure_event() {
        // Given a spawned actor over a temp-dir session and an empty store.
        let dir = jinn_testutil::tempdir();
        let (harness, _) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<ExportFailed>().await;

        // When publishing a request naming a session nothing knows.
        let unknown = SessionId::new();
        harness
            .publish(ExportSessionToFile::in_chat(
                unknown.clone(),
                dir.path
                    .join("out.html")
                    .expect("temp root joins a bare name"),
            ))
            .await;

        // Then one failure event names the session and the unknown-session stage.
        let failed = the_failure(&rec).await;
        assert_eq!(failed.reason, ExportFailureReason::UnknownSession);
        assert_eq!(failed.session_id, unknown);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unsupported_extension_publishes_the_failure_event() {
        // Given a spawned actor over a temp-dir session.
        let dir = jinn_testutil::tempdir();
        let (harness, session_id) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<ExportFailed>().await;

        // When publishing a request for an extension with no exporter.
        harness
            .publish(ExportSessionToFile::in_chat(
                session_id,
                dir.path
                    .join("chat.txt")
                    .expect("temp root joins a bare name"),
            ))
            .await;

        // Then one failure event names the unsupported-extension stage.
        let failed = the_failure(&rec).await;
        assert_eq!(failed.reason, ExportFailureReason::UnsupportedExtension);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_successful_export_publishes_no_failure_event() {
        // Given a spawned actor over a temp-dir session.
        let dir = jinn_testutil::tempdir();
        let (harness, session_id) = actor_over(&dir.path).await;
        let rec = harness.spawn_recorder::<ExportCompleted>().await;
        let failures = harness.spawn_recorder::<ExportFailed>().await;

        // When publishing a request that writes a file.
        harness
            .publish(ExportSessionToFile::in_chat(
                session_id,
                dir.path
                    .join("out.html")
                    .expect("temp root joins a bare name"),
            ))
            .await;

        // Then the completion event arrives, and no failure event does.
        jinn_testutil::wait::wait_for_messages(&rec, 1, std::time::Duration::from_secs(5)).await;
        assert_eq!(failures.len(), 0);
    }
}
