//! The profile picker's overlay rendering.
//!
//! A slice-owned picker renders from the slice's own cell. The render context
//! deliberately never sees `AppState` (see `RenderFacts`), so this reads
//! `ProfilePickerState` straight off the registered slot — no kernel borrow.

use jinn_profiles_msg::{ProfilePickerState, profile_picker_slot};
use jinn_slices::RenderFacts;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

/// The popup rect for the profile picker: the shared selection-widget popup.
#[must_use]
pub fn picker_overlay_rect(area: &Rect) -> Option<Rect> {
    Some(jinn_selection_widget::compute_popup_rect(*area))
}

/// The colors the profile picker draws with.
///
/// Mirrors the sibling pickers: the chrome fields are unthemed, the accent
/// fields come from the active theme.
#[must_use]
pub fn palette(theme: &jinn_theme::Theme) -> jinn_picker::Palette {
    jinn_picker::Palette {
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

/// The picker's declared binds, in footer order.
///
/// Sourced from the route rows the slice actually attaches, so the footer
/// can never advertise a key the picker does not bind.
#[must_use]
pub fn binds() -> Vec<jinn_picker::BindRow> {
    crate::picker_routes::PROFILE_PICKER_BINDINGS
        .iter()
        .map(|(notation, label)| jinn_picker::BindRow {
            notation,
            label,
            category_hint: "input",
        })
        .collect()
}

/// Draws the profile picker popup for one frame.
pub fn render_picker(frame: &mut Frame<'_>, area: Rect, facts: &RenderFacts) {
    let Some(cell) = facts
        .slices
        .reader::<ProfilePickerState>(&profile_picker_slot())
    else {
        return;
    };

    let palette = palette(&facts.theme);
    let binds = binds();
    let keybind = jinn_picker::keybind_line(&binds, jinn_picker::Tail::Standard, &palette);

    // Render under the read guard, then publish the layout after the block
    // ends: `TypedCell`'s `parking_lot::RwLock` is not reentrant, and a
    // same-thread write while the read guard is alive deadlocks.
    let layout = {
        let guard = cell.read();
        let state: &ProfilePickerState = &guard;
        let footers = vec![Line::from(keybind.0)];

        jinn_selection_widget::SelectionWidget::new(&state.selection)
            .title(Line::from(" Session profiles "))
            .title_style(Style::default().fg(facts.theme.popup_title))
            .footers(footers)
            .colors(palette.selection_colors())
            .render(frame, area)
    };

    // The widget reports the rects it actually solved; the navigation keys
    // page against that row count.
    cell.update(|state: &mut ProfilePickerState| {
        state.results_viewport = layout.inner.height as usize;
    });
}
