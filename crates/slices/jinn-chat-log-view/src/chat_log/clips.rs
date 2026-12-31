//! Clip placeholders — what the terminal shows for a video or audio
//! attachment it cannot play.
//!
//! The terminal has no player, so a clip is one line: its kind, how long
//! it plays when the source said, and its size — `(video) 0:12 · 4.1 MB`,
//! `(audio) 1:30 · 1.2 MB`. Plain text, no glyph: a character the font may
//! not carry would render as a box where the kind should be. The line
//! carries the entry's own colour, since it is the entry that holds the
//! clip, and a clip is never in the graphics index — that counts images,
//! so attachment ordinals keep meaning what the attachment route means by
//! them.

use jinn_core_types::attachment::{Attachment, AttachmentKind};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::shared::{RenderContext, pad_line_to_width};

/// The clip attachments in order, images passed over.
pub(crate) fn clips(attachments: &[Attachment]) -> Vec<&Attachment> {
    attachments
        .iter()
        .filter(|a| matches!(a.kind(), AttachmentKind::Video | AttachmentKind::Audio))
        .collect()
}

/// One clip's placeholder text: `(video) 0:12 · 4.1 MB`.
///
/// The duration is omitted, with its separator, when the source did not
/// say how long the clip plays: `(video) 4.1 MB`.
#[must_use]
pub(crate) fn placeholder(clip: &Attachment) -> String {
    let kind = clip.kind();
    let size = size_label(clip.data().len());
    match clip.duration_ms() {
        Some(ms) => format!("({kind}) {} · {size}", duration_label(ms)),
        None => format!("({kind}) {size}"),
    }
}

/// A playing time as a reader reads it: `0:12`, `1:30`, `12:05`, and over
/// an hour `1:02:03`.
#[must_use]
pub(crate) fn duration_label(ms: u64) -> String {
    let total_seconds = ms / 1_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// A byte count as the placeholder spells it: `512 KB`, `4.1 MB`.
#[must_use]
pub(crate) fn size_label(bytes: usize) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        format!("{kb:.0} KB")
    } else {
        format!("{:.1} MB", kb / 1024.0)
    }
}

/// One line per clip, in `fg` (or the entry's default text when `None`),
/// each padded to the content width over `bg` — the block the entry
/// already paints behind its text.
pub(crate) fn to_lines(
    attachments: &[Attachment],
    fg: Option<Color>,
    bg: Option<Color>,
    ctx: &RenderContext,
) -> Vec<Line<'static>> {
    clips(attachments)
        .into_iter()
        .map(|clip| {
            let mut style = Style::default();
            if let Some(fg) = fg {
                style = style.fg(fg);
            }
            if let Some(bg) = bg {
                style = style.bg(bg);
            }
            let mut line = Line::from(Span::styled(placeholder(clip), style));
            pad_line_to_width(&mut line, ctx.content_width, style);
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(0, "0:00")]
    #[case(12_000, "0:12")]
    #[case(90_000, "1:30")]
    #[case(725_000, "12:05")]
    #[case(3_723_000, "1:02:03")]
    fn a_duration_reads_as_minutes_and_seconds(#[case] ms: u64, #[case] expected: &str) {
        // Given a duration in milliseconds.
        // When labelling it.
        // Then it reads as a clock does.
        assert_eq!(duration_label(ms), expected);
    }

    #[rstest]
    #[case(512 * 1024, "512 KB")]
    #[case(4_300_000, "4.1 MB")]
    #[case(1_250_000, "1.2 MB")]
    #[case(50 * 1024 * 1024, "50.0 MB")]
    fn a_size_reads_with_a_space_and_one_decimal(#[case] bytes: usize, #[case] expected: &str) {
        // Given a byte count.
        // When labelling it.
        // Then it reads as the placeholder spells it.
        assert_eq!(size_label(bytes), expected);
    }

    #[rstest]
    #[case(
        Attachment::video("video/webm".to_owned(), vec![0; 4_300_000], Some(12_000)),
        "(video) 0:12 · 4.1 MB"
    )]
    #[case(
        Attachment::audio("audio/webm".to_owned(), vec![0; 1_250_000], Some(90_000)),
        "(audio) 1:30 · 1.2 MB"
    )]
    #[case(
        Attachment::audio("audio/wav".to_owned(), vec![0; 2_000], None),
        "(audio) 2 KB"
    )]
    fn a_clip_reads_as_its_kind_duration_and_size(
        #[case] clip: Attachment,
        #[case] expected: &str,
    ) {
        // Given a clip with a known or unknown duration.
        // When writing its placeholder.
        // Then it names the kind, the duration when known, and the size — no glyph.
        assert_eq!(placeholder(&clip), expected);
    }

    #[rstest]
    fn images_are_not_clips() {
        // Given an image beside two clips.
        let attachments = vec![
            Attachment::image("image/png".to_owned(), vec![1]),
            Attachment::video("video/webm".to_owned(), vec![2], None),
            Attachment::audio("audio/ogg".to_owned(), vec![3], None),
        ];

        // When collecting the clips.
        // Then only the two clips are listed, in order.
        let found = clips(&attachments);
        assert_eq!(found.len(), 2);
        assert!(found[0].is_video());
        assert!(found[1].is_audio());
    }
}
