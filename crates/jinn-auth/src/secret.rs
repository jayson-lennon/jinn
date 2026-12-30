//! A string that never prints itself.
//!
//! Every token this crate handles is wrapped in [`Secret`]: its `Debug` and
//! `Display` print a fixed marker, so a token cannot reach a log through a
//! struct that derives `Debug`. The value is read only through
//! [`expose`](Secret::expose), which names the one place it is used.

use std::fmt;

/// A secret string whose `Debug` and `Display` print `"<redacted>"`.
///
/// Equality and ordering compare the held value, so two records carrying the
/// same token compare equal. Serialisation writes the value: the one place
/// a token is persisted is the credential file.
#[derive(
    Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize, Default,
)]
pub struct Secret(String);

impl Secret {
    /// Wraps a value.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Wraps a copy of a string slice.
    #[must_use]
    pub fn from_slice(value: &str) -> Self {
        Self(value.to_owned())
    }

    /// The held value, for the one call that sends it somewhere.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the held value is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(\"<redacted>\")")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Test support: proves no [`Secret`] reaches a log.
#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;
    use std::sync::{Arc, Mutex};

    /// Runs `body` on a thread with every `jinn_auth` trace event captured
    /// into the returned string, and returns what `body` returned. The
    /// global subscriber is never touched, so tests running in parallel do
    /// not see each other's lines.
    ///
    /// Every test that reaches a given `tracing` callsite must run under
    /// this capture. `tracing` caches each callsite's interest for the whole
    /// process the first time the callsite is hit, asking whichever
    /// dispatcher is current on the hitting thread. A sibling test that
    /// hits the same `info!` with no subscriber caches that callsite
    /// `never`, after which no capture on any thread sees that line again —
    /// the capture's own layer is never consulted, because the macro reads
    /// the cached interest and returns before reaching any dispatcher. The
    /// symptom is a capture test that passes alone and fails under the full
    /// suite, and no rebuild after the fact can undo it, because the
    /// poisoning hit may land after any rebuild.
    ///
    /// [`keep_callsites_alive`] closes that: a process-wide global default
    /// whose only answer is `Interest::always()`. It is what the first hit
    /// of every callsite asks, on every thread, so nothing is ever cached
    /// `never`. It writes nothing; the thread-local fmt layer below still
    /// decides what each capture sees.
    pub(crate) fn capture_traces<T: Send + 'static, F: FnOnce() -> T + Send + 'static>(
        body: F,
    ) -> (String, T) {
        let captured = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&captured);
        let result = std::thread::spawn(move || {
            use tracing_subscriber::{Layer, layer::SubscriberExt};
            let writer = tracing_subscriber::fmt::layer()
                .without_time()
                .with_ansi(false)
                .with_writer(move || Sink(sink.clone()))
                .with_filter(tracing_subscriber::filter::filter_fn(|meta| {
                    *meta.level() <= tracing::Level::TRACE && meta.target().starts_with("jinn_auth")
                }));
            keep_callsites_alive();
            let subscriber = tracing_subscriber::registry().with(writer);
            let _guard = tracing::subscriber::set_default(subscriber);
            body()
        })
        .join()
        .unwrap_or_else(|payload| {
            // A panic on the capture thread is a bug in the test body; name
            // it instead of swallowing the payload.
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a non-string panic payload".to_owned());
            #[expect(
                clippy::panic,
                reason = "test-only: rethrow a test body's panic by name"
            )]
            {
                panic!("the capture thread panicked: {message}")
            }
        });
        let traces = captured.lock().expect("sink").clone();
        (traces, result)
    }

    /// Installs, once per process, a global default subscriber whose only
    /// act is [`AlwaysInterested`]: every callsite's first hit, on any
    /// thread, is asked of it and cached `always` instead of `never`.
    ///
    /// A first hit asks the hitting thread's current dispatcher, and a
    /// thread with no thread-local default falls through to the global one —
    /// so this is what a subscriber-less sibling's hit asks. A capture
    /// thread asks its own layer instead, which answers the same. Either way
    /// the cache holds `always`, and the capture's fmt layer alone decides
    /// what is written: this layer has no writer.
    ///
    /// `set_global_default` is once-only by contract, so the `Once` is the
    /// whole of the idempotence; the `Err` from a second capture is the
    /// already-installed default and is ignored.
    fn keep_callsites_alive() {
        use tracing_subscriber::layer::SubscriberExt as _;
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            let global = tracing_subscriber::registry().with(AlwaysInterested);
            let _ = tracing::subscriber::set_global_default(global);
        });
    }

    /// A layer that answers `Interest::always()` for every callsite and
    /// writes nothing.
    ///
    /// It rides the global default (see [`keep_callsites_alive`]), so it is
    /// the subscriber every first hit asks, whatever thread it lands on.
    /// The per-capture fmt layer's filter still decides what is written.
    struct AlwaysInterested;

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for AlwaysInterested {
        fn register_callsite(
            &self,
            _metadata: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::always()
        }
    }

    /// A `MakeWriter` that appends to a shared string.
    struct Sink(Arc<Mutex<String>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let text = std::str::from_utf8(buf).unwrap_or_default();
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_str(text);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[rstest::rstest]
    fn debug_output_never_contains_the_value() {
        // Given a secret.
        let secret = Secret::new("sk-live-abcdef".to_owned());

        // When formatting it for a log.
        let rendered = format!("{secret:?}");

        // Then the value is absent.
        assert!(!rendered.contains("abcdef"), "{rendered}");
        assert!(rendered.contains("<redacted>"));
    }

    #[rstest::rstest]
    fn display_output_never_contains_the_value() {
        // Given a secret.
        let secret = Secret::new("sk-live-abcdef".to_owned());

        // When formatting it as text.
        let rendered = secret.to_string();

        // Then the value is absent.
        assert_eq!(rendered, "<redacted>");
    }

    #[rstest::rstest]
    fn a_struct_deriving_debug_redacts_its_secret_field() {
        // Given a record that derives Debug and holds a secret.
        #[derive(Debug)]
        #[expect(dead_code, reason = "the field is what Debug must redact")]
        struct Holder {
            token: Secret,
        }
        let holder = Holder {
            token: Secret::new("refresh-xyz".to_owned()),
        };

        // When the record is logged.
        let rendered = format!("{holder:?}");

        // Then the token is absent.
        assert!(!rendered.contains("refresh-xyz"), "{rendered}");
    }
}
