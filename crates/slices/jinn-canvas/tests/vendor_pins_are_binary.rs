//! Every committed file a build script pins or embeds is marked `-text`
//! in the repository's `.gitattributes`.
//!
//! The canvas and applets build scripts verify each vendor asset against
//! the sha256 in `vendor-manifest.toml` — a pin on the exact committed
//! bytes. Git for Windows defaults to `core.autocrlf=true`, which rewrites
//! LF to CRLF in the working tree on checkout, so an unmarked text asset
//! (every `LICENSE`, the authored CSS and JS) arrives at the build with
//! different bytes than the pin and fails it before any Rust compiles.
//! `-text` is the per-file opt-out; this test is the tripwire that keeps
//! the attribute list in step with the manifest.
//!
//! The check reads `.gitattributes` directly rather than shelling out to
//! `git check-attr`: it asserts what the committed file says, independent
//! of any one checkout's `core.autocrlf`, and needs no `git` on `PATH`.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test harness: a missing fixture or unreadable file is the test's failure"
)]

/// The repository root, from this crate's manifest dir three levels up,
/// as a forward-slash string. Every path below is joined onto it by
/// `format!`, so the test never owns a raw `PathBuf` and the comparisons
/// read exactly as `.gitattributes` spells them.
fn repo_root() -> String {
    #[expect(
        clippy::disallowed_types,
        reason = "cargo env plumbing (CARGO_MANIFEST_DIR), consumed only once to derive the repo root"
    )]
    let manifest = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    );
    manifest
        .join("..")
        .join("..")
        .join("..")
        .to_string_lossy()
        .replace('\\', "/")
}

/// Every `served` path in the canvas vendor manifest, relative to
/// `crates/slices/jinn-canvas/resources/vendor/`.
fn manifest_rows() -> Vec<String> {
    let text = std::fs::read_to_string(format!(
        "{}/crates/slices/jinn-canvas/resources/vendor/vendor-manifest.toml",
        repo_root()
    ))
    .expect("read the vendor manifest");
    let parsed: toml::Value = text.parse().expect("the vendor manifest parses");
    parsed
        .get("assets")
        .and_then(toml::Value::as_array)
        .expect("the manifest carries an [[assets]] array")
        .iter()
        .map(|row| {
            row.get("served")
                .and_then(toml::Value::as_str)
                .expect("every row names a served path")
                .to_owned()
        })
        .collect()
}

/// The patterns in `.gitattributes` that set `-text`, as written.
fn text_unset_patterns() -> Vec<String> {
    let text = std::fs::read_to_string(format!("{}/.gitattributes", repo_root()))
        .expect("read .gitattributes");
    text.lines()
        .filter(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('#') && line.ends_with("-text")
        })
        .map(|line| {
            line.trim()
                .strip_suffix("-text")
                .expect("the line ends with -text")
                .trim()
                .to_owned()
        })
        .collect()
}

/// Whether `path` matches any of the `-text` patterns, by git's glob
/// rules as this repository uses them: a pattern ending in `/**` covers
/// everything beneath its directory, a pattern ending in `/*` covers the
/// directory's direct children, and anything else is a literal.
fn is_text_unset(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pattern| {
        if let Some(dir) = pattern.strip_suffix("/**") {
            path.starts_with(&format!("{dir}/"))
        } else if let Some(dir) = pattern.strip_suffix("/*") {
            // A direct child: the part after `dir/` names no further directory.
            path.strip_prefix(&format!("{dir}/"))
                .is_some_and(|rest| !rest.contains('/'))
        } else {
            path == pattern
        }
    })
}

#[rstest::rstest]
#[test]
fn every_manifest_asset_is_marked_text_unset() {
    // Given every row the build script pins, under the vendor directory.
    let rows = manifest_rows();
    assert!(!rows.is_empty(), "the vendor manifest names no assets");
    let patterns = text_unset_patterns();
    let unmarked: Vec<&String> = rows
        .iter()
        .filter(|row| {
            !is_text_unset(
                &format!("crates/slices/jinn-canvas/resources/vendor/{row}"),
                &patterns,
            )
        })
        .collect();

    // Then each has a `-text` line in .gitattributes.
    assert!(
        unmarked.is_empty(),
        "these pinned assets have no `-text` line in .gitattributes — a CRLF checkout \
         rewrites them and the sha256 build gate fails: {unmarked:?}"
    );
}

#[rstest::rstest]
#[test]
fn the_authored_canvas_files_are_marked_text_unset() {
    // Given the two jinn-owned files the build embeds beside the manifest
    // rows, and the web UI's committed icons whose bytes are hashed into
    // their URLs.
    let patterns = text_unset_patterns();
    let embedded = [
        "crates/slices/jinn-canvas/resources/vendor/canvas.css",
        "crates/slices/jinn-canvas/resources/vendor/canvas-telemetry.js",
        "crates/slices/jinn-webui2/resources/icon.svg",
    ];

    // Then each has a `-text` line.
    for path in embedded {
        assert!(
            is_text_unset(path, &patterns),
            "{path} is embedded by a build script and has no `-text` line in .gitattributes"
        );
    }
}

#[rstest::rstest]
#[test]
fn no_text_unset_pattern_names_a_missing_file() {
    // Given the `-text` patterns in the attributes file.
    let patterns = text_unset_patterns();

    // Then none is stale: each pattern's directory part names a path on disk.
    for pattern in &patterns {
        let base = pattern
            .strip_suffix("/**")
            .or_else(|| pattern.strip_suffix("/*"))
            .unwrap_or(pattern);
        assert!(
            std::path::Path::new(&format!("{}/{}", repo_root(), base)).exists(),
            "{pattern} in .gitattributes names nothing on disk"
        );
    }
}
