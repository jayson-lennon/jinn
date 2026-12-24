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
use crate::provider::{ExchangeError, OAuthProvider};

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

/// Signs out: revokes at the provider, best effort, then removes the
/// account from the store. `false` when revocation could not be confirmed.
///
/// # Errors
///
/// Returns an error only when the store cannot be written.
pub async fn run_sign_out(
    store: &CredentialStore,
    provider: &OpenAiOAuth,
    label: &str,
) -> Result<bool, Report<CredentialStoreError>> {
    let Some(account) = store.get(provider.name(), label)? else {
        return Ok(true);
    };
    let revoked = provider
        .revoke(&reqwest::Client::new(), &account)
        .await
        .is_ok();
    store.remove(provider.name(), label)?;
    Ok(revoked)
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
