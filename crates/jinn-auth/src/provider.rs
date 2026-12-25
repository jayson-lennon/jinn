//! What a sign-in flow is, provider by provider.
//!
//! [`OAuthProvider`] names every place one flow differs from another: the
//! endpoints, the scopes, the shape of the token endpoint's answer, and how
//! an identity token is checked. A new provider is one implementation of
//! this trait and one arm in the CLI's dispatch; the store, the listener,
//! the PKCE values, the lock, and the send-time refresh are shared.

use error_stack::Report;
use error_stack::ResultExt as _;
use serde_json::Value;

use crate::credential_store::Account;
use crate::jwt::{Identity, JwtError};
use crate::pkce::Pkce;

/// What a token endpoint's reply failed on.
#[derive(Debug, Clone, wherror::Error)]
#[error(debug)]
pub enum TokenError {
    /// The request did not complete.
    Transport,
    /// The endpoint said no: `error` is its code, `status` its HTTP status.
    Refused {
        /// The endpoint's `error` field, when it sent one.
        error: String,
        /// The HTTP status.
        status: u16,
    },
    /// The reply was not the shape the provider expects.
    Malformed,
}

impl TokenError {
    /// Whether a refused refresh means the credential is dead and the user
    /// must sign in again, as opposed to a fault worth retrying.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Refused { error, .. } => matches!(
                error.as_str(),
                "invalid_grant"
                    | "invalid_refresh_token"
                    | "token_expired"
                    | "refresh_token_expired"
                    | "refresh_token_invalidated"
                    | "refresh_token_reused"
                    | "invalid_client"
            ),
            Self::Transport | Self::Malformed => false,
        }
    }

    /// The endpoint's error code, when it sent one.
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Refused { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Why a code exchange did not produce an account.
#[derive(Debug, Clone, wherror::Error)]
#[error(debug)]
pub enum ExchangeError {
    /// The token endpoint refused or could not be reached.
    Token(TokenError),
    /// The identity token did not verify.
    Identity(JwtError),
    /// A different account signed in than the one being re-authorized.
    DifferentAccount,
}

/// One provider's sign-in flow.
#[async_trait::async_trait]
pub trait OAuthProvider: Send + Sync {
    /// The name the CLI takes: `jinn auth login <name>`.
    fn name(&self) -> &'static str;

    /// The name shown to the user.
    fn display_name(&self) -> &'static str;

    /// The app name sent as a hint at first registration.
    fn agent_name(&self) -> &'static str;

    /// The scopes requested at sign-in.
    fn scopes(&self) -> Vec<String>;

    /// The full authorize URL for an attempt.
    fn authorize_url(
        &self,
        pkce: &Pkce,
        redirect_uri: &str,
        host_id: &str,
        previous: Option<&Account>,
    ) -> String;

    /// The ports to try for the callback, in order, before any free one.
    fn preferred_ports(&self) -> Vec<u16> {
        Vec::new()
    }

    /// Exchanges a granted code for tokens, and returns the account it
    /// establishes. `previous` is the account being re-authorized, when
    /// there is one: its client id is reused and its identity must match.
    ///
    /// # Errors
    ///
    /// Returns an [`ExchangeError`].
    async fn exchange(
        &self,
        client: &reqwest::Client,
        code: &str,
        pkce: &Pkce,
        redirect_uri: &str,
        issued_client_id: Option<&str>,
        previous: Option<&Account>,
        label: &str,
    ) -> Result<Account, Report<ExchangeError>>;

    /// Refreshes `account` and returns its replacement.
    ///
    /// # Errors
    ///
    /// Returns a [`TokenError`]; [`TokenError::is_terminal`] says whether
    /// the credential is dead.
    async fn refresh(
        &self,
        client: &reqwest::Client,
        account: &Account,
    ) -> Result<Account, Report<TokenError>>;

    /// Revokes `account`'s session at the provider, best effort.
    ///
    /// # Errors
    ///
    /// [`TokenError::Refused`] when the endpoint answered a non-2xx
    /// status, whatever the shape of its body — the account was reached
    /// and declined. [`TokenError::Transport`] only when no answer
    /// arrived at all.
    async fn revoke(
        &self,
        client: &reqwest::Client,
        account: &Account,
    ) -> Result<(), Report<TokenError>>;
}

/// The fields every OAuth token endpoint returns, read loosely.
pub(crate) struct TokenReply {
    /// The bearer token.
    pub access_token: String,
    /// The rotating refresh token, absent when the provider kept the old one.
    pub refresh_token: Option<String>,
    /// The identity token.
    pub id_token: Option<String>,
    /// Seconds until the access token expires.
    pub expires_in: i64,
    /// The granted scopes, space separated.
    pub scope: Option<String>,
}

/// Reads a token endpoint's JSON body.
pub(crate) fn parse_token_reply(body: &Value) -> Result<TokenReply, Report<TokenError>> {
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| Report::new(TokenError::Malformed))
        .attach("no access_token")?;
    Ok(TokenReply {
        access_token: access_token.to_owned(),
        refresh_token: body
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        id_token: body
            .get("id_token")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        expires_in: body
            .get("expires_in")
            .and_then(Value::as_i64)
            .unwrap_or(3600),
        scope: body
            .get("scope")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    })
}

/// A token endpoint's answer: the HTTP status it answered with and the
/// body it sent, when that body parsed as JSON.
///
/// Returned by [`post_form_answered`], for the callers that must tell
/// "the endpoint answered no" from "the request did not complete" by
/// the status alone. [`post_form`] folds this into a [`TokenError`] for
/// the exchange and refresh paths, where a non-JSON reply is a malformed
/// one either way.
pub(crate) struct TokenAnswer {
    /// The HTTP status.
    pub status: u16,
    /// The `error` field the body carried, `None` when it carried none
    /// or was not JSON.
    pub error: Option<String>,
    /// The whole body, `None` when it did not parse as JSON.
    pub body: Option<Value>,
}

impl TokenAnswer {
    /// Whether the status is a success.
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The endpoint's `error` code, or `"unknown"` when it sent none.
    #[must_use]
    pub fn error_or_unknown(&self) -> &str {
        self.error.as_deref().unwrap_or("unknown")
    }
}

/// Sends a form-encoded POST and returns what the endpoint answered.
///
/// A [`TokenError::Transport`] means only that no answer arrived: the
/// connection failed, or the reply's body could not be read. A reply
/// that arrived with any status — and a body of any shape — is an
/// [`Ok(TokenAnswer)`]; the caller decides what the status means.
pub(crate) async fn post_form_answered(
    client: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> Result<TokenAnswer, Report<TokenError>> {
    let response = client
        .post(url)
        .header("accept", "application/json")
        .form(&form.to_vec())
        .send()
        .await
        .map_err(|error| Report::new(TokenError::Transport).attach(format!("{error}")))?;
    let status = response.status().as_u16();
    // The body is read as text and parsed loosely: an endpoint that
    // answers a refusal with an empty or HTML body still *answered*, and
    // that fact must survive the parse.
    let text = response
        .text()
        .await
        .map_err(|error| Report::new(TokenError::Transport).attach(format!("{error}")))?;
    let body = serde_json::from_str::<Value>(&text).ok();
    let error = body
        .as_ref()
        .and_then(|body| body.get("error"))
        .and_then(|e| match e {
            Value::String(s) => Some(s.as_str()),
            Value::Object(o) => o.get("code").and_then(Value::as_str),
            _ => None,
        })
        .map(ToOwned::to_owned);
    Ok(TokenAnswer {
        status,
        error,
        body,
    })
}

/// Sends a form-encoded POST and reads the reply, classifying a refusal.
pub(crate) async fn post_form(
    client: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> Result<Value, Report<TokenError>> {
    let answer = post_form_answered(client, url, form).await?;
    if !answer.is_success() {
        return Err(Report::new(TokenError::Refused {
            error: answer.error_or_unknown().to_owned(),
            status: answer.status,
        }));
    }
    // A success whose body is not JSON could not be read as the reply the
    // token endpoint promises: the same Transport classification a body
    // read failure has always carried on this path.
    answer
        .body
        .ok_or_else(|| Report::new(TokenError::Transport).attach("the reply body was not JSON"))
}

/// Verifies `identity` against `previous`, when re-authorizing: the same
/// account must come back, or the sign-in is refused.
pub(crate) fn check_same_account(
    identity: &Identity,
    previous: Option<&Account>,
) -> Result<(), Report<ExchangeError>> {
    let Some(previous) = previous else {
        return Ok(());
    };
    if identity.subject != previous.subject {
        return Err(Report::new(ExchangeError::DifferentAccount));
    }
    Ok(())
}
