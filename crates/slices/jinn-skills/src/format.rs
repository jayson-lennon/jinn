//! Skills formatting - produces the `<available_skills>` XML block for the LLM prompt.
//!
//! Uses the Agent Skills standard format. See: <https://agentskills.io/integrate-skills>
//!
//! The block is data: which skills exist and where they live. The prose that
//! tells the model how to act on it is the `skill` tool's own guidance and
//! lives in that tool's definition; the block is rendered inside that tool's
//! guidance only when the tool is enabled.

use std::borrow::Cow;

use jinn_llm_support::token_estimator::TokenCounter;
use jinn_skills_msg::Skill;

/// The most a skill's description may occupy in the prompt, in characters.
///
/// A per-description cap, not a shared budget: nothing a user enables is
/// ever dropped for length, and one verbose skill can never hide another.
/// Over the cap, the description is cut at its last sentence boundary so the
/// trigger-rich front — where authors are told to front-load keywords —
/// survives intact.
pub const SKILL_DESCRIPTION_MAX_CHARS: usize = 2_000;

/// Formats the available skills list as an `<available_skills>` XML block.
///
/// Returns an empty string if the skills list is empty. Descriptions longer
/// than [`SKILL_DESCRIPTION_MAX_CHARS`] are cut at a sentence boundary.
///
/// Format follows the Agent Skills standard:
///
/// ```xml
/// <available_skills>
///   <skill>
///     <name>skill-name</name>
///     <description>Skill description</description>
///     <location>/path/to/SKILL.md</location>
///   </skill>
/// </available_skills>
/// ```
pub fn format_skills_for_prompt<S>(
    skills: &[Skill],
    loaded: &std::collections::HashSet<String, S>,
) -> String
where
    S: std::hash::BuildHasher,
{
    if skills.is_empty() {
        return String::new();
    }

    let mut lines = vec!["<available_skills>".to_owned()];

    let mut skills = skills.to_vec();
    skills.sort_unstable();

    for skill in skills {
        let loaded_attr = if loaded.contains(&skill.name) {
            " loaded=\"true\""
        } else {
            ""
        };
        lines.push(format!("  <skill{loaded_attr}>"));
        lines.push(format!("    <name>{}</name>", escape_xml(&skill.name)));
        lines.push(format!(
            "    <description>{}</description>",
            escape_xml(&truncate_description(&skill.description))
        ));
        lines.push(format!(
            "    <location>{}</location>",
            escape_xml(&skill.file_path.to_string())
        ));
        lines.push(format!(
            "    <base_dir>{}</base_dir>",
            escape_xml(&skill.base_dir.to_string())
        ));
        lines.push("  </skill>".to_owned());
    }

    lines.push("</available_skills>".to_owned());
    lines.join("\n")
}

/// Caps a skill description at [`SKILL_DESCRIPTION_MAX_CHARS`] characters.
///
/// Under the cap the text is borrowed untouched. Over it, the text is cut at
/// the last sentence end (`.`, `!`, `?`) at or before the cap, else at the
/// last whitespace, else exactly at the cap; `…` is appended. Counted in
/// characters, not bytes, so a description's length does not depend on how
/// its punctuation is encoded.
#[must_use]
pub fn truncate_description(text: &str) -> Cow<'_, str> {
    if text.chars().count() <= SKILL_DESCRIPTION_MAX_CHARS {
        return Cow::Borrowed(text);
    }
    let cut = text
        .char_indices()
        .nth(SKILL_DESCRIPTION_MAX_CHARS)
        .map_or(text.len(), |(i, _)| i);
    let head = text.get(..cut).unwrap_or(text);
    let end = sentence_end(head)
        .or_else(|| head.rfind(char::is_whitespace))
        .unwrap_or(head.len());
    let kept = head.get(..end).unwrap_or(head).trim_end();
    Cow::Owned(format!("{kept}…"))
}

/// The byte offset just past the last sentence-ending punctuation in `head`.
fn sentence_end(head: &str) -> Option<usize> {
    head.char_indices()
        .rev()
        .find(|(_, c)| matches!(c, '.' | '!' | '?'))
        .map(|(i, c)| i + c.len_utf8())
}

/// Escapes special XML characters in a string.
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Counts the context cost of the available-skills block: the same string
/// [`format_skills_for_prompt`] produces for the given skills, as the prompt
/// assembler counts it.
///
/// `loaded` marks which skills render with `loaded="true"`; the token count
/// reflects those attribute bytes exactly as a prompt would carry them. An
/// empty skills list produces no block and counts 0.
#[must_use]
pub fn skills_list_tokens<S>(
    skills: &[Skill],
    loaded: &std::collections::HashSet<String, S>,
    counter: &dyn TokenCounter,
) -> usize
where
    S: std::hash::BuildHasher,
{
    if skills.is_empty() {
        return 0;
    }
    counter.count(&format_skills_for_prompt(skills, loaded))
}

/// Counts the context cost of loaded skill bodies pinned into history.
///
/// Each pair is `(tool name, pinned content)`; the shaping matches the
/// assembler's `LlmMessage::Tool` term (`name + content`) so a skill's pinned
/// body is priced the same here as it is in the assembled prompt.
#[must_use]
pub fn loaded_skill_tokens(
    loaded_contents: &[(String, String)],
    counter: &dyn TokenCounter,
) -> usize {
    loaded_contents
        .iter()
        .map(|(name, content)| counter.count(name) + counter.count(content))
        .sum()
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use super::*;
    use marked_path::{Absolute, MarkedPathBuf};

    /// The skill file name, as a typed relative path.
    fn skill_file_name() -> jinn_testutil::MarkedPathBuf<jinn_testutil::Relative> {
        jinn_testutil::MarkedPathBuf::<jinn_testutil::Relative>::new("SKILL.md")
            .expect("skill file name")
    }

    fn test_skill(root: &MarkedPathBuf<Absolute>, name: &str, description: &str) -> Skill {
        Skill {
            name: name.to_owned(),
            description: description.to_owned(),
            body: String::new(),
            file_path: root
                .join_all([".agents", "skills", name, "SKILL.md"])
                .expect("typed parent joins bare names"),
            base_dir: root
                .join_all([".agents", "skills", name])
                .expect("typed parent joins bare names"),
            source: jinn_skills_msg::SkillSource::Global,
        }
    }

    #[rstest::rstest]
    fn format_returns_empty_for_empty_skills() {
        // Given no skills.
        let skills: Vec<Skill> = vec![];

        // When formatting.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then the result is empty.
        assert_eq!(result, "");
    }

    #[rstest::rstest]
    fn format_produces_available_skills_block() {
        // Given one skill.
        let dir = jinn_testutil::tempdir();
        let skills = vec![test_skill(&dir.path, "my-skill", "A test skill")];

        // When formatting.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then the output contains the XML block. The expected paths are
        // built component-wise, exactly as the fixture builds them, so both
        // carry the platform's native separators.
        let expected_location = format!(
            "<location>{}</location>",
            dir.path
                .join_all([".agents", "skills", "my-skill", "SKILL.md"])
                .expect("temp root joins bare names")
        );
        let expected_base_dir = format!(
            "<base_dir>{}</base_dir>",
            dir.path
                .join_all([".agents", "skills", "my-skill"])
                .expect("temp root joins bare names")
        );
        assert!(result.contains("<available_skills>"));
        assert!(result.contains("</available_skills>"));
        assert!(result.contains("<name>my-skill</name>"));
        assert!(result.contains("<description>A test skill</description>"));
        assert!(result.contains(&expected_location));
        assert!(
            result.contains(&expected_base_dir),
            "<base_dir> should hold the skill's base directory (parent of SKILL.md, no trailing /SKILL.md), got: {result}"
        );
    }

    #[rstest::rstest]
    fn formatter_emits_only_the_available_skills_block() {
        // Given one skill.
        let dir = jinn_testutil::tempdir();
        let skills = vec![test_skill(&dir.path, "test", "Test skill")];

        // When formatting.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then the output is the block and nothing else — no intro prose.
        assert!(result.starts_with("<available_skills>"), "{result}");
        assert!(result.ends_with("</available_skills>"), "{result}");
        assert!(!result.contains("Use the skill tool"), "{result}");
        assert!(!result.contains("The following skills"), "{result}");
    }

    #[rstest::rstest]
    fn format_escapes_xml_characters() {
        // Given a skill with special characters.
        let root = jinn_testutil::paths::TestRoot::new();
        let base_dir = root.join_str("path/to").expect("base dir");
        let skills = vec![Skill {
            name: "xml-test".to_owned(),
            description: "Has <special> & \"chars\"".to_owned(),
            body: String::new(),
            file_path: base_dir.join_relative(&skill_file_name().as_marked_path()),
            base_dir: base_dir.clone(),
            source: jinn_skills_msg::SkillSource::Global,
        }];

        // When formatting.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then special characters are escaped.
        assert!(result.contains("&lt;special&gt;"));
        assert!(result.contains("&amp;"));
        assert!(result.contains("&quot;chars&quot;"));
    }

    #[rstest::rstest]
    fn format_escapes_base_dir_special_chars() {
        // Given a skill whose base_dir path contains XML-special characters.
        let root = jinn_testutil::paths::TestRoot::new();
        let base_dir = root.join_str("a&b<c>").expect("base dir");
        let base_dir_str = base_dir.as_ref().to_string_lossy().into_owned();
        let skills = vec![Skill {
            name: "weird-path".to_owned(),
            description: "d".to_owned(),
            body: String::new(),
            file_path: base_dir.join_relative(&skill_file_name().as_marked_path()),
            base_dir: base_dir.clone(),
            source: jinn_skills_msg::SkillSource::Global,
        }];

        // When formatting.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then the <base_dir> value carries the path in its XML-escaped
        // form: every special character is replaced by its entity.
        let escaped = base_dir_str
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;");
        assert!(
            result.contains(&format!("<base_dir>{escaped}</base_dir>")),
            "base_dir special chars should be escaped, got: {result}"
        );
        // And the raw form never appears.
        assert!(
            !result.contains(&base_dir_str),
            "base_dir must not carry the raw special characters, got: {result}"
        );
    }

    #[rstest::rstest]
    fn format_handles_multiple_skills() {
        // Given three skills.
        let dir = jinn_testutil::tempdir();
        let root = &dir.path;
        let skills = vec![
            test_skill(root, "skill-a", "First skill"),
            test_skill(root, "skill-b", "Second skill"),
            test_skill(root, "skill-c", "Third skill"),
        ];

        // When formatting.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then all three skills are included.
        assert!(result.contains("<name>skill-a</name>"));
        assert!(result.contains("<name>skill-b</name>"));
        assert!(result.contains("<name>skill-c</name>"));
    }

    #[rstest::rstest]
    fn format_returns_stable_skill_list() {
        // Given three skills.
        let dir = jinn_testutil::tempdir();
        let root = &dir.path;
        let skills = vec![
            test_skill(root, "skill-a", "First skill"),
            test_skill(root, "skill-d", "4"),
            test_skill(root, "skill-e", "5"),
            test_skill(root, "skill-f", "6"),
            test_skill(root, "skill-g", "7"),
            test_skill(root, "skill-b", "Second skill"),
            test_skill(root, "skill-c", "Third skill"),
        ];

        // When formatting.
        let initial_block = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        for _ in 0..100 {
            let block = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

            // Then it's the same as the initial block
            assert_eq!(block, initial_block);
        }
    }

    #[rstest::rstest]
    fn format_marks_loaded_skill_with_attribute() {
        // Given one loaded and one unloaded skill.
        let dir = jinn_testutil::tempdir();
        let root = &dir.path;
        let skills = vec![
            test_skill(root, "loaded-skill", "A loaded skill"),
            test_skill(root, "unloaded-skill", "An unloaded skill"),
        ];
        let mut loaded = std::collections::HashSet::new();
        loaded.insert("loaded-skill".to_owned());

        // When formatting.
        let result = format_skills_for_prompt(&skills, &loaded);

        // Then only the loaded skill has the attribute.
        assert!(
            result.contains("  <skill loaded=\"true\">"),
            "loaded skill should carry loaded='true' attribute: {result}"
        );
        assert!(
            result.contains("  <skill>"),
            "unloaded skill should have no attribute: {result}"
        );
    }

    #[rstest::rstest]
    fn loaded_attribute_appears_only_on_loaded_skills() {
        // Given three skills, two of them loaded.
        let dir = jinn_testutil::tempdir();
        let root = &dir.path;
        let skills = vec![
            test_skill(root, "a", "A"),
            test_skill(root, "b", "B"),
            test_skill(root, "c", "C"),
        ];
        let loaded = std::collections::HashSet::from(["a".to_owned(), "c".to_owned()]);

        // When formatting.
        let result = format_skills_for_prompt(&skills, &loaded);

        // Then exactly the two loaded skills carry the attribute.
        assert_eq!(result.matches(" loaded=\"true\"").count(), 2, "{result}");
        assert!(
            result.contains("<skill loaded=\"true\">\n    <name>a</name>"),
            "{result}"
        );
        assert!(
            !result.contains("<skill loaded=\"true\">\n    <name>b</name>"),
            "{result}"
        );
    }

    #[rstest::rstest]
    fn format_empty_loaded_set_no_attributes() {
        // Given skills with no loaded set.
        let dir = jinn_testutil::tempdir();
        let skills = vec![test_skill(&dir.path, "foo", "Foo")];

        // When formatting with empty loaded set.
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then no <skill> opening tag carries the loaded attribute.
        assert!(
            !result.contains("<skill loaded="),
            "no <skill> tag should carry the loaded attribute when set is empty: {result}"
        );
    }

    /// A sentence of roughly `n` chars: a letter run padded with words, ending in a period.
    fn sentence(n: usize) -> String {
        let mut out = String::new();
        while out.chars().count() < n {
            out.push_str("word ");
        }
        let mut sentence = out.trim_end().to_owned();
        sentence.push('.');
        sentence
    }

    #[rstest::rstest]
    fn description_under_the_cap_is_untouched() {
        // Given a description well under the cap.
        let text = sentence(800);

        // When truncating.
        // Then the text is borrowed byte-identical.
        assert!(matches!(&truncate_description(&text), Cow::Borrowed(t) if *t == text));
    }

    #[rstest::rstest]
    fn overlong_description_truncates_at_a_sentence_boundary() {
        // Given three sentences totalling well over the cap, the first two under it.
        let s1 = sentence(900);
        let s2 = sentence(900);
        let s3 = sentence(600);
        let text = format!("{s1} {s2} {s3}");

        // When truncating.
        let out = truncate_description(&text).into_owned();

        // Then the result is the first two sentences plus an ellipsis.
        assert_eq!(out, format!("{s1} {s2}…"));
        assert!(out.chars().count() <= SKILL_DESCRIPTION_MAX_CHARS + 1);
    }

    #[rstest::rstest]
    fn overlong_description_without_a_sentence_boundary_cuts_at_a_word() {
        // Given one word-spaced sentence with no terminal punctuation, over the cap.
        let text = "word ".repeat(500);

        // When truncating.
        let out = truncate_description(&text).into_owned();

        // Then it ends with an ellipsis and no partial word.
        assert!(out.ends_with("word…"), "{out}");
        assert!(
            out.chars().count() <= SKILL_DESCRIPTION_MAX_CHARS + 1,
            "{out}"
        );
    }

    #[rstest::rstest]
    fn cap_counts_chars_not_bytes() {
        // Given exactly 2,000 three-byte em-dashes.
        let text = "—".repeat(SKILL_DESCRIPTION_MAX_CHARS);

        // When truncating.
        // Then it is under the cap — 2,000 chars, 6,000 bytes.
        assert!(matches!(truncate_description(&text), Cow::Borrowed(_)));
    }

    #[rstest::rstest]
    fn truncation_applies_before_escaping() {
        // Given a description whose `&` characters would each grow to `&amp;` on escaping.
        let text = format!("{} & {}", sentence(1_997), sentence(50));

        // When formatting.
        let dir = jinn_testutil::tempdir();
        let skills = vec![test_skill(&dir.path, "amp", &text)];
        let result = format_skills_for_prompt(&skills, &std::collections::HashSet::new());

        // Then the cut is at the raw text's sentence boundary, before any escape widened it.
        let desc = result
            .split("<description>")
            .nth(1)
            .and_then(|rest| rest.split("</description>").next())
            .expect("description element");
        assert!(desc.ends_with("…"), "{desc}");
        assert!(
            !desc.contains('&'),
            "the over-cap tail with the ampersand is gone: {desc}"
        );
    }
}
