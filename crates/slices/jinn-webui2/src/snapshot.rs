//! The snapshot: everything a freshly-connected page needs, as three frames.
//!
//! Built on demand from `State` — the session lists the sidebar shows and
//! the library members its Library view shows, the active session's header
//! (its phase, model label, title and persona), and the newest part of its
//! transcript. Nothing is cached; a snapshot is always a read of the
//! current state, so a reconnect can never resume onto stale data.
//!
//! The three parts leave as three frames, in this order: the lists, the
//! header, the transcript tail. The first two are small and land on a slow
//! link at once, so the sidebar and model label are usable while the tail
//! is still in flight; the tail is the one large frame, and goes out as
//! bulk behind any reply the user is waiting on.
//!
//! The transcript is a bounded tail, not the whole history: the newest
//! entries within the window rule in [`crate::page`], with a count of how
//! many precede them. Older entries load a page at a time as the reader
//! scrolls up.

use crate::{page, revision::RevisionTracker, settle::SettleTracker};
use jinn_core_types::SessionId;
use jinn_kernel::{State, StateReadGuard};
use jinn_session_msg::SessionOrigin;
use jinn_webui2_msg::{
    PhaseBody, SessionMetaBody, SessionRowBody, SessionRowOrigin, SessionsBody, TranscriptTailBody,
    WEBUI2_PROTOCOL_VERSION,
};
use std::collections::HashSet;

/// The title a session row or header shows when the session has none.
///
/// The one spelling every wire path resolves an untitled session to — the
/// snapshot's header and rows, and the tick's title drift push, which must
/// compare against the same string or an untitled session would push on
/// every tick.
pub(crate) const UNTITLED: &str = "Untitled Session";

/// A page's new view, in the three frames that carry it, together with the
/// window of entries the tail held, so the caller records as delivered
/// exactly what was sent.
///
/// The three parts are read from state in one instant, so they can never
/// describe two different moments; they leave as three frames, in the
/// order a page needs them: the lists, the header, the transcript.
#[derive(Debug, Clone)]
pub struct SnapshotFrame {
    /// The sidebar's two lists and the hydration flag.
    pub sessions: SessionsBody,
    /// The viewed session's header.
    pub meta: SessionMetaBody,
    /// The transcript tail. `None` when no session is active — there is no
    /// transcript to send and no session to name.
    pub tail: Option<TranscriptTailBody>,
    /// The transcript window `tail`'s entries came from.
    pub window: crate::page::EntryWindow,
}

/// Reads the current snapshot out of state, stamped with the session's revision.
///
/// One read of state: the transcript tail, the session's phase, model and
/// title, and the sidebar rows are all drawn from the same instant, so a
/// frame can never describe two different moments. `tearing_down` is a
/// snapshot clone of the sessions whose teardown command is running, taken
/// before this read so the two locks never overlap.
#[must_use]
pub fn snapshot(
    state: &State,
    revisions: &RevisionTracker,
    settles: &SettleTracker,
    tearing_down: &HashSet<SessionId>,
) -> SnapshotFrame {
    let guard = state.read();
    let active_id = guard.session.active_session_id().clone();
    let (sessions, library, hydrating) = rows_from(&guard, &active_id, settles, tearing_down);
    let revision = revisions.current(&active_id);
    let theme = persisted_theme(&guard);

    let Some(active) = guard.session.get(&active_id) else {
        // No session behind the active id: an idle header names it and
        // nothing else, and there is no transcript to send.
        return SnapshotFrame {
            sessions: SessionsBody {
                rows: sessions,
                library,
                hydrating,
            },
            meta: SessionMetaBody {
                protocol: WEBUI2_PROTOCOL_VERSION,
                session_id: Some(active_id.clone()),
                phase: PhaseBody {
                    session_id: active_id,
                    phase: jinn_slices::PhaseView::Idle,
                    queue_len: 0,
                },
                model_label: String::new(),
                input_modalities: Vec::new(),
                title: String::new(),
                persona: String::new(),
                context_label: String::new(),
                profile_name: String::new(),
                revision,
                theme,
                prompt_templates: Vec::new(),
            },
            tail: None,
            window: crate::page::EntryWindow::empty(),
        };
    };

    let window = page::tail(active.history());
    // The tail is built first: the window's entries are cloned into it
    // before the window itself moves into the frame.
    let tail = TranscriptTailBody {
        session_id: active_id.clone(),
        entries: window.entries.clone(),
        entries_before: window.entries_before,
    };
    let meta = SessionMetaBody {
        protocol: WEBUI2_PROTOCOL_VERSION,
        session_id: Some(active_id.clone()),
        phase: PhaseBody {
            session_id: active_id,
            phase: active.phase(),
            queue_len: active.queue_len(),
        },
        // The model a reader sees this session as using — for a decision
        // node, the model its ledger records, since its profile selects none.
        model_label: active.model_display().unwrap_or_default().to_owned(),
        // Filled by the handle when the frame is sent: the list needs the
        // model cache, which this read of the state does not hold.
        input_modalities: Vec::new(),
        title: active.title().unwrap_or(UNTITLED).to_owned(),
        persona: active.persona_name().to_owned(),
        // The profile the session was last loaded from, empty when none.
        profile_name: active.profile_name().unwrap_or_default().to_owned(),
        // Filled by the handle when the frame is sent: the figure needs the
        // model cache, which this read of the state does not hold.
        context_label: String::new(),
        revision,
        theme,
        prompt_templates: crate::actions::prompt_template_bodies(active),
    };
    SnapshotFrame {
        sessions: SessionsBody {
            rows: sessions,
            library,
            hydrating,
        },
        meta,
        tail: Some(tail),
        window,
    }
}

/// Builds both sidebar lists from live state: the loaded sessions that are
/// not library members, as a tree, and the loaded library members, as a flat
/// list. The third element is whether startup hydration is still running —
/// read in the same instant as the rows, so a frame can never say "complete"
/// beside a partial list, or "loading" beside the final one.
///
/// The Sessions list is the terminal sidebar's tree, through the same
/// builder: roots newest-first, every child under its parent — a fork, a
/// subagent, or a bot alike, because what nests a row is its parent link,
/// not how it was made. Each row carries its depth so the page indents it
/// without building a tree of its own.
///
/// One builder, one order: the page is sent the tree the terminal would
/// draw, and never re-derives it.
fn rows_from(
    guard: &StateReadGuard<'_>,
    active_id: &SessionId,
    settles: &SettleTracker,
    tearing_down: &HashSet<SessionId>,
) -> (Vec<SessionRowBody>, Vec<SessionRowBody>, bool) {
    let mut listed = ListedRows::default();
    let mut library = Vec::new();
    for (id, session) in guard.session.iter() {
        let row = SessionRowBody {
            session_id: id.clone(),
            title: session.title().unwrap_or(UNTITLED).to_owned(),
            is_active: id == active_id,
            is_busy: session.phase().is_working(),
            is_tearing_down: tearing_down.contains(id),
            in_library: session.in_library(),
            last_settled_at: settles.last_settled(id),
            parent_session: session.parent_session().clone(),
            origin: row_origin(session.origin()),
            depth: 0,
            read_only: session.is_read_only(),
        };
        // Two lists, one rule: a member is the Library's and never the
        // tree's, and the tree takes every other loaded session. An archived
        // session still in the map is in neither, and is not sent.
        match (session.is_listed(), session.in_library()) {
            (true, _) => listed.push(session, id, row),
            (false, true) => library.push(row),
            (false, false) => {}
        }
    }
    // The flag the terminal's throbber reads on every tick. A push-only page
    // cannot poll it, so it rides on every list frame instead.
    (
        listed.in_tree_order(),
        library,
        guard.session.is_startup_hydrating(),
    )
}

/// The wire's spelling of a session's kind.
///
/// The contract crate cannot name the session crate's origin (a message
/// crate never depends on another), so the twin is written here, variant for
/// variant, and the two spellings are pinned to each other by a test.
fn row_origin(origin: SessionOrigin) -> SessionRowOrigin {
    match origin {
        // A transcript snapshot never reaches here: `is_listed` is false and
        // it is not a library member, so the row filter drops it before this
        // mapping. Its arm exists for exhaustiveness and maps to the plain
        // origin.
        SessionOrigin::User | SessionOrigin::SelfEdit => SessionRowOrigin::User,
        SessionOrigin::Fork => SessionRowOrigin::Fork,
        SessionOrigin::Subagent => SessionRowOrigin::Subagent,
        SessionOrigin::Bot => SessionRowOrigin::Bot,
        SessionOrigin::Automated => SessionRowOrigin::Automated,
    }
}

/// The listed sessions on their way into the tree: one tree entry and one
/// wire row each, paired by id.
#[derive(Default)]
struct ListedRows {
    /// What the tree builder orders by: identity, creation time, and the
    /// parent link.
    entries: Vec<jinn_session_list::SessionEntry>,
    /// The rows to send, keyed by the session each describes.
    rows: std::collections::HashMap<SessionId, SessionRowBody>,
}

impl ListedRows {
    /// Adds one listed session.
    fn push(
        &mut self,
        session: &jinn_session_state::ChatSessionState,
        id: &SessionId,
        row: SessionRowBody,
    ) {
        self.entries.push(jinn_session_list::SessionEntry {
            kind: jinn_session_list::SessionEntryKind::Session,
            id: id.clone(),
            title: String::new(),
            is_active: row.is_active,
            created_at: *session.created_at(),
            is_idle: !row.is_busy,
            // The builder reads none of the display flags below; they are
            // the tree vocabulary's shape, not facts this surface uses.
            last_entry_is_error: false,
            parent_id: row.parent_session.clone(),
            depth: 0,
            ancestor_continuations: Vec::new(),
            is_last_child: false,
            is_subagent: row.origin == SessionRowOrigin::Subagent,
            is_automated: row.origin == SessionRowOrigin::Automated,
            is_bot: row.origin == SessionRowOrigin::Bot,
            is_bot_prepping: false,
            bot_fires_on_parent_completion: false,
            has_live_term: false,
            is_in_flight: false,
            has_snapshots: false,
        });
        self.rows.insert(id.clone(), row);
    }

    /// The rows in the tree's order, each stamped with its depth.
    ///
    /// The visual-parent map is empty. The terminal sidebar repairs a child
    /// off a removed parent by walking it to a loaded ancestor, and keeps the
    /// overrides in its own slice cell — which this crate cannot read. So
    /// here a row whose parent is not listed is a root, where the terminal
    /// would have nested it under a grandparent. That is the one place this
    /// list and the terminal's disagree, and it is why the map is empty
    /// rather than the builder being used wrong.
    fn in_tree_order(mut self) -> Vec<SessionRowBody> {
        let ordered = jinn_session_list::visible_session_tree(
            self.entries,
            &std::collections::HashMap::new(),
        );
        ordered
            .into_iter()
            // Every entry was pushed beside its row, so the pairing always
            // holds; a lookup that missed would be a row the frame silently
            // dropped, which is the one failure a list must never hide.
            .filter_map(|entry| {
                let depth = u32::try_from(entry.depth).unwrap_or(u32::MAX);
                let row = self.rows.remove(&entry.id)?;
                Some(SessionRowBody { depth, ..row })
            })
            .collect()
    }
}

/// The persisted color mode: `light`, `dark`, or `system`. An unset or
/// unrecognized value reads as `system`, the stylesheet's default.
#[must_use]
pub fn persisted_theme(guard: &StateReadGuard<'_>) -> String {
    match guard.frontend.app_state.web_theme.as_deref() {
        Some(mode @ ("light" | "dark" | "system")) => mode.to_owned(),
        _ => "system".to_owned(),
    }
}

/// Reads the loaded-session rows on their own (for a `Sessions` push), with
/// the hydration flag read in the same instant as the rows.
#[must_use]
pub fn session_rows(
    state: &State,
    settles: &SettleTracker,
    tearing_down: &HashSet<SessionId>,
) -> (Vec<SessionRowBody>, Vec<SessionRowBody>, bool) {
    let guard = state.read();
    let active_id = guard.session.active_session_id().clone();
    rows_from(&guard, &active_id, settles, tearing_down)
}
