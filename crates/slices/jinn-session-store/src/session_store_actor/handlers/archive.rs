//! Single-session and whole-tree archiving.

use std::collections::HashMap;

use jinn_core_types::SessionId;
use jinn_core_types::SessionProfile;
use jinn_kernel::common::actor_deps::BusPublish;
use jinn_kernel::protocol::system::ActiveSessionChanged;
use jinn_session_list::SessionTreeNode;
use jinn_session_state::{ChatSessionState, SessionSnapshot, snapshot_frozen_node};
use jinn_session_store_msg::SessionState;
use jinn_session_store_msg::{ArchiveSession, ArchiveSessionTree};

use jinn_session_msg::{
    SessionArchiveFailed, SessionArchived, SessionClosed, SessionRemoved, SessionSeed,
};

use crate::session_store_actor::SessionStoreActor;

impl SessionStoreActor {
    /// Archives a session without running a teardown script.
    pub(crate) async fn handle_archive_session(&self, payload: &ArchiveSession) {
        self.archive_members(std::slice::from_ref(&payload.session_id))
            .await;
    }

    /// Archives a session and all descendants, all-or-nothing.
    pub(crate) async fn handle_archive_session_tree(&self, payload: &ArchiveSessionTree) {
        let Some(members) = self.guarded_tree_closure(&payload.root).await else {
            return;
        };
        self.archive_members(&members).await;
    }

    /// Resolves the tree and aborts before any side effect when a member is busy.
    async fn guarded_tree_closure(&self, root: &SessionId) -> Option<Vec<SessionId>> {
        let members = self.resolve_tree_closure(root).await;
        let busy = {
            let state = self.state.read();
            members.iter().any(|id| {
                state
                    .session
                    .get(id)
                    .is_some_and(|session| !matches!(session.phase(), jinn_slices::PhaseView::Idle))
            })
        };
        if busy {
            tracing::warn!(root = %root, "tree action aborted: a member session is busy");
            self.publish_archive_failed(&members, "a member session is busy")
                .await;
            return None;
        }
        Some(members)
    }

    /// Announces that archiving each member did not complete and it stays live.
    ///
    /// One event per member, so a listener tracking several tinted sessions
    /// clears every one of them rather than only the tree root.
    async fn publish_archive_failed(&self, members: &[SessionId], error: &str) {
        for session_id in members {
            self.publish(SessionArchiveFailed {
                session_id: session_id.clone(),
                error: error.to_owned(),
            })
            .await;
        }
        self.raise_archive_failed_hint(members, error);
    }

    /// Tells the user which session failed to archive, and why.
    ///
    /// A failed archive used to be a silent no-op: the only listener of
    /// `SessionArchiveFailed` cleared the row's in-flight tint, so the keypress
    /// looked like it had done nothing. The hint is the first place the cause
    /// reaches the screen, and it names the session because a tree archive can
    /// fail on any one of its members.
    fn raise_archive_failed_hint(&self, members: &[SessionId], error: &str) {
        let Some(status) = self
            .services
            .slices
            .reader::<jinn_status_bar_msg::StatusBarState>(&jinn_status_bar_msg::status_bar_slot())
        else {
            // The status bar is not activated in every host (a headless test
            // app, an embedder running a bare actor set). A hint with nowhere
            // to land must not be an error of its own.
            tracing::debug!(%error, "no status bar to report a failed archive to");
            return;
        };
        let session = members
            .first()
            .map_or_else(String::new, ToString::to_string);
        let message = if members.len() == 1 {
            format!("could not archive session {session}: {error}")
        } else {
            format!(
                "could not archive {} sessions from {session}: {error}",
                members.len()
            )
        };
        status.update(|state| state.hint = Some(message));
    }

    /// Resolves a root's subtree across loaded sessions and store summaries.
    async fn resolve_tree_closure(&self, root: &SessionId) -> Vec<SessionId> {
        let mut parent_of = self.parent_links_from_memory();
        match self.services.session_store.load_summaries().await {
            Ok(summaries) => {
                for summary in summaries {
                    parent_of
                        .entry(summary.session_id)
                        .or_insert(summary.parent_session);
                }
            }
            Err(error) => {
                tracing::warn!(
                    root = %root,
                    ?error,
                    "could not read store for tree closure; using memory only"
                );
            }
        }
        jinn_session_list::descendant_closure(root, &parent_of)
    }

    /// Snapshots parent links for every loaded session.
    fn parent_links_from_memory(&self) -> HashMap<SessionId, Option<SessionId>> {
        self.state
            .read()
            .session
            .iter()
            .map(|(id, session)| (id.clone(), session.parent_session().clone()))
            .collect()
    }

    /// Archives all requested members durably before changing live state.
    async fn archive_members(&self, members: &[SessionId]) {
        let Some(snapshots) = self.archive_snapshots(members).await else {
            self.publish_archive_failed(members, "could not capture every member snapshot")
                .await;
            return;
        };
        if let Err(error) = self
            .services
            .session_store
            .archive_snapshots(&snapshots)
            .await
        {
            tracing::warn!(
                ?error,
                member_count = members.len(),
                "archive write failed; live sessions remain intact"
            );
            self.publish_archive_failed(members, "archiving the session write failed")
                .await;
            return;
        }

        for session_id in members {
            if !self.state.read().session.contains(session_id) {
                continue;
            }
            self.snapshot_before_removal(session_id);
            // Read before the removal: whether this was the session the user
            // was reading decides both what the removal announces and where
            // the active pointer lands, and after it the pointer already
            // names the successor.
            let was_active = self.state.read().session.active_session_id() == session_id;
            let (removed_parent, mcp_enablement) = self.remove_and_replace(session_id);
            // Between this member's removal and its announcements: the
            // sidebar state actor reconciles on every `SessionRemoved`, so a
            // removal that would leave nothing listed repairs before the
            // first event can announce an empty list.
            let repair_enablement = self.repair_empty_sessions_list();
            self.publish(SessionRemoved {
                session_id: session_id.clone(),
                removed_parent,
                was_active,
            })
            .await;
            self.publish(SessionArchived {
                session_id: session_id.clone(),
            })
            .await;
            self.publish(SessionClosed {
                session_id: session_id.clone(),
            })
            .await;
            // The removal moved the active pointer to a deliberate successor
            // (or the repair above made a fresh session active). Announced
            // only when this was the session the user was reading: an
            // archive of any other session moves nothing. Every page and
            // surface that follows the active session keys off this event.
            if was_active {
                let now_active = self.state.read().session.active_session_id().clone();
                self.publish(ActiveSessionChanged {
                    session_id: now_active,
                })
                .await;
            }
            if let Some(enablement) = mcp_enablement {
                self.publish(enablement).await;
            }
            if let Some(enablement) = repair_enablement {
                self.publish(enablement).await;
            }
        }
        // Archiving changes what a library member's row shows (loaded →
        // archived), so the section re-reads its summaries once for the whole
        // batch rather than once per member.
        self.refresh_library_cell().await;
        // The archived tree took its snapshots with it; the counts the
        // sidebar's marker reads are re-read once for the batch.
        self.refresh_transcript_snapshot_counts().await;
    }

    /// Captures one complete archived snapshot for each requested member.
    ///
    /// A member that is live uses the authoritative in-memory state. A member
    /// that is not live is loaded from the store so an archive tree can update
    /// persisted descendants without making them live first.
    async fn archive_snapshots(&self, members: &[SessionId]) -> Option<Vec<SessionSnapshot>> {
        let mut snapshots = Vec::with_capacity(members.len());
        for session_id in members {
            let mut snapshot = {
                let state = self.state.read();
                state.session.get(session_id).map(|session| {
                    let mut snapshot = session.capture_snapshot();
                    // Stamped here rather than read off the session core,
                    // the same way the kernel's stamped save stamps its
                    // write: a capture deliberately carries no intervals,
                    // and the work-time cell is their only home until this
                    // durable copy lands in the store.
                    snapshot.metadata.working_intervals =
                        jinn_kernel::common::session_persistence::working_intervals(
                            &self.services,
                            session_id,
                        );
                    snapshot
                })
            };
            if snapshot.is_none() {
                snapshot = match self.services.session_store.load_session(session_id).await {
                    Ok(Some(snapshot)) => Some(snapshot),
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(
                            ?error,
                            session_id = %session_id,
                            "could not load member for archive; leaving live state intact"
                        );
                        return None;
                    }
                };
            }
            let Some(mut snapshot) = snapshot else {
                continue;
            };
            // A snapshot read back from the store carries revision 0 — the
            // store does not persist a revision, because the number is only
            // meaningful within one process run. A member with no live core has
            // no counter to draw from, so its revision comes from the store's
            // record of what it has already accepted, plus one. Writing the
            // stored value itself would be refused as stale, and writing a
            // fixed 1 would be refused for any member the store has written
            // more than once.
            if snapshot.revision.get() == 0 {
                snapshot.revision = self.next_storable_revision(session_id).await;
            }
            snapshot.metadata.session_state = SessionState::Archived;
            snapshots.push(snapshot);
        }
        (!snapshots.is_empty()).then_some(snapshots)
    }

    /// Returns a revision the store will accept for a session with no live core.
    ///
    /// Falls back to 1 — above the zero an unwritten session holds, and the
    /// same floor a freshly created session's first capture clears — when the
    /// store cannot report its own record.
    async fn next_storable_revision(
        &self,
        session_id: &SessionId,
    ) -> jinn_session_state::SessionRevision {
        let floor = match self
            .services
            .session_store
            .last_accepted_revision(session_id)
            .await
        {
            Ok(floor) => floor,
            Err(error) => {
                tracing::warn!(
                    ?error,
                    session_id = %session_id,
                    "could not read the store's last accepted revision; \
                     archiving with a minimal revision"
                );
                jinn_session_state::SessionRevision::new(0)
            }
        };
        jinn_session_state::SessionRevision::new(floor.get() + 1)
    }

    /// Captures immutable tree statistics before dropping the live session.
    fn snapshot_before_removal(&self, session_id: &SessionId) {
        // Read the working intervals BEFORE the session is dropped, from the
        // work-time cell. The frozen node carries them so archiving this
        // member does not change the tree's working time.
        let working = self.working_intervals(session_id);
        let frozen = self
            .state
            .read()
            .session
            .get(session_id)
            .map(|session| snapshot_frozen_node(session, working));
        if let Some(frozen) = frozen {
            self.state.with_session(|view| {
                view.session.insert_frozen_node(frozen);
            });
        }
    }

    /// Removes a session and lands the active pointer on a deliberate
    /// successor when the removed one was the session the user was reading.
    ///
    /// Returns the removed session's persisted parent plus any replacement
    /// MCP notice. The removal and the re-point share one write lock: a
    /// reader never observes the removed session gone with the pointer still
    /// naming it, or a pointer naming a session that is about to move again.
    ///
    /// The successor is whichever session the sidebar draws at the row its
    /// cursor last occupied — clamped to the shortened list — or the first
    /// visible row when no row was ever captured. That is the row the TUI's
    /// own removal repair lands on, so the TUI's later reconcile computes the
    /// same answer and every surface (the TUI, the web UI, Discord) ends up
    /// on the same session after one archive. It is always a listed session,
    /// never a library member or a hidden resident.
    ///
    /// When no listed session survives, the pointer is left alone: the
    /// caller's [`Self::repair_empty_sessions_list`] inserts a fresh listed
    /// session and makes it active.
    fn remove_and_replace(
        &self,
        session_id: &SessionId,
    ) -> (
        Option<SessionId>,
        Option<jinn_mcp_msg::McpEnablementChanged>,
    ) {
        let (fresh_session, enablement) = self.build_seeded_fresh_session();

        let removed_parent = self
            .state
            .read()
            .session
            .get(session_id)
            .and_then(|session| session.parent_session().clone());
        self.state.with_session_sidebar(|view| {
            let was_active = view.session.map().active_session_id() == session_id;
            view.session
                .map()
                .remove_and_replace(session_id, fresh_session);
            if was_active {
                retarget_to_successor(view);
            }
        });
        (removed_parent, enablement)
    }

    /// Builds a fresh session carrying the caller's standing preferences:
    /// the persisted model and reasoning effort, and the configuration's
    /// tool/skill filters and auto-enabled MCP servers.
    ///
    /// Returns the session and, when the configuration auto-enables at least
    /// one MCP server, the enablement event announcing that seed — published
    /// by the caller adjacent to the insert, the way the archive loop does.
    pub(crate) fn build_seeded_fresh_session(
        &self,
    ) -> (ChatSessionState, Option<jinn_mcp_msg::McpEnablementChanged>) {
        let app_state = self.services.app_state_storage.read();
        let mut profile =
            SessionProfile::from_model_selection(app_state.last_model.clone().unwrap_or_default());
        profile.reasoning_effort = app_state.reasoning_effort;
        // The template seed, normalized through the catalog the way a
        // loaded session's is. An unset seed leaves the profile default.
        if let Some(persisted) = app_state.system_template.as_deref() {
            let catalog = self
                .services
                .slices
                .reader::<jinn_system_templates_msg::SystemTemplates>(
                    &jinn_system_templates_msg::system_templates_slot(),
                );
            profile.system_template = catalog.map_or_else(
                || persisted.to_owned(),
                |cell| cell.read().normalize_name(persisted),
            );
        }
        let seed = SessionSeed::from_config(&self.services.config);
        profile.tool_filter.clone_from(&seed.tool_filter);
        profile.skill_filter.clone_from(&seed.skill_filter);

        let mut fresh = ChatSessionState::new_with_profile(profile);
        fresh.set_enabled_mcp_servers(seed.enabled_mcp.clone());
        let enablement = seed
            .has_auto_enabled_mcp()
            .then(|| jinn_mcp_msg::McpEnablementChanged {
                session_id: fresh.session_id().clone(),
                enabled: seed.enabled_mcp,
            });
        (fresh, enablement)
    }

    /// Inserts a fresh seeded session when nothing is listed anymore, and
    /// makes it the active session.
    ///
    /// A removal can hide the last visible row without emptying the map: the
    /// remaining residents may all be Library members. The map's own guard
    /// only fires on an empty map, so this caller-side check is what keeps
    /// the sidebar's Sessions list non-empty. The inserted session becomes
    /// active explicitly — the removal left no listed session for its
    /// successor step to land on, and landing the user on an invisible member
    /// is exactly what this repair exists to prevent.
    ///
    /// The insert is in-memory only: no persistence write and no
    /// `SessionCreated` publish, matching the map-empty replacement path —
    /// an un-interacted session is not persisted on archive anyway, and the
    /// `SessionCreated` listeners (skills scanning, MCP reconciliation) have
    /// no session-creation to act on here.
    ///
    /// Returns the enablement event to publish for the inserted seed, if any.
    pub(crate) fn repair_empty_sessions_list(&self) -> Option<jinn_mcp_msg::McpEnablementChanged> {
        let nothing_listed = {
            let state = self.state.read();
            !state.session.iter().any(|(_, session)| session.is_listed())
        };
        if !nothing_listed {
            return None;
        }
        let (fresh, enablement) = self.build_seeded_fresh_session();
        let fresh_id = fresh.session_id().clone();
        self.state.with_session(|view| {
            view.session.map().insert(fresh);
            view.session.map().set_active(fresh_id);
        });
        enablement
    }
}

/// Points the active session at the row the sidebar's cursor last occupied.
///
/// Runs after a removal that took the active session, inside the same write
/// lock, over the map as it stands without the removed session. The row is
/// the sidebar's own visible-tree row: the same listed sessions, in the same
/// order, the sidebar's repair after a removal lands its cursor on. With no
/// row ever captured it is the first row — the newest listed root. A row past
/// the end of the shortened list clamps to its last row.
///
/// Does nothing when no listed session remains: the caller's repair inserts
/// a fresh one and makes it active.
fn retarget_to_successor(
    view: &mut jinn_kernel::common::session_projection::SessionSidebarView<'_>,
) {
    let nodes: Vec<SessionTreeNode> = view
        .session
        .map()
        .iter()
        .filter(|(_, session)| session.is_listed())
        .map(|(id, session)| SessionTreeNode {
            id: id.clone(),
            created_at: *session.created_at(),
            parent_id: session.parent_session().clone(),
        })
        .collect();
    let visual_parents = view.frontend.with_sections(
        |sections| sections.sessions.visual_parents.clone(),
        HashMap::new,
    );
    let row = view
        .frontend
        .with_sections(|sections| sections.sessions.last_cursor_row, || None)
        .unwrap_or(0)
        .min(nodes.len().saturating_sub(1));
    if let Some(successor) = jinn_session_list::visible_session_at(nodes, &visual_parents, row) {
        view.session.map().set_active(successor);
    }
}
