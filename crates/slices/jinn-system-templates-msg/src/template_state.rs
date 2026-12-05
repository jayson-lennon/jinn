//! The system-templates slice's shared cell vocabulary.
//!
//! [`SystemTemplates`] is the catalog of templates the scan found, each
//! carrying whether it renders the self-edit slot. The cell is the single
//! source of that fact: a session never stores "am I self-editing?" — the
//! helper reads the session's template name and asks this cell, every time.

use jinn_slices::SlotKey;

/// The template a session renders when its selection does not resolve.
pub const DEFAULT_SYSTEM_TEMPLATE: &str = "behavioral";

/// One system-prompt template, as the scan found it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SystemTemplate {
    /// The frontmatter `name`, which is also the name a session selects.
    /// The filename is storage only.
    pub name: String,
    /// The frontmatter description, shown in the picker under the name.
    pub description: String,
    /// The template source: everything after the closing `+++`.
    pub source: String,
    /// Whether rendering this template emits the self-edit slot. A session
    /// on this template self-edits; the detection render is the only thing
    /// that sets this.
    pub self_edit: bool,
}

/// The system-templates slice's cell payload.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct SystemTemplates {
    /// The scanned templates, sorted by name.
    pub templates: Vec<SystemTemplate>,
}

impl SystemTemplates {
    /// Builds a catalog from the scanned templates.
    #[must_use]
    pub fn new(templates: Vec<SystemTemplate>) -> Self {
        Self { templates }
    }

    /// Replaces the catalog with a freshly scanned set.
    pub fn replace_templates(&mut self, templates: Vec<SystemTemplate>) {
        self.templates = templates;
    }

    /// Looks up one template by name, through the legacy spellings.
    #[must_use]
    pub fn template(&self, name: &str) -> Option<&SystemTemplate> {
        let canonical = canonical_name(name);
        self.templates.iter().find(|t| t.name == canonical)
    }

    /// The template a session's selection resolves to: the named one when
    /// it exists, else the default.
    ///
    /// A name that stopped resolving (file deleted, renamed) lands on the
    /// default rather than on nothing, so a session never goes without a
    /// prompt. A catalog that lacks even the default yields `None`, which
    /// only a failed scan produces.
    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<&SystemTemplate> {
        self.template(name)
            .or_else(|| self.template(DEFAULT_SYSTEM_TEMPLATE))
    }

    /// The name `name` resolves to: itself, or the default it fell back to.
    ///
    /// What the sidebar shows and what a rewritten session stores, so a
    /// dangling name never survives a scan.
    #[must_use]
    pub fn normalize_name(&self, name: &str) -> String {
        self.resolve(name)
            .map_or_else(|| name.to_owned(), |t| t.name.clone())
    }
}

/// A template file's frontmatter: `+++` TOML with `name` and `description`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct TemplateFrontmatter {
    /// The template's identity; the filename is storage only.
    pub name: String,
    /// Shown in the picker under the name.
    pub description: String,
}

/// Splits a template file into its frontmatter and body, the way a persona
/// is split: the file opens with `+++`, the block closes with `+++`, and
/// the body follows. `Ok(None)` is a file with no frontmatter at all.
///
/// # Errors
///
/// Returns an error when the `+++` block never closes or its TOML is
/// invalid or lacks `name` or `description`.
pub fn split_template(
    content: &str,
) -> Result<Option<(TemplateFrontmatter, String)>, error_stack::Report<TemplateParseError>> {
    use error_stack::ResultExt as _;
    let trimmed = content.trim_start();
    let Some(after_open) = trimmed.strip_prefix("+++") else {
        return Ok(None);
    };
    let Some((frontmatter_str, body_rest)) = after_open.split_once("\n+++") else {
        return Err(error_stack::Report::new(TemplateParseError::Frontmatter)
            .attach("missing closing +++ frontmatter delimiter"));
    };
    let frontmatter: TemplateFrontmatter =
        toml::from_str(frontmatter_str.trim()).change_context(TemplateParseError::Parse)?;
    let body = body_rest.trim_start_matches('\n').trim_end().to_owned();
    Ok(Some((frontmatter, body)))
}

/// The body of a template file known to carry frontmatter, such as the
/// compiled-in shipped templates. A file without frontmatter is its own
/// body; a malformed block is too, so a broken shipped file still renders
/// something rather than nothing.
#[must_use]
pub fn template_body(content: &str) -> String {
    split_template(content)
        .ok()
        .flatten()
        .map_or_else(|| content.trim().to_owned(), |(_, body)| body)
}

/// Why a template file could not be read as a template.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub enum TemplateParseError {
    /// The `+++` block never closes.
    Frontmatter,
    /// The block is not valid TOML, or lacks `name` or `description`.
    Parse,
}

/// The current spelling of a template name. The two shipped templates were
/// once `_behavioral` and `_freehand`; a profile saved then still names them
/// that way, and resolves to the renamed template rather than to nothing.
#[must_use]
pub fn canonical_name(name: &str) -> &str {
    match name {
        "_behavioral" => "behavioral",
        "_freehand" => "freehand",
        other => other,
    }
}

/// The slot key the system-templates slice's cell lives under.
#[must_use]
pub fn system_templates_slot() -> SlotKey {
    SlotKey::builtin("system-template", "entries")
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

    fn template_named(name: &str, self_edit: bool) -> SystemTemplate {
        SystemTemplate {
            name: name.to_owned(),
            description: String::new(),
            source: String::new(),
            self_edit,
        }
    }

    fn catalog(names: &[(&str, bool)]) -> SystemTemplates {
        SystemTemplates::new(
            names
                .iter()
                .map(|(name, self_edit)| template_named(name, *self_edit))
                .collect(),
        )
    }

    #[rstest::rstest]
    #[case::behavioral("_behavioral", "behavioral")]
    #[case::freehand("_freehand", "freehand")]
    fn a_legacy_underscored_name_resolves_to_the_renamed_template(
        #[case] stored: &str,
        #[case] renamed: &str,
    ) {
        // Given a catalog holding the renamed templates, as a profile saved
        // before the rename names the old ones.
        let cell = catalog(&[("behavioral", false), ("freehand", true)]);

        // When resolving the stored name.
        let resolved = cell.resolve(stored);

        // Then it lands on the renamed template, so the session keeps its mode.
        assert_eq!(resolved.map(|t| t.name.as_str()), Some(renamed));
    }

    #[rstest::rstest]
    #[test]
    fn normalizing_a_legacy_name_stores_the_renamed_one() {
        // Given a catalog holding the renamed templates.
        let cell = catalog(&[("behavioral", false), ("freehand", true)]);

        // When normalizing the stored name, as a rewrite after a scan would.
        // Then the rewritten name is the renamed one.
        assert_eq!(cell.normalize_name("_freehand"), "freehand");
    }

    #[rstest::rstest]
    #[test]
    fn resolve_returns_the_named_template() {
        // Given a catalog holding the name.
        let templates = catalog(&[(DEFAULT_SYSTEM_TEMPLATE, false), ("freehand", true)]);

        // When resolving it.
        let resolved = templates.resolve("freehand");

        // Then it is the named template.
        assert_eq!(resolved.map(|t| t.name.as_str()), Some("freehand"));
    }

    #[rstest::rstest]
    #[test]
    fn resolve_falls_back_to_the_default_for_an_unknown_name() {
        // Given a catalog without the name.
        let templates = catalog(&[(DEFAULT_SYSTEM_TEMPLATE, false)]);

        // When resolving it.
        let resolved = templates.resolve("_gone");

        // Then the default is the resolution.
        assert_eq!(
            resolved.map(|t| t.name.as_str()),
            Some(DEFAULT_SYSTEM_TEMPLATE)
        );
    }

    #[rstest::rstest]
    #[test]
    fn resolve_is_none_when_even_the_default_is_absent() {
        // Given a catalog without the default.
        let templates = catalog(&[("_only", false)]);

        // When resolving a name the catalog does not hold.
        // Then nothing resolves — the fallback is the default, not "any template".
        assert!(templates.resolve("_gone").is_none());
    }

    #[rstest::rstest]
    #[test]
    fn normalize_name_keeps_a_present_name() {
        // Given a catalog holding the name.
        let templates = catalog(&[(DEFAULT_SYSTEM_TEMPLATE, false), ("freehand", true)]);

        // When normalizing it.
        // Then it is unchanged.
        assert_eq!(templates.normalize_name("freehand"), "freehand");
    }

    #[rstest::rstest]
    #[test]
    fn normalize_name_rewrites_an_absent_name_to_the_default() {
        // Given a catalog holding the default but not the name.
        let templates = catalog(&[(DEFAULT_SYSTEM_TEMPLATE, false)]);

        // When normalizing the absent name.
        // Then the default comes back.
        assert_eq!(templates.normalize_name("_gone"), DEFAULT_SYSTEM_TEMPLATE);
    }

    #[rstest::rstest]
    #[test]
    fn normalize_name_passes_through_when_nothing_resolves() {
        // Given an empty catalog.
        let templates = catalog(&[]);

        // When normalizing any name.
        // Then it survives unchanged.
        assert_eq!(templates.normalize_name("_gone"), "_gone");
    }
}
