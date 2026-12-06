//! The body a loaded skill lands in history with.
//!
//! One builder for the `<skill …>` wrapper, shared by the `skill` tool and
//! a `user_prompt_submit` hook's `load_skills` reply, so a skill loaded
//! either way is the same entry — and [`parse_loaded_skill_name`] (which
//! reads the wrapper's `name` attribute to tell what is loaded) sees both.

/// The tool name a loaded skill's `ToolResult` carries.
pub const SKILL_TOOL_NAME: &str = "skill";

/// Wraps a skill's frontmatter-stripped body as the content a loaded skill
/// lands in history with: a `<skill>` element naming the skill and where
/// its files live, so the model resolves every relative path against the
/// skill's own directory.
#[must_use]
pub fn loaded_skill_body(name: &str, file_path: &str, base_dir: &str, body: &str) -> String {
    format!(
        "<skill name=\"{name}\" location=\"{file_path}\">\nBase directory: {base_dir} — resolve all relative reference paths here.\n{body}\n</skill>"
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    #[test]
    fn the_body_round_trips_through_the_loaded_name_parser() {
        // Given a loaded body for a skill.
        let content = loaded_skill_body("code-review", "/s/SKILL.md", "/s", "Review it.");

        // When parsing the loaded skill's name back out.
        let name = crate::parse_loaded_skill_name(&content);

        // Then it is the skill's name: the wrapper and the parser agree.
        assert_eq!(name, Some("code-review"));
    }
}
