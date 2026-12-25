//! Running one sign-in from "open the browser" to "saved on disk".
//!
//! [`run_sign_in`] is the whole flow: bind the loopback listener, mint the
//! per-attempt values, build the authorize URL, open the browser, wait for
//! the callback, exchange, verify, and save. Every failure is a
//! [`SignInFailure`] the CLI can put into one sentence.

use error_stack::Report;
use jiff::Timestamp;

use crate::credential_store::{Account, CredentialStore, CredentialStoreError};
use crate::loopback::{Callback, LoopbackError, LoopbackListener};
use crate::openai::{INFERENCE_SCOPE, OpenAiOAuth};
use crate::pkce::Pkce;
use crate::provider::{ExchangeError, OAuthProvider, TokenError};

/// Why a sign-in did not complete.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub enum SignInFailure {
    /// The token endpoint refused or could not be reached.
    Exchange(ExchangeError),
    /// The user declined in the browser.
    Denied(String),
    /// The browser never came back.
    Timeout,
    /// The callback port could not be bound.
    Bind,
    /// The system browser could not be opened.
    Browser,
    /// The credential could not be saved.
    Store(CredentialStoreError),
    /// The granted scopes lack what inference needs.
    NoInferenceScope,
    /// No label was given and the ID token carries no email to name the
    /// account by.
    NoEmail,
}

/// The label an account is exchanged under before its email is known.
/// Never saved: `run_sign_in` renames it, or fails.
const PENDING_LABEL: &str = "";

/// What opens the browser. The CLI passes the platform opener; tests pass
/// a closure that records the URL.
pub type BrowserOpener = Box<dyn FnOnce(&str) -> Result<(), Report<SignInFailure>> + Send>;

/// Runs one sign-in to `provider`, saving under `label`.
///
/// `label` of `None` (or blank) saves under the account's email address,
/// which is only known once the exchange has verified the ID token.
/// `previous`, when the label already has an account, makes this a
/// re-authorization: its client id is reused and the same account must
/// come back. The returned account is saved and returned.
///
/// # Errors
///
/// Returns a [`SignInFailure`]; nothing is written to the store unless the
/// flow completes.
pub async fn run_sign_in(
    store: &CredentialStore,
    provider: &OpenAiOAuth,
    label: &str,
    previous: Option<Account>,
    open_browser: BrowserOpener,
) -> Result<Account, Report<SignInFailure>> {
    let label = label.trim();
    let listener = LoopbackListener::bind(&provider.preferred_ports())
        .await
        .map_err(|error| {
            Report::new(SignInFailure::Bind).attach(format!("{:?}", error.current_context()))
        })?;
    let pkce = Pkce::generate();
    let host_id = store
        .host_id()
        .map_err(|report| Report::new(SignInFailure::Store(report.current_context().clone())))?;
    let url = provider.authorize_url(&pkce, listener.redirect_uri(), &host_id, previous.as_ref());
    open_browser(&url)?;
    let redirect_uri = listener.redirect_uri().to_owned();
    let callback =
        listener
            .wait(&pkce.state)
            .await
            .map_err(|report| match report.current_context() {
                LoopbackError::Timeout => Report::new(SignInFailure::Timeout),
                LoopbackError::Bind => Report::new(SignInFailure::Bind),
            })?;
    let (code, client_id) = match callback {
        Callback::Granted {
            code, client_id, ..
        } => (code, client_id),
        Callback::Denied { error } => return Err(Report::new(SignInFailure::Denied(error))),
    };
    let mut account = provider
        .exchange(
            &reqwest::Client::new(),
            &code,
            &pkce,
            &redirect_uri,
            client_id.as_deref(),
            previous.as_ref(),
            if label.is_empty() {
                PENDING_LABEL
            } else {
                label
            },
        )
        .await
        .map_err(|report| Report::new(SignInFailure::Exchange(report.current_context().clone())))?;
    if !account.has_scope(INFERENCE_SCOPE) {
        return Err(Report::new(SignInFailure::NoInferenceScope));
    }
    if label.is_empty() {
        // No label was given: the verified email names the account.
        let Some(email) = account.email.clone() else {
            return Err(Report::new(SignInFailure::NoEmail));
        };
        account.label = email;
    }
    store
        .save(provider.name(), &account)
        .map_err(|report| Report::new(SignInFailure::Store(report.current_context().clone())))?;
    Ok(account)
}

/// How a sign-out ended. The account is gone from the store in every
/// variant; what differs is whether the provider agreed to forget its
/// token, and so whether that token may still be live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignOutOutcome {
    /// The provider revoked the token.
    Revoked,
    /// The provider answered the revocation with a non-2xx status and
    /// declined it: `error` is its error code (or `"unknown"` when it
    /// sent none) and `status` the HTTP status. The token may still be
    /// valid at the provider.
    Refused {
        /// The provider's error code, or `"unknown"`.
        error: String,
        /// The HTTP status the provider answered with.
        status: u16,
    },
    /// The revocation request did not complete: the provider was not
    /// reached. The token may still be valid at the provider.
    Unreachable,
}

/// Signs out: revokes at the provider, best effort, then removes the
/// account from the store. The [`SignOutOutcome`] says how the revocation
/// went; a label with no account signs out as [`SignOutOutcome::Revoked`].
///
/// # Errors
///
/// Returns an error only when the store cannot be read or written.
pub async fn run_sign_out(
    store: &CredentialStore,
    provider: &OpenAiOAuth,
    label: &str,
) -> Result<SignOutOutcome, Report<CredentialStoreError>> {
    let Some(account) = store.get(provider.name(), label)? else {
        return Ok(SignOutOutcome::Revoked);
    };
    let outcome = match provider.revoke(&reqwest::Client::new(), &account).await {
        Ok(()) => SignOutOutcome::Revoked,
        Err(report) => match report.current_context() {
            TokenError::Refused { error, status } => SignOutOutcome::Refused {
                error: error.clone(),
                status: *status,
            },
            // No answer arrived, or the answer's body could not be read
            // as JSON: the request did not complete. Either way the
            // provider was not reached in a way that let it revoke.
            TokenError::Transport | TokenError::Malformed => SignOutOutcome::Unreachable,
        },
    };
    store.remove(provider.name(), label)?;
    Ok(outcome)
}

/// Puts a sign-out outcome into one sentence for the terminal. The
/// provider's display name and the label are the only identifiers; the
/// outcome carries no token, and neither does the sentence.
#[must_use]
pub fn describe_sign_out(outcome: &SignOutOutcome, provider: &str, label: &str) -> String {
    match outcome {
        SignOutOutcome::Revoked => format!("Signed out of {provider} account `{label}`."),
        SignOutOutcome::Refused { error, status } => format!(
            "Removed {provider} account `{label}` (OpenAI refused to revoke it: {error}, HTTP {status}). The token may still be valid at OpenAI."
        ),
        SignOutOutcome::Unreachable => format!(
            "Removed {provider} account `{label}` (the provider could not be reached to revoke it)."
        ),
    }
}

/// Puts a sign-in failure into one sentence for the terminal.
#[must_use]
pub fn describe(error: &Report<SignInFailure>) -> String {
    match error.current_context() {
        SignInFailure::Exchange(ExchangeError::Token(crate::provider::TokenError::Refused { error, status })) => {
            format!("OpenAI refused the sign-in ({error}, HTTP {status}).")
        }
        SignInFailure::Exchange(ExchangeError::Token(crate::provider::TokenError::Transport)) => {
            "Could not reach OpenAI. Check your connection and try again.".to_owned()
        }
        SignInFailure::Exchange(ExchangeError::Token(crate::provider::TokenError::Malformed)) => {
            "OpenAI's reply was not in the shape jinn expected.".to_owned()
        }
        SignInFailure::Exchange(ExchangeError::Identity(_)) => {
            "OpenAI's identity token did not verify. Try signing in again.".to_owned()
        }
        SignInFailure::Exchange(ExchangeError::DifferentAccount) => {
            "A different ChatGPT account signed in than the one this label is saved as. Sign in with the original account, or remove the label first.".to_owned()
        }
        SignInFailure::Denied(_) => "The sign-in was cancelled.".to_owned(),
        SignInFailure::Timeout => "The browser did not come back in time. Run the command again.".to_owned(),
        SignInFailure::Bind => "No loopback port could be opened for the callback.".to_owned(),
        SignInFailure::Browser => "The browser could not be opened. Open the printed URL by hand.".to_owned(),
        SignInFailure::Store(_) => "The sign-in could not be saved. Check the permissions on jinn's data directory.".to_owned(),
        SignInFailure::NoInferenceScope => format!(
            "Signed in, but your ChatGPT plan did not grant `{INFERENCE_SCOPE}`. Allow jinn to use your ChatGPT plan in ChatGPT Settings, then sign in again."
        ),
        SignInFailure::NoEmail => {
            "The account carries no email address to save it under. Pass --label <name>.".to_owned()
        }
    }
}

/// The time an account's token stops working, for display.
#[must_use]
pub fn expires_at(account: &Account) -> Timestamp {
    Timestamp::from_second(account.expires_at).unwrap_or(Timestamp::MIN)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;
    use crate::credential_store::Account;
    use crate::openai::{Endpoints, OpenAiOAuth};
    use crate::secret::Secret;

    /// The refresh token every fixture account carries; the one value no
    /// sign-out sentence may ever print.
    const FIXTURE_REFRESH_TOKEN: &str = "FIXTURE_REFRESH_TOKEN_VALUE";

    /// A store holding one saved account, with `revoke_url` the only
    /// endpoint the provider is pointed at — the sign-out touches no
    /// other.
    struct Rig {
        store: CredentialStore,
        oauth: OpenAiOAuth,
        /// Kept alive so the credential file outlives the test.
        _dir: tempfile::TempDir,
    }

    fn rig(revoke_url: String) -> Rig {
        let dir = tempfile::tempdir().expect("tempdir");
        let store =
            CredentialStore::open_at(&dir.path().join("auth.json")).expect("an absolute path");
        let account = Account {
            label: "me".to_owned(),
            client_id: "oaiapp_1".to_owned(),
            subject: "user_1".to_owned(),
            email: Some("me@example.com".to_owned()),
            id_token: Secret::new("idt".to_owned()),
            access_token: Secret::new("FIXTURE_ACCESS_TOKEN_VALUE".to_owned()),
            refresh_token: Secret::new(FIXTURE_REFRESH_TOKEN.to_owned()),
            expires_at: 0,
            saved_at: 1,
            scopes: vec![],
        };
        store.save("openai", &account).expect("save");
        let oauth = OpenAiOAuth::with_endpoints(Endpoints {
            revoke: revoke_url,
            ..Endpoints::default()
        });
        Rig {
            store,
            oauth,
            _dir: dir,
        }
    }

    /// Runs the sign-out on the rig's account, blocking on a current-thread
    /// runtime so the mock and the request share one thread.
    fn sign_out(rig: &Rig) -> SignOutOutcome {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(run_sign_out(&rig.store, &rig.oauth, "me"))
            .expect("the store is writable")
    }

    #[rstest::rstest]
    #[test]
    fn sign_out_reports_revoked_when_the_endpoint_accepts() {
        // Given a revoke endpoint that answers 200.
        let mut server = mockito::Server::new();
        let _mock = server.mock("POST", "/revoke").with_status(200).create();
        let rig = rig(format!("{}/revoke", server.url()));

        // When signing out.
        let outcome = sign_out(&rig);

        // Then the outcome says the token was revoked.
        assert_eq!(outcome, SignOutOutcome::Revoked);
    }

    #[rstest::rstest]
    #[test]
    fn sign_out_reports_refused_with_the_code_and_status_on_a_json_refusal() {
        // Given a revoke endpoint that answers 400 with OpenAI's error code.
        let mut server = mockito::Server::new();
        let _mock = server
            .mock("POST", "/revoke")
            .with_status(400)
            .with_header("content-type", "application/json")
            .with_body(r#"{"error":"invalid_client"}"#)
            .create();
        let rig = rig(format!("{}/revoke", server.url()));

        // When signing out.
        let outcome = sign_out(&rig);

        // Then the outcome carries the code and the status verbatim.
        assert_eq!(
            outcome,
            SignOutOutcome::Refused {
                error: "invalid_client".to_owned(),
                status: 400,
            }
        );
    }

    #[rstest::rstest]
    #[test]
    fn sign_out_reports_refused_when_the_refusal_body_is_not_json() {
        // Given a revoke endpoint that answers 403 with an HTML body: it
        // was reached and declined, which is not a network fault.
        let mut server = mockito::Server::new();
        let _mock = server
            .mock("POST", "/revoke")
            .with_status(403)
            .with_header("content-type", "text/html")
            .with_body("<html>Forbidden</html>")
            .create();
        let rig = rig(format!("{}/revoke", server.url()));

        // When signing out.
        let outcome = sign_out(&rig);

        // Then the outcome is a refusal with no code, not an unreachable provider.
        assert_eq!(
            outcome,
            SignOutOutcome::Refused {
                error: "unknown".to_owned(),
                status: 403,
            }
        );
    }

    /// A revoke URL on a loopback port nothing listens on: a listener is
    /// bound for its address and closed before the request is made.
    fn closed_port_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().expect("a bound address").port();
        drop(listener);
        format!("http://127.0.0.1:{port}/revoke")
    }

    #[rstest::rstest]
    #[test]
    fn sign_out_reports_unreachable_when_no_answer_arrives() {
        // Given a revoke endpoint on a port nothing listens on.
        let rig = rig(closed_port_url());

        // When signing out.
        let outcome = sign_out(&rig);

        // Then the outcome says the provider could not be reached.
        assert_eq!(outcome, SignOutOutcome::Unreachable);
    }

    #[rstest::rstest]
    #[test]
    fn sign_out_removes_the_account_on_a_refused_revoke() {
        // Given a revoke endpoint that refuses.
        let mut server = mockito::Server::new();
        let _mock = server
            .mock("POST", "/revoke")
            .with_status(400)
            .with_body(r#"{"error":"invalid_client"}"#)
            .create();
        let rig = rig(format!("{}/revoke", server.url()));

        // When signing out.
        sign_out(&rig);

        // Then the account is gone from the store.
        assert!(rig.store.get("openai", "me").expect("read").is_none());
    }

    #[rstest::rstest]
    #[test]
    fn sign_out_removes_the_account_when_unreachable() {
        // Given a revoke endpoint nothing answers.
        let rig = rig(closed_port_url());

        // When signing out.
        sign_out(&rig);

        // Then the account is gone from the store.
        assert!(rig.store.get("openai", "me").expect("read").is_none());
    }

    #[rstest::rstest]
    #[test]
    fn no_sign_out_sentence_carries_a_token() {
        // Given every outcome, described.
        let outcomes = [
            SignOutOutcome::Revoked,
            SignOutOutcome::Refused {
                error: "invalid_client".to_owned(),
                status: 400,
            },
            SignOutOutcome::Unreachable,
        ];

        // When putting each into its sentence.
        // Then none names the refresh token or the access token.
        for outcome in outcomes {
            let sentence = describe_sign_out(&outcome, "openai", "me");
            assert!(
                !sentence.contains(FIXTURE_REFRESH_TOKEN)
                    && !sentence.contains("FIXTURE_ACCESS_TOKEN_VALUE"),
                "a token reached the sentence: {sentence}"
            );
        }
    }

    #[rstest::rstest]
    #[test]
    fn a_revoked_sign_out_says_signed_out() {
        // Given a revoked outcome.
        // When describing it.
        let sentence = describe_sign_out(&SignOutOutcome::Revoked, "openai", "work");

        // Then the sentence says so, naming the provider and the label.
        assert_eq!(sentence, "Signed out of openai account `work`.");
    }

    #[rstest::rstest]
    #[test]
    fn a_refused_sign_out_says_openai_refused_with_its_code() {
        // Given a refused outcome.
        let outcome = SignOutOutcome::Refused {
            error: "invalid_client".to_owned(),
            status: 400,
        };

        // When describing it.
        let sentence = describe_sign_out(&outcome, "openai", "work");

        // Then the sentence names the refusal, the code, and the status.
        assert_eq!(
            sentence,
            "Removed openai account `work` (OpenAI refused to revoke it: invalid_client, HTTP 400). The token may still be valid at OpenAI."
        );
    }

    #[rstest::rstest]
    #[test]
    fn an_unreachable_sign_out_says_the_provider_could_not_be_reached() {
        // Given an unreachable outcome.
        // When describing it.
        let sentence = describe_sign_out(&SignOutOutcome::Unreachable, "openai", "work");

        // Then the sentence says so.
        assert_eq!(
            sentence,
            "Removed openai account `work` (the provider could not be reached to revoke it)."
        );
    }
}
