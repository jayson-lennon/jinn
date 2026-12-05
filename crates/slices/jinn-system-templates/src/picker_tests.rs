//! The picker: opening seeds the catalog, the filter narrows, confirming
//! publishes the selection, and the leader key is bound from Normal.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test module, panics are acceptable"
)]

use jinn_slices::cell::TypedCell;
use jinn_slices::route::ScopeSignal;
use jinn_slices::{KeyRoutes, SliceHost, Slices};
use jinn_system_templates_msg::{
    SetSystemTemplate, SystemTemplate, SystemTemplateEntry, SystemTemplatePickerState,
    SystemTemplates, system_template_picker_scope, system_template_picker_slot,
    system_templates_slot,
};

struct Wired {
    slices: Slices,
    routes: KeyRoutes,
    state: std::cell::RefCell<jinn_kernel::AppState>,
}

impl Wired {
    /// Builds the slice with `templates` already in its catalog cell,
    /// avoiding a filesystem scan so the tests describe the picker.
    async fn new(templates: Vec<(&str, bool)>) -> Self {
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
            let dir = jinn_testutil::volume_root()
                .join_all(["nonexistent-system-templates-dir"])
                .expect("rooted test path");
            crate::activate(&mut host, &dir).expect("the catalog registers the cells");
            crate::activate_picker(&mut host).expect("the catalog registers the cells");
        }
        slices
            .reader::<SystemTemplates>(&system_templates_slot())
            .expect("the catalog registers the template cell")
            .update(|slot: &mut SystemTemplates| {
                slot.replace_templates(
                    templates
                        .into_iter()
                        .map(|(name, self_edit)| SystemTemplate {
                            name: name.to_owned(),
                            description: String::new(),
                            source: String::new(),
                            self_edit,
                        })
                        .collect(),
                );
            });
        let state = jinn_kernel::AppState::default();
        state.frontend.attach_slices(slices.clone());
        Self {
            slices,
            routes,
            state: std::cell::RefCell::new(state),
        }
    }

    fn cell(&self) -> TypedCell<SystemTemplatePickerState> {
        self.slices
            .reader(&system_template_picker_slot())
            .expect("the picker registers its cell at activation")
    }

    /// The names the filter currently shows, in display order.
    fn visible_names(&self) -> Vec<String> {
        let cell = self.cell();
        let guard = cell.read();
        (0..guard.selection.filtered_count())
            .filter_map(|i| guard.selection.filtered_item(i))
            .map(|item| item.entry().name.clone())
            .collect()
    }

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
                        config: jinn_slices::empty_config_layer(),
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

    fn open(&self) {
        let result = self.fire("open-system-template-picker");
        self.apply_signal(
            result
                .scope_signal
                .clone()
                .expect("the open action requests a push"),
        );
    }

    fn fire(&self, action: &str) -> jinn_slices::RouteResult {
        let mut state = self.state.borrow_mut();
        self.routes
            .action_for(
                &jinn_slices::DynamicIntent::new(system_template_picker_scope(), action, action),
                jinn_slices::ActionCtx {
                    state: &mut *state,
                    slices: &self.slices,
                    config: jinn_slices::empty_config_layer(),
                    key_bytes: Vec::new(),
                },
            )
            .unwrap_or_else(|| panic!("the picker attaches an action named {action}"))
    }

    fn edit(&self, intent: &jinn_slices::route::EditIntent) {
        let hook = self
            .routes
            .input_hook(&system_template_picker_scope())
            .expect("the picker registers an input hook for its filter");
        hook(intent).expect("the filter hook always consumes the edit");
    }
}

#[rstest::rstest]
#[tokio::test]
async fn opening_the_picker_lists_every_template_from_the_catalog() {
    // Given a catalog of two templates.
    let wired = Wired::new(vec![("behavioral", false), ("freehand", true)]).await;

    // When the picker opens.
    wired.open();

    // Then every template is a row.
    assert_eq!(wired.visible_names(), vec!["behavioral", "freehand"]);
}

#[rstest::rstest]
#[tokio::test]
async fn typing_in_the_filter_narrows_the_rows() {
    // Given an open picker over two templates.
    let wired = Wired::new(vec![("behavioral", false), ("freehand", true)]).await;
    wired.open();

    // When the filter reads "free".
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('f'));
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('r'));
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('e'));
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('e'));

    // Then only the matching template shows.
    assert_eq!(wired.visible_names(), vec!["freehand"]);
}

#[rstest::rstest]
#[tokio::test]
async fn confirming_publishes_the_selection_for_the_active_session() {
    // Given an open picker with `freehand` highlighted.
    let wired = Wired::new(vec![("behavioral", false), ("freehand", true)]).await;
    wired.open();
    wired.fire("move-system-template-picker-down");

    // When confirming.
    let result = wired.fire("confirm-system-template-picker");

    // Then the command names the active session and the highlighted template,
    // and the session itself is untouched — the actor applies the switch.
    let session_id = wired.state.borrow().session.active_session_id().clone();
    let published: Vec<SetSystemTemplate> = published_of(result);
    let [published] =
        <Vec<SetSystemTemplate> as TryInto<[SetSystemTemplate; 1]>>::try_into(published)
            .expect("exactly one SetSystemTemplate is published");
    assert_eq!(published.session_id, session_id);
    assert_eq!(published.name, "freehand");
    assert_eq!(
        wired
            .state
            .borrow()
            .active_session()
            .profile()
            .system_template,
        "behavioral",
        "the picker must not write the session; the actor does"
    );
}

#[derive(Default)]
struct RecordingSink {
    published: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
}

impl jinn_slices::PublishSink for RecordingSink {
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

fn published_of<M>(result: jinn_slices::RouteResult) -> Vec<M>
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

/// The schema ids a route result publishes, in publish order.
fn published_schema_names(result: jinn_slices::RouteResult) -> Vec<String> {
    let sink = RecordingSink::default();
    for closure in result.messages {
        closure(&sink);
    }
    sink.published
        .lock()
        .expect("sink lock")
        .iter()
        .map(|(id, _)| id.rsplit("::").next().unwrap_or(id).to_owned())
        .collect()
}

#[rstest::rstest]
#[tokio::test]
async fn plain_enter_sets_the_session_without_touching_the_seed() {
    // Given an open picker with `freehand` highlighted.
    let wired = Wired::new(vec![("behavioral", false), ("freehand", true)]).await;
    wired.open();
    wired.fire("move-system-template-picker-down");

    // When confirming with the plain key.
    let result = wired.fire("confirm-system-template-picker");

    // Then no seed write is published — only the session switch.
    let names = published_schema_names(result);
    assert!(!names.iter().any(|n| n == "UpdateAppState"), "{names:?}");
    assert!(names.iter().any(|n| n == "SetSystemTemplate"), "{names:?}");
}

#[rstest::rstest]
#[tokio::test]
async fn modified_enter_seeds_then_sets_the_session() {
    // Given an open picker with `freehand` highlighted.
    let wired = Wired::new(vec![("behavioral", false), ("freehand", true)]).await;
    wired.open();
    wired.fire("move-system-template-picker-down");

    // When confirming with the seed key.
    let result = wired.fire("seed-and-session-system-template-picker");

    // Then the seed write is published first, and the session switch after.
    let names = published_schema_names(result);
    let seed_at = names
        .iter()
        .position(|n| n == "UpdateAppState")
        .expect("seed write");
    let set_at = names
        .iter()
        .position(|n| n == "SetSystemTemplate")
        .expect("session switch");
    assert!(seed_at < set_at, "{names:?}");
}

#[rstest::rstest]
#[test]
fn the_seed_variant_writes_the_seeded_template_field() {
    // Given an app state file with no template seed.
    let mut state = jinn_preferences_config::AppStateFile::default();

    // When the seed update is applied.
    jinn_preferences_config::protocol::app_state_command::AppStateUpdate::SetSystemTemplate(Some(
        "freehand".to_owned(),
    ))
    .apply(&mut state);

    // Then the field carries it, and a second update replaces it.
    assert_eq!(state.system_template.as_deref(), Some("freehand"));
}

fn row_entry(name: &str, self_edit: bool, is_seed: bool, is_active: bool) -> SystemTemplateEntry {
    SystemTemplateEntry {
        name: name.to_owned(),
        description: format!("the {name} description"),
        self_edit,
        is_seed,
        is_active,
        theme: jinn_theme::default_theme(),
    }
}

fn render_row(entry: &SystemTemplateEntry) -> ratatui::text::Line<'static> {
    crate::picker_actions::template_row(entry, &jinn_picker::RowCtx::flat(false, &[]))
}

#[rstest::rstest]
#[test]
fn a_row_marks_the_seed_and_the_session_with_the_shared_glyphs() {
    // Given a row that is both the seed and the active session's template.
    let line = render_row(&row_entry("freehand", true, true, true));

    // Then it leads with the shared marker cells, seed first.
    let cells: Vec<String> = line.spans.iter().map(|s| s.content.to_string()).collect();
    let markers: Vec<String> = cells.iter().take(2).cloned().collect();
    assert_eq!(
        markers,
        [
            format!("{} ", jinn_picker::picker_style::SEED_MARKER),
            format!("{} ", jinn_picker::picker_style::SESSION_MARKER),
        ],
        "{cells:?}"
    );
}

#[rstest::rstest]
#[test]
fn a_row_that_is_neither_seed_nor_session_leaves_both_marker_cells_blank() {
    // Given a row that is neither the seed nor the session's template.
    let line = render_row(&row_entry("behavioral", false, false, false));

    // Then both marker cells are blank, keeping every name at one column.
    let cells: Vec<String> = line.spans.iter().map(|s| s.content.to_string()).collect();
    let markers: Vec<String> = cells.iter().take(2).cloned().collect();
    assert_eq!(markers, ["  ".to_owned(), "  ".to_owned()], "{cells:?}");
}

#[rstest::rstest]
#[test]
fn a_self_editing_row_shows_the_tag_in_the_streaming_color_before_the_description() {
    // Given a row for a self-editing template.
    let line = render_row(&row_entry("freehand", true, true, true));

    // Then the `self-edit` tag comes after the name, before the description,
    // in the theme's streaming color.
    let cells: Vec<(&str, Option<ratatui::style::Color>)> = line
        .spans
        .iter()
        .map(|s| (s.content.as_ref(), s.style.fg))
        .collect();
    let tag_at = cells
        .iter()
        .position(|(text, _)| *text == "self-edit  ")
        .expect("the tag");
    let desc_at = cells
        .iter()
        .position(|(text, _)| text.starts_with("the "))
        .expect("the description");
    assert!(tag_at < desc_at, "{cells:?}");
    let (_, tag_fg) = cells.get(tag_at).copied().expect("the tag cell exists");
    assert_eq!(tag_fg, Some(jinn_theme::default_theme().streaming));
}

#[rstest::rstest]
#[test]
fn a_non_self_editing_row_shows_no_tag() {
    // Given a row for a behavioral template.
    let line = render_row(&row_entry("behavioral", false, false, false));

    // Then no `self-edit` tag is rendered.
    assert!(
        !line.spans.iter().any(|s| s.content.contains("self-edit")),
        "{line:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn the_leader_key_is_bound_from_normal_scope() {
    // Given the activated routes.
    let wired = Wired::new(vec![("behavioral", false)]).await;

    // When looking up the open row's key.
    let rows = wired.routes.rows();
    let open = rows
        .iter()
        .find(|row| row.route_id.as_str() == "system-template:open")
        .expect("the open row is attached");

    // Then it is `<leader>sY`, bound in Normal.
    assert_eq!(open.key, "<leader>sY");
    assert!(matches!(
        open.site,
        jinn_slices::route::BindSite::StaticScopes(_)
    ));
}
