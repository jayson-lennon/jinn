//! The pure serving helpers a canvas page's response is built from.
//!
//! The listener itself is the web UI's: it owns the `/canvas/<id>` routes
//! and reads the registry the canvas actor writes. What lives here is the
//! part that is about *files* rather than *routes* — the canonical
//! artifact path every serve resolves to, and the one injection rule both
//! surfaces share.
//!
//! - [`canonical_artifact`] — the path a serve validates and records.
//! - [`inject_reload_snippet`] — splice a snippet before `</head>`.

use marked_path::{Absolute, MarkedPathBuf};

/// Resolves `path` to the canonical absolute form every served artifact is
/// recorded under.
///
/// The watcher parent, the file read, and the dashboard row all see the
/// same classic spelling a user recognizes: `CanonicalPath::from_path`
/// strips the Windows verbatim prefix, and `into_marked` hands the
/// pipeline a `MarkedPathBuf<Absolute>`.
///
/// # Errors
///
/// Propagates the [`marked_path::PathError`] — `Io` when the path does
/// not exist or cannot be read, `NotAbsolute` if the resolved path somehow
/// carries no absolute form.
pub fn canonical_artifact(
    path: &std::path::Path,
) -> Result<MarkedPathBuf<Absolute>, marked_path::PathError> {
    marked_path::CanonicalPath::from_path(path).map(marked_path::CanonicalPath::into_marked)
}

/// Injects `snippet` before `</head>` when the document has one, else
/// prepends it. Byte-level on the artifact's UTF-8; no parsing.
///
/// Only ever applied to the artifact's HTML response — never to vendor
/// assets, where appended bytes would corrupt the payload.
#[must_use]
pub fn inject_reload_snippet(html: &[u8], snippet: &str) -> String {
    let body = String::from_utf8_lossy(html);
    match body.rfind("</head>") {
        Some(idx) => {
            let mut out = String::with_capacity(body.len() + snippet.len());
            // `</head>` is pure ASCII, so both split points are char
            // boundaries and the slices cannot panic.
            let (before, after) = body.split_at(idx);
            out.push_str(before);
            out.push_str(snippet);
            out.push_str(after);
            out
        }
        None => {
            let mut out = String::with_capacity(body.len() + snippet.len() + 1);
            out.push_str(snippet);
            out.push('\n');
            out.push_str(&body);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test assertions need expect")]

    use super::inject_reload_snippet;

    #[rstest::rstest]
    #[test]
    fn snippet_lands_before_the_closing_head_tag() {
        // Given a document with a head.
        let html = b"<html><head><title>x</title></head><body></body></html>";

        // When injecting a snippet.
        let out = inject_reload_snippet(html, "<script>1</script>");

        // Then it sits immediately before `</head>`, and nothing else moved.
        assert_eq!(
            out,
            "<html><head><title>x</title><script>1</script></head><body></body></html>"
        );
    }

    #[rstest::rstest]
    #[test]
    fn snippet_is_prepended_when_the_document_has_no_head() {
        // Given a document with no head tag.
        let html = b"<html><body></body></html>";

        // When injecting a snippet.
        let out = inject_reload_snippet(html, "<script>1</script>");

        // Then the snippet leads, on its own line.
        assert_eq!(out, "<script>1</script>\n<html><body></body></html>");
    }

    #[rstest::rstest]
    #[test]
    fn the_last_head_tag_is_the_split_point() {
        // Given a document whose body mentions `</head>` in text.
        let html = b"<html><head></head><body> literal </head> here</body></html>";

        // When injecting a snippet.
        let out = inject_reload_snippet(html, "<script>1</script>");

        // Then the split is at the last occurrence, as the byte-level rule says.
        assert_eq!(
            out,
            "<html><head></head><body> literal <script>1</script></head> here</body></html>"
        );
    }
}
