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
pub fn open(state: &mut ProfilePickerState, entries: &[ProfileEntryConfig], theme: &Theme) {
    state.theme = theme.clone();
    state.open(build_entries(entries, theme));
}

/// Rebuilds the rows after a save or a delete, keeping the filter and the
/// highlight where they are.
pub fn reload(state: &mut ProfilePickerState, entries: &[ProfileEntryConfig]) {
    let theme = state.theme.clone();
    state.reload(build_entries(entries, &theme));
}

/// Whether the filter box is empty, and `<c-c>` should therefore close.
#[must_use]
pub fn filter_is_empty(state: &ProfilePickerState) -> bool {
    state.selection.filter().is_empty()
}
