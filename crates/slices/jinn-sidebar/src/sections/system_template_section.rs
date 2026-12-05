//! The sidebar's System Template section: one row naming the active
//! session's system template.
//!
//! Modeled on the Persona section — a header, a blank line, one entry, a
//! trailing gap — and drawn first in the column, since which template a
//! session renders governs everything below it. The row reads the session's
//! own selection, so switching sessions updates it immediately.

use crate::sections::section_trait::{
    EnterFrom, SectionNavResult, SidebarIntent, SidebarSection, SidebarSectionId,
};
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::protocol::IntentResult;
use jinn_slices::DrawContext;
use jinn_slices::route::ScopeSignal;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

pub use jinn_sidebar_msg::SystemTemplateSectionState;

/// The prefix a self-editing template's row carries before its name.
const EDIT_PREFIX: &str = "[EDIT] ";

/// Navigate within the system-template section.
///
/// The section has a single entry, so any directional move exhausts immediately.
/// The section does NOT modify its cursor - the sidebar decides what to do.
pub fn navigate(intent: &SidebarIntent, _state: &mut AppState) -> SectionNavResult {
    match intent {
        SidebarIntent::MoveDown | SidebarIntent::MoveUp => SectionNavResult::Exhausted,
        SidebarIntent::Action(_) => SectionNavResult::Moved,
    }
}

/// Place the cursor on this section from a given direction.
/// `c` in the section: open the system-template picker. Answers only when
/// this section is the focused one, since every section binds the same key.
pub fn handle_sidebar_system_template_edit(state: &mut AppState) -> IntentResult {
    if !matches!(
        state.frontend.sidebar_section(),
        Some(jinn_sidebar_msg::SidebarSectionId::SystemTemplate)
    ) {
        return IntentResult::empty();
    }
    IntentResult::empty().with_scope_signal(ScopeSignal::Push(
        jinn_system_templates_msg::system_template_picker_scope(),
    ))
}

pub fn receive_cursor(state: &mut AppState, _enter_from: EnterFrom) {
    state
        .frontend
        .update_sections(|s| s.system_template.cursor = Some(0));
}

/// The system-template sidebar section.
///
/// Renders the active session's template as a single selectable entry.
#[derive(Debug)]
pub struct SystemTemplateSection;

impl SidebarSection for SystemTemplateSection {
    fn id(&self) -> SidebarSectionId {
        jinn_sidebar_msg::SidebarSectionId::SystemTemplate
    }

    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        skip_rows: u16,
        ctx: &dyn DrawContext<jinn_kernel::common::app_state::AppState>,
    ) {
        let state = ctx.state();
        let sidebar_focused = state.frontend.is_sidebar();
        let section_focused = sidebar_focused
            && matches!(
                state.frontend.sidebar_section(),
                Some(jinn_sidebar_msg::SidebarSectionId::SystemTemplate)
            );
        let theme = &state.frontend.theme;

        let is_selected = section_focused
            && state
                .frontend
                .with_sections(|s| s.system_template.cursor.is_some(), || false);

        // Read the template from the active session, not the catalog: the
        // row shows what this session renders, which can differ per session.
        // A name the catalog no longer holds resolves to the default, so the
        // row never shows a template that cannot render.
        let template_name = state.active_session().profile().system_template.clone();
        // Whether the session's template self-edits, read from the catalog
        // cell the way the picker reads it — never stored on the session.
        let self_edits = state
            .frontend
            .slices()
            .and_then(|slices| {
                slices.reader::<jinn_system_templates_msg::SystemTemplates>(
                    &jinn_system_templates_msg::system_templates_slot(),
                )
            })
            .is_some_and(|cell| {
                cell.read()
                    .resolve(&template_name)
                    .is_some_and(|template| template.self_edit)
            });

        let lines = {
            let mut lines = Vec::new();
            // Header.
            lines.push(Line::from(vec![Span::styled(
                " System Template",
                Style::default()
                    .fg(theme.primary_text)
                    .add_modifier(Modifier::BOLD),
            )]));
            // Blank separator.
            lines.push(Line::from(""));
            // Entry line. Content is shifted one column right of the header:
            // gutter(1), gap(1), then the name. Selection is the shared
            // full-width band; the pad carries the band to the row's last
            // cell, since `Paragraph` does not extend a line's style past
            // the last grapheme.
            let entry_line = {
                // `[EDIT] ` leads the name when the template self-edits, in
                // the streaming cyan that keys the whole self-edit
                // vocabulary. It counts against the width budget.
                let prefix = if self_edits { EDIT_PREFIX } else { "" };
                let content_width = 3 + prefix.chars().count() + template_name.chars().count();
                let mut spans = vec![
                    crate::sections::session_row_style::gutter_span(theme),
                    crate::sections::session_row_style::gutter_span(theme),
                ];
                if self_edits {
                    spans.push(Span::styled(
                        EDIT_PREFIX,
                        Style::default().fg(theme.streaming),
                    ));
                }
                spans.push(Span::raw(template_name));
                if is_selected {
                    spans.push(crate::sections::session_row_style::band_pad(
                        content_width,
                        usize::from(area.width),
                        theme,
                    ));
                }
                let name = Line::from(spans);
                if is_selected {
                    name.style(crate::sections::session_row_style::selected_row_style(
                        theme,
                    ))
                } else {
                    name
                }
            };
            lines.push(entry_line);
            lines
        };

        let widget = Paragraph::new(lines)
            .block(Block::default().borders(Borders::NONE))
            .scroll((skip_rows, 0));
        frame.render_widget(widget, area);
    }

    fn content_height(
        &mut self,
        _ctx: &dyn DrawContext<jinn_kernel::common::app_state::AppState>,
    ) -> u16 {
        // Header(1) + blank(1) + entry(1) + trailing gap(1) = 4.
        4
    }
}

/// Computes the system-template section content height from state.
///
/// Mirrors [`SystemTemplateSection::content_height`] so the task list preview popup
/// can determine where the task list section starts without needing the
/// section instance.
///
/// [`SystemTemplateSection::content_height`]: SystemTemplateSection::content_height
#[must_use]
pub fn system_template_section_content_height(_state: &AppState) -> u16 {
    // Header(1) + blank(1) + entry(1) + trailing gap(1) = 4.
    4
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
    use super::{SystemTemplateSection, navigate, receive_cursor};
    use crate::sections::section_trait::{
        EnterFrom, SectionNavResult, SidebarIntent, SidebarSection,
    };
    use jinn_kernel::KernelIntent;
    use jinn_kernel::common::app_state::AppState;

    use jinn_kernel::common::render_test::{render_draw, with_render_ctx};

    #[rstest::rstest]
    fn section_id_is_system_template() {
        // Given a SystemTemplateSection.
        let section = SystemTemplateSection;

        // When asking for its ID.
        // Then it returns SystemTemplate.
        assert_eq!(
            section.id(),
            jinn_sidebar_msg::SidebarSectionId::SystemTemplate
        );
    }

    #[rstest::rstest]
    fn content_height_is_four_with_a_selected_template() {
        // Given a section and state whose session names a template.
        let mut section = SystemTemplateSection;
        let state = AppState::default_with_scope_focus();

        // When asking for content height.
        let slices = jinn_slices::Slices::new();
        let height = with_render_ctx(&state, &slices, |ctx| section.content_height(ctx));

        // Then it returns 4 (header + blank + entry + trailing gap).
        assert_eq!(height, 4);
    }

    #[rstest::rstest]
    fn content_height_is_four_with_the_default_template() {
        // Given a section and state on the default template.
        let mut section = SystemTemplateSection;
        let state = AppState::default_with_scope_focus();

        // When asking for content height.
        let slices = jinn_slices::Slices::new();
        let height = with_render_ctx(&state, &slices, |ctx| section.content_height(ctx));

        // Then it returns 4 (consistent layout).
        assert_eq!(height, 4);
    }

    #[rstest::rstest]
    fn navigate_returns_exhausted_for_move_down() {
        // Given default app state.
        let mut state = AppState::default_with_scope_focus();

        // When navigating down.
        let result = navigate(&SidebarIntent::MoveDown, &mut state);

        // Then the result is Exhausted (single-entry section).
        assert_eq!(result, SectionNavResult::Exhausted);
    }

    #[rstest::rstest]
    fn navigate_returns_exhausted_for_move_up() {
        // Given default app state.
        let mut state = AppState::default_with_scope_focus();

        // When navigating up.
        let result = navigate(&SidebarIntent::MoveUp, &mut state);

        // Then the result is Exhausted (single-entry section).
        assert_eq!(result, SectionNavResult::Exhausted);
    }

    #[rstest::rstest]
    fn navigate_returns_moved_for_action() {
        // Given default app state.
        let mut state = AppState::default_with_scope_focus();

        // When navigating with an action intent.
        let result = navigate(&SidebarIntent::Action(KernelIntent::Quit), &mut state);

        // Then the result is Moved.
        assert_eq!(result, SectionNavResult::Moved);
    }

    #[rstest::rstest]
    fn receive_cursor_sets_cursor_to_some_zero() {
        // Given default app state (cursor is None).
        let mut state = AppState::default_with_scope_focus();

        // When receiving the cursor from the top.
        receive_cursor(&mut state, EnterFrom::Top);

        // Then the system-template section cursor is set to Some(0).
        assert_eq!(
            state
                .frontend
                .with_sections(|s| s.system_template.cursor, || None),
            Some(0)
        );
    }

    fn render_rows(
        section: &mut SystemTemplateSection,
        state: &AppState,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        let terminal = render_draw(state, width, height, |frame, area, frame_ctx| {
            section.render(frame, area, 0, frame_ctx);
        });
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| {
                        buffer
                            .cell((x, y))
                            .map_or(" ", ratatui::buffer::Cell::symbol)
                    })
                    .collect()
            })
            .collect()
    }

    #[rstest::rstest]
    fn render_shows_system_template_header() {
        // Given a SystemTemplateSection.
        let mut section = SystemTemplateSection;
        let state = AppState::default_with_scope_focus();

        // When rendering.
        let rows = render_rows(&mut section, &state, 30, 5);

        // Then the first row contains "System Template".
        assert!(rows[0].contains("System Template"));
    }

    #[rstest::rstest]
    fn render_shows_session_template_name() {
        // Given a section with a session on a non-default template.
        let mut section = SystemTemplateSection;
        let mut state = AppState::default_with_scope_focus();
        state.active_session_mut().profile_mut().system_template = "freehand".to_owned();

        // When rendering.
        let rows = render_rows(&mut section, &state, 40, 5);

        // Then the entry row contains the session's template name.
        let combined = rows.join("\n");
        assert!(
            combined.contains("freehand"),
            "should contain 'freehand', got: {combined}"
        );
    }

    /// A state whose frontend carries a catalog cell holding one template
    /// that self-edits, so the row's `[EDIT]` prefix is observable.
    fn state_with_catalog(self_edit: bool) -> AppState {
        // The default state already carries a fully registered slice
        // registry; seed THAT one — a second `attach_slices` is ignored.
        let mut state = AppState::default_with_scope_focus();
        state
            .frontend
            .slices()
            .and_then(|slices| {
                slices.reader::<jinn_system_templates_msg::SystemTemplates>(
                    &jinn_system_templates_msg::system_templates_slot(),
                )
            })
            .expect("the catalog registers the template cell")
            .update(|cell| {
                cell.replace_templates(vec![jinn_system_templates_msg::SystemTemplate {
                    name: "freehand".to_owned(),
                    description: String::new(),
                    source: String::new(),
                    self_edit,
                }]);
            });
        state.active_session_mut().profile_mut().system_template = "freehand".to_owned();
        state
    }

    #[rstest::rstest]
    fn render_prefixes_a_self_editing_template_with_edit() {
        // Given a session on a template the catalog marks self-editing.
        let mut section = SystemTemplateSection;
        let state = state_with_catalog(true);

        // When rendering.
        let rows = render_rows(&mut section, &state, 40, 5);

        // Then the entry row reads `[EDIT] freehand`.
        let combined = rows.join("\n");
        assert!(
            combined.contains("[EDIT] freehand"),
            "should contain '[EDIT] freehand', got: {combined}"
        );
    }

    #[rstest::rstest]
    fn render_shows_a_non_self_editing_template_without_the_prefix() {
        // Given a session on a template the catalog marks as not self-editing.
        let mut section = SystemTemplateSection;
        let state = state_with_catalog(false);

        // When rendering.
        let rows = render_rows(&mut section, &state, 40, 5);

        // Then the entry row names the template with no `[EDIT]` prefix.
        let combined = rows.join("\n");
        assert!(!combined.contains("[EDIT]"), "got: {combined}");
        assert!(combined.contains("freehand"), "got: {combined}");
    }

    #[rstest::rstest]
    fn render_shows_the_default_template_by_default() {
        // Given a section with default state.
        let mut section = SystemTemplateSection;
        let state = AppState::default_with_scope_focus();

        // When rendering.
        let rows = render_rows(&mut section, &state, 40, 5);

        // Then the entry row contains the default template (session default).
        let combined = rows.join("\n");
        assert!(
            combined.contains("behavioral"),
            "should contain 'behavioral', got: {combined}"
        );
    }
}
