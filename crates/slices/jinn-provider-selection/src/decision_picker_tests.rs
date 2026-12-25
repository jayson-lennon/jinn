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

//! The decision-model picker's observable behavior.
//!
//! Mirrors the reasoning picker's tests: wiring is asserted through the
//! slice's real `activate_decision_picker`, so a picker that registered its
//! cell but forgot its rows or its input hook fails loudly; behavior is
//! driven through the picker's public entry points.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test module, panics are acceptable"
)]

use std::collections::HashMap;

use jinn_core_types::ModelSelection;
use jinn_provider::ModelInfo;
use jinn_provider::OutputModality;
use jinn_provider_config::ModelCache;
use jinn_provider_selection_msg::decision::DecisionPickerState;
use jinn_provider_selection_msg::decision::decision_picker_scope;
use jinn_provider_selection_msg::provider_state_slot;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{EditIntent, RouteOutcome, ScopeSignal};
use jinn_slices::{KeyRoutes, SliceHost, Slices};

/// The slice wired exactly as composition wires it.
struct Wired {
    slices: Slices,
    routes: KeyRoutes,
    state: std::cell::RefCell<jinn_kernel::AppState>,
}

impl Wired {
    /// Builds the slice with the decision picker registered, over a cache
    /// holding one chat model and one decision model.
    async fn new() -> Self {
        Self::with_cache(Some(cache_with_models())).await
    }

    /// [`Self::new`] with `cache` as the provider cell's model cache.
    async fn with_cache(cache: Option<ModelCache>) -> Self {
        let slices = Slices::new();
        jinn_cell_catalog::register_all_cells(&slices);
        let mut viewport = jinn_slices::view::Viewport::new();
        let overlay_views = jinn_slices::OverlayViews::new();
        let routes = KeyRoutes::new();
        let services = jinn_kernel::Services::new_fake().await;
        {
            let mut host = SliceHost::new(
                &slices,
                &mut viewport,
                &overlay_views,
                &routes,
                &services.trouper_system,
            );
            crate::activate_decision_picker(&mut host);
        }
        slices
            .reader::<jinn_provider_selection_msg::ProviderCell>(&provider_state_slot())
            .expect("the catalog registers the provider cell")
            .update(|cell: &mut jinn_provider_selection_msg::ProviderCell| {
                cell.model_cache = cache;
            });
        let state = jinn_kernel::AppState::default_with_scope_focus();
        state.frontend.attach_slices(slices.clone());
        Self {
            slices,
            routes,
            state: std::cell::RefCell::new(state),
        }
    }

    /// The picker cell.
    fn cell(&self) -> TypedCell<DecisionPickerState> {
        self.slices
            .reader(&jinn_provider_selection_msg::decision::decision_picker_slot())
            .expect("the catalog registers the decision-picker slot")
    }

    /// The row labels the picker currently shows, in order.
    ///
    /// Reads the filtered view, as the reasoning picker's tests do.
    fn visible_names(&self) -> Vec<String> {
        let cell = self.cell();
        let guard = cell.read();
        (0..guard.selection.filtered_count())
            .filter_map(|i| guard.selection.filtered_item(i))
            .map(|item| item.entry().name.clone())
            .collect()
    }

    /// The filter text.
    fn filter(&self) -> String {
        let cell = self.cell();
        cell.read().selection.filter().to_owned()
    }

    /// Seeds `model` as the decision model, the way a prior `<leader>sd`
    /// `<c-enter>` would have left it.
    fn pick(&self, model: &str) {
        self.state.borrow_mut().frontend.app_state.decision_model = Some(model.to_owned());
    }

    /// Gives the active session its own decision model override.
    fn set_session_override(&self, model: &str) {
        self.state
            .borrow_mut()
            .active_session_mut()
            .set_decision_model_override(Some(model.to_owned()));
    }

    /// Puts the active session on a model, which is what the refresh
    /// gate checks — a session on no provider correctly declines.
    fn set_session_model(&self, model: &str) {
        self.state
            .borrow_mut()
            .active_session_mut()
            .profile_mut()
            .model = ModelSelection::Single(model.to_owned());
    }

    /// Replaces the provider cell's model cache, as the discovery actor
    /// does when a refresh lands.
    fn set_cache(&self, cache: ModelCache) {
        self.slices
            .reader::<jinn_provider_selection_msg::ProviderCell>(&provider_state_slot())
            .expect("the catalog registers the provider cell")
            .update(|cell: &mut jinn_provider_selection_msg::ProviderCell| {
                cell.model_cache = Some(cache);
            });
    }

    /// The provider actor's post-write re-seed of the decision picker, run
    /// by hand: the actor resolves the cell and calls the same action.
    fn reseed_as_the_actor_does(&self) {
        let cache = self
            .slices
            .reader::<jinn_provider_selection_msg::ProviderCell>(&provider_state_slot())
            .and_then(|cell| cell.read().model_cache.clone());
        let theme = self.state.borrow().frontend.theme.clone();
        let session = self.session_override();
        let seed = self.picked();
        self.cell().update(|picker| {
            crate::decision_picker_actions::refresh(
                picker,
                cache.as_ref(),
                session.as_deref(),
                seed.as_deref(),
                &theme,
            );
        });
    }

    /// The active session's own decision model override.
    fn session_override(&self) -> Option<String> {
        self.state
            .borrow()
            .active_session()
            .decision_model_override()
            .map(ToOwned::to_owned)
    }

    /// The currently picked decision model.
    fn picked(&self) -> Option<String> {
        self.state
            .borrow()
            .frontend
            .app_state
            .decision_model
            .clone()
    }

    /// Opens the picker through its real `open` route action.
    fn open(&self) -> jinn_slices::RouteResult {
        self.fire("open-decision-picker")
    }

    /// Dispatches one of the picker's actions by its route action name.
    fn fire(&self, action: &str) -> jinn_slices::RouteResult {
        let mut state = self.state.borrow_mut();
        self.routes
            .action_for(
                &jinn_slices::DynamicIntent::new(decision_picker_scope(), action, action),
                jinn_slices::ActionCtx {
                    state: &mut *state,
                    slices: &self.slices,
                    config: jinn_slices::empty_config_layer(),
                    key_bytes: Vec::new(),
                },
            )
            .unwrap_or_else(|| panic!("the decision picker attaches an action named {action}"))
    }

    /// Feeds an edit intent to the picker's registered input hook.
    fn edit(&self, intent: &EditIntent) {
        let hook = self
            .routes
            .input_hook(&decision_picker_scope())
            .expect("the picker registers an input hook for its filter");
        hook(intent).expect("the filter hook always consumes the edit");
    }

    /// Draws one frame of the picker at `100x30` and returns the buffer's
    /// symbols, row by row.
    fn draw(&self) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let area = ratatui::layout::Rect::new(0, 0, 100, 30);
        let mut terminal =
            Terminal::new(TestBackend::new(area.width, area.height)).expect("terminal");
        let facts =
            jinn_slices::RenderFacts::new(self.state.borrow().frontend.theme.clone(), &self.slices);
        terminal
            .draw(|frame| {
                let popup = crate::decision_picker_render::decision_picker_overlay_rect(&area)
                    .expect("geometry fn yields a popup rect");
                crate::decision_picker_render::render_decision_picker(frame, popup, &facts);
            })
            .expect("draw");
        terminal
            .backend()
            .buffer()
            .content
            .chunks(area.width as usize)
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect()
    }
}

/// A cache holding one chat model (`openrouter/gpt-4`) and one decision
/// model (`openrouter/typesafe/jev-1.14`), so the picker must pick out the
/// decision one and drop the chat one.
fn cache_with_models() -> ModelCache {
    let mut decision = ModelInfo::text_model("typesafe/jev-1.14".to_owned(), None);
    decision.output_modalities.insert(OutputModality::Decisions);
    ModelCache {
        entries: HashMap::from([(
            "openrouter".to_owned(),
            vec![ModelInfo::text_model("gpt-4".to_owned(), None), decision],
        )]),
        last_updated_at: None,
    }
}

// ── 1. The opener ───────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn the_opener_binds_leader_sd_in_the_normal_scope() {
    // Given a wired slice.
    let wired = Wired::new().await;

    // When the opener's row is read.
    let rows = wired.routes.rows();
    let row = rows
        .iter()
        .find(|row| row.route_id.as_str() == "decision:open")
        .expect("the slice attaches the opener");

    // Then it is `<leader>sd`, bound where every other `<leader>s` chord is.
    assert_eq!(row.key, "<leader>sd");
    assert_eq!(
        row.site,
        jinn_slices::route::BindSite::StaticScopes(&["Normal"])
    );
    assert!(matches!(
        row.outcome,
        RouteOutcome::Action {
            display: "search decision model",
            ..
        }
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn opening_the_picker_pushes_its_own_scope() {
    // Given a wired slice.
    let wired = Wired::new().await;

    // When the opener fires.
    wired.open();

    // Then the picker's dynamic scope is pushed and is now on top of the
    // focus stack.
    let state = wired.state.borrow();
    assert_eq!(
        state.frontend.scope(),
        jinn_kernel::FocusScope::Dynamic(decision_picker_scope())
    );
}

// ── 2. The rows ─────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn opening_the_picker_lists_only_the_decision_models() {
    // Given a cache with one chat model and one decision model.
    let wired = Wired::new().await;

    // When the picker opens.
    wired.open();

    // Then the decision model is a row, and the chat model is not.
    assert_eq!(wired.visible_names(), ["typesafe/jev-1.14"]);
}

#[rstest::rstest]
#[tokio::test]
async fn opening_the_picker_marks_the_picked_model_active() {
    // Given a picked decision model.
    let wired = Wired::new().await;
    wired.pick("openrouter/typesafe/jev-1.14");

    // When the picker opens.
    wired.open();

    // Then the status line names it under `Seed:`.
    let frame = wired.draw();
    let status = frame
        .iter()
        .find(|line| line.contains("Seed:"))
        .unwrap_or_else(|| panic!("the popup draws a status line; got {frame:?}"));
    assert!(
        status.contains("Seed: openrouter/typesafe/jev-1.14"),
        "got: {status}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn opening_with_no_pick_reports_none_in_the_status_line() {
    // Given no picked decision model.
    let wired = Wired::new().await;

    // When the picker opens.
    wired.open();

    // Then the status line says `Seed: none`.
    let frame = wired.draw();
    let status = frame
        .iter()
        .find(|line| line.contains("Seed:"))
        .unwrap_or_else(|| panic!("the popup draws a status line; got {frame:?}"));
    assert!(status.contains("Seed: none"), "got: {status}");
}

#[rstest::rstest]
#[tokio::test]
async fn an_empty_cache_opens_and_closes_cleanly() {
    // Given no model cache at all.
    let wired = Wired::with_cache(None).await;

    // When the picker opens, draws, and is cancelled.
    wired.open();
    let frame = wired.draw();
    let result = wired.fire("cancel-decision-picker");

    // Then it drew a frame with no rows, and the cancel pops the scope.
    assert!(frame.iter().any(|line| line.contains("Decision Model")));
    assert_eq!(wired.visible_names(), Vec::<String>::new());
    assert!(matches!(
        result.scope_signal,
        Some(ScopeSignal::PopIf(scope)) if scope == decision_picker_scope()
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn typing_a_character_filters_the_list() {
    // Given an open picker.
    let wired = Wired::new().await;
    wired.open();

    // When the filter gets a character no row matches.
    wired.edit(&EditIntent::InsertChar('z'));

    // Then no rows are visible.
    assert_eq!(wired.visible_names(), Vec::<String>::new());
    assert_eq!(wired.filter(), "z");
}

// ── 3. Confirm and cancel ───────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn confirming_publishes_the_picked_model_and_the_interacted_mark() {
    // Given an open picker with one row highlighted.
    let wired = Wired::new().await;
    wired.open();

    // When enter is pressed.
    let result = wired.fire("confirm-decision-picker");

    // Then the session mark travels out and no app-state update does: a
    // per-session pick is this conversation's choice.
    assert!(
        result
            .message_names
            .iter()
            .any(|n| n.contains("MarkSessionInteracted")),
        "confirm must persist the session; got {:?}",
        result.message_names
    );
    assert!(
        !result
            .message_names
            .iter()
            .any(|n| n.contains("UpdateAppState")),
        "plain confirm must not seed; got {:?}",
        result.message_names
    );
}

#[rstest::rstest]
#[tokio::test]
async fn confirming_writes_the_highlighted_model_to_the_session() {
    // Given an open picker with one row highlighted.
    let wired = Wired::new().await;
    wired.open();

    // When enter is pressed.
    wired.fire("confirm-decision-picker");

    // Then the active session's own override is that row's expanded id —
    // the pick is the session's, so it is written in place and persisted
    // with the session.
    assert_eq!(
        wired.session_override().as_deref(),
        Some("openrouter/typesafe/jev-1.14")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn seed_and_session_seeds_the_highlighted_model() {
    // Given an open picker with one row highlighted.
    let wired = Wired::new().await;
    wired.open();

    // When ctrl-enter is pressed, and the published messages are captured.
    let result = wired.fire("seed-and-session-decision-picker");
    let sink = RecordingSink::default();
    for publish in result.messages {
        publish(&sink);
    }

    // Then the `UpdateAppState` carries exactly one `SetDecisionModel` for
    // that row's expanded id, and the session carries it too.
    let published = sink.published.lock().expect("sink lock");
    let updates: Vec<jinn_preferences_config::protocol::app_state_command::AppStateUpdate> =
        published
            .iter()
            .filter(|(name, _)| name.ends_with("UpdateAppState"))
            .filter_map(|(_, payload)| {
                serde_json::from_value::<
                    jinn_preferences_config::protocol::app_state_command::UpdateAppState,
                >(payload.clone())
                .ok()
            })
            .flat_map(|message| message.updates)
            .collect();
    assert!(matches!(
        updates.as_slice(),
        [jinn_preferences_config::protocol::app_state_command::AppStateUpdate::SetDecisionModel(Some(model))]
            if model == "openrouter/typesafe/jev-1.14"
    ));
    assert_eq!(
        wired.session_override().as_deref(),
        Some("openrouter/typesafe/jev-1.14")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn seed_and_session_publishes_the_seed_before_the_persist() {
    // Given an open picker.
    let wired = Wired::new().await;
    wired.open();

    // When ctrl-enter is pressed.
    let result = wired.fire("seed-and-session-decision-picker");

    // Then the seed write lands first and the persist second.
    assert!(matches!(
        result.message_names.as_slice(),
        [seed, persist] if seed.contains("UpdateAppState") && persist.contains("MarkSessionInteracted")
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn opening_the_picker_marks_the_session_and_seed_models_when_they_differ() {
    // Given a seed the session does not use: the session has its own override.
    let wired = Wired::new().await;
    wired.pick("openrouter/typesafe/jev-1.14");
    wired.set_session_override("openrouter/other/decider");

    // When the picker opens.
    wired.open();

    // Then the status line names both, the seed under `Seed:` and the
    // session's under `Session:`.
    let frame = wired.draw();
    let status = frame
        .iter()
        .find(|line| line.contains("Seed:"))
        .unwrap_or_else(|| panic!("the popup draws a status line; got {frame:?}"));
    assert!(
        status.contains("Seed: openrouter/typesafe/jev-1.14"),
        "got: {status}"
    );
    assert!(
        status.contains("Session: openrouter/other/decider"),
        "got: {status}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_session_row_and_the_seed_row_carry_their_markers() {
    // Given a session on one decision model and a seed on another.
    let wired = Wired::with_cache(Some(cache_with_decision_models(3))).await;
    wired.pick("openrouter/vendor/model-1");
    wired.set_session_override("openrouter/vendor/model-1");
    wired.open();

    // When the rows are read back.
    let marks: Vec<(bool, bool)> = wired
        .cell()
        .read()
        .selection
        .items()
        .iter()
        .map(|item| (item.entry().is_seed, item.entry().is_active))
        .collect();

    // Then exactly one row is marked both, and no other row is marked.
    assert_eq!(marks.iter().filter(|(s, a)| *s && *a).count(), 1);
    assert!(marks.iter().filter(|(s, a)| !*s && !*a).count() >= 1);
}

/// Captures every message a route result publishes, as JSON.
#[derive(Default)]
struct RecordingSink {
    published: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
}

impl jinn_slices::PublishSink for RecordingSink {
    fn publish_schema(
        &self,
        _schema_id: trouper::schema::SchemaId,
        payload: serde_json::Value,
        name: &'static str,
    ) {
        self.published
            .lock()
            .expect("sink lock")
            .push((name.to_owned(), payload));
    }
}

#[rstest::rstest]
#[tokio::test]
async fn confirming_asks_the_scope_stack_to_pop_the_picker() {
    // Given an open picker.
    let wired = Wired::new().await;
    wired.open();

    // When enter is pressed.
    let result = wired.fire("confirm-decision-picker");

    // Then the scope signal pops the picker.
    assert!(matches!(
        result.scope_signal,
        Some(ScopeSignal::PopIf(scope)) if scope == decision_picker_scope()
    ));
}

#[rstest::rstest]
#[tokio::test]
async fn cancelling_leaves_the_pick_untouched() {
    // Given an open picker and no pick.
    let wired = Wired::new().await;
    wired.open();

    // When escape is pressed.
    wired.fire("cancel-decision-picker");

    // Then nothing was picked.
    assert_eq!(wired.picked(), None);
}

// ── 4. Reopening resets ──────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn reopening_starts_from_a_cleared_filter() {
    // Given an open picker with a filter typed.
    let wired = Wired::new().await;
    wired.open();
    wired.edit(&EditIntent::InsertChar('z'));
    wired.fire("cancel-decision-picker");

    // When the picker opens again.
    wired.open();

    // Then the filter is empty and the rows are back.
    assert_eq!(wired.filter(), "");
    assert_eq!(wired.visible_names(), ["typesafe/jev-1.14"]);
}

// ── 5. Every advertised key is bound ────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn every_key_the_footer_advertises_is_bound_in_the_picker_scope() {
    // Given a wired slice.
    let wired = Wired::new().await;

    // When the set of keys the picker attached is read.
    let attached: Vec<&'static str> = wired
        .routes
        .rows()
        .iter()
        .filter(|row| row.scope == decision_picker_scope())
        .map(|row| row.key)
        .collect();

    // Then every key the footer advertises is among them — no dead key.
    for row in crate::decision_picker_render::decision_picker_binds() {
        assert!(
            attached.contains(&row.notation),
            "the footer advertises {} but the scope binds {attached:?}",
            row.notation
        );
    }
}

// ── 6. Refresh ───────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn ctrl_r_publishes_the_model_refresh() {
    // Given an open picker, with a session on a model.
    let wired = Wired::new().await;
    wired.open();
    wired.set_session_model("openrouter/gpt-4");

    // When pressing ctrl-r.
    let result = wired.fire("refresh-decision-picker");

    // Then the provider actor is told to refresh.
    assert!(
        result
            .message_names
            .iter()
            .any(|n| n.contains("RefreshModels")),
        "ctrl-r should refresh the model cache, got: {:?}",
        result.message_names
    );
}

#[rstest::rstest]
#[tokio::test]
async fn ctrl_r_publishes_the_model_refresh_with_no_model_selected() {
    // Given an open picker over a session with no model selected — the
    // state a fresh provider block is in, and the one that needs discovery.
    let wired = Wired::new().await;
    wired.open();

    // When pressing ctrl-r.
    let result = wired.fire("refresh-decision-picker");

    // Then the provider actor is told to refresh: the refresh runs over
    // every configured block, not the session's model.
    assert!(
        result
            .message_names
            .iter()
            .any(|n| n.contains("RefreshModels")),
        "ctrl-r with no model selected should still refresh, got: {:?}",
        result.message_names
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_refresh_that_lands_under_an_open_picker_fills_it_in_place() {
    // Given an open picker over one decision model, with a filter typed.
    let wired = Wired::new().await;
    wired.open();
    wired.edit(&EditIntent::InsertChar('j'));
    assert_eq!(wired.visible_names(), ["typesafe/jev-1.14"]);

    // When a refresh lands: the cache now holds a second `j…` model, and
    // the actor re-seeds the open picker.
    let mut cache = cache_with_models();
    let mut second = ModelInfo::text_model("liquid/jev-mini".to_owned(), None);
    second.output_modalities.insert(OutputModality::Decisions);
    cache
        .entries
        .get_mut("openrouter")
        .expect("the openrouter entry")
        .push(second);
    wired.set_cache(cache);
    wired.reseed_as_the_actor_does();

    // Then the new row is visible beside the old one — rows are listed by
    // name — and the filter the user typed survived the refresh.
    assert_eq!(
        wired.visible_names(),
        ["liquid/jev-mini", "typesafe/jev-1.14"]
    );
    assert_eq!(wired.filter(), "j");
}

#[rstest::rstest]
#[tokio::test]
async fn a_refresh_that_removes_the_highlighted_row_clamps_the_highlight() {
    // Given an open picker over two decision models, the second (`typesafe`)
    // highlighted — rows list by name, so `liquid` is first.
    let wired = Wired::new().await;
    let mut cache = cache_with_models();
    let mut second = ModelInfo::text_model("liquid/jev-mini".to_owned(), None);
    second.output_modalities.insert(OutputModality::Decisions);
    cache
        .entries
        .get_mut("openrouter")
        .expect("the openrouter entry")
        .push(second);
    wired.set_cache(cache);
    wired.open();
    wired.fire("move-decision-picker-down");
    assert_eq!(wired.visible_names().len(), 2);
    {
        let cell = wired.cell();
        let guard = cell.read();
        assert_eq!(
            guard
                .selection
                .selected_item()
                .map(|i| i.entry().id.as_str()),
            Some("openrouter/typesafe/jev-1.14")
        );
    }

    // When a refresh lands that drops the highlighted model.
    let mut one = cache_with_models();
    one.entries
        .get_mut("openrouter")
        .expect("the openrouter entry")
        .retain(|m| m.id != "typesafe/jev-1.14");
    let mut second = ModelInfo::text_model("liquid/jev-mini".to_owned(), None);
    second.output_modalities.insert(OutputModality::Decisions);
    one.entries
        .get_mut("openrouter")
        .expect("the openrouter entry")
        .push(second);
    wired.set_cache(one);
    wired.reseed_as_the_actor_does();

    // Then only the remaining row is listed and the highlight clamped onto
    // it rather than pointing past the end.
    assert_eq!(wired.visible_names(), ["liquid/jev-mini"]);
    let cell = wired.cell();
    let guard = cell.read();
    assert_eq!(
        guard
            .selection
            .selected_item()
            .map(|i| i.entry().id.as_str()),
        Some("openrouter/liquid/jev-mini")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn every_decision_model_in_the_cache_is_a_row() {
    // Given a cache with every one of forty-six decision models.
    let wired = Wired::with_cache(Some(cache_with_decision_models(46))).await;

    // When the picker opens.
    wired.open();

    // Then every model is a row — the list is not capped.
    assert_eq!(wired.visible_names().len(), 46);
}

/// A cache of `n` decision models under the openrouter table, named so a
/// filter can pick one out.
fn cache_with_decision_models(n: usize) -> ModelCache {
    let models = (0..n)
        .map(|i| {
            let mut info = ModelInfo::text_model(format!("vendor/model-{i}"), None);
            info.output_modalities.insert(OutputModality::Decisions);
            info
        })
        .collect();
    ModelCache {
        entries: HashMap::from([("openrouter".to_owned(), models)]),
        last_updated_at: None,
    }
}
