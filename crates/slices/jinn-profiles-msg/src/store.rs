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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFailure {
    /// The saved profiles could not be read when the picker opened, so the
    /// other profiles are unknown and nothing was written.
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

/// The log entry's text when the saved profiles cannot be read.
#[must_use]
pub fn unreadable_message() -> &'static str {
    "Could not read saved profiles from jinn.toml — the [[profile.entry]] list could not be parsed. See the log for the offending entry."
}

/// Saves `entry` and carries every other profile through unchanged.
///
/// `carried` is the list the picker already loaded, which the picker has
/// brought up to date with `entry` added or replacing its namesake. Nothing
/// is read here: a profile save takes the session's settings from memory
/// and writes them beside the profiles it already knows about.
///
/// # Errors
///
/// Returns [`WriteFailure::Unwritable`] when the document cannot be written.
pub fn save(config: &ConfigLayer, carried: &[ProfileEntryConfig]) -> Result<(), WriteFailure> {
    write(config, carried)
}

/// Deletes the profile called `name`, carrying every other profile through.
///
/// As with [`save`], `carried` is the picker's list, already without the
/// deleted profile.
///
/// # Errors
///
/// Returns [`WriteFailure::Unwritable`] when the document cannot be written.
pub fn delete(config: &ConfigLayer, carried: &[ProfileEntryConfig]) -> Result<(), WriteFailure> {
    write(config, carried)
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

    use jinn_core_types::ReasoningEffort;

    use super::{WriteFailure, delete, read, save};
    use jinn_preferences_config::schemas::ProfileEntryConfig;

    /// An entry carrying the keys every profile carries.
    fn entry(name: &str) -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: name.to_owned(),
            model: Some(jinn_core_types::ModelSelection::Single(
                "openrouter/a/dear".to_owned(),
            )),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("freehand".to_owned()),
            ..Default::default()
        }
    }

    /// A layer over a document holding three profiles.
    fn three_profiles() -> jinn_config::ConfigLayer {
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
    fn names(layer: &jinn_config::ConfigLayer) -> Vec<String> {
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
    fn writing_a_new_profile_adds_it_to_the_list() {
        // Given a document with no profiles.
        let layer = jinn_config::testutil::config_layer("");

        // When a list of one profile is written.
        save(&layer, &[entry("review")]).expect("saves");

        // Then the list holds it.
        assert_eq!(names(&layer), vec!["review"]);
    }

    #[rstest::rstest]
    fn writing_keeps_every_profile_in_the_list_it_is_given() {
        // Given a document holding no profiles.
        let layer = jinn_config::testutil::config_layer("");

        // When a list of three profiles is written.
        save(&layer, &[entry("alpha"), entry("beta"), entry("gamma")]).expect("saves");

        // Then all three are in the document.
        assert_eq!(names(&layer), vec!["alpha", "beta", "gamma"]);
    }

    #[rstest::rstest]
    fn deleting_removes_only_the_named_profile() {
        // Given a document holding three profiles, and the list minus "beta".
        let layer = three_profiles();

        // When that list is written.
        delete(&layer, &[entry("alpha"), entry("gamma")]).expect("deletes");

        // Then the other two remain.
        assert_eq!(names(&layer), vec!["alpha", "gamma"]);
    }

    #[rstest::rstest]
    fn a_write_preserves_a_comment_on_a_sibling_entry() {
        // Given a document holding one profile with a comment.
        let layer = jinn_config::testutil::config_layer(
            "# for late nights\n[[profile.entry]]\nname = \"alpha\"\nmodel = { single = \"openrouter/a/dear\" }\npersona_name = \"coder\"\nsystem_template = \"behavioral\"\n",
        );

        // When another profile is written beside it.
        save(&layer, &[entry("alpha"), entry("beta")]).expect("saves");

        // Then the comment survives, word for word.
        let text = layer.document_text();
        assert!(text.contains("# for late nights"), "{text}");
    }

    #[rstest::rstest]
    fn an_empty_allow_list_is_written_rather_than_dropped() {
        // Given a profile whose tool filter permits nothing.
        let mut none = entry("none");
        none.tool_filter = Some(jinn_core_types::NameFilter {
            mode: jinn_core_types::FilterMode::Allow,
            names: std::collections::BTreeSet::new(),
        });

        // When it is written and read back.
        let layer = jinn_config::testutil::config_layer("");
        save(&layer, std::slice::from_ref(&none)).expect("saves");
        let read_back = read(&layer).expect("parses");

        // Then the filter is present and empty: not dropped.
        let [saved] = read_back.as_slice() else {
            panic!("one entry was saved, found {}", read_back.len());
        };
        let filter = saved.tool_filter.as_ref().expect("present");
        assert_eq!(filter.names.len(), 0);
    }

    #[rstest::rstest]
    fn an_empty_mcp_list_is_written_rather_than_dropped() {
        // Given a profile that enables no MCP server.
        let none = entry("none");

        // When it is written and read back.
        let layer = jinn_config::testutil::config_layer("");
        save(&layer, std::slice::from_ref(&none)).expect("saves");
        let read_back = read(&layer).expect("parses");

        // Then the document carries an empty list, and reading it back
        // distinguishes nothing: an empty set, present.
        assert!(layer.document_text().contains("enabled_mcp_servers = []"));
        let [saved] = read_back.as_slice() else {
            panic!("one entry was saved, found {}", read_back.len());
        };
        assert_eq!(saved.enabled_mcp_servers.len(), 0);
    }

    #[rstest::rstest]
    fn every_carried_value_survives_the_write() {
        // Given a profile carrying every key.
        let mut full = entry("full");
        full.reasoning_effort = Some(ReasoningEffort::High);
        full.endpoint = Some("anthropic".to_owned());

        // When it is written and read back.
        let layer = jinn_config::testutil::config_layer("");
        save(&layer, std::slice::from_ref(&full)).expect("saves");
        let read_back = read(&layer).expect("parses");

        // Then the read returns the same values.
        assert_eq!(read_back, vec![full]);
    }

    #[rstest::rstest]
    fn the_write_failure_names_an_unwritable_document() {
        // Given the one failure a write can report.
        let failure = WriteFailure::Unwritable;

        // When its sentence is read.
        let message = failure.message();

        // Then it says the file could not be written.
        assert!(message.contains("could not be written"), "{message}");
    }
}
