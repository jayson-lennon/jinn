//! The picker's overlay rendering.

use jinn_picker::Palette;
use jinn_slices::RenderFacts;
use jinn_system_templates_msg::SystemTemplatePickerState;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

#[must_use]
pub fn picker_overlay_rect(area: &Rect) -> Option<Rect> {
    Some(jinn_selection_widget::compute_popup_rect(*area))
}

#[must_use]
pub fn picker_palette(theme: &jinn_theme::Theme) -> Palette {
    Palette {
        border: ratatui::style::Color::DarkGray,
        filter_text: ratatui::style::Color::White,
        separator: ratatui::style::Color::DarkGray,
        footer: ratatui::style::Color::DarkGray,
        highlight_bg: ratatui::style::Color::DarkGray,
        muted_text: theme.muted_text,
        accent_action: theme.accent_action,
        popup_title: theme.popup_title,
        primary_text: theme.primary_text,
    }
}

#[must_use]
pub fn picker_binds() -> Vec<jinn_picker::BindRow> {
    crate::picker_routes::PICKER_BINDINGS
        .iter()
        .map(|(notation, label)| jinn_picker::BindRow {
            notation,
            label,
            category_hint: "input",
        })
        .collect()
}

#[must_use]
pub fn status_line(state: &SystemTemplatePickerState, theme: &jinn_theme::Theme) -> Line<'static> {
    let gray = Style::default().fg(theme.muted_text);
    Line::from(vec![
        ratatui::text::Span::styled("Session: ", gray),
        ratatui::text::Span::styled(
            state
                .session_name
                .clone()
                .unwrap_or_else(|| "none".to_owned()),
            Style::default().fg(theme.primary_text),
        ),
    ])
}

pub fn render_picker(frame: &mut Frame<'_>, area: Rect, facts: &RenderFacts) {
    let Some(cell) = facts
        .slices
        .reader(&jinn_system_templates_msg::system_template_picker_slot())
    else {
        return;
    };

    let theme = &facts.theme;
    let palette = picker_palette(theme);
    let keybind = jinn_picker::keybind_line(&picker_binds(), jinn_picker::Tail::Standard, &palette);

    // Render under the read guard, then publish the layout after the block
    // ends: the cell's `RwLock` is not reentrant.
    let layout = {
        let guard = cell.read();
        let state: &SystemTemplatePickerState = &guard;
        let footers = vec![status_line(state, theme), Line::from(keybind.0)];

        jinn_selection_widget::SelectionWidget::new(&state.selection)
            .title(Line::from(" System Templates "))
            .title_style(Style::default().fg(theme.popup_title))
            .footers(footers)
            .colors(palette.selection_colors())
            .render(frame, area)
    };

    cell.update(|state: &mut SystemTemplatePickerState| {
        state.results_viewport = layout.inner.height as usize;
    });
}
