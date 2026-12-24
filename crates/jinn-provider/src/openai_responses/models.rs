//! Model listing for the Responses wire.
//!
//! `GET {base_url}/models` with the bearer key. OpenAI's account listing
//! is `{ "models": [{ "slug", "display_name", "visibility", … }] }`; the
//! generic OpenAI listing is `{ "data": [{ "id", … }] }`. Both parse, so a
//! vendor serving this wire still lists whatever shape it speaks.

use error_stack::{Report, ResultExt as _};
use reqwest::Client;
use serde::Deserialize;

use crate::ModelInfo;
use crate::service::LlmServiceError;

/// Either listing shape. Exactly one array is populated.
#[derive(Debug, Deserialize)]
struct Listing {
    #[serde(default)]
    models: Vec<AccountModel>,
    #[serde(default)]
    data: Vec<GenericModel>,
}

/// One entry of OpenAI's account listing.
#[derive(Debug, Deserialize)]
struct AccountModel {
    slug: String,
    /// Only `"list"` entries are meant for a picker.
    #[serde(default)]
    visibility: Option<String>,
}

/// One entry of the generic `{ "data": [...] }` listing.
#[derive(Debug, Deserialize)]
struct GenericModel {
    id: String,
    #[serde(default)]
    context_length: Option<u32>,
}

/// List the models the key can call, in the server's order.
///
/// # Errors
///
/// Returns [`LlmServiceError::Provider`] on HTTP or parse errors.
pub async fn list_models(
    client: &Client,
    base_url: &str,
    api_key: &str,
    custom_headers: &[(String, String)],
) -> Result<Vec<ModelInfo>, Report<LlmServiceError>> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut request = client.get(&url).bearer_auth(api_key);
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

    let listing: Listing = serde_json::from_str(&body)
        .change_context(LlmServiceError::Provider)
        .attach("failed to parse list_models response")?;

    Ok(listing.into_model_infos())
}

impl Listing {
    /// The account listing when present, else the generic one.
    fn into_model_infos(self) -> Vec<ModelInfo> {
        if !self.models.is_empty() {
            return self
                .models
                .into_iter()
                .filter(|m| m.visibility.as_deref() == Some("list"))
                .map(|m| ModelInfo::text_model(m.slug, None))
                .collect();
        }
        self.data
            .into_iter()
            .map(|m| ModelInfo::text_model(m.id, m.context_length))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    #[rstest::rstest]
    fn the_account_listing_keeps_only_list_visible_models_in_server_order() {
        // Given an account listing with a hidden model between two shown ones.
        let raw = r#"{"models":[
            {"slug":"gpt-a","display_name":"A","visibility":"list"},
            {"slug":"hidden","display_name":"H","visibility":"hidden"},
            {"slug":"gpt-b","display_name":"B","visibility":"list"}
        ]}"#;

        // When parsing it.
        let listing: Listing = serde_json::from_str(raw).expect("parse");

        // Then the two visible models come back in server order.
        let ids: Vec<String> = listing
            .into_model_infos()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["gpt-a", "gpt-b"]);
    }

    #[rstest::rstest]
    fn an_entry_without_visibility_is_not_listed() {
        // Given an account entry carrying no visibility.
        let raw = r#"{"models":[{"slug":"x","display_name":"X"}]}"#;

        // When parsing it.
        let listing: Listing = serde_json::from_str(raw).expect("parse");

        // Then it is left out.
        assert_eq!(listing.into_model_infos().len(), 0);
    }

    #[rstest::rstest]
    fn the_generic_listing_reads_when_no_models_key_is_present() {
        // Given a generic `{ "data": [...] }` listing with a context length.
        let raw = r#"{"data":[{"id":"vendor-model","context_length":8192}]}"#;

        // When parsing it.
        let listing: Listing = serde_json::from_str(raw).expect("parse");

        // Then the model comes back with its context length.
        let models = listing.into_model_infos();
        assert_eq!(models[0].id, "vendor-model");
        assert_eq!(models[0].context_length, Some(8192));
    }
}
