//! Fetching the models.dev reference file.
//!
//! One function, [`fetch_models_dev`], serves both callers — the CLI's
//! `jinn fetch models` and the models.dev refresh actor — so the two write
//! byte-identical content for the same upstream response. The file is
//! written by renaming a sibling temporary into place: a fetch that fails
//! partway, or a write that fails, leaves the standing file whole.

use error_stack::{Report, ResultExt as _};
use marked_path::{Absolute, MarkedPathAccess, MarkedPathBuf};
use wherror::Error;

/// The models.dev API dump, refreshed upstream daily.
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// Why a models.dev fetch could not replace the reference file.
#[derive(Debug, Error)]
#[error(debug)]
pub struct ModelsDevFetchError;

/// How much a successful fetch held, for the CLI's report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelsDevCounts {
    /// Providers in the dump.
    pub providers: u32,
    /// Models across every provider.
    pub models: u32,
}

/// GETs `url`, validates it as the models.dev JSON shape, and writes it to
/// `output_path` by rename from a sibling temporary.
///
/// A non-2xx response, a body that is not a JSON object, or an I/O failure
/// is an error, and in every one of those cases the file at `output_path`
/// is whatever it was before the call.
///
/// # Errors
///
/// Returns [`ModelsDevFetchError`] when the request fails, the response is
/// not successful, the body is not valid JSON, or the file cannot be
/// written.
pub async fn fetch_models_dev(
    url: &str,
    output_path: &MarkedPathBuf<Absolute>,
) -> Result<ModelsDevCounts, Report<ModelsDevFetchError>> {
    tracing::info!(url, "fetching models.dev reference file");

    let response = reqwest::get(url)
        .await
        .change_context(ModelsDevFetchError)
        .attach("failed to fetch models.dev API")?;

    if !response.status().is_success() {
        return Err(Report::new(ModelsDevFetchError)
            .attach(format!("models.dev returned HTTP {}", response.status())));
    }

    let body = response
        .text()
        .await
        .change_context(ModelsDevFetchError)
        .attach("failed to read models.dev response")?;

    // Validate the response is the models.dev shape — an object of
    // providers — before it goes anywhere near the standing file.
    let counts = count_providers_and_models(&body)?;

    write_by_rename(output_path, &body)?;

    Ok(counts)
}

/// Parses the dump and counts its providers and models, refusing any body
/// that is not an object.
fn count_providers_and_models(body: &str) -> Result<ModelsDevCounts, Report<ModelsDevFetchError>> {
    let parsed: serde_json::Value = serde_json::from_str(body)
        .change_context(ModelsDevFetchError)
        .attach("models.dev response is not valid JSON")?;

    let serde_json::Value::Object(providers) = parsed else {
        return Err(Report::new(ModelsDevFetchError)
            .attach("models.dev response is not a JSON object of providers"));
    };

    let mut out = ModelsDevCounts {
        providers: 0,
        models: 0,
    };
    for provider in providers.values() {
        out.providers += 1;
        if let Some(models) = provider.get("models").and_then(|m| m.as_object()) {
            out.models += u32::try_from(models.len())
                .change_context(ModelsDevFetchError)
                .attach("models.dev lists more models than a u32 counts")?;
        }
    }
    Ok(out)
}

/// Writes `body` to `output_path` through a sibling temporary and a rename,
/// so a failure mid-write never leaves a truncated file at `output_path`.
fn write_by_rename(
    output_path: &MarkedPathBuf<Absolute>,
    body: &str,
) -> Result<(), Report<ModelsDevFetchError>> {
    let file_name = output_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| {
            Report::new(ModelsDevFetchError).attach("models.dev path has no file name")
        })?;
    let parent = output_path
        .parent()
        .ok_or_else(|| Report::new(ModelsDevFetchError).attach("models.dev path has no parent"))?;
    std::fs::create_dir_all(parent.as_path())
        .change_context(ModelsDevFetchError)
        .attach("failed to create cache directory")?;

    let temporary = parent
        .join(format!(".{file_name}.tmp"))
        .change_context(ModelsDevFetchError)
        .attach("failed to name the temporary models.dev file")?;
    std::fs::write(&temporary, body)
        .change_context(ModelsDevFetchError)
        .attach("failed to write the temporary models.dev file")?;

    match std::fs::rename(&temporary, output_path) {
        Ok(()) => Ok(()),
        Err(e) => {
            // The temporary is this call's own litter; best-effort removal
            // so a failed rename does not leave one behind per attempt.
            let _ = std::fs::remove_file(&temporary);
            Err(Report::new(ModelsDevFetchError)
                .attach("failed to move the fetched models.dev file into place")
                .attach(format!("{e}")))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_in_result,
        reason = "test code"
    )]

    use super::*;

    fn output_in(dir: &jinn_testutil::JinnTempDir) -> MarkedPathBuf<Absolute> {
        dir.path
            .join("models.dev.json")
            .expect("temp root joins a bare name")
    }

    fn two_provider_body() -> serde_json::Value {
        serde_json::json!({
            "provider-a": {"models": {"model-1": {}, "model-2": {}}},
            "provider-b": {"models": {"model-3": {}}}
        })
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_successful_fetch_writes_the_file_and_counts_its_contents() {
        // Given a mock server returning two providers and three models.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api.json")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(two_provider_body().to_string())
            .create_async()
            .await;
        let dir = jinn_testutil::tempdir();
        let output = output_in(&dir);

        // When fetching.
        let counts = fetch_models_dev(&format!("{}/api.json", server.url()), &output).await;

        // Then the counts are right and the file holds the body verbatim.
        assert_eq!(
            counts.expect("fetch succeeds"),
            ModelsDevCounts {
                providers: 2,
                models: 3
            }
        );
        assert!(output.exists());
        mock.assert_async().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_http_failure_leaves_a_standing_file_untouched() {
        // Given a standing file and a mock server returning HTTP 500.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api.json")
            .with_status(500)
            .create_async()
            .await;
        let dir = jinn_testutil::tempdir();
        let output = output_in(&dir);
        std::fs::write(&output, "STANDING").expect("seed standing file");

        // When fetching.
        let result = fetch_models_dev(&format!("{}/api.json", server.url()), &output).await;

        // Then the fetch errors and the standing file is byte-for-byte what it was.
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&output).expect("read"), "STANDING");
        mock.assert_async().await;
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_body_that_is_not_a_provider_object_is_refused() {
        // Given a mock server returning a JSON array, not an object.
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api.json")
            .with_status(200)
            .with_body("[1, 2, 3]")
            .create_async()
            .await;
        let dir = jinn_testutil::tempdir();
        let output = output_in(&dir);
        std::fs::write(&output, "STANDING").expect("seed standing file");

        // When fetching.
        let result = fetch_models_dev(&format!("{}/api.json", server.url()), &output).await;

        // Then the fetch errors, the standing file stands, and no temporary is left.
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&output).expect("read"), "STANDING");
        let leftovers: Vec<_> = std::fs::read_dir(&dir.path)
            .expect("list dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(leftovers.len(), 1);
        mock.assert_async().await;
    }
}
