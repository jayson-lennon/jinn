//! Comprehensive tests for tree prefix formatting and entry line assembly.
//!
//! Each test verifies one specific tree rendering behavior using BDD style.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::indexing_slicing,
    reason = "test code"
)]

use jiff::Timestamp;
use throbber_widgets_tui::ThrobberState;

use crate::sections::sessions::render::entry_line::{assemble_entry_line, tree_prefix};
use crate::sections::sessions::state::{SessionEntry, SessionEntryKind};
use jinn_core_types::SessionId;
use jinn_kernel::common::app_state::AppState;

use unicode_segmentation::UnicodeSegmentation;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn tree_entry(
    depth: usize,
    ancestor_continuations: Vec<bool>,
    is_last_child: bool,
    is_subagent: bool,
) -> SessionEntry {
    SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Test".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth,
        ancestor_continuations,
        is_last_child,
        is_subagent,
        is_automated: false,
        has_live_term: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        is_in_flight: false,
        has_snapshots: false,
    }
}

/// A root-level entry carrying the given in-flight flag.
fn entry_with_in_flight(is_in_flight: bool) -> SessionEntry {
    SessionEntry {
        is_in_flight,
        ..tree_entry(0, vec![], true, false)
    }
}

fn default_theme() -> jinn_theme::Theme {
    AppState::default_with_scope_focus().frontend.theme
}

fn idle_throbber() -> ThrobberState {
    ThrobberState::default()
}

// ---------------------------------------------------------------------------
// tree_prefix - root entries
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn tree_prefix_is_empty_for_root_entry() {
    // Given a root entry (depth 0).
    let entry = tree_entry(0, vec![], true, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then the prefix is empty.
    assert_eq!(prefix, "");
}

// ---------------------------------------------------------------------------
// tree_prefix - depth 1
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn tree_prefix_last_child_at_depth_1() {
    // Given a last child at depth 1.
    let entry = tree_entry(1, vec![true], true, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then the prefix is └─ (root continuation skipped).
    assert_eq!(prefix, "└─ ");
}

#[rstest::rstest]
fn tree_prefix_not_last_child_at_depth_1() {
    // Given a non-last child at depth 1.
    let entry = tree_entry(1, vec![true], false, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then the prefix is ├─ (root continuation skipped).
    assert_eq!(prefix, "├─ ");
}

// ---------------------------------------------------------------------------
// tree_prefix - depth 2
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn tree_prefix_last_child_with_continuing_ancestor() {
    // Given a last child at depth 2 with a continuing intermediate ancestor.
    let entry = tree_entry(2, vec![true, true], true, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then the prefix is │  └─ (root skipped, intermediate continues).
    assert_eq!(prefix, "│  └─ ");
}

#[rstest::rstest]
fn tree_prefix_last_child_with_non_continuing_ancestor() {
    // Given a last child at depth 2 with a non-continuing intermediate ancestor.
    let entry = tree_entry(2, vec![true, false], true, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then the prefix is    └─ (root skipped, intermediate is space).
    assert_eq!(prefix, "   └─ ");
}

#[rstest::rstest]
fn tree_prefix_not_last_child_with_continuing_ancestor() {
    // Given a non-last child at depth 2 with a continuing intermediate ancestor.
    let entry = tree_entry(2, vec![true, true], false, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then the prefix is │  ├─ (root skipped, intermediate continues).
    assert_eq!(prefix, "│  ├─ ");
}

// ---------------------------------------------------------------------------
// tree_prefix - deep chains
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn tree_prefix_deep_chain_not_last() {
    // Given a non-last child at depth 5 with mixed continuations.
    let entry = tree_entry(5, vec![true, true, false, true, true], false, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then continuation chars are correct: │     │  │  ├─ (root skipped, 4 intermediate segments).
    assert_eq!(prefix, "│     │  │  ├─ ");
}

#[rstest::rstest]
fn tree_prefix_deep_chain_last() {
    // Given a last child at depth 5 with mixed continuations.
    let entry = tree_entry(5, vec![true, true, false, true, true], true, false);

    // When computing tree prefix.
    let prefix = tree_prefix(&entry);

    // Then continuation chars are correct: │     │  │  └─ (root skipped, 4 intermediate segments).
    assert_eq!(prefix, "│     │  │  └─ ");
}

// ---------------------------------------------------------------------------
// assemble_entry_line - tree prefix inclusion
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn assembled_line_includes_tree_prefix_for_non_root() {
    // Given a child entry at depth 1.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Child".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 1,
        ancestor_continuations: vec![true],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the line contains the \u{2514}\u{2500} tree characters.
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        text.contains("\u{2514}\u{2500} "),
        "line should contain \u{2514}\u{2500} , got: {text}"
    );
}

#[rstest::rstest]
fn assembled_line_has_no_tree_prefix_for_root() {
    // Given a root entry.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Root".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the line has 4 spans: indicator, space, arrow, title (no tree prefix span).
    assert_eq!(
        line.spans.len(),
        4,
        "root entry should have 4 spans, got {}",
        line.spans.len()
    );
}

#[rstest::rstest]
fn assembled_line_has_tree_prefix_span_for_child() {
    // Given a child entry at depth 1.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Child".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 1,
        ancestor_continuations: vec![true],
        is_last_child: false,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the line has 5 spans: indicator, space, arrow, tree prefix, title.
    assert_eq!(
        line.spans.len(),
        5,
        "child entry should have 5 spans, got {}",
        line.spans.len()
    );
}

// ---------------------------------------------------------------------------
// assemble_entry_line - title truncation with tree prefix
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn title_is_truncated_more_at_higher_depth() {
    // Given two entries with the same title but different depths.
    let root = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "A very long session title that should be truncated".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let child = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "A very long session title that should be truncated".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 3,
        ancestor_continuations: vec![true, true, true],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();
    let max_len = 20;

    // When assembling entry lines with limited space.
    let root_line = assemble_entry_line(&root, false, max_len, &idle_throbber(), &theme);
    let child_line = assemble_entry_line(&child, false, max_len, &idle_throbber(), &theme);

    // Then the root title span is longer than the child title span.
    // Root has 4 spans: indicator, space, arrow, title.
    // Child has 5 spans: indicator, space, arrow, tree prefix, title.
    let root_title = &root_line.spans[3].content;
    let child_title = &child_line.spans[4].content;
    assert!(
        root_title.len() > child_title.len(),
        "root title ({root_title}) should be longer than child title ({child_title})"
    );
}

// ---------------------------------------------------------------------------
// bot rows render in the bot theme token
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn bot_row_uses_the_bot_theme_token() {
    // Given a bot entry, not selected, not active.
    let theme = default_theme();
    let entry = SessionEntry {
        is_bot: true,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        is_active: false,
        ..tree_entry(0, vec![], true, false)
    };

    // When the entry's title style is computed.
    let style = crate::sections::sessions::render::entry_line::entry_title_style(&entry, &theme);

    // Then the row is tinted with the bot token, not the subagent or
    // error token.
    assert_eq!(style.fg, Some(theme.bot_fg));
}

#[rstest::rstest]
fn non_bot_row_does_not_use_the_bot_theme_token() {
    // Given a plain user session entry, not selected, not active.
    let theme = default_theme();
    let entry = SessionEntry {
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        is_active: false,
        ..tree_entry(0, vec![], true, false)
    };

    // When the entry's title style is computed.
    let style = crate::sections::sessions::render::entry_line::entry_title_style(&entry, &theme);

    // Then the row keeps the muted base, and the bot token is nowhere.
    assert_eq!(style.fg, Some(theme.muted_text));
    assert_ne!(style.fg, Some(theme.bot_fg));
}

// ---------------------------------------------------------------------------
// automated rows: their own color, the ordinary symbol
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn automated_row_uses_the_automated_theme_token() {
    // Given an automated entry, not selected, not active.
    let theme = default_theme();
    let entry = SessionEntry {
        is_automated: true,
        is_active: false,
        ..tree_entry(0, vec![], true, false)
    };

    // When the entry's title style is computed.
    let style = crate::sections::sessions::render::entry_line::entry_title_style(&entry, &theme);

    // Then the row is tinted with the automated token, and neither the
    // subagent's nor the bot's.
    assert_eq!(style.fg, Some(theme.automated_fg));
    assert_ne!(style.fg, Some(theme.subagent_fg));
    assert_ne!(style.fg, Some(theme.bot_fg));
}

#[rstest::rstest]
fn an_automated_session_is_listed_as_its_own_kind_not_a_subagent() {
    // Given a session whose origin is `Automated`, loaded and listed the
    // way the sidebar lists every session.
    let mut state = jinn_kernel::AppState::default_with_scope_focus();
    state
        .active_session_mut()
        .set_origin(jinn_session_msg::SessionOrigin::Automated);

    // When collecting the visible sessions.
    let entries = crate::sections::sessions::state::sorted_open_sessions(&state);
    let active_id = state.session.active_session_id().clone();

    // Then its row carries the automated flag and not the subagent's — the
    // two are independent, so the row takes the ordinary symbol.
    let entry = entries
        .iter()
        .find(|e| e.id == active_id)
        .expect("the active session is listed");
    assert!(entry.is_automated, "automated origin must set is_automated");
    assert!(!entry.is_subagent, "automated is not the subagent kind");
}

// ---------------------------------------------------------------------------
// assemble_entry_line - active arrow at depth > 0
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn active_arrow_shows_at_depth_greater_than_zero() {
    // Given an active child entry at depth 2.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Deep Child".to_owned(),
        is_active: true,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 2,
        ancestor_continuations: vec![true, true],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the arrow span contains ▸.
    let arrow_span = &line.spans[2];
    assert!(
        arrow_span.content.contains('▸'),
        "arrow should contain ▸, got: {}",
        arrow_span.content
    );
}

// ---------------------------------------------------------------------------
// assemble_entry_line - tree prefix color
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn tree_prefix_uses_muted_text_color() {
    // Given a child entry at depth 1.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Child".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 1,
        ancestor_continuations: vec![true],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the tree prefix span (index 3) uses muted_text color.
    let tree_span = &line.spans[3];
    assert_eq!(
        tree_span.style.fg,
        Some(theme.muted_text),
        "tree prefix should use muted_text color"
    );
}

// ---------------------------------------------------------------------------

#[rstest::rstest]
#[test]
fn non_judge_child_at_depth_1_uses_grapheme_count_for_tree() {
    // Given a non-judge child at depth 1 with a long title.
    // Tree prefix "├─ " = 3 graphemes (but 7 bytes).
    let mut entry = tree_entry(1, vec![true], false, false);
    entry.title = "ABCDEFGHIJ".to_owned();
    let theme = default_theme();
    // max_title_len = 7 → budget = 7 - 3 (tree prefix graphemes) = 4 graphemes for title.
    // Title "ABCDEFGHIJ" truncated to 3 + "…" = 4 graphemes.
    let max_title_len = 7;

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, max_title_len, &idle_throbber(), &theme);

    // Then the title span has exactly 4 graphemes.
    let title_span = &line.spans[4].content;
    let grapheme_count = title_span.graphemes(true).count();
    assert_eq!(
        grapheme_count, 4,
        "title span should have 4 graphemes, got {grapheme_count}: {title_span}"
    );
    assert!(
        title_span.ends_with('…'),
        "truncated title should end with ellipsis, got: {title_span}"
    );
}

// ---------------------------------------------------------------------------
// assemble_entry_line - subagent symbol
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn sidebar_marks_child_with_symbol() {
    // Given a subagent session entry.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Explore".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: Some(SessionId::new()),
        depth: 1,
        ancestor_continuations: vec![true],
        is_last_child: true,
        is_subagent: true,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the line ends with the subagent symbol span.
    let last_span = line.spans.last().expect("spans");
    assert_eq!(
        last_span.content.as_ref(),
        "Explore",
        "the symbol precedes the title, so the title is last"
    );
    // And the title span just before it is the diamond symbol in the
    // subagent color.
    let symbol_span = &line.spans[line.spans.len() - 2];
    assert_eq!(
        symbol_span.content.as_ref(),
        "⋄ ",
        "subagent line must carry the diamond symbol before its title"
    );
    assert_eq!(
        symbol_span.style.fg,
        Some(theme.subagent_fg),
        "symbol should use subagent_fg color"
    );
}

#[rstest::rstest]
fn snapshot_symbol_uses_the_streaming_color() {
    // Given a root session that carries snapshots.
    let entry = SessionEntry {
        has_snapshots: true,
        ..tree_entry(0, vec![], true, false)
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the snapshot symbol span precedes the title in the streaming color.
    let symbol_span = &line.spans[line.spans.len() - 2];
    assert_eq!(symbol_span.content.as_ref(), "\u{2610} ");
    assert_eq!(
        symbol_span.style.fg,
        Some(theme.streaming),
        "the snapshot symbol is the self-edit cyan"
    );
}

#[rstest::rstest]
fn sidebar_omits_symbol_for_regular_session() {
    // Given a regular (non-subagent) session entry.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Root".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then no span carries the subagent symbol.
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        !text.contains('⋄'),
        "regular session must not show the symbol, got: {text}"
    );
}

#[rstest::rstest]
fn sidebar_shows_live_term_symbol_for_session_with_terminal() {
    // Given a session entry with a live interactive_term terminal.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Term".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: true,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then a span carries the live-term symbol in the success color.
    let term_span = line
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "◼ ")
        .expect("live-term line must carry the ◼ symbol");
    assert_eq!(term_span.style.fg, Some(theme.success));
}

#[rstest::rstest]
fn sidebar_omits_live_term_symbol_for_session_without_terminal() {
    // Given a session entry with no live terminal.
    let entry = SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "Plain".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent: false,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then no span carries the live-term symbol.
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        !text.contains('◼'),
        "session without a terminal must not show the symbol, got: {text}"
    );
}

#[rstest::rstest]
fn sidebar_live_term_symbol_consumes_truncation_budget() {
    // Given two entries with a long title and a live term each, narrow budget.
    let make = |is_subagent: bool| SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "A very long session title that will be truncated".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent,
        is_automated: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        has_live_term: true,
        is_in_flight: false,
        has_snapshots: false,
    };
    let plain = make(false);
    let sub = make(true);
    let theme = default_theme();
    let max_len = 12;

    // When assembling both lines.
    let plain_line = assemble_entry_line(&plain, false, max_len, &idle_throbber(), &theme);
    let sub_line = assemble_entry_line(&sub, false, max_len, &idle_throbber(), &theme);

    // Then the subagent line's title is exactly one symbol-width shorter
    // than the plain line's (it carries the extra ⋄ symbol).
    let plain_title_len: usize = plain_line
        .spans
        .last()
        .map_or(0, |s| s.content.as_ref().graphemes(true).count());
    let sub_title_len: usize = sub_line
        .spans
        .last()
        .map_or(0, |s| s.content.as_ref().graphemes(true).count());
    let symbol_len = "⋄ ".graphemes(true).count();
    assert_eq!(
        sub_title_len,
        plain_title_len - symbol_len,
        "each extra symbol eats its width from the title budget"
    );
    // And both lines show the term symbol.
    for (name, line) in [("plain", &plain_line), ("sub", &sub_line)] {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains('◼'), "{name} line must show the term symbol");
    }
}

#[rstest::rstest]
fn sidebar_symbol_consumes_truncation_budget() {
    // Given two subagent entries with a long title, one narrow viewport.
    let make = |is_subagent: bool| SessionEntry {
        kind: SessionEntryKind::Session,
        id: SessionId::new(),
        title: "A very long session title that will be truncated".to_owned(),
        is_active: false,
        created_at: Timestamp::now(),
        is_idle: true,
        last_entry_is_error: false,
        parent_id: None,
        depth: 0,
        ancestor_continuations: vec![],
        is_last_child: true,
        is_subagent,
        is_automated: false,
        has_live_term: false,
        is_bot: false,
        is_bot_prepping: false,
        bot_fires_on_parent_completion: false,
        is_in_flight: false,
        has_snapshots: false,
    };
    let plain = make(false);
    let subagent = make(true);
    let theme = default_theme();
    let max_len = 12;

    // When assembling both entry lines.
    let plain_line = assemble_entry_line(&plain, false, max_len, &idle_throbber(), &theme);
    let sub_line = assemble_entry_line(&subagent, false, max_len, &idle_throbber(), &theme);

    // Then the subagent's title span is shorter: the symbol consumed part of
    // the same budget (no overflow past max_len). The title is always the
    // last span for both lines.
    let plain_title = plain_line.spans.last().expect("spans").content.clone();
    let sub_title = sub_line.spans.last().expect("spans").content.clone();
    let plain_title = plain_title.graphemes(true).count();
    let sub_title = sub_title.graphemes(true).count();
    let symbol_len = "⋄ ".graphemes(true).count();
    assert!(
        sub_title + symbol_len <= max_len,
        "title ({sub_title}) + symbol ({symbol_len}) must fit the budget {max_len}"
    );
    assert_eq!(
        sub_title,
        plain_title - symbol_len,
        "the symbol must reduce the title budget by its own width"
    );
}

// ---------------------------------------------------------------------------
// in-flight tint
// ---------------------------------------------------------------------------

#[rstest::rstest]
fn in_flight_row_uses_theme_background() {
    // Given a session with a disposal in flight.
    let entry = entry_with_in_flight(true);
    let theme = default_theme();

    // When assembling its line.
    let line = assemble_entry_line(&entry, false, 40, &idle_throbber(), &theme);

    // Then the title span carries the theme's in-flight background.
    let title = line.spans.last().expect("spans");
    assert_eq!(title.style.bg, Some(theme.in_flight_bg));
}

#[rstest::rstest]
fn in_flight_row_uses_theme_foreground() {
    // Given a session with a disposal in flight.
    let entry = entry_with_in_flight(true);
    let theme = default_theme();

    // When assembling its line.
    let line = assemble_entry_line(&entry, false, 40, &idle_throbber(), &theme);

    // Then the title span carries the theme's in-flight foreground.
    let title = line.spans.last().expect("spans");
    assert_eq!(title.style.fg, Some(theme.in_flight_fg));
}

#[rstest::rstest]
fn idle_row_is_not_tinted() {
    // Given a session with no disposal in flight.
    let entry = entry_with_in_flight(false);
    let theme = default_theme();

    // When assembling its line.
    let line = assemble_entry_line(&entry, false, 40, &idle_throbber(), &theme);

    // Then no span carries the in-flight background.
    let tinted = line
        .spans
        .iter()
        .any(|span| span.style.bg == Some(theme.in_flight_bg));
    assert!(!tinted, "an untinted row must not wear the in-flight wash");
}

#[rstest::rstest]
fn selected_and_in_flight_row_takes_the_selection_band() {
    // Given a session that is both cursor-selected and in flight.
    let entry = entry_with_in_flight(true);
    let theme = default_theme();
    let band = crate::sections::session_row_style::selected_row_style(&theme);

    // When assembling its line.
    let line = assemble_entry_line(&entry, true, 40, &idle_throbber(), &theme);

    // Then the line carries the band: selection overrides the wash, and no
    // span keeps the tint's background for itself.
    assert_eq!(line.style, band, "the band is line-level");
    let tinted = line
        .spans
        .iter()
        .any(|span| span.style.bg == Some(theme.in_flight_bg));
    assert!(!tinted, "selection overrides the in-flight wash");
}

#[rstest::rstest]
fn error_and_in_flight_row_is_tinted() {
    // Given a session whose last entry errored and which is in flight.
    let entry = SessionEntry {
        last_entry_is_error: true,
        ..entry_with_in_flight(true)
    };
    let theme = default_theme();

    // When assembling its line.
    let line = assemble_entry_line(&entry, false, 40, &idle_throbber(), &theme);

    // Then the wash still wins over the error foreground.
    let title = line.spans.last().expect("spans");
    assert_eq!(title.style.bg, Some(theme.in_flight_bg));
    assert_eq!(title.style.fg, Some(theme.in_flight_fg));
}

#[rstest::rstest]
fn in_flight_tint_covers_every_span() {
    // Given an in-flight session with a tree prefix.
    let entry = SessionEntry {
        depth: 1,
        ancestor_continuations: vec![true, true],
        is_last_child: true,
        has_live_term: true,
        is_subagent: true,
        is_automated: false,
        ..entry_with_in_flight(true)
    };
    let theme = default_theme();

    // When assembling its line.
    let line = assemble_entry_line(&entry, false, 40, &idle_throbber(), &theme);

    // Then every span carries the wash, so it spans the full row width.
    let untinted = line
        .spans
        .iter()
        .filter(|span| span.style.bg != Some(theme.in_flight_bg))
        .count();
    assert_eq!(untinted, 0, "the wash must cover the whole row");
}

#[rstest::rstest]
fn selected_in_flight_row_uses_selection_background() {
    // Given a session that is both cursor-selected and in flight.
    let entry = entry_with_in_flight(true);
    let theme = default_theme();

    // When assembling its line as the cursor row.
    let line = assemble_entry_line(&entry, true, 40, &idle_throbber(), &theme);

    // Then every span shows the cursor's selection background.
    let unselected = line
        .spans
        .iter()
        .filter(|span| span.style.bg != Some(theme.selection_fg))
        .count();
    assert_eq!(
        unselected, 0,
        "the cursor row must stay visibly selected while archiving"
    );
}

#[rstest::rstest]
fn selected_in_flight_row_differs_from_unselected_in_flight_row() {
    // Given a session that is in flight.
    let entry = entry_with_in_flight(true);
    let theme = default_theme();

    // When assembling its line with and without the cursor.
    let selected = assemble_entry_line(&entry, true, 40, &idle_throbber(), &theme);
    let unselected = assemble_entry_line(&entry, false, 40, &idle_throbber(), &theme);

    // Then the two rows are told apart by their background.
    let selected_bg = selected.spans.last().expect("spans").style.bg;
    let unselected_bg = unselected.spans.last().expect("spans").style.bg;
    assert_eq!(selected_bg, Some(theme.selection_fg));
    assert_eq!(unselected_bg, Some(theme.in_flight_bg));
    assert_ne!(
        selected_bg, unselected_bg,
        "the cursor must be distinguishable from the tint alone"
    );
}

#[rstest::rstest]
fn selected_in_flight_row_keeps_the_spinner_visible() {
    // Given a session that is both cursor-selected and in flight.
    let entry = entry_with_in_flight(true);
    let theme = default_theme();

    // When assembling its line as the cursor row.
    let line = assemble_entry_line(&entry, true, 40, &idle_throbber(), &theme);

    // Then the first span is still a spinner block, not a blank.
    let indicator = &line.spans[0];
    assert_ne!(indicator.content, " ");
    assert!(
        throbber_widgets_tui::symbols::throbber::HORIZONTAL_BLOCK
            .symbols
            .contains(&indicator.content.as_ref())
    );
}

#[rstest::rstest]
fn selected_in_flight_row_text_contrasts_with_its_background() {
    // Given a light theme whose selection background is lighter than the tint's text.
    let mut theme = default_theme();
    theme.selection_fg = ratatui::style::Color::Rgb(216, 222, 233);
    theme.in_flight_bg = ratatui::style::Color::Rgb(76, 86, 106);
    theme.in_flight_fg = ratatui::style::Color::Rgb(236, 239, 244);
    let entry = entry_with_in_flight(true);

    // When assembling its line as the cursor row.
    let line = assemble_entry_line(&entry, true, 40, &idle_throbber(), &theme);

    // Then the foreground is adjusted so the text does not vanish.
    let title = line.spans.last().expect("spans");
    assert_ne!(
        title.style.fg,
        Some(theme.in_flight_fg),
        "light text on a light selection background would be invisible"
    );
}

/// A seed-mode bot row carries the pause marker beside its title.
#[rstest::rstest]
#[test]
fn a_seed_mode_bot_row_shows_the_pause_marker() {
    // Given a bot in seed mode.
    let mut entry = tree_entry(0, vec![], true, false);
    entry.is_bot = true;
    entry.is_bot_prepping = true;

    // When the row is rendered.
    let line = crate::sections::sessions::render::entry_line::assemble_entry_line(
        &entry,
        false,
        40,
        &idle_throbber(),
        &default_theme(),
    );
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();

    // Then the marker appears beside the title.
    assert!(
        text.contains('\u{23F8}'),
        "a seed bot must be marked: {text:?}"
    );
}

/// A reset-mode bot is not marked — it still dispatches.
#[rstest::rstest]
#[test]
fn a_dispatching_bot_row_has_no_pause_marker() {
    // Given a bot that is not in seed mode.
    let mut entry = tree_entry(0, vec![], true, false);
    entry.is_bot = true;
    entry.is_bot_prepping = false;

    // When the row is rendered.
    let line = crate::sections::sessions::render::entry_line::assemble_entry_line(
        &entry,
        false,
        40,
        &idle_throbber(),
        &default_theme(),
    );
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();

    // Then no pause marker is drawn.
    assert!(
        !text.contains('\u{23F8}'),
        "a dispatching bot must not be marked: {text:?}"
    );
}

/// The marker is outside the title, so a rename can never replace it.
#[rstest::rstest]
#[test]
fn the_pause_marker_sits_outside_the_title() {
    // Given a seed-mode bot whose title does not contain the glyph.
    let mut entry = tree_entry(0, vec![], true, false);
    entry.is_bot = true;
    entry.is_bot_prepping = true;
    entry.title = "reviewer".to_owned();

    // When the row is rendered.
    let line = crate::sections::sessions::render::entry_line::assemble_entry_line(
        &entry,
        false,
        40,
        &idle_throbber(),
        &default_theme(),
    );

    // Then the title span itself is the name alone, with the marker in a
    // span of its own — the property a rename replaces.
    let title_span = line
        .spans
        .iter()
        .find(|span| span.content.as_ref() == "reviewer");
    assert!(
        title_span.is_some(),
        "the title must remain its own span: {:?}",
        line.spans
    );
}

// assemble_entry_line - the transcript-snapshot marker
// ---------------------------------------------------------------------------

/// A root entry that has or has not taken transcript snapshots.
fn entry_with_snapshots(has_snapshots: bool) -> SessionEntry {
    SessionEntry {
        has_snapshots,
        ..tree_entry(0, vec![], true, false)
    }
}

#[rstest::rstest]
fn a_session_with_snapshots_renders_the_marker_before_its_title() {
    // Given a root entry whose session has taken a snapshot.
    let entry = entry_with_snapshots(true);
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then the span just before the title is the marker.
    let marker = &line.spans[line.spans.len() - 2];
    assert_eq!(marker.content, "\u{2610} ");
}

#[rstest::rstest]
fn a_session_without_snapshots_renders_no_marker() {
    // Given a root entry whose session has taken no snapshot.
    let entry = entry_with_snapshots(false);
    let theme = default_theme();

    // When assembling the entry line.
    let line = assemble_entry_line(&entry, false, 30, &idle_throbber(), &theme);

    // Then no span carries the marker: the row is indicator, gap, arrow, title.
    assert!(
        line.spans
            .iter()
            .all(|span| !span.content.contains('\u{2610}')),
        "{:?}",
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>()
    );
    assert_eq!(line.spans.len(), 4);
}

#[rstest::rstest]
fn the_marker_is_paid_for_out_of_the_title_budget() {
    // Given one title that exactly fills the budget with no marker.
    let title = "x".repeat(30);
    let plain = SessionEntry {
        title: title.clone(),
        ..entry_with_snapshots(false)
    };
    let marked = SessionEntry {
        title,
        ..entry_with_snapshots(true)
    };
    let theme = default_theme();

    // When both rows are assembled at the same width.
    let plain = assemble_entry_line(&plain, false, 30, &idle_throbber(), &theme);
    let marked = assemble_entry_line(&marked, false, 30, &idle_throbber(), &theme);
    let plain_title = plain.spans.last().expect("a title span").content.clone();
    let marked_title = &marked.spans[marked.spans.len() - 1];
    let before_title = &marked.spans[marked.spans.len() - 2];

    // Then the marker takes two cells the title otherwise had.
    // Counted in graphemes, the unit the budget is denominated in.
    assert_eq!(plain_title.graphemes(true).count(), 30);
    assert_eq!(before_title.content, "\u{2610} ");
    assert_eq!(marked_title.content.graphemes(true).count(), 28);
}
