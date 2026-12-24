//! `session_fetch` built-in tool — read a window of a persisted session transcript.
//!
//! Companion to `session_search`: drill into a search hit by its stable
//! `entry_id` with an agent-chosen amount of surrounding context, or read
//! the tail of a session. Ordinals in the output are rendered positions
//! (live state), never addresses.

use crate::tool_types::ToolContext;
use crate::tool_types::failed_result;
use jinn_core_types::SessionId;
use jinn_core_types::tool_types::{ToolCall, ToolDefinition, ToolResult};
use jinn_session_store_msg::{TranscriptView, TranscriptWindow};
use jinn_tools_msg::dump::{
    DUMP_PREVIEW_BYTES, DumpDecision, PreviewSide, classify_dump_argument, write_whole_dump,
};

use std::fmt::Write as _;

use marked_path::MarkedPathAccess as _;

use super::BoxedToolFuture;

/// Entries of context around the anchor when `context` is omitted.
const DEFAULT_CONTEXT: u64 = 6;
/// Upper bound on `context`.
const MAX_CONTEXT: u64 = 50;
/// Entries returned by a tail read when `limit` is omitted.
const DEFAULT_TAIL: u64 = 30;
/// Upper bound on a tail read.
const MAX_TAIL: u64 = 100;
/// Entries returned by a view read when `limit` is omitted.
const DEFAULT_VIEW: u64 = 20;
/// Soft per-entry render cap before elision.
const MAX_ENTRY_CHARS: usize = 2_000;

/// Why a `session_fetch` call could not run.
///
/// Variants carry everything the model needs in their message: the tool
/// boundary renders a failure as tool-result prose, and a `Report`'s
/// `Display` prints only the outermost context.
#[derive(Debug, wherror::Error)]
pub enum SessionFetchError {
    /// The call's JSON arguments were malformed.
    #[error("invalid JSON arguments: {detail}")]
    InvalidArguments {
        /// The parser's complaint.
        detail: String,
    },
    /// A numeric argument was not a positive integer.
    #[error("{name} must be a positive integer")]
    InvalidNumber {
        /// The argument's name.
        name: &'static str,
    },
    /// The `session_id` argument was not a UUID.
    #[error(
        "invalid session_id `{id}`: not a UUID — copy the id verbatim from a \
             session_search hit or the session list"
    )]
    InvalidSessionId {
        /// The raw string the caller passed.
        id: String,
    },
    /// No `session_id` was passed and no session is current.
    #[error("no session_id given and no current session")]
    NoCurrentSession,
    /// The store refused the fetch.
    #[error("session store failed: {detail}")]
    Store {
        /// The store's report.
        detail: String,
    },
    /// The `entry_id` argument was neither a rendered position nor a UUID.
    #[error(
        "invalid entry_id `{id}`: not a UUID — copy the id verbatim from a \
             session_search hit, or omit entry_id to read the tail of the session"
    )]
    InvalidEntryId {
        /// The raw string the caller passed.
        id: String,
    },
    /// The `entry_id` was a rendered `[position]` label, not an entry id.
    #[error(
        "entry_id must be the entry id from a session_search hit, not the [position] \
             label this tool prints. Got {got:?}, which is a rendered position: \
             positions shift as a session grows, so they are not addresses. Omit \
             entry_id to read the tail of the session instead."
    )]
    PositionalLabel {
        /// The raw string the caller passed.
        got: String,
    },
    /// The `before` argument was a rendered position, not an entry id.
    #[error(
        "before must be the entry id from a session_fetch line, not the #position \
         label. Got {got:?}, which is a rendered position: positions shift as a \
         session grows, so they are not addresses. Copy the id in parentheses."
    )]
    PositionalBefore {
        /// The raw string the caller passed.
        got: String,
    },
    /// The `before` argument was neither a rendered position nor a UUID.
    #[error(
        "invalid before `{id}`: not a UUID — copy the id in parentheses from a \
         session_fetch line"
    )]
    InvalidBefore {
        /// The raw string the caller passed.
        id: String,
    },
    /// `before` was passed without a `view`.
    #[error(
        "before needs a view: pass view 'user' or 'conversation' with it. The valid reads \
         are entry_id alone, a view with or without before, or neither."
    )]
    BeforeWithoutView,
    /// Two mutually exclusive arguments were passed together.
    #[error(
        "entry_id cannot be combined with {other}: pass entry_id alone for an \
         anchored read, or {other} for a view read"
    )]
    ConflictingArguments {
        /// The argument that cannot ride with `entry_id`.
        other: &'static str,
    },
    /// The `view` label was not one of the two views.
    #[error(
        "unknown view {got:?}: the views are 'conversation' (the thread, without tool \
         calls) and 'user' (what the user said)"
    )]
    UnknownView {
        /// The raw string the caller passed.
        got: String,
    },
}

/// Returns the tool definition for the `session_fetch` built-in tool.
#[must_use]
pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "session_fetch".to_owned(),
        description: "Read entries from a persisted session transcript. The companion to \
 session_search: pass the entry id from a search hit to see it in context, fetch the last \
 entries of a session to catch up on it, or read the thread without the tool noise.\n\nThree modes:\n  anchored — pass entry_id (from a session_search hit); returns it with surrounding entries. context controls how many entries total (default 6, max 50).\n  tail — omit entry_id and view; returns the last entries of the session, tools included (default 30, max 100).\n  view — pass view: \"conversation\" returns the thread (user, assistant, system, error, compaction, continuation, intersession, rule_interrupt) with an assistant entry as text only, never its tool calls or thinking; \"user\" returns only what the user said. limit is the number of matching entries (default 20, max 100). A long tool loop costs one call.\n\nBefore: with a view, pass before (an entry id) to read the entries older than it — page backwards through the thread.\n\nThese are separate reads: entry_id, view, and before never combine. Pass entry_id alone, or a view with or without before, or neither for a tail. A call that mixes them is refused.\n\nEach line is rendered as #position (id) role: text. The #position is a DISPLAY LABEL, NOT \
 an entry id — it is a running count that shifts as the session grows, and passing one as \
 entry_id or before is rejected. The id in parentheses is the address. Entries currently \
 excluded from the model's context are flagged [excluded from context] — useful for \
 understanding why something was forgotten.\n\nOmit session_id to read the current session.\n\
 Examples:\n  session_fetch({\"entry_id\": \"e-7f3a…\", \"context\": 10})\n  \
 session_fetch({\"view\": \"user\", \"limit\": 20})\n  \
 session_fetch({\"view\": \"conversation\", \"limit\": 20})\n  \
 session_fetch({\"view\": \"user\", \"before\": \"e-7f3a…\", \"limit\": 20})"
            .to_owned(),
        prompt_snippet: None,
        prompt_guidelines: vec![
            "Drill into session_search hits with session_fetch; keep context small (6-10) and \
 widen only if needed."
                .to_owned(),
        ],
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Session to read. Defaults to the current session."
                },
                "entry_id": {
                    "type": "string",
                    "description": "Anchor entry id copied verbatim from a session_search hit, for an anchored read on its own — never together with view or before. NOT the #position label this tool prints — positions are not addresses and are rejected. Omit for a tail or view read."
                },
                "context": {
                    "type": "integer",
                    "description": "Anchored mode: total entries to return around the anchor (1-50, default 6)."
                },
                "view": {
                    "type": "string",
                    "enum": ["conversation", "user"],
                    "description": "Read the thread instead of the raw tail: \"conversation\" is user, assistant, system, error, compaction, continuation, intersession and rule_interrupt entries, an assistant entry as text only (an assistant turn that was only a tool call is omitted); \"user\" is only what the user said. Cannot be combined with entry_id."
                },
                "before": {
                    "type": "string",
                    "description": "View mode only, never with entry_id: an entry id; return only matching entries older than it. Copy the id in parentheses from a session_fetch line, never the #position."
                },
                "limit": {
                    "type": "integer",
                    "description": "Tail mode: number of trailing entries to return (default 30). View mode: number of matching entries to return (default 20). Max 100."
                }
            }
        }),
        server_tool_type: None,
    }
}

/// Parsed and validated tool arguments.
#[derive(Debug)]
enum FetchMode {
    /// Anchored read around a specific entry.
    Anchored { entry_id: String, context: usize },
    /// Tail read of the last N entries.
    Tail { limit: usize },
    /// View read: the N most recent entries of a kind, optionally before an anchor.
    View {
        view: TranscriptView,
        before: Option<String>,
        limit: usize,
    },
}

/// Whether a value is a rendered `[position]` label rather than an entry id.
///
/// Entry ids here are UUIDs, so a bare integer is always a position copied
/// out of this tool's own output. Matching on that one shape is deliberate:
/// the store does the real validation, since it knows which session an id
/// belongs to, and a stricter guess would refuse a legitimate id.
fn is_rendered_position(value: &str) -> bool {
    value.parse::<u64>().is_ok()
}

/// Parses and validates raw JSON arguments.
fn parse_args(
    raw: &str,
) -> Result<(Option<String>, FetchMode), error_stack::Report<SessionFetchError>> {
    let args: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| SessionFetchError::InvalidArguments {
            detail: e.to_string(),
        })?;

    let session_id = args
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    let entry_id = args
        .get("entry_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    let mode = match entry_id {
        Some(entry_id) => {
            // `entry_id` is its own mode: a view or a `before` beside it is a
            // malformed call, never a silent precedence.
            for other in ["view", "before"] {
                if args.get(other).is_some_and(|v| !v.is_null()) {
                    return Err(SessionFetchError::ConflictingArguments { other }.into());
                }
            }
            // The output labels every line with a bracketed position, and a
            // position looks enough like a value to be copied straight into
            // this argument. It is not one: positions are rendered ordinals
            // that shift as the session grows, so honouring one silently
            // resolves to a *different* entry — often in another session,
            // which is how a fetch of "entry 0" once returned a confident
            // window of the wrong transcript. Refuse it by name instead.
            if is_rendered_position(&entry_id) {
                return Err(SessionFetchError::PositionalLabel { got: entry_id }.into());
            }
            let context = match args.get("context") {
                None | Some(serde_json::Value::Null) => DEFAULT_CONTEXT,
                Some(v) => {
                    let n = v
                        .as_u64()
                        .ok_or(SessionFetchError::InvalidNumber { name: "context" })?;
                    n.clamp(1, MAX_CONTEXT)
                }
            };
            let context = usize::try_from(context).unwrap_or(usize::MAX);
            FetchMode::Anchored { entry_id, context }
        }
        None => parse_unanchored(&args)?,
    };

    Ok((session_id, mode))
}

/// Parses a call with no `entry_id`: a view read when `view` is present, a
/// tail read otherwise.
fn parse_unanchored(
    args: &serde_json::Value,
) -> Result<FetchMode, error_stack::Report<SessionFetchError>> {
    let text = |key: &str| {
        args.get(key)
            .filter(|v| !v.is_null())
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let limit = |default: u64| -> Result<usize, error_stack::Report<SessionFetchError>> {
        let n = match args.get("limit") {
            None | Some(serde_json::Value::Null) => default,
            Some(v) => v
                .as_u64()
                .ok_or(SessionFetchError::InvalidNumber { name: "limit" })?,
        };
        Ok(usize::try_from(n.clamp(1, MAX_TAIL)).unwrap_or(usize::MAX))
    };
    let Some(view) = text("view") else {
        if text("before").is_some() {
            return Err(SessionFetchError::BeforeWithoutView.into());
        }
        return Ok(FetchMode::Tail {
            limit: limit(DEFAULT_TAIL)?,
        });
    };
    let view = TranscriptView::parse(&view).ok_or(SessionFetchError::UnknownView { got: view })?;
    let before = match text("before") {
        None => None,
        Some(before) => {
            // The same guard `entry_id` runs: a bare integer is a rendered
            // position copied out of this tool's own output, and honouring
            // it would resolve to a different entry.
            if is_rendered_position(&before) {
                return Err(SessionFetchError::PositionalBefore { got: before }.into());
            }
            Some(before)
        }
    };
    Ok(FetchMode::View {
        view,
        before,
        limit: limit(DEFAULT_VIEW)?,
    })
}

/// Resolves which session to read: explicit id or the current session.
///
/// An explicit id arrives as raw tool-argument text, so it is parsed
/// strictly: a malformed id is a malformed call, not a panic.
fn resolve_session(
    explicit: Option<String>,
    current: Option<&SessionId>,
) -> Result<SessionId, error_stack::Report<SessionFetchError>> {
    if let Some(id) = explicit {
        return SessionId::try_from_string(&id)
            .ok_or_else(|| SessionFetchError::InvalidSessionId { id }.into());
    }
    current
        .cloned()
        .ok_or(SessionFetchError::NoCurrentSession.into())
}

/// How each entry's text is rendered in a transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryText {
    /// The in-context rendering: whitespace collapsed, long entries elided
    /// to a head with a note.
    Elided,
    /// The dump rendering: the entry's whole text, exactly as stored.
    Whole,
}

/// Renders a fetched window as transcript text.
///
/// Each line is `#ordinal (id) kind[flag]: text`. With [`EntryText::Elided`]
/// an entry longer than [`MAX_ENTRY_CHARS`] is cut to a single-spaced head
/// and followed by an elision note; with [`EntryText::Whole`] the text is
/// written as stored, newlines and all, so the frame's first line names the
/// entry and the lines after it are the entry itself.
fn format_window(window: &TranscriptWindow) -> String {
    format_window_with(window, EntryText::Elided)
}

/// Renders a fetched window for a dump: every entry, whole.
fn format_window_whole(window: &TranscriptWindow) -> String {
    format_window_with(window, EntryText::Whole)
}

/// Renders a window under either text rendering; see [`format_window`].
fn format_window_with(window: &TranscriptWindow, rendering: EntryText) -> String {
    let title = window.title.as_deref().unwrap_or("Untitled Session");
    let first = window.entries.first().map_or(0, |e| e.ordinal);
    let last = window.entries.last().map_or(0, |e| e.ordinal);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "session \"{title}\" ({}) — entries {first}–{last} of {}",
        window.session_id, window.total_entries
    );

    let mut prev_ordinal: Option<usize> = None;
    for item in &window.entries {
        // Make elided gaps visible so rendered positions stay trustworthy.
        if let Some(prev) = prev_ordinal
            && item.ordinal > prev + 1
        {
            let _ = writeln!(
                out,
                "[{}] … {} entries not shown …",
                prev + 1,
                item.ordinal - prev - 1
            );
        }
        prev_ordinal = Some(item.ordinal);

        let flag = if item.excluded {
            " [excluded from context]"
        } else {
            ""
        };
        let text = item.entry.text();
        let (rendered, note) = match rendering {
            EntryText::Elided => elide_entry_text(&text),
            EntryText::Whole => (text, None),
        };
        // `#N`, not `[N]`: a bare integer in brackets is the one value a
        // reader might paste into `entry_id`, and `#` reads as a display
        // label rather than a value. The id is printed alongside so the
        // anchored mode is always one copy away.
        let _ = writeln!(
            out,
            "#{n} ({id}) {kind}{flag}: {rendered}",
            n = item.ordinal,
            id = item.entry.id,
            kind = item.entry.kind_str(),
        );
        if let Some(note) = note {
            let _ = writeln!(out, "    [{note}]");
        }
    }
    out
}

/// Splits an entry's text into (rendered text, optional elision note).
fn elide_entry_text(text: &str) -> (String, Option<String>) {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.len() <= MAX_ENTRY_CHARS {
        return (single, None);
    }
    let truncated: String = single.chars().take(MAX_ENTRY_CHARS).collect();
    (
        format!("{truncated}…"),
        Some(format!(
            "entry truncated, {} of {} chars shown",
            truncated.chars().count(),
            single.chars().count()
        )),
    )
}

/// Runs one transcript read against the store, rendering a store failure as
/// the message the tool result carries.
///
/// A `before` id is checked for shape here; whether it belongs to the
/// session is the store's to say, with its own legible error.
async fn read_window(
    store: &jinn_session_state::SessionStoreService,
    session_id: &SessionId,
    mode: &FetchMode,
) -> Result<Option<TranscriptWindow>, String> {
    let store_failure = |e: error_stack::Report<jinn_session_state::SessionStoreError>| {
        SessionFetchError::Store {
            detail: format!("{e:?}"),
        }
        .to_string()
    };
    match mode {
        FetchMode::Anchored { entry_id, context } => {
            let Some(anchor) = jinn_kernel::protocol::ChatEntryId::try_from_string(entry_id) else {
                return Err(SessionFetchError::InvalidEntryId {
                    id: entry_id.clone(),
                }
                .to_string());
            };
            store
                .fetch_window(session_id, &anchor, *context)
                .await
                .map_err(store_failure)
        }
        FetchMode::Tail { limit } => store
            .fetch_tail(session_id, *limit)
            .await
            .map_err(store_failure),
        FetchMode::View {
            view,
            before,
            limit,
        } => {
            let anchor = before
                .as_deref()
                .and_then(jinn_kernel::protocol::ChatEntryId::try_from_string);
            if before.is_some() && anchor.is_none() {
                return Err(SessionFetchError::InvalidBefore {
                    id: before.clone().unwrap_or_default(),
                }
                .to_string());
            }
            store
                .fetch_view(session_id, *view, anchor.as_ref(), *limit)
                .await
                .map_err(store_failure)
        }
    }
}

/// Executes the `session_fetch` built-in tool.
///
/// # Errors
///
/// Never returns `Err`; failures are reported as `ToolResult` with
/// `success = false` carrying the reason.
pub fn execute(call: ToolCall, ctx: ToolContext) -> BoxedToolFuture {
    let args_str = call.arguments.clone();
    let tool_call_id = call.id;
    let tool_name = call.name;

    Box::pin(async move {
        let fail = |msg: String| failed_result(&tool_call_id, &tool_name, &msg);

        let args = match parse_args(&args_str) {
            Ok(v) => v,
            Err(e) => return fail(e.to_string()),
        };

        let Some(store) = ctx.session_store else {
            return fail("session store unavailable".to_owned());
        };

        let session_id = match resolve_session(args.0.clone(), ctx.session_id.as_ref()) {
            Ok(id) => id,
            Err(e) => return fail(e.to_string()),
        };

        let window = read_window(&store, &session_id, &args.1).await;
        let window = match window {
            Ok(window) => window,
            Err(msg) => return fail(msg),
        };
        let Some(window) = window else {
            return fail(format!(
                "session {session_id} not found (or the anchor entry is not part of it; \
                 re-run session_search to confirm the entry id)"
            ));
        };
        if window.entries.is_empty() {
            let what = match &args.1 {
                FetchMode::View { view, before, .. } => format!(
                    "{view} entries{}",
                    if before.is_some() {
                        " older than that entry"
                    } else {
                        ""
                    }
                ),
                _ => "persisted entries".to_owned(),
            };
            return fail(format!("session {session_id} has no {what}"));
        }

        // Apply the standard outer output caps:
        // head-truncate the transcript and carry the unclipped text in
        // `full_content` so nothing is lost.
        let max_lines = ctx
            .max_output_lines
            .unwrap_or(jinn_tools_msg::truncation::DEFAULT_MAX_LINES);
        let max_bytes = ctx
            .max_output_bytes
            .unwrap_or(jinn_tools_msg::truncation::DEFAULT_MAX_BYTES);
        let full_content = format_window(&window);
        let truncation_result =
            jinn_tools_msg::truncation::truncate_head(&full_content, max_lines, max_bytes);

        let mut result = ToolResult {
            tool_call_id,
            name: tool_name,
            content: truncation_result.content,
            success: true,
            full_content: truncation_result.truncated.then_some(full_content),
            truncation: truncation_result.meta,
            pin_position: None,
            attachments: Vec::new(),
        };

        // A requested dump is written from the entries themselves, not from
        // the result: the result elided each entry and then clipped the
        // window, so a dump of it would be a dump of the losses. The stub's
        // preview is the head of the in-context window, the end a reader
        // of the transcript starts at.
        if let DumpDecision::Dump(dump_path) = classify_dump_argument(&args_str) {
            let in_context = result
                .full_content
                .clone()
                .unwrap_or_else(|| result.content.clone());
            write_whole_dump(
                &mut result,
                &dump_path,
                ctx.cwd.as_path(),
                &format_window_whole(&window),
                &in_context,
                DUMP_PREVIEW_BYTES,
                PreviewSide::Head,
            );
        }
        result
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod guidance_tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    fn description() -> String {
        definition().description
    }

    #[rstest::rstest]
    fn description_no_longer_carries_the_id_rule() {
        // Given the tool's definition.
        // When reading the description.
        // Then the address-by-id rule is not there as a separate sentence.
        let d = description();
        assert!(!d.contains("Always address"), "{d}");
    }
}
