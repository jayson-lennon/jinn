//! The served tree under the artifact's directory — every sibling file
//! a canvas page can reference.
//!
//! The artifact is served at its page route; its directory is the
//! **root**, and every regular file under the root serves at its
//! root-relative URL (`/diagram.svg`, `/textures/wall.png` under the
//! page's `<base>`), byte for byte, with no injection. A request naming a
//! directory lists that directory's entries; a request naming nothing
//! under the root is a 404.
//!
//! A directory requested without its trailing slash (`/notes`) is a 301
//! to the slashed form (`/notes/`). The listing's links are relative,
//! and a browser resolves a relative link against the document's base:
//! without the slash the base is the *parent* (`nested/` under `/notes`
//! would resolve to `/nested/`), with it the base is the directory
//! itself. The redirect is what makes every static file server's
//! listings work; it is not cosmetic.
//!
//! Resolution is deliberately stricter than "join and hope":
//!
//! - The request path arrives percent-encoded and un-normalized
//!   ([`axum::http::Uri::path`]), so it is decoded here, where the
//!   traversal guard can see `%2e%2e` as `..`.
//! - A `..` segment, a backslash, or a NUL is refused before any join.
//! - After the join, every component of the resolved path is walked with
//!   [`std::fs::symlink_metadata`], so a symlink anywhere inside the root
//!   that leaves it is a 404 rather than a served file. The watch over the
//!   same root does not follow symlinked directories either (see
//!   [`crate::watcher`]), so what is served and what reloads agree.
//!
//! The first segments in [`RESERVED_FIRST_SEGMENTS`] are the web UI's own
//! routes. A canvas page is served under `/canvas/<session>/`, so a
//! sibling file named `ws` or `vendor` is reachable at
//! `/canvas/<session>/vendor` — the guard only refuses a path that would
//! collide at the *listener's* root, which the fallback never sees.

use std::path::Path;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use marked_path::{Absolute, MarkedPathAccess, MarkedPathBuf};
use percent_encoding::percent_decode_str;

/// The first path segments the server owns: a file or directory in the
/// root with one of these names is unreachable over HTTP, because the
/// route answers first.
pub const RESERVED_FIRST_SEGMENTS: [&str; 7] = [
    "ws",
    "healthz",
    "vendor",
    "applets",
    "canvas",
    "canvas-static",
    "api",
];

/// Why a request path does not name a servable entry under the root.
///
/// Every variant is a 404 to the client; the variants exist so the
/// refusal is legible in the code and in a test matrix.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// The path's first segment is one of [`RESERVED_FIRST_SEGMENTS`].
    Reserved,
    /// The decoded path carries a `..` segment, a backslash, or a NUL.
    Traversal,
    /// Percent-decoding produced bytes that are not UTF-8, or a segment
    /// that is empty once decoded (`a//b`, a trailing slash on a file).
    Malformed,
    /// Nothing exists at the resolved path.
    Missing,
    /// The resolved path is a symlink chain that leaves the root.
    EscapesRoot,
    /// The entry exists but is neither a regular file nor a directory.
    NotServable,
    /// A filesystem call failed on a path that should have been inside
    /// the root — the entry vanished mid-resolution, or a component was
    /// unreadable. The error rides along so a log line can name it.
    Io(std::io::Error),
}

/// Two refusals are equal when they are the same kind; the error an
/// [`Refusal::Io`] carries is not compared, so a test can assert "this
/// was a traversal" without matching the OS's wording.
impl PartialEq for Refusal {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Io(_), Self::Io(_))
                | (Self::Reserved, Self::Reserved)
                | (Self::Traversal, Self::Traversal)
                | (Self::Malformed, Self::Malformed)
                | (Self::Missing, Self::Missing)
                | (Self::EscapesRoot, Self::EscapesRoot)
                | (Self::NotServable, Self::NotServable)
        )
    }
}

impl Eq for Refusal {}

/// What a resolved request names under the root.
#[derive(Debug)]
pub(crate) enum Resolved {
    /// A regular file inside the root; serve its bytes.
    File(MarkedPathBuf<Absolute>),
    /// A directory inside the root; list its entries.
    Directory(MarkedPathBuf<Absolute>),
}

/// Decodes and validates a request path against `root`, proving every
/// component stays inside it.
///
/// `raw_path` is the request's path exactly as [`axum::http::Uri::path`]
/// returns it: still percent-encoded, `..` segments intact, query
/// stripped. The root itself (`/`) resolves to the root directory, which
/// the caller treats as the artifact route and never reaches through the
/// fallback — resolving it here is still well-defined, so the listing
/// logic needs no special case for a subdirectory named by a trailing
/// slash.
pub(crate) fn resolve(root: &MarkedPathBuf<Absolute>, raw_path: &str) -> Result<Resolved, Refusal> {
    let segments = decode_segments(raw_path)?;
    if segments
        .first()
        .is_some_and(|first| RESERVED_FIRST_SEGMENTS.contains(&first.as_str()))
    {
        return Err(Refusal::Reserved);
    }
    let target = join_under(root, &segments)?;
    prove_inside(root, &target)?;
    classify(&target)
}

/// Splits a percent-decoded request path into its segments.
///
/// The path must begin with `/`; empty segments between slashes and one
/// trailing slash are dropped (a directory is named either way), a `..`
/// segment, a backslash, or a NUL is a traversal, and anything that is
/// not UTF-8 once decoded is malformed.
fn decode_segments(raw_path: &str) -> Result<Vec<String>, Refusal> {
    let Some(rest) = raw_path.strip_prefix('/') else {
        return Err(Refusal::Malformed);
    };
    let decoded = percent_decode_str(rest)
        .decode_utf8()
        .map_err(|_utf8| Refusal::Malformed)?;
    let mut segments = Vec::new();
    for segment in decoded.split('/') {
        if is_empty_or_dot(segment) {
            continue;
        }
        if is_climb(segment) {
            return Err(Refusal::Traversal);
        }
        segments.push(segment.to_owned());
    }
    Ok(segments)
}

/// Whether a segment names nothing new: the empty strings around a `//`
/// or beside a trailing slash, and a literal `.`.
fn is_empty_or_dot(segment: &str) -> bool {
    segment.is_empty() || segment == "."
}

/// Whether a segment could climb out of the root or smuggle a separator:
/// a `..`, a backslash (a separator on Windows, ignored by the join on
/// Unix but still an ambiguity), or a NUL.
fn is_climb(segment: &str) -> bool {
    segment == ".." || segment.contains(['\\', '\0'])
}

/// Joins `segments` under `root` one at a time, refusing any segment
/// that would replace the base (an absolute segment, per `Path::join`
/// semantics) rather than extend it.
fn join_under(
    root: &MarkedPathBuf<Absolute>,
    segments: &[String],
) -> Result<MarkedPathBuf<Absolute>, Refusal> {
    let mut target = root.clone();
    for segment in segments {
        target = target.join(segment).map_err(|_path| Refusal::Traversal)?;
    }
    Ok(target)
}

/// Proves `target` sits inside `root` on disk, not only lexically.
///
/// Each component below the root is stat'ed with [`symlink_metadata`] and,
/// when it is a symlink, resolved with [`marked_path::Absolute::canonicalize`]
/// (the workspace's canonicalizer, which strips the Windows verbatim
/// prefix). A canonical form that no longer starts with the canonical
/// root means the chain left the root. A broken symlink is `Missing`:
/// nothing is servable at the end of it.
fn prove_inside(
    root: &MarkedPathBuf<Absolute>,
    target: &MarkedPathBuf<Absolute>,
) -> Result<(), Refusal> {
    use marked_path::MarkedPathAccess as _;

    // The root is canonical (the serve path stores it so), but re-proving
    // it keeps the invariant honest if a future caller hands over a
    // non-canonical root.
    let canonical_root = root.as_marked_path().canonicalize().map_err(path_error)?;
    let below_root = target
        .as_path()
        .strip_prefix(root.as_path())
        .map_err(|_strip| Refusal::EscapesRoot)?;
    let mut walked = root.clone();
    for component in below_root.components() {
        let segment = Path::new(component.as_os_str());
        walked = walked.join(segment).map_err(|_path| Refusal::EscapesRoot)?;
        let metadata = std::fs::symlink_metadata(walked.as_path()).map_err(io_error)?;
        if !metadata.file_type().is_symlink() {
            continue;
        }
        let canonical = walked.as_marked_path().canonicalize().map_err(path_error)?;
        if !canonical.starts_with(canonical_root.as_path()) {
            return Err(Refusal::EscapesRoot);
        }
    }
    Ok(())
}

/// Maps a canonicalization failure: an I/O error (the entry vanished,
/// a dangling link) rides along as [`Refusal::Io`]; any other failure
/// means the path could not be put in canonical form, which inside a
/// canonical root can only happen through a link leaving it.
fn path_error(error: marked_path::PathError) -> Refusal {
    match error {
        marked_path::PathError::Io(io) => io_error(io),
        _ => Refusal::EscapesRoot,
    }
}

/// Splits a filesystem failure: an entry that is not there — or a path
/// that runs through a file as if it were a directory — is a plain
/// [`Refusal::Missing`] (the ordinary 404, not worth a log line); any
/// other failure is [`Refusal::Io`], so the log can name it.
fn io_error(error: std::io::Error) -> Refusal {
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Refusal::Missing,
        _ => Refusal::Io(error),
    }
}

/// Classifies a proven-inside path as a file, a directory, or a refusal.
fn classify(target: &MarkedPathBuf<Absolute>) -> Result<Resolved, Refusal> {
    let metadata = std::fs::metadata(target.as_path()).map_err(io_error)?;
    if metadata.is_file() {
        return Ok(Resolved::File(target.clone()));
    }
    if metadata.is_dir() {
        return Ok(Resolved::Directory(target.clone()));
    }
    Err(Refusal::NotServable)
}

/// Serves one request that reached the fallback: a file's bytes with its
/// content type, or a directory's listing. Everything else is a 404.
pub async fn serve_from_root(root: MarkedPathBuf<Absolute>, raw_path: String) -> Response {
    let read = tokio::task::spawn_blocking(move || match resolve(&root, &raw_path) {
        Ok(Resolved::File(path)) => std::fs::read(path.as_path()).map_or_else(
            |e| {
                tracing::debug!("canvas root file read failed for {raw_path}: {e}");
                not_found(&raw_path)
            },
            |bytes| file_response(&path, bytes),
        ),
        Ok(Resolved::Directory(path)) => {
            // A directory reached without its trailing slash redirects to
            // the slashed URL so the listing's relative links resolve
            // against the directory, not its parent. The root (`/`) and
            // any already-slashed path serve the listing directly.
            if !raw_path.ends_with('/') {
                return redirect_to_directory(&raw_path);
            }
            list_directory(&path).map_or_else(
                |e| {
                    tracing::debug!("canvas directory listing failed for {raw_path}: {e}");
                    not_found(&raw_path)
                },
                html_response,
            )
        }
        Err(refusal) => {
            match &refusal {
                Refusal::Io(error) => {
                    tracing::debug!("canvas root request {raw_path} failed: {error}");
                }
                other => tracing::debug!("canvas root request {raw_path} refused: {other:?}"),
            }
            not_found(&raw_path)
        }
    });
    match read.await {
        Ok(response) => response,
        // The blocking task panicked or was cancelled at shutdown: the
        // request still deserves an answer, and a 404 is the honest one.
        Err(_) => not_found(""),
    }
}

/// A file response: the bytes verbatim, typed by extension.
fn file_response(path: &MarkedPathBuf<Absolute>, bytes: Vec<u8>) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(content_type_for(path.as_path())),
        )],
        bytes,
    )
        .into_response()
}

/// A 301 to the slashed form of a directory path, so relative links in
/// its listing resolve against the directory. The `Location` carries the
/// request path plus a slash, already percent-encoded as the client sent
/// it; a browser follows it with a `GET`.
fn redirect_to_directory(raw_path: &str) -> Response {
    (
        StatusCode::MOVED_PERMANENTLY,
        [(
            header::LOCATION,
            HeaderValue::from_str(&format!("{raw_path}/"))
                .unwrap_or_else(|_invalid| HeaderValue::from_static("/")),
        )],
    )
        .into_response()
}

/// A listing response: HTML, no injection (the listing is not an
/// artifact and carries neither reload nor tracker).
fn html_response(html: String) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        html,
    )
        .into_response()
}

/// A 404 body naming the request path, with no redirect.
pub(crate) fn not_found(path: &str) -> Response {
    (StatusCode::NOT_FOUND, format!("not found: {path}\n")).into_response()
}

/// Renders a directory listing: one link per entry, files before
/// directories, each sorted by name, each link relative to the listed
/// directory so it resolves wherever the directory itself is mounted.
///
/// # Errors
///
/// Returns the I/O error when the directory cannot be read.
fn list_directory(dir: &MarkedPathBuf<Absolute>) -> Result<String, std::io::Error> {
    let mut entries: Vec<(String, bool)> = std::fs::read_dir(dir.as_path())?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, entry.file_type().is_ok_and(|t| t.is_dir()))
        })
        .collect();
    entries.sort_by(|(name_a, dir_a), (name_b, dir_b)| {
        dir_a.cmp(dir_b).then_with(|| name_a.cmp(name_b))
    });
    let items = entries
        .into_iter()
        .map(|(name, is_dir)| {
            let href = if is_dir {
                format!("{}/", escape_html(&name))
            } else {
                escape_html(&name)
            };
            let label = if is_dir {
                format!("{}/", escape_html(&name))
            } else {
                escape_html(&name)
            };
            format!("<li><a href=\"{href}\">{label}</a></li>")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let title = escape_html(
        &dir.file_name()
            .map_or_else(String::new, |n| format!("{}/", n.to_string_lossy())),
    );
    Ok(format!(
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>{title}</title></head>\n<body>\n<h1>{title}</h1>\n<ul>\n{items}\n</ul>\n</body>\n</html>\n"
    ))
}

/// HTML-escapes a name for text and attribute positions.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// MIME type for a served file, by extension. Unknown types serve as
/// octet streams. The artifact directory is agent-authored, so the table
/// covers what pages reference: data, styles, scripts, images, fonts,
/// and models.
#[must_use]
pub(crate) fn content_type_for(path: &Path) -> &'static str {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return "application/octet-stream";
    };
    let Some((_, ext)) = name.rsplit_once('.') else {
        return "application/octet-stream";
    };
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" | "md" | "obj" => "text/plain; charset=utf-8",
        "csv" | "tsv" => "text/csv",
        "wasm" => "application/wasm",
        "glb" => "model/gltf-binary",
        "gltf" => "model/gltf+json",
        "stl" => "model/stl",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        reason = "test assertions need expect/unwrap"
    )]

    use std::path::Path;

    use marked_path::{Absolute, MarkedPathAccess as _, MarkedPathBuf};

    use axum::http::{StatusCode, header};

    use super::{RESERVED_FIRST_SEGMENTS, Refusal, Resolved, content_type_for, resolve};

    /// The refusal a resolution produced, panicking when it resolved.
    fn refusal_of(resolved: Result<Resolved, Refusal>) -> Refusal {
        let Err(refusal) = resolved else {
            panic!("expected a refusal, got a resolution");
        };
        refusal
    }

    /// A temp root holding the standard fixture: one artifact, one svg
    /// sibling, one nested texture, one sibling html, one empty dir.
    struct Fixture {
        _dir: jinn_testutil::JinnTempDir,
        /// A sibling directory the fixture owns, for the tests that need
        /// a path outside the root. Never the root's parent: that is the
        /// temp dir itself, and a file seeded there has no owner.
        _outside: jinn_testutil::JinnTempDir,
        root: MarkedPathBuf<Absolute>,
        outside: MarkedPathBuf<Absolute>,
    }

    fn fixture() -> Fixture {
        let dir = jinn_testutil::tempdir();
        let outside_dir = jinn_testutil::tempdir();
        let outside = {
            let canonical = marked_path::CanonicalPath::from_path(outside_dir.path.as_path())
                .expect("outside canonicalizes");
            canonical.into_marked()
        };
        let root = {
            let canonical = marked_path::CanonicalPath::from_path(dir.path.as_path())
                .expect("root canonicalizes");
            canonical.into_marked()
        };
        std::fs::write(
            root.join("chart.html").expect("join").as_path(),
            "<html></html>",
        )
        .expect("seed");
        std::fs::write(root.join("diagram.svg").expect("join").as_path(), "<svg/>").expect("seed");
        std::fs::write(
            root.join("second.html").expect("join").as_path(),
            "<html><head></head></html>",
        )
        .expect("seed");
        std::fs::create_dir_all(root.join("textures").expect("join").as_path()).expect("mkdir");
        std::fs::write(
            root.join_all(["textures", "wall.png"])
                .expect("join")
                .as_path(),
            b"\x89PNG",
        )
        .expect("seed");
        std::fs::create_dir_all(root.join("empty").expect("join").as_path()).expect("mkdir");
        Fixture {
            _dir: dir,
            _outside: outside_dir,
            root,
            outside,
        }
    }

    #[rstest::rstest]
    #[case("/diagram.svg", "diagram.svg")]
    #[case("/textures/wall.png", "wall.png")]
    #[case("/chart.html", "chart.html")]
    #[case("/textures//wall.png", "wall.png")]
    #[case("/./textures/wall.png", "wall.png")]
    #[case("/%64iagram.svg", "diagram.svg")]
    fn existing_file_resolves_to_its_path(#[case] raw: &str, #[case] file_name: &str) {
        // Given a root holding the file.
        let fx = fixture();

        // When resolving the request path.
        let resolved = resolve(&fx.root, raw);

        // Then it names that file under the root.
        let Resolved::File(path) = resolved.expect("resolves") else {
            panic!("not a file");
        };
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some(file_name));
    }

    #[rstest::rstest]
    #[case("/textures")]
    #[case("/textures/")]
    #[case("/empty")]
    #[case("/empty/")]
    #[case("/")]
    fn directory_resolves_to_a_listing(#[case] raw: &str) {
        // Given a root holding the directory.
        let fx = fixture();

        // When resolving the request path.
        let resolved = resolve(&fx.root, raw);

        // Then it names a directory.
        assert!(
            matches!(resolved, Ok(Resolved::Directory(_))),
            "{resolved:?}"
        );
    }

    #[rstest::rstest]
    #[case("/nope.svg")]
    #[case("/textures/missing.png")]
    #[case("/chart.html/extra")]
    fn unknown_path_is_missing(#[case] raw: &str) {
        // Given a root without the requested entry.
        let fx = fixture();

        // When resolving it.
        let refused = refusal_of(resolve(&fx.root, raw));

        // Then the refusal is Missing — a plain 404.
        assert_eq!(refused, Refusal::Missing);
    }

    #[rstest::rstest]
    #[case("/../secret.txt")]
    #[case("/textures/../../secret.txt")]
    #[case("/..")]
    #[case("/%2e%2e/secret.txt")]
    #[case("/textures/%2E%2E/secret.txt")]
    #[case("/..%2fsecret.txt")]
    #[case("/%2e%2e%2fsecret.txt")]
    #[case("/..\\secret.txt")]
    #[case("/tex%5Ctures")]
    #[case("/a%00b")]
    fn traversal_shapes_are_refused_before_any_join(#[case] raw: &str) {
        // Given a root with a secret outside it.
        let fx = fixture();
        let secret = fx.outside.join("secret.txt").expect("join");
        std::fs::write(secret.as_path(), "secret").expect("seed secret");

        // When resolving the traversal.
        let refused = refusal_of(resolve(&fx.root, raw));

        // Then it is refused as traversal, never served.
        assert_eq!(refused, Refusal::Traversal, "{raw}");
    }

    #[rstest::rstest]
    #[case("/ws")]
    #[case("/ws/nested")]
    #[case("/healthz")]
    #[case("/vendor")]
    #[case("/vendor/anything.js")]
    #[case("/applets")]
    #[case("/canvas")]
    #[case("/canvas-static/canvas.js")]
    #[case("/api")]
    fn reserved_first_segment_is_refused(#[case] raw: &str) {
        // Given a root holding files under every reserved name.
        let fx = fixture();
        for name in RESERVED_FIRST_SEGMENTS {
            std::fs::write(fx.root.join(name).expect("join").as_path(), "x").expect("seed");
        }

        // When resolving the reserved path.
        let refused = refusal_of(resolve(&fx.root, raw));

        // Then it is refused as reserved, though a file by that name exists.
        assert_eq!(refused, Refusal::Reserved, "{raw}");
    }

    #[rstest::rstest]
    #[case("diagram.svg")]
    #[case("")]
    #[case("/%ff%fe")]
    #[case("/%c3%28")]
    fn malformed_request_paths_are_refused(#[case] raw: &str) {
        // Given a root.
        let fx = fixture();

        // When resolving a path no HTTP request should carry.
        let refused = refusal_of(resolve(&fx.root, raw));

        // Then it is refused as malformed.
        assert_eq!(refused, Refusal::Malformed, "{raw}");
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[test]
    fn symlink_to_a_file_outside_the_root_escapes() {
        // Given a root holding a symlink whose target is above the root.
        let fx = fixture();
        let outside = fx.outside.join("outside.txt").expect("join");
        std::fs::write(outside.as_path(), "outside").expect("seed outside");
        std::os::unix::fs::symlink(
            outside.as_path(),
            fx.root.join("link.txt").expect("join").as_path(),
        )
        .expect("symlink");

        // When resolving through the link.
        let refused = refusal_of(resolve(&fx.root, "/link.txt"));

        // Then it is refused as an escape — the target is never served.
        assert_eq!(refused, Refusal::EscapesRoot);
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[test]
    fn symlink_to_a_directory_outside_the_root_escapes() {
        // Given a root holding a symlink to a sibling directory.
        let fx = fixture();
        let outside_dir = fx.outside.join("outside_dir").expect("join");
        std::fs::create_dir_all(outside_dir.as_path()).expect("mkdir outside");
        std::fs::write(
            outside_dir.join("leak.txt").expect("join").as_path(),
            "leak",
        )
        .expect("seed leak");
        std::os::unix::fs::symlink(
            outside_dir.as_path(),
            fx.root.join("linked").expect("join").as_path(),
        )
        .expect("symlink");

        // When resolving a file through the linked directory.
        let refused = refusal_of(resolve(&fx.root, "/linked/leak.txt"));

        // Then it is refused as an escape.
        assert_eq!(refused, Refusal::EscapesRoot);
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[test]
    fn symlink_to_a_file_inside_the_root_serves() {
        // Given a root holding a symlink to a sibling inside the root.
        let fx = fixture();
        std::os::unix::fs::symlink(
            fx.root.join("diagram.svg").expect("join").as_path(),
            fx.root.join("alias.svg").expect("join").as_path(),
        )
        .expect("symlink");

        // When resolving through the link.
        let resolved = resolve(&fx.root, "/alias.svg");

        // Then it serves — the link stays inside the root.
        assert!(matches!(resolved, Ok(Resolved::File(_))), "{resolved:?}");
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[test]
    fn broken_symlink_is_missing() {
        // Given a root holding a symlink to nothing.
        let fx = fixture();
        std::os::unix::fs::symlink(
            fx.root.join("gone.svg").expect("join").as_path(),
            fx.root.join("dangling.svg").expect("join").as_path(),
        )
        .expect("symlink");

        // When resolving through the dangling link.
        let refused = refusal_of(resolve(&fx.root, "/dangling.svg"));

        // Then it is Missing — nothing is servable at its end.
        assert_eq!(refused, Refusal::Missing);
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn directory_without_trailing_slash_redirects_to_the_slashed_form() {
        // Given a root holding a subdirectory.
        let fx = fixture();

        // When requesting the directory without its trailing slash.
        let response = super::serve_from_root(fx.root.clone(), "/textures".to_owned()).await;

        // Then the answer is a 301 whose Location is the slashed path —
        // the form a browser resolves relative links against correctly.
        assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert_eq!(location, "/textures/");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn directory_with_trailing_slash_serves_the_listing_directly() {
        // Given a root holding a subdirectory.
        let fx = fixture();

        // When requesting it with the trailing slash.
        let response = super::serve_from_root(fx.root.clone(), "/textures/".to_owned()).await;

        // Then the listing serves — no redirect for the canonical form.
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[rstest::rstest]
    #[test]
    fn listing_links_each_entry_relative_to_the_directory() {
        // Given a directory holding a file and a subdirectory.
        let fx = fixture();

        // When listing the root.
        let html = super::list_directory(&fx.root).expect("list");

        // Then every entry is one relative link, directories with a
        // trailing slash, files before directories.
        assert!(
            html.contains("<a href=\"chart.html\">chart.html</a>"),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"diagram.svg\">diagram.svg</a>"),
            "{html}"
        );
        assert!(
            html.contains("<a href=\"textures/\">textures/</a>"),
            "{html}"
        );
        assert!(
            html.find("chart.html").expect("file") < html.find("textures/").expect("dir"),
            "files before directories: {html}"
        );
        // And it is a plain page: no injection.
        assert!(!html.contains("WebSocket"));
    }

    #[rstest::rstest]
    #[test]
    fn listing_an_empty_directory_renders_no_entries() {
        // Given an empty directory.
        let fx = fixture();
        let empty = fx.root.join("empty").expect("join");

        // When listing it.
        let html = super::list_directory(&empty).expect("list");

        // Then the list has no items.
        assert!(!html.contains("<li>"), "{html}");
    }

    #[rstest::rstest]
    #[test]
    fn listing_escapes_entry_names() {
        // Given a directory whose entry names carry markup.
        let fx = fixture();
        std::fs::write(fx.root.join("a&b<c>.txt").expect("join").as_path(), "x").expect("seed");

        // When listing the root.
        let html = super::list_directory(&fx.root).expect("list");

        // Then the name is escaped in both the href and the label.
        assert!(html.contains("a&amp;b&lt;c&gt;.txt"), "{html}");
        assert!(!html.contains("<c>"), "{html}");
    }

    #[rstest::rstest]
    #[case("x.svg", "image/svg+xml")]
    #[case("x.json", "application/json")]
    #[case("x.CSS", "text/css; charset=utf-8")]
    #[case("x.mjs", "text/javascript; charset=utf-8")]
    #[case("x.glb", "model/gltf-binary")]
    #[case("x.unknownext", "application/octet-stream")]
    #[case("noext", "application/octet-stream")]
    fn content_type_follows_the_extension(#[case] name: &str, #[case] expected: &str) {
        // Given a file name.
        // When typing it.
        let typed = content_type_for(Path::new(name));

        // Then the extension decides.
        assert_eq!(typed, expected);
    }
}
