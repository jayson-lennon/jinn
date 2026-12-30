//! A one-shot reader for the catalog fetch actor's endpoints answer.
//!
//! [`EndpointReply::spawn`] subscribes a tap to `OpenRouterEndpointsFetched`
//! before the caller asks, so the reply cannot race the subscription. The
//! tap holds a `oneshot` it fires once — on the event naming the asked
//! model — and the caller awaits that future. The event broadcasts, so
//! the tap sits beside the market's and the endpoint picker's readers
//! without competing for a routed command.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use jinn_provider_selection_msg::OpenRouterEndpointsFetched;
use jinn_slices::bus::BusService;
use trouper::actor::ActorPath;
use trouper::actor::MsgHandler;
use trouper::actor::ServiceActor;

/// A reply future for one `FetchOpenRouterEndpoints` ask.
pub struct EndpointReply {
    receiver: std::pin::Pin<Box<tokio::sync::oneshot::Receiver<OpenRouterEndpointsFetched>>>,
}

impl EndpointReply {
    /// Subscribes the tap for `model`'s answer and returns the future
    /// that resolves when the catalog fetch actor publishes it.
    pub fn spawn(bus: &BusService, model: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let wanted: Arc<str> = Arc::from(model);
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        trouper::builder::spawn_service_builder::<EndpointTap>(&bus.system_ref().clone())
            .at(ActorPath::new(format!("remote.endpoint-reply.{seq}")))
            .init_with(move || {
                let state = EndpointTap {
                    wanted: Arc::clone(&wanted),
                    sender: Arc::new(tokio::sync::Mutex::new(Some(sender))),
                    _msg: PhantomData,
                };
                Box::pin(async move { Ok(state) })
            })
            .handles::<OpenRouterEndpointsFetched>()
            .mailbox(16, trouper::inbox::OverloadPolicy::Block)
            .start();
        Self {
            receiver: Box::pin(receiver),
        }
    }
}

impl std::future::Future for EndpointReply {
    type Output = Result<OpenRouterEndpointsFetched, tokio::sync::oneshot::error::RecvError>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        self.receiver.as_mut().poll(cx)
    }
}

/// The tap: one endpoint, one event, then it idles.
struct EndpointTap {
    wanted: Arc<str>,
    sender:
        Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<OpenRouterEndpointsFetched>>>>,
    _msg: PhantomData<fn() -> OpenRouterEndpointsFetched>,
}

impl ServiceActor for EndpointTap {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "ServiceActor::init is async by trait contract"
    )]
    async fn init(
        _args: &trouper::json::Json,
    ) -> Result<Self, error_stack::Report<trouper::registry::RegistryError>> {
        // Never called: spawned via `spawn_service_builder` + `init_with`.
        Err(error_stack::IntoReport::into_report(
            trouper::registry::RegistryError::InvalidSpec,
        ))
    }
}

impl MsgHandler<OpenRouterEndpointsFetched> for EndpointTap {
    async fn handle(
        &mut self,
        msg: &OpenRouterEndpointsFetched,
        _ctx: &mut trouper::context::MsgCtx<'_>,
    ) {
        // The ask names the model the way the registry spells it; the
        // event names the id the catalog actor resolved to. Either
        // spelling is the one this tap waits on.
        let matches =
            *self.wanted == msg.model_id || msg.model_id == format!("openrouter/{}", self.wanted);
        if !matches {
            return;
        }
        let mut slot = self.sender.lock().await;
        if let Some(sender) = slot.take() {
            let _ = sender.send(msg.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EndpointReply;
    use jinn_provider::EndpointInfo;
    use jinn_provider_selection_msg::OpenRouterEndpointsFetched;
    use jinn_testutil::bus_harness::TestHarness;

    #[expect(
        clippy::expect_used,
        reason = "a fixture that fails to build is a test bug"
    )]
    fn endpoint(tag: &str) -> EndpointInfo {
        serde_json::from_value(serde_json::json!({
            "tag": tag,
            "provider_name": "Up",
            "prompt_price": "0.1",
            "completion_price": "0.2"
        }))
        .expect("endpoint parses")
    }

    #[rstest::rstest]
    #[tokio::test]
    #[expect(
        clippy::expect_used,
        reason = "a fixture that fails to build is a test bug"
    )]
    async fn the_reply_resolves_on_the_event_naming_the_asked_model() {
        // Given a reply waiting on a trouper-backed bus for `openrouter/a/b`.
        let harness = TestHarness::new().await;
        let reply = EndpointReply::spawn(&harness.bus().clone(), "openrouter/a/b");

        // When the catalog fetch actor's event names that model.
        harness
            .bus()
            .publish(OpenRouterEndpointsFetched {
                model_id: "openrouter/a/b".to_owned(),
                result: Ok(vec![endpoint("up")]),
            })
            .await;

        // Then the reply resolves with that event's payload.
        let fetched = tokio::time::timeout(std::time::Duration::from_secs(5), reply)
            .await
            .expect("the event lands")
            .expect("the tap is alive");
        let endpoints = fetched.result.expect("ok");
        assert_eq!(
            endpoints.first().map(|endpoint| endpoint.tag.as_str()),
            Some("up")
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_reply_ignores_an_event_for_another_model() {
        // Given a reply waiting on `openrouter/a/b`.
        let harness = TestHarness::new().await;
        let reply = EndpointReply::spawn(&harness.bus().clone(), "openrouter/a/b");

        // When an event names a different model.
        harness
            .bus()
            .publish(OpenRouterEndpointsFetched {
                model_id: "openrouter/x/y".to_owned(),
                result: Ok(vec![endpoint("other")]),
            })
            .await;

        // Then the reply does not resolve — the tap is still waiting.
        let settled = tokio::time::timeout(std::time::Duration::from_millis(300), reply).await;
        assert!(
            settled.is_err(),
            "a different model's event is not the reply"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    #[expect(
        clippy::expect_used,
        reason = "a fixture that fails to build is a test bug"
    )]
    async fn the_reply_accepts_the_registry_spelling_of_the_asked_model() {
        // Given a reply asked with the registry's spelling (`a/b`).
        let harness = TestHarness::new().await;
        let reply = EndpointReply::spawn(&harness.bus().clone(), "a/b");

        // When the event names the catalog actor's full id.
        harness
            .bus()
            .publish(OpenRouterEndpointsFetched {
                model_id: "openrouter/a/b".to_owned(),
                result: Ok(vec![endpoint("up")]),
            })
            .await;

        // Then the reply resolves.
        let fetched = tokio::time::timeout(std::time::Duration::from_secs(5), reply)
            .await
            .expect("the event lands")
            .expect("the tap is alive");
        let endpoints = fetched.result.expect("ok");
        assert_eq!(
            endpoints.first().map(|endpoint| endpoint.tag.as_str()),
            Some("up")
        );
    }
}
