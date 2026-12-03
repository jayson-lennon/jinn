// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! The decision-model picker's row building and lifecycle operations.
//!
//! Pure functions over the picker's own state, mirroring the reasoning
//! picker's: they read what they need, mutate the picker, and return what
//! the caller needs — they never reach session state themselves.

use jinn_picker::make_items_with_hooks;
use jinn_provider_config::ModelCache;
use jinn_provider_selection_msg::decision::DecisionModelEntry;
use jinn_provider_selection_msg::decision::decision_row;
use jinn_theme::Theme;

/// The display name of a model: its own name, without the provider prefix.
///
/// `openrouter/typesafe/jev-1.14` shows as `typesafe/jev-1.14`, the way
/// OpenRouter itself lists it, and the way the chat picker shows a model.
fn model_name(id: &str, provider: &str) -> String {
    id.strip_prefix(&format!("{provider}/"))
        .unwrap_or(id)
        .to_owned()
}

/// Builds one entry per cached model marked with the decisions output
/// modality, across every provider in the cache, marking the picked id active.
///
/// Rows come from the cache rather than a fixed list because the set of
/// decision models is whatever discovery last saw on OpenRouter.
#[must_use]
pub fn build_decision_entries(
    cache: Option<&ModelCache>,
    active: Option<&str>,
    theme: &Theme,
) -> Vec<DecisionModelEntry> {
    let Some(cache) = cache else {
        return Vec::new();
    };
    let mut entries: Vec<DecisionModelEntry> = cache
        .entries
        .iter()
        .flat_map(|(provider, models)| {
            models.iter().filter_map(move |info| {
                let id = format!("{provider}/{}", info.id);
                info.output_modalities
                    .is_decision_model()
                    .then(|| DecisionModelEntry {
                        name: model_name(&id, provider),
                        description: provider.clone(),
                        is_active: active == Some(id.as_str()),
                        id,
                        theme: theme.clone(),
                    })
            })
        })
        .collect();
    // The cache is a map, so iteration order is whatever the hasher chose;
    // rows sort by id so the list reads the same on every open.
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}

/// Wraps entries for the selection widget, wiring the row renderer and the
/// text the filter matches against.
fn wrap_entries(
    entries: Vec<DecisionModelEntry>,
) -> Vec<jinn_picker::PickerEntry<DecisionModelEntry>> {
    make_items_with_hooks(
        entries,
        jinn_picker::PickerItemHooks::new()
            .row(decision_row)
            .search(|entry: &DecisionModelEntry| format!("{} {}", entry.name, entry.description)),
    )
}

/// Opens the picker: fresh filter and highlight over the decision models the
/// cache knows, marking the picked one active.
pub fn open(
    state: &mut jinn_provider_selection_msg::decision::DecisionPickerState,
    cache: Option<&ModelCache>,
    active: Option<&str>,
    theme: &Theme,
) {
    state.selection.reset();
    state.theme = theme.clone();
    state.active_name = active.map(ToOwned::to_owned);
    state
        .selection
        .set_items(wrap_entries(build_decision_entries(cache, active, theme)));
}

/// Re-seeds the rows from a cache that changed under an open picker.
///
/// Unlike [`open`], the filter text survives — the widget re-filters the
/// new rows against it and clamps the highlight — so a refresh the user
/// triggered with `<c-r>` lands as new rows, not as a reset.
pub fn refresh(
    state: &mut jinn_provider_selection_msg::decision::DecisionPickerState,
    cache: Option<&ModelCache>,
    active: Option<&str>,
    theme: &Theme,
) {
    state.active_name = active.map(ToOwned::to_owned);
    state
        .selection
        .set_items(wrap_entries(build_decision_entries(cache, active, theme)));
}

/// The model id the highlight currently selects, if any.
#[must_use]
pub fn highlighted_model(
    state: &jinn_provider_selection_msg::decision::DecisionPickerState,
) -> Option<String> {
    state
        .selection
        .selected_item()
        .map(|item| item.entry().id.clone())
}

/// The status line: the picked decision model, or `Picked: none`.
#[must_use]
pub fn decision_status(
    state: &jinn_provider_selection_msg::decision::DecisionPickerState,
    theme: &Theme,
) -> ratatui::text::Line<'static> {
    let active = state.active_name.as_deref().unwrap_or("none");
    ratatui::text::Line::from(vec![
        ratatui::text::Span::styled(
            "Picked: ".to_owned(),
            ratatui::style::Style::default().fg(theme.muted_text),
        ),
        ratatui::text::Span::styled(
            active.to_owned(),
            ratatui::style::Style::default().fg(theme.primary_text),
        ),
    ])
}
