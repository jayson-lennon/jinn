//! The OpenRouter Decisions client — the one decision wire jinn speaks.
//!
//! `POST {host}/api/alpha/decisions`, where `host` is derived from the chat
//! base URL's host rather than appended to it: the chat base ends in
//! `/api/v1/`, and the decisions endpoint sits beside it under `/api/alpha`,
//! so appending would ask `/api/v1/decisions` and get a 404. The same
//! `Authorization: Bearer` and attribution headers the chat path sends ride
//! on every request, read from [`ProviderConfig::openrouter`] so the values
//! are never re-spelled here.

use error_stack::{Report, ResultExt as _};
use reqwest::Client;

use crate::ProviderConfig;
use crate::decision::wire;
use crate::decision::{
    DecisionError, DecisionReply, DecisionRequest, DecisionService, DecisionServiceFactory,
};

/// The decisions endpoint's path on the OpenRouter host.
const DECISIONS_PATH: &str = "/api/alpha/decisions";

/// A decision service that calls OpenRouter's Decisions API.
pub struct OpenRouterDecisionService {
    /// HTTP client (shared, connection-pooled).
    client: Client,
    /// The decisions endpoint's full URL.
    url: String,
    /// The API key, sent as a bearer token.
    api_key: String,
    /// The attribution headers the chat path sends.
    custom_headers: Vec<(String, String)>,
}

/// Factory for [`OpenRouterDecisionService`] — one decision wire, built per
/// call from the provider's chat base URL and key.
#[derive(Debug, Clone)]
pub struct OpenRouterDecisionFactory {
    /// The provider's chat base URL (ending in `/api/v1/`).
    base_url: String,
    /// The provider's API key.
    api_key: String,
    /// The HTTP client every created service shares.
    client: Client,
}

impl OpenRouterDecisionFactory {
    /// A factory over the chat base URL and key the OpenRouter provider is
    /// configured with, sharing `client` across the services it creates.
    #[must_use]
    pub fn new(base_url: impl Into<String>, api_key: String, client: Client) -> Self {
        Self {
            base_url: base_url.into(),
            api_key,
            client,
        }
    }
}

impl DecisionServiceFactory for OpenRouterDecisionFactory {
    fn create(&self) -> Result<Box<dyn DecisionService>, Report<DecisionError>> {
        Ok(Box::new(OpenRouterDecisionService::with_client(
            self.client.clone(),
            &self.base_url,
            self.api_key.clone(),
        )))
    }

    fn name(&self) -> &'static str {
        "OpenRouterDecisions"
    }
}

impl OpenRouterDecisionService {
    /// Builds the service over the chat base URL `base_url` (whose
    /// configured form ends in `/api/v1/`) and the provider's API key.
    ///
    /// The decisions URL is the base URL's host plus the decisions path; the
    /// attribution headers are OpenRouter's provider-config data.
    #[must_use]
    pub fn new(base_url: &str, api_key: String) -> Self {
        Self::with_client(Client::new(), base_url, api_key)
    }

    /// [`Self::new`] over an existing HTTP client.
    #[must_use]
    pub fn with_client(client: Client, base_url: &str, api_key: String) -> Self {
        let config = ProviderConfig::openrouter();
        Self {
            client,
            url: decisions_url(base_url),
            api_key,
            custom_headers: config.custom_headers,
        }
    }

    /// The decisions endpoint's URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// The decisions endpoint's URL for a chat base URL: the base's scheme and
/// host, plus the decisions path.
///
/// A base that names no host (an empty or relative string) yields the path
/// alone, which fails loudly at request time rather than guessing a host.
#[must_use]
pub fn decisions_url(chat_base_url: &str) -> String {
    let trimmed = chat_base_url.trim_end_matches('/');
    let after_scheme = match trimmed.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('/') {
            Some((host, _)) => format!("{scheme}://{host}"),
            None => trimmed.to_owned(),
        },
        None => match trimmed.split_once('/') {
            Some((host, _)) => host.to_owned(),
            None => trimmed.to_owned(),
        },
    };
    format!("{after_scheme}{DECISIONS_PATH}")
}

#[async_trait::async_trait]
impl DecisionService for OpenRouterDecisionService {
    fn name(&self) -> &'static str {
        "openrouter-decisions"
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
    ) -> Result<DecisionReply, Report<DecisionError>> {
        let body = wire::encode_request(&request.model, &request.state, &request.questions)?;

        let mut http = self
            .client
            .post(&self.url)
            .bearer_auth(&self.api_key)
            .header("content-type", "application/json");
        for (key, value) in &self.custom_headers {
            http = http.header(key.as_str(), value.as_str());
        }

        let response = http
            .body(body)
            .send()
            .await
            .change_context(DecisionError::Request)
            .attach("failed to send the decision request")?;

        let status = response.status();
        let text = response
            .text()
            .await
            .change_context(DecisionError::Request)
            .attach("failed to read the decision response body")?;

        if !status.is_success() {
            return Err(Report::new(DecisionError::Provider)
                .attach(format!("decisions HTTP {status}"))
                .attach(text));
        }

        wire::decode_response(&text, &request.questions)
    }
}

impl std::fmt::Debug for OpenRouterDecisionService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key never reaches a log line.
        f.debug_struct("OpenRouterDecisionService")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;
    use jinn_core_types::DecisionQuestion;
    use std::collections::BTreeMap;

    #[rstest::rstest]
    #[case(
        "https://openrouter.ai/api/v1/",
        "https://openrouter.ai/api/alpha/decisions"
    )]
    #[case(
        "https://openrouter.ai/api/v1",
        "https://openrouter.ai/api/alpha/decisions"
    )]
    #[case(
        "http://127.0.0.1:4242/api/v1/",
        "http://127.0.0.1:4242/api/alpha/decisions"
    )]
    #[case(
        "http://127.0.0.1:4242/api/paas/v4/",
        "http://127.0.0.1:4242/api/alpha/decisions"
    )]
    fn the_decisions_url_is_the_chat_hosts_plus_the_alpha_path(
        #[case] base: &str,
        #[case] expected: &str,
    ) {
        // Given a chat base URL.
        // When deriving the decisions URL.
        let url = decisions_url(base);

        // Then it is the host plus `/api/alpha/decisions`, never the chat
        // base with `/decisions` appended.
        assert_eq!(url, expected);
    }

    fn request() -> DecisionRequest {
        let questions: BTreeMap<String, DecisionQuestion> = [(
            "is_bug".to_owned(),
            DecisionQuestion::Noul {
                instructions: "Is this a bug?".to_owned(),
                criteria: None,
            },
        )]
        .into_iter()
        .collect();
        DecisionRequest {
            model: "typesafe/jev-1.13".to_owned(),
            state: serde_json::json!("a complaint"),
            questions,
        }
    }

    const REPLY: &str = r#"{"answers":{"is_bug":{"noul":0.96,"type":"noul"}},"model":"typesafe/jev-1.13-20260917"}"#;

    #[rstest::rstest]
    #[tokio::test]
    async fn decide_posts_to_the_alpha_decisions_path_with_the_bearer_token() {
        // Given a wiremock OpenRouter host serving the decisions path.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/api/alpha/decisions")
            .match_header("authorization", "Bearer test-key")
            .with_status(200)
            .with_body(REPLY)
            .create_async()
            .await;
        let service = OpenRouterDecisionService::with_client(
            Client::new(),
            &format!("{}/api/v1/", server.url()),
            "test-key".to_owned(),
        );

        // When asking one question.
        let reply = service.decide(&request()).await.expect("a reply");

        // Then the request hit the alpha path with the bearer token, and the
        // answer came back keyed by the question.
        mock.assert_async().await;
        assert!(matches!(
            reply.answers["is_bug"],
            crate::decision::DecisionAnswer::Noul { .. }
        ));
    }

    #[rstest::rstest]
    #[case::metadata("X-OpenRouter-Experimental-Metadata", "enabled")]
    #[case::referer("HTTP-Referer", "https://jaysonlennon.dev")]
    #[case::title("X-OpenRouter-Title", "jinn")]
    #[case::categories("X-OpenRouter-Categories", "cli-agent")]
    #[tokio::test]
    async fn decide_sends_the_chat_paths_attribution_headers(
        #[case] header: &'static str,
        #[case] value: &'static str,
    ) {
        // Given a wiremock host requiring one attribution header.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/api/alpha/decisions")
            .match_header(header, value)
            .with_status(200)
            .with_body(REPLY)
            .create_async()
            .await;
        let service = OpenRouterDecisionService::with_client(
            Client::new(),
            &format!("{}/api/v1/", server.url()),
            "test-key".to_owned(),
        );

        // When asking one question.
        let _ = service.decide(&request()).await.expect("a reply");

        // Then the attribution header was on the wire, read from the
        // provider config rather than re-spelled here.
        mock.assert_async().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn decide_sends_the_documented_request_body() {
        // Given a wiremock host matching the documented body shape.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/api/alpha/decisions")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "model": "typesafe/jev-1.13",
                "state": "a complaint",
                "questions": {"is_bug": {"type": "noul", "instructions": "Is this a bug?"}}
            })))
            .with_status(200)
            .with_body(REPLY)
            .create_async()
            .await;
        let service = OpenRouterDecisionService::with_client(
            Client::new(),
            &format!("{}/api/v1/", server.url()),
            "test-key".to_owned(),
        );

        // When asking one question.
        let _ = service.decide(&request()).await.expect("a reply");

        // Then the body carried model, state, and questions as documented.
        mock.assert_async().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_non_200_is_a_provider_error_carrying_the_status_and_body() {
        // Given a wiremock host answering 500 with a sentence.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/api/alpha/decisions")
            .with_status(500)
            .with_body(r#"{"error":{"message":"upstream exploded"}}"#)
            .create_async()
            .await;
        let service = OpenRouterDecisionService::with_client(
            Client::new(),
            &format!("{}/api/v1/", server.url()),
            "test-key".to_owned(),
        );

        // When asking one question.
        let report = service.decide(&request()).await.expect_err("a 500 raises");

        // Then the error is the provider variant, and the report carries
        // both the status and the provider's own sentence.
        assert!(matches!(
            report.downcast_ref::<DecisionError>(),
            Some(DecisionError::Provider)
        ));
        let rendered = format!("{report:?}");
        assert!(rendered.contains("500"), "got: {rendered}");
        assert!(rendered.contains("upstream exploded"), "got: {rendered}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_200_whose_body_is_not_a_decision_response_is_a_decode_error() {
        // Given a wiremock host answering 200 with a body that is not a
        // decision response.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/api/alpha/decisions")
            .with_status(200)
            .with_body(r#"{"ok":true}"#)
            .create_async()
            .await;
        let service = OpenRouterDecisionService::with_client(
            Client::new(),
            &format!("{}/api/v1/", server.url()),
            "test-key".to_owned(),
        );

        // When asking one question.
        let report = service
            .decide(&request())
            .await
            .expect_err("a bad body raises");

        // Then it is a decode error, never an empty or zero answer.
        assert!(matches!(
            report.downcast_ref::<DecisionError>(),
            Some(DecisionError::Decode)
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_unreachable_host_is_a_request_error() {
        // Given a service pointed at a port nothing listens on.
        let service = OpenRouterDecisionService::with_client(
            Client::new(),
            "http://127.0.0.1:1/api/v1/",
            "test-key".to_owned(),
        );

        // When asking one question.
        let report = service
            .decide(&request())
            .await
            .expect_err("a dead port raises");

        // Then it is a request error.
        assert!(matches!(
            report.downcast_ref::<DecisionError>(),
            Some(DecisionError::Request)
        ));
    }

    #[rstest::rstest]
    fn the_service_is_named_for_diagnostics() {
        // Given a service.
        let service =
            OpenRouterDecisionService::new("https://openrouter.ai/api/v1/", String::new());

        // When reading its name.
        let name = service.name();

        // Then it names the wire.
        assert_eq!(name, "openrouter-decisions");
    }

    #[rstest::rstest]
    fn the_debug_rendering_never_shows_the_key() {
        // Given a service carrying a secret key.
        let service = OpenRouterDecisionService::new(
            "https://openrouter.ai/api/v1/",
            "sk-or-v1-secret".to_owned(),
        );

        // When rendering it for a log.
        let rendered = format!("{service:?}");

        // Then the key is nowhere in the output.
        assert!(!rendered.contains("sk-or-v1-secret"), "got: {rendered}");
    }
}
