//! Freehand transcript export — the assembled conversation history written
//! to `transcript.json` in the provider's native wire format.
//!
//! The file is the message array the request sends, minus the harness-owned
//! system prompt: a bare JSON array of Chat-Completions message objects
//! with no envelope. It is produced by the same wire mapping the request
//! builder uses ([`jinn_provider::history_to_wire_json`]),
//! so the file cannot drift from what the model receives.
//!
//! The writer returns the exact serialized text alongside the SHA-256 of
//! its bytes. The hash lets the next continuation tell "the model edited
//! it" from "jinn wrote it"; the text lets a rejected edit be reverted by
//! rewriting what jinn last wrote, byte for byte.

use std::path::Path;

use jinn_provider::{Backend, LlmMessage};
use sha2::Digest as _;

use crate::transcript_import::TranscriptError;

/// The file name the Freehand transcript is written to, in the session's
/// working directory.
pub const TRANSCRIPT_FILE_NAME: &str = "transcript.json";

/// Where a session's transcript lives: `transcript.json` at the root of
/// its working directory. The directory is the session's `cwd`, so the
/// model finds the file with a short, predictable path.
///
/// # Errors
///
/// Returns a `PathError` when the join is refused (it cannot be for a bare
/// file name, but the marked-path API is fallible and is not papered over).
pub fn transcript_path(
    cwd: &marked_path::MarkedPathBuf<marked_path::Absolute>,
) -> Result<marked_path::MarkedPathBuf<marked_path::Absolute>, marked_path::PathError> {
    cwd.join(TRANSCRIPT_FILE_NAME)
}

/// One export: the serialized message array and the hash of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptExport {
    /// The exact text written to the file.
    pub text: String,
    /// Lowercase hex SHA-256 of `text`'s UTF-8 bytes.
    pub hash: String,
}

/// Serializes the assembled history into the wire-format message array.
///
/// The system prompt is deliberately not a parameter: it never enters the
/// file, so there is no editable copy of anything the harness regenerates
/// each turn.
#[must_use]
pub fn serialize_history(messages: &[LlmMessage]) -> TranscriptExport {
    let wire = jinn_provider::history_to_wire_json(messages);
    let text = serde_json::to_string_pretty(&wire).unwrap_or_else(|error| {
        // `Value` is always serializable; the only failure is a writer
        // error on an in-memory string, which cannot happen.
        tracing::error!(%error, "transcript serialization failed");
        "[]".to_owned()
    });
    TranscriptExport {
        hash: hash_text(&text),
        text,
    }
}

/// SHA-256 of the text's UTF-8 bytes, as lowercase hex.
#[must_use]
pub fn hash_text(text: &str) -> String {
    hash_bytes(text.as_bytes())
}

/// SHA-256 of the bytes, as lowercase hex.
#[must_use]
pub fn hash_bytes(bytes: &[u8]) -> String {
    let digest = sha2::Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
    }
    hex
}

/// Writes the export to `path` atomically: the text lands in a sibling
/// temp file first and is renamed over the target, so a reader never sees a
/// half-written array. The temp file is `transcript.json.tmp`.
///
/// # Errors
///
/// Returns [`TranscriptError::Io`] when the temp file cannot be written or
/// the rename fails; the previous file, if any, is left in place.
pub fn write_transcript<P: AsRef<Path>>(
    path: P,
    export: &TranscriptExport,
) -> Result<(), TranscriptError> {
    let path = path.as_ref();
    let temp = path.with_file_name(format!("{TRANSCRIPT_FILE_NAME}.tmp"));
    std::fs::write(&temp, &export.text).map_err(|error| TranscriptError::Io {
        path: temp.to_string_lossy().into_owned(),
        message: error.to_string(),
    })?;
    std::fs::rename(&temp, path).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        TranscriptError::Io {
            path: path.to_string_lossy().into_owned(),
            message: error.to_string(),
        }
    })
}

/// Re-computes the hash of a file's current bytes, or `None` when it does
/// not exist. Any other read error is surfaced to the caller as the
/// reason the edit was rejected.
///
/// # Errors
///
/// Returns [`TranscriptError::Io`] when the file exists but cannot be read.
pub fn read_transcript<P: AsRef<Path>>(
    path: P,
) -> Result<Option<TranscriptExport>, TranscriptError> {
    let path = path.as_ref();
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(TranscriptExport {
            hash: hash_text(&text),
            text,
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(TranscriptError::Io {
            path: path.to_string_lossy().into_owned(),
            message: error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use jinn_core_types::Attachment;
    use marked_path::MarkedPathAccess as _;

    use super::*;

    fn user(text: &str) -> LlmMessage {
        LlmMessage::User {
            content: text.to_owned(),
            attachments: Vec::new(),
        }
    }

    fn assistant(text: &str) -> LlmMessage {
        LlmMessage::Assistant {
            content: text.to_owned(),
            tool_calls: None,
        }
    }

    fn tool_call(id: &str) -> jinn_core_types::ToolCall {
        jinn_core_types::ToolCall::new(
            id.into(),
            "bash".to_owned(),
            r#"{"command":"ls"}"#.to_owned(),
        )
    }

    fn tool(id: &str, content: &str, attachments: Vec<Attachment>) -> LlmMessage {
        LlmMessage::Tool {
            tool_call_id: id.into(),
            name: "bash".to_owned(),
            content: content.to_owned(),
            attachments,
        }
    }

    /// A scratch directory and the transcript path inside it. The caller
    /// binds the directory too: it is removed when the guard drops.
    fn temp_path() -> (
        jinn_testutil::JinnTempDir,
        marked_path::MarkedPathBuf<marked_path::Absolute>,
    ) {
        let dir = jinn_testutil::tempdir();
        let path = transcript_path(&dir.path).expect("a bare file name joins");
        (dir, path)
    }

    #[rstest::rstest]
    fn export_is_a_bare_json_array_with_no_envelope() {
        // Given a short history.
        let messages = vec![user("hello"), assistant("hi")];

        // When serializing it.
        let export = serialize_history(&messages);

        // Then the text parses as an array whose elements are messages.
        let parsed: serde_json::Value = serde_json::from_str(&export.text).expect("valid JSON");
        assert!(parsed.is_array());
    }

    #[rstest::rstest]
    fn export_matches_the_request_wire_bytes() {
        // Given a history with every message kind the request can carry.
        let messages = vec![
            user("hello"),
            LlmMessage::Assistant {
                content: String::new(),
                tool_calls: Some(vec![tool_call("call-1")]),
            },
            tool("call-1", "ok", Vec::new()),
            assistant("done"),
        ];

        // When serializing it.
        let export = serialize_history(&messages);

        // Then each element equals what the request builder produces for it.
        let wire = jinn_provider::history_to_wire_json(&messages);
        let parsed: Vec<serde_json::Value> =
            serde_json::from_str(&export.text).expect("valid JSON");
        assert_eq!(parsed, wire);
    }

    #[rstest::rstest]
    fn export_of_a_tool_result_with_an_image_emits_two_objects() {
        // Given a tool result carrying one image.
        let messages = vec![
            LlmMessage::Assistant {
                content: String::new(),
                tool_calls: Some(vec![tool_call("call-1")]),
            },
            tool(
                "call-1",
                "ok",
                vec![Attachment::image("image/png".to_owned(), vec![1, 2, 3])],
            ),
        ];

        // When serializing it.
        let export = serialize_history(&messages);

        // Then the result expands to the `tool` message plus the synthesized
        // image-carrying user turn.
        let parsed: Vec<serde_json::Value> =
            serde_json::from_str(&export.text).expect("valid JSON");
        let roles: Vec<&str> = parsed
            .iter()
            .filter_map(|m| m.get("role").and_then(serde_json::Value::as_str))
            .collect();
        assert_eq!(roles, ["assistant", "tool", "user"]);
    }

    #[rstest::rstest]
    fn export_never_carries_a_system_message() {
        // Given a history.
        let messages = vec![user("hello"), assistant("hi")];

        // When serializing it.
        let export = serialize_history(&messages);

        // Then no element has the system role: the system prompt is never
        // in the file.
        let parsed: Vec<serde_json::Value> =
            serde_json::from_str(&export.text).expect("valid JSON");
        assert!(
            parsed
                .iter()
                .all(|m| m.get("role").and_then(serde_json::Value::as_str) != Some("system"))
        );
    }

    #[rstest::rstest]
    fn export_hash_is_the_hash_of_the_written_bytes() {
        // Given a history and its export.
        let export = serialize_history(&[user("hello")]);
        let (_dir, path) = temp_path();

        // When writing it and hashing the file's bytes independently.
        write_transcript(&path, &export).expect("write succeeds");
        let on_disk = std::fs::read(&path).expect("file exists");

        // Then the recorded hash matches the bytes on disk.
        assert_eq!(export.hash, hash_bytes(&on_disk));
    }

    #[rstest::rstest]
    fn identical_histories_yield_identical_hashes() {
        // Given two exports of the same history.
        let first = serialize_history(&[user("hello"), assistant("hi")]);
        let second = serialize_history(&[user("hello"), assistant("hi")]);

        // When comparing them.
        // Then text and hash are identical.
        assert_eq!(first, second);
    }

    #[rstest::rstest]
    fn an_edited_file_has_a_different_hash_than_the_export() {
        // Given an export written to disk.
        let export = serialize_history(&[user("hello")]);
        let (_dir, path) = temp_path();
        write_transcript(&path, &export).expect("write succeeds");

        // When the file is edited on disk.
        std::fs::write(&path, "[{\"role\":\"user\",\"content\":\"edited\"}]").expect("edit lands");

        // Then reading it back yields a hash that differs from the export's.
        let current = read_transcript(&path).expect("readable").expect("exists");
        assert_ne!(current.hash, export.hash);
    }

    #[rstest::rstest]
    fn write_is_atomic_and_leaves_no_temp_file() {
        // Given an export.
        let export = serialize_history(&[user("hello")]);
        let (_dir, path) = temp_path();

        // When writing it.
        write_transcript(&path, &export).expect("write succeeds");

        // Then only the target exists; the temp file was renamed away.
        let temp = Path::new(path.as_ref()).with_file_name(format!("{TRANSCRIPT_FILE_NAME}.tmp"));
        assert!(Path::new(path.as_ref()).exists());
        assert!(!temp.exists());
    }

    #[rstest::rstest]
    fn reading_a_missing_file_is_none_not_an_error() {
        // Given a path nothing was written to.
        let (_dir, path) = temp_path();

        // When reading it.
        let result = read_transcript(&path);

        // Then the result is Ok(None).
        assert!(matches!(result, Ok(None)));
    }

    #[rstest::rstest]
    fn export_carries_the_footer_inside_the_tool_content() {
        // Given a decorated continuation: the footer sits inside the tool
        // result, exactly as the dispatch would publish it.
        let mut messages = vec![
            user("run it"),
            LlmMessage::Assistant {
                content: String::new(),
                tool_calls: Some(vec![jinn_core_types::ToolCall::new(
                    "c1".into(),
                    "bash".to_owned(),
                    "{}".to_owned(),
                )]),
            },
            tool("c1", "ok", Vec::new()),
        ];
        crate::status_footer_decoration::decorate_status_footer(&mut messages, "turn 2 | ...");

        // When serializing for the file.
        let export = serialize_history(&messages);

        // Then the last tool object's content is the decorated one, and the
        // file holds no separate footer message.
        let wire: serde_json::Value = serde_json::from_str(&export.text).expect("json");
        let tools: Vec<&serde_json::Value> = wire
            .as_array()
            .expect("an array")
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(
            tools.last().expect("a tool")["content"],
            "ok\n\n<harness>\nturn 2 | ...\n</harness>"
        );
        assert_eq!(wire.as_array().map(Vec::len), Some(3));
    }
    /// A registry with one provider block on `backend`, serving `model`.
    fn registry_with(backend: &str, model: &str) -> jinn_provider_config::ProviderRegistryService {
        use jinn_provider_config::{AliasEntry, ProviderEntry, ProvidersConfig};
        let config = ProvidersConfig {
            providers: std::collections::BTreeMap::from([(
                "p".to_owned(),
                ProviderEntry {
                    backend: backend.to_owned(),
                    models: vec![model.to_owned()],
                    base_url: Some("http://localhost:1/v1".to_owned()),
                    api_key_env: None,
                    account: (backend == "openai-sub").then(|| "me".to_owned()),
                    requires_key: false,
                    extra_body: None,
                    context_length: None,
                    model_info: Vec::new(),
                },
            )]),
            aliases: Vec::<AliasEntry>::new(),
            default_provider: None,
            endpoint_defaults: Vec::new(),
        };
        let registry =
            jinn_provider_config::ProviderRegistry::from_config(config).expect("a registry");
        jinn_provider_config::ProviderRegistryService::new(registry)
    }

    #[rstest::rstest]
    #[case("openrouter", true)]
    #[case("openai-compat", true)]
    #[case("openai-api", false)]
    #[case("openai-sub", false)]
    fn a_model_uses_the_transcript_only_on_the_chat_wire(
        #[case] backend: &str,
        #[case] uses: bool,
    ) {
        // Given a registry with one provider on the backend.
        let registry = registry_with(backend, "m");

        // When asking whether its model uses the transcript.
        let got = backend_uses_transcript(Some("p/m"), &registry);

        // Then only the Chat Completions backends do.
        assert_eq!(got, uses);
    }

    #[rstest::rstest]
    fn freehand_refusal_names_the_responses_model_and_both_fixes() {
        // Given a registry with a provider on the Responses backend.
        let registry = registry_with("openai-sub", "gpt-5");

        // When asking for the refusal.
        let reason = freehand_refusal(Some("p/gpt-5"), &registry).expect("a refusal");

        // Then it names the backend and both fixes.
        assert!(reason.contains("OpenAI Responses"));
        assert!(reason.contains("p/gpt-5"));
        assert!(reason.to_lowercase().contains("template"));
        assert!(reason.to_lowercase().contains("model"));
    }

    #[rstest::rstest]
    #[case("openrouter")]
    #[case("openai-compat")]
    fn freehand_is_not_refused_on_the_chat_wire(#[case] backend: &str) {
        // Given a registry with a provider on a Chat Completions backend.
        let registry = registry_with(backend, "m");

        // When asking for the refusal.
        let reason = freehand_refusal(Some("p/m"), &registry);

        // Then there is none.
        assert!(reason.is_none());
    }

    /// A key set over an empty sign-in store: nobody is signed in.
    ///
    /// The store's directory comes back with the keys, and the caller
    /// binds it: the store writes `auth.json` on every save, and a save
    /// after the directory dropped re-creates it with no owner — the
    /// leak this fixture once had.
    fn unsigned_keys() -> (jinn_testutil::JinnTempDir, jinn_provider_config::ApiKeys) {
        let dir = jinn_testutil::tempdir();
        let store = std::sync::Arc::new(
            jinn_auth::CredentialStore::open_at(&dir.path.as_path().join("auth.json"))
                .expect("an absolute path"),
        );
        (
            dir,
            jinn_provider_config::ApiKeys::new().with_sign_in_store(store),
        )
    }

    /// The same keys, with account `me` signed in to openai.
    fn signed_in_keys() -> (jinn_testutil::JinnTempDir, jinn_provider_config::ApiKeys) {
        let (dir, keys) = unsigned_keys();
        keys.sign_in_store()
            .expect("a store")
            .save(
                "openai",
                &jinn_auth::Account {
                    label: "me".to_owned(),
                    client_id: "c".to_owned(),
                    subject: "s".to_owned(),
                    email: Some("me@example.com".to_owned()),
                    id_token: jinn_auth::secret::Secret::new("i".to_owned()),
                    access_token: jinn_auth::secret::Secret::new("a".to_owned()),
                    refresh_token: jinn_auth::secret::Secret::new("r".to_owned()),
                    expires_at: jiff::Timestamp::now().as_second() + 3600,
                    saved_at: 1,
                    scopes: vec!["openid".to_owned()],
                },
            )
            .expect("save");
        (dir, keys)
    }

    #[rstest::rstest]
    fn sign_in_refusal_names_the_account_the_model_and_the_fix() {
        // Given a sign-in model and nobody signed in.
        let registry = registry_with("openai-sub", "gpt-5");
        let (_dir, keys) = unsigned_keys();

        // When asking for the refusal.
        let reason = sign_in_refusal(Some("p/gpt-5"), &registry, &keys).expect("a refusal");

        // Then it names the account, the model, and the command.
        assert!(reason.contains("me"), "{reason}");
        assert!(reason.contains("p/gpt-5"), "{reason}");
        assert!(reason.contains("jinn auth login openai"), "{reason}");
    }

    #[rstest::rstest]
    fn sign_in_refusal_is_none_once_the_account_is_signed_in() {
        // Given a sign-in model and its account signed in.
        let registry = registry_with("openai-sub", "gpt-5");
        let (_dir, keys) = signed_in_keys();

        // When asking for the refusal.
        let reason = sign_in_refusal(Some("p/gpt-5"), &registry, &keys);

        // Then there is none.
        assert!(reason.is_none());
    }

    #[rstest::rstest]
    #[case("openai-api")]
    #[case("openrouter")]
    #[case("openai-compat")]
    fn sign_in_refusal_is_none_for_a_key_backend(#[case] backend: &str) {
        // Given a model on an API-key backend, and nobody signed in.
        let registry = registry_with(backend, "m");
        let (_dir, keys) = unsigned_keys();

        // When asking for the refusal.
        let reason = sign_in_refusal(Some("p/m"), &registry, &keys);

        // Then there is none: a key backend never asks for a sign-in.
        assert!(reason.is_none());
    }

    #[rstest::rstest]
    fn sign_in_refusal_is_none_with_no_model() {
        // Given no model selected.
        let registry = registry_with("openai-sub", "gpt-5");
        let (_dir, keys) = unsigned_keys();

        // When asking for the refusal.
        let reason = sign_in_refusal(None, &registry, &keys);

        // Then there is none: nothing to refuse.
        assert!(reason.is_none());
    }

    #[rstest::rstest]
    fn freehand_refusal_is_none_with_no_model() {
        // Given a registry and no model selected.
        let registry = registry_with("openai-sub", "gpt-5");

        // When asking for the refusal.
        let reason = freehand_refusal(None, &registry);

        // Then there is none: nothing to refuse.
        assert!(reason.is_none());
    }
}

/// What one pre-dispatch export produced, for the caller to record on the
/// session: the hash of the bytes written, the text (so a rejected edit can
/// be reverted byte for byte), and the history slice the file stood for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedTranscript {
    /// SHA-256 of the bytes written, as lowercase hex.
    pub hash: String,
    /// The exact text written to the file.
    pub text: SerialString,
    /// The history slice the export stood for.
    pub span: jinn_session_state::TranscriptSpan,
}

/// The serialized text, as a newtype so a caller cannot pass an edited
/// file's contents where the last export belongs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialString(pub String);

/// Serializes `messages` and writes them to `<cwd>/transcript.json`, if the
/// dispatch is eligible: the session is in Freehand mode and the model goes
/// through the OpenAI-compatible adapter. Returns `None` (and writes
/// nothing) when either does not hold.
///
/// The write happens *before* the provider request, so the file already
/// contains the assistant turn whose tool call is about to run — the model
/// editing it mid-command sees its own pending call.
///
/// # Errors
///
/// Returns [`TranscriptError::Io`] when the file cannot be written.
pub fn stage_transcript(
    history: &[jinn_core_types::ChatEntry],
    messages: &[LlmMessage],
    cwd: &marked_path::MarkedPathBuf<marked_path::Absolute>,
    freehand: bool,
    model: Option<&str>,
    registry: &jinn_provider_config::ProviderRegistryService,
) -> Result<Option<StagedTranscript>, TranscriptError> {
    if !freehand || !backend_uses_transcript(model, registry) {
        return Ok(None);
    }
    let export = serialize_history(messages);
    let path = transcript_path(cwd).map_err(|error| TranscriptError::Io {
        path: cwd.to_string(),
        message: error.to_string(),
    })?;
    write_transcript(path.as_ref(), &export)?;
    Ok(Some(StagedTranscript {
        hash: export.hash,
        text: SerialString(export.text),
        span: jinn_session_state::exported_span(history),
    }))
}

/// Whether a dispatch to `model` goes through the OpenAI-compatible adapter,
/// whose wire format the transcript is written in.
///
/// Freehand stays on the Chat Completions wire alone, so a model is
/// eligible when its backend speaks it: OpenRouter and `openai-compat` do,
/// the two OpenAI Responses backends do not. A `None` model (no provider configured),
/// or one whose backend string does not parse, never is.
pub fn backend_uses_transcript(
    model: Option<&str>,
    registry: &jinn_provider_config::ProviderRegistryService,
) -> bool {
    let Some(model) = model else {
        return false;
    };
    registry
        .get(&jinn_provider_config::ProviderId::new(model.to_owned()))
        .is_some_and(|provider| {
            matches!(
                provider.backend.parse::<Backend>(),
                Ok(Backend::OpenRouter | Backend::OpenAiCompat)
            )
        })
}

/// The reason a dispatch to `model` is refused for want of a sign-in, when
/// it is.
///
/// A model on the sign-in backend is refused by name when its block's
/// account has no saved credential: nothing has been sent, and the fix is
/// one command. Returns `None` for every model that can be dispatched, so
/// the caller goes on. A lapsed credential has already been cleared by the
/// time this is called, so it reads as not signed in.
pub fn sign_in_refusal(
    model: Option<&str>,
    registry: &jinn_provider_config::ProviderRegistryService,
    api_keys: &jinn_provider_config::ApiKeys,
) -> Option<String> {
    let model = model?;
    let provider = registry.get(&jinn_provider_config::ProviderId::new(model.to_owned()))?;
    if provider.backend != jinn_provider_config::SIGN_IN_BACKEND {
        return None;
    }
    let label = provider.account.as_deref().unwrap_or("");
    if api_keys.is_signed_in(jinn_provider_config::OAUTH_PROVIDER, label) {
        return None;
    }
    Some(format!(
        "{label} is not signed in to OpenAI (model {model}). Run `jinn auth login openai` and send again."
    ))
}

/// The reason a Freehand dispatch to `model` is refused, when it is.
///
/// A model on the Responses backend is refused by name: the transcript is
/// chat-shaped, and the Responses wire would not read it. Returns `None`
/// for every model that Freehand can serve, so the caller dispatches.
pub fn freehand_refusal(
    model: Option<&str>,
    registry: &jinn_provider_config::ProviderRegistryService,
) -> Option<String> {
    let model = model?;
    let provider = registry.get(&jinn_provider_config::ProviderId::new(model.to_owned()))?;
    match provider.backend.parse::<Backend>() {
        Ok(Backend::OpenAiApi | Backend::OpenAiSub) => Some(format!(
            "Freehand is unavailable on OpenAI Responses backends (model {model}). Switch to a template without self-edit, or switch to a model on the OpenAI-compatible backend."
        )),
        _ => None,
    }
}
