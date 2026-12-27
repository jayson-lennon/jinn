//! The Responses service and its factory.

use error_stack::{Report, ResultExt as _};
use futures::StreamExt as _;
use reqwest::Client;

use crate::ProviderConfig;
use crate::bearer::Bearer;
use crate::openai_compat::sse::{SseEvent, SseParser};
use crate::openai_responses::models;
use crate::openai_responses::request;
use crate::openai_responses::response::StreamResponseParser;
use crate::service::{ChatStream, LlmService, LlmServiceError, LlmServiceFactory, ToolStream};
use crate::stream_event::StreamEvent;
use jinn_core_types::LlmMessage;
use jinn_core_types::reasoning::ReasoningEffort;
use jinn_core_types::tool_types::ToolDefinition;

/// An [`LlmService`] that talks to the OpenAI Responses API.
pub struct ResponsesService {
    client: Client,
    config: ProviderConfig,
    model: String,
    base_url: String,
    bearer: Bearer,
    extra_body: serde_json::Map<String, serde_json::Value>,
    reasoning: Option<ReasoningEffort>,
}

impl ResponsesService {
    /// A service with its own HTTP client.
    #[must_use]
    pub fn new(
        config: ProviderConfig,
        model: String,
        base_url: Option<String>,
        bearer: Bearer,
        extra_body: Option<serde_json::Value>,
        reasoning: Option<ReasoningEffort>,
    ) -> Self {
        Self::with_client(
            Client::new(),
            config,
            model,
            base_url,
            bearer,
            extra_body,
            reasoning,
        )
    }

    /// A service sharing a pooled HTTP client.
    #[must_use]
    pub fn with_client(
        client: Client,
        config: ProviderConfig,
        model: String,
        base_url: Option<String>,
        bearer: Bearer,
        extra_body: Option<serde_json::Value>,
        reasoning: Option<ReasoningEffort>,
    ) -> Self {
        let base_url = base_url.unwrap_or_else(|| config.default_base_url.to_owned());
        let extra_body = match extra_body {
            Some(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        Self {
            client,
            config,
            model,
            base_url,
            bearer,
            extra_body,
            reasoning,
        }
    }

    /// The models the key can call.
    ///
    /// # Errors
    ///
    /// Returns [`LlmServiceError::Provider`] on HTTP or parse errors.
    pub async fn list_models(&self) -> Result<Vec<crate::ModelInfo>, Report<LlmServiceError>> {
        let token = self.bearer.token().await?;
        models::list_models(
            &self.client,
            &self.base_url,
            &token,
            &self.config.custom_headers,
        )
        .await
    }

    async fn send(
        &self,
        system_prompt: Option<&str>,
        messages: &[LlmMessage],
        tools: &[ToolDefinition],
        tool_choice: crate::ToolChoice,
    ) -> Result<reqwest::Response, Report<LlmServiceError>> {
        let token = self.bearer.token().await.map_err(|report| {
            tracing::warn!(
                provider = %self.config.name,
                model = %self.model,
                error = %report.current_context(),
                "no credential for this request"
            );
            report.attach(format!(
                "{}: could not obtain a credential",
                self.config.name
            ))
        })?;
        let body = request::build_request(
            &self.model,
            system_prompt,
            messages,
            tools,
            &self.extra_body,
            tool_choice,
            self.reasoning,
        );
        let url = format!(
            "{}/{}",
            self.base_url.trim_end_matches('/'),
            self.config.chat_endpoint
        );
        let mut req = self.client.post(&url).bearer_auth(&token).json(&body);
        for (key, value) in &self.config.custom_headers {
            req = req.header(key.as_str(), value.as_str());
        }
        tracing::debug!(
            "{} streaming request: POST {}",
            self.config.name,
            url.split('?').next().unwrap_or(&url)
        );

        let response = req
            .send()
            .await
            .change_context(LlmServiceError::Provider)
            .attach(format!("{} streaming request failed", self.config.name))?;

        let status = response.status();
        if !status.is_success() {
            let retry_after_header = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(crate::service::parse_retry_after_header);
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "(no body)".to_owned());
            return Err(crate::service::classify_http_error(
                status,
                &error_text,
                self.config.name,
                retry_after_header,
            ));
        }
        Ok(response)
    }
}

/// Wrap a response's bytes in the parser.
///
/// The parser lives in a shared slot so the end of the byte stream can take
/// it back: a connection that drops without a terminal event still emits
/// `Done` once, with every call left open completed on what arrived.
fn tool_stream(response: reqwest::Response, provider_name: &'static str) -> ToolStream {
    let slot = std::sync::Arc::new(parking_lot::Mutex::new(Some(StreamResponseParser::new())));
    let scan_slot = slot.clone();
    let sse = SseParser::new();
    let body = response
        .bytes_stream()
        .scan((sse, provider_name), move |(sse, name), chunk| {
            let events: Vec<Result<StreamEvent, Report<LlmServiceError>>> = {
                let mut guard = scan_slot.lock();
                let parser = guard.get_or_insert_with(StreamResponseParser::new);
                match chunk {
                    Ok(bytes) => sse
                        .feed(&bytes)
                        .into_iter()
                        .filter_map(|event| match event {
                            SseEvent::Data(json) => Some(parser.parse_data(&json)),
                            SseEvent::Done => None,
                        })
                        .flatten()
                        .map(Ok)
                        .collect(),
                    Err(e) => vec![Err(Report::new(LlmServiceError::Provider)
                        .attach(format!("{name} stream error"))
                        .attach(e.to_string()))],
                }
            };
            async move { Some(events) }
        })
        .flat_map(futures::stream::iter);
    let tail = futures::stream::once(async move {
        slot.lock()
            .take()
            .map_or_else(Vec::new, |mut parser| parser.on_stream_end())
    })
    .flat_map(futures::stream::iter)
    .map(Ok);
    Box::pin(body.chain(tail))
}

#[async_trait::async_trait]
impl LlmService for ResponsesService {
    fn name(&self) -> &'static str {
        "openai_responses"
    }

    async fn chat_stream(
        &self,
        system_prompt: Option<&str>,
        messages: Vec<LlmMessage>,
    ) -> Result<ChatStream, Report<LlmServiceError>> {
        let response = self
            .send(system_prompt, &messages, &[], crate::ToolChoice::Auto)
            .await?;
        let parser = StreamResponseParser::new();
        let sse = SseParser::new();
        let stream = response
            .bytes_stream()
            .scan((parser, sse), |(parser, sse), chunk| {
                let tokens: Vec<Result<String, Report<LlmServiceError>>> = match chunk {
                    Ok(bytes) => sse
                        .feed(&bytes)
                        .into_iter()
                        .filter_map(|event| match event {
                            SseEvent::Data(json) => Some(parser.parse_data(&json)),
                            SseEvent::Done => None,
                        })
                        .flatten()
                        .filter_map(|event| match event {
                            StreamEvent::Text(text) => Some(Ok(text)),
                            _ => None,
                        })
                        .collect(),
                    Err(e) => vec![Err(Report::new(LlmServiceError::Provider)
                        .attach(format!("Responses stream error: {e}")))],
                };
                async move { Some(tokens) }
            })
            .flat_map(futures::stream::iter);
        Ok(Box::pin(stream))
    }

    async fn chat_stream_with_tools(
        &self,
        system_prompt: Option<&str>,
        messages: Vec<LlmMessage>,
        tools: Vec<ToolDefinition>,
        tool_choice: crate::ToolChoice,
    ) -> Result<ToolStream, Report<LlmServiceError>> {
        let response = self
            .send(system_prompt, &messages, &tools, tool_choice)
            .await?;
        Ok(tool_stream(response, self.config.name))
    }
}

impl std::fmt::Debug for ResponsesService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponsesService")
            .field("provider", &self.config.name)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// Factory building a [`ResponsesService`] per call.
#[derive(Debug)]
pub struct ResponsesFactory {
    config: ProviderConfig,
    model: String,
    base_url: Option<String>,
    bearer: Bearer,
    extra_body: Option<serde_json::Value>,
    reasoning: Option<ReasoningEffort>,
    client: Client,
    name: String,
}

impl ResponsesFactory {
    /// A factory with its own HTTP client.
    #[must_use]
    pub fn new(
        config: ProviderConfig,
        model: String,
        base_url: Option<String>,
        bearer: Bearer,
        extra_body: Option<serde_json::Value>,
        reasoning: Option<ReasoningEffort>,
        name: String,
    ) -> Self {
        Self {
            config,
            model,
            base_url,
            bearer,
            extra_body,
            reasoning,
            client: Client::new(),
            name,
        }
    }
}

impl LlmServiceFactory for ResponsesFactory {
    fn create(&self) -> Result<Box<dyn LlmService>, Report<LlmServiceError>> {
        if matches!(&self.bearer, Bearer::Static(key) if key.is_empty()) {
            return Err(Report::new(LlmServiceError::ApiKey)
                .attach(format!("Missing {} API key", self.config.name)));
        }
        Ok(Box::new(ResponsesService::with_client(
            self.client.clone(),
            self.config.clone(),
            self.model.clone(),
            self.base_url.clone(),
            self.bearer.clone(),
            self.extra_body.clone(),
            self.reasoning,
        )))
    }

    fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    fn sse(events: &[&str]) -> String {
        events
            .iter()
            .map(|e| String::from("event: x\ndata: ") + e + "\n\n")
            .collect()
    }

    /// A service pointed at the mock server with a fixed key.
    fn service_at(base: &str) -> ResponsesService {
        ResponsesService::new(
            ProviderConfig::openai_api(),
            "gpt-5".to_owned(),
            Some(format!("{base}/v1")),
            Bearer::Static("test-key".to_owned()),
            None,
            None,
        )
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn chat_stream_posts_to_responses_with_the_bearer_key() {
        // Given a mock that answers a text stream and records the request.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/responses")
            .match_header("authorization", "Bearer test-key")
            .match_header("content-type", "application/json")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse(&[
                r#"{"type":"response.output_text.delta","delta":"Hel"}"#,
                r#"{"type":"response.completed","response":{"model":"gpt-5","usage":{"input_tokens":3,"output_tokens":1}}}"#,
            ]))
            .create_async()
            .await;

        // When streaming one message.
        let service = service_at(&server.url());
        let messages = vec![jinn_core_types::LlmMessage::User {
            content: "hi".to_owned(),
            attachments: vec![],
        }];
        let mut stream = service
            .chat_stream(Some("be terse"), messages)
            .await
            .expect("a stream");
        let tokens: Vec<String> = {
            let mut out = Vec::new();
            while let Some(item) = stream.next().await {
                out.push(item.expect("a token"));
            }
            out
        };

        // Then the text arrived.
        assert_eq!(tokens, ["Hel"]);
        mock.assert();
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_429_is_classified_as_rate_limited() {
        // Given a mock that refuses with 429.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/v1/responses")
            .with_status(429)
            .with_header("retry-after", "7")
            .with_body(r#"{"error":{"message":"slow down"}}"#)
            .create_async()
            .await;

        // When streaming.
        let service = service_at(&server.url());
        let messages = vec![jinn_core_types::LlmMessage::User {
            content: "hi".to_owned(),
            attachments: vec![],
        }];

        // Then the error is the shared rate-limit classification.
        let refused = service.chat_stream(None, messages).await.err();
        let Some(err) = refused else {
            panic!("refused")
        };
        assert!(matches!(
            err.current_context(),
            LlmServiceError::RateLimited { .. }
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn list_models_reads_the_account_listing() {
        // Given a mock serving the account listing.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", "/v1/models")
            .match_header("authorization", "Bearer test-key")
            .with_status(200)
            .with_body(
                r#"{"models":[{"slug":"gpt-5","display_name":"GPT-5","visibility":"list"},{"slug":"hidden","visibility":"hidden"}]}"#,
            )
            .create_async()
            .await;

        // When listing.
        let models = service_at(&server.url())
            .list_models()
            .await
            .expect("models");

        // Then only the list-visible model comes back.
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn tool_calls_arrive_as_start_delta_complete_on_the_tool_stream() {
        // Given a mock that streams one function call.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/v1/responses")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse(&[
                r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":""}}"#,
                r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"path\":\"a\"}"}"#,
                r#"{"type":"response.function_call_arguments.done","output_index":0,"arguments":"{\"path\":\"a\"}"}"#,
                r#"{"type":"response.completed","response":{"model":"gpt-5"}}"#,
            ]))
            .create_async()
            .await;

        // When streaming with tools.
        let service = service_at(&server.url());
        let messages = vec![jinn_core_types::LlmMessage::User {
            content: "read a".to_owned(),
            attachments: vec![],
        }];
        let tools = vec![jinn_core_types::tool_types::ToolDefinition {
            name: "read_file".to_owned(),
            description: "read".to_owned(),
            parameters: serde_json::json!({"type":"object"}),
            prompt_snippet: None,
            prompt_guidelines: vec![],
            server_tool_type: None,
        }];
        let mut stream = service
            .chat_stream_with_tools(None, messages, tools, crate::ToolChoice::Auto)
            .await
            .expect("a stream");
        let events: Vec<StreamEvent> = {
            let mut out = Vec::new();
            while let Some(item) = stream.next().await {
                out.push(item.expect("an event"));
            }
            out
        };

        // Then start, delta, complete, done arrive in order.
        let kinds: Vec<&str> = events
            .iter()
            .map(|e| match e {
                StreamEvent::ToolUseStart { .. } => "start",
                StreamEvent::ToolUseInputDelta { .. } => "delta",
                StreamEvent::ToolUseComplete { .. } => "complete",
                StreamEvent::Done { .. } => "done",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["start", "delta", "complete", "done"]);
    }
}
