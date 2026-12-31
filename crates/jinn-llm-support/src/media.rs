//! Video and audio clips: the caps every path that takes one shares, and
//! the byte sniffer that tells a clip from an image.
//!
//! Two paths take a clip — the web UI's upload route and the terminal's
//! `@path` — and both must refuse the same clip for the same reason, so
//! the caps live here, in the crate both reach. A cap is a size, never a
//! duration: a recording is as long as the user made it, and only its
//! bytes are what a provider or a frame would have to carry.
//! `doc/media-limits.md` has every routed provider's inline limit beside
//! these.

use jinn_core_types::attachment::AttachmentKind;

/// The most bytes a video clip may hold.
///
/// The size of a recording a phone makes in a few minutes, and under every
/// routed provider's inline video limit with margin.
pub const MAX_VIDEO_BYTES: usize = 50 * 1024 * 1024;

/// The most bytes an audio clip may hold.
///
/// Under OpenAI's inline audio limit, so a refused clip is one no routed
/// provider would have taken.
pub const MAX_AUDIO_BYTES: usize = 20 * 1024 * 1024;

/// The cap for a kind of clip. An image has no cap here: an image rides
/// the composer's own image cap, which sniffing and conversion govern.
#[must_use]
pub fn cap_for(kind: AttachmentKind) -> Option<usize> {
    match kind {
        AttachmentKind::Video => Some(MAX_VIDEO_BYTES),
        AttachmentKind::Audio => Some(MAX_AUDIO_BYTES),
        AttachmentKind::Image => None,
    }
}

/// The MIME type of a video or audio clip's magic bytes, or `None` when
/// the bytes are not a clip this recognizes.
///
/// Recognized containers are the ones a browser records (`webm`) and the
/// ones a phone or a recorder commonly writes (`mp4`/`m4a`, `ogg`, `wav`,
/// `flac`). The kind is the media type's prefix, so a sniffed `audio/mp4`
/// is an audio clip and a sniffed `video/mp4` a video.
#[must_use]
pub fn sniff_clip_media_type(bytes: &[u8]) -> Option<&'static str> {
    // EBML (WebM / Matroska): 0x1A 0x45 0xDF 0xA3. Whether it holds video
    // or only audio is in the tracks element, far in; the browser records
    // audio-only WebM as `audio/webm`, but the bytes alone cannot tell, so
    // the sniffer calls every EBML a video and a caller that knows better
    // (an upload's Content-Type) overrides it.
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("video/webm");
    }
    // ISO Base Media File Format (MP4 / M4A / MOV): a `ftyp` box at offset 4.
    if bytes.len() >= 12 && bytes.get(4..8) == Some(&b"ftyp"[..]) {
        return Some("video/mp4");
    }
    // Ogg (Vorbis / Opus): `OggS`.
    if bytes.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    // WAV: `RIFF` … `WAVE`.
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WAVE"[..]) {
        return Some("audio/wav");
    }
    // FLAC: `fLaC`.
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    // MP3: an ID3 tag, or a bare frame sync.
    if bytes.starts_with(b"ID3") {
        return Some("audio/mpeg");
    }
    if let [0xFF, second, ..] = bytes
        && second & 0xE0 == 0xE0
    {
        return Some("audio/mpeg");
    }
    None
}

/// A byte count as a reader reads it: `4.1 MB`, `1.2 MB`, `512 KB`.
#[must_use]
pub fn human_size(bytes: usize) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        format!("{kb:.0} KB")
    } else {
        format!("{:.1} MB", kb / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(512 * 1024, "512 KB")]
    #[case(4_300_000, "4.1 MB")]
    #[case(50 * 1024 * 1024, "50.0 MB")]
    fn a_size_reads_with_a_space_and_one_decimal(#[case] bytes: usize, #[case] expected: &str) {
        // Given a byte count.
        // When spelling it.
        // Then it reads as the refusals and placeholders spell it.
        assert_eq!(human_size(bytes), expected);
    }

    #[rstest]
    #[case(&[0x1A, 0x45, 0xDF, 0xA3, 0, 0], Some("video/webm"))]
    #[case(&[0, 0, 0, 0x18, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'], Some("video/mp4"))]
    #[case(b"OggS\x00\x02", Some("audio/ogg"))]
    #[case(b"RIFF\x24\x00\x00\x00WAVEfmt ", Some("audio/wav"))]
    #[case(b"fLaC\x00\x00\x00\x22", Some("audio/flac"))]
    #[case(b"ID3\x03\x00\x00\x00\x00\x00\x00", Some("audio/mpeg"))]
    #[case(&[0xFF, 0xFB, 0x90, 0x64], Some("audio/mpeg"))]
    #[case(b"\x89PNG\r\n\x1a\n", None)]
    #[case(b"plain text", None)]
    #[case(&[], None)]
    fn a_clips_container_is_sniffed_from_its_magic_bytes(
        #[case] bytes: &[u8],
        #[case] expected: Option<&str>,
    ) {
        // Given bytes.
        // When sniffing.
        // Then the container is named, or the bytes are no clip.
        assert_eq!(sniff_clip_media_type(bytes), expected);
    }

    #[rstest]
    fn every_clip_kind_has_a_cap_and_an_image_has_none() {
        // Given the three kinds.
        // When asking each cap.
        // Then a clip is capped and an image is not governed here.
        assert_eq!(cap_for(AttachmentKind::Video), Some(50 * 1024 * 1024));
        assert_eq!(cap_for(AttachmentKind::Audio), Some(20 * 1024 * 1024));
        assert_eq!(cap_for(AttachmentKind::Image), None);
    }
}
