//! Continuation marker rendering — the harness cleared the context here.
//!
//! Renders a continuation marker as a full-width block on
//! `rule_interrupt_bg`, the one background the theme gives harness-authored
//! blocks. It is deliberately distinct from the user-message block: the
//! model received this prompt, the user did not type it.
//!
//! The header says how many entries left context; the body is the
//! continuation prompt the model received, markdown-rendered the way
//! `rule_interrupt.rs` renders guidance. The body is always shown: the
//! prompt is short by construction, and the user scanning the transcript
//! for "where did it forget" needs to see the clear, not a toggle.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::markdown::render_markdown;
use super::shared::{Pad, RenderContext, pad_entry_with, pad_line_to_width};

/// Renders a continuation marker as a full-width block.
///
/// Shows the excluded-entry count as a header, then the continuation
/// prompt. Every line is padded to full content width on the interrupt
/// background.
pub fn to_lines(body: &str, entries_excluded: usize, ctx: &RenderContext) -> Vec<Line<'static>> {
    let bg = ctx.theme.rule_interrupt_bg;
    let bg_style = Style::default().bg(bg);
    let muted_style = Style::default().fg(ctx.theme.muted_text).bg(bg);

    let header_text =
        format!("↻ Context cleared ({entries_excluded} entries left the model's view)");
    let mut header_line = Line::from(Span::styled(header_text, muted_style));
    pad_line_to_width(&mut header_line, ctx.content_width, bg_style);

    let mut lines = vec![header_line];

    let body = super::shared::strip_ansi(body);
    if !body.trim().is_empty() {
        let mut body_lines = render_markdown(&body, ctx.content_width, &ctx.theme);
        for line in &mut body_lines {
            for span in &mut line.spans {
                span.style = span.style.patch(bg_style);
            }
            pad_line_to_width(line, ctx.content_width, bg_style);
        }
        lines.extend(body_lines);
    }

    let pad_line = Line::from(Span::styled(
        " ".repeat(ctx.content_width as usize),
        bg_style,
    ));
    pad_entry_with(&mut lines, Pad::Both, pad_line);

    lines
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
    use crate::chat_log::EntryGraphics;
    use jinn_theme::default_theme;

    fn render_ctx() -> RenderContext {
        RenderContext {
            content_width: 80,
            is_selected: false,
            is_expanded: false,
            tool_entry_max_lines: 20,
            theme: default_theme(),
            paired_status: None,
            is_streaming: false,
            is_waiting_on_subagent: false,
            graphics: EntryGraphics::default(),
            session_id: jinn_core_types::SessionId::new(),
        }
    }

    #[rstest::rstest]
    fn header_names_the_clear_and_the_count() {
        // Given a marker whose clear took 42 entries out of context.
        let ctx = render_ctx();

        // When rendering.
        let lines = to_lines("Continue session x.", 42, &ctx);

        // Then the header says so, and never reads as a fired rule.
        let header: String = lines[1].spans.iter().map(|s| s.content.clone()).collect();
        assert!(header.contains("Context cleared"), "got {header:?}");
        assert!(header.contains("42"), "got {header:?}");
        assert!(!header.contains("Rule fired"), "got {header:?}");
    }

    #[rstest::rstest]
    fn body_is_rendered_in_full() {
        // Given a marker carrying the continuation prompt.
        let ctx = render_ctx();

        // When rendering.
        let lines = to_lines("Continue session x.", 1, &ctx);

        // Then the prompt appears.
        let all_text: String = lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|s| s.content.clone()))
            .collect();
        assert!(all_text.contains("Continue session x."), "{all_text:?}");
    }
}
