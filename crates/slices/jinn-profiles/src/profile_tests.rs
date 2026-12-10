//! The profile picker's observable behavior.
//!
//! Every test runs the slice exactly as composition wires it: `activate`
//! builds the real route table, actions are dispatched by name through it,
//! and scope signals are applied the way the kernel's `apply_scope_signal`
//! applies them — including firing the scope-enter hook that reads
//! `jinn.toml` and builds the rows. The document is an in-memory layer, so
//! a save followed by a read is a real round trip through the patcher.
//!
//! What is asserted is what a user sees: the rows the picker lists, the
//! session's settings after a load, and the document after a save.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test module, panics are acceptable"
)]

use jinn_core_types::ModelSelection;
use jinn_kernel::AppState;
use jinn_persona_msg::{Personas, personas_slot};
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_profiles_msg::{
    ProfilePickerState, profile_name_scope, profile_picker_scope, profile_picker_slot,
};
use jinn_slices::Persona;
use jinn_slices::cell::TypedCell;
use jinn_slices::route::{EditIntent, ScopeSignal};
use jinn_slices::{KeyRoutes, SliceHost, Slices};

/// A complete saved profile, as a document fragment.
const REVIEW: &str = r#"
[[profile.entry]]
name = "review"
model = { single = "openrouter/a/dear" }
persona_name = "tutor"
system_template = "freehand"
reasoning_effort = "high"
endpoint = "anthropic"
tool_filter = { mode = "allow", names = ["bash"] }
skill_filter = { mode = "allow", names = [] }
enabled_mcp_servers = ["parallel"]
"#;

/// The slice wired exactly as composition wires it, over a `jinn.toml`.
struct Wired {
    slices: Slices,
    routes: KeyRoutes,
    state: std::cell::RefCell<AppState>,
    config: jinn_config::ConfigLayer,
}

impl Wired {
    /// Wires the slice over a `jinn.toml` holding these profiles.
    async fn new(document: &str) -> Self {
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
            crate::activate(&mut host);
        }
        // The personas cell holds the personas a load may switch to, each
        // with a compaction block, so a load does not raise the
        // blockless-persona error.
        slices
            .reader::<Personas>(&personas_slot())
            .expect("the catalog registers the personas cell")
            .update(|personas: &mut Personas| {
                personas.entries = ["tutor", "coder"]
                    .into_iter()
                    .map(|name| Persona {
                        name: name.to_owned(),
                        description: String::new(),
                        body: String::new(),
                        handoff_prompt: "<compaction>x</compaction>".to_owned(),
                    })
                    .collect();
            });
        let config = jinn_config::testutil::config_layer(document);
        let state = AppState::default();
        state.frontend.attach_slices(slices.clone());
        Self {
            slices,
            routes,
            state: std::cell::RefCell::new(state),
            config,
        }
    }

    /// The picker cell.
    fn cell(&self) -> TypedCell<ProfilePickerState> {
        self.slices
            .reader(&profile_picker_slot())
            .expect("the catalog registers the profile picker cell")
    }

    /// Opens the picker the way the kernel does: dispatch the opener, then
    /// apply the scope signal it requested, firing the scope-enter hook.
    fn open(&self) {
        let signal = self
            .fire_picker("open-profile-picker")
            .scope_signal
            .expect("the opener requests a push");
        self.apply_signal(signal);
    }

    /// Opens the name popup the way the kernel does.
    fn open_name_popup(&self) {
        let signal = self
            .fire_picker("save-session-as-profile")
            .scope_signal
            .expect("the save key requests a push");
        self.apply_signal(signal);
    }

    /// Applies a scope signal the way the kernel does, so a scope-enter
    /// hook fires on a push.
    fn apply_signal(&self, signal: ScopeSignal) {
        let mut state = self.state.borrow_mut();
        match signal {
            ScopeSignal::Push(id) => {
                state
                    .frontend
                    .scope_push(jinn_slices::FocusScope::Dynamic(id.clone()));
                if let Some(hook) = self.routes.scope_enter_hook(&id) {
                    hook(jinn_slices::ActionCtx {
                        state: &mut *state,
                        slices: &self.slices,
                        config: &self.config,
                        key_bytes: Vec::new(),
                    });
                }
            }
            ScopeSignal::PopIf(id) => {
                if matches!(&state.frontend.scope(), jinn_slices::FocusScope::Dynamic(cur) if *cur == id)
                {
                    state.frontend.scope_pop();
                }
            }
        }
    }

    /// Dispatches an action by name through the real route table.
    fn fire(&self, scope: jinn_slices::SliceScopeId, action: &str) -> jinn_slices::RouteResult {
        let mut state = self.state.borrow_mut();
        self.routes
            .action_for(
                &jinn_slices::DynamicIntent::new(scope, action, action),
                jinn_slices::ActionCtx {
                    state: &mut *state,
                    slices: &self.slices,
                    config: &self.config,
                    key_bytes: Vec::new(),
                },
            )
            .unwrap_or_else(|| panic!("the profile slice attaches an action named {action}"))
    }

    /// Dispatches an action bound in the picker's own scope.
    fn fire_picker(&self, action: &str) -> jinn_slices::RouteResult {
        self.fire(profile_picker_scope(), action)
    }

    /// Dispatches an action bound in the name popup's scope.
    fn fire_name(&self, action: &str) -> jinn_slices::RouteResult {
        self.fire(profile_name_scope(), action)
    }

    /// The names the picker currently lists.
    fn visible_names(&self) -> Vec<String> {
        let cell = self.cell();
        let guard = cell.read();
        (0..guard.selection.filtered_count())
            .filter_map(|i| guard.selection.filtered_item(i))
            .map(|item| item.entry().name.clone())
            .collect()
    }

    /// The profile entries `jinn.toml` holds right now.
    fn saved(&self) -> Vec<ProfileEntryConfig> {
        self.config
            .get_list::<ProfileEntryConfig>()
            .expect("the document's profile list parses")
    }

    /// The name popup's status line text.
    fn status(&self) -> String {
        let cell = self.cell();
        let guard = cell.read();
        crate::name_popup::status_line(&guard, &jinn_theme::default_theme()).to_string()
    }

    /// The names of every message a result publishes.
    fn published(result: &jinn_slices::RouteResult) -> Vec<&'static str> {
        result.message_names.clone()
    }

    /// Puts the active session on a real model.
    fn set_model(&self, id: &str) {
        self.state
            .borrow_mut()
            .active_session_mut()
            .profile_mut()
            .model = ModelSelection::Single(id.to_owned());
    }

    /// The scope the frontend is in.
    fn scope(&self) -> String {
        let state = self.state.borrow();
        format!("{:?}", state.frontend.scope())
    }
}

/// Types `text` into the name popup through its registered input hook.
fn type_name(wired: &Wired, text: &str) {
    let hook = wired
        .routes
        .input_hook(&profile_name_scope())
        .expect("the name popup registers an input hook");
    for ch in text.chars() {
        hook(&EditIntent::InsertChar(ch)).expect("the name hook consumes the edit");
    }
}

// ── Opening ─────────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn opening_the_picker_lists_every_saved_profile() {
    // Given a document holding two profiles.
    let wired = Wired::new(&format!("{REVIEW}{}", REVIEW.replace("review", "plain"))).await;

    // When the picker is opened.
    wired.open();

    // Then its rows name both, in file order.
    assert_eq!(wired.visible_names(), vec!["review", "plain"]);
}

#[rstest::rstest]
#[tokio::test]
async fn opening_with_no_profiles_lists_nothing() {
    // Given a document holding no profiles.
    let wired = Wired::new("").await;

    // When the picker is opened.
    wired.open();

    // Then the picker has no rows.
    assert_eq!(wired.visible_names().len(), 0);
}

// ── Loading ─────────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_publishes_the_model_and_template_switches() {
    // Given an open picker over one profile.
    let wired = Wired::new(REVIEW).await;
    wired.open();

    // When the profile is loaded.
    let result = wired.fire_picker("load-highlighted-profile");

    // Then the model and template switches are published, by name.
    let published = Wired::published(&result);
    assert!(published.contains(&"ProviderSwitch"), "{published:?}");
    assert!(published.contains(&"SetSystemTemplate"), "{published:?}");
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_applies_its_persona_and_filters_to_the_session() {
    // Given an open picker over one profile, on a session with none of it.
    let wired = Wired::new(REVIEW).await;
    wired.open();

    // When the profile is loaded.
    wired.fire_picker("load-highlighted-profile");

    // Then the session carries the profile's persona and tool filter.
    let state = wired.state.borrow();
    let session = state.active_session();
    assert_eq!(session.profile().persona_name, "tutor");
    let filter = session
        .tool_filter()
        .expect("the profile carries a tool filter");
    assert_eq!(filter.names.iter().collect::<Vec<_>>(), vec!["bash"]);
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_closes_the_picker() {
    // Given an open picker over one profile.
    let wired = Wired::new(REVIEW).await;
    wired.open();

    // When the profile is loaded and its signal applied.
    let signal = wired.fire_picker("load-highlighted-profile").scope_signal;
    if let Some(signal) = signal {
        wired.apply_signal(signal);
    }

    // Then the picker's scope is no longer focused.
    assert!(!wired.scope().contains("profile"));
}

#[rstest::rstest]
#[tokio::test]
async fn loading_leaves_a_setting_the_profile_does_not_carry() {
    // Given a profile carrying no endpoint, on a session with one.
    let wired = Wired::new(
        r#"
[[profile.entry]]
name = "bare"
model = { single = "openrouter/a/dear" }
persona_name = "tutor"
system_template = "behavioral"
"#,
    )
    .await;
    wired.set_model("openrouter/a/dear");
    wired
        .state
        .borrow_mut()
        .active_session_mut()
        .set_endpoint_override(Some("openrouter".to_owned()));
    wired.open();

    // When the profile is loaded.
    wired.fire_picker("load-highlighted-profile");

    // Then the session keeps its own endpoint route.
    let state = wired.state.borrow();
    assert_eq!(
        state.active_session().endpoint_override(),
        Some("openrouter")
    );
}

#[rstest::rstest]
#[tokio::test]
async fn loading_a_profile_with_no_mcp_set_leaves_the_sessions_servers_enabled() {
    // Given a profile carrying no MCP servers, on a session with one enabled.
    let wired = Wired::new(
        r#"
[[profile.entry]]
name = "bare"
model = { single = "openrouter/a/dear" }
persona_name = "tutor"
system_template = "behavioral"
"#,
    )
    .await;
    wired
        .state
        .borrow_mut()
        .active_session_mut()
        .enable_mcp_server("github");
    wired.open();

    // When the profile is loaded.
    let result = wired.fire_picker("load-highlighted-profile");

    // Then the session still has it enabled, and no MCP change is published.
    let state = wired.state.borrow();
    assert!(
        state
            .active_session()
            .enabled_mcp_servers()
            .contains("github")
    );
    assert!(!Wired::published(&result).contains(&"McpEnablementChanged"));
}

// ── Saving ──────────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn saving_writes_the_session_as_a_named_profile() {
    // Given an open picker, on a configured session with no saved profiles.
    let wired = Wired::new("").await;
    wired.set_model("openrouter/a/dear");
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "review");

    // When the name is confirmed.
    let signal = wired.fire_name("profile-name-confirm").scope_signal;
    if let Some(signal) = signal {
        wired.apply_signal(signal);
    }

    // Then the document holds one profile with the session's settings.
    let saved = wired.saved();
    let [entry] = saved.as_slice() else {
        panic!("one profile was saved, found {}", saved.len());
    };
    assert_eq!(entry.name, "review");
    assert_eq!(
        entry.model,
        Some(ModelSelection::Single("openrouter/a/dear".to_owned()))
    );
    assert_eq!(entry.reasoning_effort, None);
}

#[rstest::rstest]
#[tokio::test]
async fn saving_over_an_existing_name_replaces_that_entry() {
    // Given a document already holding a profile called "review".
    let wired = Wired::new(REVIEW).await;
    wired.set_model("openrouter/a/new");
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "review");

    // When the name is confirmed.
    wired.fire_name("profile-name-confirm");

    // Then the list holds one entry of that name, with the new model.
    let saved = wired.saved();
    let [entry] = saved.as_slice() else {
        panic!("one profile was saved, found {}", saved.len());
    };
    assert_eq!(
        entry.model,
        Some(ModelSelection::Single("openrouter/a/new".to_owned()))
    );
}

#[rstest::rstest]
#[tokio::test]
async fn a_blank_name_writes_nothing() {
    // Given the name popup with only whitespace typed.
    let wired = Wired::new("").await;
    wired.set_model("openrouter/a/dear");
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "   ");

    // When the name is confirmed.
    let result = wired.fire_name("profile-name-confirm");

    // Then nothing is written and the popup stays open.
    assert_eq!(wired.saved().len(), 0);
    assert!(result.scope_signal.is_none());
}

#[rstest::rstest]
#[tokio::test]
async fn a_session_with_no_model_is_refused_with_a_status_line() {
    // Given a session still on the no-provider placeholder.
    let wired = Wired::new("").await;
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "review");

    // When the name is confirmed.
    let result = wired.fire_name("profile-name-confirm");

    // Then nothing is written, the popup stays open, and the status line says why.
    assert_eq!(wired.saved().len(), 0);
    assert!(result.scope_signal.is_none());
    assert!(wired.status().contains("no model"));
}

#[rstest::rstest]
#[tokio::test]
async fn the_no_model_refusal_is_shown_as_soon_as_the_popup_opens() {
    // Given a session still on the no-provider placeholder.
    let wired = Wired::new("").await;
    wired.open();

    // When the name popup is opened.
    wired.open_name_popup();

    // Then its status line says the session has no model.
    assert!(wired.status().contains("no model"));
}

#[rstest::rstest]
#[tokio::test]
async fn cancelling_the_name_popup_writes_nothing() {
    // Given the name popup with a name typed.
    let wired = Wired::new("").await;
    wired.set_model("openrouter/a/dear");
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "review");

    // When the popup is cancelled.
    wired.fire_name("profile-name-cancel");

    // Then nothing is written.
    assert_eq!(wired.saved().len(), 0);
}

// ── Deleting ────────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn deleting_removes_exactly_the_highlighted_profile() {
    // Given an open picker over three profiles.
    let wired = Wired::new(&format!(
        "{REVIEW}{}{}",
        REVIEW.replace("review", "plain"),
        REVIEW.replace("review", "quick")
    ))
    .await;
    wired.open();

    // When the second is highlighted and deleted.
    wired.fire_picker("move-profile-picker-down");
    wired.fire_picker("delete-highlighted-profile");

    // Then the list lacks "plain" and keeps the other two.
    let names = wired
        .saved()
        .into_iter()
        .map(|entry| entry.name)
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["review", "quick"]);
}

#[rstest::rstest]
#[tokio::test]
async fn deleting_keeps_the_picker_open() {
    // Given an open picker over one profile.
    let wired = Wired::new(REVIEW).await;
    wired.open();

    // When it is deleted.
    wired.fire_picker("delete-highlighted-profile");

    // Then the picker's scope is still focused and lists nothing.
    assert!(wired.scope().contains("profile"));
    assert_eq!(wired.visible_names().len(), 0);
}

// ── Document preservation ───────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn a_save_leaves_comments_and_other_sections_untouched() {
    // Given a document with a comment and another section.
    let wired = Wired::new("# my comment\n[theme]\nname = \"dark\"\n").await;
    wired.set_model("openrouter/a/dear");
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "review");

    // When the name is confirmed.
    wired.fire_name("profile-name-confirm");

    // Then the comment and the other section survive, word for word.
    let text = wired.config.document_text();
    assert!(text.contains("# my comment"), "{text}");
    assert!(text.contains("[theme]\nname = \"dark\""), "{text}");
}

#[rstest::rstest]
#[tokio::test]
async fn a_malformed_profile_list_refuses_a_save() {
    // Given a document whose profile list cannot be parsed.
    let wired = Wired::new("[[profile.entry]]\nname = 7\n").await;
    wired.set_model("openrouter/a/dear");
    wired.open();
    wired.open_name_popup();
    type_name(&wired, "review");

    // When the name is confirmed.
    wired.fire_name("profile-name-confirm");

    // Then the document is byte-identical to what it was.
    assert_eq!(
        wired.config.document_text(),
        "[[profile.entry]]\nname = 7\n"
    );
}

// ── Wiring ──────────────────────────────────────────────────────────────

#[rstest::rstest]
#[tokio::test]
async fn every_key_the_footer_advertises_is_bound() {
    // Given the slice's real route table.
    let wired = Wired::new("").await;

    // When the footer's keys are compared with the rows the picker binds.
    let bound = wired
        .routes
        .rows()
        .into_iter()
        .filter(|row| row.scope == profile_picker_scope())
        .map(|row| row.key)
        .collect::<Vec<_>>();

    // Then every advertised key is bound.
    for (key, _) in crate::picker_routes::PROFILE_PICKER_BINDINGS {
        assert!(
            bound.contains(key),
            "the footer advertises {key}, which is not bound"
        );
    }
}

#[rstest::rstest]
#[tokio::test]
async fn the_project_picker_keeps_the_lowercase_key() {
    // Given the profile slice's route rows.
    let wired = Wired::new("").await;

    // When the leader-s keys it binds are read.
    let keys = wired
        .routes
        .rows()
        .into_iter()
        .map(|row| row.key)
        .collect::<Vec<_>>();

    // Then it binds the uppercase key and not the lowercase one.
    assert!(keys.contains(&"<leader>sP"));
    assert!(!keys.contains(&"<leader>sp"));
}

#[rstest::rstest]
#[tokio::test]
async fn the_picker_registers_a_scope_enter_hook() {
    // Given the slice activated the way composition activates it.
    let wired = Wired::new("").await;

    // When the registered scope-enter hooks are read.
    let hook = wired.routes.scope_enter_hook(&profile_picker_scope());

    // Then the picker has one.
    assert!(hook.is_some());
}
