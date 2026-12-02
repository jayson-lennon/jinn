//! OpenRouter endpoint picker entry — one row per routing upstream.

use std::ops::Range;

use jinn_selection_widget::{PickerItem, PreviewContent, highlight_text_with_bg};
use jinn_theme::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// Sentinel provider id marking the "auto-route" (no pin) choice.
///
/// Stored as the `tag` of the special first row so the confirm handler can
/// detect "user picked the default" uniformly by comparing `tag`.
pub const AUTO_ROUTE_SENTINEL_TAG: &str = "";

/// A single OpenRouter upstream ready for display in the endpoint picker.
///
/// Carries the routing [`tag`](EndpointEntry::tag) so the confirm handler can
/// read it back without re-parsing the display name. The optional metadata
/// (uptime, pricing, quantization) populates the picker's preview pane.
#[derive(Debug, Clone)]
pub struct EndpointEntry {
    /// The OpenRouter routing slug (e.g. `"anthropic"`). Empty for the
    /// "Default (auto-route)" sentinel row.
    pub tag: String,
    /// Human-readable upstream name (e.g. `"Anthropic"`, `"Default"`).
    pub provider_name: String,
    /// 30-minute uptime percentage, if reported by OpenRouter.
    pub uptime_30m: Option<f64>,
    /// Per-token prompt price, if reported.
    pub prompt_price: Option<String>,
    /// Per-token completion price, if reported.
    pub completion_price: Option<String>,
    /// Quantization level, if reported.
    pub quantization: Option<String>,
    /// Max completion tokens the upstream supports, if reported.
    pub max_completion_tokens: Option<u32>,
    /// Whether this is the model's pinned default endpoint — the
    /// `[[endpoint_defaults]]` row in `providers.toml`.
    pub is_pinned: bool,
    /// Whether this is the endpoint the active session's next request goes
    /// through: the session's own override when it carries one, else the pin.
    pub is_session_route: bool,
    /// Theme for rendering.
    pub theme: Theme,
}

impl EndpointEntry {
    /// Builds the "Default (auto-route)" sentinel row.
    ///
    /// The sentinel is pinned when the model has no `[[endpoint_defaults]]`
    /// row, and is the session's route when the session carries neither an
    /// override nor a pin to inherit.
    #[must_use]
    pub fn auto_route(is_pinned: bool, is_session_route: bool, theme: Theme) -> Self {
        Self {
            tag: AUTO_ROUTE_SENTINEL_TAG.to_owned(),
            provider_name: "Default".to_owned(),
            uptime_30m: None,
            prompt_price: None,
            completion_price: None,
            quantization: None,
            max_completion_tokens: None,
            is_pinned,
            is_session_route,
            theme,
        }
    }

    /// One-line summary of availability metadata for the preview pane.
    #[must_use]
    pub fn availability_summary(&self) -> String {
        let uptime = self.uptime_30m.map_or_else(
            || "uptime unknown".to_owned(),
            |u| format!("uptime {u:.1}%"),
        );
        let quant = self
            .quantization
            .clone()
            .unwrap_or_else(|| "quant unknown".to_owned());
        format!("{uptime} · {quant}")
    }
}

impl PickerItem for EndpointEntry {
    fn display_label(&self) -> &str {
        &self.provider_name
    }

    fn render_row(&self, is_selected: bool) -> Line<'static> {
        render_endpoint_row(
            &self.provider_name,
            &self.tag,
            self.is_pinned,
            self.is_session_route,
            is_selected,
            &[],
            &self.theme,
        )
    }

    fn render_row_with_highlight(
        &self,
        is_selected: bool,
        match_indices: &[Range<usize>],
    ) -> Line<'static> {
        render_endpoint_row(
            &self.provider_name,
            &self.tag,
            self.is_pinned,
            self.is_session_route,
            is_selected,
            match_indices,
            &self.theme,
        )
    }
}

impl PreviewContent for EndpointEntry {
    fn preview_lines(&self, _width: usize) -> Vec<Line<'static>> {
        // The auto-route sentinel has no metadata; show a one-line explanation.
        if self.tag.is_empty() {
            return vec![
                Line::from("Let OpenRouter choose the upstream each turn.")
                    .style(Style::default().fg(self.theme.muted_text)),
            ];
        }

        let gray = Style::default().fg(self.theme.muted_text);
        let primary = Style::default().fg(self.theme.primary_text);
        let row = |label: &str, value: &str| {
            Line::from(vec![
                Span::styled(format!("{label}: "), gray),
                Span::styled(value.to_owned(), primary),
            ])
        };

        let uptime = self
            .uptime_30m
            .map_or_else(|| "unknown".to_owned(), |u| format!("{u:.1}%"));
        let quant = self
            .quantization
            .clone()
            .unwrap_or_else(|| "unknown".to_owned());
        let prompt = self
            .prompt_price
            .clone()
            .unwrap_or_else(|| "unknown".to_owned());
        let completion = self
            .completion_price
            .clone()
            .unwrap_or_else(|| "unknown".to_owned());
        let max_tokens = self
            .max_completion_tokens
            .map_or_else(|| "unknown".to_owned(), |n| n.to_string());

        vec![
            row("Tag", &self.tag),
            row("Uptime (30m)", &uptime),
            row("Quantization", &quant),
            row("Prompt price", &prompt),
            row("Completion price", &completion),
            row("Max completion", &max_tokens),
        ]
    }

    // Metadata is static per entry; cache by tag so the preview pane
    // doesn't re-render every frame.
    fn cache_key(&self) -> Option<String> {
        (!self.tag.is_empty()).then(|| self.tag.clone())
    }
}

/// The two marker glyphs an endpoint row leads with.
///
/// `★` is the model's pinned default; `●` is the endpoint the active
/// session's next request goes through. They differ by shape class rather
/// than weight, so they stay tellable apart at small font sizes, and they
/// occupy two fixed columns so one row can carry both at once.
pub const PINNED_MARKER: &str = "\u{2605}";
pub const SESSION_ROUTE_MARKER: &str = "\u{25cf}";

/// The marker cells for one endpoint row: `(pinned, session_route)`.
///
/// Each cell is the glyph followed by a space, or two spaces when the fact
/// does not hold, so every row's name starts at the same column. Both pickers
/// that draw endpoint rows — the endpoint picker and the model market's
/// detail table — prepend these, so the two surfaces cannot disagree about
/// what a marker means.
#[must_use]
pub fn endpoint_markers(
    pinned: bool,
    session_route: bool,
    theme: &Theme,
) -> (Span<'static>, Span<'static>) {
    let pinned = Span::styled(
        if pinned {
            format!("{PINNED_MARKER} ")
        } else {
            "  ".to_owned()
        },
        if pinned {
            Style::default()
                .fg(theme.picker_active_marker)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        },
    );
    let session_route = Span::styled(
        if session_route {
            format!("{SESSION_ROUTE_MARKER} ")
        } else {
            "  ".to_owned()
        },
        if session_route {
            Style::default()
                .fg(theme.accent_action)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        },
    );
    (pinned, session_route)
}

/// Renders a single endpoint picker row: `pin route name  (tag)`.
///
/// The one row renderer for endpoint rows, used by the selection widget's
/// `PickerItem` impl and by the slice's row hook alike, so the widget-drawn
/// rows and the hook-drawn rows cannot differ.
#[must_use]
pub fn render_endpoint_row(
    name: &str,
    tag: &str,
    is_pinned: bool,
    is_session_route: bool,
    is_selected: bool,
    match_indices: &[Range<usize>],
    theme: &Theme,
) -> Line<'static> {
    let (pinned_marker, route_marker) = endpoint_markers(is_pinned, is_session_route, theme);

    let label_style = if is_selected {
        Style::default()
            .fg(theme.primary_text)
            .bg(theme.picker_selected_bg)
    } else {
        Style::default()
    };

    let suffix = if tag.is_empty() {
        "(auto-route)".to_owned()
    } else {
        format!("({tag})")
    };

    let name_spans = if match_indices.is_empty() {
        vec![Span::styled(format!("{name}  "), label_style)]
    } else {
        let mut spans =
            highlight_text_with_bg(name, label_style, match_indices, theme.picker_highlight_bg);
        spans.push(Span::styled("  ".to_owned(), label_style));
        spans
    };

    let mut all_spans = vec![pinned_marker, route_marker];
    all_spans.extend(name_spans);
    all_spans.push(Span::styled(suffix, label_style));
    Line::from(all_spans)
}

impl jinn_selection_widget::TreeItem for EndpointEntry {
    fn id(&self) -> &str {
        if self.tag.is_empty() {
            "__auto_route__"
        } else {
            &self.tag
        }
    }

    fn parent_id(&self) -> Option<&str> {
        None
    }

    fn display_label(&self) -> &str {
        &self.provider_name
    }

    fn render_row(&self, is_selected: bool) -> ratatui::text::Line<'static> {
        PickerItem::render_row_with_highlight(self, is_selected, &[])
    }

    fn render_row_with_highlight(
        &self,
        is_selected: bool,
        match_indices: &[std::ops::Range<usize>],
    ) -> ratatui::text::Line<'static> {
        PickerItem::render_row_with_highlight(self, is_selected, match_indices)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]
    use super::*;
    use jinn_theme::default_theme;

    /// A real upstream row carrying exactly the two marker facts given.
    fn row(is_pinned: bool, is_session_route: bool) -> EndpointEntry {
        EndpointEntry {
            tag: "anthropic".to_owned(),
            provider_name: "Anthropic".to_owned(),
            uptime_30m: None,
            prompt_price: None,
            completion_price: None,
            quantization: None,
            max_completion_tokens: None,
            is_pinned,
            is_session_route,
            theme: default_theme(),
        }
    }

    #[rstest::rstest]
    #[test]
    fn auto_route_entry_has_empty_tag() {
        // Given building the auto-route sentinel.
        // When constructing the entry.
        let entry = EndpointEntry::auto_route(true, true, default_theme());

        // Then its tag is empty (the no-pin sentinel) and name is "Default".
        assert_eq!(entry.tag, "");
        assert_eq!(entry.provider_name, "Default");
    }

    #[rstest::rstest]
    #[test]
    fn availability_summary_includes_uptime_when_present() {
        // Given an endpoint with uptime reported.
        let entry = EndpointEntry {
            uptime_30m: Some(99.7),
            quantization: Some("fp16".to_owned()),
            ..row(false, false)
        };

        // When summarizing availability.
        // Then it contains the uptime value and quantization.
        assert!(entry.availability_summary().contains("99.7%"));
        assert!(entry.availability_summary().contains("fp16"));
    }

    /// The text of a rendered row's `n`th span, read without indexing.
    fn span_text<'a>(line: &'a ratatui::text::Line<'static>, n: usize) -> &'a str {
        line.spans.get(n).map_or("", |span| span.content.as_ref())
    }

    #[rstest::rstest]
    #[test]
    fn a_row_with_both_markers_renders_star_then_circle() {
        // Given a row that is both the pin and the session's route.
        let entry = row(true, true);

        // When rendering it.
        let line = entry.render_row(false);

        // Then the two marker cells carry both glyphs, side by side.
        assert_eq!(span_text(&line, 0), "\u{2605} ");
        assert_eq!(span_text(&line, 1), "\u{25cf} ");
    }

    #[rstest::rstest]
    #[test]
    fn a_row_with_no_markers_renders_two_blank_cells() {
        // Given a row that is neither the pin nor the session's route.
        let entry = row(false, false);

        // When rendering it.
        let line = entry.render_row(false);

        // Then both marker cells are blank, keeping the name in its column.
        assert_eq!(span_text(&line, 0), "  ");
        assert_eq!(span_text(&line, 1), "  ");
    }

    #[rstest::rstest]
    #[test]
    fn a_pinned_row_that_is_not_the_session_route_renders_only_the_star() {
        // Given a row that is the pin while the session routes elsewhere.
        let entry = row(true, false);

        // When rendering it.
        let line = entry.render_row(false);

        // Then the first cell is the star and the second is blank.
        assert_eq!(span_text(&line, 0), "\u{2605} ");
        assert_eq!(span_text(&line, 1), "  ");
    }

    #[rstest::rstest]
    #[test]
    fn a_session_route_row_that_is_not_the_pin_renders_only_the_circle() {
        // Given a row the session routes through while the pin is elsewhere.
        let entry = row(false, true);

        // When rendering it.
        let line = entry.render_row(false);

        // Then the first cell is blank and the second is the circle.
        assert_eq!(span_text(&line, 0), "  ");
        assert_eq!(span_text(&line, 1), "\u{25cf} ");
    }

    #[rstest::rstest]
    #[test]
    fn the_two_markers_are_colored_from_different_theme_keys() {
        // Given a row carrying both facts.
        let (pinned, route) = endpoint_markers(true, true, &default_theme());

        // When reading each marker's color.
        // Then the star takes the active-marker color and the circle the
        // action accent, so a theme can tell them apart by hue as well.
        assert_eq!(pinned.style.fg, Some(default_theme().picker_active_marker));
        assert_eq!(route.style.fg, Some(default_theme().accent_action));
    }
}
