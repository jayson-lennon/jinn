//! Reading and writing the saved profiles in `jinn.toml`.
//!
//! Every operation goes through the configuration layer's list path, which
//! patches the document in place: a save or a delete touches only the entry
//! it names, and every sibling, its comments, and the rest of the file are
//! left as they were.
//!
//! One rule runs through all three operations: **a list that cannot be read
//! is not an empty list.** Saving on top of a malformed list would replace
//! the user's profiles with the one being saved; deleting against one could
//! not know what it was removing. A failed read refuses the write.

use jinn_config::ConfigLayer;
use jinn_preferences_config::schemas::ProfileEntryConfig;

/// What went wrong writing a profile, phrased for the name popup's status
/// line.
///
/// One type for both failure points — the read before the write, and the
/// write itself — because the popup has room for one sentence and both mean
/// "your profiles were left exactly as they were".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFailure {
    /// The saved profiles could not be read, so nothing was written.
    Unreadable,
    /// The document could not be written.
    Unwritable,
}

impl WriteFailure {
    /// The sentence the popup shows.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::Unreadable => "Cannot save: jinn.toml's saved profiles could not be read.",
            Self::Unwritable => "Could not save — jinn.toml could not be written.",
        }
    }
}

/// Every saved profile, as `jinn.toml` holds them right now.
///
/// `None` when the list cannot be parsed. The picker opens empty in that
/// case and says so in the session's log, because "no profiles" and
/// "profiles I cannot read" look identical otherwise.
#[must_use]
pub fn read(config: &ConfigLayer) -> Option<Vec<ProfileEntryConfig>> {
    match config.get_list::<ProfileEntryConfig>() {
        Ok(entries) => Some(entries),
        Err(error) => {
            tracing::warn!(err = ?error, "failed to read the saved session profiles");
            None
        }
    }
}

/// The entry the log names when the saved profiles cannot be read.
#[must_use]
pub fn unreadable_message() -> &'static str {
    "Could not read saved profiles from jinn.toml — the [[profile.entry]] list could not be parsed. See the log for the offending entry."
}

/// Saves `entry` under its own name, replacing an existing profile of that
/// name in place.
///
/// Saving over an existing name is an overwrite with no confirmation: the
/// name is the entry's identity, and the user typed it.
///
/// # Errors
///
/// Returns [`WriteFailure::Unreadable`] when the list cannot be read, in
/// which case nothing is written, and [`WriteFailure::Unwritable`] when the
/// document cannot be written.
pub fn save(config: &ConfigLayer, entry: ProfileEntryConfig) -> Result<(), WriteFailure> {
    let mut entries = read(config).ok_or(WriteFailure::Unreadable)?;
    entries.retain(|existing| existing.name != entry.name);
    entries.push(entry);
    write(config, &entries)
}

/// Deletes the profile called `name`.
///
/// # Errors
///
/// Returns [`WriteFailure::Unreadable`] when the list cannot be read, in
/// which case nothing is written, and [`WriteFailure::Unwritable`] when the
/// document cannot be written.
pub fn delete(config: &ConfigLayer, name: &str) -> Result<(), WriteFailure> {
    let mut entries = read(config).ok_or(WriteFailure::Unreadable)?;
    entries.retain(|existing| existing.name != name);
    write(config, &entries)
}

/// The one write, shared by save and delete.
fn write(config: &ConfigLayer, entries: &[ProfileEntryConfig]) -> Result<(), WriteFailure> {
    config
        .put_list::<ProfileEntryConfig>(entries)
        .map_err(|error| {
            tracing::warn!(err = ?error, "failed to write the saved session profiles");
            WriteFailure::Unwritable
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use std::collections::BTreeSet;

    use jinn_config::ConfigLayer;
    use jinn_core_types::{ModelSelection, ReasoningEffort};

    use super::{WriteFailure, delete, read, save};
    use jinn_preferences_config::schemas::ProfileEntryConfig;

    /// An entry carrying the three keys every profile carries.
    fn entry(name: &str) -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: name.to_owned(),
            model: Some(ModelSelection::Single("openrouter/a/dear".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            ..Default::default()
        }
    }

    /// A layer over a document holding three profiles.
    fn three_profiles() -> ConfigLayer {
        jinn_config::testutil::config_layer(
            r#"
[[profile.entry]]
name = "alpha"
model = { single = "openrouter/a/dear" }
persona_name = "coder"
system_template = "behavioral"

[[profile.entry]]
name = "beta"
model = { single = "openrouter/a/dear" }
persona_name = "coder"
system_template = "behavioral"

[[profile.entry]]
name = "gamma"
model = { single = "openrouter/a/dear" }
persona_name = "coder"
system_template = "behavioral"
"#,
        )
    }

    /// The names a layer's profile list holds.
    fn names(layer: &ConfigLayer) -> Vec<String> {
        read(layer)
            .expect("the list parses")
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    }

    #[rstest::rstest]
    fn reading_an_empty_document_yields_no_profiles() {
        // Given a document with no profile list.
        let layer = jinn_config::testutil::config_layer("");

        // When it is read.
        let profiles = read(&layer);

        // Then it reads as no profiles.
        assert_eq!(profiles, Some(Vec::new()));
    }

    #[rstest::rstest]
    fn reading_a_malformed_list_yields_none() {
        // Given a document whose profile entry cannot be parsed.
        let layer = jinn_config::testutil::config_layer("[[profile.entry]]\nname = 7\n");

        // When it is read.
        let profiles = read(&layer);

        // Then the read is refused, rather than reporting an empty list.
        assert_eq!(profiles, None);
    }

    #[rstest::rstest]
    fn saving_adds_the_entry_to_the_list() {
        // Given a document with no profiles.
        let layer = jinn_config::testutil::config_layer("");

        // When an entry is saved.
        save(&layer, entry("review")).expect("saves");

        // Then the list holds it.
        assert_eq!(names(&layer), vec!["review"]);
    }

    #[rstest::rstest]
    fn saving_over_an_existing_name_keeps_the_siblings() {
        // Given a document holding three profiles.
        let layer = three_profiles();

        // When "beta" is saved over.
        let mut replacement = entry("beta");
        replacement.reasoning_effort = Some(ReasoningEffort::High);
        save(&layer, replacement).expect("saves");

        // Then the list holds the same three names, and beta carries the new value.
        assert_eq!(names(&layer), vec!["alpha", "beta", "gamma"]);
        let beta = read(&layer).expect("parses").remove(1);
        assert_eq!(beta.reasoning_effort, Some(ReasoningEffort::High));
    }

    #[rstest::rstest]
    fn deleting_removes_only_the_named_entry() {
        // Given a document holding three profiles.
        let layer = three_profiles();

        // When "beta" is deleted.
        delete(&layer, "beta").expect("deletes");

        // Then the other two remain.
        assert_eq!(names(&layer), vec!["alpha", "gamma"]);
    }

    #[rstest::rstest]
    fn a_save_over_a_malformed_list_is_refused_and_writes_nothing() {
        // Given a document whose profile list cannot be parsed.
        let layer = jinn_config::testutil::config_layer("[[profile.entry]]\nname = 7\n");

        // When an entry is saved.
        let result = save(&layer, entry("review"));

        // Then the save is refused and the document is byte-identical.
        assert_eq!(result, Err(WriteFailure::Unreadable));
        assert_eq!(layer.document_text(), "[[profile.entry]]\nname = 7\n");
    }

    #[rstest::rstest]
    fn a_delete_over_a_malformed_list_is_refused_and_writes_nothing() {
        // Given a document whose profile list cannot be parsed.
        let layer = jinn_config::testutil::config_layer("[[profile.entry]]\nname = 7\n");

        // When an entry is deleted.
        let result = delete(&layer, "review");

        // Then the delete is refused and the document is byte-identical.
        assert_eq!(result, Err(WriteFailure::Unreadable));
        assert_eq!(layer.document_text(), "[[profile.entry]]\nname = 7\n");
    }

    #[rstest::rstest]
    fn a_save_preserves_a_comment_on_a_sibling_entry() {
        // Given a document holding one profile with a comment.
        let layer = jinn_config::testutil::config_layer(
            "# for late nights\n[[profile.entry]]\nname = \"alpha\"\nmodel = { single = \"openrouter/a/dear\" }\npersona_name = \"coder\"\nsystem_template = \"behavioral\"\n",
        );

        // When another profile is saved.
        save(&layer, entry("beta")).expect("saves");

        // Then the comment survives, word for word.
        assert!(
            layer.document_text().contains("# for late nights"),
            "{}",
            layer.document_text()
        );
    }

    #[rstest::rstest]
    fn an_empty_allow_list_round_trips_through_the_document() {
        // Given an entry carrying an allow list that names nothing.
        let layer = jinn_config::testutil::config_layer("");
        let mut empty = entry("none");
        empty.tool_filter = Some(jinn_core_types::NameFilter {
            mode: jinn_core_types::FilterMode::Allow,
            names: BTreeSet::new(),
        });

        // When it is saved and read back.
        save(&layer, empty).expect("saves");
        let read_back = read(&layer).expect("parses");

        // Then the filter is present and empty — not dropped.
        let [entry] = read_back.as_slice() else {
            panic!("one entry was saved, found {}", read_back.len());
        };
        let filter = entry.tool_filter.as_ref().expect("present");
        assert_eq!(filter.names.len(), 0);
    }
}
