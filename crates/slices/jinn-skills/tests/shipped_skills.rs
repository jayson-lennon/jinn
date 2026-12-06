//! Shipped-skill description rules, checked against the real `res/skills` tree.
//!
//! A description exists to be matched against a user's request, so it is
//! bounded by one format rule: at most [`SKILL_DESCRIPTION_MAX_CHARS`]
//! characters, and no glyph a user could never type into a prompt.

#![allow(clippy::expect_used, clippy::panic, reason = "test code")]

use jinn_skills::SKILL_DESCRIPTION_MAX_CHARS;
use jinn_skills::frontmatter::parse_frontmatter;

/// The shipped `SKILL.md` for each skill jinn ships, embedded at compile time
/// so the test reads exactly the bytes the binary ships.
macro_rules! shipped {
    ($name:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../res/skills/",
            $name,
            "/SKILL.md"
        ))
    };
}

fn shipped_description(skill: &str) -> String {
    let content = match skill {
        "jinn-usage" => shipped!("jinn-usage"),
        "jinn-applets" => shipped!("jinn-applets"),
        "jinn-canvas" => shipped!("jinn-canvas"),
        "jinn-task-loop" => shipped!("jinn-task-loop"),
        "jinn-workflows" => shipped!("jinn-workflows"),
        other => panic!("no shipped skill {other:?}"),
    };
    let frontmatter =
        parse_frontmatter(content).unwrap_or_else(|| panic!("{skill} has no frontmatter"));
    frontmatter
        .description
        .unwrap_or_else(|| panic!("{skill} has no description"))
}

#[rstest::rstest]
#[case("jinn-usage")]
#[case("jinn-applets")]
#[case("jinn-canvas")]
#[case("jinn-task-loop")]
#[case("jinn-workflows")]
fn every_shipped_description_is_under_the_cap(#[case] skill: &str) {
    // Given a shipped skill's description.
    let description = shipped_description(skill);

    // When measuring it.
    let chars = description.chars().count();

    // Then it fits without truncation.
    assert!(
        chars <= SKILL_DESCRIPTION_MAX_CHARS,
        "{skill}: {chars} chars > {SKILL_DESCRIPTION_MAX_CHARS}: {description}"
    );
}

#[rstest::rstest]
#[case("jinn-usage")]
#[case("jinn-applets")]
#[case("jinn-canvas")]
#[case("jinn-task-loop")]
#[case("jinn-workflows")]
fn no_shipped_description_carries_an_untypeable_glyph(#[case] skill: &str) {
    // Given a shipped skill's description.
    let description = shipped_description(skill);

    // When scanning for glyphs outside what a keyboard produces
    // (typography dashes, quotes, and ellipsis are fine; menu glyphs are not).
    let untypeable: Vec<char> = description
        .chars()
        .filter(|c| matches!(*c, '\u{22EE}' | '\u{2630}' | '\u{E000}'..='\u{F8FF}'))
        .collect();

    // Then there are none.
    assert!(
        untypeable.is_empty(),
        "{skill}: {untypeable:?} in {description}"
    );
}

#[rstest::rstest]
#[case("keybindings")]
#[case("workflows")]
#[case("subagents")]
#[case("bots")]
#[case("MCP servers")]
#[case("personas")]
#[case("builtin prompts")]
#[case("providers")]
#[case("OpenRouter")]
#[case("jinn.toml")]
#[case("context management")]
#[case("pickers")]
#[case("UI map")]
#[case("web UI")]
#[case("row menu")]
#[case("entry menu")]
#[case("menu bar")]
#[case("canvas")]
#[case("applets")]
#[case("terminal overlay")]
#[case("dictation")]
#[case("Discord")]
#[case("Luau")]
fn jinn_usage_names_every_reference_topic(#[case] trigger: &str) {
    // Given the jinn-usage description.
    let description = shipped_description("jinn-usage");

    // When searching for the topic's trigger word.
    // Then it is present.
    assert!(
        description.contains(trigger),
        "{trigger:?} missing from: {description}"
    );
}

#[rstest::rstest]
fn jinn_usage_description_is_parsed_as_one_line() {
    // Given the jinn-usage skill, read through the production frontmatter parser.
    let description = shipped_description("jinn-usage");

    // When reading it back.
    // Then it is the full text, not a YAML indicator like `>-`.
    assert!(
        description.starts_with("Explain and configure jinn"),
        "{description}"
    );
}
