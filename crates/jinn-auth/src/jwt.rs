//! RS256 identity-token verification against a provider's published keys.
//!
//! An identity token is a JWT: three base64url parts naming the signing
//! key, the claims, and the signature. Nothing in it is trusted until the
//! signature is checked against a key the issuer publishes at a fixed JWKS
//! URL, and never a key the token itself points at.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine as _;
use error_stack::{Report, ResultExt as _};
use serde_json::Value;

/// What went wrong verifying an identity token.
#[derive(Debug, Clone, wherror::Error)]
#[error(debug)]
pub enum JwtError {
    /// The token is not three base64url parts, or a part is not JSON.
    Malformed,
    /// The header does not name RS256 and a key id.
    BadHeader,
    /// The key set could not be fetched or parsed, or has no such key.
    KeySet,
    /// The signature does not verify.
    Signature,
    /// A claim is missing or wrong: issuer, audience, expiry, nonce, subject.
    Claims,
}

/// A verified identity token: the claims, after every check passed.
#[derive(Debug, Clone)]
pub struct Identity {
    /// The issuer, as the token names it.
    pub issuer: String,
    /// The stable subject: the account's identity.
    pub subject: String,
    /// The email, when the token carries one.
    pub email: Option<String>,
    /// The display name, when the token carries one.
    pub name: Option<String>,
    /// Every claim, for provider-specific reads.
    pub claims: Value,
}

/// A cache of one issuer's keys, refreshed when an unknown key id appears.
#[derive(Clone)]
pub struct Jwks {
    url: String,
    client: reqwest::Client,
    inner: Arc<tokio::sync::Mutex<HashMap<String, Vec<u8>>>>,
}

impl std::fmt::Debug for Jwks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jwks")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl Jwks {
    /// A cache over the keys at `url`.
    #[must_use]
    pub fn new<S>(url: S) -> Self
    where
        S: Into<String>,
    {
        Self {
            url: url.into(),
            client: reqwest::Client::new(),
            inner: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }

    /// The cache's URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Verifies `token` and returns its claims.
    ///
    /// # Errors
    ///
    /// Returns the first [`JwtError`] that applies.
    pub async fn verify(
        &self,
        token: &str,
        expected_issuer: &str,
        expected_audience: &str,
        expected_nonce: &str,
        now: jiff::Timestamp,
    ) -> Result<Identity, Report<JwtError>> {
        let (header, claims, signing_input, signature) = decode(token)?;
        if header.get("alg").and_then(Value::as_str) != Some("RS256") {
            return Err(Report::new(JwtError::BadHeader)).attach("alg is not RS256");
        }
        let Some(kid) = header.get("kid").and_then(Value::as_str) else {
            return Err(Report::new(JwtError::BadHeader)).attach("no kid");
        };
        let key = self.key_for(kid).await?;
        verify_signature(&key, &signing_input, &signature)?;

        check_claims(
            &claims,
            expected_issuer,
            expected_audience,
            expected_nonce,
            now,
        )?;

        Ok(Identity {
            issuer: string_claim(&claims, "iss").unwrap_or_default(),
            subject: string_claim(&claims, "sub").unwrap_or_default(),
            email: string_claim(&claims, "email"),
            name: string_claim(&claims, "name"),
            claims,
        })
    }

    /// The DER `RSAPublicKey` bytes for `kid`, fetching the key set
    /// when the cache has never seen it.
    async fn key_for(&self, kid: &str) -> Result<Vec<u8>, Report<JwtError>> {
        if let Some(key) = self.inner.lock().await.get(kid) {
            return Ok(key.clone());
        }
        self.refresh().await?;
        self.inner
            .lock()
            .await
            .get(kid)
            .cloned()
            .ok_or_else(|| Report::new(JwtError::KeySet))
            .attach("no key with that kid")
    }

    /// Fetches the key set and replaces the cache.
    async fn refresh(&self) -> Result<(), Report<JwtError>> {
        let response = self
            .client
            .get(&self.url)
            .send()
            .await
            .map_err(|error| Report::new(JwtError::KeySet).attach(format!("{error}")))?;
        let body: Value = response
            .json()
            .await
            .map_err(|error| Report::new(JwtError::KeySet).attach(format!("{error}")))?;
        let mut keys = HashMap::new();
        for key in body
            .get("keys")
            .and_then(Value::as_array)
            .ok_or_else(|| Report::new(JwtError::KeySet).attach("no keys array".to_owned()))?
        {
            let (Some(kid), Some(n), Some(e)) = (
                key.get("kid").and_then(Value::as_str),
                key.get("n").and_then(Value::as_str),
                key.get("e").and_then(Value::as_str),
            ) else {
                continue;
            };
            let (Ok(n), Ok(e)) = (
                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(n),
                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(e),
            ) else {
                continue;
            };
            keys.insert(kid.to_owned(), rsa_public_key_der(&n, &e));
        }
        *self.inner.lock().await = keys;
        Ok(())
    }
}

/// A top-level string claim, when present and a string.
fn string_claim(claims: &Value, key: &str) -> Option<String> {
    claims
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

/// Splits a JWT into its header, claims, the signed bytes, and the signature.
/// A decoded JWT: header, claims, the signed bytes, and the signature.
type Decoded = (Value, Value, Vec<u8>, Vec<u8>);

fn decode(token: &str) -> Result<Decoded, Report<JwtError>> {
    let mut parts = token.split('.');
    let (h, p, s) = (
        parts.next().ok_or(JwtError::Malformed)?,
        parts.next().ok_or(JwtError::Malformed)?,
        parts.next().ok_or(JwtError::Malformed)?,
    );
    if parts.next().is_some() {
        return Err(Report::new(JwtError::Malformed));
    }
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let decode = |part: &str| {
        engine
            .decode(part)
            .map_err(|error| Report::new(JwtError::Malformed).attach(format!("base64: {error}")))
    };
    let header = serde_json::from_slice(&decode(h)?)
        .map_err(|error| Report::new(JwtError::Malformed).attach(format!("header: {error}")))?;
    let claims = serde_json::from_slice(&decode(p)?)
        .map_err(|error| Report::new(JwtError::Malformed).attach(format!("claims: {error}")))?;
    let mut signing_input = String::with_capacity(h.len() + p.len() + 1);
    signing_input.push_str(h);
    signing_input.push('.');
    signing_input.push_str(p);
    Ok((header, claims, signing_input.into_bytes(), decode(s)?))
}

/// Checks the claims a sign-in depends on.
fn check_claims(
    claims: &Value,
    issuer: &str,
    audience: &str,
    nonce: &str,
    now: jiff::Timestamp,
) -> Result<(), Report<JwtError>> {
    let claim = |name: &str| claims.get(name).and_then(Value::as_str);
    if claim("iss") != Some(issuer) {
        return Err(Report::new(JwtError::Claims)).attach("issuer");
    }
    let aud = match claims.get("aud") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !aud.contains(&audience) {
        return Err(Report::new(JwtError::Claims)).attach("audience");
    }
    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| Report::new(JwtError::Claims))
        .attach("no exp")?;
    let exp = jiff::Timestamp::from_second(exp)
        .map_err(|error| Report::new(JwtError::Claims).attach(format!("exp: {error}")))?;
    if now >= exp {
        return Err(Report::new(JwtError::Claims)).attach("expired");
    }
    if claim("nonce") != Some(nonce) {
        return Err(Report::new(JwtError::Claims)).attach("nonce");
    }
    if claim("sub").is_none_or(str::is_empty) {
        return Err(Report::new(JwtError::Claims)).attach("subject");
    }
    Ok(())
}

/// Encodes an RSA modulus and exponent as the DER `ring` takes for an RSA
/// public key: `RSAPublicKey ::= SEQUENCE { modulus INTEGER, exponent INTEGER }`.
/// Built by hand because the workspace carries no DER crate.
fn rsa_public_key_der(n: &[u8], e: &[u8]) -> Vec<u8> {
    der::sequence(&[der::integer(n), der::integer(e)])
}

/// Minimal DER encoding: definite lengths, big-endian, minimal form.
mod der {
    /// A `tag`-tagged value with its length.
    pub fn tagged(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        out.extend(len(content));
        out.extend_from_slice(content);
        out
    }

    /// A `SEQUENCE` of encoded children.
    pub fn sequence(children: &[Vec<u8>]) -> Vec<u8> {
        tagged(0x30, &children.concat())
    }

    /// An `INTEGER` from an unsigned big-endian magnitude, with a leading
    /// zero when the high bit would read as a sign.
    pub fn integer(magnitude: &[u8]) -> Vec<u8> {
        let first = magnitude
            .iter()
            .position(|b| *b != 0)
            .unwrap_or(magnitude.len());
        let trimmed = magnitude.get(first..).unwrap_or_default();
        let mut content: Vec<u8> = Vec::new();
        if trimmed.first().is_some_and(|b| b & 0x80 != 0) {
            content.push(0);
        }
        content.extend_from_slice(trimmed);
        if content.is_empty() {
            content.push(0);
        }
        tagged(0x02, &content)
    }

    /// A DER definite length: short form under 128, long form otherwise.
    pub fn len(content: &[u8]) -> Vec<u8> {
        if content.len() < 0x80 {
            vec![content.len() as u8]
        } else if content.len() <= 0xff {
            vec![0x81, content.len() as u8]
        } else {
            vec![0x82, (content.len() >> 8) as u8, (content.len() as u8)]
        }
    }
}

fn verify_signature(
    spki: &[u8],
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), Report<JwtError>> {
    let key =
        ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, spki);
    key.verify(signing_input, signature)
        .map_err(|error| Report::new(JwtError::Signature).attach(error.to_string()))
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]

    use super::*;
    use marked_path::MarkedPathAccess as _;
    use std::io::Write as _;

    /// A 2048-bit RSA key generated for this test and nothing else.
    pub(crate) const TEST_KEY_PEM: &str = include_str!("../testdata/rsa_test_key.pem");

    const ISS: &str = "https://issuer.example";
    const AUD: &str = "app_1";

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// The test key's `(modulus, exponent)` as base64url, as a JWKS spells
    /// them, read from `openssl rsa -text`'s hex.
    pub(crate) fn public_numbers() -> (String, String) {
        let dir = jinn_testutil::tempdir();
        let key = dir.path.as_path().join("key.pem");
        std::fs::write(&key, TEST_KEY_PEM).expect("write key");
        let run = |args: &[&str]| {
            let out = std::process::Command::new("openssl")
                .arg("rsa")
                .arg("-in")
                .arg(&key)
                .args(args)
                .output()
                .expect("openssl rsa");
            String::from_utf8(out.stdout).expect("utf8")
        };
        let modulus_hex = run(&["-noout", "-modulus"])
            .lines()
            .find_map(|l| l.strip_prefix("Modulus="))
            .expect("modulus")
            .to_owned();
        let exponent_hex = run(&["-noout", "-text"])
            .lines()
            .find_map(|l| l.split_once("publicExponent: "))
            .and_then(|(_, rest)| rest.split_once(" ("))
            .map(|(_, hex)| {
                hex.trim_end_matches(')')
                    .trim_start_matches("0x")
                    .to_owned()
            })
            .expect("exponent");
        (hex_to_b64url(&modulus_hex), hex_to_b64url(&exponent_hex))
    }

    fn hex_to_b64url(hex: &str) -> String {
        // Odd-length hex has an implicit leading zero.
        let hex = if hex.len() % 2 == 1 {
            format!("0{hex}")
        } else {
            hex.to_owned()
        };
        let bytes: Vec<u8> = hex
            .as_bytes()
            .chunks(2)
            .map(|pair| {
                let digit = std::str::from_utf8(pair).expect("hex is ascii");
                u8::from_str_radix(digit, 16).expect("two hex digits")
            })
            .collect();
        b64(&bytes)
    }

    /// Serves `body` as a JWKS on a loopback port, forever; returns the port.
    pub(crate) async fn serve_jwks(body: serde_json::Value) -> u16 {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let body = body.to_string();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    continue;
                };
                let page = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(page.as_bytes()).await;
            }
        });
        port
    }

    /// Signs `header.claims` with the test key, RS256, via openssl.
    pub(crate) fn sign(header: &Value, claims: &Value) -> String {
        let dir = jinn_testutil::tempdir();
        let key = dir.path.as_path().join("key.pem");
        std::fs::write(&key, TEST_KEY_PEM).expect("write key");
        let input = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        let input_path = dir.path.as_path().join("input");
        std::fs::write(&input_path, &input).expect("write input");
        let sig = std::process::Command::new("openssl")
            .args(["dgst", "-sha256", "-sign"])
            .arg(&key)
            .arg(&input_path)
            .output()
            .expect("openssl dgst");
        assert!(
            sig.status.success(),
            "{}",
            String::from_utf8_lossy(&sig.stderr)
        );
        format!("{input}.{}", b64(&sig.stdout))
    }

    fn good_claims() -> Value {
        serde_json::json!({
            "iss": ISS, "sub": "user_1", "aud": AUD,
            "exp": jiff::Timestamp::now().as_second() + 600, "nonce": "n1",
            "email": "me@example.com",
        })
    }

    /// A verifier over a JWKS serving the test key, plus a token signed by it.
    async fn signed(claims: Value, kid: &str) -> (Jwks, String) {
        let (n, e) = public_numbers();
        let port =
            serve_jwks(serde_json::json!({"keys": [{"kty": "RSA", "kid": "k1", "n": n, "e": e}]}))
                .await;
        (
            Jwks::new(format!("http://127.0.0.1:{port}/jwks.json")),
            sign(
                &serde_json::json!({"alg": "RS256", "kid": kid, "typ": "JWT"}),
                &claims,
            ),
        )
    }

    #[rstest::rstest]
    fn the_hand_rolled_rsa_public_key_matches_openssl() {
        // Given the test key's modulus and exponent as a JWKS spells them.
        let (n, e) = public_numbers();
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&n)
            .expect("n");
        let e = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&e)
            .expect("e");

        // When encoding them as `ring` wants an RSA public key.
        let mine = rsa_public_key_der(&n, &e);

        // Then it is byte-identical to openssl's `RSAPublicKey` encoding.
        let dir = jinn_testutil::tempdir();
        let key = dir.path.as_path().join("key.pem");
        std::fs::write(&key, TEST_KEY_PEM).expect("write key");
        let pub_pem = std::process::Command::new("openssl")
            .args(["pkey", "-pubout"])
            .arg("-in")
            .arg(&key)
            .output()
            .expect("pubout")
            .stdout;
        let mut child = std::process::Command::new("openssl")
            .args(["rsa", "-pubin", "-RSAPublicKey_out", "-outform", "DER"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("openssl rsa");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(&pub_pem)
            .expect("write");
        let openssl = child.wait_with_output().expect("openssl").stdout;
        assert_eq!(mine, openssl);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_token_signed_by_a_published_key_verifies() {
        // Given a JWKS serving the test key, and a token signed with it.
        let (jwks, token) = signed(good_claims(), "k1").await;

        // When verifying it.
        let identity = jwks
            .verify(&token, ISS, AUD, "n1", jiff::Timestamp::now())
            .await;

        // Then the identity carries the claims.
        let identity = identity.expect("verifies");
        assert_eq!(identity.subject, "user_1");
        assert_eq!(identity.email.as_deref(), Some("me@example.com"));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_tampered_payload_is_refused() {
        // Given a token whose payload was changed after signing.
        let (jwks, token) = signed(good_claims(), "k1").await;
        let mut parts = token.split('.').map(ToOwned::to_owned).collect::<Vec<_>>();
        parts[1] = b64(br#"{"iss":"https://issuer.example","sub":"attacker","aud":"app_1","exp":9999999999,"nonce":"n1"}"#);

        // When verifying it.
        let result = jwks
            .verify(&parts.join("."), ISS, AUD, "n1", jiff::Timestamp::now())
            .await;

        // Then the signature check refuses it.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::Signature)));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_wrong_nonce_is_refused() {
        // Given a token carrying a nonce other than the attempt's.
        let (jwks, token) = signed(good_claims(), "k1").await;

        // When verifying it against a different nonce.
        let result = jwks
            .verify(&token, ISS, AUD, "n-other", jiff::Timestamp::now())
            .await;

        // Then the claims check refuses it.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::Claims)));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn an_expired_token_is_refused() {
        // Given a token whose expiry has passed.
        let mut claims = good_claims();
        claims["exp"] = serde_json::json!(jiff::Timestamp::now().as_second() - 1);
        let (jwks, token) = signed(claims, "k1").await;

        // When verifying it.
        let result = jwks
            .verify(&token, ISS, AUD, "n1", jiff::Timestamp::now())
            .await;

        // Then the claims check refuses it.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::Claims)));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_token_for_another_audience_is_refused() {
        // Given a token issued to another client.
        let (jwks, token) = signed(good_claims(), "k1").await;

        // When verifying it against this client's id.
        let result = jwks
            .verify(&token, ISS, "someone_else", "n1", jiff::Timestamp::now())
            .await;

        // Then the claims check refuses it.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::Claims)));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_token_for_an_unknown_key_is_refused() {
        // Given a token naming a key the set does not publish.
        let (jwks, token) = signed(good_claims(), "k-missing").await;

        // When verifying it.
        let result = jwks
            .verify(&token, ISS, AUD, "n1", jiff::Timestamp::now())
            .await;

        // Then the key lookup refuses it before any signature is checked.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::KeySet)));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_token_with_a_non_rs256_alg_is_refused() {
        // Given a token whose header says HS256, whatever its signature.
        let (n, e) = public_numbers();
        let port =
            serve_jwks(serde_json::json!({"keys": [{"kty": "RSA", "kid": "k1", "n": n, "e": e}]}))
                .await;
        let jwks = Jwks::new(format!("http://127.0.0.1:{port}/jwks.json"));
        let token = format!(
            "{}.{}.{}",
            b64(br#"{"alg":"HS256","kid":"k1"}"#),
            b64(good_claims().to_string().as_bytes()),
            b64(b"not a signature")
        );

        // When verifying it.
        let result = jwks
            .verify(&token, ISS, AUD, "n1", jiff::Timestamp::now())
            .await;

        // Then the header check refuses it.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::BadHeader)));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_malformed_token_is_refused() {
        // Given a string that is not a JWT.
        let (n, e) = public_numbers();
        let port =
            serve_jwks(serde_json::json!({"keys": [{"kty": "RSA", "kid": "k1", "n": n, "e": e}]}))
                .await;
        let jwks = Jwks::new(format!("http://127.0.0.1:{port}/jwks.json"));

        // When verifying it.
        let result = jwks
            .verify("not.a.jwt.extra", ISS, AUD, "n1", jiff::Timestamp::now())
            .await;

        // Then the shape check refuses it.
        assert!(matches!(result, Err(ref r) if matches!(r.current_context(), JwtError::Malformed)));
    }
}
