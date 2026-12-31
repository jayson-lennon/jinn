//! Capability gate for multimodal sends.
//!
//! Before a user entry carrying attachments is dispatched to the LLM, every
//! kind of attachment on it — image, video, audio — is checked against the
//! active model: the overlaid model cache first (which carries
//! `providers.toml` `model_info` overrides, API discovery, and models.dev
//! enrichment), then raw models.dev reference data, then the model's own
//! `[[providers.model_info]]` row. A model **not confirmed** to take a kind
//! the entry carries is blocked: instead of dispatching, an explanatory
//! `ChatEntryKind::Error` entry is pushed and the session returns to `Idle`.
//!
//! Only a model positively identified as capable of every kind on the entry
//! is allowed through. Unknown models are blocked, not allowed: the user
//! marks a model capable via `[[providers.model_info]]` `input_modalities` in
//! `providers.toml`. The gate runs at dispatch only — capture, attach, and
//! enqueue are never gated, so a recording is never refused before the
//! model can be switched.

use std::collections::BTreeSet;

use jinn_core_types::SessionId;
use jinn_core_types::attachment::{Attachment, AttachmentKind};
use jinn_kernel::common::services::Services;
use jinn_kernel::common::state::State;
use jinn_kernel::protocol::{ChatEntry, ChatEntryKind};
use jinn_provider_config::{Modality, ModelCache, ModelsDevData, ProvidersConfig};

/// Decides whether a user entry with attachments may be dispatched to the model.
///
/// Returns `None` only when the send is allowed — a text-only entry, or a
/// model confirmed capable of every attachment kind the entry carries, by
/// the overlaid model cache or models.dev. Returns `Some(error_entry)` when
/// the entry carries a kind the model is **not confirmed** to take; the
/// error names the first such kind.
///
/// Precedence: the overlaid model cache (which carries config, API, and
/// models.dev enrichment) is consulted first; raw models.dev is the fallback.
/// The `model_id` here is the full `provider/model` display form.
#[must_use]
pub fn attachment_gate(
    model_id: Option<&str>,
    entry: &ChatEntry,
    models_dev: &ModelsDevData,
    model_cache: Option<&ModelCache>,
) -> Option<ChatEntry> {
    // No attachments, or not an entry that carries them — nothing to gate.
    let kinds = required_kinds(entry)?;
    // No provider configured — nothing to gate (dispatch is a no-op).
    let model_id = model_id?;

    if let Some(info) = resolve_cached_model_info(model_cache, model_id) {
        // An entry in the overlaid cache decides the gate outright.
        return kinds
            .iter()
            .find(|kind| !info.input_modalities.contains(modality_of(**kind)))
            .map_or_else(|| None, |kind| Some(blocked_error_entry(model_id, *kind)));
    }

    let bare_id = model_id.split_once('/').map_or(model_id, |(_, rest)| rest);
    kinds.iter().find_map(|kind| {
        // An image asks the image lookup, which every caller since before
        // clips existed has seeded by hand; a clip asks the per-modality
        // lookup beside it.
        let supported = match kind {
            AttachmentKind::Image => models_dev.supports_images(bare_id),
            AttachmentKind::Video | AttachmentKind::Audio => {
                models_dev.supports_input(bare_id, modality_of(*kind).as_str())
            }
        };
        match supported {
            // Only a positively confirmed capable model is allowed through.
            Some(true) => None,
            // Some(false) → known not to take it. None → unknown (not in
            // reference data). Both block: the user marks a model capable
            // via providers.toml / models.dev.
            Some(false) | None => Some(blocked_error_entry(model_id, *kind)),
        }
    })
}

/// The distinct attachment kinds the entry requires the model to take, in
/// a stable order — or `None` when the entry requires nothing: not a user
/// entry, or one with no attachments.
fn required_kinds(entry: &ChatEntry) -> Option<BTreeSet<AttachmentKind>> {
    let ChatEntryKind::User { attachments, .. } = &entry.kind else {
        return None;
    };
    if attachments.is_empty() {
        return None;
    }
    Some(attachments.iter().map(Attachment::kind).collect())
}

/// The input modality an attachment kind asks of a model.
fn modality_of(kind: AttachmentKind) -> Modality {
    match kind {
        AttachmentKind::Image => Modality::Image,
        AttachmentKind::Video => Modality::Video,
        AttachmentKind::Audio => Modality::Audio,
    }
}

/// Loads the models.dev reference data, resolves the session's active model,
/// and runs [`attachment_gate`].
///
/// Shared by every dispatch path the turn coordinator runs (idle-direct,
/// queue drain, resume) so they gate identically. Returns
/// `Some(error_entry)` when the entry carries attachments but the active model
/// is not confirmed image-capable; `None` when the entry is text-only or the
/// model is confirmed vision-capable (allowed through).
///
/// `model_id` is resolved from the session's profile at call time; if the model
/// changes between enqueue and drain (rare), the drain-time gate uses the
/// *current* model — the intended behavior.
#[must_use]
pub fn evaluate_attachment_gate(
    services: &Services,
    state: &State,
    session_id: &SessionId,
    entry: &ChatEntry,
) -> Option<ChatEntry> {
    let models_dev = ModelsDevData::load(&services.paths.models_dev_user_path());
    let (model_id, model_cache) = {
        let guard = state.read();
        let model_id = guard
            .session
            .get(session_id)
            .and_then(|s| s.profile().model.last_model())
            .map(str::to_owned);
        let cache = guard
            .provider_state()
            .and_then(|cell| cell.read().model_cache.clone());
        (model_id, cache)
    };
    // Config-declared capability is the last resort: a static model (sample
    // backends, models configured without discovery) can have no cache entry
    // at all on a fresh root, where neither the cache nor models.dev can
    // answer. `[[providers.model_info]] input_modalities` is the lever the
    // blocked-entry text names, so it must work even before the first model
    // refresh seeds the cache. The row is consulted once per kind the entry
    // carries: a row that declares `image` passes an image and still blocks
    // a video.
    let declared = config_declared_modalities(
        &services.provider_registry.read().config().clone(),
        model_id.as_deref(),
    );
    if let Some(declared) = declared {
        // The row speaks for the model, per kind: a row that declares
        // `image` passes an image and still blocks a video.
        if let Some(kinds) = required_kinds(entry) {
            return kinds
                .iter()
                .find(|kind| !declared.contains(modality_of(**kind).as_str()))
                .map_or_else(
                    || None,
                    |kind| Some(blocked_error_entry(model_id.as_deref()?, *kind)),
                );
        }
    }
    attachment_gate(
        model_id.as_deref(),
        entry,
        &models_dev,
        model_cache.as_ref(),
    )
}

/// The `input_modalities` the active model's `[[providers.<name>.model_info]]`
/// row declares, or `None` when the model has no config row or the row
/// declares none (the cache and models.dev still get their say).
fn config_declared_modalities(
    config: &ProvidersConfig,
    model_id: Option<&str>,
) -> Option<BTreeSet<String>> {
    let model_id = model_id?;
    let (provider_name, model_suffix) = model_id.split_once('/')?;
    let entry = config.providers.get(provider_name)?;
    let info = entry.model_info.iter().find(|i| i.id == model_suffix)?;
    let modalities = info.input_modalities.as_deref()?;
    Some(modalities.iter().cloned().collect())
}

/// Resolves a `provider/model` display form against the overlaid model cache.
///
/// Splits on the first `/` (so path-shaped model ids keep their slashes),
/// matching the status bar's lookup. Returns `None` when the cache is absent
/// or the model is not recorded in it.
fn resolve_cached_model_info<'a>(
    model_cache: Option<&'a ModelCache>,
    active_model: &str,
) -> Option<&'a jinn_provider_config::ModelInfo> {
    let cache = model_cache?;
    let (provider_name, model_suffix) = active_model.split_once('/')?;
    cache
        .entries
        .get(provider_name)?
        .iter()
        .find(|m| m.id == model_suffix)
}

/// Builds the `Error` entry shown when a model is not confirmed to take a
/// kind of attachment.
///
/// Names the model and the kind, and points the user at the two ways out:
/// switch to a model that takes it, or mark this one capable via
/// `providers.toml` `model_info`.
fn blocked_error_entry(model_id: &str, kind: AttachmentKind) -> ChatEntry {
    let noun = kind.as_str();
    let adjective = match kind {
        AttachmentKind::Image => "vision-capable",
        AttachmentKind::Video | AttachmentKind::Audio => &format!("{noun}-capable"),
    };
    ChatEntry::error(format!(
        "{model_id} is not confirmed to support {noun} input, so this attachment was not sent. Switch to a {adjective} model, or mark it {noun}-capable via [[providers.model_info]] input_modalities in providers.toml."
    ))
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
    use jinn_provider::Attachment;

    fn entry_with_image() -> ChatEntry {
        let mut entry = ChatEntry::user("describe this");
        if let ChatEntryKind::User { attachments, .. } = &mut entry.kind {
            attachments.push(Attachment::image("image/png".to_owned(), vec![1, 2, 3]));
        }
        entry
    }

    /// A providers config with a single `sample` provider whose optional
    /// model_info row carries the given modalities.
    fn config_with_modalities(
        input_modalities: Option<Vec<String>>,
    ) -> jinn_provider_config::ProvidersConfig {
        let mut config = jinn_provider_config::ProvidersConfig {
            providers: std::collections::BTreeMap::new(),
            aliases: Vec::new(),
            default_provider: None,
            endpoint_defaults: Vec::new(),
        };
        config.providers.insert(
            "sample".to_owned(),
            jinn_provider_config::ProviderEntry {
                backend: "sample".to_owned(),
                models: vec!["sample".to_owned()],
                base_url: None,
                api_key_env: None,
                account: None,
                requires_key: false,
                extra_body: None,
                context_length: None,
                model_info: input_modalities.map_or_else(Vec::new, |m| {
                    vec![jinn_provider_config::ModelInfoEntry {
                        id: "sample".to_owned(),
                        context_length: None,
                        input_modalities: Some(m),
                        extra_body: None,
                    }]
                }),
            },
        );
        config
    }

    fn cache_with_image_modalities() -> jinn_provider_config::ModelCache {
        let mut entries = std::collections::HashMap::new();
        entries.insert(
            "ollama".to_owned(),
            vec![jinn_provider_config::ModelInfo {
                id: "llama3".to_owned(),
                context_length: Some(8192),
                input_modalities: {
                    let mut m = jinn_provider_config::InputModalities::text();
                    m.insert(jinn_provider_config::Modality::Image);
                    m
                },
                output_modalities: jinn_provider_config::OutputModalities::text(),
            }],
        );
        jinn_provider_config::ModelCache {
            entries,
            last_updated_at: None,
        }
    }

    fn cache_text_only() -> jinn_provider_config::ModelCache {
        let mut entries = std::collections::HashMap::new();
        entries.insert(
            "ollama".to_owned(),
            vec![jinn_provider_config::ModelInfo {
                id: "llama3".to_owned(),
                context_length: Some(8192),
                input_modalities: jinn_provider_config::InputModalities::text(),
                output_modalities: jinn_provider_config::OutputModalities::text(),
            }],
        );
        jinn_provider_config::ModelCache {
            entries,
            last_updated_at: None,
        }
    }

    #[rstest::rstest]
    #[test]
    fn gate_allows_model_confirmed_image_capable_via_cache() {
        // Given an overlaid cache entry with image modalities for the active model.
        let models_dev = ModelsDevData::new();
        let cache = cache_with_image_modalities();
        let entry = entry_with_image();

        // When gating with the cache populated.
        let result = attachment_gate(Some("ollama/llama3"), &entry, &models_dev, Some(&cache));

        // Then the attachment is allowed through.
        assert!(result.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn gate_blocks_model_marked_text_only_in_cache() {
        // Given an overlaid cache entry that is explicitly text-only.
        let models_dev = ModelsDevData::new();
        let cache = cache_text_only();
        let entry = entry_with_image();

        // When gating with the cache populated.
        let blocked = attachment_gate(Some("ollama/llama3"), &entry, &models_dev, Some(&cache))
            .expect("blocked");

        // Then an Error entry is produced.
        assert!(matches!(blocked.kind, ChatEntryKind::Error(_)));
    }

    #[rstest::rstest]
    #[test]
    fn gate_falls_back_to_models_dev_when_model_not_in_cache() {
        // Given an empty cache and a models.dev vision model.
        let models_dev = ModelsDevData::new();
        let cache = cache_text_only();
        let entry = entry_with_image();

        // When gating a model that is not in the cache.
        let result = attachment_gate(Some("ollama/other"), &entry, &models_dev, Some(&cache));

        // Then the models.dev fallback applies (unknown → blocked).
        assert!(result.is_some());
    }

    #[rstest::rstest]
    #[test]
    fn gate_blocks_unknown_model_with_no_cache_entry() {
        // Given no cache and no models.dev data.
        let models_dev = ModelsDevData::new();
        let entry = entry_with_image();

        // When gating an unknown model.
        let blocked = attachment_gate(Some("llama.cpp/my-model.gguf"), &entry, &models_dev, None)
            .expect("blocked");

        // Then the attachment is blocked.
        assert!(matches!(blocked.kind, ChatEntryKind::Error(_)));
    }

    /// The active-model modalities the config row declares, as the gate reads
    /// them, or `None` when nothing is declared.
    fn declared(config: &ProvidersConfig, model_id: &str) -> Option<BTreeSet<String>> {
        config_declared_modalities(config, Some(model_id))
    }

    #[rstest::rstest]
    #[test]
    fn config_row_declares_every_modality_it_lists() {
        // Given a providers config whose model_info row declares text, image, and audio.
        let config = config_with_modalities(Some(vec![
            "text".to_owned(),
            "image".to_owned(),
            "audio".to_owned(),
        ]));

        // When asking what sample/sample declares.
        let declared = declared(&config, "sample/sample").expect("a row");

        // Then every listed modality is declared — video is not.
        assert_eq!(
            declared,
            BTreeSet::from(["text".to_owned(), "image".to_owned(), "audio".to_owned()])
        );
    }

    #[rstest::rstest]
    #[test]
    fn config_declares_none_for_unmarked_model() {
        // Given a providers config with no model_info row for the model.
        let config = config_with_modalities(None);

        // When asking whether sample/sample declares anything.
        // Then there is no config answer (cache and models.dev still decide).
        assert_eq!(declared(&config, "sample/sample"), None);
    }

    #[rstest::rstest]
    #[test]
    fn config_declares_none_for_a_row_that_lists_nothing() {
        // Given a providers config whose model_info row lists no modalities.
        let config = config_with_modalities(Some(Vec::new()));

        // When asking what sample/sample declares.
        // Then it declares the empty set — present, and capable of no kind.
        assert_eq!(declared(&config, "sample/sample"), Some(BTreeSet::new()));
    }

    #[rstest::rstest]
    #[test]
    fn gate_resolves_path_shaped_model_id_from_cache() {
        // Given a cache entry whose model id is an absolute file path.
        let models_dev = ModelsDevData::new();
        let mut entries = std::collections::HashMap::new();
        entries.insert(
            "llama.cpp".to_owned(),
            vec![jinn_provider_config::ModelInfo {
                id: "/models/Qwen3-35B.gguf".to_owned(),
                context_length: Some(32768),
                input_modalities: {
                    let mut m = jinn_provider_config::InputModalities::text();
                    m.insert(jinn_provider_config::Modality::Image);
                    m
                },
                output_modalities: jinn_provider_config::OutputModalities::text(),
            }],
        );
        let cache = jinn_provider_config::ModelCache {
            entries,
            last_updated_at: None,
        };
        let entry = entry_with_image();

        // When gating with the full `provider/path/model.gguf` display form.
        let result = attachment_gate(
            Some("llama.cpp//models/Qwen3-35B.gguf"),
            &entry,
            &models_dev,
            Some(&cache),
        );

        // Then the path-shaped id resolves through the first-slash split.
        assert!(result.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn allows_text_only_entry_regardless_of_model() {
        // Given a text-only entry and a non-vision model.
        let models_dev = ModelsDevData::new();
        let entry = ChatEntry::user("hello");

        // When gating.
        // Then None is returned (no block).
        assert!(attachment_gate(Some("gpt-3.5-turbo"), &entry, &models_dev, None).is_none());
    }

    #[rstest::rstest]
    #[test]
    fn blocks_attachment_on_known_text_only_model() {
        // Given an image entry and a model known to lack image support.
        let mut models_dev = ModelsDevData::new();
        models_dev
            .image_support
            .insert("gpt-3.5-turbo".to_owned(), false);
        let entry = entry_with_image();

        // When gating.
        let blocked = attachment_gate(Some("gpt-3.5-turbo"), &entry, &models_dev, None);

        // Then an error entry is returned.
        assert!(blocked.is_some(), "expected a block error entry");
    }

    #[rstest::rstest]
    #[test]
    fn allows_attachment_on_vision_model() {
        // Given an image entry and a vision-capable model.
        let mut models_dev = ModelsDevData::new();
        models_dev.image_support.insert("gpt-4o".to_owned(), true);
        let entry = entry_with_image();

        // When gating.
        // Then None is returned (allowed).
        assert!(attachment_gate(Some("gpt-4o"), &entry, &models_dev, None).is_none());
    }

    #[rstest::rstest]
    #[test]
    fn blocks_attachment_on_unknown_model() {
        // Given an image entry and a model not in the reference data.
        let models_dev = ModelsDevData::new();
        let entry = entry_with_image();

        // When gating.
        let blocked = attachment_gate(Some("my-custom-llama"), &entry, &models_dev, None);

        // Then an error entry is returned (unknown models block, not allowed).
        assert!(
            blocked.is_some(),
            "unknown models must be blocked unless positively confirmed vision-capable"
        );
    }

    #[rstest::rstest]
    #[test]
    fn blocked_error_entry_names_model_and_points_at_providers_toml() {
        // Given an unknown model id.
        let models_dev = ModelsDevData::new();
        let entry = entry_with_image();

        // When gating.
        let blocked =
            attachment_gate(Some("my-custom-llama"), &entry, &models_dev, None).expect("blocked");

        // Then the Error entry text names the model id AND points at providers.toml model_info.
        let text = match &blocked.kind {
            ChatEntryKind::Error(t) => t.clone(),
            _ => panic!("expected an Error entry"),
        };
        assert!(
            text.contains("my-custom-llama"),
            "must name the model id: {text}"
        );
        assert!(
            text.contains("providers.toml"),
            "must point the user at providers.toml model_info: {text}"
        );
    }

    fn entry_with(attachment: Attachment) -> ChatEntry {
        ChatEntry::user_with_attachments("here", vec![attachment])
    }

    /// A cache whose one model declares exactly the modalities named.
    fn cache_with(entries: &[Modality]) -> ModelCache {
        let mut modalities = jinn_provider_config::InputModalities::text();
        for m in entries {
            modalities.insert(*m);
        }
        let mut map = std::collections::HashMap::new();
        map.insert(
            "ollama".to_owned(),
            vec![jinn_provider_config::ModelInfo {
                id: "llama3".to_owned(),
                context_length: Some(8192),
                input_modalities: modalities,
                output_modalities: jinn_provider_config::OutputModalities::text(),
            }],
        );
        ModelCache {
            entries: map,
            last_updated_at: None,
        }
    }

    #[rstest::rstest]
    #[case(Attachment::video("video/webm".to_owned(), vec![1], Some(1_000)), "video")]
    #[case(Attachment::audio("audio/webm".to_owned(), vec![1], Some(1_000)), "audio")]
    fn gate_blocks_a_clip_on_a_model_that_lacks_its_modality(
        #[case] clip: Attachment,
        #[case] noun: &str,
    ) {
        // Given a cache entry that declares text and image only, and a clip.
        let models_dev = ModelsDevData::new();
        let cache = cache_with(&[Modality::Image]);
        let entry = entry_with(clip);

        // When gating.
        let blocked = attachment_gate(Some("ollama/llama3"), &entry, &models_dev, Some(&cache))
            .expect("blocked");

        // Then the Error entry names the kind and the model, and the fix.
        let text = match &blocked.kind {
            ChatEntryKind::Error(t) => t.clone(),
            _ => panic!("expected an Error entry"),
        };
        assert!(text.contains(&format!("support {noun} input")), "{text}");
        assert!(text.contains("ollama/llama3"), "{text}");
        assert!(text.contains("providers.toml"), "{text}");
    }

    #[rstest::rstest]
    #[case(Attachment::video("video/webm".to_owned(), vec![1], Some(1_000)), Modality::Video)]
    #[case(Attachment::audio("audio/wav".to_owned(), vec![1], Some(1_000)), Modality::Audio)]
    fn gate_allows_a_clip_on_a_model_that_declares_its_modality(
        #[case] clip: Attachment,
        #[case] modality: Modality,
    ) {
        // Given a cache entry that declares the clip's modality.
        let models_dev = ModelsDevData::new();
        let cache = cache_with(&[modality]);
        let entry = entry_with(clip);

        // When gating.
        // Then the clip is allowed through.
        assert!(
            attachment_gate(Some("ollama/llama3"), &entry, &models_dev, Some(&cache)).is_none()
        );
    }

    #[rstest::rstest]
    #[test]
    fn gate_blocks_a_video_on_a_vision_only_model_even_with_an_image_beside_it() {
        // Given a cache entry that declares text and image, and an entry
        // carrying both an image and a video.
        let models_dev = ModelsDevData::new();
        let cache = cache_with(&[Modality::Image]);
        let entry = ChatEntry::user_with_attachments(
            "both",
            vec![
                Attachment::image("image/png".to_owned(), vec![1]),
                Attachment::video("video/mp4".to_owned(), vec![2], Some(1_000)),
            ],
        );

        // When gating.
        let blocked = attachment_gate(Some("ollama/llama3"), &entry, &models_dev, Some(&cache))
            .expect("blocked");

        // Then the block names the video, not the image the model does take.
        let text = match &blocked.kind {
            ChatEntryKind::Error(t) => t.clone(),
            _ => panic!("expected an Error entry"),
        };
        assert!(text.contains("support video input"), "{text}");
    }

    #[rstest::rstest]
    #[test]
    fn gate_blocks_a_clip_on_an_unknown_model() {
        // Given an audio clip and a model neither the cache nor models.dev knows.
        let models_dev = ModelsDevData::new();
        let entry = entry_with(Attachment::audio("audio/ogg".to_owned(), vec![1], None));

        // When gating.
        let blocked =
            attachment_gate(Some("my-custom/llm"), &entry, &models_dev, None).expect("blocked");

        // Then the clip is blocked — unknown models block, for every kind.
        assert!(matches!(blocked.kind, ChatEntryKind::Error(_)));
    }

    #[rstest::rstest]
    #[test]
    fn gate_reads_a_clips_modality_from_models_dev_when_the_cache_is_silent() {
        // Given a models.dev that lists audio for a model the cache does not carry.
        let mut models_dev = ModelsDevData::new();
        models_dev.input_support.insert(
            "whisper".to_owned(),
            vec!["text".to_owned(), "audio".to_owned()],
        );
        let entry = entry_with(Attachment::audio("audio/wav".to_owned(), vec![1], None));

        // When gating with a cache that lacks the model.
        // Then the audio clip is allowed through by the reference data.
        assert!(
            attachment_gate(
                Some("openai/whisper"),
                &entry,
                &models_dev,
                Some(&cache_text_only())
            )
            .is_none()
        );
    }

    #[rstest::rstest]
    #[test]
    fn allows_attachment_when_no_provider_configured() {
        // Given an image entry and no configured model.
        let models_dev = ModelsDevData::new();
        let entry = entry_with_image();

        // When gating.
        // Then None is returned (no provider → no-op dispatch).
        assert!(attachment_gate(None, &entry, &models_dev, None).is_none());
    }
}
