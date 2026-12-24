//! Resolved API keys - populated once at application startup.
//!
//! [`ApiKeys`] maps environment variable names to their resolved values.
//! The application reads all needed env vars at startup and stores them here.
//! No other part of the system touches the environment.

use std::collections::HashMap;
use std::sync::Arc;

/// Resolved API keys, keyed by environment variable name.
///
/// Built once at application startup by reading the relevant env vars.
/// Passed to [`ProviderRegistry`](crate::ProviderRegistry) for availability
/// checks and factory creation.
#[derive(Debug, Clone, Default)]
pub struct ApiKeys {
    /// Map of env var name → resolved key value.
    keys: HashMap<String, String>,
    /// The sign-in store, opened once at startup and carried across every
    /// env-key rebuild: a saved sign-in is the user's session, not a key,
    /// and must survive a `providers.toml` reload.
    sign_in: Option<Arc<jinn_auth::CredentialStore>>,
}

impl ApiKeys {
    /// Creates an empty key store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same keys, with the sign-in store `store` resolves against.
    #[must_use]
    pub fn with_sign_in_store(mut self, store: Arc<jinn_auth::CredentialStore>) -> Self {
        self.sign_in = Some(store);
        self
    }

    /// The sign-in store, when one was given at construction.
    #[must_use]
    pub fn sign_in_store(&self) -> Option<&Arc<jinn_auth::CredentialStore>> {
        self.sign_in.as_ref()
    }

    /// Whether the account `label` is signed in for `provider`.
    ///
    /// `false` when no store was given or the file cannot be read.
    #[must_use]
    pub fn is_signed_in(&self, provider: &str, label: &str) -> bool {
        self.sign_in
            .as_ref()
            .and_then(|store| store.get(provider, label).ok().flatten())
            .is_some()
    }

    /// Whether any account is signed in for `provider`.
    ///
    /// `false` when no store was given or the file cannot be read.
    #[must_use]
    pub fn has_sign_in(&self, provider: &str) -> bool {
        self.sign_in
            .as_ref()
            .and_then(|store| store.accounts(provider).ok())
            .is_some_and(|accounts| !accounts.is_empty())
    }

    /// A token source for `provider`'s account `label`, when a store was given.
    #[must_use]
    pub fn token_source(&self, provider: &str, label: &str) -> Option<Arc<jinn_auth::TokenSource>> {
        let store = self.sign_in.clone()?;
        let oauth = match provider {
            "openai" => Arc::new(jinn_auth::openai::OpenAiOAuth::new()),
            _ => return None,
        };
        Some(Arc::new(jinn_auth::TokenSource::new(store, oauth, label)))
    }

    /// Inserts a resolved key.
    pub fn insert(&mut self, env_var: String, value: String) {
        self.keys.insert(env_var, value);
    }

    /// Looks up a key by its env var name.
    ///
    /// Returns `None` if the key was not resolved at startup.
    #[must_use]
    pub fn get<K>(&self, env_var: K) -> Option<&str>
    where
        K: AsRef<str>,
    {
        self.keys.get(env_var.as_ref()).map(String::as_str)
    }

    /// Returns `true` if a non-empty key exists for the given env var name.
    #[must_use]
    pub fn is_set<K>(&self, env_var: K) -> bool
    where
        K: AsRef<str>,
    {
        self.keys
            .get(env_var.as_ref())
            .is_some_and(|v| !v.is_empty())
    }

    /// Returns `true` if no keys have been resolved.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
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

    #[rstest::rstest]
    fn is_set_returns_true_for_non_empty_key() {
        // Given a store with a key.
        let mut keys = ApiKeys::new();
        keys.insert("MY_KEY".to_owned(), "sk-secret".to_owned());

        // When checking if set.
        // Then it returns true.
        assert!(keys.is_set("MY_KEY"));
    }

    #[rstest::rstest]
    fn is_set_returns_false_for_empty_key() {
        // Given a store with an empty key.
        let mut keys = ApiKeys::new();
        keys.insert("MY_KEY".to_owned(), String::new());

        // When checking if set.
        // Then it returns false.
        assert!(!keys.is_set("MY_KEY"));
    }

    #[rstest::rstest]
    fn is_set_returns_false_for_missing_key() {
        // Given an empty store.
        let keys = ApiKeys::new();

        // When checking a nonexistent key.
        // Then it returns false.
        assert!(!keys.is_set("NONEXISTENT"));
    }

    #[rstest::rstest]
    fn get_returns_value_when_present() {
        // Given a store with a key.
        let mut keys = ApiKeys::new();
        keys.insert("MY_KEY".to_owned(), "sk-secret".to_owned());

        // When getting the value.
        // Then the stored secret comes back.
        assert_eq!(keys.get("MY_KEY"), Some("sk-secret"));
    }

    #[rstest::rstest]
    fn get_returns_none_when_absent() {
        // Given an empty store.
        let keys = ApiKeys::new();

        // When getting a nonexistent key.
        // Then nothing comes back.
        assert_eq!(keys.get("NOPE"), None);
    }

    #[rstest::rstest]
    fn is_empty_returns_true_when_no_keys() {
        // Given an empty store.
        let keys = ApiKeys::new();

        // When checking if empty.
        // Then it returns true.
        assert!(keys.is_empty());
    }

    #[rstest::rstest]
    fn is_empty_returns_false_when_keys_present() {
        // Given a store with a key.
        let mut keys = ApiKeys::new();
        keys.insert("MY_KEY".to_owned(), "sk-secret".to_owned());

        // When checking if empty.
        // Then it returns false.
        assert!(!keys.is_empty());
    }
}
