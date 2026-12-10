//! The profile picker's row building and list operations.
//!
//! Pure functions over the picker's own state and the saved profiles. They
//! never reach session state or the document, which is what keeps the
//! picker's behavior testable without a route table.

use jinn_preferences_config::schemas::ProfileEntryConfig;
use jinn_profiles_msg::{ProfilePickerState, build_entries};
use jinn_theme::Theme;

/// Installs the saved profiles as the picker's rows on a fresh open: filter
/// cleared, highlight on the first row, any stale refusal gone.
///
/// `None` is a list that could not be read: the picker opens with no rows
/// and remembers that, so a save or a delete is refused rather than
/// overwriting profiles it cannot see.
pub fn open(state: &mut ProfilePickerState, entries: Option<&[ProfileEntryConfig]>, theme: &Theme) {
    state.theme = theme.clone();
    match entries {
        Some(entries) => {
            let rows = build_entries(entries, theme);
            state.open(rows, Some(entries.to_vec()));
        }
        None => {
            let rows = build_entries(&[], theme);
            state.open(rows, None);
        }
    }
}

/// Installs `entries` as the picker's rows and its loaded list, keeping the
/// filter and the highlight where they are.
///
/// Called after a save or a delete with the list that was just written, so
/// the picker shows the change without reading the document again.
pub fn reload(state: &mut ProfilePickerState, entries: Vec<ProfileEntryConfig>) {
    let theme = state.theme.clone();
    let rows = build_entries(&entries, &theme);
    state.reload(rows, entries);
}

/// Whether the filter box is empty, and `<c-c>` should therefore close.
#[must_use]
pub fn filter_is_empty(state: &ProfilePickerState) -> bool {
    state.selection.filter().is_empty()
}
