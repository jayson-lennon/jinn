//! Freehand transcript bookkeeping — what the session remembers between
//! writing `transcript.json` and adopting an edit of it.
//!
//! The dispatch sites write the file and record what they wrote; the next
//! continuation reads the file back and compares. Three facts survive that
//! gap, and only these: the hash of the bytes jinn wrote (so "edited" is a
//! hash mismatch, not a guess), the text jinn wrote (so a rejected edit can
//! be reverted byte for byte), the slice of history the file stood for (so
//! adoption replaces exactly that slice and nothing outside it), and ���
//! from adoption until the provider's verdict — the history as it stood
//! before the edit (so an array the API rejects can be put back).
//!
//! Process-local: a reloaded session re-exports on its first dispatch.

use super::*;
use jinn_core_types::ChatEntry;

/// The entry-index range `[start, end)` of a session's history that one
/// transcript export stood for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptSpan {
    /// Index of the first entry the export covered.
    pub start: usize,
    /// One past the last entry the export covered.
    pub end: usize,
}

/// What the last dispatch wrote, and what it stood for.
#[derive(Debug, Clone, Default)]
pub struct TranscriptState {
    /// SHA-256 (lowercase hex) of the bytes last written to the file.
    pub hash: Option<String>,
    /// The exact text last written, for reverting a rejected edit.
    pub last_export: Option<String>,
    /// The history slice the export stood for.
    pub span: Option<TranscriptSpan>,
    /// The history as it stood before an adopted edit, held until the
    /// provider accepts or rejects the edited array: acceptance clears it,
    /// rejection restores it.
    pub pre_edit: Option<Vec<ChatEntry>>,
}

impl TranscriptState {
    /// Records a fresh export over `[start, end)`. A fresh export
    /// supersedes whatever edit the previous one might have adopted, so any
    /// held pre-edit history is dropped with it.
    pub fn record_export(&mut self, hash: String, text: String, span: TranscriptSpan) {
        self.hash = Some(hash);
        self.last_export = Some(text);
        self.span = Some(span);
        self.pre_edit = None;
    }

    /// Holds `history` as the pre-edit state of an edit just adopted, so a
    /// provider rejection can put it back.
    pub fn record_adopted_edit(&mut self, history: Vec<ChatEntry>) {
        self.pre_edit = Some(history);
    }

    /// Takes the held pre-edit history, if any: the caller is about to
    /// restore it, and it must not be restored twice.
    pub fn take_pre_edit(&mut self) -> Option<Vec<ChatEntry>> {
        self.pre_edit.take()
    }

    /// Records the hash of a file that was just adopted, so the same bytes
    /// are not adopted again on the next continuation.
    pub fn record_adopted(&mut self, hash: String) {
        self.hash = Some(hash);
    }

    /// Forgets everything, as when the session leaves Freehand mode.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The span the last export stood for, defaulting to the whole history
    /// when nothing has been exported yet.
    #[must_use]
    pub fn span_or_whole(&self, history_len: usize) -> TranscriptSpan {
        self.span.unwrap_or(TranscriptSpan {
            start: 0,
            end: history_len,
        })
    }
}

/// The span of `history` an export covers: every entry from the first one
/// in context to the end. Entries before the first in-context entry are
/// never in the file, so adoption never touches them.
#[must_use]
pub fn exported_span(history: &[ChatEntry]) -> TranscriptSpan {
    let start = history
        .iter()
        .position(ChatEntry::is_in_context)
        .unwrap_or(history.len());
    TranscriptSpan {
        start,
        end: history.len(),
    }
}

/// Splices `imported` over `[span.start, span.end)` of `history`,
/// returning the new history. Entries outside the span survive in place.
#[must_use]
pub fn splice_over_span(
    history: &[ChatEntry],
    span: TranscriptSpan,
    imported: Vec<ChatEntry>,
) -> Vec<ChatEntry> {
    let end = span.end.min(history.len());
    let start = span.start.min(end);
    let (before, rest) = history.split_at(start);
    let (_, after) = rest.split_at(end - start);
    let mut out = Vec::with_capacity(before.len() + imported.len() + after.len());
    out.extend_from_slice(before);
    out.extend(imported);
    out.extend_from_slice(after);
    out
}

impl ChatSessionState {
    /// The session's Freehand transcript bookkeeping.
    #[must_use]
    pub fn transcript(&self) -> &TranscriptState {
        &self.core.ephemeral.transcript
    }

    /// The session's Freehand transcript bookkeeping, mutably.
    pub fn transcript_mut(&mut self) -> &mut TranscriptState {
        &mut self.core.ephemeral.transcript
    }

    /// Records that an export of `[span]` was written with `hash` and `text`.
    pub fn record_transcript_export(&mut self, hash: String, text: String, span: TranscriptSpan) {
        self.core
            .ephemeral
            .transcript
            .record_export(hash, text, span);
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;

    fn texts(history: &[ChatEntry]) -> Vec<String> {
        history
            .iter()
            .map(|entry| match &entry.kind {
                jinn_core_types::ChatEntryKind::User { expanded, .. } => expanded.clone(),
                jinn_core_types::ChatEntryKind::Assistant(text) => text.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[rstest::rstest]
    fn span_defaults_to_the_whole_history_when_nothing_was_exported() {
        // Given a fresh transcript state.
        let state = TranscriptState::default();

        // When asking for its span against a 4-entry history.
        let span = state.span_or_whole(4);

        // Then it covers everything.
        assert_eq!(span, TranscriptSpan { start: 0, end: 4 });
    }

    #[rstest::rstest]
    fn a_fresh_export_drops_a_held_pre_edit_history() {
        // Given a state holding the pre-edit history of an adopted edit.
        let mut state = TranscriptState::default();
        state.record_adopted_edit(vec![ChatEntry::user("before")]);

        // When the next dispatch records a fresh export.
        state.record_export(
            "hash".to_owned(),
            "text".to_owned(),
            TranscriptSpan { start: 0, end: 1 },
        );

        // Then the held history is gone — the new export supersedes that edit.
        assert!(state.take_pre_edit().is_none());
    }

    #[rstest::rstest]
    fn taking_the_pre_edit_history_yields_it_exactly_once() {
        // Given a state holding the pre-edit history of an adopted edit.
        let mut state = TranscriptState::default();
        state.record_adopted_edit(vec![ChatEntry::user("before")]);

        // When taking it twice.
        let first = state.take_pre_edit();
        let second = state.take_pre_edit();

        // Then the first take has it and the second has nothing.
        assert_eq!(texts(&first.expect("held")), vec!["before"]);
        assert!(second.is_none());
    }

    #[rstest::rstest]
    fn exported_span_starts_at_the_first_in_context_entry() {
        // Given a history whose first entry is excluded from context.
        let mut history = vec![ChatEntry::user("old"), ChatEntry::user("kept")];
        history[0] = history[0]
            .clone()
            .with_context_override(jinn_core_types::ContextOverride::ForcedExclude);

        // When computing the exported span.
        let span = exported_span(&history);

        // Then it starts at the in-context entry and runs to the end.
        assert_eq!(span, TranscriptSpan { start: 1, end: 2 });
    }

    #[rstest::rstest]
    fn splice_replaces_the_span_and_keeps_what_surrounds_it() {
        // Given three entries and a span over the middle one.
        let history = vec![
            ChatEntry::user("a"),
            ChatEntry::user("b"),
            ChatEntry::user("c"),
        ];
        let span = TranscriptSpan { start: 1, end: 2 };

        // When splicing two imported entries over that span.
        let out = splice_over_span(
            &history,
            span,
            vec![ChatEntry::user("x"), ChatEntry::user("y")],
        );

        // Then the outer entries survive and the span is replaced.
        assert_eq!(texts(&out), ["a", "x", "y", "c"]);
    }

    #[rstest::rstest]
    fn splice_with_a_stale_end_is_clamped_to_the_history() {
        // Given a two-entry history and a span that claims four.
        let history = vec![ChatEntry::user("a"), ChatEntry::user("b")];
        let span = TranscriptSpan { start: 0, end: 4 };

        // When splicing one entry over it.
        let out = splice_over_span(&history, span, vec![ChatEntry::user("z")]);

        // Then nothing panics and the result is the imported entry alone.
        assert_eq!(texts(&out), ["z"]);
    }
}
