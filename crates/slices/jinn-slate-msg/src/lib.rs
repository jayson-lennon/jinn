//! The slate contract — what crosses the slate slice's boundary.
//!
//! A slate is one HTML artifact served to a browser **on the web UI's
//! own listener** at `/slate/<session-id>`, with a layer the user draws
//! on: regions with notes, and elements picked out of the live page. One
//! press of **Build** sends everything drawn as a normal user entry in
//! the owning session — a structured `<slate-build>` block of text — and
//! the agent rewrites the page from it.
//!
//! Three parties share this crate and never share an implementation:
//!
//! - the `slate` **tool** asks the slate actor to serve an artifact for a
//!   session through [`SlateServerHandle`], and relays the returned URL;
//! - the **slate actor** owns the per-session record — which artifact
//!   belongs to which session, and the reload signal for each — and is
//!   the only writer of [`SlateRegistry`];
//! - the **web UI** reads that registry to answer `/slate/<id>` and its
//!   socket, and publishes the Build through the session's ordinary
//!   enqueue path.
//!
//! The socket frames live here too ([`SlateFrame`] and
//! [`SlateClientFrame`]): the slate page's socket is its own, separate
//! from the web UI's `ClientMsg`/`ServerMsg` pair, and carries nothing
//! but what a slate needs — a reload, the owning session's phase, and the
//! Build.
//!
//! Pure data + the handle trait — no actor, no server, no I/O.

use std::collections::HashMap;
use std::sync::Arc;

use jinn_core_types::SessionId;
use jinn_slices::BusMessage;
use parking_lot::RwLock;

/// The route prefix every slate page is served under on the web UI's
/// listener: `/slate/<session-id>`.
pub const SLATE_ROUTE_PREFIX: &str = "/slate";

/// Serve one HTML artifact as the slate of `session_id`.
///
/// The path arrives pre-resolved: the tool joins it against the
/// session's working directory and hands over an absolute path string.
/// The session id is the calling session's — a slate belongs to exactly
/// one session, and a second session's serve touches nothing about the
/// first.
///
/// The reply (a [`SlateServeOutcome`]) rides the ask's reply channel;
/// this schema declares the request half.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Command)]
#[schema(description = "Serve one HTML artifact as a session's slate.")]
pub struct SlateCommand {
    /// The session the slate belongs to.
    pub session_id: SessionId,
    /// Absolute path of the HTML artifact to serve.
    pub path: String,
}

impl BusMessage for SlateCommand {}

/// The ask's reply: what the slate actor did with a [`SlateCommand`].
///
/// `ok: false` carries the failure sentence the tool relays verbatim —
/// the actor's refusals are phrased as user-facing prose, so the model
/// can act on them without a decoding table.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, trouper::schema::Event)]
#[schema(description = "Reply payload for a slate serve ask.")]
pub struct SlateServeOutcome {
    /// Whether the artifact is now the session's slate.
    pub ok: bool,
    /// The full URL on success (`http://<webui bind>/slate/<session-id>`),
    /// empty on failure.
    pub url: String,
    /// The canonical path now served, empty on failure.
    pub artifact: String,
    /// The failure sentence on failure, empty on success.
    pub error: String,
}

impl SlateServeOutcome {
    /// The success outcome: the URL the page opens at, and the artifact
    /// as served.
    #[must_use]
    pub fn served(url: String, artifact: &std::path::Path) -> Self {
        Self {
            ok: true,
            url,
            artifact: artifact.to_string_lossy().into_owned(),
            error: String::new(),
        }
    }

    /// The failure outcome: the sentence naming the cause and its fix.
    #[must_use]
    pub fn refused(error: String) -> Self {
        Self {
            ok: false,
            url: String::new(),
            artifact: String::new(),
            error,
        }
    }
}

impl BusMessage for SlateServeOutcome {}

/// Why a serve ask never produced an outcome.
///
/// Transport-level only: every domain refusal (missing file, no web UI
/// bound) arrives as `ok: false` on a real outcome, because the actor
/// answers every command it receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SlateServeTransportError {
    /// The actor never replied within the ask's bound.
    Timeout,
    /// The actor could not be reached (stopped, mailbox failure).
    Mailbox,
}

/// The slate actor's handle — the tool-facing seam for serving.
///
/// The actor-side implementation bounds the ask inside `serve` (the
/// `restart_mcp` seam precedent), so a hung actor yields a transport
/// error rather than hanging the caller.
#[async_trait::async_trait]
pub trait SlateServerHandle: Send + Sync {
    /// Serves (or replaces) the slate of `session_id` with the artifact at `path`.
    ///
    /// # Errors
    ///
    /// Returns the transport error when the round trip never completed;
    /// domain refusals come back as a failed [`SlateServeOutcome`].
    async fn serve(
        &self,
        session_id: SessionId,
        path: String,
    ) -> Result<SlateServeOutcome, SlateServeTransportError>;

    /// Debug name (service-trait convention).
    fn name(&self) -> &'static str {
        "slate-server"
    }
}

/// One session's slate as the web UI serves it: the artifact on disk and
/// the signal every edit under its directory fires.
#[derive(Clone)]
pub struct SlateRecord {
    /// The canonical artifact path, read fresh on every request so edits
    /// land without a re-serve.
    pub artifact: marked_path::MarkedPathBuf<marked_path::Absolute>,
    /// Fires once per settled change under the artifact's directory. The
    /// page's socket relays it as a reload.
    pub reload_tx: tokio::sync::broadcast::Sender<()>,
}

/// The per-session slates, as the web UI reads them.
///
/// Shared by `Arc` between the slate actor (the only writer) and the web
/// UI (a reader): every request resolves its session's record through
/// [`SlateRegistry::get`], and the actor swaps a record on every serve.
/// Clone is cheap — one `Arc`.
#[derive(Clone, Default)]
pub struct SlateRegistry {
    entries: Arc<RwLock<HashMap<SessionId, SlateRecord>>>,
}

impl std::fmt::Debug for SlateRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The records carry a broadcast sender that has no useful Debug;
        // the census is what a reader of a log wants.
        f.debug_struct("SlateRegistry")
            .field("sessions", &self.entries.read().len())
            .finish()
    }
}

impl SlateRegistry {
    /// An empty registry: no session has a slate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The slate of `session_id`, cloned out of the registry, or `None`
    /// when that session has none.
    #[must_use]
    pub fn get(&self, session_id: &SessionId) -> Option<SlateRecord> {
        self.entries.read().get(session_id).cloned()
    }

    /// Whether `session_id` has a slate.
    #[must_use]
    pub fn contains(&self, session_id: &SessionId) -> bool {
        self.entries.read().contains_key(session_id)
    }

    /// How many sessions have a slate — the actor's census, for logs and
    /// tests.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    /// Whether no session has a slate.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Installs (or replaces) the slate of `session_id`. The slate actor
    /// calls this; the web UI never does.
    pub fn insert(&self, session_id: SessionId, record: SlateRecord) {
        self.entries.write().insert(session_id, record);
    }
}

// ---------------------------------------------------------------------------
// The Build block
// ---------------------------------------------------------------------------

/// The opening tag of the `<slate-build>` block a Build sends, as the
/// page writes it and both surfaces' formatters recognize it.
pub const SLATE_BUILD_OPEN: &str = "<slate-build";
/// The closing tag of the `<slate-build>` block.
pub const SLATE_BUILD_CLOSE: &str = "</slate-build>";

/// One drawn region: its viewport rectangle and the note the user left
/// on it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SlateRegion {
    /// The rectangle, in CSS pixels of the viewport at draw time.
    pub bbox: SlateBbox,
    /// The note, empty when the user drew a region and wrote nothing.
    pub note: String,
}

/// A rectangle in viewport CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SlateBbox {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

/// One picked element: its `outerHTML`, and the note the user left on it.
///
/// The agent re-finds it in the page by its markup — no id, no XPath.
/// An element is re-resolvable after a hot-reload only by its markup,
/// which is why this carries markup and not a reference. The note is
/// empty when the user selected the element and typed nothing: the pick
/// itself is then the whole instruction ("change *this*").
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SlateElement {
    /// The element's `outerHTML`, as the browser serialized it.
    pub outer_html: String,
    /// What the user wants changed about it, or the empty string.
    pub note: String,
}

/// Renders the `<slate-build>` block a Build sends as a user entry.
///
/// Text only — every value is markup or prose the model reads, and
/// nothing here needs a vision model. The shape is fixed so the terminal
/// and the web UI can render it quiet and the agent can parse it:
///
/// ```text
/// <slate-build regions="2" elements="3">
/// <region index="1" bbox="10,20,300,140">
/// the note the user wrote
/// </region>
/// <element index="1">
/// <button class="go">Go</button>
/// </element>
/// </slate-build>
/// ```
///
/// A note or a markup value that would close a region early is escaped
/// (`<` → `&lt;`) so the block always closes where it says.
#[must_use]
pub fn slate_build_block(regions: &[SlateRegion], elements: &[SlateElement]) -> String {
    use std::fmt::Write as _;

    // A String's write! never fails; the results are folded away.
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{SLATE_BUILD_OPEN} regions=\"{}\" elements=\"{}\">",
        regions.len(),
        elements.len()
    );
    for (index, region) in regions.iter().enumerate() {
        let bbox = &region.bbox;
        let _ = writeln!(
            out,
            "<region index=\"{}\" bbox=\"{},{},{},{}\">\n{}\n</region>",
            index + 1,
            bbox.x,
            bbox.y,
            bbox.w,
            bbox.h,
            escape_block_value(&region.note)
        );
    }
    for (index, element) in elements.iter().enumerate() {
        // A note rides the tag as an attribute; no note, no attribute.
        let note = if element.note.is_empty() {
            String::new()
        } else {
            format!(" note=\"{}\"", escape_attribute(&element.note))
        };
        let _ = write!(
            out,
            "<element index=\"{}\"{}>\n{}\n</element>\n",
            index + 1,
            note,
            escape_block_value(&element.outer_html)
        );
    }
    out.push_str(SLATE_BUILD_CLOSE);
    out
}

/// A value inside the block with its `<` and `&` escaped, so a note that
/// says "</region>" or an element's markup cannot close a region early.
fn escape_block_value(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A value inside a quoted attribute: the body escapes plus the quote,
/// so a note cannot end the attribute early.
fn escape_attribute(value: &str) -> String {
    escape_block_value(value).replace('"', "&quot;")
}

// ---------------------------------------------------------------------------
// The slate socket
// ---------------------------------------------------------------------------

/// A frame from the server to a slate page.
///
/// Tagged `type`, like the web UI's own frames. The page's socket
/// carries only these: a reload, the owning session's phase, and the
/// answer to a Build. Nothing from any transcript rides here.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SlateFrame {
    /// A settled change under the artifact's directory: reload.
    Reload,
    /// The owning session's phase changed. The pill reads `idle` after a
    /// Build as *done*; a working phase after a Build as *waiting*.
    Phase {
        /// The session's phase.
        phase: jinn_slices::PhaseView,
        /// How many messages wait behind the running turn.
        queue_len: usize,
    },
    /// The Build was handed to the session. The dispatcher runs it now
    /// (idle) or after the running turn (busy).
    BuildAccepted,
    /// The Build was refused before it reached the session — empty text,
    /// or a session that cannot take work. Nothing was sent.
    BuildRefused {
        /// The sentence naming why.
        error: String,
    },
    /// A frame the socket does not accept. The connection stays open.
    Error {
        /// The sentence naming the frame.
        error: String,
    },
}

/// A frame from a slate page to the server.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SlateClientFrame {
    /// Send `text` as a user entry in the session this slate belongs to.
    Build {
        /// The message text: the `<slate-build>` block.
        text: String,
    },
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test assertions need expect")]

    use marked_path::MarkedPathAccess as _;

    use super::*;

    fn region(x: f64, note: &str) -> SlateRegion {
        SlateRegion {
            bbox: SlateBbox {
                x,
                y: 20.0,
                w: 300.0,
                h: 140.0,
            },
            note: note.to_owned(),
        }
    }

    #[rstest::rstest]
    #[test]
    fn block_names_the_counts_on_the_opening_tag() {
        // Given two regions and one element.
        let regions = [region(10.0, "bigger"), region(40.0, "red")];
        let elements = [SlateElement {
            outer_html: "<b>x</b>".to_owned(),
            note: String::new(),
        }];

        // When rendering the block.
        let block = slate_build_block(&regions, &elements);

        // Then the opening tag carries both counts.
        assert!(
            block.starts_with("<slate-build regions=\"2\" elements=\"1\">"),
            "{block}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn block_carries_each_regions_bbox_and_note_as_text() {
        // Given one region with a note.
        let regions = [region(10.0, "make this chart taller")];

        // When rendering the block.
        let block = slate_build_block(&regions, &[]);

        // Then the bbox and the note both appear.
        assert!(block.contains("bbox=\"10,20,300,140\""), "{block}");
        assert!(block.contains("make this chart taller"), "{block}");
    }

    #[rstest::rstest]
    #[test]
    fn block_carries_each_elements_markup() {
        // Given one element.
        let elements = [SlateElement {
            outer_html: "<button class=\"go\">Go</button>".to_owned(),
            note: String::new(),
        }];

        // When rendering the block.
        let block = slate_build_block(&[], &elements);

        // Then its markup appears, escaped so the block closes where it says,
        // and the tag carries no note attribute when there is no note.
        assert!(
            block.contains("&lt;button class=\"go\"&gt;Go&lt;/button&gt;"),
            "{block}"
        );
        assert!(block.contains("<element index=\"1\">"), "{block}");
    }

    #[rstest::rstest]
    #[test]
    fn block_carries_an_elements_note_as_an_escaped_attribute() {
        // Given an element with a note of the user's, containing a quote.
        let elements = [SlateElement {
            outer_html: "<b>x</b>".to_owned(),
            note: "make \"this\" bolder".to_owned(),
        }];

        // When rendering the block.
        let block = slate_build_block(&[], &elements);

        // Then the note rides the element's tag, quote escaped.
        assert!(
            block.contains("<element index=\"1\" note=\"make &quot;this&quot; bolder\">"),
            "{block}"
        );
    }

    #[rstest::rstest]
    #[test]
    fn block_stays_closed_when_a_note_names_the_closing_tag() {
        // Given a region whose note is the region's own closing tag.
        let regions = [region(0.0, "</region><element index=\"9\">")];

        // When rendering the block.
        let block = slate_build_block(&regions, &[]);

        // Then exactly one real closing tag of each kind appears.
        assert_eq!(block.matches("</region>").count(), 1, "{block}");
        assert_eq!(block.matches("</slate-build>").count(), 1, "{block}");
    }

    #[rstest::rstest]
    #[test]
    fn phase_frame_roundtrips_through_json() {
        // Given a phase frame.
        let frame = SlateFrame::Phase {
            phase: jinn_slices::PhaseView::Working,
            queue_len: 1,
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&frame).expect("serializes");
        let back: SlateFrame = serde_json::from_str(&json).expect("deserializes");

        // Then it comes back equal, tagged by type.
        assert_eq!(back, frame);
        assert!(json.contains("\"type\":\"phase\""), "{json}");
    }

    #[rstest::rstest]
    #[test]
    fn build_frame_roundtrips_through_json() {
        // Given a build frame.
        let frame = SlateClientFrame::Build {
            text: "<slate-build regions=\"0\" elements=\"0\">\n</slate-build>".to_owned(),
        };

        // When serializing and deserializing.
        let json = serde_json::to_string(&frame).expect("serializes");
        let back: SlateClientFrame = serde_json::from_str(&json).expect("deserializes");

        // Then it comes back equal.
        assert_eq!(back, frame);
    }

    /// A real file on disk, as a marked absolute path: the record type
    /// insists on a canonical path, so the test makes one.
    fn marked(name: &str) -> marked_path::MarkedPathBuf<marked_path::Absolute> {
        let dir = jinn_testutil::temp::tempdir();
        let path = dir.path.join(name).expect("join");
        std::fs::write(path.as_path(), "<html></html>").expect("seed");
        std::mem::forget(dir);
        marked_path::CanonicalPath::from_path(path.as_path())
            .expect("canonicalizes")
            .into_marked()
    }

    #[rstest::rstest]
    #[test]
    fn registry_returns_the_record_of_a_served_session_only() {
        // Given a registry with session A's slate.
        let registry = SlateRegistry::new();
        let a = SessionId::new();
        let b = SessionId::new();
        let (reload_tx, _rx) = tokio::sync::broadcast::channel(4);
        let a_artifact = marked("a.html");
        registry.insert(
            a.clone(),
            SlateRecord {
                artifact: a_artifact.clone(),
                reload_tx,
            },
        );

        // When reading both sessions.
        let got_a = registry.get(&a);
        let got_b = registry.get(&b);

        // Then A's record is there, holding the artifact it was given,
        // and B's is not.
        let a_record = got_a.expect("A served");
        assert_eq!(a_record.artifact, a_artifact);
        assert!(got_b.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn registry_insert_replaces_a_sessions_record() {
        // Given a registry with session A's first slate.
        let registry = SlateRegistry::new();
        let a = SessionId::new();
        let (first_tx, _first_rx) = tokio::sync::broadcast::channel(4);
        registry.insert(
            a.clone(),
            SlateRecord {
                artifact: marked("one.html"),
                reload_tx: first_tx,
            },
        );

        // When serving a second artifact for the same session.
        let (second_tx, _second_rx) = tokio::sync::broadcast::channel(4);
        let second = marked("two.html");
        registry.insert(
            a.clone(),
            SlateRecord {
                artifact: second.clone(),
                reload_tx: second_tx,
            },
        );

        // Then one record remains, and it is the second.
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.get(&a).expect("served").artifact, second);
    }
}
