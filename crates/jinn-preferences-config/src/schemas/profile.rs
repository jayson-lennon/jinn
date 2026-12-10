//! The `[[profile.entry]]` list — saved session profiles, loadable by name.
//!
//! A profile is a snapshot of one session's run configuration taken when
//! the user saves it from the profile picker: the model, persona, and
//! system template it runs under, which tools, skills, and MCP servers it
//! has enabled, and the endpoint route and reasoning effort it carries.
//! Loading a profile onto a session reproduces the configuration, so a
//! session set up by hand once is set up by one key thereafter.
//!
//! The entry stores the *session-state* types (`ModelSelection`,
//! `NameFilter`, `ReasoningEffort`) via serde rather than TOML-native
//! stand-ins, so loading means "deserialize" and never "translate field by
//! field" — a divergence between the entry shape and the session shape
//! cannot compile.

use std::collections::BTreeSet;

use jinn_core_types::{ModelSelection, NameFilter, ReasoningEffort};
use serde::{Deserialize, Serialize};

impl jinn_config::ConfigList for ProfileEntryConfig {
    const KEY: &'static str = "profile.entry";
    const ENTRY_KEY: &'static str = "name";
    const ENTRY_FIELDS: &'static [&'static str] = &[
        "name",
        "model",
        "persona_name",
        "system_template",
        "tool_filter",
        "skill_filter",
        "enabled_mcp_servers",
        "endpoint",
        "reasoning_effort",
    ];
}

/// One saved session profile, defined in `jinn.toml` under `[[profile.entry]]`.
///
/// # Behavior: Snapshot Read.
///
/// The file is read when the profile picker opens (and again when a profile
/// is loaded), so a hand edit shows at the next picker open; a running
/// session is not reconfigured until a profile is loaded onto it.
///
/// The `name` field is the array key the patcher matches entries by, so
/// saving over an existing name replaces that entry in place — comments on
/// its siblings survive.
///
/// Six keys are always written by a save — `model`, `persona_name`,
/// `system_template`, `tool_filter`, `skill_filter`, and
/// `enabled_mcp_servers` — because a session always has them: the last three
/// as exact lists of what it had enabled, including empty ones. A profile
/// that omitted one would load with whatever the loading session already
/// had. The remaining keys mean "not carried" when absent, and a load
/// leaves the session's own value in place for them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileEntryConfig {
    /// The entry's identity, and the name the picker lists.
    pub name: String,
    /// The model selection the session ran under: a single model or an alloy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    /// The persona name the session ran under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona_name: Option<String>,
    /// The system template the session's prompt rendered from, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_template: Option<String>,
    /// Which tools the session had enabled.
    ///
    /// Saved as an allow list naming exactly the tools the session had
    /// enabled, whichever filter it had and including none, so a tool that
    /// appears later is withheld rather than leaking into a
    /// profile-loaded session.
    ///
    /// An allow list naming nothing is a profile with no tools. Absent only
    /// in a hand-written entry, which a load then leaves alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_filter: Option<NameFilter>,
    /// Which skills the session had enabled, as above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_filter: Option<NameFilter>,
    /// The MCP servers the session had enabled, by name — every one it had
    /// enabled, whether or not the server started.
    ///
    /// Always written by a save, including as an empty list: a session with
    /// no servers enabled is a profile that enables none, and loading it
    /// turns the session's servers off. Absent only in a hand-written entry,
    /// which a load then leaves alone.
    #[serde(default)]
    pub enabled_mcp_servers: BTreeSet<String>,
    /// The OpenRouter routing endpoint the session was routed through, when
    /// it had a route of its own.
    ///
    /// A session with no route follows its model's seeded endpoint; a
    /// profile saved from it carries no `endpoint` key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The reasoning effort the session ran with, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use std::collections::BTreeSet;
    use std::sync::Arc;

    use jinn_config::{ConfigLayer, InMemoryConfigStorage};
    use jinn_core_types::{
        FilterMode, ModelSelection, NO_PROVIDER_ID, NameFilter, ReasoningEffort,
    };

    use super::ProfileEntryConfig;

    /// A layer over a document given as a string.
    fn layer_over(body: &str) -> ConfigLayer {
        let doc = body.parse().expect("test TOML parses");
        ConfigLayer::load(Arc::new(InMemoryConfigStorage::new(doc))).expect("layer loads")
    }

    /// An entry carrying every optional key.
    fn full_entry() -> ProfileEntryConfig {
        ProfileEntryConfig {
            name: "reviewer".to_owned(),
            model: Some(ModelSelection::Single("openrouter/a/dear".to_owned())),
            persona_name: Some("reviewer".to_owned()),
            system_template: Some("freehand".to_owned()),
            tool_filter: Some(NameFilter {
                mode: FilterMode::Allow,
                names: BTreeSet::from(["bash".to_owned(), "session_fetch".to_owned()]),
            }),
            skill_filter: Some(NameFilter {
                mode: FilterMode::Allow,
                names: BTreeSet::from(["jinn-usage".to_owned()]),
            }),
            enabled_mcp_servers: BTreeSet::from(["parallel".to_owned()]),
            endpoint: Some("anthropic".to_owned()),
            reasoning_effort: Some(ReasoningEffort::High),
        }
    }

    #[rstest::rstest]
    fn a_full_entry_round_trips_through_jinn_toml() {
        // Given a document with nothing in the profile list.
        let storage = Arc::new(InMemoryConfigStorage::new(
            "[tools]\nx = 1\n".parse().expect("parses"),
        ));
        let layer = ConfigLayer::load(storage.clone()).expect("load");

        // When saving an entry carrying every key, then reading it back.
        layer
            .put_list::<ProfileEntryConfig>(&[full_entry()])
            .expect("save");

        // Then the read returns the same values.
        let read = layer.get_list::<ProfileEntryConfig>().expect("read");
        assert_eq!(read, vec![full_entry()]);
    }

    #[rstest::rstest]
    fn an_absent_list_reads_empty() {
        // Given a document with no profile umbrella at all.
        let layer = layer_over("[tools]\ndefault_timeout_secs = 60");

        // When reading the list.
        let profiles = layer.get_list::<ProfileEntryConfig>().expect("reads");

        // Then it is empty rather than an error.
        assert_eq!(profiles.len(), 0);
    }

    #[rstest::rstest]
    fn an_empty_allow_list_round_trips_rather_than_being_dropped() {
        // Given an entry whose tool filter permits nothing.
        let entry = ProfileEntryConfig {
            tool_filter: Some(NameFilter {
                mode: FilterMode::Allow,
                names: BTreeSet::new(),
            }),
            ..full_entry()
        };
        let layer = layer_over("");

        // When saving it, then reading it back.
        layer
            .put_list::<ProfileEntryConfig>(std::slice::from_ref(&entry))
            .expect("save");

        // Then the filter is still present, and still permits nothing.
        let read = layer.get_list::<ProfileEntryConfig>().expect("read");
        let filter = read[0].tool_filter.clone().expect("the filter is present");
        assert_eq!(filter.mode, FilterMode::Allow);
        assert!(filter.names.is_empty());
        assert!(!filter.permits("bash"));
    }

    #[rstest::rstest]
    fn an_empty_mcp_set_is_written_as_an_empty_list() {
        // Given an entry that enables no MCP server.
        let entry = ProfileEntryConfig {
            name: "bare".to_owned(),
            model: Some(ModelSelection::Single("ollama/llama3".to_owned())),
            persona_name: Some("coding-assistant".to_owned()),
            system_template: Some("behavioral".to_owned()),
            ..ProfileEntryConfig::default()
        };
        let storage = Arc::new(InMemoryConfigStorage::new("".parse().expect("parses")));
        let layer = ConfigLayer::load(storage.clone()).expect("load");

        // When saving the entry.
        layer
            .put_list::<ProfileEntryConfig>(&[entry])
            .expect("save");

        // Then the document carries an empty MCP list.
        let text = storage.text();
        assert!(text.contains("enabled_mcp_servers = []"), "`{text}`");
    }

    #[rstest::rstest]
    fn keys_a_save_did_not_carry_are_not_written() {
        // Given an entry with no endpoint and no reasoning effort.
        let entry = ProfileEntryConfig {
            name: "bare".to_owned(),
            model: Some(ModelSelection::Single("ollama/llama3".to_owned())),
            persona_name: Some("coding-assistant".to_owned()),
            system_template: Some("behavioral".to_owned()),
            ..ProfileEntryConfig::default()
        };
        let storage = Arc::new(InMemoryConfigStorage::new("".parse().expect("parses")));
        let layer = ConfigLayer::load(storage.clone()).expect("load");

        // When saving the entry.
        layer
            .put_list::<ProfileEntryConfig>(&[entry])
            .expect("save");

        // Then neither key appears in the document.
        let text = storage.text();
        for key in ["endpoint", "reasoning_effort"] {
            assert!(!text.contains(key), "`{key}` was written:\n{text}");
        }
    }

    #[rstest::rstest]
    fn saving_over_an_existing_name_replaces_that_entry_in_place() {
        // Given two saved profiles, the first with a comment above it.
        let layer = layer_over(
            "# my reviewer setup\n\
             [[profile.entry]]\n\
             name = \"reviewer\"\n\
             model = { single = \"openrouter/a/dear\" }\n\
             persona_name = \"reviewer\"\n\
             system_template = \"behavioral\"\n\
             reasoning_effort = \"high\"\n\
             \n\
             [[profile.entry]]\n\
             name = \"writer\"\n\
             model = { single = \"ollama/llama3\" }\n\
             persona_name = \"coding-assistant\"\n\
             system_template = \"behavioral\"\n",
        );

        // When saving a different profile under the first one's name.
        let replacement = ProfileEntryConfig {
            name: "reviewer".to_owned(),
            model: Some(ModelSelection::Single("ollama/llama3".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("behavioral".to_owned()),
            ..ProfileEntryConfig::default()
        };
        let mut entries = layer.get_list::<ProfileEntryConfig>().expect("read");
        entries.retain(|entry| entry.name != replacement.name);
        entries.push(replacement);
        layer
            .put_list::<ProfileEntryConfig>(&entries)
            .expect("save");

        // Then the list holds one entry of that name carrying the new values.
        let read = layer.get_list::<ProfileEntryConfig>().expect("read");
        let reviewers: Vec<&ProfileEntryConfig> = read
            .iter()
            .filter(|entry| entry.name == "reviewer")
            .collect();
        assert_eq!(reviewers.len(), 1);
        assert_eq!(
            reviewers[0].persona_name.as_deref(),
            Some("tutor"),
            "a field the re-save dropped must leave the file: {read:?}"
        );
        assert!(reviewers[0].reasoning_effort.is_none());
    }

    #[rstest::rstest]
    fn a_save_leaves_comments_on_sibling_entries_untouched() {
        // Given two profiles, each with a comment above it.
        let original = "# my reviewer setup\n\
                        [[profile.entry]]\n\
                        name = \"reviewer\"\n\
                        model = { single = \"openrouter/a/dear\" }\n\
                        persona_name = \"reviewer\"\n\
                        system_template = \"behavioral\"\n\
                        \n\
                        # my writer setup\n\
                        [[profile.entry]]\n\
                        name = \"writer\"\n\
                        model = { single = \"ollama/llama3\" }\n\
                        persona_name = \"coding-assistant\"\n\
                        system_template = \"behavioral\"\n";
        let storage = Arc::new(InMemoryConfigStorage::new(
            original.parse().expect("parses"),
        ));
        let layer = ConfigLayer::load(storage.clone()).expect("load");

        // When saving a third profile.
        let third = ProfileEntryConfig {
            name: "tutor".to_owned(),
            model: Some(ModelSelection::Single("ollama/llama3".to_owned())),
            persona_name: Some("tutor".to_owned()),
            system_template: Some("behavioral".to_owned()),
            ..ProfileEntryConfig::default()
        };
        let mut entries = layer.get_list::<ProfileEntryConfig>().expect("read");
        entries.push(third);
        layer
            .put_list::<ProfileEntryConfig>(&entries)
            .expect("save");

        // Then every line of the original document is still present, in
        // order, with both comments.
        let saved = storage.text();
        for line in original.lines().filter(|line| !line.trim().is_empty()) {
            assert!(
                saved.contains(line.trim()),
                "line missing after save: {line:?}\n{saved}"
            );
        }
    }

    #[rstest::rstest]
    fn a_hand_written_entry_with_an_unknown_key_loads() {
        // Given an entry carrying a key a later version may no longer read.
        let layer = layer_over(
            "[[profile.entry]]\n\
             name = \"reviewer\"\n\
             model = { single = \"openrouter/a/dear\" }\n\
             persona_name = \"reviewer\"\n\
             system_template = \"behavioral\"\n\
             favorite_color = \"blue\"\n",
        );

        // When reading the list.
        let read = layer.get_list::<ProfileEntryConfig>().expect("read");

        // Then the entry loads, and the stray key is not what breaks it.
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].name, "reviewer");
    }

    #[rstest::rstest]
    fn an_alloy_model_round_trips() {
        // Given an entry whose model is an alloy.
        let entry = ProfileEntryConfig {
            model: Some(ModelSelection::Alloy {
                models: vec!["ollama/llama3".to_owned(), "openrouter/a/dear".to_owned()],
                strategy: jinn_core_types::AlloyStrategy::RoundRobin { index: 0 },
            }),
            ..full_entry()
        };
        let layer = layer_over("");

        // When saving it, then reading it back.
        layer
            .put_list::<ProfileEntryConfig>(std::slice::from_ref(&entry))
            .expect("save");

        // Then the alloy survives, members and strategy.
        assert_eq!(
            layer.get_list::<ProfileEntryConfig>().expect("read"),
            vec![entry]
        );
    }

    #[rstest::rstest]
    fn a_no_provider_placeholder_model_is_just_a_value() {
        // Given a hand-written entry naming the no-provider placeholder.
        let layer = layer_over(&format!(
            "[[profile.entry]]\n\
             name = \"broken\"\n\
             model = {{ single = \"{NO_PROVIDER_ID}\" }}\n"
        ));

        // When reading the list.
        let read = layer.get_list::<ProfileEntryConfig>().expect("read");

        // Then it deserializes — the schema does not refuse it; the save
        // path is what never writes one.
        assert!(
            read[0]
                .model
                .as_ref()
                .is_some_and(ModelSelection::is_no_provider)
        );
    }
}
