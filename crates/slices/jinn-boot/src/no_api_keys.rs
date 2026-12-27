//! Startup guidance for a missing provider configuration.

use jinn_kernel::protocol::ChatEntry;

/// The guidance entry shown when no provider has a credential.
///
/// `signed_in` names the providers an account is signed in to, so a user
/// who has only signed in is not told to create a `.env`. Names the
/// `providers.toml` whose comments document the backends. Built as a
/// transient entry so it is excluded from LLM context.
pub fn no_api_keys_msg(signed_in: &[&str]) -> ChatEntry {
    let config_path = jinn_provider_config::config_path().to_string();
    let content = if signed_in.is_empty() {
        format!(
            "\
**No API keys found**

\
Create a `.env` file in your working directory with your API keys, or run `jinn auth login openai` to use your ChatGPT subscription.
\
See `{config_path}` for available providers and environment variables."
        )
    } else {
        let providers = signed_in.join(", ");
        format!(
            "\
**No API keys found**

\
You are signed in to {providers}. Add a block for it to `providers.toml`:
\
```toml
[providers.chatgpt]
backend = \"openai-sub\"
account = \"<the label you signed in as>\"
```
\
Or create a `.env` file in your working directory with API keys for other providers.
\
See `{config_path}` for available providers and environment variables."
        )
    };
    ChatEntry::transient(content)
}

#[cfg(test)]
mod tests {
    use super::no_api_keys_msg;
    use jinn_kernel::protocol::ChatEntryKind;

    #[rstest::rstest]
    fn no_api_keys_msg_is_transient_entry() {
        // Given the message builder.
        // When creating the no-api-keys message.
        let entry = no_api_keys_msg(&[]);

        // Then it is a Transient entry.
        assert!(matches!(entry.kind, ChatEntryKind::Transient(_)));
    }

    #[rstest::rstest]
    fn no_api_keys_msg_contains_guidance() {
        // Given the message builder.
        // When creating the no-api-keys message and reading its text.
        let entry = no_api_keys_msg(&[]);
        let text = entry.text();

        // Then it mentions guidance keywords.
        assert!(text.contains("No API keys found"), "should mention header");
        assert!(text.contains(".env"), "should mention .env");
        assert!(
            text.contains("providers.toml"),
            "should mention providers.toml"
        );
    }

    #[rstest::rstest]
    fn a_signed_in_user_is_shown_the_block_to_add_not_a_dot_env() {
        // Given a user signed in to openai and nothing else.
        // When building the guidance.
        let text = no_api_keys_msg(&["openai"]).text();

        // Then it names the signed-in provider and the block, and does not lead with .env.
        assert!(text.contains("signed in to openai"), "{text}");
        assert!(text.contains("openai-sub"), "{text}");
        assert!(text.contains("account ="), "{text}");
        assert!(!text.contains("Create a `.env`"), "{text}");
    }
}
