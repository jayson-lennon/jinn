//! The `[webui]` section — the web UI's socket binding, its push
//! contact, and the kiosk launcher the applets picker uses.
//!
//! Three keys. `bind`, a host:port socket address (`127.0.0.1:8388`),
//! names a **fixed port** so the URL stays bookmarkable; it is read
//! **once, at activation**, and frozen for the process's lifetime, so a
//! live edit applies at the next restart. `push_contact` is the address a
//! push service may contact the operator through. `kiosk_command` is an
//! optional full launch command for the applets picker's kiosk open
//! (`<c-enter>`): absent or blank, jinn's built-in Chromium-family
//! launcher runs; set, the string *replaces* it entirely and runs through
//! the platform shell with four verbatim placeholders (`{url}`,
//! `{profile}`, `{id}`, `{title}`). It is read at each kiosk open, so a
//! live edit applies without a restart.
//!
//! The listener that binds it lives in `jinn-webui2`; the kiosk launcher
//! lives in `jinn-applets`. This module is data plus the bind-string
//! grammar — no listener, no launcher, no I/O.

use error_stack::Report;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use wherror::Error;

/// The default bind: loopback on the fixed web UI port.
pub const DEFAULT_WEBUI2_BIND: &str = "127.0.0.1:8388";

/// The bind string failed to parse as a host:port socket address.
#[derive(Debug, Error)]
#[error(debug)]
pub struct WebUi2BindError;

fn default_bind() -> String {
    DEFAULT_WEBUI2_BIND.to_owned()
}

/// The shipped `push_contact`: the project's repository.
fn default_push_contact() -> String {
    "https://github.com/jayson-lennon/jinn".to_owned()
}

/// `[webui]` preferences.
///
/// # Behavior: Mixed.
///
/// `bind` and `push_contact` are read once at activation and frozen;
/// `kiosk_command` is read at each kiosk open, so a reloaded value takes
/// effect without a restart. A `None` `kiosk_command` serializes as an
/// absent key, so the comment-preserving patcher never writes a value
/// line for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebUi2Config {
    /// Host:port the web UI binds, e.g. `"127.0.0.1:8388"`.
    /// Port `0` binds an OS-assigned ephemeral port.
    #[serde(default = "default_bind")]
    pub bind: String,
    /// The contact address named in every web push this instance sends: the
    /// `sub` claim of the VAPID token. A push service may use it to reach
    /// the operator of a misbehaving server; it is never verified and never
    /// shown to anyone. A `mailto:` or `https:` URI; the shipped default is
    /// the project's repository, which is a valid contact for a
    /// self-hosted instance that has set nothing.
    #[serde(default = "default_push_contact")]
    pub push_contact: String,
    /// The full kiosk launch command for the applets picker's `<c-enter>`,
    /// replacing the built-in launcher when set (`None` or whitespace-only
    /// reads as unset).
    ///
    /// jinn substitutes `{url}`, `{profile}`, `{id}`, and `{title}`
    /// verbatim — no quoting is added; the template author writes the
    /// quotes (the shipped example in `default_jinn.toml` shows the
    /// correct shape).
    #[serde(default)]
    pub kiosk_command: Option<String>,
}

impl Default for WebUi2Config {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            push_contact: default_push_contact(),
            kiosk_command: None,
        }
    }
}

impl jinn_config::Configurable for WebUi2Config {
    const KEY: &'static str = "webui";
}

impl WebUi2Config {
    /// Parses the configured bind string into a socket address.
    ///
    /// # Errors
    ///
    /// Returns [`WebUi2BindError`] when the value is not a host:port
    /// socket address (`127.0.0.1:8388`, `[::1]:9000`). Activation
    /// treats that as stop-and-report.
    pub fn parse_bind(&self) -> Result<SocketAddr, Report<WebUi2BindError>> {
        use error_stack::ResultExt as _;
        self.bind
            .parse::<SocketAddr>()
            .change_context(WebUi2BindError)
            .attach(format!("invalid [webui] bind: {:?}", self.bind))
            .attach("expected a host:port socket address, e.g. 127.0.0.1:8388")
    }

    /// The configured kiosk command with absent/blank reading as unset.
    ///
    /// An empty or whitespace-only string is not a command; treating it
    /// as unset means a user can comment the key out or blank it without
    /// jinn spawning an empty shell. The trimmed value is returned so
    /// substitution never carries the user's stray whitespace.
    #[must_use]
    pub fn effective_kiosk_command(&self) -> Option<&str> {
        self.kiosk_command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test assertions need expect")]

    use super::{DEFAULT_WEBUI2_BIND, WebUi2Config};
    use serde::Deserialize;

    fn from_table(raw: &str) -> WebUi2Config {
        #[derive(Deserialize)]
        struct Wrapper {
            webui: WebUi2Config,
        }
        toml::from_str::<Wrapper>(raw)
            .expect("webui table parses")
            .webui
    }

    #[rstest::rstest]
    #[test]
    fn absent_bind_deserializes_to_the_fixed_default_port() {
        // Given an empty `[webui]` table.
        let config = from_table("[webui]\n");

        // Then the bind is the fixed loopback default.
        assert_eq!(config.bind, DEFAULT_WEBUI2_BIND);
        assert_eq!(config.bind, "127.0.0.1:8388");
    }

    #[rstest::rstest]
    #[test]
    fn configured_bind_is_preserved_and_parses() {
        // Given a table with an explicit bind.
        let config = from_table("[webui]\nbind = \"0.0.0.0:9001\"\n");

        // When parsing the bind.
        let addr = config.parse_bind().expect("valid bind");

        // Then the value survives round-trip through the schema.
        assert_eq!(addr.to_string(), "0.0.0.0:9001");
    }

    #[rstest::rstest]
    #[test]
    fn malformed_bind_is_rejected_with_a_named_error() {
        // Given a table whose bind is not a host:port pair.
        let config = from_table("[webui]\nbind = \"localhost\"\n");

        // When parsing the bind.
        let result = config.parse_bind();

        // Then parsing fails, naming the section the bad value came from
        // (activation treats this as stop-and-report).
        assert!(result.is_err(), "a host without a port was accepted");
        let report = result.expect_err("asserted an Err above");
        assert!(
            format!("{report:?}").contains("[webui]"),
            "the error must name the [webui] section: {report:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn an_absent_kiosk_command_reads_as_unset() {
        // Given a table that does not mention kiosk_command.
        // When deserializing.
        let config = from_table("[webui]\n");

        // Then the command is unset and the effective command is None.
        assert_eq!(config.kiosk_command, None);
        assert_eq!(config.effective_kiosk_command(), None);
    }

    #[rstest::rstest]
    #[test]
    fn a_blank_kiosk_command_reads_as_unset() {
        // Given a table whose kiosk command is empty or whitespace.
        let config = from_table("[webui]\nkiosk_command = \"   \"\n");

        // Then the effective command is unset — a blank string is not a
        // command, and jinn must not spawn an empty shell.
        assert_eq!(config.effective_kiosk_command(), None);
    }

    #[rstest::rstest]
    #[test]
    fn a_set_kiosk_command_survives_and_is_trimmed() {
        // Given a table with a single-quoted template (the shipped
        // example's shape).
        let config = from_table("[webui]\nkiosk_command = 'chromium --kiosk --app=\"{url}\"'\n");

        // When reading the effective command.
        let command = config.effective_kiosk_command();

        // Then the template survives verbatim (modulo outer whitespace).
        assert_eq!(
            command,
            Some("chromium --kiosk --app=\"{url}\""),
            "got: {command:?}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn an_unset_kiosk_command_serializes_as_an_absent_key() {
        // Given the default config.
        let config = WebUi2Config::default();

        // When serializing the section.
        let s = toml::to_string(&config).expect("serialize");

        // Then no kiosk_command line is written — the comment-preserving
        // patcher never emits a value line for None, so the user's
        // commented example stays the only mention.
        assert!(!s.contains("kiosk_command"), "got: {s}");
    }

    #[rstest::rstest]
    #[test]
    fn serializing_the_default_round_trips() {
        #[derive(Deserialize)]
        struct Repr {
            webui: WebUi2Config,
        }

        // Given the default config.
        let config = WebUi2Config::default();

        // When serializing then re-parsing.
        let s = toml::to_string(&config).expect("serialize");
        let reparsed: WebUi2Config = toml::from_str::<Repr>(&format!("[webui]\n{s}"))
            .expect("reparse")
            .webui;

        // Then it equals the original.
        assert_eq!(config, reparsed);
    }
}
