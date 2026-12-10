//! The profile picker's state cell payload and its row type.
//!
//! The picker is owned entirely by the profiles slice: this payload is what
//! its cell holds, so no other crate names a field for it. The rows are
//! rebuilt from `jinn.toml` on every open, after a save, and after a delete;
//! the picker never caches the document between opens.

use jinn_picker::RowCtx;
use jinn_picker::picker_style::{active_marker, selected_style};
use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_selection_widget::highlight_text_with_bg;
use jinn_theme::Theme;
use ratatui::text::{Line, Span};

use crate::scope::RESULTS_VIEWPORT_FALLBACK;

/// A profile entry ready for display in the profile picker.
#[derive(Debug, Clone)]
pub struct ProfileEntry {
    /// The profile's name, which is also its identity in `jinn.toml`.
    pub name: String,
    /// One line naming what the profile carries.
    pub summary: String,
    /// Theme for styling.
    pub theme: Theme,
}

impl ProfileEntry {
    /// Builds one picker entry from a saved profile.
    #[must_use]
    pub fn from_config(entry: &ProfileEntryConfig, theme: &Theme) -> Self {
        Self {
            name: entry.name.clone(),
            summary: profile_summary(entry),
            theme: theme.clone(),
        }
    }
}

/// The one line a picker row shows beside a profile's name.
///
/// It names the model and counts what the profile enables, so a profile is
/// recognizable from its row without being loaded first. An entry with no
/// model key — one a save never writes, but a hand edit can — reads as
/// carrying no model rather than naming a placeholder.
#[must_use]
pub fn profile_summary(entry: &ProfileEntryConfig) -> String {
    let mut parts: Vec<String> = Vec::new();

    match &entry.model {
        Some(model) => parts.push(model.to_string()),
        None => parts.push("no model".to_owned()),
    }
    parts.push(match &entry.persona_name {
        Some(persona) => persona.clone(),
        None => "no persona".to_owned(),
    });

    let enabled = |filter: Option<&jinn_core_types::NameFilter>| match filter {
        Some(filter) => filter.names.len().to_string(),
        None => "all".to_owned(),
    };
    parts.push(format!("tools:{}", enabled(entry.tool_filter.as_ref())));
    parts.push(format!("skills:{}", enabled(entry.skill_filter.as_ref())));
    parts.push(format!("mcp:{}", entry.enabled_mcp_servers.len()));

    parts.join(" · ")
}

/// Renders one profile picker row: the cursor marker, the name, and the
/// summary.
#[must_use]
pub fn profile_row(entry: &ProfileEntry, ctx: &RowCtx<'_>) -> Line<'static> {
    let base_style = selected_style(ctx.is_selected, &entry.theme);
    let mut spans = vec![active_marker(ctx.is_selected, &entry.theme)];

    if ctx.match_ranges.is_empty() {
        spans.push(Span::styled(format!("{}  ", entry.name), base_style));
    } else {
        let mut name = highlight_text_with_bg(
            &entry.name,
            base_style,
            ctx.match_ranges,
            entry.theme.picker_highlight_bg,
        );
        name.push(Span::styled("  ".to_owned(), base_style));
        spans.extend(name);
    }
    spans.push(Span::styled(
        entry.summary.clone(),
        jinn_picker::picker_style::dim_style(ctx.is_selected, &entry.theme),
    ));

    Line::from(spans)
}

/// The row's search text: the name and the summary, so a profile is found
/// by the model it carries as well as by its name.
#[must_use]
pub fn profile_search_text(entry: &ProfileEntry) -> String {
    format!("{} {}", entry.name, entry.summary)
}

/// Wraps profile entries for the selection widget, wiring the row renderer
/// and the text the filter matches against.
///
/// Without these hooks the widget draws an empty label on every row, so
/// they are part of the picker's definition rather than decoration.
#[must_use]
pub fn wrap_entries(entries: Vec<ProfileEntry>) -> Vec<jinn_picker::PickerEntry<ProfileEntry>> {
    jinn_picker::make_items_with_hooks(
        entries,
        jinn_picker::PickerItemHooks::new()
            .row(profile_row)
            .search(profile_search_text),
    )
}

/// Builds the picker's entries from the saved profiles, in document order.
#[must_use]
pub fn build_entries(
    entries: &[ProfileEntryConfig],
    theme: &Theme,
) -> Vec<jinn_picker::PickerEntry<ProfileEntry>> {
    wrap_entries(
        entries
            .iter()
            .map(|entry| ProfileEntry::from_config(entry, theme))
            .collect(),
    )
}

/// The profile picker's complete state: the rows, the filter, the
/// highlight, and the in-progress name input.
#[derive(Debug)]
pub struct ProfilePickerState {
    /// The selection/filter state backing the picker's rows.
    pub selection: jinn_selection_widget::SelectionState<jinn_picker::PickerEntry<ProfileEntry>>,
    /// How many result rows fit on screen, measured by the render pass.
    pub results_viewport: usize,
    /// The theme the rows were built with, so a repaint recolors them
    /// consistently instead of stranding them on a stale palette.
    pub theme: Theme,
    /// The in-progress name (`<c-s>` popup), owned here so the popup
    /// renders from the same cell the picker does.
    pub name_input: jinn_slices::LineInput,
    /// Why the popup is refusing the last save, shown on its status line.
    ///
    /// `None` while nothing is wrong. Cleared when the popup opens and when
    /// the user edits the name, so a refusal does not outlive the text it
    /// was about.
    pub refusal: Option<String>,
}

impl Default for ProfilePickerState {
    fn default() -> Self {
        Self {
            selection: jinn_selection_widget::SelectionState::new(),
            // Matches the other pickers' fallback, so the very first
            // keypress before any render behaves as it does everywhere.
            results_viewport: RESULTS_VIEWPORT_FALLBACK,
            theme: jinn_theme::default_theme(),
            name_input: jinn_slices::LineInput::new(),
            refusal: None,
        }
    }
}

impl ProfilePickerState {
    /// Installs freshly built rows, keeping the filter and the highlight
    /// where they are.
    ///
    /// The highlight is kept on the same *name* when that profile survived
    /// the rebuild: a save or a delete rebuilds the list under the user's
    /// cursor, and the cursor must not jump to the top of the list.
    pub fn reload(&mut self, entries: Vec<jinn_picker::PickerEntry<ProfileEntry>>) {
        let highlighted = self.highlighted_name();
        self.selection.set_items(entries);
        if let Some(name) = highlighted
            && let Some(index) = self
                .selection
                .items()
                .iter()
                .position(|item| item.entry().name == name)
        {
            self.selection.set_selection(index);
        }
    }

    /// Starts a fresh, unfiltered list: rows installed, filter cleared,
    /// highlight on the first row.
    pub fn open(&mut self, entries: Vec<jinn_picker::PickerEntry<ProfileEntry>>) {
        self.selection.reset();
        self.selection.set_items(entries);
        self.refusal = None;
    }

    /// The highlighted profile's name, when a row is highlighted.
    #[must_use]
    pub fn highlighted_name(&self) -> Option<String> {
        self.selection
            .selected_item()
            .map(|item| item.entry().name.clone())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use std::collections::BTreeSet;

    use jinn_core_types::{FilterMode, ModelSelection, NameFilter, ReasoningEffort};
    use jinn_picker::RowCtx;
    use jinn_preferences_config::schemas::ProfileEntryConfig;
    use jinn_theme::default_theme;

    use super::{
        ProfileEntry, ProfilePickerState, build_entries, profile_row, profile_search_text,
        profile_summary,
    };

    fn entry(name: &str) -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: name.to_owned(),
            model: Some(ModelSelection::Single("openrouter/a/dear".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("behavioral".to_owned()),
            ..ProfileEntryConfig::default()
        }
    }

    #[rstest::rstest]
    fn summary_names_the_model_and_the_persona() {
        // Given a profile carrying a model and a persona.
        let entry = entry("review");

        // When building its summary.
        let summary = profile_summary(&entry);

        // Then both are named.
        assert!(summary.contains("openrouter/a/dear"), "got: {summary}");
        assert!(summary.contains("tutor"), "got: {summary}");
    }

    #[rstest::rstest]
    fn summary_counts_an_allow_list_and_reads_no_filter_as_all() {
        // Given a profile enabling two tools by an allow list and carrying no
        // skill filter.
        let entry = ProfileEntryConfig {
            tool_filter: Some(NameFilter {
                mode: FilterMode::Allow,
                names: BTreeSet::from(["bash".to_owned(), "canvas".to_owned()]),
            }),
            ..entry("review")
        };

        // When building its summary.
        let summary = profile_summary(&entry);

        // Then the tools are counted and the skills read as all.
        assert!(summary.contains("tools:2"), "got: {summary}");
        assert!(summary.contains("skills:all"), "got: {summary}");
    }

    #[rstest::rstest]
    fn an_entry_with_no_model_key_reads_as_carrying_none() {
        // Given a hand-written entry with no model key.
        let entry = ProfileEntryConfig::default();

        // When building its summary.
        let summary = profile_summary(&entry);

        // Then it says so, rather than naming a placeholder.
        assert!(summary.starts_with("no model"), "got: {summary}");
    }

    #[rstest::rstest]
    fn row_shows_the_name_and_the_summary() {
        // Given one profile entry.
        let profile = ProfileEntry::from_config(&entry("review"), &default_theme());

        // When rendering its row unselected with no filter matches.
        let line = profile_row(&profile, &RowCtx::flat(false, &Vec::new()));

        // Then the row shows the name and the model.
        let text = line.to_string();
        assert!(text.contains("review"), "got: {text}");
        assert!(text.contains("openrouter/a/dear"), "got: {text}");
    }

    #[rstest::rstest]
    fn search_text_covers_the_name_and_the_summary() {
        // Given one profile entry.
        let profile = ProfileEntry::from_config(&entry("review"), &default_theme());

        // When building its search text.
        let text = profile_search_text(&profile);

        // Then filtering by the model would match.
        assert!(text.contains("dear"), "got: {text}");
    }

    #[rstest::rstest]
    fn reload_keeps_the_highlight_on_the_same_profile() {
        // Given a picker over two profiles with the second highlighted.
        let mut state = ProfilePickerState::default();
        state.open(build_entries(
            &[entry("alpha"), entry("beta")],
            &default_theme(),
        ));
        state.selection.move_down(state.results_viewport);
        assert_eq!(state.highlighted_name().as_deref(), Some("beta"));

        // When the list is rebuilt with a profile inserted ahead of the
        // highlighted one.
        let rebuilt = build_entries(
            &[entry("aaa"), entry("alpha"), entry("beta")],
            &default_theme(),
        );
        state.reload(rebuilt);

        // Then the highlight is still on beta.
        assert_eq!(state.highlighted_name().as_deref(), Some("beta"));
    }

    #[rstest::rstest]
    fn open_clears_the_filter_and_a_stale_refusal() {
        // Given a picker with a typed filter and a refusal on its status line.
        let mut state = ProfilePickerState::default();
        state.open(build_entries(&[entry("alpha")], &default_theme()));
        state.selection.insert_char('z');
        state.refusal = Some("old refusal".to_owned());

        // When the picker is opened fresh.
        state.open(build_entries(&[entry("alpha")], &default_theme()));

        // Then the filter and the refusal are both gone.
        assert_eq!(state.selection.filter(), "");
        assert!(state.refusal.is_none());
    }

    #[rstest::rstest]
    fn an_ignored_optional_field_does_not_change_the_summary_shape() {
        // Given two profiles alike except for reasoning effort and endpoint,
        // which the summary does not show.
        let plain = entry("plain");
        let tuned = ProfileEntryConfig {
            reasoning_effort: Some(ReasoningEffort::High),
            endpoint: Some("anthropic".to_owned()),
            ..entry("tuned")
        };

        // When building both summaries.
        let (a, b) = (profile_summary(&plain), profile_summary(&tuned));

        // Then they differ only by nothing at all — the unshown fields leave
        // no gap or marker.
        assert_eq!(a, b);
    }
}
