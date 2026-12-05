//! The system-templates slice's crossing contracts and shared vocabulary.
//!
//! The system prompt is a template over eight optional string slots; which
//! template renders is a per-session choice. This crate holds the template
//! catalog cell, the picker's state and scope, and the one command that
//! changes a session's selection. The implementation crate scans the
//! directory and renders the picker; readers — the assembler, the session
//! actor, the sidebar — import only this crate.

mod command;
mod event;
mod picker_scope;
pub mod picker_state;
pub mod template_state;

pub use command::SetSystemTemplate;
pub use event::SystemTemplatesLoaded;
pub use picker_scope::system_template_picker_scope;
pub use picker_state::{
    RESULTS_VIEWPORT_FALLBACK, SystemTemplateEntry, SystemTemplatePickerState,
    system_template_picker_slot,
};
pub use template_state::{
    DEFAULT_SYSTEM_TEMPLATE, SystemTemplate, SystemTemplates, TemplateFrontmatter,
    TemplateParseError, split_template, system_templates_slot, template_body,
};

#[cfg(test)]
mod tests {
    use super::*;
    use trouper::schema::{Schema, SchemaKind};

    #[rstest::rstest]
    #[test]
    fn crossing_schema_contract_is_stable() {
        // Given the canonical system-template crossing contracts.
        // When reading their schema definitions.
        let event = <SystemTemplatesLoaded as Schema>::schema_def();
        let command = <SetSystemTemplate as Schema>::schema_def();

        // Then the names and kinds are stable.
        assert_eq!(event.name, "SystemTemplatesLoaded");
        assert!(matches!(event.kind, SchemaKind::Event));
        assert_eq!(command.name, "SetSystemTemplate");
        assert!(matches!(command.kind, SchemaKind::Command));
    }
}
