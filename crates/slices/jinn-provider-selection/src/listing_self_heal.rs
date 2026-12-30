//! Re-stamping cached OpenRouter models from the market's cached listing.
//!
//! Discovery used to record every OpenRouter model as text-only input, and
//! the provider cache's merge keeps the standing record on an id collision
//! — so a cache written before the listing was read for its input
//! modalities held `t` for every model, and no later refresh alone could
//! repair it without throwing the listing away. The model market keeps the
//! raw `/api/v1/models` body on disk (`architecture` intact) for its own
//! TTL; this module reads that body and stamps each cached OpenRouter
//! model with the input modalities its listing names.
//!
//! The rule is **additive**: a cached model with text-only input takes the
//! listing's set; a cached model with any other bit already set is left
//! alone, because a `providers.toml` row or an earlier pass set it on
//! purpose. Nothing here ever clears a bit.

use std::collections::HashMap;

use jinn_kernel::AppPaths;
use jinn_provider::{Backend, InputModalities, ModelInfo, input_modalities_from_listing};
use jinn_provider_config::{ModelCache, ProvidersConfig};
use marked_path::{Absolute, MarkedPathBuf};
use serde::Deserialize;

/// The market's on-disk listing envelope: a fetch stamp around the raw
/// `/api/v1/models` body. Only the two fields the heal reads are typed.
#[derive(Deserialize)]
struct StampedListing {
    /// The raw listing body.
    value: ListingBody,
}

/// The `/api/v1/models` body.
#[derive(Deserialize)]
struct ListingBody {
    /// Every listing OpenRouter published at fetch time.
    data: Vec<ListingEntry>,
}

/// One listing entry, reduced to what the heal reads.
#[derive(Deserialize)]
struct ListingEntry {
    /// The listing id, as the provider cache records it.
    id: String,
    /// The architecture block carrying the input modalities.
    #[serde(default)]
    architecture: Option<Architecture>,
}

/// The `architecture` block.
#[derive(Deserialize)]
struct Architecture {
    /// Input modalities in OpenRouter's spelling.
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
}

/// The market's models-listing file under the app's OpenRouter cache
/// directory — the same path the market actor writes.
#[must_use]
pub fn market_listing_path(paths: &AppPaths) -> MarkedPathBuf<Absolute> {
    #[expect(
        clippy::expect_used,
        reason = "an absolute parent joined with a bare constant file name cannot fail; the app-paths builders this sits beside make the same claim"
    )]
    let path = paths
        .openrouter_cache_dir()
        .join("models.json")
        .expect("an absolute parent joins a bare file name");
    path
}

/// Re-stamps every text-only OpenRouter model in `cache` with the input
/// modalities the listing at `listing_path` names for it.
///
/// The listing is read once. A provider block is OpenRouter when its
/// `backend` parses to [`Backend::OpenRouter`]; other providers' entries
/// are never touched. The listing's own file is never written — it is the
/// market's, and the market's TTL governs it.
pub fn heal_from_market_listing(
    cache: &mut ModelCache,
    config: &ProvidersConfig,
    listing_path: &MarkedPathBuf<Absolute>,
) {
    let Some(listing) = read_listing(listing_path) else {
        return;
    };
    for (provider, models) in &mut cache.entries {
        let Some(entry) = config.providers.get(provider) else {
            continue;
        };
        if !entry
            .backend
            .parse::<Backend>()
            .is_ok_and(|b| b == Backend::OpenRouter)
        {
            continue;
        }
        for model in models.iter_mut() {
            heal_one(model, &listing);
        }
    }
}

/// Stamps `model` from `listing` when the cache holds it text-only and the
/// listing names more. Any other cached state is left exactly as it is.
fn heal_one(model: &mut ModelInfo, listing: &HashMap<String, InputModalities>) {
    if !model.input_modalities.is_text_only() {
        return;
    }
    let Some(named) = listing.get(&model.id) else {
        return;
    };
    model.input_modalities.union_with(*named);
}

/// Reads the market's listing file into an id → input-modalities table.
/// A missing or unparseable file is `None`, and the heal is a no-op.
fn read_listing(path: &MarkedPathBuf<Absolute>) -> Option<HashMap<String, InputModalities>> {
    let body = std::fs::read_to_string(path).ok()?;
    let stamped: StampedListing = serde_json::from_str(&body).ok()?;
    Some(
        stamped
            .value
            .data
            .into_iter()
            .map(|entry| {
                let named = input_modalities_from_listing(
                    entry
                        .architecture
                        .and_then(|a| a.input_modalities)
                        .as_deref(),
                );
                (entry.id, named)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use super::*;
    use jinn_provider::{Modality, OutputModalities};
    use jinn_provider_config::ProviderEntry;
    use std::collections::BTreeMap;

    fn model(id: &str, modalities: InputModalities) -> ModelInfo {
        ModelInfo {
            id: id.to_owned(),
            context_length: None,
            input_modalities: modalities,
            output_modalities: OutputModalities::text(),
        }
    }

    fn config_named(provider: &str, backend: &str) -> ProvidersConfig {
        ProvidersConfig {
            providers: BTreeMap::from([(
                provider.to_owned(),
                ProviderEntry {
                    backend: backend.to_owned(),
                    models: vec![],
                    base_url: Some("http://localhost/v1".to_owned()),
                    api_key_env: None,
                    account: None,
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                    model_info: vec![],
                },
            )]),
            aliases: vec![],
            default_provider: None,
            endpoint_defaults: vec![],
        }
    }

    /// A market listing file holding one model with the given inputs.
    fn listing_file(
        dir: &jinn_testutil::JinnTempDir,
        id: &str,
        inputs: &[&str],
    ) -> MarkedPathBuf<Absolute> {
        let path = dir
            .path
            .join("models.json")
            .expect("temp root joins a bare name");
        let body = serde_json::json!({
            "fetched_at": "2026-12-27T22:04:48.772502911Z",
            "value": {"data": [{"id": id, "architecture": {"input_modalities": inputs, "output_modalities": ["text"]}}]}
        });
        std::fs::write(&path, body.to_string()).expect("write listing");
        path
    }

    #[rstest::rstest]
    fn a_text_only_openrouter_model_takes_the_listings_input_modalities() {
        // Given a cache holding kimi-k3.2-flash as text-only, and a market
        // listing that names text, image, and video for it.
        let dir = jinn_testutil::tempdir();
        let listing = listing_file(
            &dir,
            "moonshotai/kimi-k3.2-flash",
            &["text", "image", "video"],
        );
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "openrouter".to_owned(),
            vec![model("moonshotai/kimi-k3.2-flash", InputModalities::text())],
        );

        // When healing from the listing.
        heal_from_market_listing(
            &mut cache,
            &config_named("openrouter", "openrouter"),
            &listing,
        );

        // Then the model carries exactly what the listing named.
        assert_eq!(
            cache.entries["openrouter"][0].input_modalities.display(),
            "tiv"
        );
    }

    #[rstest::rstest]
    fn a_model_with_any_non_text_bit_is_left_alone() {
        // Given a cache holding the model as text+image, and a listing that
        // names text+image+video+audio+file.
        let dir = jinn_testutil::tempdir();
        let listing = listing_file(&dir, "m", &["text", "image", "video", "audio", "file"]);
        let mut standing = InputModalities::text();
        standing.insert(Modality::Image);
        let mut cache = ModelCache::new();
        cache
            .entries
            .insert("openrouter".to_owned(), vec![model("m", standing)]);

        // When healing from the listing.
        heal_from_market_listing(
            &mut cache,
            &config_named("openrouter", "openrouter"),
            &listing,
        );

        // Then the cached set is exactly what it was — the heal never reduces, and never adds to a set that was set on purpose.
        assert_eq!(
            cache.entries["openrouter"][0].input_modalities.display(),
            "ti"
        );
    }

    #[rstest::rstest]
    fn a_text_only_model_under_a_non_openrouter_block_is_left_alone() {
        // Given the same model id under an `openai-compat` block, and a listing naming image.
        let dir = jinn_testutil::tempdir();
        let listing = listing_file(&dir, "m", &["text", "image"]);
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "openrouter".to_owned(),
            vec![model("m", InputModalities::text())],
        );

        // When healing from the listing.
        heal_from_market_listing(
            &mut cache,
            &config_named("openrouter", "openai-compat"),
            &listing,
        );

        // Then the model stays text-only — only an OpenRouter block's listing says what it accepts.
        assert_eq!(
            cache.entries["openrouter"][0].input_modalities.display(),
            "t"
        );
    }

    #[rstest::rstest]
    fn a_missing_listing_file_changes_nothing() {
        // Given no listing file at all.
        let dir = jinn_testutil::tempdir();
        let missing = dir
            .path
            .join("models.json")
            .expect("temp root joins a bare name");
        let mut cache = ModelCache::new();
        cache.entries.insert(
            "openrouter".to_owned(),
            vec![model("m", InputModalities::text())],
        );

        // When healing from it.
        heal_from_market_listing(
            &mut cache,
            &config_named("openrouter", "openrouter"),
            &missing,
        );

        // Then the cache is unchanged.
        assert_eq!(
            cache.entries["openrouter"][0].input_modalities.display(),
            "t"
        );
    }
}
