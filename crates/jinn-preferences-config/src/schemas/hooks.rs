//! Message-hook configuration — the `jinn.toml` `[[hooks]]` entries.
//!
//! A hook is a shell command jinn runs at a named event in a message's
//! life. Today one event exists: `user_prompt_submit`, fired for a message
//! a human typed, before anything of it reaches the transcript. Each
//! entry is one hook; every matching entry runs, in array order.
//!
//! Pure serde data. Running the command — the child process, the JSON on
//! its stdin, the reply read from its stdout — lives in the session-turn
//! slice, which reads these entries on demand at each send.
//!
//! # Behavior vocabulary
//!
//! **Snapshot Read** — the entries are re-read from the layer's current
//! snapshot at each send, so an edit applies to the next message and no
//! running hold is affected.

use serde::{Deserialize, Serialize};

use jinn_config::ConfigList;

/// The `jinn.toml` key the hooks live at.
pub const HOOKS_KEY: &str = "hooks";

/// The one event a hook can fire on today.
pub const USER_PROMPT_SUBMIT_EVENT: &str = "user_prompt_submit";

/// The default `timeout_secs` of an entry that names none.
pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 30;

/// One `[[hooks]]` entry: a command to run at one event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookConfig {
    /// The event the hook fires on. The only value is `user_prompt_submit`;
    /// an entry naming anything else never runs.
    pub event: String,
    /// The shell command to run. It receives one JSON object on stdin and
    /// answers on stdout; see the jinn-usage skill's hooks reference.
    pub command: String,
    /// How long the command may run before it is killed and the message is
    /// aborted. `0` disables the limit. Defaults to 30.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_timeout_secs() -> u64 {
    DEFAULT_HOOK_TIMEOUT_SECS
}

impl ConfigList for HookConfig {
    const KEY: &'static str = HOOKS_KEY;
    const ENTRY_KEY: &'static str = "command";
    const ENTRY_FIELDS: &'static [&'static str] = &["event", "command", "timeout_secs"];
}

/// Every entry that fires on `user_prompt_submit`, in array order.
///
/// A malformed list is reported and read as none: a typo in `jinn.toml`
/// must not stop the user from sending a message.
#[must_use]
pub fn user_prompt_submit_hooks(config: &jinn_config::ConfigLayer) -> Vec<HookConfig> {
    let hooks = match config.get_list::<HookConfig>() {
        Ok(hooks) => hooks,
        Err(error) => {
            tracing::warn!(
                error = %error,
                "hooks section is malformed, continuing with no hooks"
            );
            Vec::new()
        }
    };
    hooks
        .into_iter()
        .filter(|hook| hook.event == USER_PROMPT_SUBMIT_EVENT)
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    #[test]
    fn an_absent_list_reads_as_no_hooks() {
        // Given a config with no hooks.
        let config = jinn_config::testutil::config_layer("");

        // When reading the user-prompt-submit hooks.
        let hooks = user_prompt_submit_hooks(&config);

        // Then none are read.
        assert_eq!(hooks, Vec::<HookConfig>::new());
    }

    #[rstest::rstest]
    #[test]
    fn entries_keep_array_order_and_default_their_timeout() {
        // Given two user-prompt-submit entries, the first naming no timeout.
        let config = jinn_config::testutil::config_layer(
            "[[hooks]]\nevent = \"user_prompt_submit\"\ncommand = \"a\"\n\n\
             [[hooks]]\nevent = \"user_prompt_submit\"\ncommand = \"b\"\ntimeout_secs = 0\n",
        );

        // When reading the hooks.
        let hooks = user_prompt_submit_hooks(&config);

        // Then they come back in array order, with the default where none was named.
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0].command, "a");
        assert_eq!(hooks[0].timeout_secs, DEFAULT_HOOK_TIMEOUT_SECS);
        assert_eq!(hooks[1].command, "b");
        assert_eq!(hooks[1].timeout_secs, 0);
    }

    #[rstest::rstest]
    #[test]
    fn an_entry_for_another_event_never_runs() {
        // Given one entry for an event jinn does not fire.
        let config = jinn_config::testutil::config_layer(
            "[[hooks]]\nevent = \"session_start\"\ncommand = \"a\"\n",
        );

        // When reading the user-prompt-submit hooks.
        let hooks = user_prompt_submit_hooks(&config);

        // Then it is not among them.
        assert_eq!(hooks, Vec::<HookConfig>::new());
    }

    #[rstest::rstest]
    #[test]
    fn a_malformed_entry_reads_as_no_hooks() {
        // Given an entry whose timeout is not a number.
        let config = jinn_config::testutil::config_layer(
            "[[hooks]]\nevent = \"user_prompt_submit\"\ncommand = \"a\"\ntimeout_secs = \"soon\"\n",
        );

        // When reading the user-prompt-submit hooks.
        let hooks = user_prompt_submit_hooks(&config);

        // Then the list reads as none rather than refusing the send.
        assert_eq!(hooks, Vec::<HookConfig>::new());
    }
}
