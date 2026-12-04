//! The system-prompt template renderer.
//!
//! The system prompt is a minijinja template rendered over
//! [`SystemPromptSlots`]: nine optional strings, every key always present.
//! A slot that is `None` is off; `{% if slot %}` is the only control flow a
//! template needs, and the shipped templates use nothing else.
//!
//! The engine is deliberately locked down. It is built with
//! [`Environment::empty`], so no builtin function or filter is reachable and
//! a template cannot compute — `range`, `dict`, and the string methods are
//! simply absent. Undefined handling is strict, so a misspelled slot name is
//! an error at render rather than a silently empty section; a `None` slot is
//! a defined null and never trips it. Trimming is on so a template can be
//! written readably and still render without stray blank lines. Nothing is
//! HTML-escaped, because this is prompt text, not markup: `<tool_guidance>`
//! must survive verbatim.

use error_stack::Report;
use minijinja::{AutoEscape, Environment, UndefinedBehavior, syntax::SyntaxConfig, value::Serde};
use serde::Serialize;
use wherror::Error;

/// The eight sections a system-prompt template can place.
///
/// Every field is always in the render context; a section that is off is
/// `None`, never absent. This is what lets strict undefined handling and
/// `{% if slot %}` coexist: the key exists, only its value is null.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SystemPromptSlots {
    /// The `# jinn` heading over the user's `_static.md` body.
    pub static_section: Option<String>,
    /// The transcript contract for a session that self-edits.
    pub self_edit: Option<String>,
    /// The active persona body.
    pub persona: Option<String>,
    /// `# Project Context` with one subsection per instruction file.
    pub context_files: Option<String>,
    /// One `<tool_guidance>` block per tool other than `skill`.
    pub tool_guidance: Option<String>,
    /// The `<available_skills>` catalog and the skill tool's guidance.
    pub skills: Option<String>,
    /// The reserved-arguments footer, last of the tool sections.
    pub reserved_arguments: Option<String>,
    /// The `Current date: …` line.
    pub date: Option<String>,
    /// The `Current working directory: …` line.
    pub cwd: Option<String>,
}

impl SystemPromptSlots {
    /// A slot's value by name, for callers that iterate the slot set.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        match name {
            "static_section" => self.static_section.as_deref(),
            "self_edit" => self.self_edit.as_deref(),
            "persona" => self.persona.as_deref(),
            "context_files" => self.context_files.as_deref(),
            "tool_guidance" => self.tool_guidance.as_deref(),
            "skills" => self.skills.as_deref(),
            "reserved_arguments" => self.reserved_arguments.as_deref(),
            "date" => self.date.as_deref(),
            "cwd" => self.cwd.as_deref(),
            _ => None,
        }
    }
}

/// Every slot name, in the order the shipped behavioral template places them.
pub const SLOT_NAMES: [&str; 9] = [
    "static_section",
    "persona",
    "context_files",
    "tool_guidance",
    "skills",
    "reserved_arguments",
    "date",
    "cwd",
    "self_edit",
];

/// A template could not be rendered.
#[derive(Debug, Error)]
#[error(debug)]
pub struct SystemPromptRenderError;

/// The name of a slot a template referenced that does not exist.
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("unknown slot `{_0}`")]
pub struct UnknownSlot(pub String);

/// Renders a system-prompt template over `slots`.
///
/// The output is trimmed at its end, so a template may end with a guarded
/// block that carries a trailing blank line without the prompt ending in one.
///
/// # Errors
///
/// Returns [`SystemPromptRenderError`] when the template fails to parse or
/// names a slot that does not exist. The attached detail is the engine's own
/// message, which names the offending variable.
pub fn render_system_prompt(
    source: &str,
    slots: &SystemPromptSlots,
) -> Result<String, Report<SystemPromptRenderError>> {
    let mut env = Environment::empty();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_auto_escape_callback(|_| AutoEscape::None);
    env.set_fuel(Some(FUEL_LIMIT));
    env.set_syntax(
        SyntaxConfig::builder()
            .trim_blocks(true)
            .lstrip_blocks(true)
            .build()
            .unwrap_or_default(),
    );
    let rendered = env.render_str(source, Serde(slots)).map_err(|error| {
        // The engine's `Display` is the bare kind ("undefined value"); the
        // variable name lives in `detail`, so both are attached — the name
        // is the part a template author needs.
        let report = Report::new(SystemPromptRenderError).attach(error.to_string());
        match undefined_slot_name(&error) {
            Some(slot) => report.attach(UnknownSlot(slot)),
            None => report,
        }
    })?;
    Ok(rendered.trim_end().to_owned())
}

/// An upper bound on template work, in engine fuel units. A system-prompt
/// template is a handful of blocks; this is far more than any sane template
/// spends and far less than a runaway one could.
const FUEL_LIMIT: u64 = 50_000;

/// The slot name an undefined-variable error reports, if the engine supplied
/// one. The name is only produced with minijinja's `debug` feature, which
/// pulls no dependencies; without it the error is the bare kind.
fn undefined_slot_name(error: &minijinja::Error) -> Option<String> {
    let detail = error.detail()?;
    let name = detail.strip_prefix('`')?.split_once('`')?.0;
    Some(name.to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test code"
    )]

    use super::*;

    fn render(template: &str, s: &SystemPromptSlots) -> String {
        render_system_prompt(template, s).expect("render")
    }

    #[rstest::rstest]
    #[test]
    fn a_none_slot_renders_its_guard_as_absent() {
        // Given a template with a guarded slot, and every slot off.
        let s = SystemPromptSlots::default();

        // When rendering.
        let out = render("{% if cwd %}\n{{ cwd }}\n\n{% endif %}", &s);

        // Then nothing is emitted and nothing errors.
        assert_eq!(out, "");
    }

    #[rstest::rstest]
    #[test]
    fn a_populated_slot_renders_its_content() {
        // Given one slot on.
        let s = SystemPromptSlots {
            persona: Some("PERSONA".to_owned()),
            ..Default::default()
        };

        // When rendering a template that places it.
        let out = render("{% if persona %}\n{{ persona }}\n\n{% endif %}", &s);

        // Then the content is there and the trailing blank is trimmed.
        assert_eq!(out, "PERSONA");
    }

    #[rstest::rstest]
    #[test]
    fn a_misspelled_slot_is_an_error_naming_the_slot() {
        // Given any slots.
        let s = SystemPromptSlots::default();

        // When rendering a template that names a slot that does not exist.
        let err = render_system_prompt("{{ person }}", &s).expect_err("must error");

        // Then the error carries the unknown slot's name as a typed
        // attachment a caller can surface without parsing the report.
        let slot = err
            .downcast_ref::<UnknownSlot>()
            .expect("the unknown slot is attached");
        assert_eq!(slot.0, "person");
    }

    #[rstest::rstest]
    #[test]
    fn angle_brackets_and_ampsersands_are_not_escaped() {
        // Given a slot carrying markup.
        let s = SystemPromptSlots {
            tool_guidance: Some("<tool_guidance name=\"a\"> & 'q'".to_owned()),
            ..Default::default()
        };

        // When rendering it.
        let out = render(
            "{% if tool_guidance %}\n{{ tool_guidance }}\n{% endif %}",
            &s,
        );

        // Then the bytes are preserved.
        assert_eq!(out, "<tool_guidance name=\"a\"> & 'q'");
    }

    #[rstest::rstest]
    #[test]
    fn no_builtin_function_is_available_to_a_template() {
        // Given any slots.
        let s = SystemPromptSlots::default();

        // When rendering a template that tries to loop over a builtin range.
        let result = render_system_prompt("{% for i in range(3) %}x{% endfor %}", &s);

        // Then it is an error, not a loop.
        assert!(result.is_err());
    }

    /// Every slot filled with text unique to it, so a missing section is
    /// visible by its marker's absence.
    fn every_slot(marker: &str) -> SystemPromptSlots {
        SystemPromptSlots {
            static_section: Some(format!("static {marker}")),
            self_edit: Some(format!("self_edit {marker}")),
            persona: Some(format!("persona {marker}")),
            context_files: Some(format!("context_files {marker}")),
            tool_guidance: Some(format!("tool_guidance {marker}")),
            skills: Some(format!("skills {marker}")),
            reserved_arguments: Some(format!("reserved_arguments {marker}")),
            date: Some(format!("date {marker}")),
            cwd: Some(format!("cwd {marker}")),
        }
    }

    /// Blank one slot of an all-filled fixture.
    fn without(slot: &'static str, slots: &SystemPromptSlots) -> SystemPromptSlots {
        let mut s = slots.clone();
        match slot {
            "static_section" => s.static_section = None,
            "self_edit" => s.self_edit = None,
            "persona" => s.persona = None,
            "context_files" => s.context_files = None,
            "tool_guidance" => s.tool_guidance = None,
            "skills" => s.skills = None,
            "reserved_arguments" => s.reserved_arguments = None,
            "date" => s.date = None,
            "cwd" => s.cwd = None,
            other => panic!("unknown slot {other}"),
        }
        s
    }

    /// The text the named filled slot carries.
    fn slot_text(slot: &'static str, s: &SystemPromptSlots) -> String {
        match slot {
            "static_section" => &s.static_section,
            "self_edit" => &s.self_edit,
            "persona" => &s.persona,
            "context_files" => &s.context_files,
            "tool_guidance" => &s.tool_guidance,
            "skills" => &s.skills,
            "reserved_arguments" => &s.reserved_arguments,
            "date" => &s.date,
            "cwd" => &s.cwd,
            other => panic!("unknown slot {other}"),
        }
        .clone()
        .expect("the fixture fills every slot")
    }

    #[rstest::rstest]
    #[case("static_section")]
    #[case("self_edit")]
    #[case("persona")]
    #[case("context_files")]
    #[case("tool_guidance")]
    #[case("skills")]
    #[case("reserved_arguments")]
    #[case("date")]
    #[case("cwd")]
    fn an_off_slot_vanishes_with_its_separator_and_nothing_else_moves(#[case] slot: &'static str) {
        // Given the shipped behavioral template and every slot filled.
        let source: &str = &crate::assemble::DEFAULT_SYSTEM_TEMPLATE_BODY;
        let all = every_slot("X");
        let full = render(source, &all);

        // When one slot is off.
        let reduced = render(source, &without(slot, &all));

        // Then the output is the full one minus that slot's text and exactly
        // one blank-line separator — no stray blank line, nothing reordered.
        let section = slot_text(slot, &all);
        let expected = full
            .clone()
            .replacen(&format!("{section}\n\n"), "", 1)
            .replacen(&format!("\n\n{section}"), "", 1)
            .replacen(&section, "", 1);
        assert_eq!(reduced, expected, "slot {slot}");
        assert!(!reduced.contains(&section), "slot {slot} still rides");
        assert!(!reduced.ends_with('\n'), "slot {slot}: trailing newline");
    }

    #[rstest::rstest]
    #[test]
    fn adjacent_sections_are_separated_by_exactly_one_blank_line() {
        // Given two consecutive populated slots.
        let s = SystemPromptSlots {
            static_section: Some("S".to_owned()),
            persona: Some("P".to_owned()),
            ..Default::default()
        };
        let template = "{% if static_section %}\n{{ static_section }}\n\n{% endif %}\n{% if persona %}\n{{ persona }}\n{% endif %}";

        // When rendering.
        let out = render(template, &s);

        // Then exactly one blank line separates them.
        assert_eq!(out, "S\n\nP");
    }
}
