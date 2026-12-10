//! The session-profile slice's shared vocabulary.
//!
//! A session profile is a saved set of session settings, stored in
//! `jinn.toml` and loaded onto the active session from the profile picker.
//! This crate holds what any slice may name without depending on the
//! picker itself: the picker's state payload, its scope, the name popup's
//! scope, and the slot key the picker's cell lives under.

mod picker_state;
mod scope;

pub use picker_state::{
    ProfileEntry, ProfilePickerState, build_entries, profile_row, profile_search_text,
};
pub use scope::{
    RESULTS_VIEWPORT_FALLBACK, profile_name_scope, profile_picker_scope, profile_picker_slot,
};

#[cfg(test)]
mod tests {
    use super::{profile_name_scope, profile_picker_scope, profile_picker_slot};

    #[rstest::rstest]
    #[test]
    fn the_picker_slot_and_scopes_are_stable() {
        // Given the picker's identity accessors.
        // When reading each twice.
        // Then each is a stable value.
        assert_eq!(profile_picker_slot(), profile_picker_slot());
        assert_eq!(profile_picker_scope(), profile_picker_scope());
        assert_eq!(profile_name_scope(), profile_name_scope());
    }
}
