//! The template directory scan and the self-edit detection render.
//!
//! A template is a `.j2` file directly under `system-templates/`; its file
//! stem is its name. The scan reads every file and, for each, renders it
//! with every slot filled with a marker and records whether the self-edit
//! marker appears in the output — that is what "this template self-edits"
//! means, and it is the only thing that sets the flag. A template that
//! fails to render is still listed, marked not self-editing: a user mid-edit
//! keeps a session that runs.

use jinn_system_templates_msg::SystemTemplate;
use marked_path::{Absolute, MarkedPathAccess, MarkedPathBuf};

/// The file extension a system template wears.
pub const TEMPLATE_EXTENSION: &str = "j2";

/// The marker every slot is filled with for the detection render, keyed by
/// slot name so a template that places one slot cannot be satisfied by
/// another's output.
fn marker(slot: &str) -> String {
    format!("<<slot:{slot}>>")
}

/// The self-edit slot's marker, which [`detect_self_edit`] looks for.
#[must_use]
pub fn self_edit_marker() -> String {
    marker("self_edit")
}

/// Scans `dir` for templates, sorted by name, each with its self-edit flag.
#[must_use]
pub fn scan(dir: &MarkedPathBuf<Absolute>) -> Vec<SystemTemplate> {
    let Ok(entries) = std::fs::read_dir(dir.as_path()) else {
        return Vec::new();
    };
    let mut templates: Vec<SystemTemplate> = entries
        .flatten()
        .filter_map(|entry| load(&entry.path()))
        .collect();
    templates.sort_by(|a, b| a.name.cmp(&b.name));
    templates
}

/// One template file, or `None` when the path is not a template.
fn load(path: &std::path::Path) -> Option<SystemTemplate> {
    let stem = path.file_stem()?.to_str()?.to_owned();
    if path.extension().is_none_or(|ext| ext != TEMPLATE_EXTENSION) {
        return None;
    }
    let source = std::fs::read_to_string(path).ok()?;
    Some(SystemTemplate {
        name: stem,
        self_edit: detect_self_edit(&source),
        source,
    })
}

/// Whether rendering `source` emits the self-edit slot.
///
/// The render is the real one — same engine, same locked-down config — so
/// a slot inside `{% if %}`, a slot a comment mentions, and a slot a user
/// renamed all resolve the way the session's prompt would. A template that
/// fails to render does not self-edit.
#[must_use]
pub fn detect_self_edit(source: &str) -> bool {
    let slots = jinn_context_assembly::render::SystemPromptSlots {
        static_section: Some(marker("static_section")),
        self_edit: Some(self_edit_marker()),
        persona: Some(marker("persona")),
        context_files: Some(marker("context_files")),
        tool_guidance: Some(marker("tool_guidance")),
        skills: Some(marker("skills")),
        reserved_arguments: Some(marker("reserved_arguments")),
        date: Some(marker("date")),
        cwd: Some(marker("cwd")),
    };
    jinn_context_assembly::render::render_system_prompt(source, &slots)
        .is_ok_and(|out| out.contains(&self_edit_marker()))
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use super::*;
    use marked_path::MarkedPathAccess;

    fn write_template(dir: &MarkedPathBuf<Absolute>, file: &str, body: &str) {
        std::fs::create_dir_all(dir.as_path()).expect("mkdir");
        let path = dir.join(file).expect("typed parent joins a bare name");
        std::fs::write(path.as_path(), body).expect("write template");
    }

    #[rstest::rstest]
    #[test]
    fn scan_lists_templates_sorted_by_name() {
        // Given a directory with templates written out of name order.
        let dir = jinn_testutil::tempdir();
        write_template(&dir.path, "_zeta.j2", "{{ cwd }}");
        write_template(&dir.path, "_alpha.j2", "{{ cwd }}");

        // When scanning.
        let names = scan(&dir.path)
            .into_iter()
            .map(|t| t.name)
            .collect::<Vec<_>>();

        // Then they are name-sorted.
        assert_eq!(names, vec!["_alpha".to_owned(), "_zeta".to_owned()]);
    }

    #[rstest::rstest]
    #[test]
    fn scan_ignores_files_without_the_template_extension() {
        // Given a directory holding a template and a stray file.
        let dir = jinn_testutil::tempdir();
        write_template(&dir.path, "_behavioral.j2", "{{ cwd }}");
        write_template(&dir.path, "notes.txt", "{{ cwd }}");

        // When scanning.
        let names = scan(&dir.path)
            .into_iter()
            .map(|t| t.name)
            .collect::<Vec<_>>();

        // Then only the template is listed.
        assert_eq!(names, vec!["_behavioral".to_owned()]);
    }

    #[rstest::rstest]
    #[test]
    fn scan_of_a_missing_directory_yields_nothing() {
        // Given a directory that does not exist.
        let dir = jinn_testutil::volume_root()
            .join_all(["no", "such", "dir"])
            .expect("name joins keep the root absolute");

        // When scanning.
        // Then nothing is listed and nothing panics.
        assert_eq!(scan(&dir), Vec::<SystemTemplate>::new());
    }

    #[rstest::rstest]
    #[test]
    fn a_template_that_renders_the_self_edit_slot_is_marked_self_editing() {
        // Given a template that places the self-edit slot.
        let source = "{% if self_edit %}\n{{ self_edit }}\n{% endif %}";

        // When detecting.
        // Then it self-edits.
        assert!(detect_self_edit(source));
    }

    #[rstest::rstest]
    #[test]
    fn a_template_without_the_self_edit_slot_does_not_self_edit() {
        // Given a template that places only other slots.
        let source = "{% if persona %}\n{{ persona }}\n{% endif %}";

        // When detecting.
        // Then it does not self-edit.
        assert!(!detect_self_edit(source));
    }

    #[rstest::rstest]
    #[test]
    fn a_commented_out_self_edit_slot_does_not_self_edit() {
        // Given a template that mentions the slot only in a comment.
        let source = "{# {{ self_edit }} #}\n{% if persona %}\n{{ persona }}\n{% endif %}";

        // When detecting.
        // Then it does not self-edit.
        assert!(!detect_self_edit(source));
    }

    #[rstest::rstest]
    #[test]
    fn a_self_edit_slot_inside_an_if_block_still_detects() {
        // Given a template guarding the slot behind its own conditional.
        let source = "{% if self_edit %}\n{{ self_edit }}\n\n{% endif %}{% if cwd %}\n{{ cwd }}\n{% endif %}";

        // When detecting with every slot filled.
        // Then it self-edits — the guard is satisfied by the detection render.
        assert!(detect_self_edit(source));
    }

    #[rstest::rstest]
    #[test]
    fn a_template_that_fails_to_render_does_not_self_edit() {
        // Given a template that names a slot that does not exist.
        let source = "{{ person }}";

        // When detecting.
        // Then it is listed as not self-editing, not an error.
        assert!(!detect_self_edit(source));
    }
}
