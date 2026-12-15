//! Standardized render context for the TUI render path.
//!
//! [`RenderCtx`] wraps a shared reference to [`AppState`] plus the
//! slices registry, and is threaded through every render function. It
//! provides a single, extensible context type that can grow to hold
//! command sinks, or other capabilities without changing function
//! signatures. Slice renderers resolve their cells through
//! [`RenderCtx::slices`] instead of reading `FrontendState` fields.

use crate::common::app_state::AppState;
use jinn_context_curation_msg::prune_report;
use jinn_session_state::aggregate_tree_stats;
use jinn_slices::AppFact;
use jinn_slices::OverlayViewFn;
use jinn_slices::OverlayViews;
use jinn_slices::Slices;
use jinn_slices::render_facts::RenderFacts as SliceFacts;

impl jinn_slices::DrawContext<AppState> for RenderCtx<'_> {
    fn state(&self) -> &AppState {
        self.state
    }

    fn slices(&self) -> &Slices {
        self.slices
    }

    fn overlay_views(&self) -> &OverlayViews<SliceFacts> {
        self.overlay_views
    }

    fn config(&self) -> &jinn_config::ConfigLayer {
        self.config
    }
}

/// Render context passed to every render function.
///
/// Contains read-only access to application state and the slice
/// registry. Constructed once per frame in the top-level `render()`
/// function and passed through the entire render tree.
pub struct RenderCtx<'a> {
    /// Read-only application state.
    pub state: &'a AppState,
    /// The slices registry: slice renderers resolve read handles here.
    pub slices: &'a Slices,
    /// Slice-registered overlay renderers for dynamic scopes (the quake
    /// bar). Overlay slices register at activation; an unregistered
    /// scope renders nothing.
    pub overlay_views: &'a OverlayViews<SliceFacts>,
    /// The configuration layer. Render-path consumers read config the
    /// same way every other consumer does — a live handle, at the point
    /// of use — rather than through a cache seeded elsewhere.
    ///
    /// A cheap cloneable handle, not a borrowed snapshot: a frame that
    /// straddles a `reload` sees the new value. A read hands back a shared
    /// handle to the layer's memoized section value, so it costs a lock,
    /// a map lookup, and a refcount bump — never a document clone.
    pub config: &'a jinn_config::ConfigLayer,
}

impl<'a> RenderCtx<'a> {
    /// Creates a new render context wrapping the given state reference,
    /// slices registry, and overlay-view registry.
    pub fn new(
        state: &'a AppState,
        slices: &'a Slices,
        overlay_views: &'a OverlayViews<SliceFacts>,
        config: &'a jinn_config::ConfigLayer,
    ) -> Self {
        Self {
            state,
            slices,
            overlay_views,
            config,
        }
    }

    /// A context over an empty configuration layer, for tests and for any
    /// caller that has no layer at hand.
    ///
    /// Every section reads as its default through this, so a test that
    /// does not care about configuration can build a context without one.
    #[must_use]
    pub fn new_with_default_config(
        state: &'a AppState,
        slices: &'a Slices,
        overlay_views: &'a OverlayViews<SliceFacts>,
    ) -> Self {
        Self::new(state, slices, overlay_views, empty_config_layer())
    }

    /// Returns the overlay renderer registered for a dynamic scope, if
    /// any. Overlay slices register at activation; an unregistered scope
    /// renders nothing.
    #[must_use]
    pub fn overlay_view(
        &self,
        scope: &jinn_slices::SliceScopeId,
    ) -> Option<OverlayViewFn<SliceFacts>> {
        self.overlay_views.view(scope)
    }

    /// Builds the slice-facing facts context for one frame: the same
    /// theme the app state carries, the live registry, and the
    /// session-facts composition seeds each frame (prune accumulator,
    /// prune report, lifecycle label). Slice overlay renderers receive
    /// this instead of `&RenderCtx` so their crates stay kernel-free.
    #[must_use]
    pub fn facts(&self) -> jinn_slices::RenderFacts {
        let session = self.state.active_session();
        let report = prune_report(session.history());
        let mut facts = SliceFacts::new(self.state.frontend.theme.clone(), self.slices);
        // The term overlay's facts: the mirror key, the capture flag, and
        // the configured toggle key (the border hint's capture glyph).
        // Consumed by the term slice's overlay renderer (`term:capture`
        // styling and hints); absent facts degrade chrome, never panic.
        let capturing = matches!(
            self.state.frontend.scope(),
            jinn_slices::FocusScope::Dynamic(id)
                if id == jinn_term_msg::control_scope()
        );
        let toggle_key = self
            .config
            .read::<jinn_preferences_config::schemas::term::InteractiveTermPrefs>()
            .control_toggle_key
            .clone();
        facts.set_facts([
            AppFact {
                key: "session.prune-pending",
                value: format!(
                    "Prune ctx pending: {} tok",
                    session.accumulated_overrides_total()
                ),
            },
            AppFact {
                key: "session.prune-pruned",
                value: format!(
                    "Prune ctx pruned: {} tok ({} entries)",
                    report.tokens, report.entries
                ),
            },
            AppFact {
                key: "session.cwd",
                value: session.cwd().to_string(),
            },
            AppFact {
                key: "session.lifecycle",
                value: match session.lifecycle_name() {
                    None => "Lifecycle: <none>".to_owned(),
                    Some(name) => {
                        format!("Lifecycle: {name} ({})", session.lifecycle_script_state())
                    }
                },
            },
            AppFact {
                key: jinn_term_msg::overlay_facts::SESSION_ID,
                value: session.session_id().to_string(),
            },
            AppFact {
                key: jinn_term_msg::overlay_facts::CAPTURING,
                value: if capturing { "1" } else { "0" }.to_owned(),
            },
            AppFact {
                key: jinn_term_msg::overlay_facts::TOGGLE_KEY,
                value: toggle_key,
            },
        ]);
        // The model-market popup's usage-derived projection mix: the
        // current tree's measured token totals, seeded each frame so the
        // popup's `m` toggle can rank under the workload actually run.
        // The working-interval map is empty here — the token fields the
        // mix derives from don't depend on it.
        let tree = aggregate_tree_stats(
            self.state.session.sessions(),
            self.state.session.frozen_nodes(),
            self.state.session.active_session_id(),
            &std::collections::HashMap::new(),
        );
        facts.set_facts([
            AppFact {
                key: "session.tree-effective-sent",
                value: tree.effective_sent.to_string(),
            },
            AppFact {
                key: "session.tree-total-received",
                value: tree.total_received.to_string(),
            },
            AppFact {
                key: "session.tree-cached-total",
                value: tree.cached_total.to_string(),
            },
            AppFact {
                key: "session.tree-measured-sent",
                value: tree.measured_sent.to_string(),
            },
        ]);
        facts
    }
}

/// A process-lifetime configuration layer with nothing in it, for tests
/// that reach a config-taking function without caring about config.
///
/// Every section reads as its default through it. Backed by a
/// `OnceLock` so a test does not allocate a document per call.
///
/// # Panics
///
/// Panics if the shared empty layer cannot be constructed. That can only
/// fail if an empty document stops parsing, which is a build-time
/// invariant of the layer rather than anything a caller can cause.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "an empty document always parses; failure is a broken invariant, not a caller error"
)]
pub fn empty_config_layer() -> &'static jinn_config::ConfigLayer {
    static EMPTY: std::sync::OnceLock<jinn_config::ConfigLayer> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| {
        jinn_config::ConfigLayer::load(std::sync::Arc::new(
            jinn_config::InMemoryConfigStorage::default(),
        ))
        .expect("an empty document always loads")
    })
}

/// Whether anything on screen animates, so a frame must be drawn to advance it.
///
/// The one predicate the poll thread asks to decide a frame is owed without
/// input. It is conservative — any session working, anywhere, counts, since
/// the sidebar marks every busy session with a turning throbber and a
/// background session's marker animates as much as the active one's. The
/// spinners it covers, by surface:
///
/// * the active session's streaming indicator, when its phase is working;
/// * every sidebar row's throbber, for the same reason;
/// * the sidebar footer's hydration spinner, while startup hydration runs;
/// * the chat log's session-load line, while a session loads from disk;
/// * the session preview's loading box, while a preview render is in flight.
///
/// The preview's working-time clock is covered by the first bullet: a
/// previewed session that is working animates its own row. An idle jinn
/// has none of these and draws nothing.
#[must_use]
pub fn screen_is_animating(state: &AppState) -> bool {
    let any_working = state
        .session
        .iter()
        .any(|(_, session)| session.phase().is_working());
    let startup_hydrating = state.session.is_startup_hydrating();
    let loading = state.session.is_loading();
    let preview_loading = state.frontend.with_sections(
        |s| {
            s.sessions
                .selected_id
                .as_ref()
                .is_some_and(|id| s.sessions.preview.is_in_flight_for(id))
        },
        || false,
    );
    any_working || startup_hydrating || loading || preview_loading
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test code")]

    use super::{RenderCtx, screen_is_animating};
    use crate::common::app_state::AppState;
    use crate::protocol::ChangeSource;
    use crate::protocol::ChatEntry;
    use crate::protocol::ChatEntryId;
    use crate::protocol::ContextOverride;
    use jinn_slices::OverlayViews;
    use jinn_slices::Slices;

    fn ctx_for<'a>(
        state: &'a AppState,
        slices: &'a Slices,
        views: &'a OverlayViews<jinn_slices::render_facts::RenderFacts>,
    ) -> RenderCtx<'a> {
        RenderCtx::new_with_default_config(state, slices, views)
    }

    fn worker_prune(entry: &mut ChatEntry) {
        entry.apply_context_override(
            ContextOverride::ForcedExclude,
            ChangeSource::Worker {
                name: "tool_age_window".to_owned(),
            },
        );
    }

    fn facts_via(state: &AppState, slices: &Slices) -> jinn_slices::render_facts::RenderFacts {
        let views = OverlayViews::new();
        ctx_for(state, slices, &views).facts()
    }

    #[rstest::rstest]
    #[test]
    fn an_idle_app_state_is_not_animating() {
        // Given a default state: every session idle, nothing loading.
        let state = AppState::default();

        // When asking whether the screen animates.
        let animating = screen_is_animating(&state);

        // Then it does not, so an idle jinn draws nothing.
        assert!(!animating);
    }

    #[rstest::rstest]
    #[test]
    fn a_working_session_animates_the_screen() {
        // Given a session whose phase is working.
        let mut state = AppState::default();
        state.active_session_mut().rewind_for_retry();

        // When asking whether the screen animates.
        let animating = screen_is_animating(&state);

        // Then it does: the streaming indicator and the sidebar row turn.
        assert!(animating);
    }

    #[rstest::rstest]
    #[test]
    fn startup_hydration_animates_the_screen() {
        // Given startup hydration in progress.
        let mut state = AppState::default();
        state.session.begin_startup_hydration();

        // When asking whether the screen animates.
        let animating = screen_is_animating(&state);

        // Then it does: the sidebar footer spins.
        assert!(animating);
    }

    #[rstest::rstest]
    #[test]
    fn a_session_loading_from_disk_animates_the_screen() {
        // Given a session load in progress.
        let mut state = AppState::default();
        let id = state.session.active_session_id().clone();
        state.session.begin_load(id);

        // When asking whether the screen animates.
        let animating = screen_is_animating(&state);

        // Then it does: the chat log's load line spins.
        assert!(animating);
    }

    #[rstest::rstest]
    #[test]
    fn facts_seed_the_prune_pending_label_from_the_accumulator() {
        // Given an app state whose session has a buffered prune mutation.
        let mut state = AppState::default();
        state.active_session_mut().route_override(
            ChatEntryId::new(),
            ContextOverride::ForcedExclude,
            ChangeSource::User,
            120,
        );
        let slices = Slices::new();

        // When building the facts context.
        let facts = facts_via(&state, &slices);

        // Then the prune-pending fact carries the trunk-format label.
        assert_eq!(
            facts.fact("session.prune-pending"),
            Some("Prune ctx pending: 120 tok")
        );
    }

    #[rstest::rstest]
    #[test]
    fn facts_seed_the_prune_pruned_label_from_the_report() {
        // Given an app state whose history holds a worker-pruned entry.
        let mut state = AppState::default();
        let mut entry = ChatEntry::user("big tool output");
        entry.token_count = Some(55);
        worker_prune(&mut entry);
        state.active_session_mut().push_entry(entry);
        let slices = Slices::new();

        // When building the facts context.
        let facts = facts_via(&state, &slices);

        // Then the prune-pruned fact carries the trunk-format label.
        assert_eq!(
            facts.fact("session.prune-pruned"),
            Some("Prune ctx pruned: 55 tok (1 entries)")
        );
    }

    #[rstest::rstest]
    #[test]
    fn facts_seed_the_lifecycle_label_for_blank_lifecycles() {
        // Given an app state with no lifecycle on the active session.
        let state = AppState::default();
        let slices = Slices::new();

        // When building the facts context.
        let facts = facts_via(&state, &slices);

        // Then the lifecycle fact shows the trunk "<none>" label.
        assert_eq!(facts.fact("session.lifecycle"), Some("Lifecycle: <none>"));
    }

    #[rstest::rstest]
    #[test]
    fn facts_seed_the_lifecycle_label_with_script_state() {
        // Given an app state whose session was created by a lifecycle.
        let mut state = AppState::default();
        state
            .active_session_mut()
            .set_lifecycle_name(Some("review".to_owned()));
        let slices = Slices::new();

        // When building the facts context.
        let facts = facts_via(&state, &slices);

        // Then the lifecycle fact names the lifecycle and its script state.
        assert_eq!(
            facts.fact("session.lifecycle"),
            Some("Lifecycle: review (nothing_ran)")
        );
    }
}
