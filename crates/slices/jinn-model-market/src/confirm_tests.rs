//! Tests for the detail-mode confirms: `<enter>` switches the session and
//! routes it, `<c-enter>` also seeds the model and the endpoint — the one
//! rule every picker follows, so a per-session choice from the market never
//! moves what new sessions start from.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test module, panics are acceptable"
)]

use jinn_model_market_msg::{
    MarketDataState, MarketDetail, MarketEndpointRow, MarketRow, MarketUiState,
};
use jinn_slices::route::ScopeSignal;
use jinn_slices::{KeyRoutes, SliceHost};

/// The slice wired exactly as composition wires it, in detail mode on one
/// model with one real endpoint beside the Default sentinel.
struct Wired {
    slices: jinn_slices::Slices,
    routes: KeyRoutes,
    state: jinn_kernel::AppState,
}

impl Wired {
    async fn new() -> Self {
        let slices = jinn_slices::Slices::new();
        jinn_cell_catalog::register_all_cells(&slices);
        let ui = slices
            .reader::<MarketUiState>(&jinn_model_market_msg::market_ui_slot())
            .expect("the catalog registers the market ui slot");
        let data = slices
            .reader::<MarketDataState>(&jinn_model_market_msg::market_data_slot())
            .expect("the catalog registers the market data slot");
        let routes = KeyRoutes::new();
        {
            let mut viewport = jinn_slices::view::Viewport::new();
            let overlay_views = jinn_slices::OverlayViews::new();
            let services = jinn_kernel::common::services::Services::new_fake().await;
            let mut host = SliceHost::new(
                &slices,
                &mut viewport,
                &overlay_views,
                &routes,
                &services.trouper_system,
            );
            crate::activate(&mut host);
        }
        let model = "openrouter/a/model";
        data.update(|d: &mut MarketDataState| {
            d.rows = vec![MarketRow {
                id: model.to_owned(),
                author: "a".to_owned(),
                slug: "model".to_owned(),
                variant: None,
                prompt_price: 1e-6,
                completion_price: 2e-6,
                cache_read_price: None,
                has_overrides: false,
                context_length: Some(128_000),
                eci: None,
                eci_ci: None,
                vals: None,
                is_free: false,
            }];
            d.detail = Some(MarketDetail {
                model_id: model.to_owned(),
                endpoints: vec![MarketEndpointRow {
                    tag: "azure/us-east".to_owned(),
                    provider_name: "Azure".to_owned(),
                    prompt_price: 1.2e-6,
                    completion_price: 4.5e-6,
                    cache_read_price: None,
                    latency_p50_ms: None,
                    throughput_p50: None,
                    uptime_1d: None,
                    quantization: None,
                    overrides: Vec::new(),
                }],
                pinned_endpoint: None,
            });
        });
        ui.update(|u: &mut MarketUiState| u.enter_detail(model.to_owned()));
        let state = jinn_kernel::AppState::default();
        state.frontend.attach_slices(slices.clone());
        Self {
            slices,
            routes,
            state,
        }
    }

    /// Returns the popup to table mode, as `<esc>` from detail mode does.
    fn leave_detail(&self) {
        self.slices
            .reader::<MarketUiState>(&jinn_model_market_msg::market_ui_slot())
            .expect("the ui slot")
            .update(|u: &mut MarketUiState| u.leave_detail());
    }

    /// Moves the detail highlight onto the one real endpoint (index 1; the
    /// Default sentinel is index 0).
    fn highlight_the_endpoint(&self) {
        self.slices
            .reader::<MarketUiState>(&jinn_model_market_msg::market_ui_slot())
            .expect("the ui slot")
            .update(|u: &mut MarketUiState| u.detail_selection = 1);
    }

    fn fire(&mut self, action: &str) -> jinn_slices::RouteResult {
        let slices = self.slices.clone();
        self.routes
            .action_for(
                &jinn_slices::DynamicIntent::new(
                    jinn_model_market_msg::market_ui_scope(),
                    action,
                    action,
                ),
                jinn_slices::ActionCtx {
                    state: &mut self.state,
                    slices: &slices,
                    config: jinn_slices::empty_config_layer(),
                    key_bytes: Vec::new(),
                },
            )
            .unwrap_or_else(|| panic!("the market attaches an action named {action}"))
    }
}

#[rstest::rstest]
#[tokio::test]
async fn enter_in_detail_mode_switches_the_session_and_routes_it_without_seeding() {
    // Given the market in detail mode with the highlight on an endpoint.
    let mut wired = Wired::new().await;
    wired.highlight_the_endpoint();

    // When pressing enter.
    let result = wired.fire("confirm-model-market");

    // Then the switch and the route travel out, and neither seed write does.
    let names = &result.message_names;
    assert!(
        names.iter().any(|n| n.ends_with("ProviderSwitch")),
        "{names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with("SetSessionEndpoint")),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.ends_with("UpdateAppState")),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.ends_with("SetEndpointDefault")),
        "{names:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn ctrl_enter_in_detail_mode_seeds_the_model_then_the_endpoint_then_routes() {
    // Given the market in detail mode with the highlight on an endpoint.
    let mut wired = Wired::new().await;
    wired.highlight_the_endpoint();

    // When pressing ctrl-enter.
    let result = wired.fire("confirm-model-market-seed");

    // Then both seeds land ahead of the route, in order.
    let names = &result.message_names;
    let position = |suffix: &str| {
        names
            .iter()
            .position(|n| n.ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix} must be published; got {names:?}"))
    };
    assert!(position("ProviderSwitch") < position("UpdateAppState"));
    assert!(position("UpdateAppState") < position("SetEndpointDefault"));
    assert!(position("SetEndpointDefault") < position("SetSessionEndpoint"));
}

#[rstest::rstest]
#[tokio::test]
async fn ctrl_enter_in_table_mode_switches_the_session_and_seeds_the_model() {
    // Given the market in table mode with a highlighted model.
    let mut wired = Wired::new().await;
    wired.leave_detail();

    // When pressing ctrl-enter.
    let names = &wired.fire("confirm-model-market-seed").message_names;

    // Then the switch is published and the model seed follows it, with no
    // endpoint seed — table mode names no endpoint row.
    let position = |suffix: &str| {
        names
            .iter()
            .position(|n| n.ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix} must be published; got {names:?}"))
    };
    assert!(position("ProviderSwitch") < position("UpdateAppState"));
}

#[rstest::rstest]
#[tokio::test]
async fn ctrl_enter_in_table_mode_publishes_no_endpoint_seed() {
    // Given the market in table mode with a highlighted model.
    let mut wired = Wired::new().await;
    wired.leave_detail();

    // When pressing ctrl-enter.
    let names = &wired.fire("confirm-model-market-seed").message_names;

    // Then no endpoint is seeded: the session follows the model's endpoint seed.
    assert!(
        !names.iter().any(|n| n.ends_with("SetEndpointDefault")),
        "{names:?}"
    );
}

#[rstest::rstest]
#[tokio::test]
async fn ctrl_enter_in_table_mode_closes_the_popup() {
    // Given the market in table mode with a highlighted model.
    let mut wired = Wired::new().await;
    wired.leave_detail();

    // When pressing ctrl-enter.
    let result = wired.fire("confirm-model-market-seed");

    // Then the popup closes, as every confirm does.
    assert!(result.scope_signal.is_some());
}

#[rstest::rstest]
#[tokio::test]
async fn either_confirm_in_detail_mode_closes_the_popup() {
    // Given the market in detail mode.
    let mut wired = Wired::new().await;

    // When pressing enter.
    let result = wired.fire("confirm-model-market");

    // Then the popup is asked to pop.
    assert_eq!(
        result.scope_signal,
        Some(ScopeSignal::PopIf(jinn_model_market_msg::market_ui_scope()))
    );
}
