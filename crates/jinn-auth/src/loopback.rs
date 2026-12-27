//! The `127.0.0.1` listener a provider redirects the browser back to.
//!
//! The listener binds before the browser opens, so the port is known when
//! the authorize URL is built. It serves exactly one request: the callback
//! carrying `code` and `state`, or an `error`. Any other request on the
//! port — a favicon probe, a stray prefetch — is answered and ignored so
//! the listener keeps waiting for the real one.

use std::net::SocketAddr;

use error_stack::Report;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

/// The path every provider's callback uses; only the port may vary.
pub const CALLBACK_PATH: &str = "/auth/callback";

/// How long the listener waits for the browser to come back.
pub const CALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// What the browser sent back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Callback {
    /// The provider granted: an authorization code and the state sent out.
    Granted {
        /// The one-use code to exchange.
        code: String,
        /// The state from the authorize URL, to compare.
        state: String,
        /// The client id the provider issued, on a first registration.
        client_id: Option<String>,
    },
    /// The user declined, or the provider refused.
    Denied {
        /// The provider's error code.
        error: String,
    },
}

/// A listener bound and waiting for one callback.
pub struct LoopbackListener {
    listener: TcpListener,
    /// The full `http://127.0.0.1:<port>/auth/callback` URL.
    redirect_uri: String,
}

/// Why a callback never arrived.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub enum LoopbackError {
    /// The port could not be bound.
    Bind,
    /// The browser did not come back in time.
    Timeout,
}

impl LoopbackListener {
    /// Binds a loopback port, taking the first free one from `preferred`.
    ///
    /// # Errors
    ///
    /// Returns [`LoopbackError::Bind`] when no port can be bound.
    pub async fn bind(preferred: &[u16]) -> Result<Self, Report<LoopbackError>> {
        let listener = bind_any(preferred).await.ok_or(LoopbackError::Bind)?;
        let port = listener
            .local_addr()
            .map_err(|error| Report::new(LoopbackError::Bind).attach(error.to_string()))?
            .port();
        Ok(Self {
            listener,
            redirect_uri: format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
        })
    }

    /// The URL the browser is sent back to.
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Waits for the callback whose `state` matches `expected`.
    ///
    /// A callback with another `state` is answered with an error page and
    /// ignored: it is not this attempt's. A request for any other path is
    /// answered and ignored.
    ///
    /// # Errors
    ///
    /// Returns [`LoopbackError::Timeout`] after [`CALLBACK_TIMEOUT`].
    pub async fn wait(self, expected_state: &str) -> Result<Callback, Report<LoopbackError>> {
        let deadline = tokio::time::Instant::now() + CALLBACK_TIMEOUT;
        loop {
            let (mut socket, _) =
                match tokio::time::timeout_at(deadline, self.listener.accept()).await {
                    Ok(Ok(accepted)) => accepted,
                    Ok(Err(_)) => continue,
                    Err(_) => return Err(Report::new(LoopbackError::Timeout)),
                };
            let Some(request) = read_request(&mut socket).await else {
                continue;
            };
            let Some((path, query)) = request.split_once('?') else {
                respond(&mut socket, 404, "Not found").await;
                continue;
            };
            if path != CALLBACK_PATH {
                respond(&mut socket, 404, "Not found").await;
                continue;
            }
            let params = parse_query(query);
            if let Some(error) = params.get("error") {
                respond(
                    &mut socket,
                    200,
                    "Sign-in cancelled. You can close this tab.",
                )
                .await;
                return Ok(Callback::Denied {
                    error: error.clone(),
                });
            }
            let Some(state) = params.get("state") else {
                respond(&mut socket, 400, "Missing state.").await;
                continue;
            };
            if state != expected_state {
                tracing::warn!("callback with unknown state ignored");
                respond(&mut socket, 400, "Unknown sign-in attempt. Close this tab.").await;
                continue;
            }
            let Some(code) = params.get("code") else {
                respond(&mut socket, 400, "Missing code.").await;
                continue;
            };
            respond(
                &mut socket,
                200,
                "Signed in. You can close this tab and return to jinn.",
            )
            .await;
            return Ok(Callback::Granted {
                code: code.clone(),
                state: state.clone(),
                client_id: params.get("client_id").cloned(),
            });
        }
    }
}

async fn bind_any(preferred: &[u16]) -> Option<TcpListener> {
    let addr = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    for port in preferred {
        if let Ok(listener) = TcpListener::bind(addr(*port)).await {
            return Some(listener);
        }
    }
    TcpListener::bind(addr(0)).await.ok()
}

/// Reads one request's request line and drains its headers.
async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    loop {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        if let Some(read) = chunk.get(..n) {
            buf.extend_from_slice(read);
        }
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next()?;
    let mut parts = line.split_whitespace();
    let _method = parts.next()?;
    let target = parts.next()?;
    if !target.starts_with('/') {
        return None;
    }
    Some(target.to_owned())
}

async fn respond(socket: &mut tokio::net::TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    let page = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nContent-Length: {}\r\n\r\n<html><body style=\"font-family:sans-serif;padding:2rem\">{body}</body></html>",
        body.len() + 58
    );
    let _ = socket.write_all(page.as_bytes()).await;
    let _ = socket.shutdown().await;
}

fn parse_query(query: &str) -> std::collections::HashMap<String, String> {
    form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;

    async fn get(url: &str) -> Option<String> {
        reqwest::get(url).await.ok()?.text().await.ok()
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_callback_with_the_right_state_is_granted() {
        // Given a listener and a pending attempt.
        let listener = LoopbackListener::bind(&[0]).await.expect("bind");
        let url = listener.redirect_uri().to_owned();
        let waiter = tokio::spawn(async move { listener.wait("s1").await });

        // When the browser redirects back with the state sent out.
        let page = get(&format!("{url}?code=c1&state=s1&client_id=oaiapp_x")).await;

        // Then the attempt is granted with the code and the issued client.
        let callback = waiter.await.expect("join").expect("callback");
        assert_eq!(
            callback,
            Callback::Granted {
                code: "c1".to_owned(),
                state: "s1".to_owned(),
                client_id: Some("oaiapp_x".to_owned()),
            }
        );
        assert!(page.expect("a page").contains("Signed in"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_callback_with_another_state_is_ignored_and_the_listener_keeps_waiting() {
        // Given a listener and a pending attempt.
        let listener = LoopbackListener::bind(&[0]).await.expect("bind");
        let url = listener.redirect_uri().to_owned();
        let waiter = tokio::spawn(async move { listener.wait("s1").await });

        // When a callback arrives with the wrong state, then the right one.
        let _ = get(&format!("{url}?code=evil&state=nope")).await;
        let _ = get(&format!("{url}?code=c1&state=s1")).await;

        // Then only the right one is granted.
        let callback = waiter.await.expect("join").expect("callback");
        assert!(matches!(callback, Callback::Granted { code, .. } if code == "c1"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_declined_callback_reports_denied() {
        // Given a listener and a pending attempt.
        let listener = LoopbackListener::bind(&[0]).await.expect("bind");
        let url = listener.redirect_uri().to_owned();
        let waiter = tokio::spawn(async move { listener.wait("s1").await });

        // When the provider redirects back with an error.
        let _ = get(&format!("{url}?error=access_denied&state=s1")).await;

        // Then the attempt reports denied.
        let callback = waiter.await.expect("join").expect("callback");
        assert_eq!(
            callback,
            Callback::Denied {
                error: "access_denied".to_owned()
            }
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_redirect_uri_is_loopback_with_the_callback_path() {
        // Given a bound listener.
        let listener = LoopbackListener::bind(&[0]).await.expect("bind");

        // When reading its redirect URI.
        let uri = listener.redirect_uri().to_owned();
        drop(listener);

        // Then it is 127.0.0.1, not localhost, on the callback path.
        assert!(uri.starts_with("http://127.0.0.1:"));
        assert!(uri.ends_with(CALLBACK_PATH));
    }
}
