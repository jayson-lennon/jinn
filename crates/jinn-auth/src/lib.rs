//! Sign-in credentials for LLM providers: "Sign in with ChatGPT" and the
//! flows like it.
//!
//! A provider that authenticates by sign-in issues a short-lived access
//! token, a rotating refresh token, and an identity token. This crate owns
//! every part of that lifecycle, provider by provider:
//!
//! - [`secret`] — a string that never prints itself, so a token cannot leak
//!   through a `Debug` log by accident.
//! - [`credential_store`] — the on-disk record: one entry per signed-in
//!   account, owner-only permissions, atomic writes, and the lock that
//!   serialises refreshes across jinn processes.
//! - [`pkce`], [`loopback`] — the browser half: a fresh verifier, state and
//!   nonce per attempt, and the `127.0.0.1` listener the provider redirects
//!   back to.
//! - [`jwt`] — RS256 identity-token verification against a provider's JWKS.
//! - [`provider`] — the [`OAuthProvider`](provider::OAuthProvider) trait that
//!   names a flow's endpoints and token shapes, with [`openai`] as the first
//!   implementation.
//! - [`sign_in`] — the orchestration: authorize URL, callback, exchange,
//!   verification, save; and the sign-out with its three outcomes.
//! - [`token_source`] — what a request calls at send time to hold a fresh
//!   access token, refreshing under the store's lock when one is due.
//!
//! Nothing here logs, formats, or serialises a token. [`Secret`] redacts its
//! `Debug` and `Display`, and the credential file is the only place a token
//! is written.

/// Installs the process-wide rustls crypto provider (ring) in this crate's
/// test binary. reqwest is built with `rustls-no-provider` (see the workspace
/// `Cargo.toml`), so without a default provider every `reqwest::Client` panics
/// with "No provider set" at construction. Test binaries never run `main()`.
#[cfg(test)]
#[ctor::ctor]
fn install_rustls_provider_for_tests() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub mod credential_store;
pub mod jwt;
pub mod loopback;
pub mod openai;
pub mod pkce;
pub mod provider;
pub mod secret;
pub mod sign_in;
pub mod token_source;

pub use credential_store::{Account, CredentialStore, CredentialStoreError};
pub use provider::OAuthProvider;
pub use sign_in::{
    SignInFailure, SignOutOutcome, describe_replaced_grant, describe_sign_out, run_sign_in,
    run_sign_out,
};
pub use token_source::{TokenSource, TokenSourceError};

/// A report on one line — every context and printable attachment — for a
/// terminal sentence. Never carries a token: the store's attachments are
/// its own messages.
#[must_use]
pub fn describe_report(report: &error_stack::Report<CredentialStoreError>) -> String {
    let mut lines = Vec::new();
    for frame in report.frames() {
        match frame.kind() {
            error_stack::FrameKind::Context(context) => lines.push(context.to_string()),
            error_stack::FrameKind::Attachment(error_stack::AttachmentKind::Printable(message)) => {
                lines.push(message.to_string());
            }
            _ => {}
        }
    }
    lines.join(": ")
}
