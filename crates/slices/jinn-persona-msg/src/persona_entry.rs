//! Persona picker entry type and rendering.

use std::ops::Range;

use jinn_picker::RowCtx;
use jinn_picker::picker_style::dim_style;
use jinn_selection_widget::highlight_text_with_bg;
use jinn_theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// A persona entry ready for display in the picker.
#[derive(Debug, Clone)]
pub struct PersonaEntry {
    /// Human-readable display name.
    pub name: String,
    /// Short description.
    pub description: String,
    /// Whether this is the currently active persona.
    pub is_active: bool,
    /// Whether this is the seed persona every new session starts from.
    pub is_seed: bool,
    /// Theme for rendering.
    pub theme: Theme,
}

/// Renders a persona picker row.
pub(crate) fn render_persona_row(
    name: &str,
    description: &str,
    is_seed: bool,
    is_active: bool,
    is_selected: bool,
    match_indices: &[Range<usize>],
    theme: &Theme,
) -> Line<'static> {
    // The seed/session marker cells: `★` on the seed persona, `●` on the one
    // this session uses. Two fixed columns, blank when a fact does not hold.
    let (seed_marker, active_marker) =
        jinn_picker::picker_style::picker_markers(is_seed, is_active, theme);

    let name_style = if is_selected {
        Style::default()
            .fg(theme.primary_text)
            .bg(theme.picker_selected_bg)
    } else {
        Style::default()
    };

    let desc_style = dim_style(is_selected, theme);

    let name_spans = if match_indices.is_empty() {
        vec![Span::styled(format!("{name}  "), name_style)]
    } else {
        let mut spans =
            highlight_text_with_bg(name, name_style, match_indices, theme.picker_highlight_bg);
        spans.push(Span::styled("  ".to_owned(), name_style));
        spans
    };

    let mut all_spans = vec![seed_marker, active_marker];
    all_spans.extend(name_spans);
    all_spans.push(Span::styled(description.to_owned(), desc_style));
    Line::from(all_spans)
}

/// Renders one persona picker row through the picker framework's row hook.
///
/// The single renderer both the persona spec and the kernel's entry writer
/// supply, so filtering, selection, and highlight rendering cannot drift.
pub fn persona_row(entry: &PersonaEntry, ctx: &RowCtx<'_>) -> Line<'static> {
    render_persona_row(
        &entry.name,
        &entry.description,
        entry.is_seed,
        entry.is_active,
        ctx.is_selected,
        ctx.match_ranges,
        &entry.theme,
    )
}

impl jinn_selection_widget::TreeItem for PersonaEntry {
    fn id(&self) -> &str {
        &self.name
    }

    fn parent_id(&self) -> Option<&str> {
        None
    }

    fn display_label(&self) -> &str {
        &self.name
    }

    fn render_row(&self, _is_selected: bool) -> ratatui::text::Line<'static> {
        // Rows render through the spec's row hook via PickerEntry; this
        // impl only supplies tree structure (id/parent_id) and filter text.
        ratatui::text::Line::raw(self.display_label().to_owned())
    }

    fn render_row_with_highlight(
        &self,
        _is_selected: bool,
        _match_indices: &[std::ops::Range<usize>],
    ) -> ratatui::text::Line<'static> {
        ratatui::text::Line::raw(self.display_label().to_owned())
    }
}

#[cfg(test)]
mod marker_tests {
    #![allow(clippy::expect_used, reason = "test module")]

    use super::*;

    fn row_text(seed: bool, active: bool) -> String {
        let line = render_persona_row(
            "coder",
            "a",
            seed,
            active,
            false,
            &[],
            &jinn_theme::default_theme(),
        );
        line.spans
            .iter()
            .take(2)
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[rstest::rstest]
    fn a_row_with_both_marks_leads_with_star_then_circle() {
        // Given a row that is both the seed and the session's persona.
        // When rendering it.
        let text = row_text(true, true);

        // Then its first two cells are the seed and session markers.
        assert_eq!(text, "\u{2605} \u{25cf} ");
    }

    #[rstest::rstest]
    fn a_row_with_no_marks_leads_with_two_blank_cells() {
        // Given a row that is neither the seed nor the session's persona.
        // When rendering it.
        let text = row_text(false, false);

        // Then its first two cells are blank, keeping the row's text in column.
        assert_eq!(text, "    ");
    }
}
