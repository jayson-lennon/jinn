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

/// Sends a form-encoded POST and reads the reply, classifying a refusal.
pub(crate) async fn post_form(
    client: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> Result<Value, Report<TokenError>> {
    let response = client
        .post(url)
        .header("accept", "application/json")
        .form(&form.to_vec())
        .send()
        .await
        .map_err(|error| Report::new(TokenError::Transport).attach(format!("{error}")))?;
    let status = response.status().as_u16();
    let body: Value = response
        .json()
        .await
        .map_err(|error| Report::new(TokenError::Transport).attach(format!("{error}")))?;
    if !(200..300).contains(&status) {
        let error = body
            .get("error")
            .and_then(|e| match e {
                Value::String(s) => Some(s.as_str()),
                Value::Object(o) => o.get("code").and_then(Value::as_str),
                _ => None,
            })
            .unwrap_or("unknown")
            .to_owned();
        return Err(Report::new(TokenError::Refused { error, status }));
    }
    Ok(body)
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
