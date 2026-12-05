//! The picker's row construction and open.

use jinn_picker::make_items_with_hooks;
use jinn_system_templates_msg::{SystemTemplate, SystemTemplateEntry, SystemTemplatePickerState};
use jinn_theme::Theme;

/// The picker's row hook: the seed/session marker cells, the template name,
/// a cyan `self-edit` tag when the template self-edits, then the
/// description.
pub fn template_row(
    entry: &SystemTemplateEntry,
    ctx: &jinn_picker::RowCtx<'_>,
) -> ratatui::text::Line<'static> {
    use ratatui::style::Style;
    use ratatui::text::Span;

    let theme = &entry.theme;
    let name_style = if ctx.is_selected {
        Style::default()
            .fg(theme.primary_text)
            .bg(theme.picker_selected_bg)
    } else {
        Style::default()
    };
    let muted = if ctx.is_selected {
        Style::default()
            .fg(theme.muted_text)
            .bg(theme.picker_selected_bg)
    } else {
        Style::default().fg(theme.muted_text)
    };
    // The self-edit tag is the streaming cyan — the one color that keys the
    // whole self-edit vocabulary (picker tag, sidebar `[EDIT]`, snapshot
    // icon). On a selected row it keeps its background in step.
    let tag_style = Style::default()
        .fg(theme.streaming)
        .patch(if ctx.is_selected {
            Style::default().bg(theme.picker_selected_bg)
        } else {
            Style::default()
        });
    let (seed_marker, active_marker) =
        jinn_picker::picker_style::picker_markers(entry.is_seed, entry.is_active, theme);

    let mut spans = vec![seed_marker, active_marker];
    spans.push(Span::styled(format!("{}  ", entry.name), name_style));
    if entry.self_edit {
        spans.push(Span::styled("self-edit  ", tag_style));
    }
    spans.push(Span::styled(entry.description.clone(), muted));
    ratatui::text::Line::from(spans)
}

/// Builds the picker's entries from the catalog, marking the seed's and the
/// session's templates.
#[must_use]
pub fn build_entries(
    templates: &[SystemTemplate],
    active: Option<&str>,
    seed: Option<&str>,
    theme: &Theme,
) -> Vec<SystemTemplateEntry> {
    templates
        .iter()
        .map(|t| SystemTemplateEntry {
            name: t.name.clone(),
            description: t.description.clone(),
            self_edit: t.self_edit,
            is_seed: seed == Some(t.name.as_str()),
            is_active: active == Some(t.name.as_str()),
            theme: theme.clone(),
        })
        .collect()
}

/// Wraps entries for the selection widget, with the row hook and the filter.
#[must_use]
pub fn wrap_entries(
    entries: Vec<SystemTemplateEntry>,
) -> Vec<jinn_picker::PickerEntry<SystemTemplateEntry>> {
    make_items_with_hooks(
        entries,
        jinn_picker::PickerItemHooks::new()
            .row(template_row)
            .search(|entry: &SystemTemplateEntry| entry.name.clone()),
    )
}

/// Opens the picker: fresh selection, rows seeded from the catalog, the
/// seed's and the session's templates marked.
pub fn open(
    state: &mut SystemTemplatePickerState,
    templates: &[SystemTemplate],
    active: Option<&str>,
    seed: Option<&str>,
    theme: &Theme,
) {
    state.selection.reset();
    state.theme = theme.clone();
    state.session_name = active.map(ToOwned::to_owned);
    state.seed_name = seed.map(ToOwned::to_owned);
    state
        .selection
        .set_items(wrap_entries(build_entries(templates, active, seed, theme)));
}
