//! Per-call tool-result dumping — the reserved `dump_to_path` argument.
//!
//! A tool call that carries a `dump_to_path` path argument has its successful
//! text result written to that path and replaced in-context by a small stub:
//! a pointer to the file plus a short head preview. The model keeps triage
//! information; the full text lives on disk where it can be `read` or
//! grepped on demand instead of being carried in context.
//!
//! The argument is a *reserved* argument name, peeked from the call's JSON
//! the same way `max_duration_secs` is — no per-tool code, no configuration.
//! Its contract is *either pass in a path or omit the field entirely*;
//! [`classify_dump_argument`] sorts each call into dump / absent / corrective
//! and [`apply_dump`] is the single interception point shared by both producer
//! paths (the builtin dispatch task and the MCP actor), applied after the
//! tool finishes and before the result enters context.
//!
//! Dumping is truncation with a disk copy: the stub lands in `content` (the
//! only field prompt assembly sends to the model), the original lands in
//! `full_content` (what clipboard yank, audit popups, and storage already
//! read), and the metadata records the fact via
//! [`TruncatedBy::DumpedToDisk`](jinn_core_types::tool_types::TruncatedBy::DumpedToDisk).
//!
//! Two tools produce a dump themselves instead of handing a finished result
//! to [`apply_dump`], because their in-context result is lossy by
//! construction and a dump of it would lose the output the dump exists to
//! keep: `bash` discards the head of a long output to bound memory, and
//! `session_fetch` elides each entry before rendering. Such a tool writes
//! every byte itself while it runs and then builds its stub with
//! [`stub_result`], so the model reads the file's real size. The dispatcher
//! skips [`apply_dump`] for a tool that owns its dump — a second pass would
//! overwrite the complete file with the truncated window.

use std::path::Path;

use jinn_core_types::tool_types::{ToolResult, TruncatedBy, TruncationMeta};
use marked_path::{Absolute, MarkedPathAccess as _, MarkedPathBuf};

/// The reserved tool-call argument that opts a call into dumping its result.
///
/// Defined in the layer-0 vocabulary (`jinn-core-types`) and re-exported
/// here, where the peeking and applying happen.
pub use jinn_core_types::tool_types::DUMP_TO_PATH_ARG;

/// Maximum bytes of the original carried into the in-context stub preview.
pub const DUMP_PREVIEW_BYTES: usize = 2048;

/// Outcome of applying a dump decision to a finished tool result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpApplied {
    /// The original was written to disk and the result stubbed in place.
    Dumped,
    /// The result was left untouched — not eligible, or the write failed.
    NotApplied,
}

/// What a tool call's reserved dump argument asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpDecision {
    /// The argument names a real path — dump the result there.
    Dump(String),
    /// The argument is absent or carries no meaningful value — no dump.
    Absent,
    /// The argument names true/false (the boolean-flag misreading) or a
    /// discard-sink spelling such as `/dev/null` (which would silently
    /// throw the result away). The caller rejects the call with
    /// [`DUMP_CORRECTION`] before the tool executes.
    Corrective,
}

/// The corrective failure text a tool call receives when its dump argument
/// carries a true/false spelling or a discard-sink spelling. Names the
/// field's contract — *pass in a path or omit the field entirely* — so the
/// model can correct on the retry.
pub const DUMP_CORRECTION: &str = "dump_to_path takes a file path or must be omitted \
entirely — it is neither a boolean flag (true/false is rejected) nor a discard sink \
(/dev/null, /dev/zero, nul, null, none are rejected: dumping there would silently throw \
the result away). Pass a real path to write the full result to disk (relative paths \
resolve against the working directory), or omit the field to keep the full result in \
context.";

/// The discard-sink spellings the misreading model reaches for instead of a
/// real path. Matched whole-value and case-insensitively against the
/// trimmed argument; a path merely containing one of these words is honored.
const DISCARD_SINK_SPELLINGS: [&str; 5] = ["/dev/null", "/dev/zero", "nul", "null", "none"];

/// Sort a tool call's reserved dump argument into a [`DumpDecision`].
///
/// Mirrors the reserved-`max_duration_secs` peek: a malformed arguments
/// string, a missing argument, a non-string value (including the JSON
/// booleans `true`/`false`, which already fall out of `as_str`), or a
/// blank string all yield [`DumpDecision::Absent`] — the caller proceeds
/// exactly as if the feature did not exist. Only the *string* spellings
/// `true`/`false` (case-insensitive, surrounding whitespace tolerated)
/// and the discard-sink family `/dev/null`, `/dev/zero`, `nul`, `null`,
/// `none` (case-insensitive, whole-value match) yield
/// [`DumpDecision::Corrective`]: those are the two observed misreadings —
/// the boolean flag and the discard sink — and either misfire silently
/// destroys the model's own tool output. Any other string is
/// [`DumpDecision::Dump`], carrying the untrimmed original spelling — path
/// resolution semantics are unchanged.
#[must_use]
pub fn classify_dump_argument(arguments: &str) -> DumpDecision {
    let value: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let Some(raw) = value.get(DUMP_TO_PATH_ARG) else {
        return DumpDecision::Absent;
    };
    let Some(text) = raw.as_str() else {
        return DumpDecision::Absent;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return DumpDecision::Absent;
    }
    if trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("false") {
        return DumpDecision::Corrective;
    }
    if DISCARD_SINK_SPELLINGS
        .iter()
        .any(|sink| trimmed.eq_ignore_ascii_case(sink))
    {
        return DumpDecision::Corrective;
    }
    DumpDecision::Dump(text.to_owned())
}

/// Apply a per-call dump to a finished tool result, in place.
///
/// Eligible results are successful, attachment-free, non-empty text results
/// with a dump path. The original text — [`ToolResult::full_content`] when
/// the tool already truncated, else [`ToolResult::content`] — is written to
/// `dump_path` (resolved against `cwd` when relative, parent directories
/// created first), then the result is stubbed: a pointer naming the path and
/// size, a head preview of up to `preview_bytes`, the original preserved in
/// `full_content`, and the metadata stamped with
/// [`TruncatedBy::DumpedToDisk`].
///
/// An ineligible or failed dump leaves the result untouched and returns
/// [`DumpApplied::NotApplied`] — a disk error must never surface as a tool
/// error to the model.
///
/// Only for a tool whose finished result *is* its whole output. A tool that
/// owns its dump (`bash`, `session_fetch`) writes the file itself while it
/// runs and stamps its own stub with [`stub_result`]; running this on its
/// result would overwrite the complete file with the truncated window.
pub fn apply_dump(
    result: &mut ToolResult,
    dump_path: &str,
    cwd: &Path,
    preview_bytes: usize,
) -> DumpApplied {
    // Failed results are never dumped: the failure narrative is the result.
    if !result.success {
        return DumpApplied::NotApplied;
    }
    // Attachment-bearing results ride the multimodal path; dumping their
    // text companion would mislead about where the images live.
    if !result.attachments.is_empty() {
        return DumpApplied::NotApplied;
    }
    // Clone the original out of the result so nothing below aliases it: the
    // already-truncated full copy wins over the truncated tail in `content`,
    // and every NotApplied path leaves the result untouched.
    let original = result
        .full_content
        .clone()
        .unwrap_or_else(|| result.content.clone());
    if original.is_empty() {
        return DumpApplied::NotApplied;
    }

    let Some(target) = resolve_dump_path(dump_path, cwd) else {
        return DumpApplied::NotApplied;
    };
    if write_original(&target, &original) == DumpApplied::NotApplied {
        return DumpApplied::NotApplied;
    }

    let preview = head_preview(&original, preview_bytes);
    result.full_content = Some(original.clone());
    stub_result(
        result,
        target.as_path(),
        original.len(),
        original.split('\n').count(),
        &preview,
        PreviewSide::Head,
    );
    tracing::debug!(
        path = %target.as_path().display(),
        bytes = original.len(),
        "tool result dumped to disk; stub published in its place"
    );
    DumpApplied::Dumped
}

/// Resolve the dump path the way every tool path resolves: absolute as-is,
/// relative joined onto `cwd`. Purely lexical — no canonicalization.
///
/// Returns `None` for a path that resolves non-absolute (only possible for a
/// malformed absolute form on Windows): the dump degrades to a no-op rather
/// than guessing at a path spelling.
#[must_use]
pub fn resolve_dump_path(dump_path: &str, cwd: &Path) -> Option<MarkedPathBuf<Absolute>> {
    let path = Path::new(dump_path);
    if path.is_absolute() {
        MarkedPathBuf::<Absolute>::new(path).ok()
    } else {
        MarkedPathBuf::<Absolute>::new(cwd).ok()?.join(path).ok()
    }
}

/// Create the target's parent directories first, then write the original.
///
/// Parent creation comes before the write because a dump path usually names
/// a file in directories that do not exist yet. Any failure logs a warning
/// and returns [`DumpApplied::NotApplied`]; the caller's result stays
/// untouched and degrades to today's behavior.
fn write_original(target: &MarkedPathBuf<Absolute>, original: &str) -> DumpApplied {
    let target = target.as_path();
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty())
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            %error,
            parent = %parent.display(),
            "dump_to_path: could not create parent directory; result left in context"
        );
        return DumpApplied::NotApplied;
    }
    if let Err(error) = std::fs::write(target, original) {
        tracing::warn!(
            %error,
            path = %target.display(),
            "dump_to_path: could not write dump file; result left in context"
        );
        return DumpApplied::NotApplied;
    }
    DumpApplied::Dumped
}

/// A dump file a tool writes itself while it runs.
///
/// Created by [`DumpFile::create`] with its parent directories made first.
/// Nothing is written to `result` until [`DumpFile::commit`] builds the
/// stub, and any failure — or a dropped, uncommitted file — leaves the
/// model with the tool's ordinary result and removes the file: a tool that
/// owned a dump must never publish half a file under a stub claiming a
/// whole one.
#[derive(Debug)]
pub struct DumpFile {
    target: MarkedPathBuf<Absolute>,
    file: Option<std::fs::File>,
    bytes: usize,
    lines: usize,
    /// Set once any write or count failed, so `commit` can refuse.
    failed: bool,
}

impl DumpFile {
    /// Open `dump_path` (resolved against `cwd`) for writing, creating
    /// missing parent directories.
    ///
    /// Returns `None` when the path cannot be resolved, a parent cannot be
    /// created, or the file cannot be written — the tool then runs exactly
    /// as if no dump was requested, and the reason is logged.
    #[must_use]
    pub fn create(dump_path: &str, cwd: &Path) -> Option<Self> {
        let target = resolve_dump_path(dump_path, cwd)?;
        let path = target.as_path();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(
                %error,
                parent = %parent.display(),
                "dump_to_path: could not create parent directory; result left in context"
            );
            return None;
        }
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
        {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "dump_to_path: could not open dump file; result left in context"
                );
                return None;
            }
        };
        Some(Self {
            target,
            file: Some(file),
            bytes: 0,
            lines: 0,
            failed: false,
        })
    }

    /// Append one piece of the output, counting bytes and newlines.
    ///
    /// A failed write is recorded and logged once; the tool keeps running
    /// and its in-context result is unaffected.
    pub fn write(&mut self, chunk: &[u8]) {
        if self.failed {
            return;
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if let Err(error) = std::io::Write::write_all(file, chunk) {
            tracing::warn!(
                %error,
                path = %self.target.as_path().display(),
                "dump_to_path: could not write dump file; result left in context"
            );
            self.failed = true;
            return;
        }
        self.bytes += chunk.len();
        self.lines += newline_count(chunk);
    }

    /// Replace `result` with the pointer stub for the file written.
    ///
    /// `preview` is drawn from the tool's own in-context text, so the stub
    /// shows the same end of the output the tool already shows. Returns
    /// [`DumpApplied::Dumped`] once the stub is in place, or
    /// [`DumpApplied::NotApplied`] — with the result untouched and the file
    /// removed — when a write failed or nothing was written.
    pub fn commit(
        mut self,
        result: &mut ToolResult,
        preview: &str,
        preview_bytes: usize,
        side: PreviewSide,
    ) -> DumpApplied {
        // Flush before the stub quotes the file's size: buffered pages not
        // yet on disk still count, and the figure must be the file's.
        if let Some(file) = self.file.as_mut()
            && let Err(error) = std::io::Write::flush(file)
            && !self.failed
        {
            tracing::warn!(
                %error,
                path = %self.target.as_path().display(),
                "dump_to_path: could not flush dump file; result left in context"
            );
            self.failed = true;
        }
        if self.failed || self.bytes == 0 {
            self.discard();
            return DumpApplied::NotApplied;
        }
        let preview = match side {
            PreviewSide::Head => head_preview(preview, preview_bytes),
            PreviewSide::Tail => tail_preview(preview, preview_bytes),
        };
        // Committed: the file is complete, so `Drop` must leave it alone.
        self.file = None;
        stub_result(
            result,
            self.target.as_path(),
            self.bytes,
            self.lines,
            &preview,
            side,
        );
        DumpApplied::Dumped
    }

    /// Remove the file, closing it first.
    fn discard(&mut self) {
        self.file = None;
        if let Err(error) = std::fs::remove_file(self.target.as_path())
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                %error,
                path = %self.target.as_path().display(),
                "dump_to_path: could not remove an incomplete dump file"
            );
        }
    }

    /// The resolved path the file was created at.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.target.as_path()
    }
}

impl Drop for DumpFile {
    fn drop(&mut self) {
        // An uncommitted file is an abandoned dump (the tool failed, was
        // cancelled, or never reached `commit`): take it off disk so no
        // half file outlives the call that asked for it.
        if self.file.is_some() {
            self.discard();
        }
    }
}

/// Write one complete dump in a single call.
///
/// For a tool whose whole output is in hand at once: creates the file,
/// writes `body`, and stamps the stub. The tool's in-context text is left
/// exactly as built. Returns [`DumpApplied::NotApplied`] — result untouched,
/// no file left behind — when the path cannot be resolved, the file cannot
/// be written, or `body` is empty.
pub fn write_whole_dump(
    result: &mut ToolResult,
    dump_path: &str,
    cwd: &Path,
    body: &str,
    preview: &str,
    preview_bytes: usize,
    side: PreviewSide,
) -> DumpApplied {
    let Some(mut file) = DumpFile::create(dump_path, cwd) else {
        return DumpApplied::NotApplied;
    };
    file.write(body.as_bytes());
    file.commit(result, preview, preview_bytes, side)
}

/// Which end of the original a stub's preview shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewSide {
    /// The first bytes of the original — what a reader opening the file sees.
    Head,
    /// The last bytes of the original — where a command's errors and final
    /// results sit, and the side the tool's in-context result already shows.
    Tail,
}

/// Count the newlines in `chunk`, the line count the file gains from it.
///
/// Chunks are single output lines, so the scan is over a short slice; the
/// `bytecount` crate's SIMD path would be a dependency bought for nothing.
#[expect(
    clippy::naive_bytecount,
    reason = "chunks are single lines, too short to profit from SIMD counting"
)]
fn newline_count(chunk: &[u8]) -> usize {
    chunk.iter().filter(|b| **b == b'\n').count()
}

/// The first `max_bytes` of `content`, cut at a char boundary.
///
/// A cut preview ends with `…` so the model can tell the head from the
/// whole. Content within the limit is returned whole, unmarked.
#[must_use]
pub fn head_preview(content: &str, max_bytes: usize) -> String {
    if content.len() <= max_bytes {
        return content.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", content.get(..end).unwrap_or_default())
}

/// The last `max_bytes` of `content`, cut at a char boundary.
///
/// A cut preview opens with `…` so the model can tell the tail from the
/// whole. Content within the limit is returned whole, unmarked.
#[must_use]
pub fn tail_preview(content: &str, max_bytes: usize) -> String {
    if content.len() <= max_bytes {
        return content.to_owned();
    }
    let mut start = content.len() - max_bytes;
    while !content.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", content.get(start..).unwrap_or_default())
}

/// The in-context stub: pointer naming the file and its size, then the preview.
///
/// `side` picks the one word that says which end of the file the preview is.
fn stub_content(target: &Path, total_bytes: usize, preview: &str, side: PreviewSide) -> String {
    let which = match side {
        PreviewSide::Head => "First",
        PreviewSide::Tail => "Last",
    };
    format!(
        "[Tool result written to {} ({}). {which} {} bytes of the content:]\n\n{}",
        target.display(),
        format_size(total_bytes),
        preview.len(),
        preview
    )
}

/// Replace a finished tool result with a pointer stub for a dump the tool
/// wrote itself.
///
/// The mirror of [`apply_dump`] for a tool that owns its dump: the file is
/// already on disk, so this only stamps the result. `total_bytes` is the
/// file's size — never the in-context window's — and `total_lines` its line
/// count; the stub names that size and carries `preview` from `side` of the
/// file. The in-context text (`content`, or a window already parked in
/// `full_content`) is left exactly as the tool built it, and `total_lines`
/// counts the file's lines.
pub fn stub_result(
    result: &mut ToolResult,
    target: &Path,
    total_bytes: usize,
    total_lines: usize,
    preview: &str,
    side: PreviewSide,
) {
    result.content = stub_content(target, total_bytes, preview, side);
    result.truncation = Some(TruncationMeta {
        truncated_by: TruncatedBy::DumpedToDisk,
        total_lines,
        total_bytes,
        output_lines: result.content.split('\n').count(),
        output_bytes: result.content.len(),
    });
    tracing::debug!(
        path = %target.display(),
        bytes = total_bytes,
        "tool result dumped to disk by its tool; stub published in its place"
    );
}

/// Format a byte count as a human-readable size string.
#[expect(
    clippy::cast_precision_loss,
    reason = "loss is negligible for a display label"
)]
fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;
    use jinn_testutil::{MarkedPathAccess, tempdir};

    fn text_result(content: &str) -> ToolResult {
        ToolResult {
            tool_call_id: "call_1".into(),
            name: "webReader".to_owned(),
            content: content.to_owned(),
            success: true,
            full_content: None,
            truncation: None,
            pin_position: None,
            attachments: Vec::new(),
        }
    }

    /// The stub spells the target path with native separators (the typed
    /// path join normalizes), so assertions on stub content must spell the
    /// dump path the same way.
    fn native(path: &str) -> String {
        path.replace('/', std::path::MAIN_SEPARATOR_STR)
    }

    #[rstest::rstest]
    fn dump_writes_original_and_stubs_content() {
        // Given a successful text result and a dump path.
        let dir = tempdir();
        let mut result = text_result("the full page text");

        // When applying the dump.
        let applied = apply_dump(&mut result, "out/page.md", dir.path.as_path(), 2048);

        // Then the original is on disk.
        assert_eq!(applied, DumpApplied::Dumped);
        let written =
            std::fs::read_to_string(dir.path.as_path().join("out/page.md")).expect("dump file");
        assert_eq!(written, "the full page text");

        // And the in-context result names the file and preserves the original.
        assert!(result.content.contains(&native("out/page.md")));
        assert!(result.content.contains("the full page text"));
        assert_eq!(result.full_content.as_deref(), Some("the full page text"));
        let meta = result.truncation.expect("dump meta");
        assert_eq!(meta.truncated_by, TruncatedBy::DumpedToDisk);
        assert_eq!(meta.total_bytes, "the full page text".len());
    }

    #[rstest::rstest]
    fn dump_creates_missing_parent_directories() {
        // Given a dump path whose parent directories do not exist.
        let dir = tempdir();
        let mut result = text_result("content");

        // When applying the dump to a nested path.
        let applied = apply_dump(
            &mut result,
            "research/deep/page.md",
            dir.path.as_path(),
            2048,
        );

        // Then the whole chain of parents was created and the file written.
        assert_eq!(applied, DumpApplied::Dumped);
        assert!(
            dir.path.as_path().join("research/deep/page.md").exists(),
            "nested parents must be created before the write"
        );
    }

    #[rstest::rstest]
    fn dump_prefers_full_content_over_truncated_tail() {
        // Given a result already truncated: a short tail in content, the
        // long original in full_content.
        let dir = tempdir();
        let original = "line1\nline2\nline3";
        let mut result = text_result("line3");
        result.full_content = Some(original.to_owned());

        // When applying the dump.
        let applied = apply_dump(&mut result, "page.md", dir.path.as_path(), 2048);

        // Then the disk file holds the untruncated original, not the tail.
        assert_eq!(applied, DumpApplied::Dumped);
        let written = std::fs::read_to_string(dir.path.as_path().join("page.md")).expect("dump");
        assert_eq!(written, original);

        // And full_content still carries the original, never the discarded tail.
        assert_eq!(result.full_content.as_deref(), Some(original));
    }

    #[rstest::rstest]
    fn dump_honors_absolute_paths() {
        // Given an absolute dump path under the temp root.
        let dir = tempdir();
        let target = dir.path.join("abs/page.md").expect("temp root joins");
        let mut result = text_result("content");

        // When applying the dump with that absolute path.
        let applied = apply_dump(
            &mut result,
            &target.as_path().to_string_lossy(),
            dir.path.as_path(),
            2048,
        );

        // Then the file lands exactly at the absolute path.
        assert_eq!(applied, DumpApplied::Dumped);
        assert!(target.as_path().exists());
    }

    #[rstest::rstest]
    fn failed_results_are_never_dumped() {
        // Given a failed result with a dump path.
        let dir = tempdir();
        let mut result = text_result("boom");
        result.success = false;

        // When applying the dump.
        let applied = apply_dump(&mut result, "out.md", dir.path.as_path(), 2048);

        // Then nothing was written and the result is untouched.
        assert_eq!(applied, DumpApplied::NotApplied);
        assert!(!dir.path.as_path().join("out.md").exists());
        assert_eq!(result.content, "boom");
        assert!(result.full_content.is_none());
        assert!(result.truncation.is_none());
    }

    #[rstest::rstest]
    fn results_with_attachments_are_skipped() {
        // Given a successful result carrying an image attachment.
        let dir = tempdir();
        let mut result = text_result("see attached");
        result.attachments = vec![jinn_core_types::attachment::Attachment::Image {
            media_type: "image/png".to_owned(),
            data: jinn_core_types::attachment::ImageBytes::new(b"png-bytes".to_vec()),
        }];

        // When applying the dump.
        let applied = apply_dump(&mut result, "out.md", dir.path.as_path(), 2048);

        // Then the result passes through untouched.
        assert_eq!(applied, DumpApplied::NotApplied);
        assert!(!dir.path.as_path().join("out.md").exists());
        assert_eq!(result.content, "see attached");
    }

    #[rstest::rstest]
    fn empty_results_are_left_untouched() {
        // Given a successful result with empty content and no full_content.
        let dir = tempdir();
        let mut result = text_result("");

        // When applying the dump.
        let applied = apply_dump(&mut result, "out.md", dir.path.as_path(), 2048);

        // Then nothing is written — a zero-byte file helps no one.
        assert_eq!(applied, DumpApplied::NotApplied);
        assert!(!dir.path.as_path().join("out.md").exists());
        assert_eq!(result.content, "");
    }

    #[rstest::rstest]
    fn write_failure_leaves_result_untouched() {
        // Given a dump path whose parent is an existing file, so both the
        // parent-directory creation and the write must fail.
        let dir = tempdir();
        let occupied = dir.path.as_path().join("occupied.txt");
        std::fs::write(&occupied, "not a directory").expect("seed file");
        let mut result = text_result("content");

        // When applying the dump through that blocked path.
        let applied = apply_dump(
            &mut result,
            &occupied.join("sub.md").to_string_lossy(),
            dir.path.as_path(),
            2048,
        );

        // Then the dump reports NotApplied and the result is byte-identical.
        assert_eq!(applied, DumpApplied::NotApplied);
        assert_eq!(result.content, "content");
        assert!(result.full_content.is_none());
        assert!(result.truncation.is_none());
    }

    #[rstest::rstest]
    fn preview_is_cut_at_a_char_boundary() {
        // Given multi-byte content longer than the preview limit.
        let dir = tempdir();
        let content = "あ".repeat(1000); // 3 bytes per char, 3000 bytes total
        let mut result = text_result(&content);

        // When applying the dump with a 100-byte preview limit.
        let applied = apply_dump(&mut result, "out.md", dir.path.as_path(), 100);

        // Then the stub's preview is valid UTF-8 within the cut, ending in an
        // ellipsis, and the disk file still holds the whole content.
        assert_eq!(applied, DumpApplied::Dumped);
        assert!(result.content.ends_with('…'));
        let preview = result
            .content
            .lines()
            .last()
            .expect("stub has a preview line");
        assert!(preview.len() <= 100 + "…".len());
        let written = std::fs::read_to_string(dir.path.as_path().join("out.md")).expect("dump");
        assert_eq!(written, content);
    }

    #[rstest::rstest]
    fn stub_carries_pointer_head_and_meta() {
        // Given a successful result within the preview limit.
        let dir = tempdir();
        let mut result = text_result("small");

        // When applying the dump.
        apply_dump(&mut result, "out.md", dir.path.as_path(), 2048);

        // Then the stub names the path and size, carries the whole content,
        // and the metadata reports the stub's own dimensions.
        assert!(result.content.contains("[Tool result written to"));
        assert!(result.content.contains("(5B)"));
        assert!(result.content.contains("small"));
        let meta = result.truncation.expect("meta");
        assert_eq!(meta.total_bytes, 5);
        assert_eq!(meta.total_lines, 1);
        assert_eq!(meta.output_bytes, result.content.len());
    }

    #[rstest::rstest]
    fn classify_dump_argument_reads_the_reserved_argument() {
        // Given call arguments carrying dump_to_path among other fields.
        let arguments = r#"{"url":"https://example.com","dump_to_path":"research/page.md"}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then the dump path comes back.
        assert_eq!(decision, DumpDecision::Dump("research/page.md".to_owned()));
    }

    #[rstest::rstest]
    fn classify_dump_argument_missing_returns_absent() {
        // Given call arguments without the reserved argument.
        let arguments = r#"{"url":"https://example.com"}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then the field is absent.
        assert_eq!(decision, DumpDecision::Absent);
    }

    #[rstest::rstest]
    fn classify_dump_argument_empty_string_is_not_a_path() {
        // Given an empty dump_to_path value.
        let arguments = r#"{"dump_to_path":""}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then it is treated as absent.
        assert_eq!(decision, DumpDecision::Absent);
    }

    #[rstest::rstest]
    fn classify_dump_argument_non_string_is_ignored() {
        // Given a non-string dump_to_path value.
        let arguments = r#"{"dump_to_path":42}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then it is ignored.
        assert_eq!(decision, DumpDecision::Absent);
    }

    #[rstest::rstest]
    fn classify_dump_argument_malformed_json_yields_absent() {
        // Given an arguments string that is not valid JSON.
        // When classifying.
        let decision = classify_dump_argument("not json");

        // Then the field is absent and there is no panic.
        assert_eq!(decision, DumpDecision::Absent);
    }

    #[rstest::rstest]
    #[case("false")]
    #[case("true")]
    #[case("False")]
    #[case("TRUE")]
    #[case("  false  ")]
    fn classify_dump_argument_flags_boolean_spellings_as_corrective(#[case] value: &str) {
        // Given a dump_to_path value spelling true/false as a string.
        let arguments = format!(r#"{{"dump_to_path":"{value}"}}"#);

        // When classifying.
        let decision = classify_dump_argument(&arguments);

        // Then the call is corrective, not a path named true or false.
        assert_eq!(decision, DumpDecision::Corrective);
    }

    #[rstest::rstest]
    #[case("/dev/null")]
    #[case("/dev/zero")]
    #[case("nul")]
    #[case("null")]
    #[case("none")]
    #[case("/DEV/NULL")]
    #[case("NULL")]
    #[case("None")]
    #[case("  /dev/null  ")]
    fn classify_dump_argument_flags_discard_sink_spellings_as_corrective(#[case] value: &str) {
        // Given a dump_to_path value naming a discard sink in any case.
        let arguments = format!(r#"{{"dump_to_path":"{value}"}}"#);

        // When classifying.
        let decision = classify_dump_argument(&arguments);

        // Then the call is corrective — dumping there would silently throw
        // the result away, so it is rejected before the tool runs.
        assert_eq!(decision, DumpDecision::Corrective);
    }

    #[rstest::rstest]
    #[case("notes/null_island.md")]
    #[case("none.md")]
    #[case("out/nul.txt")]
    #[case("/dev/zero/page.md")]
    fn classify_dump_argument_honors_paths_containing_sink_words(#[case] value: &str) {
        // Given a dump_to_path value that merely contains a sink word.
        let arguments = format!(r#"{{"dump_to_path":"{value}"}}"#);

        // When classifying.
        let decision = classify_dump_argument(&arguments);

        // Then the whole path is honored — the sink set matches whole
        // values only, never substrings.
        assert_eq!(decision, DumpDecision::Dump(value.to_owned()));
    }

    #[rstest::rstest]
    fn classify_dump_argument_json_boolean_false_is_absent_not_corrective() {
        // Given a JSON boolean false (not the string spelling).
        let arguments = r#"{"dump_to_path":false}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then it is absent — non-string values never carry a path, and the
        // corrective message is reserved for the string misreading.
        assert_eq!(decision, DumpDecision::Absent);
    }

    #[rstest::rstest]
    fn classify_dump_argument_whitespace_only_is_absent() {
        // Given a whitespace-only dump_to_path value.
        let arguments = r#"{"dump_to_path":"   "}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then it is treated as absent.
        assert_eq!(decision, DumpDecision::Absent);
    }

    #[rstest::rstest]
    fn classify_dump_argument_keeps_the_untrimmed_original_for_dump() {
        // Given a real path with surrounding whitespace.
        let arguments = r#"{"dump_to_path":" out/page.md "}"#;

        // When classifying.
        let decision = classify_dump_argument(arguments);

        // Then the path comes back untrimmed — trim only served the
        // boolean check, and path resolution semantics are unchanged.
        assert_eq!(decision, DumpDecision::Dump(" out/page.md ".to_owned()));
    }

    /// The bytes a tail preview keeps when cut: `max_bytes` plus the one
    /// leading ellipsis.
    const ELLIPSIS: usize = "…".len();

    #[rstest::rstest]
    fn tail_preview_keeps_the_last_bytes_with_a_leading_ellipsis() {
        // Given content longer than the limit.
        let content = "0123456789";

        // When taking a tail preview of four bytes.
        let preview = tail_preview(content, 4);

        // Then the last four bytes arrive behind an ellipsis.
        assert_eq!(preview, "…6789");
    }

    #[rstest::rstest]
    fn tail_preview_returns_short_content_whole_and_unmarked() {
        // Given content within the limit.
        // When taking a tail preview.
        let preview = tail_preview("short", 2048);

        // Then it is the content, with no ellipsis.
        assert_eq!(preview, "short");
    }

    #[rstest::rstest]
    fn tail_preview_cuts_at_a_char_boundary() {
        // Given multi-byte content longer than the limit: 3 bytes per char.
        let content = "あ".repeat(1000);

        // When taking a tail preview of 100 bytes.
        let preview = tail_preview(&content, 100);

        // Then the preview is valid UTF-8 within the cut, opening with an
        // ellipsis, and it is a suffix of the content.
        let body = preview
            .strip_prefix('…')
            .expect("cut preview opens with an ellipsis");
        assert!(preview.len() <= 100 + ELLIPSIS);
        assert!(content.ends_with(body));
    }

    #[rstest::rstest]
    fn dump_file_commits_a_stub_naming_the_written_file() {
        // Given a dump file with two lines written and a finished result.
        let dir = tempdir();
        let mut file = DumpFile::create("out/log.txt", dir.path.as_path()).expect("dump file");
        file.write(b"first line\nsecond line\n");
        let mut result = text_result("the in-context window");

        // When committing against the result.
        let applied = file.commit(
            &mut result,
            "the in-context window",
            2048,
            PreviewSide::Tail,
        );

        // Then the stub names the path and the file's size, the metadata
        // describes the file, and the file is on disk.
        assert_eq!(applied, DumpApplied::Dumped);
        assert!(result.content.contains(&native("out/log.txt")));
        assert!(result.content.contains("(23B)"), "{}", result.content);
        assert!(result.content.contains("Last 21 bytes of the content"));
        let meta = result.truncation.expect("dump meta");
        assert_eq!(meta.truncated_by, TruncatedBy::DumpedToDisk);
        assert_eq!(meta.total_bytes, 23);
        assert_eq!(meta.total_lines, 2);
        assert_eq!(
            std::fs::read(dir.path.as_path().join("out/log.txt")).expect("file"),
            b"first line\nsecond line\n"
        );
    }

    #[rstest::rstest]
    fn dump_file_commit_leaves_in_context_text_out_of_the_way() {
        // Given a committed dump over a result that already carried a
        // truncated window in full_content.
        let dir = tempdir();
        let mut file = DumpFile::create("out.txt", dir.path.as_path()).expect("dump file");
        file.write(b"whole output");
        let mut result = text_result("window");
        result.full_content = Some("window".to_owned());

        // When committing.
        file.commit(&mut result, "window", 2048, PreviewSide::Tail);

        // Then the stub replaced `content` and the window is still parked
        // in `full_content`, untouched.
        assert!(result.content.starts_with("[Tool result written to"));
        assert_eq!(result.full_content.as_deref(), Some("window"));
    }

    #[rstest::rstest]
    fn an_uncommitted_dump_file_is_removed_on_drop() {
        // Given a dump file with bytes written but never committed.
        let dir = tempdir();
        let target = dir.path.as_path().join("abandoned.txt");
        let path = target.to_string_lossy().into_owned();
        {
            let mut file = DumpFile::create(&path, dir.path.as_path()).expect("dump file");
            file.write(b"partial output");
        }

        // When the file goes out of scope uncommitted.
        // Then nothing is left on disk.
        assert!(!target.exists());
    }

    #[rstest::rstest]
    fn a_committed_dump_file_survives_the_end_of_its_scope() {
        // Given a dump file committed inside an inner scope.
        let dir = tempdir();
        let target = dir.path.as_path().join("kept.txt");
        let path = target.to_string_lossy().into_owned();
        let mut result = text_result("window");
        {
            let mut file = DumpFile::create(&path, dir.path.as_path()).expect("dump file");
            file.write(b"whole output");
            file.commit(&mut result, "window", 2048, PreviewSide::Tail);
        }

        // When the file handle leaves scope.
        // Then the file is still on disk with its contents.
        assert_eq!(
            std::fs::read(&target).expect("file survives"),
            b"whole output"
        );
    }

    #[rstest::rstest]
    fn an_empty_dump_file_is_not_committed() {
        // Given a dump file nothing was written to.
        let dir = tempdir();
        let file = DumpFile::create("empty.txt", dir.path.as_path()).expect("dump file");
        let mut result = text_result("nothing");

        // When committing.
        let applied = file.commit(&mut result, "nothing", 2048, PreviewSide::Tail);

        // Then no stub is published, the result is untouched, and the empty
        // file is removed.
        assert_eq!(applied, DumpApplied::NotApplied);
        assert_eq!(result.content, "nothing");
        assert!(!dir.path.as_path().join("empty.txt").exists());
    }

    #[rstest::rstest]
    fn dump_file_create_fails_when_the_parent_is_a_file() {
        // Given a path whose parent is an existing file.
        let dir = tempdir();
        let occupied = dir.path.as_path().join("occupied.txt");
        std::fs::write(&occupied, "not a directory").expect("seed file");

        // When creating the dump file under it.
        let file = DumpFile::create(
            &occupied.join("sub.md").to_string_lossy(),
            dir.path.as_path(),
        );

        // Then creation is refused.
        assert!(file.is_none());
    }

    #[rstest::rstest]
    fn dump_file_overwrites_a_file_left_at_the_path() {
        // Given a stale file at the dump path.
        let dir = tempdir();
        let target = dir.path.as_path().join("out.txt");
        std::fs::write(&target, "stale contents that must go").expect("stale file");

        // When creating the dump file at the same path, writing one byte,
        // and committing.
        let mut result = text_result("window");
        DumpFile::create("out.txt", dir.path.as_path())
            .expect("dump file")
            .write(b"x");
        let applied = {
            let mut file = DumpFile::create("out.txt", dir.path.as_path()).expect("dump file");
            file.write(b"x");
            file.commit(&mut result, "window", 2048, PreviewSide::Tail)
        };

        // Then the committed file is the new one-byte file, not the stale one.
        assert_eq!(applied, DumpApplied::Dumped);
        assert_eq!(std::fs::read(&target).expect("file"), b"x");
        assert_eq!(result.truncation.expect("meta").total_bytes, 1);
    }

    #[rstest::rstest]
    fn write_whole_dump_writes_the_body_and_stubs_the_result() {
        // Given a complete body and a finished result.
        let dir = tempdir();
        let mut result = text_result("the in-context window");

        // When writing the whole dump.
        let applied = write_whole_dump(
            &mut result,
            "notes/window.md",
            dir.path.as_path(),
            "first\nsecond\nthird\n",
            "the in-context window",
            2048,
            PreviewSide::Head,
        );

        // Then the file holds the body whole and the stub names its size.
        assert_eq!(applied, DumpApplied::Dumped);
        assert_eq!(
            std::fs::read_to_string(dir.path.as_path().join("notes/window.md")).expect("file"),
            "first\nsecond\nthird\n"
        );
        assert!(result.content.contains("(19B)"), "{}", result.content);
        assert!(result.content.contains("First 21 bytes"));
        assert_eq!(result.truncation.expect("meta").total_lines, 3);
    }

    #[rstest::rstest]
    fn write_whole_dump_with_an_empty_body_leaves_the_result_alone() {
        // Given an empty body.
        let dir = tempdir();
        let mut result = text_result("window");

        // When writing the whole dump.
        let applied = write_whole_dump(
            &mut result,
            "out.md",
            dir.path.as_path(),
            "",
            "window",
            2048,
            PreviewSide::Head,
        );

        // Then nothing is written and the result is untouched.
        assert_eq!(applied, DumpApplied::NotApplied);
        assert_eq!(result.content, "window");
        assert!(!dir.path.as_path().join("out.md").exists());
    }

    #[rstest::rstest]
    fn dump_correction_names_the_pass_a_path_or_omit_contract() {
        // Given the corrective message constant.
        // When reading it.
        let message = DUMP_CORRECTION;

        // Then it names the field, the path alternative, and the omit
        // alternative — the three words the model needs to correct.
        assert!(message.contains("dump_to_path"), "{message}");
        assert!(message.contains("path"), "{message}");
        assert!(message.contains("omit"), "{message}");
        // And it teaches both misreadings: the boolean flag and the
        // discard sink.
        assert!(message.contains("boolean flag"), "{message}");
        assert!(message.contains("/dev/null"), "{message}");
        assert!(message.contains("discard sink"), "{message}");
    }
}
