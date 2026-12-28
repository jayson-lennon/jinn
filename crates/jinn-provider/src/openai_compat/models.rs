//! Model listing for OpenAI-compatible providers.
//!
//! GETs the `/models` endpoint and returns model IDs. Used by
//! `DiscoverActor` for model discovery (critical for OpenRouter).

use error_stack::{Report, ResultExt as _};
use reqwest::Client;

use crate::ModelInfo;
use crate::service::LlmServiceError;

/// Response from the OpenAI-compatible `/models` endpoint.
#[derive(Debug, serde::Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

/// A single model entry.
#[derive(Debug, serde::Deserialize)]
struct ModelEntry {
    id: String,
    /// Maximum context length in tokens (e.g. from OpenRouter's `context_length`).
    /// Not all providers return this field.
    context_length: Option<u32>,
    /// OpenRouter's `architecture` block, whose `output_modalities` says
    /// whether the model answers in text or in typed decisions. Absent on
    /// every other provider's listing, which reads as text.
    #[serde(default)]
    architecture: Option<Architecture>,
}

/// The `architecture` block of a listing entry.
#[derive(Debug, Default, serde::Deserialize)]
struct Architecture {
    /// The input modalities the model accepts, in OpenRouter's spelling
    /// (`"text"`, `"image"`, `"video"`, `"audio"`, `"file"`). Absent on every
    /// other provider's listing, which reads as text-only.
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
    /// The output modalities the model produces, in OpenRouter's spelling.
    #[serde(default)]
    output_modalities: crate::OutputModalities,
}

/// Fetch available model IDs from an OpenAI-compatible provider.
///
/// Sends `GET {base_url}/models` with `Authorization: Bearer {api_key}`.
///
/// # Errors
///
/// Returns [`LlmServiceError::Provider`] on HTTP or parse errors.
pub async fn list_models(
    client: &Client,
    base_url: &str,
    models_endpoint: &str,
    api_key: &str,
    custom_headers: &[(String, String)],
) -> Result<Vec<ModelInfo>, Report<LlmServiceError>> {
    list_models_with_query(
        client,
        base_url,
        models_endpoint,
        api_key,
        custom_headers,
        &[],
    )
    .await
}

/// [`list_models`] with query parameters appended to the listing URL.
///
/// OpenRouter's default listing omits decision models; discovery asks for
/// them explicitly with `("output_modalities", "decisions")`. Each returned
/// entry's `architecture.output_modalities` is stamped onto the
/// [`ModelInfo`], so a model the filtered listing returns is marked with the
/// decisions modality rather than read as text.
///
/// # Errors
///
/// Returns [`LlmServiceError::Provider`] on HTTP or parse errors.
pub async fn list_models_with_query(
    client: &Client,
    base_url: &str,
    models_endpoint: &str,
    api_key: &str,
    custom_headers: &[(String, String)],
    query: &[(&str, &str)],
) -> Result<Vec<ModelInfo>, Report<LlmServiceError>> {
    let url = format!("{}/{}", base_url.trim_end_matches('/'), models_endpoint);

    let mut request = client.get(&url).bearer_auth(api_key).query(query);

    for (key, value) in custom_headers {
        request = request.header(key.as_str(), value.as_str());
    }

    let response = request
        .send()
        .await
        .change_context(LlmServiceError::Provider)
        .attach("failed to send list_models request")?;

    let status = response.status();
    if !status.is_success() {
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| "(no body)".to_owned());
        return Err(Report::new(LlmServiceError::Provider)
            .attach(format!("list_models HTTP {status}"))
            .attach(error_text));
    }

    let body = response
        .text()
        .await
        .change_context(LlmServiceError::Provider)
        .attach("failed to read list_models response body")?;

    let models: ModelsResponse = serde_json::from_str(&body)
        .change_context(LlmServiceError::Provider)
        .attach("failed to parse list_models response")?;

    Ok(models.into_model_infos())
}

impl ModelsResponse {
    /// Project the listing entries into [`ModelInfo`], stamping each entry's
    /// own `architecture.input_modalities` and `architecture.output_modalities`.
    /// An entry with no architecture block — every non-OpenRouter provider —
    /// reads as text in and text out.
    fn into_model_infos(self) -> Vec<ModelInfo> {
        self.data
            .into_iter()
            .map(|m| {
                let architecture = m.architecture.unwrap_or_default();
                ModelInfo {
                    id: m.id,
                    context_length: m.context_length,
                    input_modalities: crate::input_modalities_from_listing(
                        architecture.input_modalities.as_deref(),
                    ),
                    output_modalities: architecture.output_modalities,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    fn a_listing_entry_without_architecture_reads_as_text() {
        // Given a listing entry with no `architecture` block, as every
        // non-OpenRouter provider returns.
        let raw = r#"{"data":[{"id":"llama3","context_length":8192}]}"#;

        // When parsing it.
        let parsed: ModelsResponse = serde_json::from_str(raw).expect("parse");

        // Then the entry's output modality is text.
        let models = parsed.into_model_infos();
        assert!(!models[0].output_modalities.is_decision_model());
    }

    #[rstest::rstest]
    fn a_listing_entry_marked_decisions_reads_as_a_decision_model() {
        // Given a listing entry whose architecture lists only `decisions`.
        let raw = r#"{"data":[{"id":"typesafe/jev-1.13","architecture":{"output_modalities":["decisions"]}}]}"#;

        // When parsing it.
        let parsed: ModelsResponse = serde_json::from_str(raw).expect("parse");

        // Then the entry is marked as a decision model.
        let models = parsed.into_model_infos();
        assert!(models[0].output_modalities.is_decision_model());
    }

    #[rstest::rstest]
    #[case(&["text", "image", "video"][..], "tiv")]
    #[case(&["audio", "file", "image", "text", "video"][..], "tivaf")]
    #[case(&["text"][..], "t")]
    fn a_listing_entry_carries_the_input_modalities_its_architecture_names(
        #[case] input: &[&str],
        #[case] shown: &str,
    ) {
        // Given a listing entry whose architecture names its input modalities.
        let raw = serde_json::json!({
            "data": [{"id": "moonshotai/kimi-k3.2-flash", "architecture": {"input_modalities": input}}]
        });

        // When parsing it.
        let parsed: ModelsResponse = serde_json::from_value(raw).expect("parse");

        // Then the model's input modalities are exactly what was named.
        let models = parsed.into_model_infos();
        assert_eq!(models[0].input_modalities.display(), shown);
    }

    #[rstest::rstest]
    fn a_listing_entry_with_no_input_modalities_reads_as_text_only() {
        // Given a listing entry with an architecture block that names no inputs,
        // as every non-OpenRouter provider returns.
        let raw = r#"{"data":[{"id":"llama3","architecture":{"output_modalities":["text"]}}]}"#;

        // When parsing it.
        let parsed: ModelsResponse = serde_json::from_str(raw).expect("parse");

        // Then the model's input is text-only.
        let models = parsed.into_model_infos();
        assert_eq!(models[0].input_modalities.display(), "t");
    }

    #[rstest::rstest]
    fn a_listing_entry_with_an_empty_architecture_reads_as_text() {
        // Given a listing entry with an `architecture` block that carries
        // no `output_modalities`.
        let raw = r#"{"data":[{"id":"m","architecture":{"input_modalities":["text"]}}]}"#;

        // When parsing it.
        let parsed: ModelsResponse = serde_json::from_str(raw).expect("parse");

        // Then the entry is not read as a decision model.
        let models = parsed.into_model_infos();
        assert!(!models[0].output_modalities.is_decision_model());
    }
}
