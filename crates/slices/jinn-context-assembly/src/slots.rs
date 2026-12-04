//! Slot population: the eight sections a system-prompt template can place.
//!
//! Each slot is an optional string, always present in the context, `None`
//! when off. The builders here keep their own loops — one block per tool,
//! one subsection per context file — and hand the template one rendered
//! string per slot, so a template arranges and never iterates.

use jinn_context::env_context::{
    context_files_section, cwd_section, date_section, persona_section, static_section,
};
use jinn_core_types::ToolDefinition;
use jinn_llm_support::tool_prompt::{build_tool_context_block, tool_guidance_block};
use jinn_skills::format_skills_for_prompt;

use crate::render::SystemPromptSlots;
use crate::self_edit_contract::self_edit_contract;

/// The built-in tool whose guidance carries the skills list. Spelled here
/// rather than imported: the assembly crate sits below the tools crate.
pub(crate) const SKILL_TOOL_NAME: &str = "skill";

/// What the slot builders need from the inputs, after the tool and skill
/// filters ran.
pub struct SlotSources<'a> {
    /// The session's cwd, for the cwd line and the transcript path.
    pub cwd: &'a marked_path::MarkedPathBuf<marked_path::Absolute>,
    /// The static section as discovered, `None` when the session has none.
    pub static_section: Option<&'a str>,
    /// The resolved persona, if any.
    pub persona: Option<&'a jinn_slices::Persona>,
    /// The discovered context files.
    pub context_files: &'a [jinn_context::ContextFile],
    /// The tools that survived every gate, by name.
    pub filtered_tools: std::collections::BTreeMap<String, ToolDefinition>,
    /// The skills that survived the filter.
    pub skills: Vec<jinn_skills::Skill>,
    /// The skill names whose bodies are loaded.
    pub loaded_skills: &'a std::collections::HashSet<String>,
    /// Whether the session omits the date and cwd lines.
    pub bare_system_prompt: bool,
    /// Whether the session self-edits — decided by the caller from the
    /// template, never read from the inputs.
    pub self_edit: bool,
}

/// Builds the eight slots from filtered inputs.
///
/// An empty section is `None`, so the template's `{% if %}` collapses it
/// with its separator.
#[must_use]
pub fn build_slots(sources: &SlotSources<'_>) -> SystemPromptSlots {
    let static_section = non_empty(static_section(sources.static_section));
    let persona = non_empty(persona_section(sources.persona));
    let context_files = non_empty(context_files_section(sources.context_files));
    // The skill tool's guidance rides in the skills slot, not here. The
    // tool block is every other tool's guidance plus the reserved-arguments
    // footer; when the skill tool was the only guided tool the footer still
    // rides on its own, since it describes every tool, not one.
    let (tool_guidance, reserved_arguments) = tool_sections(sources);
    let skills = skills_slot(sources);
    let (date, cwd) = if sources.bare_system_prompt {
        (None, None)
    } else {
        (Some(date_section()), Some(cwd_section(sources.cwd)))
    };
    // The contract is only built for a self-editing session; a template
    // that places the slot on a non-self-editing session would render
    // nothing there, which the detection render prevents by construction.
    let self_edit = sources
        .self_edit
        .then(|| self_edit_contract(sources.cwd).ok())
        .flatten();

    SystemPromptSlots {
        static_section,
        self_edit,
        persona,
        context_files,
        tool_guidance,
        skills,
        reserved_arguments,
        date,
        cwd,
    }
}

/// The tool sections: every non-skill tool's guidance blocks, and the
/// reserved-arguments footer.
///
/// The footer rides whenever any tool has guidance or the skill tool is
/// present — it describes every tool, not one — so a session whose only
/// guided tool is `skill` keeps it. The template places the skills slot
/// between the two, which is the order the tool block always had.
#[must_use]
fn tool_sections(sources: &SlotSources<'_>) -> (Option<String>, Option<String>) {
    let without_skill: std::collections::BTreeMap<String, ToolDefinition> = sources
        .filtered_tools
        .iter()
        .filter(|(name, _)| name.as_str() != SKILL_TOOL_NAME)
        .map(|(name, def)| (name.clone(), def.clone()))
        .collect();
    let tool_guidance = build_tool_context_block(&without_skill)
        .map(|block| block.replace(&reserved_arguments_block(), ""))
        .map(|block| block.trim_end().to_owned());
    let any_guidance = sources
        .filtered_tools
        .values()
        .any(|def| !def.prompt_guidelines.is_empty());
    let reserved_arguments = any_guidance.then(reserved_arguments_block);
    (tool_guidance, reserved_arguments)
}

fn reserved_arguments_block() -> String {
    jinn_llm_support::tool_prompt::reserved_arguments_block()
}

/// The skills slot: the `skill` tool's guidance block with the catalog as
/// its last part, present only when the `skill` tool survived the filter.
///
/// The block is one `<tool_guidance name="skill">` whose lines are the
/// tool's guidance sentences then the `<available_skills>` catalog — the
/// same bytes the tool block carried before skills became their own slot.
/// The list and the tool are one capability: a catalog with no tool to
/// load from is an unactionable list, so the slot follows the tool.
#[must_use]
fn skills_slot(sources: &SlotSources<'_>) -> Option<String> {
    let skill_tool = sources.filtered_tools.get(SKILL_TOOL_NAME)?;
    let catalog = format_skills_for_prompt(&sources.skills, sources.loaded_skills);
    let mut guidelines = skill_tool.prompt_guidelines.clone();
    if !catalog.is_empty() {
        guidelines.push(catalog);
    }
    (!guidelines.is_empty()).then(|| tool_guidance_block(SKILL_TOOL_NAME, &guidelines))
}

fn non_empty(section: String) -> Option<String> {
    (!section.is_empty()).then_some(section)
}
