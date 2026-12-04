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
    SetSystemTemplate, SystemTemplate, SystemTemplatePickerState, SystemTemplates,
    system_template_picker_scope, system_template_picker_slot, system_templates_slot,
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
    let wired = Wired::new(vec![("_behavioral", false), ("_freehand", true)]).await;

    // When the picker opens.
    wired.open();

    // Then every template is a row.
    assert_eq!(wired.visible_names(), vec!["_behavioral", "_freehand"]);
}

#[rstest::rstest]
#[tokio::test]
async fn typing_in_the_filter_narrows_the_rows() {
    // Given an open picker over two templates.
    let wired = Wired::new(vec![("_behavioral", false), ("_freehand", true)]).await;
    wired.open();

    // When the filter reads "free".
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('f'));
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('r'));
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('e'));
    wired.edit(&jinn_slices::route::EditIntent::InsertChar('e'));

    // Then only the matching template shows.
    assert_eq!(wired.visible_names(), vec!["_freehand"]);
}

#[rstest::rstest]
#[tokio::test]
async fn confirming_publishes_the_selection_for_the_active_session() {
    // Given an open picker with `_freehand` highlighted.
    let wired = Wired::new(vec![("_behavioral", false), ("_freehand", true)]).await;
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
    assert_eq!(published.name, "_freehand");
    assert_eq!(
        wired
            .state
            .borrow()
            .active_session()
            .profile()
            .system_template,
        "_behavioral",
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

#[rstest::rstest]
#[tokio::test]
async fn the_leader_key_is_bound_from_normal_scope() {
    // Given the activated routes.
    let wired = Wired::new(vec![("_behavioral", false)]).await;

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
