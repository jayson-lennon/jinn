//! The template directory scan and the self-edit detection render.
//!
//! A template is a `.j2` file directly under `system-templates/` opening
//! with `+++` TOML frontmatter (`name`, `description`) — a persona's shape,
//! with the frontmatter `name` as the identity. The scan reads every file
//! and, for each, renders it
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
///
/// A template's identity is its frontmatter `name`, as a persona's is; the
/// filename is storage. Two files declaring one name keep the later
/// filename's template — persona's rule — so the scan walks the directory
/// in filename order and lets the later file overwrite the earlier.
#[must_use]
pub fn scan(dir: &MarkedPathBuf<Absolute>) -> Vec<SystemTemplate> {
    let Ok(entries) = std::fs::read_dir(dir.as_path()) else {
        return Vec::new();
    };
    let mut paths: Vec<MarkedPathBuf<Absolute>> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == TEMPLATE_EXTENSION)
        })
        .filter_map(|path| MarkedPathBuf::<Absolute>::new(&path).ok())
        .collect();
    paths.sort();
    let by_name: std::collections::BTreeMap<String, SystemTemplate> = paths
        .iter()
        .map(MarkedPathBuf::as_path)
        .filter_map(load)
        .map(|template| (template.name.clone(), template))
        .collect();
    by_name.into_values().collect()
}

/// One template file, or `None` (with a warning naming the file) when it is
/// not a template: unreadable, without frontmatter, or malformed. A broken
/// file never takes its neighbours down — a user mid-edit keeps a session
/// that runs.
fn load(path: &std::path::Path) -> Option<SystemTemplate> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed = jinn_system_templates_msg::split_template(&text).inspect_err(|error| {
        tracing::warn!(
            file = %path.display(),
            error = %error,
            "skipping system template"
        );
    });
    let Some((frontmatter, source)) = parsed.ok()? else {
        tracing::warn!(
            file = %path.display(),
            "skipping system template without +++ frontmatter"
        );
        return None;
    };
    Some(SystemTemplate {
        name: frontmatter.name,
        description: frontmatter.description,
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
        write_file(
            dir,
            file,
            &frontmatter(&body_to_name(file), "a template", body),
        );
    }

    fn body_to_name(file: &str) -> String {
        file.trim_end_matches(".j2").to_owned()
    }

    fn frontmatter(name: &str, description: &str, body: &str) -> String {
        format!("+++\nname = \"{name}\"\ndescription = \"{description}\"\n+++\n{body}")
    }

    fn write_file(dir: &MarkedPathBuf<Absolute>, file: &str, content: &str) {
        std::fs::create_dir_all(dir.as_path()).expect("mkdir");
        let path = dir.join(file).expect("typed parent joins a bare name");
        std::fs::write(path.as_path(), content).expect("write file");
    }

    fn named(templates: Vec<SystemTemplate>) -> Vec<String> {
        templates.into_iter().map(|t| t.name).collect()
    }

    #[rstest::rstest]
    #[test]
    fn scan_lists_templates_sorted_by_name() {
        // Given a directory with templates written out of name order.
        let dir = jinn_testutil::tempdir();
        write_template(&dir.path, "z.j2", "{{ cwd }}");
        write_template(&dir.path, "a.j2", "{{ cwd }}");

        // When scanning.
        // Then they are sorted by frontmatter name.
        assert_eq!(named(scan(&dir.path)), vec!["a".to_owned(), "z".to_owned()]);
    }

    #[rstest::rstest]
    #[test]
    fn scan_ignores_files_without_the_template_extension() {
        // Given a directory holding a template and a stray file.
        let dir = jinn_testutil::tempdir();
        write_template(&dir.path, "behavioral.j2", "{{ cwd }}");
        write_file(&dir.path, "notes.txt", "{{ cwd }}");

        // When scanning.
        // Then only the template is listed.
        assert_eq!(named(scan(&dir.path)), vec!["behavioral".to_owned()]);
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
    fn the_frontmatter_name_is_the_identity_not_the_file_name() {
        // Given a file whose stem disagrees with its frontmatter name.
        let dir = jinn_testutil::tempdir();
        write_file(
            &dir.path,
            "sloppy-name.j2",
            &frontmatter("tidy", "d", "{{ cwd }}"),
        );

        // When scanning.
        // Then the template is named by its frontmatter.
        assert_eq!(named(scan(&dir.path)), vec!["tidy".to_owned()]);
    }

    #[rstest::rstest]
    #[test]
    fn a_file_without_frontmatter_is_skipped() {
        // Given a directory holding a bare template with no `+++` block.
        let dir = jinn_testutil::tempdir();
        write_file(&dir.path, "bare.j2", "{{ cwd }}");

        // When scanning.
        // Then it is not listed.
        assert_eq!(scan(&dir.path), Vec::<SystemTemplate>::new());
    }

    #[rstest::rstest]
    #[case::name("name = \"x\"\n", "a")]
    #[case::description("description = \"d\"\n", "b")]
    fn a_file_missing_a_frontmatter_key_is_skipped(#[case] keys: &str, #[case] file: &str) {
        // Given a file with frontmatter that lacks one required key.
        let dir = jinn_testutil::tempdir();
        write_file(
            &dir.path,
            &format!("{file}.j2"),
            &format!("+++\n{keys}+++\n{{{{ cwd }}}}"),
        );

        // When scanning.
        // Then it is skipped, and the scan does not fail.
        assert_eq!(scan(&dir.path), Vec::<SystemTemplate>::new());
    }

    #[rstest::rstest]
    #[test]
    fn same_name_templates_keep_the_later_file_names_template() {
        // Given two files declaring one name, in filename order a then b.
        let dir = jinn_testutil::tempdir();
        write_file(
            &dir.path,
            "a-first.j2",
            &frontmatter("dup", "first", "{{ persona }}"),
        );
        write_file(
            &dir.path,
            "b-second.j2",
            &frontmatter("dup", "second", "{{ cwd }}"),
        );

        // When scanning.
        let templates = scan(&dir.path);

        // Then one template remains, the later filename's.
        assert_eq!(named(templates.clone()), vec!["dup".to_owned()]);
        assert_eq!(templates[0].description, "second");
    }

    #[rstest::rstest]
    #[test]
    fn a_template_with_frontmatter_and_no_body_is_a_valid_empty_template() {
        // Given a file that is nothing but its frontmatter — the shipped
        // `empty` template's shape.
        let dir = jinn_testutil::tempdir();
        write_file(&dir.path, "empty.j2", &frontmatter("empty", "nothing", ""));

        // When scanning.
        let templates = scan(&dir.path);

        // Then it loads, with an empty body that does not self-edit.
        let [template] = <Vec<SystemTemplate> as TryInto<[SystemTemplate; 1]>>::try_into(templates)
            .expect("exactly one template loads");
        assert_eq!(template.name, "empty");
        assert_eq!(template.source, String::new());
        assert!(!template.self_edit);
    }

    #[rstest::rstest]
    #[test]
    fn the_stored_source_is_the_body_after_the_frontmatter() {
        // Given a template with frontmatter.
        let dir = jinn_testutil::tempdir();
        write_template(&dir.path, "behavioral.j2", "{{ cwd }}");

        // When scanning.
        let source = scan(&dir.path)[0].source.clone();

        // Then the source carries no `+++` and no frontmatter keys.
        assert!(!source.contains("+++"));
        assert!(!source.contains("name ="));
        assert!(source.contains("{{ cwd }}"));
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
