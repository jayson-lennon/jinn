//! OpenAI's "Sign in with ChatGPT" for open-source apps.
//!
//! The flow OpenAI publishes for clients that ship their source: the first
//! sign-in registers a client dynamically and the callback carries the
//! issued client id, every later one reuses it. The access token is
//! accepted at OpenAI's public Responses API, where the subscription route
//! accepts a narrower request than the API-key one.

use error_stack::Report;
use error_stack::ResultExt as _;
use jiff::Timestamp;

use crate::credential_store::Account;
use crate::jwt::Jwks;
use crate::pkce::Pkce;
use crate::provider::{
    ExchangeError, OAuthProvider, TokenError, check_same_account, parse_token_reply, post_form,
    post_form_answered,
};
use crate::secret::Secret;

/// The issuer: every endpoint hangs off it.
pub const ISSUER: &str = "https://auth.openai.com";
/// The authorize endpoint.
pub const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
/// The token endpoint.
pub const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
/// The revocation endpoint.
pub const REVOKE_URL: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
/// Where the keys that sign identity tokens are published.
pub const JWKS_URL: &str = "https://auth.openai.com/.well-known/jwks.json";
/// The resource the access token is good for.
pub const RESOURCE: &str = "https://api.openai.com/v1";
/// The client id sent on a first sign-in, before one is issued.
pub const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
/// The scope that lets a token be used for inference.
pub const INFERENCE_SCOPE: &str = "chatgpt.tokens.use.direct";
/// The port OpenAI's own clients use, tried first.
pub const PREFERRED_PORT: u16 = 1455;

/// The scopes requested: identity, offline access, and plan usage.
const SCOPES: &[&str] = &[
    "openid",
    "profile",
    "email",
    "offline_access",
    "resource.invoke",
    INFERENCE_SCOPE,
];

/// Where a flow's endpoints live. OpenAI's by default; tests point every
/// one at a mock.
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// The authorize endpoint the browser visits.
    pub authorize: String,
    /// The token endpoint: exchange and refresh.
    pub token: String,
    /// The revocation endpoint.
    pub revoke: String,
    /// Where the identity-token signing keys are published.
    pub jwks: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            authorize: AUTHORIZE_URL.to_owned(),
            token: TOKEN_URL.to_owned(),
            revoke: REVOKE_URL.to_owned(),
            jwks: JWKS_URL.to_owned(),
        }
    }
}

/// OpenAI's flow.
#[derive(Debug, Clone)]
pub struct OpenAiOAuth {
    endpoints: Endpoints,
    /// The authorize endpoint, parsed once so building a URL cannot fail.
    authorize: reqwest::Url,
    jwks: Jwks,
}

impl Default for OpenAiOAuth {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenAiOAuth {
    /// The flow against OpenAI, with a fresh key cache.
    #[must_use]
    pub fn new() -> Self {
        Self::with_endpoints(Endpoints::default())
    }

    /// The flow against OpenAI's endpoints. A test that needs another
    /// address sets it on the `Endpoints` this carries; the authorize URL
    /// is parsed here, once, and a value that does not parse falls back to
    /// OpenAI's own.
    ///
    /// # Panics
    ///
    /// Never in practice: the fallback is the compile-time constant
    /// [`AUTHORIZE_URL`].
    #[must_use]
    pub fn with_endpoints(endpoints: Endpoints) -> Self {
        #[expect(
            clippy::expect_used,
            reason = "infallible: AUTHORIZE_URL is a constant"
        )]
        let authorize = reqwest::Url::parse(&endpoints.authorize)
            .unwrap_or_else(|_| reqwest::Url::parse(AUTHORIZE_URL).expect(AUTHORIZE_URL));
        let jwks = Jwks::new(endpoints.jwks.clone());
        Self {
            endpoints,
            authorize,
            jwks,
        }
    }

    /// The endpoints this flow talks to.
    #[must_use]
    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }
}

#[async_trait::async_trait]
impl OAuthProvider for OpenAiOAuth {
    fn name(&self) -> &'static str {
        "openai"
    }

    fn display_name(&self) -> &'static str {
        "OpenAI"
    }

    fn agent_name(&self) -> &'static str {
        "jinn"
    }

    fn scopes(&self) -> Vec<String> {
        SCOPES.iter().map(|s| (*s).to_owned()).collect()
    }

    fn authorize_url(
        &self,
        pkce: &Pkce,
        redirect_uri: &str,
        host_id: &str,
        previous: Option<&Account>,
    ) -> String {
        let mut url = self.authorize.clone();
        let issuing = previous.is_none();
        {
            let mut q = url.query_pairs_mut();
            q.append_pair(
                "client_id",
                previous.map_or(DYNAMIC_CLIENT, |a| a.client_id.as_str()),
            );
            q.append_pair("response_type", "code");
            q.append_pair("redirect_uri", redirect_uri);
            q.append_pair("scope", &self.scopes().join(" "));
            q.append_pair("resource", RESOURCE);
            q.append_pair("state", &pkce.state);
            q.append_pair("nonce", &pkce.nonce);
            q.append_pair("code_challenge_method", "S256");
            q.append_pair("code_challenge", &pkce.challenge);
            q.append_pair("ext_agent_host_id", host_id);
            if issuing {
                q.append_pair("agent_name_hint", self.agent_name());
            }
            if let Some(previous) = previous {
                q.append_pair("id_token_hint", previous.id_token.expose());
                if let Some(email) = previous.email.as_deref() {
                    q.append_pair("login_hint", email);
                }
            }
        }
        url.to_string()
    }

    fn preferred_ports(&self) -> Vec<u16> {
        vec![PREFERRED_PORT]
    }

    async fn exchange(
        &self,
        client: &reqwest::Client,
        code: &str,
        pkce: &Pkce,
        redirect_uri: &str,
        issued_client_id: Option<&str>,
        previous: Option<&Account>,
        label: &str,
    ) -> Result<Account, Report<ExchangeError>> {
        let client_id = previous
            .map(|a| a.client_id.as_str())
            .or(issued_client_id)
            .ok_or_else(|| Report::new(ExchangeError::Token(TokenError::Malformed)))
            .attach("a first registration returned no client id")?;
        if client_id == DYNAMIC_CLIENT {
            return Err(Report::new(ExchangeError::Token(TokenError::Malformed)))
                .attach("the callback returned the registration sentinel as the client id");
        }
        if let (Some(previous), Some(issued)) = (previous, issued_client_id)
            && issued != previous.client_id
        {
            return Err(Report::new(ExchangeError::Token(TokenError::Malformed)))
                .attach("the callback returned a different client id than the saved registration");
        }
        let body = post_form(
            client,
            &self.endpoints.token,
            &[
                ("grant_type", "authorization_code"),
                ("client_id", client_id),
                ("code", code),
                ("code_verifier", pkce.verifier.as_str()),
                ("redirect_uri", redirect_uri),
                ("resource", RESOURCE),
            ],
        )
        .await
        .map_err(|report| {
            Report::new(ExchangeError::Token(report.current_context().clone()))
                .attach(format!("{report:?}"))
        })?;
        let reply = parse_token_reply(&body).map_err(|report| {
            Report::new(ExchangeError::Token(report.current_context().clone()))
        })?;
        tracing::info!(
            provider = %self.name(),
            label = %label,
            issued_client_id = issued_client_id.is_some(),
            previous_account = previous.is_some(),
            rotated = reply.refresh_token.is_some(),
            expires_in_s = reply.expires_in,
            "sign-in exchanged: access token received"
        );
        let id_token = reply
            .id_token
            .as_deref()
            .ok_or_else(|| Report::new(ExchangeError::Token(TokenError::Malformed)))
            .attach("no id_token")?;
        let identity = self
            .jwks
            .verify(id_token, ISSUER, client_id, &pkce.nonce, Timestamp::now())
            .await
            .map_err(|report| {
                Report::new(ExchangeError::Identity(report.current_context().clone()))
            })?;
        check_same_account(&identity, previous)?;
        let now = Timestamp::now().as_second();
        Ok(Account {
            label: label.to_owned(),
            client_id: client_id.to_owned(),
            subject: identity.subject.clone(),
            email: identity.email.clone(),
            id_token: Secret::new(id_token.to_owned()),
            access_token: Secret::new(reply.access_token),
            // A reply without a refresh token keeps the previous account's;
            // neither is unwrapped to do it.
            refresh_token: reply
                .refresh_token
                .as_deref()
                .map(Secret::from_slice)
                .or_else(|| previous.map(|a| a.refresh_token.clone()))
                .ok_or_else(|| Report::new(ExchangeError::Token(TokenError::Malformed)))
                .attach("no refresh_token")?,
            expires_at: now + reply.expires_in,
            saved_at: now,
            scopes: reply
                .scope
                .as_deref()
                .map_or_else(Vec::new, |s| s.split(' ').map(ToOwned::to_owned).collect()),
        })
    }

    async fn refresh(
        &self,
        client: &reqwest::Client,
        account: &Account,
    ) -> Result<Account, Report<TokenError>> {
        let body = post_form(
            client,
            &self.endpoints.token,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", account.client_id.as_str()),
                ("refresh_token", account.refresh_token.expose()),
                ("resource", RESOURCE),
            ],
        )
        .await?;
        let reply = parse_token_reply(&body)?;
        tracing::debug!(
            provider = %self.name(),
            label = %account.label,
            rotated = reply.refresh_token.is_some(),
            expires_in_s = reply.expires_in,
            "token endpoint answered the refresh"
        );
        let now = Timestamp::now().as_second();
        let mut next = account.clone();
        next.access_token = Secret::new(reply.access_token);
        // A reply without a refresh token keeps the one in hand: the
        // provider did not rotate it, and clearing it would brick the
        // account on the next refresh.
        if let Some(refresh) = reply.refresh_token {
            next.refresh_token = Secret::new(refresh);
        }
        if let Some(id_token) = reply.id_token {
            next.id_token = Secret::new(id_token);
        }
        next.expires_at = now + reply.expires_in;
        next.saved_at = now;
        if let Some(scope) = reply.scope {
            next.scopes = scope.split(' ').map(ToOwned::to_owned).collect();
        }
        Ok(next)
    }

    async fn revoke(
        &self,
        client: &reqwest::Client,
        account: &Account,
    ) -> Result<(), Report<TokenError>> {
        // Read by status, not through `post_form`: a revocation the
        // endpoint declines with an empty or HTML body was still
        // answered, and the sign-out must report it as a refusal rather
        // than as an endpoint that could not be reached.
        let answer = post_form_answered(
            client,
            &self.endpoints.revoke,
            &[
                ("token", account.refresh_token.expose()),
                ("token_type_hint", "refresh_token"),
                ("client_id", account.client_id.as_str()),
            ],
        )
        .await?;
        if answer.is_success() {
            return Ok(());
        }
        Err(Report::new(TokenError::Refused {
            error: answer.error_or_unknown().to_owned(),
            status: answer.status,
        }))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;
    use crate::jwt::tests::{public_numbers, serve_jwks, sign};
    use crate::secret::tests::capture_traces;

    /// An `OpenAiOAuth` whose token endpoint is a mock and whose JWKS is a
    /// loopback server holding the test key, plus a `Pkce` whose nonce the
    /// caller bakes into the ID token it serves.
    struct Rig {
        oauth: OpenAiOAuth,
        pkce: Pkce,
        /// Kept alive so the mock keeps serving.
        _server: mockito::ServerGuard,
    }

    async fn rig(token_reply: serde_json::Value) -> (Rig, String) {
        let (n, e) = public_numbers();
        let jwks_port =
            serve_jwks(serde_json::json!({"keys": [{"kty": "RSA", "kid": "k1", "n": n, "e": e}]}))
                .await;
        let mut server = mockito::Server::new_async().await;
        let pkce = Pkce::generate();
        let id_token = sign(
            &serde_json::json!({"alg": "RS256", "kid": "k1", "typ": "JWT"}),
            &serde_json::json!({
                "iss": ISSUER,
                "sub": "user_1",
                "aud": "oaiapp_1",
                "exp": jiff::Timestamp::now().as_second() + 600,
                "nonce": pkce.nonce,
                "email": "me@example.com",
            }),
        );
        let reply = {
            let mut reply = token_reply;
            reply
                .as_object_mut()
                .expect("the reply is an object")
                .insert(
                    "id_token".to_owned(),
                    serde_json::Value::String(id_token.clone()),
                );
            reply
        };
        server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(reply.to_string())
            .create_async()
            .await;
        let base = server.url().replace("/token", "");
        let oauth = OpenAiOAuth::with_endpoints(Endpoints {
            token: format!("{base}/token"),
            jwks: format!("http://127.0.0.1:{jwks_port}/jwks.json"),
            ..Endpoints::default()
        });
        (
            Rig {
                oauth,
                pkce,
                _server: server,
            },
            id_token,
        )
    }

    #[rstest::rstest]
    #[test]
    fn a_sign_in_is_traced_without_any_token() {
        // Given the token endpoint's reply, and every secret the exchange
        // will handle, captured up front so the closure owns nothing borrowed.
        let reply = serde_json::json!({
            "access_token": "NEW_ACCESS", "refresh_token": "NEW_REFRESH", "expires_in": 3600,
            "scope": "openid chatgpt.tokens.use.direct",
        });

        // When exchanging a code for a first sign-in, with every trace event
        // captured. The runtime is built inside the capture thread so the
        // subscriber and the future it polls share one thread for the whole
        // exchange, including the JWKS server the rig spawns.
        let (traces, secrets) = capture_traces(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let (rig, id_token) = rt.block_on(rig(reply));
            let (verifier, nonce) = (rig.pkce.verifier.clone(), rig.pkce.nonce.clone());
            let secrets = vec![
                "NEW_ACCESS".to_owned(),
                "NEW_REFRESH".to_owned(),
                id_token,
                "the-code".to_owned(),
                verifier,
                nonce,
            ];
            rt.block_on(async {
                let client = reqwest::Client::new();
                let account = rig
                    .oauth
                    .exchange(
                        &client,
                        "the-code",
                        &rig.pkce,
                        "http://127.0.0.1:1455/auth/callback",
                        Some("oaiapp_1"),
                        None,
                        "me",
                    )
                    .await
                    .expect("an account");
                assert_eq!(account.access_token.expose(), "NEW_ACCESS");
            });
            secrets
        });

        // Then the trace says the exchange happened, and no secret value is in it.
        assert!(traces.contains("sign-in exchanged"), "{traces}");
        assert!(
            secrets.iter().all(|s| !traces.contains(s.as_str())),
            "a secret reached the trace:\n{traces}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn a_re_authorization_keeps_the_old_refresh_token_and_traces_no_secret() {
        // Given a previous account with a refresh token, and a reply without one.
        let reply = serde_json::json!({"access_token": "NEW_ACCESS", "expires_in": 3600});
        let previous = Account {
            label: "me".to_owned(),
            client_id: "oaiapp_1".to_owned(),
            subject: "user_1".to_owned(),
            email: Some("me@example.com".to_owned()),
            id_token: Secret::from_slice("old.id.sig"),
            access_token: Secret::from_slice("OLD_ACCESS"),
            refresh_token: Secret::from_slice("OLD_REFRESH"),
            expires_at: 0,
            saved_at: 0,
            scopes: vec![],
        };

        // When exchanging under that previous account, with every trace event captured.
        let expected_refresh = previous.refresh_token.clone();
        let (traces, account) = capture_traces(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let (rig, _id_token) = rt.block_on(rig(reply));
            rt.block_on(async {
                let client = reqwest::Client::new();
                rig.oauth
                    .exchange(
                        &client,
                        "the-code",
                        &rig.pkce,
                        "http://127.0.0.1:1455/auth/callback",
                        Some("oaiapp_1"),
                        Some(&previous),
                        "me",
                    )
                    .await
                    .expect("an account")
            })
        });

        // Then the new account still carries the old refresh token, as a Secret, never unwrapped.
        assert_eq!(account.refresh_token, expected_refresh);
        assert_eq!(account.access_token.expose(), "NEW_ACCESS");

        // And no secret value, old or new, is in the trace.
        assert!(traces.contains("sign-in exchanged"), "{traces}");
        assert!(
            !traces.contains("OLD_REFRESH")
                && !traces.contains("NEW_ACCESS")
                && !traces.contains("old.id.sig"),
            "a secret reached the trace:\n{traces}"
        );
    }
}
