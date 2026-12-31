//! The document an export renders from.
//!
//! [`ExportDocument`] is a format-neutral projection of one session: a header
//! of metadata plus a flat, ordered list of [`ExportEntry`] values. It is
//! built from a [`jinn_session_state::snapshot::SessionSnapshot`] and knows
//! nothing about HTML or markdown — the renderers in `html.rs` and
//! `markdown.rs` are the only modules that name a concrete output language.
//!
//! Two projection rules shape it:
//!
//! - **Transient entries are absent.** They are UI-only by contract (never
//!   persisted, never sent to a model), so a welcome banner has no place in
//!   a shared transcript. Every other kind is present, in history order.
//! - **Tool bodies use [`ChatEntry::yank_text`].** That prefers
//!   `full_content` when the entry was truncated and strips ANSI escapes, so
//!   an export carries the whole payload rather than the head the terminal
//!   showed. Truncation is a display affordance and is not reproduced.
//! - **Sources stay structured.** A Sources entry's text is its titles joined
//!   with commas, which loses every address, so the projection carries the
//!   citations as [`ExportCitation`] values and leaves the body empty.

use jiff::Timestamp;
use jinn_core_types::attachment::{Attachment, AttachmentKind};
use jinn_core_types::chat_entry::ChatEntry;
use jinn_core_types::chat_entry::ChatEntryKind;
use jinn_core_types::model_selection::ModelSelection;
use jinn_core_types::tool_result_status::ToolResultStatus;
use jinn_session_state::snapshot::SessionSnapshot;
use marked_path::{Absolute, MarkedPathBuf};

/// How a tool result finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportToolStatus {
    /// The tool was still running when the session was captured.
    Pending,
    /// The tool succeeded.
    Success,
    /// The tool failed.
    Failure,
}

impl From<&ToolResultStatus> for ExportToolStatus {
    fn from(status: &ToolResultStatus) -> Self {
        match status {
            ToolResultStatus::Pending => Self::Pending,
            ToolResultStatus::Success => Self::Success,
            ToolResultStatus::Failure => Self::Failure,
        }
    }
}

impl ExportToolStatus {
    /// The lowercase word shown in a summary line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Success => "success",
            Self::Failure => "failure",
        }
    }
}

/// An attachment carried by a user entry or a tool result, still as raw
/// bytes: an image, a video clip, or an audio clip.
///
/// Renderers that can inline bytes (HTML, via a data URI) encode here — an
/// image as an `<img>`, a clip as a playable control; renderers that cannot
/// (markdown) fall back to a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportMedia {
    /// Which kind of media the bytes are.
    pub kind: AttachmentKind,
    /// The MIME type, e.g. `"image/png"`, `"video/webm"`, `"audio/webm"`.
    pub media_type: String,
    /// The raw bytes.
    pub data: Vec<u8>,
}

impl ExportMedia {
    /// The media as a `data:` URI, suitable for an `src` attribute.
    #[must_use]
    pub fn data_url(&self) -> String {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&self.data);
        format!("data:{};base64,{encoded}", self.media_type)
    }

    /// The word a text renderer names the media by: `image`, `video`, or
    /// `audio`.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        self.kind.as_str()
    }
}

/// Projects every attachment of an entry onto the export's media list, in
/// order and whatever its kind.
fn export_media(attachments: &[Attachment]) -> Vec<ExportMedia> {
    attachments
        .iter()
        .map(|a| ExportMedia {
            kind: a.kind(),
            media_type: a.media_type().to_owned(),
            data: a.data().to_vec(),
        })
        .collect()
}

/// One web-search source cited by an assistant turn.
///
/// Carried as data rather than flattened text so each renderer decides how a
/// source reads: a link in HTML, a bullet in markdown. The URL is model or
/// provider output, so a renderer checks it before making it an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportCitation {
    /// The source address, exactly as the citation carried it.
    pub url: String,
    /// The human-readable title the citation carried, possibly empty.
    pub title: String,
}

/// The link schemes an export turns into an address a reader can follow,
/// each written with its trailing colon.
const ALLOWED_LINK_SCHEMES: &[&str] = &["http:", "https:", "ftp:"];

/// Whether a link address may become an address in an export.
///
/// Every address an export emits is model or provider output, and the file is
/// deliberately script-free, so an address is followed only when its scheme is
/// one a reader can be sent to. An address with no scheme at all is a relative
/// path or an in-page fragment and carries nothing that can run, so it passes.
/// Scheme matching ignores case and surrounding whitespace.
#[must_use]
pub fn is_safe_link(dest: &str) -> bool {
    let trimmed = dest.trim().to_ascii_lowercase();
    let Some((scheme, _rest)) = trimmed.split_once(':') else {
        return true;
    };
    // A colon after a path, query, or fragment separator is part of the path,
    // not a scheme: `notes/2024:q3` and `#a:b` name no scheme.
    if scheme.contains(['/', '?', '#']) {
        return true;
    }
    ALLOWED_LINK_SCHEMES.contains(&format!("{scheme}:").as_str())
}

/// One projected chat entry.
///
/// `body` is the entry's full text for the disclosure-shaped kinds
/// (tool call, tool result, reasoning) and its rendered-source markdown for
/// the prose kinds. A Sources entry has no body: its content is `citations`.
/// Renderers decide how to present it, using `class` and `is_disclosure` to
/// group it.
#[derive(Debug, Clone)]
pub struct ExportEntry {
    /// The entry's kind name, e.g. `"user"`, `"tool_call"`, `"thinking"`.
    ///
    /// Taken from [`ChatEntry::kind_str`], so a new kind flows through to
    /// the output without the renderers learning a new case.
    pub class: &'static str,
    /// The entry's body text.
    pub body: String,
    /// A one-line label for a collapsed summary, if this entry collapses.
    pub summary: Option<String>,
    /// Whether a renderer should present this entry as a disclosure.
    ///
    /// True exactly for tool calls, tool results, and reasoning. Decided
    /// once here so every renderer inherits the same grouping.
    pub is_disclosure: bool,
    /// Images attached to a user entry, in order.
    pub media: Vec<ExportMedia>,
    /// The sources a Sources entry cites, in order. Empty for every other kind.
    pub citations: Vec<ExportCitation>,
    /// A tool result's outcome, when this entry is one.
    pub tool_status: Option<ExportToolStatus>,
    /// A tool result's line count, when this entry is one.
    pub line_count: Option<usize>,
    /// The entry's estimated token count, when one was computed.
    pub token_count: Option<u32>,
    /// When the entry was created.
    pub timestamp: Timestamp,
}

/// A session's header metadata.
///
/// Everything a reader needs to place the transcript: what it is, where it
/// came from, and when it happened. The token ledger and durable task list
/// are deliberately not exported.
#[derive(Debug, Clone)]
pub struct ExportDocument {
    /// The session title, or a fallback when untitled.
    pub title: String,
    /// The session's model selection, rendered as text.
    pub model: String,
    /// The working directory the session ran in.
    pub cwd: MarkedPathBuf<Absolute>,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When the session was last updated.
    pub updated_at: Timestamp,
    /// The session's stable identifier.
    pub session_id: String,
    /// The projected entries, in history order.
    pub entries: Vec<ExportEntry>,
}

/// A short single-line form of tool-call arguments, for a summary line.
///
/// Collapses whitespace so a multi-line JSON blob becomes one readable line
/// and truncates to `max` characters on a grapheme boundary. A renderer that
/// wants the full arguments uses the body instead.
#[must_use]
pub fn summarize_arguments(arguments: &str, max: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation as _;
    let collapsed = arguments.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    if collapsed.graphemes(true).count() <= max {
        return collapsed;
    }
    let head: String = collapsed
        .graphemes(true)
        .take(max.saturating_sub(1))
        .collect();
    format!("{head}…")
}

/// The line count of a body, for a tool-result summary line.
#[must_use]
pub fn line_count(body: &str) -> usize {
    body.lines().count()
}

/// Renders a model selection as the text a reader would recognize.
#[must_use]
pub fn model_text(model: &ModelSelection) -> String {
    match model {
        ModelSelection::Single(name) => name.clone(),
        ModelSelection::Alloy { models, .. } => models.join(", "),
    }
}

/// Projects one chat entry, or `None` when it should not be exported.
///
/// Returns `None` for [`ChatEntryKind::Transient`], which is UI-only by
/// contract. Every other kind is projected.
#[must_use]
pub fn project_entry(entry: &ChatEntry) -> Option<ExportEntry> {
    // A Sources entry is the one kind whose content is not its text, so it has
    // its own projection and never reaches the text-carrying match below.
    if let ChatEntryKind::Annotation { citations } = &entry.kind {
        return Some(project_sources(entry, citations));
    }

    // Neither kind reaches this match with text to carry: Sources returned
    // above, and a transient entry is UI-only. The arm keeps the match total.
    let (body, summary, is_disclosure, media, tool_status) = match &entry.kind {
        ChatEntryKind::Annotation { .. } | ChatEntryKind::Transient(_) => return None,
        ChatEntryKind::User {
            display,
            attachments,
            ..
        } => {
            let media = export_media(attachments);
            (display.clone(), None, false, media, None)
        }
        ChatEntryKind::ToolCall {
            name, arguments, ..
        } => {
            let summary = format!("{name} · {}", summarize_arguments(arguments, 72));
            (arguments.clone(), Some(summary), true, Vec::new(), None)
        }
        ChatEntryKind::ToolResult {
            name,
            status,
            attachments,
            ..
        } => {
            let body = entry.yank_text();
            let status = ExportToolStatus::from(status);
            let lines = line_count(&body);
            let summary = format!("{name} · {} · {lines} lines", status.as_str());
            let media = export_media(attachments);
            (body, Some(summary), true, media, Some(status))
        }
        ChatEntryKind::Thinking(_) => {
            let body = entry.yank_text();
            let summary = entry.token_count.map_or_else(
                || "reasoning".to_owned(),
                |n| format!("reasoning · ~{n} tokens"),
            );
            (body, Some(summary), true, Vec::new(), None)
        }
        ChatEntryKind::Compaction { .. }
        | ChatEntryKind::System(_)
        | ChatEntryKind::Error(_)
        | ChatEntryKind::Assistant(_)
        | ChatEntryKind::Actor { .. }
        | ChatEntryKind::Intersession { .. }
        | ChatEntryKind::RuleInterrupt { .. }
        | ChatEntryKind::Continuation { .. } => (entry.yank_text(), None, false, Vec::new(), None),
    };

    let lines = line_count(&body);
    Some(ExportEntry {
        class: entry.kind_str(),
        line_count: tool_status.map(|_| lines),
        body,
        summary,
        is_disclosure,
        media,
        citations: Vec::new(),
        tool_status,
        token_count: entry.token_count,
        timestamp: entry.timing.at(),
    })
}

/// Projects a Sources entry.
///
/// The citations are carried whole, address and title, because the entry's
/// flattened text keeps only the titles: an export that read that text would
/// list sources a reader could not follow. The body is empty, so no renderer
/// falls back to a comma-joined title run.
fn project_sources(
    entry: &ChatEntry,
    citations: &[jinn_core_types::url_citation::UrlCitation],
) -> ExportEntry {
    ExportEntry {
        class: entry.kind_str(),
        body: String::new(),
        summary: None,
        is_disclosure: false,
        media: Vec::new(),
        citations: citations
            .iter()
            .map(|c| ExportCitation {
                url: c.url.clone(),
                title: c.title.clone(),
            })
            .collect(),
        tool_status: None,
        line_count: None,
        token_count: entry.token_count,
        timestamp: entry.timing.at(),
    }
}

/// Projects a whole session snapshot into a renderable document.
#[must_use]
pub fn project_document(snapshot: &SessionSnapshot) -> ExportDocument {
    ExportDocument {
        title: snapshot
            .metadata
            .title
            .clone()
            .unwrap_or_else(|| "Untitled session".to_owned()),
        model: model_text(&snapshot.metadata.profile.model),
        cwd: snapshot.metadata.cwd.clone(),
        created_at: snapshot.metadata.created_at,
        updated_at: snapshot.metadata.updated_at,
        session_id: snapshot.metadata.session_id.to_string(),
        entries: snapshot.entries.iter().filter_map(project_entry).collect(),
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
    use jinn_core_types::chat_entry::ChatEntry;
    use jinn_core_types::context_override::ContextOverride;
    use unicode_segmentation::UnicodeSegmentation as _;

    /// Builds an entry of an arbitrary kind, mirroring what the entry
    /// constructors do for the kinds that have one.
    fn entry(kind: ChatEntryKind) -> ChatEntry {
        ChatEntry {
            id: jinn_core_types::chat_entry_id::ChatEntryId::new(),
            timing: jinn_core_types::entry_timing::EntryTiming::instant_now(),
            kind,
            pin_position: None,
            context_override: ContextOverride::Default,
            context_history: Vec::new(),
            token_count: None,
            model_used: None,
            model_requested: None,
        }
    }

    #[rstest::rstest]
    fn transient_entry_is_not_exported() {
        // Given a UI-only transient entry.
        let entry = entry(ChatEntryKind::Transient("welcome".to_owned()));

        // When projecting it.
        let projected = project_entry(&entry);

        // Then nothing is projected.
        assert!(projected.is_none());
    }

    #[rstest::rstest]
    fn tool_result_exports_full_content_not_the_truncated_head() {
        // Given a tool result whose display content was truncated.
        let entry = entry(ChatEntryKind::ToolResult {
            id: "call-1".into(),
            name: "read".to_owned(),
            content: "head...".to_owned(),
            status: ToolResultStatus::Success,
            full_content: Some("the whole untruncated output".to_owned()),
            truncation: None,
            pin_position: None,
            is_alert: false,
            attachments: Vec::new(),
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("tool results are exported");

        // Then the body is the full content, not the truncated head.
        assert_eq!(projected.body, "the whole untruncated output");
    }

    #[rstest::rstest]
    fn tool_result_without_full_content_exports_its_content() {
        // Given a tool result that was never truncated.
        let entry = entry(ChatEntryKind::ToolResult {
            id: "call-1".into(),
            name: "read".to_owned(),
            content: "complete".to_owned(),
            status: ToolResultStatus::Success,
            full_content: None,
            truncation: None,
            pin_position: None,
            is_alert: false,
            attachments: Vec::new(),
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("tool results are exported");

        // Then the body is that content.
        assert_eq!(projected.body, "complete");
    }

    #[rstest::rstest]
    fn tool_call_is_a_disclosure_with_a_one_line_summary() {
        // Given a tool call with multi-line arguments.
        let entry = entry(ChatEntryKind::ToolCall {
            id: "call-1".into(),
            name: "bash".to_owned(),
            arguments: "{\n  \"cmd\": \"ls\"\n}".to_owned(),
            child_session: None,
            reasoning_item: None,
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("tool calls are exported");

        // Then it collapses, and the summary is a single line.
        assert!(projected.is_disclosure);
        let summary = projected.summary.expect("tool calls have a summary");
        assert!(summary.starts_with("bash · "));
        assert!(!summary.contains('\n'));
    }

    #[rstest::rstest]
    fn thinking_is_a_disclosure_labelled_reasoning() {
        // Given a reasoning entry.
        let entry = entry(ChatEntryKind::Thinking("considering".to_owned()));

        // When projecting it.
        let projected = project_entry(&entry).expect("reasoning is exported");

        // Then it collapses and reads as reasoning, not thinking.
        assert!(projected.is_disclosure);
        assert_eq!(projected.class, "thinking");
        let summary = projected.summary.expect("reasoning has a summary");
        assert!(summary.starts_with("reasoning"));
    }

    #[rstest::rstest]
    fn assistant_is_not_a_disclosure() {
        // Given an assistant entry.
        let entry = entry(ChatEntryKind::Assistant("hello".to_owned()));

        // When projecting it.
        let projected = project_entry(&entry).expect("assistant is exported");

        // Then it renders inline rather than collapsed.
        assert!(!projected.is_disclosure);
        assert!(projected.summary.is_none());
    }

    #[rstest::rstest]
    fn user_images_are_carried_as_raw_bytes() {
        // Given a user entry with a one-pixel PNG attached.
        let bytes: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47];
        let entry = entry(ChatEntryKind::User {
            display: "look at this".to_owned(),
            expanded: "look at this".to_owned(),
            attachments: vec![Attachment::image("image/png".to_owned(), bytes.clone())],
            outcome: jinn_core_types::chat_entry::AttachmentOutcome::default(),
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("user entries are exported");

        // Then the image rides along as bytes with its media type.
        assert_eq!(projected.media.len(), 1);
        assert_eq!(projected.media.first().map(|i| i.data.clone()), Some(bytes));
        assert_eq!(
            projected.media.first().map(|i| i.media_type.clone()),
            Some("image/png".to_owned())
        );
        assert_eq!(
            projected.media.first().map(|i| i.kind),
            Some(AttachmentKind::Image)
        );
    }

    #[rstest::rstest]
    #[case(Attachment::video("video/webm".to_owned(), vec![1, 1], Some(12_000)), AttachmentKind::Video, "video/webm", vec![1, 1])]
    #[case(Attachment::audio("audio/ogg".to_owned(), vec![2, 2], Some(90_000)), AttachmentKind::Audio, "audio/ogg", vec![2, 2])]
    fn a_clip_rides_along_as_its_own_kind(
        #[case] clip: Attachment,
        #[case] kind: AttachmentKind,
        #[case] media_type: &str,
        #[case] clip_bytes: Vec<u8>,
    ) {
        // Given a user entry with one clip attached and no image.
        let entry = entry(ChatEntryKind::User {
            display: "listen".to_owned(),
            expanded: "listen".to_owned(),
            attachments: vec![clip],
            outcome: jinn_core_types::chat_entry::AttachmentOutcome::default(),
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("user entries are exported");

        // Then the clip rides along as bytes, its kind, and its media type.
        let only = projected.media.first().expect("one medium");
        assert_eq!(projected.media.len(), 1);
        assert_eq!(only.kind, kind);
        assert_eq!(only.media_type, media_type);
        assert_eq!(only.data, clip_bytes);
    }

    #[rstest::rstest]
    fn argument_summary_collapses_whitespace_and_truncates() {
        // Given a long multi-line argument blob.
        let args = "{\n  \"cmd\":\n   \"a very long command line that runs on and on\"\n}";

        // When summarizing it.
        let summary = summarize_arguments(args, 40);

        // Then it is one line, truncated with an ellipsis.
        assert!(!summary.contains('\n'));
        assert!(summary.ends_with('…'));
        assert!(summary.graphemes(true).count() <= 40);
    }

    #[rstest::rstest]
    fn argument_summary_leaves_short_arguments_intact() {
        // Given a short argument blob.
        let args = r#"{"cmd":"ls"}"#;

        // When summarizing it.
        let summary = summarize_arguments(args, 72);

        // Then it is returned verbatim.
        assert_eq!(summary, r#"{"cmd":"ls"}"#);
    }

    #[rstest::rstest]
    fn sources_entry_carries_each_citation_address_and_title() {
        // Given a Sources entry citing two pages.
        let entry = entry(ChatEntryKind::Annotation {
            citations: vec![
                jinn_core_types::url_citation::UrlCitation {
                    url: "https://example.com/a".to_owned(),
                    title: "Source A".to_owned(),
                    content: None,
                    start_index: None,
                    end_index: None,
                },
                jinn_core_types::url_citation::UrlCitation {
                    url: "https://example.com/b".to_owned(),
                    title: "Source B".to_owned(),
                    content: None,
                    start_index: None,
                    end_index: None,
                },
            ],
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("sources are exported");

        // Then every citation arrives with its address and title.
        assert_eq!(
            projected
                .citations
                .iter()
                .map(|c| (c.url.as_str(), c.title.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("https://example.com/a", "Source A"),
                ("https://example.com/b", "Source B"),
            ]
        );
    }

    #[rstest::rstest]
    fn sources_entry_projects_an_empty_body() {
        // Given a Sources entry citing one page.
        let entry = entry(ChatEntryKind::Annotation {
            citations: vec![jinn_core_types::url_citation::UrlCitation {
                url: "https://example.com/a".to_owned(),
                title: "Source A".to_owned(),
                content: None,
                start_index: None,
                end_index: None,
            }],
        });

        // When projecting it.
        let projected = project_entry(&entry).expect("sources are exported");

        // Then the body carries no flattened title run.
        assert_eq!(projected.body, "");
    }

    #[rstest::rstest]
    fn non_sources_entry_carries_no_citations() {
        // Given an assistant entry.
        let entry = entry(ChatEntryKind::Assistant("hello".to_owned()));

        // When projecting it.
        let projected = project_entry(&entry).expect("assistant is exported");

        // Then it cites nothing.
        assert_eq!(projected.citations, Vec::new());
    }

    #[rstest::rstest]
    #[case("https://example.com")]
    #[case("http://example.com/a/b")]
    #[case("ftp://files.example.com/doc.txt")]
    #[case("  HTTPS://example.com  ")]
    #[case("/docs/page")]
    #[case("#section")]
    #[case("notes/2024:q3")]
    fn link_address_a_reader_can_be_sent_to_is_safe(#[case] dest: &str) {
        // Given / When / Then inline: the address becomes a link.
        assert!(is_safe_link(dest));
    }

    #[rstest::rstest]
    #[case("javascript:alert(1)")]
    #[case("JaVaScRiPt:alert(1)")]
    #[case("  javascript:alert(1)")]
    #[case("data:text/html,<script>")]
    #[case("vbscript:msgbox")]
    #[case("file:///etc/passwd")]
    fn link_address_that_could_run_or_read_locally_is_refused(#[case] dest: &str) {
        // Given / When / Then inline: the address never becomes a link.
        assert!(!is_safe_link(dest));
    }
}
