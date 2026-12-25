//! Startup notice for provider blocks the registry did not load.
//!
//! A block whose `backend` does not parse is skipped so that one stale entry
//! cannot take every working provider down with it. That skip must not be
//! silent: a user who sees their model vanish deserves to be told which block
//! went and why, in the chat, once at startup.

use jinn_kernel::protocol::ChatEntry;
use jinn_provider_config::SkippedProvider;

/// The notice naming every skipped block, or `None` when nothing was skipped.
///
/// Blocks are grouped by backend so a file with many stale entries reads as
/// one line per cause. Built as a transient entry so it is excluded from LLM
/// context.
#[must_use]
pub fn skipped_providers_msg(skipped: &[SkippedProvider]) -> Option<ChatEntry> {
    if skipped.is_empty() {
        return None;
    }
    let config_path = jinn_provider_config::config_path();

    let mut lines: Vec<String> = Vec::new();
    for backend in backends_in_order(skipped) {
        let names = skipped
            .iter()
            .filter(|s| s.backend == backend)
            .map(|s| format!("`{}`", s.name))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("- {names} (backend `{backend}`)"));
    }

    let content = format!(
        "**Some providers were not loaded**\n\n\
         These blocks in `{config_path}` name a backend jinn no longer has, \
         and were skipped. Models under them cannot be used until the block \
         is fixed or removed:\n{} ",
        lines.join("\n")
    );
    Some(ChatEntry::transient(content))
}

/// The distinct backends among the skipped blocks, in first-seen order.
fn backends_in_order(skipped: &[SkippedProvider]) -> Vec<&str> {
    let mut seen: Vec<&str> = Vec::new();
    for backend in skipped.iter().map(|s| s.backend.as_str()) {
        if !seen.contains(&backend) {
            seen.push(backend);
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "test code asserts with expect for clear failure messages"
    )]
    use super::skipped_providers_msg;
    use jinn_kernel::protocol::ChatEntryKind;
    use jinn_provider_config::SkippedProvider;

    fn skipped(name: &str, backend: &str) -> SkippedProvider {
        SkippedProvider {
            name: name.to_owned(),
            backend: backend.to_owned(),
        }
    }

    #[rstest::rstest]
    #[test]
    fn nothing_skipped_yields_no_notice() {
        // Given no skipped blocks.
        // When building the notice.
        let entry = skipped_providers_msg(&[]);

        // Then there is none.
        assert!(entry.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn the_notice_is_transient() {
        // Given one skipped block.
        // When building the notice.
        let entry = skipped_providers_msg(&[skipped("anthropic", "anthropic")]).expect("a notice");

        // Then it is a Transient entry, so it never reaches the model.
        assert!(matches!(entry.kind, ChatEntryKind::Transient(_)));
    }

    #[rstest::rstest]
    #[test]
    fn the_notice_names_the_block_and_its_backend() {
        // Given one skipped block.
        // When building the notice and reading its text.
        let entry = skipped_providers_msg(&[skipped("anthropic", "anthropic")]).expect("a notice");

        // Then both the block name and the backend string appear.
        let text = entry.text();
        assert!(text.contains("`anthropic` (backend `anthropic`)"), "{text}");
    }

    #[rstest::rstest]
    #[test]
    fn blocks_on_the_same_backend_share_a_line() {
        // Given two blocks skipped for the same reason.
        let skipped = [
            skipped("google", "google"),
            skipped("anthropic", "anthropic"),
            skipped("claude", "anthropic"),
        ];

        // When building the notice.
        let text = skipped_providers_msg(&skipped).expect("a notice").text();

        // Then the two same-backend blocks are listed together.
        assert!(
            text.contains("`anthropic`, `claude` (backend `anthropic`)"),
            "{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_notice_names_the_blocks_file_and_the_consequence() {
        // Given one skipped block.
        // When building the notice.
        let text = skipped_providers_msg(&[skipped("acme", "acme")])
            .expect("a notice")
            .text();

        // Then it says where the block lives and what the skip costs, so the
        // user knows what to look at without being told how to edit it.
        let config_path = jinn_provider_config::config_path().to_string();
        assert!(
            text.contains(&config_path) && text.contains("cannot be used"),
            "{text}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_notice_recommends_no_fix() {
        // Given one skipped block.
        // When building the notice.
        let text = skipped_providers_msg(&[skipped("acme", "acme")])
            .expect("a notice")
            .text();

        // Then no backend or field is offered as the repair: the notice
        // reports the skip, and the fix is the user's to choose.
        assert!(
            !text.contains("openai-compat") && !text.contains("base_url"),
            "{text}"
        );
    }
}
