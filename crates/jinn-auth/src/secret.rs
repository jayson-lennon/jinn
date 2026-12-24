//! A string that never prints itself.
//!
//! Every token this crate handles is wrapped in [`Secret`]: its `Debug` and
//! `Display` print a fixed marker, so a token cannot reach a log through a
//! struct that derives `Debug`. The value is read only through
//! [`expose`](Secret::expose), which names the one place it is used.

use std::fmt;

/// A secret string whose `Debug` and `Display` print `"<redacted>"`.
///
/// Equality and ordering compare the held value, so two records carrying the
/// same token compare equal. Serialisation writes the value: the one place
/// a token is persisted is the credential file.
#[derive(
    Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize, Default,
)]
pub struct Secret(String);

impl Secret {
    /// Wraps a value.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Wraps a copy of a string slice.
    #[must_use]
    pub fn from_slice(value: &str) -> Self {
        Self(value.to_owned())
    }

    /// The held value, for the one call that sends it somewhere.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the held value is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(\"<redacted>\")")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    fn debug_output_never_contains_the_value() {
        // Given a secret.
        let secret = Secret::new("sk-live-abcdef".to_owned());

        // When formatting it for a log.
        let rendered = format!("{secret:?}");

        // Then the value is absent.
        assert!(!rendered.contains("abcdef"), "{rendered}");
        assert!(rendered.contains("<redacted>"));
    }

    #[rstest::rstest]
    fn display_output_never_contains_the_value() {
        // Given a secret.
        let secret = Secret::new("sk-live-abcdef".to_owned());

        // When formatting it as text.
        let rendered = secret.to_string();

        // Then the value is absent.
        assert_eq!(rendered, "<redacted>");
    }

    #[rstest::rstest]
    fn a_struct_deriving_debug_redacts_its_secret_field() {
        // Given a record that derives Debug and holds a secret.
        #[derive(Debug)]
        #[expect(dead_code, reason = "the field is what Debug must redact")]
        struct Holder {
            token: Secret,
        }
        let holder = Holder {
            token: Secret::new("refresh-xyz".to_owned()),
        };

        // When the record is logged.
        let rendered = format!("{holder:?}");

        // Then the token is absent.
        assert!(!rendered.contains("refresh-xyz"), "{rendered}");
    }
}
