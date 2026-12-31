//! The Markdown export format.
//!
//! Markdown is the paste-friendly format: it goes into a PR description, a
//! bug report, or a chat window without a renderer, so it stays close to the
//! model's own markdown and adds only the structure a transcript needs —
//! a heading per entry, and a labelled block for the kinds that HTML can
//! collapse.
//!
//! There is no disclosure primitive in Markdown, so tool calls, tool
//! results, and reasoning become `<details>`-free labelled sections under a
//! bold summary line, with the body in a fenced block. Fences are lengthened
//! past the longest run of backticks in the body so a body containing
//! ``` cannot terminate the block early.
//!
//! Images are referenced by their media type and byte count rather than
//! inlined: a Markdown file that is meant to be pasted cannot carry
//! megabytes of base64, and the alternative — a path that only exists in the
//! exporting machine's memory — would be a broken link.
//!
//! Sources are a bullet list of links, one source per line. A citation's
//! address becomes a link only when its scheme is one a reader can be sent
//! to; every other source is listed by title alone.

use crate::document::ExportCitation;
use crate::document::ExportDocument;
use crate::document::ExportEntry;
use crate::document::is_safe_link;
use crate::format::ExportFormat;

/// The visible label above a prose entry.
fn prose_label(class: &str) -> &'static str {
    match class {
        "user" => "You",
        "assistant" => "Assistant",
        "actor" => "Actor",
        "system" => "System",
        "error" => "Error",
        "compaction" => "Compaction summary",
        "annotation" => "Sources",
        _ => "Entry",
    }
}

/// A fence long enough to survive the longest backtick run in `body`.
///
/// Three backticks is the minimum; a body containing ``` needs four, and so
/// on. Without this, a tool result quoting markdown would break out of its
/// block and reflow the rest of the document.
#[must_use]
pub fn fence_for(body: &str) -> String {
    let mut longest = 0_usize;
    let mut run = 0_usize;
    for ch in body.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.max(2) + 1)
}

/// The text a reader clicks for a citation: its title, or its address when the
/// citation carried none, so no source is ever an empty link.
fn citation_text(citation: &ExportCitation) -> &str {
    if citation.title.is_empty() {
        &citation.url
    } else {
        &citation.title
    }
}

/// Renders one citation as a bullet: a markdown link for an address a reader
/// can be sent to, otherwise its title alone.
fn render_citation(citation: &ExportCitation) -> String {
    let text = citation_text(citation);
    if is_safe_link(&citation.url) {
        format!("- [{text}]({})", citation.url)
    } else {
        format!("- {text}")
    }
}

/// Renders one entry as a labelled section.
fn render_entry(entry: &ExportEntry, out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("### ");
    out.push_str(prose_label(entry.class));
    out.push('\n');
    if let Some(summary) = &entry.summary {
        let _ = writeln!(out, "**{summary}**\n");
    }
    if entry.class == "annotation" {
        for citation in &entry.citations {
            let _ = writeln!(out, "{}", render_citation(citation));
        }
        out.push('\n');
    } else if entry.is_disclosure {
        let fence = fence_for(&entry.body);
        out.push_str(&fence);
        out.push('\n');
        out.push_str(&entry.body);
        if !entry.body.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&fence);
        out.push_str("\n\n");
    } else {
        out.push_str(&entry.body);
        out.push_str("\n\n");
    }
    for media in &entry.media {
        let _ = writeln!(
            out,
            "_(attached {}: {} bytes)_\n",
            media.kind_name(),
            media.data.len()
        );
    }
}

/// Renders a whole document as a Markdown file.
#[must_use]
pub fn render_markdown_document(doc: &ExportDocument) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "# {}\n", doc.title);
    let _ = writeln!(out, "- **Model:** {}", doc.model);
    let _ = writeln!(out, "- **Working directory:** {}", doc.cwd);
    let _ = writeln!(out, "- **Created:** {}", doc.created_at);
    let _ = writeln!(out, "- **Updated:** {}", doc.updated_at);
    let _ = writeln!(out, "- **Entries:** {}\n", doc.entries.len());
    for entry in &doc.entries {
        render_entry(entry, &mut out);
    }
    out
}

/// The Markdown [`ExportFormat`].
///
/// Named only here and in `format.rs`'s resolver arm; no other call site
/// knows this type exists.
#[derive(Debug, Clone, Copy)]
pub struct MarkdownExport;

impl ExportFormat for MarkdownExport {
    fn name(&self) -> &'static str {
        "markdown"
    }

    fn extension(&self) -> &'static str {
        "md"
    }

    fn render(&self, doc: &ExportDocument) -> String {
        render_markdown_document(doc)
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;
    use jiff::Timestamp;

    fn doc_with(entries: Vec<ExportEntry>) -> ExportDocument {
        // The cwd is fixture data nothing reads back from disk: the temp root
        // only keeps test paths off absolute literals, so it is deleted when
        // this helper returns and no tempdir lifetime reaches the call sites.
        let dir = jinn_testutil::tempdir();
        let cwd = dir.path.join("work").expect("temp root joins a bare name");
        ExportDocument {
            title: "Test session".to_owned(),
            model: "test-model".to_owned(),
            cwd,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
            session_id: "s-1".to_owned(),
            entries,
        }
    }

    fn entry_of(class: &'static str, body: &str) -> ExportEntry {
        ExportEntry {
            class,
            body: body.to_owned(),
            summary: None,
            is_disclosure: false,
            media: Vec::new(),
            citations: Vec::new(),
            tool_status: None,
            line_count: None,
            token_count: None,
            timestamp: Timestamp::UNIX_EPOCH,
        }
    }

    /// A Sources entry citing `urls` with titles `Title 1`, `Title 2`, ...
    fn sources_of(urls: &[&str]) -> ExportEntry {
        let mut entry = entry_of("annotation", "");
        entry.citations = urls
            .iter()
            .enumerate()
            .map(|(at, url)| ExportCitation {
                url: (*url).to_owned(),
                title: format!("Title {}", at + 1),
            })
            .collect();
        entry
    }

    /// A tool call entry that collapses, labelled with its summary.
    fn tool_call(label: &str) -> ExportEntry {
        let body = format!(r#"{{"cmd":"{label}"}}"#);
        let mut entry = entry_of("tool_call", &body);
        entry.is_disclosure = true;
        entry.summary = Some(format!("bash · {label}"));
        entry
    }

    #[rstest::rstest]
    fn markdown_source_passes_through_as_markdown() {
        // Given an assistant message that is already markdown.
        let doc = doc_with(vec![entry_of("assistant", "## Findings\n\n- one\n- two")]);

        // When rendering it.
        let md = render_markdown_document(&doc);

        // Then the model's own markdown survives, unescaped and unrendered.
        assert!(md.contains("## Findings"));
        assert!(md.contains("- one"));
    }

    #[rstest::rstest]
    fn disclosure_entry_renders_as_a_fenced_block() {
        // Given a tool result that collapses.
        let mut entry = entry_of("tool_result", "line one\nline two");
        entry.is_disclosure = true;
        entry.summary = Some("read · success · 2 lines".to_owned());
        let doc = doc_with(vec![entry]);

        // When rendering it.
        let md = render_markdown_document(&doc);

        // Then it is a labelled section with a fenced body.
        assert!(md.contains("**read · success · 2 lines**"));
        assert!(md.contains("```"));
        assert!(md.contains("line one\nline two"));
    }

    #[rstest::rstest]
    fn fence_grows_past_a_backtick_run_in_the_body() {
        // Given a body containing a triple-backtick run.
        let body = "before\n```\nnot a fence\n```\nafter";

        // When picking a fence for it.
        let fence = fence_for(body);

        // Then the fence is longer than the run inside the body.
        assert!(fence.len() > 3);
    }

    #[rstest::rstest]
    fn plain_body_uses_a_three_backtick_fence() {
        // Given a body with no backticks.

        // When a fence is picked for it.
        let fence = fence_for("nothing special");

        // Then the ordinary three-backtick fence is used.
        assert_eq!(fence, "```");
    }

    #[rstest::rstest]
    fn document_header_carries_the_session_metadata() {
        // Given a one-entry document.
        let doc = doc_with(vec![entry_of("user", "hi")]);

        // When rendering it.
        let md = render_markdown_document(&doc);

        // Then the metadata block is present.
        assert!(md.starts_with("# Test session"));
        assert!(md.contains("**Model:** test-model"));
        let cwd_label = doc.cwd.to_string();
        assert!(md.contains(cwd_label.as_str()));
        assert!(md.contains("**Entries:** 1"));
    }

    #[rstest::rstest]
    fn sources_render_as_one_linked_bullet_per_citation() {
        // Given a Sources entry citing two pages.
        let doc = doc_with(vec![sources_of(&[
            "https://example.com/a",
            "https://example.com/b",
        ])]);

        // When rendering it.
        let md = render_markdown_document(&doc);

        // Then each source is its own linked bullet.
        assert!(md.contains("- [Title 1](https://example.com/a)\n"));
        assert!(md.contains("- [Title 2](https://example.com/b)\n"));
    }

    #[rstest::rstest]
    fn sources_list_an_unfollowable_address_by_title_alone() {
        // Given a Sources entry whose citation carries a script address.
        let doc = doc_with(vec![sources_of(&["javascript:alert(1)"])]);

        // When rendering it.
        let md = render_markdown_document(&doc);

        // Then the bullet is the title with no link.
        assert!(md.contains("- Title 1\n"));
        assert!(!md.contains("javascript:"));
    }

    #[rstest::rstest]
    fn tool_work_between_a_user_message_and_its_reply_stays_flat() {
        // Given a user turn with a tool call before the reply.
        let doc = doc_with(vec![
            entry_of("user", "question"),
            tool_call("ls"),
            entry_of("assistant", "answer"),
        ]);

        // When rendering it.
        let md = render_markdown_document(&doc);

        // Then no turn grouping is invented: each entry is its own section.
        assert_eq!(md.matches("### ").count(), 3);
        assert!(!md.contains("Tool loop"));
    }
}
