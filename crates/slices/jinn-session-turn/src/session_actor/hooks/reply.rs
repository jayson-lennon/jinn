//! The hook reply — the JSON object a `user_prompt_submit` hook answers on
//! stdout — and the effect it has on the held message.

use serde::Deserialize;

/// The `hook_event_name` a `user_prompt_submit` hook receives.
pub const USER_PROMPT_SUBMIT_HOOK_EVENT: &str = "UserPromptSubmit";

/// The JSON object a `user_prompt_submit` hook receives on stdin.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HookInput<'a> {
    /// `"UserPromptSubmit"`.
    pub hook_event_name: &'static str,
    /// The message's display text, as the replies before this hook left it.
    pub prompt: &'a str,
    /// The session the message is being sent to.
    pub session_id: &'a str,
    /// The session's working directory, which is also the child's.
    pub cwd: &'a str,
    /// Every skill the session discovered.
    pub skills: Vec<HookInputSkill>,
    /// The skills in `skills` the session's filter permits: the ones a reply
    /// may name in `load_skills` without the send refusing.
    pub enabled_skills: Vec<String>,
    /// The skills in `enabled_skills` whose body is already pinned in the
    /// session. A reply naming one in `load_skills` loads nothing: it is in
    /// context already.
    pub loaded_skills: Vec<String>,
    /// Every tool the session's provider offers it, by name — the list its
    /// prompt offers.
    pub tools: Vec<String>,
    /// The tools in `tools` the session's tool filter permits.
    pub enabled_tools: Vec<String>,
    /// Every MCP server configured in `jinn.toml`, by name.
    pub mcp_servers: Vec<String>,
    /// The servers in `mcp_servers` this session has enabled.
    pub enabled_mcp_servers: Vec<String>,
}

/// One skill in a hook's input.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HookInputSkill {
    /// The skill's name, as `load_skills` names it.
    pub name: String,
    /// The skill's description from its frontmatter.
    pub description: String,
}

/// A hook's reply, as jinn understands it.
///
/// Every key is optional and unknown keys are ignored: a hook written for
/// another tool runs unchanged, and a reply that says nothing proceeds.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct HookReply {
    /// `false` stops the send. Absent means `true`.
    #[serde(rename = "continue")]
    pub r#continue: Option<bool>,
    /// Why the send stopped, shown to the user.
    pub reason: Option<String>,
    /// Skills to load before the message, by name.
    pub load_skills: Vec<String>,
    /// The text to send in place of the message.
    #[serde(rename = "replace_text")]
    pub replace_text: Option<String>,
    /// Pin the message being sent. Absent leaves it unpinned.
    pub pin: Option<bool>,
    /// Entries to land in history before the message, hook-written.
    pub land: Vec<HookLandRequest>,
}

impl HookReply {
    /// The reply of a hook that said nothing: proceed, unchanged.
    pub const PROCEED: Self = Self {
        r#continue: None,
        reason: None,
        load_skills: Vec::new(),
        replace_text: None,
        pin: None,
        land: Vec::new(),
    };
}

/// One entry a hook asked to land in history.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct HookLandRequest {
    /// The entry's text, stored verbatim.
    pub text: String,
    /// Whether the entry is pinned. Absent means `false`.
    #[serde(default)]
    pub pinned: bool,
    /// Where the entry lands relative to the hooked message. Absent means
    /// before it.
    #[serde(default)]
    pub position: HookLandPosition,
}

/// Where a hook-landed entry sits relative to the hooked message.
///
/// One variant today; the reply names it anyway, so an "after" is one more
/// variant rather than a new key or a reshaped reply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookLandPosition {
    /// Before the hooked message.
    #[default]
    Before,
}

/// What a hook's run did to the message.
#[derive(Debug, Clone, PartialEq)]
pub enum HookOutcome {
    /// Go on. The message as this hook left it, and what it asked for.
    Proceed {
        /// The message's text after this hook's `replace_text`, if any.
        text: String,
        /// Skills this hook asked to load, in the order it named them.
        load_skills: Vec<String>,
        /// Whether this hook asked to pin the message.
        pin: bool,
        /// Entries this hook asked to land, in the order it named them.
        land: Vec<HookLandRequest>,
    },
    /// Stop the send, for the reason carried.
    Abort(String),
}

/// Parses a hook's stdout as its reply.
///
/// Empty or non-JSON stdout is [`HookReply::PROCEED`]: a hook that ran and
/// printed nothing is a hook with no opinion. A JSON value that is not an
/// object, or an object with a key of the wrong shape, is treated as no
/// reply too — the contract's unknown-field rule extends to a reply jinn
/// cannot read, and a malformed reply never stops a message the user typed.
pub fn parse_reply(stdout: &str) -> HookReply {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return HookReply::PROCEED;
    }
    match serde_json::from_str::<HookReply>(trimmed) {
        Ok(reply) => reply,
        Err(_) => HookReply::PROCEED,
    }
}

/// Applies a reply to the message as the previous hooks left it.
///
/// `continue` defaults to true; `replace_text` replaces the text; a
/// `false` `continue` aborts with `reason`, or a default sentence. A `pin`
/// of `true` pins the message; `land` is carried through as named, every
/// entry with the position it asked for.
#[must_use]
pub fn apply_reply(reply: &HookReply, text: &str) -> HookOutcome {
    if reply.r#continue == Some(false) {
        return HookOutcome::Abort(
            reply
                .reason
                .clone()
                .unwrap_or_else(|| "a hook stopped this message".to_owned()),
        );
    }
    HookOutcome::Proceed {
        text: reply
            .replace_text
            .clone()
            .unwrap_or_else(|| text.to_owned()),
        load_skills: reply.load_skills.clone(),
        pin: reply.pin == Some(true),
        land: reply.land.clone(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "test code"
    )]

    use super::*;

    #[rstest::rstest]
    #[test]
    fn empty_stdout_is_a_proceed() {
        // Given a hook that printed nothing.
        let reply = parse_reply("");

        // When applying it.
        let outcome = apply_reply(&reply, "hello");

        // Then the message proceeds unchanged.
        assert_eq!(
            outcome,
            HookOutcome::Proceed {
                text: "hello".to_owned(),
                load_skills: Vec::new(),
                pin: false,
                land: Vec::new()
            }
        );
    }

    #[rstest::rstest]
    #[test]
    fn non_json_stdout_is_a_proceed() {
        // Given a hook that printed prose.
        let reply = parse_reply("all good, carrying on\n");

        // When applying it.
        let outcome = apply_reply(&reply, "hello");

        // Then the message proceeds unchanged.
        assert!(matches!(outcome, HookOutcome::Proceed { .. }));
    }

    #[rstest::rstest]
    #[test]
    fn an_abort_reply_carries_its_reason() {
        // Given a reply that stops the send.
        let reply = parse_reply(r#"{"continue": false, "reason": "nope"}"#);

        // When applying it.
        let outcome = apply_reply(&reply, "hello");

        // Then it aborts with the reason.
        assert_eq!(outcome, HookOutcome::Abort("nope".to_owned()));
    }

    #[rstest::rstest]
    #[test]
    fn an_abort_reply_without_a_reason_uses_a_default() {
        // Given a reply that stops the send without saying why.
        let reply = parse_reply(r#"{"continue": false}"#);

        // When applying it.
        let outcome = apply_reply(&reply, "hello");

        // Then it aborts with the default sentence.
        assert!(matches!(outcome, HookOutcome::Abort(reason) if !reason.is_empty()));
    }

    #[rstest::rstest]
    #[test]
    fn replace_text_replaces_the_message() {
        // Given a reply that replaces the text.
        let reply = parse_reply(r#"{"replace_text": "rewritten"}"#);

        // When applying it to a message.
        let outcome = apply_reply(&reply, "original");

        // Then the message's text is the replacement.
        assert_eq!(
            outcome,
            HookOutcome::Proceed {
                text: "rewritten".to_owned(),
                load_skills: Vec::new(),
                pin: false,
                land: Vec::new()
            }
        );
    }

    #[rstest::rstest]
    #[test]
    fn load_skills_names_the_skills_in_order() {
        // Given a reply that loads two skills.
        let reply = parse_reply(r#"{"load_skills": ["b", "a"]}"#);

        // When applying it.
        let outcome = apply_reply(&reply, "hello");

        // Then they are named in the reply's order.
        assert_eq!(
            outcome,
            HookOutcome::Proceed {
                text: "hello".to_owned(),
                load_skills: vec!["b".to_owned(), "a".to_owned()],
                pin: false,
                land: Vec::new()
            }
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_pin_reply_asks_to_pin_the_message() {
        // Given a reply that pins the message.
        let reply = parse_reply(r#"{"pin": true}"#);

        // When applying it to a message.
        let outcome = apply_reply(&reply, "hello");

        // Then the outcome pins, with the text unchanged.
        assert_eq!(
            outcome,
            HookOutcome::Proceed {
                text: "hello".to_owned(),
                load_skills: Vec::new(),
                pin: true,
                land: Vec::new()
            }
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_land_reply_carries_its_entries_in_order() {
        // Given a reply that lands two entries, one pinned and one not.
        let reply = parse_reply(
            r#"{"land": [{"text": "keep this", "pinned": true}, {"text": "and this"}]}"#,
        );

        // When applying it to a message.
        let outcome = apply_reply(&reply, "hello");

        // Then both entries are carried, in the reply's order, each with
        // the pinned state it asked for.
        let HookOutcome::Proceed { land, .. } = outcome else {
            panic!("expected a proceed");
        };
        assert_eq!(
            land,
            vec![
                HookLandRequest {
                    text: "keep this".to_owned(),
                    pinned: true,
                    position: HookLandPosition::Before,
                },
                HookLandRequest {
                    text: "and this".to_owned(),
                    pinned: false,
                    position: HookLandPosition::Before,
                },
            ]
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_land_entry_without_a_position_lands_before_the_message() {
        // Given a reply whose entry names no position.
        let reply = parse_reply(r#"{"land": [{"text": "note"}]}"#);

        // When parsing it.
        let HookReply { land, .. } = reply;

        // Then the entry's position is `before`.
        assert_eq!(land[0].position, HookLandPosition::Before);
    }

    #[rstest::rstest]
    #[test]
    fn a_land_position_reads_its_lowercase_name() {
        // Given a reply whose entry names the position in lowercase.
        let reply = parse_reply(r#"{"land": [{"text": "note", "position": "before"}]}"#);

        // When parsing it.
        let HookReply { land, .. } = reply;

        // Then it deserializes to the `before` variant.
        assert_eq!(land[0].position, HookLandPosition::Before);
    }

    #[rstest::rstest]
    #[test]
    fn an_unknown_land_position_is_no_reply() {
        // Given a reply whose entry names a position jinn does not know.
        let stdout = r#"{"land": [{"text": "note", "position": "sideways"}], "replace_text": "x"}"#;

        // When parsing it.
        let reply = parse_reply(stdout);

        // Then the whole reply is unreadable, so it reads as no opinion —
        // the same rule every malformed reply follows, and nothing of it
        // applies.
        assert_eq!(reply, HookReply::PROCEED);
    }

    #[rstest::rstest]
    #[test]
    fn a_malformed_land_key_is_no_reply() {
        // Given a reply whose `land` is not an array of entries.
        let reply = parse_reply(r#"{"land": "not a list", "pin": true}"#);

        // Then it reads as no opinion, pin included.
        assert_eq!(reply, HookReply::PROCEED);
    }

    #[rstest::rstest]
    #[test]
    fn unknown_reply_keys_are_ignored() {
        // Given a reply carrying a key jinn does not know.
        let reply = parse_reply(r#"{"mood": "cheerful", "replace_text": "x"}"#);

        // When applying it.
        let outcome = apply_reply(&reply, "hello");

        // Then the known key applies and the unknown one is no error.
        assert_eq!(
            outcome,
            HookOutcome::Proceed {
                text: "x".to_owned(),
                load_skills: Vec::new(),
                pin: false,
                land: Vec::new()
            }
        );
    }
}
