// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! The transcript-snapshot picker: rows, the `<leader>sS` opener, open, and close.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use jinn_core_types::SessionId;
use jinn_kernel::AppState;
use jinn_session_store_msg::{
    LoadTranscriptSnapshots, SessionSummary, TranscriptSnapshotPickerState,
    transcript_snapshot_picker_scope, transcript_snapshot_picker_slot,
};
use jinn_slices::DynamicIntent;
use jinn_slices::RouteResult as IntentResult;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{ActionCtx, ScopeSignal};

use crate::transcript_snapshot_picker_actions as actions;

type PickerCell = TypedCell<TranscriptSnapshotPickerState>;

/// A registered picker over an `AppState`, driven the way the kernel would.
struct Harness {
    slices: jinn_slices::Slices,
    routes: jinn_slices::KeyRoutes,
    state: std::cell::RefCell<AppState>,
}

impl Harness {
    async fn new() -> Self {
        let slices = jinn_slices::Slices::new();
        let mut viewport = jinn_slices::view::Viewport::new();
        let overlay_views = jinn_slices::OverlayViews::new();
        let routes = jinn_slices::KeyRoutes::new();
        let services = jinn_kernel::Services::new_fake().await;
        {
            let mut host = jinn_slices::SliceHost::new(
                &slices,
                &mut viewport,
                &overlay_views,
                &routes,
                &services.trouper_system,
            );
            slices
                .register(
                    transcript_snapshot_picker_slot(),
                    TranscriptSnapshotPickerState::default(),
                )
                .expect("slot is free");
            crate::activate_transcript_snapshot_picker(&mut host);
        }
        slices
            .register(
                jinn_slices::scope_focus_slot(),
                jinn_slices::ScopeFocusState::default(),
            )
            .expect("scope-focus cell is not registered yet");
        let mut state = AppState::default();
        let origin = jinn_session_state::ChatSessionState::new();
        state.session.insert(origin);
        state
            .session
            .set_active(state.session.active_session_id().clone());
        state.frontend.attach_slices(slices.clone());
        state.session.attach_slices(slices.clone());
        Self {
            slices,
            routes,
            state: std::cell::RefCell::new(state),
        }
    }

    /// Dispatches a slice action by name, the way the kernel would.
    fn dispatch(&self, action: &str) -> IntentResult {
        let mut state = self.state.borrow_mut();
        let intent = DynamicIntent::new(transcript_snapshot_picker_scope(), action, action);
        self.routes
            .action_for(
                &intent,
                ActionCtx {
                    state: &mut *state,
                    slices: &self.slices,
                    config: jinn_slices::empty_config_layer(),
                    key_bytes: Vec::new(),
                },
            )
            .unwrap_or_else(|| panic!("`{action}` must be a bound route row"))
    }

    fn cell(&self) -> PickerCell {
        self.slices
            .reader(&transcript_snapshot_picker_slot())
            .expect("the picker registered its cell")
    }

    fn active_session(&self) -> SessionId {
        self.state.borrow().session.active_session_id().clone()
    }
}

#[derive(Default)]
struct RecordingSink {
    published: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
}

impl jinn_slices::route_publish::PublishSink for RecordingSink {
    fn publish_schema(
        &self,
        schema_id: trouper::schema::SchemaId,
        payload: serde_json::Value,
        name: &'static str,
    ) {
        self.published
            .lock()
            .expect("sink lock")
            .push((format!("{schema_id}"), payload));
        let _ = name;
    }
}

/// Drains a result's closures into a sink and decodes every published
/// payload of type `M`.
fn published_of<M>(result: IntentResult) -> Vec<M>
where
    M: serde::de::DeserializeOwned,
{
    let sink = RecordingSink::default();
    for closure in result.messages {
        closure(&sink);
    }
    sink.published
        .lock()
        .expect("sink lock")
        .iter()
        .filter(|(id, _)| {
            id.ends_with(std::any::type_name::<M>().rsplit("::").next().unwrap_or(""))
        })
        .filter_map(|(_, payload)| serde_json::from_value(payload.clone()).ok())
        .collect()
}

fn summary(id: SessionId, title: &str, second: i64) -> SessionSummary {
    SessionSummary {
        session_id: id,
        title: title.to_owned(),
        updated_at: jiff::Timestamp::from_second(second).expect("fixed second"),
        created_at: jiff::Timestamp::from_second(second).expect("fixed second"),
        session_state: jinn_session_store_msg::SessionState::Loaded,
        in_library: false,
        is_bot: false,
        is_snapshot: false,
        parent_session: None,
        project: None,
    }
}

#[rstest::rstest]
#[tokio::test]
async fn the_leader_key_is_bound_from_normal_scope() {
    // Given the activated routes.
    let harness = Harness::new().await;

    // When looking up the open row's key.
    let rows = harness.routes.rows();
    let open = rows
        .iter()
        .find(|row| row.route_id.as_str() == "transcript-snapshot-picker:open")
        .expect("the open row is attached");

    // Then it is `<leader>sS`, bound in Normal.
    assert_eq!(open.key, "<leader>sS");
    assert!(matches!(
        open.site,
        jinn_slices::route::BindSite::StaticScopes(_)
    ));
}

#[rstest::rstest]
fn rows_keep_the_store_order_so_the_newest_is_first() {
    // Given three snapshots as the store returns them: newest first.
    let newest = SessionId::new();
    let rows = actions::build_rows(&[
        summary(newest.clone(), "newest", 30),
        summary(SessionId::new(), "middle", 20),
        summary(SessionId::new(), "oldest", 10),
    ]);

    // When the rows are read top-down.
    let first = rows[0].entry().session_id.clone();

    // Then the first row is the newest snapshot.
    assert_eq!(first, newest);
}

#[rstest::rstest]
#[tokio::test]
async fn the_leader_key_loads_the_active_sessions_snapshots_and_pushes_the_picker_scope() {
    // Given a harness with one active session.
    let harness = Harness::new().await;

    // When `<leader>sS` fires.
    let result = harness.dispatch("open-transcript-snapshot-picker");

    // Then it opens the picker...
    let scope_signal = result.scope_signal.clone();
    assert_eq!(
        scope_signal,
        Some(ScopeSignal::Push(transcript_snapshot_picker_scope()))
    );
    // ...and asks the store for that session's snapshots.
    let loads = published_of::<LoadTranscriptSnapshots>(result);
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0].session_id, harness.active_session());
}

#[rstest::rstest]
#[tokio::test]
async fn the_leader_key_clears_rows_left_from_a_previous_open() {
    // Given a picker still showing two rows from an earlier session.
    let harness = Harness::new().await;
    harness.cell().update(|picker| {
        picker.selection.set_items(actions::build_rows(&[
            summary(SessionId::new(), "old", 1),
            summary(SessionId::new(), "older", 0),
        ]));
    });

    // When `<leader>sS` fires.
    harness.dispatch("open-transcript-snapshot-picker");

    // Then the stale rows are gone before the new load lands.
    assert_eq!(harness.cell().read().selection.filtered_count(), 0);
}

#[rstest::rstest]
#[tokio::test]
async fn enter_with_nothing_highlighted_neither_closes_nor_switches() {
    // Given the picker over an empty list, as while the store read is in flight.
    let harness = Harness::new().await;
    let before = harness.active_session();

    // When Enter fires.
    let result = harness.dispatch("transcript-snapshot-picker-open");

    // Then nothing happens: no scope pop, no switch.
    assert_eq!(result.scope_signal, None);
    assert_eq!(harness.active_session(), before);
}

#[rstest::rstest]
#[tokio::test]
async fn enter_opens_the_highlighted_snapshot_and_pops_the_picker() {
    // Given the picker over one highlighted snapshot, present in the session
    // map as the store would have loaded it.
    let harness = Harness::new().await;
    let snapshot = SessionId::new();
    {
        let mut session = jinn_session_state::ChatSessionState::default();
        session.set_session_id(snapshot.clone());
        harness.state.borrow_mut().session.insert(session);
    }
    harness.cell().update(|picker| {
        picker.selection.set_items(actions::build_rows(&[summary(
            snapshot.clone(),
            "before the rewrite",
            5,
        )]));
    });

    // When Enter fires.
    let result = harness.dispatch("transcript-snapshot-picker-open");

    // Then the snapshot is the active session and the picker is closed.
    assert_eq!(harness.active_session(), snapshot);
    assert_eq!(
        result.scope_signal,
        Some(ScopeSignal::PopIf(transcript_snapshot_picker_scope()))
    );
}

#[rstest::rstest]
#[tokio::test]
async fn escape_closes_the_picker_and_clears_the_highlight() {
    // Given the picker over one highlighted snapshot.
    let harness = Harness::new().await;
    harness.cell().update(|picker| {
        picker.selection.set_items(actions::build_rows(&[summary(
            SessionId::new(),
            "before the rewrite",
            5,
        )]));
    });

    // When Escape fires.
    let result = harness.dispatch("transcript-snapshot-picker-leave");

    // Then the picker pops and the highlight is gone.
    assert_eq!(
        result.scope_signal,
        Some(ScopeSignal::PopIf(transcript_snapshot_picker_scope()))
    );
    assert!(actions::highlighted(&harness.cell().read()).is_none());
}
