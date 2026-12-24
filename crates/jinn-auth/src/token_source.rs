//! What a request calls at send time to hold a fresh access token.
//!
//! A factory built for a turn outlives the hour an access token is good
//! for, so no factory holds one. It holds a [`TokenSource`], and every
//! request asks it for the token to send. When the saved token is within
//! [`refresh_window()`] of expiring the source refreshes first, under the
//! store's lock, so two jinn processes never race the rotating refresh token.
//!
//! A refresh the provider refuses for good clears the saved account: the
//! next send reports "sign in" rather than retrying a dead token.

use std::sync::Arc;

use error_stack::Report;
use jiff::{Span, Timestamp};

use crate::credential_store::{Account, CredentialStore, CredentialStoreError};
use crate::openai::OpenAiOAuth;
use crate::provider::{OAuthProvider, TokenError};
use crate::secret::Secret;

/// How far before expiry a token is refreshed.
#[must_use]
pub fn refresh_window() -> Span {
    Span::new().minutes(5).fieldwise().into()
}

/// Why no token could be produced.
#[derive(Debug, Clone, wherror::Error)]
#[error(debug)]
pub enum TokenSourceError {
    /// No account is saved under the label: the user has not signed in.
    NotSignedIn,
    /// The saved account was refused for good and has been cleared.
    Lapsed,
    /// The provider was unreachable or refused for now; retry later.
    Transient,
    /// The store could not be read or written.
    Store,
}

/// Resolves the token for one `(provider, label)` at send time.
#[derive(Debug, Clone)]
pub struct TokenSource {
    store: Arc<CredentialStore>,
    provider: Arc<OpenAiOAuth>,
    label: String,
    client: reqwest::Client,
}

impl TokenSource {
    /// A source over `store` for the account saved under `label`.
    #[must_use]
    pub fn new<S>(store: Arc<CredentialStore>, provider: Arc<OpenAiOAuth>, label: S) -> Self
    where
        S: Into<String>,
    {
        Self {
            store,
            provider,
            label: label.into(),
            client: reqwest::Client::new(),
        }
    }

    /// The label this source resolves.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whether an account is saved under the label, without refreshing.
    ///
    /// # Errors
    ///
    /// Returns [`TokenSourceError::Store`] when the file cannot be read.
    pub fn is_signed_in(&self) -> Result<bool, Report<TokenSourceError>> {
        self.store
            .get(self.provider.name(), &self.label)
            .map(|account| account.is_some())
            .map_err(|report| Self::store_error(&report))
    }

    /// The signed-in account's email, when one is saved.
    ///
    /// # Errors
    ///
    /// Returns [`TokenSourceError::Store`] when the file cannot be read.
    pub fn email(&self) -> Result<Option<String>, Report<TokenSourceError>> {
        let account = self
            .store
            .get(self.provider.name(), &self.label)
            .map_err(|report| Self::store_error(&report))?;
        Ok(account.and_then(|a| a.email))
    }

    /// A fresh access token, refreshing first when one is due.
    ///
    /// # Errors
    ///
    /// Returns [`TokenSourceError::NotSignedIn`] when no account is saved,
    /// [`TokenSourceError::Lapsed`] when the provider refused the refresh
    /// for good, and [`TokenSourceError::Transient`] when it failed for now.
    pub async fn token(&self) -> Result<Secret, Report<TokenSourceError>> {
        let account = self
            .store
            .get(self.provider.name(), &self.label)
            .map_err(|report| Self::store_error(&report))?
            .ok_or(TokenSourceError::NotSignedIn)?;
        if !account.expires_within(Timestamp::now(), refresh_window()) {
            return Ok(account.access_token);
        }
        tracing::debug!(
            provider = %self.provider.name(),
            label = %self.label,
            expires_in_s = account.expires_at - Timestamp::now().as_second(),
            "access token near expiry: refreshing"
        );
        let account = self.refresh_locked(&account).await?;
        Ok(account.access_token)
    }

    /// Refreshes under the store's lock. A waiter that comes back after
    /// another process already refreshed re-reads the file and uses what it
    /// wrote, when that is still fresh.
    async fn refresh_locked(&self, seen: &Account) -> Result<Account, Report<TokenSourceError>> {
        let store = self.store.clone();
        let provider = self.provider.clone();
        let label = self.label.clone();
        let client = self.client.clone();
        let seen_saved_at = seen.saved_at;
        let waited = std::time::Instant::now();
        self.store
            .lock(move || {
                let (store, provider, label, client) = (
                    store.clone(),
                    provider.clone(),
                    label.clone(),
                    client.clone(),
                );
                async move {
                    let current = store.get(provider.name(), &label)?.ok_or_else(|| {
                        Report::new(CredentialStoreError::Corrupt)
                            .attach("the account was removed during refresh")
                    })?;
                    // Another process refreshed while this one waited: use
                    // its token when it is still fresh.
                    if current.saved_at != seen_saved_at
                        && !current.expires_within(Timestamp::now(), refresh_window())
                    {
                        tracing::info!(
                            provider = %provider.name(),
                            label = %label,
                            "refresh skipped: another jinn refreshed this account while we waited"
                        );
                        return Ok(current);
                    }
                    match provider.refresh(&client, &current).await {
                        Ok(next) => {
                            store.save(provider.name(), &next)?;
                            tracing::info!(
                                provider = %provider.name(),
                                label = %label,
                                rotated = next.refresh_token.expose() != current.refresh_token.expose(),
                                expires_in_s = next.expires_at - Timestamp::now().as_second(),
                                "access token refreshed"
                            );
                            Ok(next)
                        }
                        Err(report) => {
                            // What the endpoint said, before the verdict
                            // folds it away: `TokenError` carries a code
                            // and a status, never a token.
                            let failure = report.current_context();
                            match failure {
                                TokenError::Refused { error, status } => {
                                    tracing::warn!(
                                        provider = %provider.name(),
                                        label = %label,
                                        status,
                                        code = %error,
                                        terminal = failure.is_terminal(),
                                        "token endpoint refused the refresh"
                                    );
                                }
                                other => {
                                    tracing::warn!(
                                        provider = %provider.name(),
                                        label = %label,
                                        error = %other,
                                        "refresh did not complete"
                                    );
                                }
                            }
                            if failure.is_terminal() {
                                // Refused for good: clear it, so the next
                                // send says "sign in" instead of retrying a
                                // dead token.
                                store.remove(provider.name(), &label)?;
                                tracing::warn!(
                                    provider = %provider.name(),
                                    label = %label,
                                    "sign-in cleared: the refresh token is dead, the user must sign in again"
                                );
                                Err(Report::new(CredentialStoreError::Corrupt)
                                    .attach(LockedFailure::Lapsed))
                            } else {
                                Err(Report::new(CredentialStoreError::Lock)
                                    .attach(LockedFailure::Transient))
                            }
                        }
                    }
                }
            })
            .await
            .map_err(|report| {
                if let Some(failure) = report.downcast_ref::<LockedFailure>() {
                    return match failure {
                        LockedFailure::Lapsed => Report::new(TokenSourceError::Lapsed),
                        LockedFailure::Transient => Report::new(TokenSourceError::Transient),
                    };
                }
                // Only the lock itself reaches here with a `CredentialStoreError`:
                // the body's own failures were logged above.
                tracing::warn!(
                    provider = %self.provider.name(),
                    label = %self.label,
                    waited_ms = waited.elapsed().as_millis() as u64,
                    error = %report.current_context(),
                    "credential lock not acquired; refresh not attempted"
                );
                Report::new(TokenSourceError::Store).attach(format!("{report:?}"))
            })
    }
}

/// A failure the locked section hands out through its error report.
#[derive(Debug, Clone, Copy)]
enum LockedFailure {
    Lapsed,
    Transient,
}

impl std::fmt::Display for LockedFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Lapsed => "lapsed",
            Self::Transient => "transient",
        })
    }
}

impl TokenSource {
    /// Maps a store failure to the source's store error.
    fn store_error(report: &Report<CredentialStoreError>) -> Report<TokenSourceError> {
        Report::new(TokenSourceError::Store).attach(format!("{report:?}"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;
    use crate::credential_store::Account;
    use crate::openai::{Endpoints, OpenAiOAuth};
    use crate::secret::Secret;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Runs `body` on a thread with every trace event captured into the
    /// returned string. The global subscriber is never touched, so tests
    /// running in parallel do not see each other's lines.
    fn capture_traces<F: FnOnce() + Send + 'static>(body: F) -> String {
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let sink = Arc::clone(&captured);
        std::thread::spawn(move || {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .without_time()
                .with_ansi(false)
                .with_writer(move || Sink(sink.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            body();
        })
        .join()
        .expect("the capture thread");
        captured.lock().expect("sink").clone()
    }

    /// A `MakeWriter` that appends to a shared string.
    struct Sink(Arc<std::sync::Mutex<String>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let text = std::str::from_utf8(buf).unwrap_or_default();
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_str(text);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A source over a temp store, with a mock token endpoint that counts
    /// refreshes and answers with a fixed new token.
    struct Rig {
        store: Arc<CredentialStore>,
        source: TokenSource,
        refreshes: Arc<AtomicUsize>,
        /// Kept alive so the mock keeps serving; read by the test through `source`.
        _server: mockito::ServerGuard,
        /// Kept alive so the credential file outlives the test.
        _dir: tempfile::TempDir,
    }

    fn saved_account(expires_at: i64) -> Account {
        Account {
            label: "me".to_owned(),
            client_id: "oaiapp_1".to_owned(),
            subject: "user_1".to_owned(),
            email: Some("me@example.com".to_owned()),
            id_token: Secret::new("idt".to_owned()),
            access_token: Secret::new("OLD_ACCESS".to_owned()),
            refresh_token: Secret::new("OLD_REFRESH".to_owned()),
            expires_at,
            saved_at: 1,
            scopes: vec![crate::openai::INFERENCE_SCOPE.to_owned()],
        }
    }

    async fn rig(account: Option<Account>, reply: serde_json::Value, status: usize) -> Rig {
        let mut server = mockito::Server::new_async().await;
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = refreshes.clone();
        let body = reply.to_string();
        let _mock = server
            .mock("POST", "/token")
            .match_body(mockito::Matcher::Regex(
                "grant_type=refresh_token".to_owned(),
            ))
            .match_body(mockito::Matcher::Regex(
                "refresh_token=OLD_REFRESH".to_owned(),
            ))
            .with_status(status)
            .with_header("content-type", "application/json")
            .with_chunked_body(move |w| {
                counter.fetch_add(1, Ordering::SeqCst);
                w.write_all(body.as_bytes())
            })
            .create_async()
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(
            CredentialStore::open_at(&dir.path().join("auth.json")).expect("an absolute path"),
        );
        if let Some(account) = &account {
            store.save("openai", account).expect("save");
        }
        let provider = Arc::new(OpenAiOAuth::with_endpoints(Endpoints {
            token: format!("{}/token", server.url().replace("/token", "")),
            ..Endpoints::default()
        }));
        let source = TokenSource::new(store.clone(), provider, "me");
        Rig {
            store,
            source,
            refreshes,
            _server: server,
            _dir: dir,
        }
    }

    fn fresh_reply() -> serde_json::Value {
        serde_json::json!({
            "access_token": "NEW_ACCESS",
            "refresh_token": "NEW_REFRESH",
            "id_token": "new.id.sig",
            "expires_in": 3600,
            "scope": "openid chatgpt.tokens.use.direct"
        })
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_fresh_token_is_returned_without_a_refresh() {
        // Given a saved account whose token has an hour left.
        let rig = rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 3600)),
            fresh_reply(),
            200,
        )
        .await;

        // When asking for a token.
        let token = rig.source.token().await.expect("token");

        // Then the saved one comes back and nothing was refreshed.
        assert_eq!(token.expose(), "OLD_ACCESS");
        assert_eq!(rig.refreshes.load(Ordering::SeqCst), 0);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_token_within_the_window_is_refreshed_and_saved() {
        // Given a saved account whose token expires in a minute.
        let rig = rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 60)),
            fresh_reply(),
            200,
        )
        .await;

        // When asking for a token.
        let token = rig.source.token().await.expect("token");

        // Then a refresh was made and the new token is what's saved.
        assert_eq!(token.expose(), "NEW_ACCESS");
        assert_eq!(rig.refreshes.load(Ordering::SeqCst), 1);
        let saved = rig
            .store
            .get("openai", "me")
            .expect("read")
            .expect("present");
        assert_eq!(saved.access_token.expose(), "NEW_ACCESS");
        assert_eq!(saved.refresh_token.expose(), "NEW_REFRESH");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn no_account_reports_not_signed_in() {
        // Given a store with no account for the label.
        let rig = rig(None, fresh_reply(), 200).await;

        // When asking for a token.
        let result = rig.source.token().await;

        // Then it says so, without touching the network.
        assert!(
            matches!(result, Err(ref r) if matches!(r.current_context(), TokenSourceError::NotSignedIn))
        );
        assert_eq!(rig.refreshes.load(Ordering::SeqCst), 0);
    }

    #[rstest::rstest]
    #[test]
    fn a_refresh_is_traced_without_any_token() {
        // Given a saved account about to expire, and an endpoint that answers with new tokens.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let rig = rt.block_on(rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 60)),
            fresh_reply(),
            200,
        ));
        let tokens = [
            "OLD_ACCESS",
            "OLD_REFRESH",
            "NEW_ACCESS",
            "NEW_REFRESH",
            "new.id.sig",
            "idt",
        ];

        // When asking for a token, with every trace event captured.
        let traces = capture_traces(move || {
            rt.block_on(async {
                let token = rig.source.token().await.expect("a token");
                assert_eq!(token.expose(), "NEW_ACCESS");
            });
        });

        // Then the trace says a refresh happened, and no token value is in it.
        assert!(traces.contains("access token refreshed"), "{traces}");
        assert!(
            tokens.iter().all(|t| !traces.contains(t)),
            "a token value reached the trace:\n{traces}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_lapsed_refresh_is_traced_with_its_code_and_no_token() {
        // Given a saved account about to expire, and an endpoint that refuses for good.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let rig = rt.block_on(rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 60)),
            serde_json::json!({"error": "refresh_token_reused"}),
            400,
        ));
        let tokens = ["OLD_ACCESS", "OLD_REFRESH", "idt"];

        // When asking for a token, with every trace event captured.
        let traces = capture_traces(move || {
            rt.block_on(async {
                let _ = rig.source.token().await;
            });
        });

        // Then the trace names the refusal's status and code, says the
        // sign-in was cleared, and carries no token value.
        assert!(
            traces.contains("status=400")
                && traces.contains("refresh_token_reused")
                && traces.contains("sign-in cleared"),
            "{traces}"
        );
        assert!(
            tokens.iter().all(|t| !traces.contains(t)),
            "a token value reached the trace:\n{traces}"
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_terminal_refusal_clears_the_account() {
        // Given a saved account about to expire, and an endpoint that refuses for good.
        let rig = rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 60)),
            serde_json::json!({"error": "refresh_token_reused"}),
            400,
        )
        .await;

        // When asking for a token.
        let result = rig.source.token().await;

        // Then it reports lapsed, and the account is gone.
        assert!(
            matches!(result, Err(ref r) if matches!(r.current_context(), TokenSourceError::Lapsed))
        );
        assert!(rig.store.get("openai", "me").expect("read").is_none());
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn two_concurrent_asks_make_one_refresh_call() {
        // Given a saved account about to expire.
        let rig = rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 60)),
            fresh_reply(),
            200,
        )
        .await;

        // When two tasks ask for a token at the same time.
        let (a, b) = tokio::join!(rig.source.token(), rig.source.token());

        // Then both get the new token and the endpoint saw one refresh.
        assert_eq!(a.expect("a").expose(), "NEW_ACCESS");
        assert_eq!(b.expect("b").expose(), "NEW_ACCESS");
        assert_eq!(rig.refreshes.load(Ordering::SeqCst), 1);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_reply_without_a_refresh_token_keeps_the_old_one() {
        // Given a saved account about to expire, and an endpoint that omits the refresh token.
        let mut reply = fresh_reply();
        reply
            .as_object_mut()
            .expect("object")
            .remove("refresh_token");
        let rig = rig(
            Some(saved_account(jiff::Timestamp::now().as_second() + 60)),
            reply,
            200,
        )
        .await;

        // When asking for a token.
        let token = rig.source.token().await.expect("token");

        // Then the access token is new and the refresh token is the old one.
        assert_eq!(token.expose(), "NEW_ACCESS");
        let saved = rig
            .store
            .get("openai", "me")
            .expect("read")
            .expect("present");
        assert_eq!(saved.refresh_token.expose(), "OLD_REFRESH");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_transient_failure_keeps_the_account() {
        // Given a saved account about to expire, and an endpoint that fails for now.
        let mut server = mockito::Server::new_async().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(
            CredentialStore::open_at(&dir.path().join("auth.json")).expect("an absolute path"),
        );
        store
            .save(
                "openai",
                &saved_account(jiff::Timestamp::now().as_second() + 60),
            )
            .expect("save");
        let _mock = server
            .mock("POST", "/token")
            .with_status(503)
            .with_header("content-type", "application/json")
            .with_body("{}")
            .create_async()
            .await;
        let provider = Arc::new(OpenAiOAuth::with_endpoints(Endpoints {
            token: format!("{}/token", server.url()),
            ..Endpoints::default()
        }));
        let source = TokenSource::new(store.clone(), provider, "me");

        // When asking for a token.
        let result = source.token().await;

        // Then it reports transient, and the account is still saved.
        assert!(
            matches!(result, Err(ref r) if matches!(r.current_context(), TokenSourceError::Transient))
        );
        assert!(store.get("openai", "me").expect("read").is_some());
    }
}
