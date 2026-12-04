//! The `self_edit` slot: the transcript contract a self-editing session rides.
//!
//! A session self-edits when its selected system template renders this slot.
//! The slot is harness-authored runtime description — the file the framework
//! writes, the rule that an edit replaces what gets sent, how to view an
//! image, and the status line the model reads after each turn. It carries no
//! identity: who the model is belongs to the persona slot, which a
//! self-editing template does not place.
//!
//! The two placeholders are substituted here, not by the template engine, so
//! a template author never sees a wire-format detail.

use error_stack::{Report, ResultExt};
use marked_path::{Absolute, MarkedPathBuf};
use wherror::Error;

/// The wire content-part type an image rides as, for OpenAI-compatible APIs.
pub const IMAGE_PART: &str = "image_url";

static CONTRACT: &str = "You run inside a minimal framework: one loop that sends this conversation to you, executes the tools you call, and appends their results. Nothing else is decided for you. How you approach the task, how you use your context, and so on are all yours to manage. We do not restrict how you complete the task; your goal is to complete it as efficiently and accurately as possible, giving it your best effort.\n\nTool: bash.\n\nYour editable context is stored in {transcript_path}. The framework writes it after every turn. You can edit it to remove, shorten or reorganize anything; if the file changes, your version is what gets sent next. Good context management should reduce overhead and remove irrelevant information from the context so you can stay more focused and do better work. To view an image, add it as {image_part} to {transcript_path}; you will see it on the next turn.\n\nAfter each turn the framework appends one line with the turn number, the current context size, tokens and cost so far, and elapsed time. When the task is done, reply without calling a tool: that reply ends the task, so say what was produced and where.";

/// The transcript path could not be derived from the session's cwd.
#[derive(Debug, Error)]
#[error(debug)]
pub struct TranscriptPathError;

/// Where the framework writes the editable transcript for a session at `cwd`.
///
/// # Errors
///
/// Returns [`TranscriptPathError`] if the path cannot be joined under `cwd`.
pub fn transcript_path(
    cwd: &MarkedPathBuf<Absolute>,
) -> Result<MarkedPathBuf<Absolute>, Report<TranscriptPathError>> {
    jinn_llm_support::transcript_export::transcript_path(cwd)
        .change_context(TranscriptPathError)
        .attach("the transcript file is a bare name joined under the session cwd")
}

/// The `self_edit` slot body for a session at `cwd`, placeholders resolved.
///
/// # Errors
///
/// Returns [`TranscriptPathError`] if [`transcript_path`] does.
pub fn self_edit_contract(
    cwd: &MarkedPathBuf<Absolute>,
) -> Result<String, Report<TranscriptPathError>> {
    let path = transcript_path(cwd)?;
    let body = CONTRACT
        .replace("{transcript_path}", &path.as_ref().to_string_lossy())
        .replace("{image_part}", IMAGE_PART);
    Ok(body)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test code"
    )]

    use super::*;

    fn cwd() -> MarkedPathBuf<Absolute> {
        jinn_testutil::volume_root()
            .join_all(["proj"])
            .expect("name joins keep the root absolute")
    }

    #[rstest::rstest]
    #[test]
    fn contract_opens_on_the_framework_not_an_identity() {
        // Given any cwd.
        // When building the contract.
        let body = self_edit_contract(&cwd()).expect("contract");

        // Then it carries no identity sentence.
        assert!(!body.contains("coding agent"), "{body}");
        // And it opens on the loop description.
        assert!(body.starts_with("You run inside a minimal framework"));
    }

    #[rstest::rstest]
    #[test]
    fn contract_resolves_both_placeholders() {
        // Given any cwd.
        // When building the contract.
        let body = self_edit_contract(&cwd()).expect("contract");

        // Then neither placeholder survives and the resolved values appear.
        assert!(!body.contains("{transcript_path}"));
        assert!(!body.contains("{image_part}"));
        assert!(body.contains(&format!("{IMAGE_PART} to ")));
        assert!(body.contains(jinn_llm_support::transcript_export::TRANSCRIPT_FILE_NAME));
    }

    #[rstest::rstest]
    #[test]
    fn contract_states_that_an_edit_is_what_gets_sent_next() {
        // Given any cwd.
        // When building the contract.
        let body = self_edit_contract(&cwd()).expect("contract");

        // Then the edit rule is present, since a model that edits must know
        // its edit takes effect.
        assert!(body.contains("if the file changes, your version is what gets sent next"));
    }
}
