//! models.dev reference data loader.
//!
//! Loads a models.dev JSON dump from the user cache, parses it into a flat
//! lookup table of model ID → context length, and provides efficient lookup
//! for filling in missing `context_length` values during model discovery and
//! cache merge.

use error_stack::ResultExt as _;
use marked_path::{Absolute, MarkedPathAccess, MarkedPathBuf};
use std::collections::HashMap;

/// Why a models.dev lookup file could not be parsed.
#[derive(Debug, Clone, Copy, wherror::Error)]
enum ModelsDevError {
    #[error("failed to read models.dev file")]
    Read,
    #[error("models.dev file is not valid JSON")]
    Parse,
}

/// A lookup table mapping model IDs to their context window size in tokens.
///
/// Loaded from the models.dev reference file at app startup. Used as a
/// fallback when provider APIs and `providers.toml` don't supply a value.
#[derive(Debug, Clone, Default)]
pub struct ModelsDevData {
    /// Model ID → context length in tokens.
    pub context_lengths: HashMap<String, u32>,
    /// Model ID → whether the model accepts image input.
    ///
    /// Derived from the models.dev `modalities.input` array containing
    /// `"image"`. Used to gate multimodal sends before they reach the provider.
    pub image_support: HashMap<String, bool>,
    /// Model ID → the `modalities.input` spellings models.dev lists for it,
    /// verbatim (`"text"`, `"image"`, `"video"`, `"audio"`, …).
    ///
    /// The per-kind form of `image_support`: the dispatch gate asks it
    /// whether a model takes a video or audio clip the same way it asks
    /// `image_support` about an image. A model absent here is unknown for
    /// every kind, and the gate blocks rather than guesses.
    pub input_support: HashMap<String, Vec<String>>,
}

impl ModelsDevData {
    /// Creates a new, empty lookup table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads models.dev reference data from the user cache.
    ///
    /// If the file does not exist, returns an empty lookup. If the file is
    /// corrupted (invalid JSON), logs a warning and returns an empty lookup.
    ///
    /// This never returns an error - missing or unreadable files result in
    /// an empty lookup table.
    pub fn load(user_path: &MarkedPathBuf<Absolute>) -> Self {
        // User cache only.
        if user_path.exists() {
            match Self::parse_file(user_path) {
                Ok(data) => return data,
                Err(e) => {
                    tracing::warn!(
                        path = %user_path,
                        err = %e,
                        "corrupted models.dev user file"
                    );
                }
            }
        }

        // No file or corrupted - return empty.
        Self::new()
    }

    /// Looks up the context length for a model ID.
    ///
    /// Returns `None` if the model is not in the reference data.
    #[must_use]
    pub fn get(&self, model_id: &str) -> Option<u32> {
        self.context_lengths.get(model_id).copied()
    }

    /// Looks up whether a model accepts image input.
    ///
    /// Returns `None` if the model is not in the reference data (unknown
    /// model). The caller treats `None` as "allow" — the gate only rejects
    /// models known to lack image support.
    #[must_use]
    pub fn supports_images(&self, model_id: &str) -> Option<bool> {
        self.image_support.get(model_id).copied()
    }

    /// Looks up whether a model accepts a given input modality, by the
    /// spelling models.dev uses for it (`"image"`, `"video"`, `"audio"`).
    ///
    /// Returns `None` if the model is not in the reference data. A model
    /// that is present but does not list the modality answers `Some(false)`.
    #[must_use]
    pub fn supports_input(&self, model_id: &str, modality: &str) -> Option<bool> {
        let inputs = self.input_support.get(model_id)?;
        Some(inputs.iter().any(|m| m == modality))
    }

    /// Enrich a single model with models.dev reference data:
    /// fills in a missing `context_length` and stamps the `Image` modality bit
    /// when the model is confirmed image-capable.
    ///
    /// This is the single source of truth for models.dev enrichment, called by
    /// both the fresh-discovery and disk-load paths. Keeping it here prevents the
    /// two call sites from drifting (which previously left stale caches without
    /// the modality bit). Image stamping is conservative: only a confirmed `true`
    /// sets the bit; unknown models stay text-only. `insert` is idempotent, so
    /// re-enriching an already-stamped model on cache load is safe.
    pub fn enrich(&self, model: &mut jinn_provider::ModelInfo) {
        use jinn_provider::Modality;
        if model.context_length.is_none()
            && let Some(ctx) = self.get(&model.id)
        {
            model.context_length = Some(ctx);
        }
        if self.supports_images(&model.id) == Some(true) {
            model.input_modalities.insert(Modality::Image);
        }
    }

    /// Returns `true` if the lookup table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.context_lengths.is_empty()
    }

    /// Returns the number of models in the lookup table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.context_lengths.len()
    }

    /// Parses a models.dev JSON file and builds the lookup table.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or is not the
    /// models.dev JSON shape.
    fn parse_file(
        path: &MarkedPathBuf<Absolute>,
    ) -> Result<Self, error_stack::Report<ModelsDevError>> {
        let content = std::fs::read_to_string(path)
            .change_context(ModelsDevError::Read)
            .attach(format!("failed to read {path}"))?;
        let providers: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&content)
            .change_context(ModelsDevError::Parse)
            .attach("invalid models.dev JSON")?;

        let mut context_lengths = HashMap::new();
        let mut image_support = HashMap::new();
        let mut input_support = HashMap::new();

        for (_provider_name, provider_data) in &providers {
            let Some(models) = provider_data.get("models").and_then(|m| m.as_object()) else {
                continue;
            };
            for (model_id, model_data) in models {
                // Extract limit.context if present.
                let ctx_len = model_data
                    .get("limit")
                    .and_then(|limit| limit.get("context"))
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|c| u32::try_from(c).ok());

                if let Some(ctx) = ctx_len {
                    // Only insert if not already present (first provider wins).
                    context_lengths.entry(model_id.clone()).or_insert(ctx);
                }

                // Extract the input modalities, verbatim, and derive image
                // support from them. An absent or malformed array is an
                // empty list: the model is present, and takes nothing.
                let inputs: Vec<String> = model_data
                    .get("modalities")
                    .and_then(|m| m.get("input"))
                    .and_then(serde_json::Value::as_array)
                    .map_or_else(Vec::new, |list| {
                        list.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    });
                let has_image = inputs.iter().any(|m| m == "image");
                image_support.entry(model_id.clone()).or_insert(has_image);
                input_support.entry(model_id.clone()).or_insert(inputs);
            }
        }

        Ok(Self {
            context_lengths,
            image_support,
            input_support,
        })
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
    use marked_path::{Absolute, MarkedPathBuf};

    /// Returns the path of a file that does not exist.
    ///
    /// The path is built under a fresh temp root, so it is absolute on every
    /// platform and guaranteed to name nothing on disk — which is the whole
    /// point of the tests that use it.
    fn missing_file(name: &str) -> MarkedPathBuf<Absolute> {
        let root = jinn_testutil::paths::TestRoot::new();
        root.join_str(name).expect("relative path")
    }

    fn write_json(
        dir: &MarkedPathBuf<Absolute>,
        filename: &str,
        json: &str,
    ) -> MarkedPathBuf<Absolute> {
        let path = dir.join(filename).expect("temp root joins a bare filename");
        std::fs::write(&path, json).expect("write json");
        path
    }

    fn minimal_models_dev_json() -> &'static str {
        r#"{
            "openai": {
                "models": {
                    "gpt-4o": {
                        "name": "GPT-4o",
                        "modalities": { "input": ["text", "image"] },
                        "limit": { "context": 128000, "output": 16384 }
                    },
                    "gpt-3.5-turbo": {
                        "name": "GPT-3.5 Turbo",
                        "modalities": { "input": ["text"] },
                        "limit": { "context": 16385, "output": 4096 }
                    }
                }
            },
            "anthropic": {
                "models": {
                    "claude-sonnet-4-20250514": {
                        "name": "Claude Sonnet 4",
                        "limit": { "context": 200000, "output": 64000 }
                    }
                }
            },
            "zai": {
                "models": {
                    "glm-5.1": {
                        "name": "GLM 5.1",
                        "limit": { "context": 200000, "output": 131072 }
                    }
                }
            }
        }"#
    }

    #[rstest::rstest]
    fn load_parses_context_length_correctly() {
        // Given a valid models.dev file with multiple providers and models.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(&dir.path, "models.dev.json", minimal_models_dev_json());

        // When loading.
        let data = ModelsDevData::load(&user_path);

        // Then all model IDs map to correct context lengths.
        assert_eq!(data.get("gpt-4o"), Some(128_000));
        assert_eq!(data.get("gpt-3.5-turbo"), Some(16_385));
        assert_eq!(data.get("claude-sonnet-4-20250514"), Some(200_000));
        assert_eq!(data.get("glm-5.1"), Some(200_000));
        assert_eq!(data.len(), 4);
    }

    #[rstest::rstest]
    fn load_returns_empty_when_file_missing() {
        // Given a path that names no file.
        // When loading from that path.
        let data = ModelsDevData::load(&missing_file("models.dev.json"));

        // Then the lookup is empty (no panic, no error).
        assert!(data.is_empty());
        assert_eq!(data.len(), 0);
    }

    #[rstest::rstest]
    fn load_handles_missing_limit_field() {
        // Given a model entry with no limit key.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(
            &dir.path,
            "models.dev.json",
            r#"{"openai":{"models":{"gpt-4o":{"name":"GPT-4o"}}}}"#,
        );

        // When loading.
        let data = ModelsDevData::load(&user_path);

        // Then the model ID is absent from the lookup table.
        assert_eq!(data.get("gpt-4o"), None);
        assert!(data.is_empty());
    }

    #[rstest::rstest]
    fn load_handles_zero_context() {
        // Given a model with context: 0 (e.g., embedding model).
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(
            &dir.path,
            "models.dev.json",
            r#"{"openai":{"models":{"text-embedding-3-large":{"limit":{"context":0}}}}}"#,
        );

        // When loading.
        let data = ModelsDevData::load(&user_path);

        // Then get() returns Some(0) - not None.
        assert_eq!(data.get("text-embedding-3-large"), Some(0));
    }

    #[rstest::rstest]
    fn load_handles_corrupted_user_file() {
        // Given garbage in the user cache file.
        let user_dir = jinn_testutil::tempdir();
        let user_path = user_dir
            .path
            .join("models.dev.json")
            .expect("temp root joins a bare name");
        std::fs::write(&user_path, "NOT VALID JSON!!!").expect("write garbage");

        // When loading.
        let data = ModelsDevData::load(&user_path);

        // Then the lookup is empty (warn and continue).
        assert!(data.is_empty());
    }

    #[rstest::rstest]
    fn first_provider_wins_for_duplicate_model_ids() {
        // Given two providers listing the same model ID with different contexts.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(
            &dir.path,
            "models.dev.json",
            r#"{
                "zai": {
                    "models": {
                        "glm-5.1": { "limit": { "context": 200000 } }
                    }
                },
                "zai-coding-plan": {
                    "models": {
                        "glm-5.1": { "limit": { "context": 999999 } }
                    }
                }
            }"#,
        );

        // When loading.
        let data = ModelsDevData::load(&user_path);

        // Then the first provider's value is used (insert wins).
        assert_eq!(data.get("glm-5.1"), Some(200_000));
    }

    #[rstest::rstest]
    fn get_returns_none_for_unknown_model() {
        // Given an empty lookup table.
        let data = ModelsDevData::new();

        // When looking up a model that doesn't exist.
        let result = data.get("my-custom-llama");

        // Then None is returned.
        assert_eq!(result, None);
    }

    #[rstest::rstest]
    fn is_empty_returns_false_when_data_present() {
        // If is_empty always returned true, data loading would appear to never work.
        // Given a models.dev file holding one model.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(
            &dir.path,
            "models.dev.json",
            r#"{"openai":{"models":{"gpt-4o":{"limit":{"context":128000}}}}}"#,
        );

        // When loading it.
        let data = ModelsDevData::load(&user_path);

        // Then the data reports itself non-empty and serves the model.
        assert!(
            !data.is_empty(),
            "is_empty should return false when data is loaded"
        );
        assert_eq!(data.get("gpt-4o"), Some(128_000));
    }

    #[rstest::rstest]
    fn supports_images_true_for_vision_model() {
        // Given a models.dev file with a vision-capable model.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(&dir.path, "models.dev.json", minimal_models_dev_json());
        let data = ModelsDevData::load(&user_path);

        // When looking up image support for gpt-4o.
        // Then it returns Some(true).
        assert_eq!(data.supports_images("gpt-4o"), Some(true));
    }

    #[rstest::rstest]
    fn supports_images_false_for_text_only_model() {
        // Given a models.dev file with a text-only model.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(&dir.path, "models.dev.json", minimal_models_dev_json());
        let data = ModelsDevData::load(&user_path);

        // When looking up image support for gpt-3.5-turbo.
        // Then it returns Some(false).
        assert_eq!(data.supports_images("gpt-3.5-turbo"), Some(false));
    }

    #[rstest::rstest]
    fn supports_images_none_for_unknown_model() {
        // Given a models.dev file.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(&dir.path, "models.dev.json", minimal_models_dev_json());
        let data = ModelsDevData::load(&user_path);

        // When looking up a model not in the reference data.
        // Then None is returned (unknown model treated as "allow" by the gate).
        assert_eq!(data.supports_images("my-custom-llama"), None);
    }

    #[rstest::rstest]
    fn supports_input_answers_per_modality_from_the_listed_modalities() {
        // Given a models.dev file whose one model lists text, image, and audio.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(&dir.path, "models.dev.json", minimal_models_dev_json());

        // When loading it.
        let data = ModelsDevData::load(&user_path);

        // Then gpt-4o takes text and image and not audio, gpt-3.5-turbo
        // takes text alone, and an unknown model is unknown for every kind.
        assert_eq!(data.supports_input("gpt-4o", "text"), Some(true));
        assert_eq!(data.supports_input("gpt-4o", "image"), Some(true));
        assert_eq!(data.supports_input("gpt-4o", "audio"), Some(false));
        assert_eq!(data.supports_input("gpt-3.5-turbo", "image"), Some(false));
        assert_eq!(data.supports_input("my-custom-llama", "video"), None);
    }

    #[rstest::rstest]
    fn a_model_with_no_modalities_block_takes_nothing() {
        // Given a models.dev file with one model that lists no modalities.
        let dir = jinn_testutil::tempdir();
        let user_path = write_json(
            &dir.path,
            "models.dev.json",
            r#"{ "p": { "models": { "m": { "name": "M" } } } }"#,
        );

        // When loading it.
        let data = ModelsDevData::load(&user_path);

        // Then the model is present and answers false for every kind.
        assert_eq!(data.supports_input("m", "image"), Some(false));
        assert_eq!(data.supports_input("m", "audio"), Some(false));
    }
}
