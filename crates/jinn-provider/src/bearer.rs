//! What a service sends as its bearer credential.
//!
//! An API key is known when the factory is built. A sign-in's access token
//! is not: it expires hourly and rotates, so a service that holds one would
//! send a stale token before a long turn ended. [`Bearer::Resolved`] holds
//! the source instead, and the service asks it for the token at the moment
//! each request goes out.

use std::sync::Arc;

use error_stack::Report;

use crate::service::LlmServiceError;

/// The bearer credential a request carries.
#[derive(Debug, Clone)]
pub enum Bearer {
    /// A fixed key, as resolved from the environment at startup.
    Static(String),
    /// A source asked for a fresh token at send time.
    Resolved(Arc<dyn BearerToken>),
}

impl Bearer {
    /// The `Authorization` value for the next request.
    ///
    /// # Errors
    ///
    /// Returns whatever the source returns: [`LlmServiceError::SignInRequired`]
    /// when nobody has signed in, [`LlmServiceError::SignInLapsed`] when the
    /// sign-in has expired, and [`LlmServiceError::ApiKey`] for an empty
    /// static key.
    pub async fn token(&self) -> Result<String, Report<LlmServiceError>> {
        match self {
            Self::Static(key) if key.is_empty() => Err(Report::new(LlmServiceError::ApiKey)),
            Self::Static(key) => Ok(key.clone()),
            Self::Resolved(source) => source.token().await,
        }
    }

    /// Whether this is a fixed key with no sign-in behind it.
    #[must_use]
    pub fn is_static(&self) -> bool {
        matches!(self, Self::Static(_))
    }
}

impl From<String> for Bearer {
    fn from(key: String) -> Self {
        Self::Static(key)
    }
}

/// A send-time token source, as [`Bearer::Resolved`] reads it.
#[async_trait::async_trait]
pub trait BearerToken: Send + Sync + std::fmt::Debug {
    /// A token good for the next request.
    ///
    /// # Errors
    ///
    /// Returns an [`LlmServiceError`] naming why none could be produced.
    async fn token(&self) -> Result<String, Report<LlmServiceError>>;
}
