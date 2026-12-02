//! OpenRouter endpoint loading — target resolution, fetch, and entry
//! building.
//!
//! The fetch has no fake seam — `list_endpoints_default_client`
//! is a direct HTTP call — so the entry-building functions are pure and
//! the fetch stays behind the actor's cache.

use jinn_core_types::ModelSelection;
use jinn_provider_selection_msg::endpoint::EndpointEntry;

use jinn_kernel::Services;
use jinn_provider_config as infra;

/// The credentials + model id needed to query OpenRouter's `/endpoints`.
///
/// Returned by [`resolve_openrouter_target`] only when the active session's
/// model is `Single` and its configured backend resolves to OpenRouter.
pub(crate) struct OpenRouterTarget {
    model_id: String,
    base_url: String,
    api_key: String,
}

impl OpenRouterTarget {
    /// The resolved model id — used as the per-model endpoint cache key.
    pub(crate) fn model_id(&self) -> &str {
        &self.model_id
    }
}

/// Resolves whether the active session's model is served via OpenRouter.
///
/// Returns `Some(target)` only when the model selection is `Single` and the
/// resolved provider's backend parses to `Backend::OpenRouter`. Otherwise
/// returns `None` — the picker then renders a single "not served via
/// OpenRouter" explanatory row.
///
/// This is the backend gate: it runs in the actor (which owns `Services`)
/// rather than the validator, because the `IntentHandler` cannot reach the
/// provider registry.
pub(crate) fn resolve_openrouter_target(
    services: &Services,
    model: &ModelSelection,
) -> Option<OpenRouterTarget> {
    let ModelSelection::Single(provider_id) = model else {
        return None;
    };
    let registry = services.provider_registry.read();
    let resolved = registry.get(&infra::ProviderId::new(provider_id.clone()))?;
    if resolved.backend.parse::<jinn_provider::Backend>().ok()?
        != jinn_provider::Backend::OpenRouter
    {
        return None;
    }
    let api_key = if resolved.requires_key {
        let env_var = resolved.api_key_env.as_ref()?;
        services.api_keys.get(env_var)?
    } else {
        String::new()
    };
    let base_url = resolved.base_url.clone().unwrap_or_else(|| {
        jinn_provider::ProviderConfig::openrouter()
            .default_base_url
            .to_owned()
    });
    Some(OpenRouterTarget {
        model_id: resolved.model.clone(),
        base_url,
        api_key,
    })
}

/// Fetches the OpenRouter endpoints for `target` from the network.
///
/// Returns `Ok(endpoints)` on success or `Err(())` on any failure (network,
/// HTTP, parse). The caller decides what to render from the outcome.
pub(crate) async fn fetch_endpoints(
    target: &OpenRouterTarget,
) -> Result<Vec<jinn_provider::EndpointInfo>, ()> {
    jinn_provider::list_endpoints_default_client(
        &target.base_url,
        &target.model_id,
        &target.api_key,
        &[],
    )
    .await
    .map_err(|_e| ())
}

/// The two routing facts every endpoint row is marked from.
///
/// `pinned_tag` is the model's `[[endpoint_defaults]]` row in
/// `providers.toml`; `session_tag` is the active session's own override. The
/// session's *effective* route is the override when it carries one, else the
/// pin — exactly what dispatch resolves — so the row marked as the session's
/// route is the one its next request goes through, whether the session chose
/// it or inherited it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RouteMarkers<'a> {
    pub pinned_tag: Option<&'a str>,
    pub session_tag: Option<&'a str>,
}

/// The owned form of [`RouteMarkers`], for a caller that must hold the two
/// tags across an `.await` — the provider actor snapshots them under a read
/// lock and releases it before the network fetch.
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnedRouteMarkers {
    pub pinned_tag: Option<String>,
    pub session_tag: Option<String>,
}

impl OwnedRouteMarkers {
    /// Snapshot the two tags as owned strings.
    #[must_use]
    pub fn new(pinned_tag: Option<String>, session_tag: Option<String>) -> Self {
        Self {
            pinned_tag,
            session_tag,
        }
    }

    /// The borrowing view the builders take.
    #[must_use]
    pub fn as_ref(&self) -> RouteMarkers<'_> {
        RouteMarkers {
            pinned_tag: self.pinned_tag.as_deref(),
            session_tag: self.session_tag.as_deref(),
        }
    }

    /// Whether the model carries no pin — the sentinel's pin marker.
    #[must_use]
    pub fn is_unpinned(&self) -> bool {
        self.pinned_tag.is_none()
    }

    /// The tag the session's next request is routed through, borrowed.
    #[must_use]
    pub fn effective_tag(&self) -> Option<&str> {
        self.session_tag.as_deref().or(self.pinned_tag.as_deref())
    }
}

impl<'a> RouteMarkers<'a> {
    /// The tag the session's next request is routed through: the override
    /// when the session carries one, else the pin — the same precedence
    /// `resolve_endpoint_tag` applies on dispatch, read here without the
    /// owned copy that function takes.
    #[must_use]
    pub fn effective_tag(&self) -> Option<&'a str> {
        self.session_tag.or(self.pinned_tag)
    }

    /// Whether the row for `tag` is the model's pin.
    #[must_use]
    pub fn pins(&self, tag: &str) -> bool {
        self.pinned_tag == Some(tag)
    }

    /// Whether the real upstream row for `tag` is the session's route.
    ///
    /// Only for upstream rows: an untagged upstream and the auto-route
    /// sentinel both carry an empty tag, so the sentinel decides its own
    /// marker through [`RouteMarkers::routes_auto`].
    #[must_use]
    pub fn routes(&self, tag: &str) -> bool {
        self.effective_tag() == Some(tag)
    }

    /// Whether the auto-route sentinel is the session's route: it is when
    /// the session carries neither an override nor a pin, so the next
    /// request goes wherever OpenRouter picks.
    #[must_use]
    pub fn routes_auto(&self) -> bool {
        self.effective_tag().is_none()
    }
}

/// Builds the picker entries from a list of upstream endpoints.
///
/// Always prepends the "Default (auto-route)" sentinel; real endpoints are
/// mapped one-to-one. Each row is marked with the model's pin and the
/// session's effective route independently, so one row can carry both.
///
/// This is pure: same inputs always produce the same entries, so both the
/// fresh-fetch path and the cache-hit path reuse it.
pub(crate) fn build_endpoint_entries(
    endpoints: &[jinn_provider::EndpointInfo],
    theme: &jinn_theme::Theme,
    markers: RouteMarkers<'_>,
) -> Vec<EndpointEntry> {
    let mut entries = Vec::with_capacity(endpoints.len() + 1);
    entries.push(sentinel(theme, markers));
    entries.extend(
        endpoints
            .iter()
            .map(|ep| endpoint_entry(ep, theme, markers)),
    );
    entries
}

/// Builds the single-row list shown when the active model is not served via
/// OpenRouter (or is an alloy). The row is an inert explanatory placeholder;
/// its empty `tag` means confirming it clears any pin.
pub(crate) fn unavailable_endpoint_entries(
    theme: &jinn_theme::Theme,
    markers: RouteMarkers<'_>,
) -> Vec<EndpointEntry> {
    vec![sentinel(theme, markers)]
}

/// The "Default (auto-route)" sentinel, marked from the same two facts as
/// every real row: pinned when the model has no pin, the session's route
/// when the session carries neither an override nor a pin.
fn sentinel(theme: &jinn_theme::Theme, markers: RouteMarkers<'_>) -> EndpointEntry {
    EndpointEntry::auto_route(
        markers.pinned_tag.is_none(),
        markers.routes_auto(),
        theme.clone(),
    )
}

/// One real upstream row, carrying its metadata and the two marker facts.
fn endpoint_entry(
    ep: &jinn_provider::EndpointInfo,
    theme: &jinn_theme::Theme,
    markers: RouteMarkers<'_>,
) -> EndpointEntry {
    EndpointEntry {
        tag: ep.tag.clone(),
        provider_name: ep.provider_name.clone(),
        uptime_30m: ep.uptime_30m,
        prompt_price: ep.prompt_price.clone(),
        completion_price: ep.completion_price.clone(),
        quantization: ep.quantization.clone(),
        max_completion_tokens: ep.max_completion_tokens,
        is_pinned: markers.pins(&ep.tag),
        is_session_route: markers.routes(&ep.tag),
        theme: theme.clone(),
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
    use jinn_theme::default_theme;

    /// One upstream with a tag and name; metadata is irrelevant to marking.
    fn upstream(tag: &str, provider_name: &str) -> jinn_provider::EndpointInfo {
        jinn_provider::EndpointInfo {
            tag: tag.to_owned(),
            provider_name: provider_name.to_owned(),
            uptime_30m: None,
            prompt_price: None,
            completion_price: None,
            quantization: None,
            max_completion_tokens: None,
            input_cache_read: None,
            uptime_1d: None,
            latency_p50_ms: None,
            throughput_p50: None,
            overrides: Vec::new(),
        }
    }

    /// Two upstreams so a pin and a route can land on different rows.
    fn upstreams() -> Vec<jinn_provider::EndpointInfo> {
        vec![
            upstream("azure", "Azure"),
            upstream("anthropic", "Anthropic"),
        ]
    }

    /// The built row for `tag`.
    fn row_for<'e>(entries: &'e [EndpointEntry], tag: &str) -> &'e EndpointEntry {
        entries
            .iter()
            .find(|e| e.tag == tag)
            .unwrap_or_else(|| panic!("an entry for {tag}"))
    }

    #[rstest::rstest]
    #[test]
    fn a_session_with_no_override_inherits_the_pin_as_its_route() {
        // Given a pin on anthropic and a session carrying no override.
        let markers = RouteMarkers {
            pinned_tag: Some("anthropic"),
            session_tag: None,
        };

        // When building entries.
        let entries = build_endpoint_entries(&upstreams(), &default_theme(), markers);

        // Then the pinned row carries both markers, and the sentinel neither.
        let anthropic = row_for(&entries, "anthropic");
        assert!(anthropic.is_pinned);
        assert!(anthropic.is_session_route);
        assert!(!entries[0].is_pinned);
        assert!(!entries[0].is_session_route);
    }

    #[rstest::rstest]
    #[test]
    fn an_override_on_another_upstream_moves_the_session_marker_off_the_pin() {
        // Given a pin on anthropic and a session override on azure.
        let markers = RouteMarkers {
            pinned_tag: Some("anthropic"),
            session_tag: Some("azure"),
        };

        // When building entries.
        let entries = build_endpoint_entries(&upstreams(), &default_theme(), markers);

        // Then each upstream carries exactly one of the two markers.
        let anthropic = row_for(&entries, "anthropic");
        let azure = row_for(&entries, "azure");
        assert!(anthropic.is_pinned && !anthropic.is_session_route);
        assert!(azure.is_session_route && !azure.is_pinned);
    }

    #[rstest::rstest]
    #[test]
    fn a_session_with_neither_a_pin_nor_an_override_routes_through_the_sentinel() {
        // Given no pin and no override.
        let markers = RouteMarkers::default();

        // When building entries.
        let entries = build_endpoint_entries(&upstreams(), &default_theme(), markers);

        // Then the sentinel carries both markers — the pin is auto-route
        // and so is the session's route — and no real row is marked.
        assert!(entries[0].is_session_route);
        assert!(entries[0].is_pinned);
        assert!(
            entries[1..]
                .iter()
                .all(|e| !e.is_pinned && !e.is_session_route)
        );
    }

    #[rstest::rstest]
    #[test]
    fn an_override_matching_the_pin_marks_that_row_with_both() {
        // Given a pin and an override naming the same upstream.
        let markers = RouteMarkers {
            pinned_tag: Some("azure"),
            session_tag: Some("azure"),
        };

        // When building entries.
        let entries = build_endpoint_entries(&upstreams(), &default_theme(), markers);

        // Then that row shows both markers at once, and nothing else is marked.
        let azure = row_for(&entries, "azure");
        assert!(azure.is_pinned && azure.is_session_route);
        assert!(!row_for(&entries, "anthropic").is_pinned);
        assert!(!row_for(&entries, "anthropic").is_session_route);
        assert!(!entries[0].is_pinned && !entries[0].is_session_route);
    }

    #[rstest::rstest]
    #[test]
    fn the_sentinel_is_marked_pinned_when_the_model_has_no_pin() {
        // Given no pin, but a session override on azure.
        let markers = RouteMarkers {
            pinned_tag: None,
            session_tag: Some("azure"),
        };

        // When building entries.
        let entries = build_endpoint_entries(&upstreams(), &default_theme(), markers);

        // Then the sentinel alone carries the pin marker.
        assert!(entries[0].is_pinned);
        assert!(entries[1..].iter().all(|e| !e.is_pinned));
    }

    #[rstest::rstest]
    #[test]
    fn the_effective_route_agrees_with_the_dispatch_resolver() {
        // Given every pairing of a pin and an override.
        for pinned in [None, Some("anthropic")] {
            for session in [None, Some("azure")] {
                let markers = RouteMarkers {
                    pinned_tag: pinned,
                    session_tag: session,
                };

                // When reading the marker rule's effective route.
                // Then it is the tag dispatch resolves for the same inputs.
                assert_eq!(
                    markers.effective_tag(),
                    jinn_provider_selection_msg::resolve_endpoint_tag(
                        session,
                        pinned.map(str::to_owned)
                    )
                    .as_deref()
                );
            }
        }
    }

    #[rstest::rstest]
    #[test]
    fn unavailable_entries_carry_the_sentinel_with_its_markers() {
        // Given a pin and no override, on a model with no OpenRouter routing.
        let markers = RouteMarkers {
            pinned_tag: Some("anthropic"),
            session_tag: None,
        };

        // When building the placeholder list.
        let entries = unavailable_endpoint_entries(&default_theme(), markers);

        // Then it is the one sentinel, not pinned and not the route — the pin
        // names an upstream the list cannot show.
        let [sentinel] = entries.as_slice() else {
            panic!("expected exactly one sentinel, got {}", entries.len());
        };
        assert_eq!(sentinel.tag, "", "the sentinel carries no routing tag");
        assert!(!sentinel.is_pinned);
        assert!(!sentinel.is_session_route);
    }
}
