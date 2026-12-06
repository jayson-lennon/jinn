//! Renders the chat input prompt line.
//!
//! Shows the user's in-progress message below a `>` prompt. When the user is
//! actively typing (input mode), the prompt and border are highlighted in yellow and
//! the cursor appears at the current cursor position within the text. When browsing
//! (normal mode), the prompt is shown without highlighting and no cursor is displayed.
//!
//! Long lines are word-wrapped at the available width, with continuation lines indented
//! by two spaces. When the content exceeds the visible area, it scrolls to keep the
//! cursor visible.

use jinn_chat_input_msg::{InputMode, WrappedLine};
use jinn_kernel::AppState;
use jinn_kernel::RenderCtx;
use jinn_kernel::common::ui_element::UiElement;
use jinn_kernel::protocol::Mode;
use jinn_slices::DrawContext;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr;

/// Display element for the user's message composition area.
#[derive(Debug)]
pub struct ChatInputBoxElement;

/// Paints the chat input box into `area`.
///
/// Registered as this slice's draw function for
/// [`jinn_slices::Region::ChatInput`], so the chat layout asks the
/// region who draws it rather than looking the element up by name.
pub fn paint(frame: &mut Frame<'_>, area: Rect, ctx: &dyn DrawContext<AppState>) {
    let state = ctx.state();
    if state.active_session().is_read_only() {
        paint_read_only(frame, area, state);
        return;
    }
    let input_mode = state.frontend.scope().mode() == Mode::Input;
    let theme = &state.frontend.theme;
    // A held box shows the message a hook is deciding on. It keeps its
    // border and its height; the message line dims, gains a marker, and
    // loses its cursor.
    let held = state
        .active_session()
        .with_input(jinn_chat_input_msg::ChatInputBoxState::is_held, || false);

    let prompt_style = if input_mode {
        Style::default()
            .fg(theme.focus_accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };

    let text_style = if held {
        Style::default().add_modifier(Modifier::DIM)
    } else {
        Style::default()
    };

    let border_style = if input_mode {
        Style::default().fg(theme.focus_accent)
    } else {
        Style::default().fg(theme.border_unfocused)
    };

    let badge_line = badge_line(
        state,
        held,
        input_mode,
        theme.muted_text,
        theme.accent_action,
        theme.input_mode_queue,
        theme.input_mode_steer,
    );
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(border_style);
    let inner = block.inner(area);
    let max_visible_lines = inner.height as usize;

    // Snapshot the render inputs ONCE through the facade (see
    // `snapshot_render_inputs`) so the cell/fallback lock is never held
    // across the drawing below.
    let (wrapped, scroll_offset, cursor_row_col, display_text, grapheme_bounds) =
        snapshot_render_inputs(state);
    let wrapped = wrapped.as_slice();
    let scroll_offset_for_indicators = scroll_offset;

    let mut lines = build_wrapped_lines(
        &display_text,
        &grapheme_bounds,
        wrapped,
        scroll_offset,
        max_visible_lines,
        prompt_style,
        text_style,
    );
    if held {
        mark_held(&mut lines, theme.muted_text);
    }

    let input_widget = Paragraph::new(lines).block(block);
    frame.render_widget(input_widget, area);

    render_mode_badge(frame, area, badge_line);

    // Render scroll position indicators if content overflows.
    let total_lines = wrapped.len();
    render_scroll_indicators(
        frame,
        inner,
        total_lines,
        scroll_offset_for_indicators,
        max_visible_lines,
        theme.age_fresh,
        theme.scroll_indicator_bg,
    );

    // Position cursor when in input mode, unless the box holds a message
    // for a hook: there is nothing to edit.
    if input_mode && !held {
        let (row, col) = cursor_row_col;
        let visual_row = row.saturating_sub(scroll_offset);
        let prefix_width: usize = 2; // "> " = 2 columns
        let display_col = compute_display_col(&display_text, &grapheme_bounds, wrapped, row, col);
        let cursor_x = inner.x + (prefix_width + display_col) as u16;
        let cursor_y = inner.y + visual_row as u16;
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

impl UiElement for ChatInputBoxElement {
    fn name(&self) -> String {
        "chat-input-box".to_owned()
    }

    fn render(&mut self, frame: &mut Frame<'_>, area: Rect, ctx: &RenderCtx) {
        paint(frame, area, ctx as &dyn DrawContext<AppState>);
    }
}

/// Draws the input of a read-only session: a muted `read-only` line
/// where the prompt would be, no mode badge, and no cursor. There is
/// nothing to type into — the session is something a user opens to read.
fn paint_read_only(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let theme = &state.frontend.theme;
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border_unfocused));
    let line = Line::from(vec![
        Span::styled("> ", Style::default().fg(theme.muted_text)),
        Span::styled(
            "read-only",
            Style::default()
                .fg(theme.muted_text)
                .add_modifier(Modifier::ITALIC),
        ),
    ]);
    frame.render_widget(Paragraph::new(line).block(block), area);
}

/// Snapshot of everything one render pass draws, taken in a single facade
/// read so the cell/fallback lock is never held across drawing. The wrap
/// cache is refreshed eagerly on every buffer mutation, so the snapshot is
/// exactly what a live borrow would have shown.
type RenderSnapshot = (Vec<WrappedLine>, usize, (usize, usize), String, Vec<usize>);

fn snapshot_render_inputs(state: &AppState) -> RenderSnapshot {
    state.active_session().with_input(
        |i| {
            let text = i.text().to_owned();
            let mut bounds: Vec<usize> =
                text.grapheme_indices(true).map(|(byte, _)| byte).collect();
            bounds.push(text.len());
            (
                i.wrapped_lines().to_vec(),
                i.scroll_offset(),
                i.cursor_row_col(),
                text,
                bounds,
            )
        },
        Default::default,
    )
}

/// The badge a box wears: `[HOOK]` while it holds a message for a hook,
/// and otherwise the input-mode word with its buffered count.
fn badge_line(
    state: &AppState,
    held: bool,
    input_mode: bool,
    muted_text: Color,
    accent_action: Color,
    input_mode_queue: Color,
    input_mode_steer: Color,
) -> Line<'static> {
    if held {
        return Line::from(vec![
            Span::styled("[", Style::default().fg(muted_text)),
            Span::styled("HOOK", Style::default().fg(accent_action)),
            Span::styled("]", Style::default().fg(muted_text)),
        ]);
    }
    let mode = state.active_session().with_input(
        jinn_chat_input_msg::ChatInputBoxState::input_mode,
        Default::default,
    );
    let buffer_count = match mode {
        InputMode::Queue => state.active_session().queue_len(),
        InputMode::Steer => state.active_session().steering_buffer().len(),
    };
    // When the input box is focused: vivid per-mode colors + orange accent.
    // When unfocused: everything muted so the badge reads as informational context.
    let (word_color, accent) = if input_mode {
        let wc = match mode {
            InputMode::Queue => input_mode_queue,
            InputMode::Steer => input_mode_steer,
        };
        (wc, accent_action)
    } else {
        (muted_text, muted_text)
    };
    let rest = if buffer_count > 0 {
        format!(":{} · {}]", mode.label(), buffer_count)
    } else {
        format!(":{}]", mode.label())
    };
    Line::from(vec![
        Span::styled("[", Style::default().fg(word_color)),
        Span::styled("Q", Style::default().fg(accent)),
        Span::styled(rest, Style::default().fg(word_color)),
    ])
}

/// The marker a held box appends to its last visible line.
const HELD_MARKER: &str = "  hook running…";

/// Appends the held marker to the last visible line, in `color`.
///
/// The marker rides on the message's own last line rather than a line of
/// its own, so the box keeps the height it had before the hold began.
fn mark_held(lines: &mut [Line<'_>], color: Color) {
    let Some(last) = lines.last_mut() else {
        return;
    };
    last.spans
        .push(Span::styled(HELD_MARKER, Style::default().fg(color)));
}

/// Build visual lines from wrapped line data, applying scroll offset and visibility limit.
///
/// The first visual line gets a `> ` prompt prefix, all others get `  ` indentation.
fn build_wrapped_lines<'a>(
    display_text: &'a str,
    grapheme_bounds: &'a [usize],
    wrapped: &[WrappedLine],
    scroll_offset: usize,
    max_visible_lines: usize,
    prompt_style: Style,
    text_style: Style,
) -> Vec<Line<'a>> {
    if display_text.is_empty() {
        return vec![Line::from(vec![Span::styled("> ", prompt_style)])];
    }

    let mut lines = Vec::new();

    for (row, line) in wrapped.iter().enumerate() {
        if row < scroll_offset {
            continue;
        }
        if lines.len() >= max_visible_lines {
            break;
        }

        let prefix = if row == 0 { "> " } else { "  " };
        let content = grapheme_slice(
            display_text,
            grapheme_bounds,
            line.grapheme_start,
            line.grapheme_end,
        );
        lines.push(Line::from(vec![
            Span::styled(prefix, prompt_style),
            Span::styled(content, text_style),
        ]));
    }

    // If all lines were scrolled past, show at least the prompt.
    if lines.is_empty() {
        lines.push(Line::from(vec![Span::styled("> ", prompt_style)]));
    }

    lines
}

/// Render scroll position indicators when content exceeds the visible area.
///
/// Shows `↑ N` on the top-right when lines are hidden above, and `↓ N` on the
/// bottom-right when lines are hidden below. Styled like the chat log indicator
/// (dark gray on black).
#[expect(clippy::similar_names, reason = "fg/bg pair naming is intentional")]
fn render_scroll_indicators(
    frame: &mut Frame<'_>,
    inner: Rect,
    total_lines: usize,
    scroll_offset: usize,
    max_visible_lines: usize,
    indicator_fg: ratatui::style::Color,
    indicator_bg: ratatui::style::Color,
) {
    let lines_above = scroll_offset;
    let lines_below = total_lines
        .saturating_sub(scroll_offset)
        .saturating_sub(max_visible_lines);

    if lines_above == 0 && lines_below == 0 {
        return;
    }

    let style = Style::default().fg(indicator_fg).bg(indicator_bg);

    if lines_above > 0 {
        let label = format!("↑ {lines_above}");
        render_indicator_overlay(frame, &label, inner, inner.y, style);
    }

    if lines_below > 0 {
        let label = format!("↓ {lines_below}");
        let bottom_y = inner.y + inner.height.saturating_sub(1);
        render_indicator_overlay(frame, &label, inner, bottom_y, style);
    }
}

/// Render a single indicator label as a right-aligned overlay on the given row.
fn render_indicator_overlay(frame: &mut Frame<'_>, label: &str, inner: Rect, y: u16, style: Style) {
    let indicator_line = Line::from(Span::styled(label, style));
    let indicator_width = u16::try_from(indicator_line.width())
        .unwrap_or(inner.width)
        .min(inner.width);
    let indicator = Paragraph::new(indicator_line);
    let indicator_area = Rect {
        x: inner.x + inner.width.saturating_sub(indicator_width),
        y,
        width: indicator_width,
        height: 1,
    };
    frame.render_widget(indicator, indicator_area);
}

/// Render the `[Q:QUEUE]`/`[Q:STEER]` mode badge as an overlay 2 columns in from the
/// left, so it aligns with the cursor column (the `"> "` prompt prefix is 2 cells wide)
/// and exposes the bottom border `─` line in columns 0–1. The `Q` is the orange hotkey
/// accent; the rest of the badge uses the per-mode word color.
fn render_mode_badge(frame: &mut Frame<'_>, area: Rect, badge_line: Line<'_>) {
    let badge_width = u16::try_from(badge_line.width())
        .unwrap_or(area.width)
        .min(area.width.saturating_sub(2));
    let badge_area = Rect {
        x: area.x + 2,
        y: area.bottom().saturating_sub(1),
        width: badge_width,
        height: 1,
    };
    frame.render_widget(Paragraph::new(badge_line), badge_area);
}

/// Converts a grapheme offset within a wrapped line to a display column.
///
/// Sums the display widths of graphemes from the start of the wrapped line
/// up to `col` graphemes in. For ASCII text, this is equivalent to `col`.
/// For wide characters (CJK, emoji), each grapheme may contribute 2+ columns.
fn compute_display_col(
    display_text: &str,
    grapheme_bounds: &[usize],
    lines: &[WrappedLine],
    row: usize,
    col: usize,
) -> usize {
    let Some(line) = lines.get(row) else {
        return col;
    };
    let end = line.grapheme_start + col;
    if line.grapheme_start >= end {
        return 0;
    }
    UnicodeWidthStr::width(grapheme_slice(
        display_text,
        grapheme_bounds,
        line.grapheme_start,
        end,
    ))
}

/// Returns the byte slice covering graphemes `start..end` of `display_text`,
/// using the snapshot's grapheme bounds (no re-segmentation).
fn grapheme_slice<'a>(text: &'a str, bounds: &[usize], start: usize, end: usize) -> &'a str {
    let count = bounds.len().saturating_sub(1);
    let s = start.min(count);
    let e = end.min(count);
    if s >= e {
        return "";
    }
    #[expect(
        clippy::indexing_slicing,
        reason = "s and e clamped to count <= last bound"
    )]
    let from = bounds[s];
    #[expect(
        clippy::indexing_slicing,
        reason = "s and e clamped to count <= last bound"
    )]
    let to = bounds[e];
    #[expect(clippy::string_slice, reason = "from/to are grapheme byte offsets")]
    &text[from..to]
}
