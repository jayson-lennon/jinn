//! Blocking image-attachment resolution: read + classify + convert.
//!
//! These free functions run inside `spawn_blocking` (off the async runtime) and
//! turn a list of resolved `@path` file paths into [`Attachment`]s:
//!
//! 1. Read the file bytes.
//! 2. Classify via [`classify_image_bytes`] as native / needs-conversion /
//!    not-an-image.
//! 3. Native formats (PNG/JPEG/GIF/WEBP) attach directly; non-native
//!    recognizable images are transcoded to PNG via the
//!    [`ImageConverterService`] (the Rust decoder first, ImageMagick
//!    fallback); anything else is an error.
//!
//! On any failure the whole resolution fails — the actor surfaces a single
//! `Error` entry rather than a partial attachment set.

use error_stack::{Report, ResultExt};
use marked_path::{Absolute, MarkedPathBuf};

use super::ImageConverterService;
use jinn_context::attachment_path::{ImageKind, PendingPath, classify_image_bytes};
use jinn_core_types::ResolvedToken;
use jinn_provider::Attachment;

/// Errors that can occur while resolving `@path` image attachments.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub struct ImageResolveError;

/// The result of resolving a batch of `@path` image attachments.
///
/// Attachable images (native or successfully converted) end up in
/// [`attachments`]. Paths that are **not** attachable — the file is missing,
/// or it exists but is not a recognized image — end up in [`degraded`]
/// and are left as literal text in the message. A conversion failure on a
/// *recognizable* image does **not** degrade; it is a hard error (see the
/// `Result`-returning entry point).
///
/// [`attachments`]: ResolveOutcome::attachments
/// [`degraded`]: ResolveOutcome::degraded
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ResolveOutcome {
    /// Successfully resolved image attachments, in path order.
    pub attachments: Vec<Attachment>,
    /// Resolved tokens that attached successfully as images, in order.
    ///
    /// Pairs positionally with [`attachments`]; used to build the per-token
    /// outcome marker that colors attached `@path` tokens in the render.
    ///
    /// [`attachments`]: ResolveOutcome::attachments
    pub attached: Vec<ResolvedToken>,
    /// Resolved tokens that degraded (missing file or not-an-image), in order.
    ///
    /// The caller leaves these tokens as literal text instead of attaching.
    pub degraded: Vec<ResolvedToken>,
}

/// Reads, classifies, and (if needed) converts each path into an
/// [`Attachment`]. Missing files and non-image files **degrade** (they land in
/// [`ResolveOutcome::degraded`] and do not abort the batch); a
/// conversion failure on a *recognizable* image is a hard error (`Err`),
/// since the user clearly intended an image attachment there.
///
/// This is a blocking function — callers must run it inside `spawn_blocking`.
///
/// # Errors
///
/// Returns an error when a recognizable image cannot be converted.
pub fn resolve_attachments_blocking(
    paths: &[PendingPath],
    converter: &ImageConverterService,
) -> Result<ResolveOutcome, Report<ImageResolveError>> {
    let mut attachments = Vec::with_capacity(paths.len());
    let mut attached = Vec::with_capacity(paths.len());
    let mut degraded = Vec::new();
    for p in paths {
        match resolve_one_blocking(&p.abs, converter)? {
            OneOutcome::Attached(attachment) => {
                attachments.push(attachment);
                attached.push(ResolvedToken {
                    raw: p.raw.clone(),
                    abs: p.abs.clone(),
                });
            }
            OneOutcome::Degraded => degraded.push(ResolvedToken {
                raw: p.raw.clone(),
                abs: p.abs.clone(),
            }),
        }
    }
    Ok(ResolveOutcome {
        attachments,
        attached,
        degraded,
    })
}

/// Outcome of resolving a single `@path`.
///
/// `Attached` adds an attachment; `Degraded` leaves the token as literal
/// text (the file is missing or not a recognized image). Conversion failure
/// on a *recognizable* image does not produce either — it bubbles as `Err`
/// from [`resolve_one_blocking`] so the whole batch aborts.
enum OneOutcome {
    Attached(Attachment),
    Degraded,
}

/// Resolves a single path to an attachment, or degrades it.
///
/// - Missing file → [`OneOutcome::Degraded`] (no error).
/// - Existing file, not a recognized image or clip → [`OneOutcome::Degraded`].
/// - Recognizable image needing conversion → conversion runs; on success
///   attaches, on failure returns `Err` (hard error — the user meant an image).
/// - Recognizable video or audio clip → attaches as that kind, under the
///   kind's cap; a clip over its cap is `Err` (the user meant a clip).
///
/// A clip's duration is not read here: the terminal has no decoder for one,
/// and the placeholder shows a clip's size when it has no duration.
fn resolve_one_blocking(
    path: &MarkedPathBuf<Absolute>,
    converter: &ImageConverterService,
) -> Result<OneOutcome, Report<ImageResolveError>> {
    // Missing file: degrade rather than error. A `@word` that isn't a file is
    // almost certainly prose, not a broken attachment attempt.
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(OneOutcome::Degraded);
    };
    match classify_image_bytes(&bytes) {
        ImageKind::Native { media_type } => Ok(OneOutcome::Attached(Attachment::image(
            media_type.to_owned(),
            bytes,
        ))),
        ImageKind::NeedsConversion => {
            convert_to_png_attachment(path, converter).map(OneOutcome::Attached)
        }
        ImageKind::NotAnImage => match &clip_attachment(&bytes) {
            Some(Ok(attachment)) => Ok(OneOutcome::Attached(attachment.clone())),
            Some(Err(refusal)) => Err(Report::new(ImageResolveError).attach(refusal.clone())),
            None => Ok(OneOutcome::Degraded),
        },
    }
}

/// The attachment a recognized clip's bytes become, `None` when the bytes
/// are no clip, and a refusal sentence when the clip is over its cap.
fn clip_attachment(bytes: &[u8]) -> Option<Result<Attachment, String>> {
    let media_type = crate::media::sniff_clip_media_type(bytes)?;
    let kind = jinn_core_types::attachment::AttachmentKind::of_media_type(media_type);
    if let Some(cap) = crate::media::cap_for(kind)
        && bytes.len() > cap
    {
        return Some(Err(format!(
            "the {kind} clip is {} but the limit is {} — trim it and try again",
            crate::media::human_size(bytes.len()),
            crate::media::human_size(cap)
        )));
    }
    let duration_ms = None;
    Some(Ok(match kind {
        jinn_core_types::attachment::AttachmentKind::Video => {
            Attachment::video(media_type.to_owned(), bytes.to_vec(), duration_ms)
        }
        jinn_core_types::attachment::AttachmentKind::Audio => {
            Attachment::audio(media_type.to_owned(), bytes.to_vec(), duration_ms)
        }
        jinn_core_types::attachment::AttachmentKind::Image => return None,
    }))
}

/// Transcodes a non-native image to PNG via the converter service (the Rust
/// decoder first, ImageMagick fallback). Errors when no stage of the chain
/// can convert the image.
fn convert_to_png_attachment(
    path: &MarkedPathBuf<Absolute>,
    converter: &ImageConverterService,
) -> Result<Attachment, Report<ImageResolveError>> {
    let png_bytes = converter
        .convert_to_png(path)
        .change_context(ImageResolveError)
        .attach(path.to_string())?;
    Ok(Attachment::image(String::from("image/png"), png_bytes))
}

/// The classified, (possibly) transcoded contents of one image file.
///
/// The single-file counterpart of [`ResolveOutcome`]: unlike the batch
/// resolver — which silently degrades missing and non-image files — the
/// single-file resolver reports every condition as a typed outcome so a
/// caller (the `read_image` tool) can fail loudly with a reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImage {
    /// The resolved media type (the native type, or `image/png` after
    /// transcoding).
    pub media_type: String,
    /// The image bytes.
    pub bytes: Vec<u8>,
}

/// Why a single file could not be resolved to an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageFileError {
    /// The path does not exist or could not be read.
    Missing,
    /// The file exists but its bytes are not a recognized image.
    NotAnImage,
    /// The file is a recognizable image but ImageMagick is unavailable or
    /// the transcode failed.
    ConversionUnavailable,
}

/// Resolves one file to an image, reporting every failure mode as a typed
/// outcome instead of degrading.
///
/// This is the single-file counterpart of [`resolve_attachments_blocking`]:
/// the batch resolver degrades silently because a `@word` that is not a file
/// is usually prose, while `read_image` was called *because* the model
/// believed the path held an image — every failure is worth naming.
///
/// # Errors
///
/// Returns [`ImageFileError::Missing`] when the path cannot be read,
/// [`ImageFileError::NotAnImage`] when the bytes are not a recognized image,
/// and [`ImageFileError::ConversionUnavailable`] when a transcode-needing
/// file cannot be converted (ImageMagick missing or the conversion failed).
///
/// Blocking; callers must run it inside `spawn_blocking`.
pub fn resolve_image_file_blocking(
    path: &MarkedPathBuf<Absolute>,
    converter: &ImageConverterService,
) -> Result<ResolvedImage, ImageFileError> {
    let bytes = std::fs::read(path).map_err(|_io| ImageFileError::Missing)?;
    match classify_image_bytes(&bytes) {
        ImageKind::Native { media_type } => Ok(ResolvedImage {
            media_type: media_type.to_owned(),
            bytes,
        }),
        ImageKind::NeedsConversion => {
            let png_bytes = converter
                .convert_to_png(path)
                .map_err(|_conv| ImageFileError::ConversionUnavailable)?;
            Ok(ResolvedImage {
                media_type: String::from("image/png"),
                bytes: png_bytes,
            })
        }
        ImageKind::NotAnImage => Err(ImageFileError::NotAnImage),
    }
}

/// Renders a resolution-failure [`Report`] into a user-facing message.
///
/// Walks the report's frames for the strings attached along the way — the
/// path that failed, the size and the cap — newest first, and ends with the
/// error itself. The error alone names only that a file failed; the
/// attachments are what tell the user which one and why.
#[must_use]
pub fn format_attachment_error(report: &Report<ImageResolveError>) -> String {
    let mut parts: Vec<String> = report
        .frames()
        .filter_map(|frame| frame.downcast_ref::<String>().cloned())
        .collect();
    parts.reverse();
    parts.push(report.to_string());
    format!("Could not attach file: {}", parts.join(": "))
}

/// Why in-memory image bytes could not become an attachment.
///
/// The bytes-based counterpart of [`ImageFileError`]: a paste or an upload
/// has no file to be missing, so the failure modes are the bytes' own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageBytesError {
    /// The bytes are not a recognized image format at all — neither native
    /// nor convertible. A data URL or fetched body carrying HTML, JSON, or
    /// truncated bytes lands here.
    NotAnImage,
    /// The bytes are a recognizable image but the conversion chain (the Rust
    /// decoder first, ImageMagick fallback second) could not transcode them.
    ConversionUnavailable,
}

/// Turns in-memory image bytes into an [`Attachment`], the bytes-based
/// counterpart of [`resolve_image_file_blocking`].
///
/// Native formats (PNG/JPEG/GIF/WEBP) attach as-is; a recognizable
/// non-native image (HEIC, AVIF, TIFF, BMP, …) transcodes to PNG through the
/// converter service; anything else reports [`ImageBytesError::NotAnImage`].
/// The the web UI composer's send boundary calls this inside `spawn_blocking`.
///
/// Blocking; callers must run it inside `spawn_blocking`.
///
/// # Errors
///
/// Returns [`ImageBytesError::ConversionUnavailable`] when a
/// conversion-needing image cannot be transcoded.
pub fn ingest_image_bytes_blocking(
    bytes: Vec<u8>,
    converter: &ImageConverterService,
) -> Result<Attachment, ImageBytesError> {
    match classify_image_bytes(&bytes) {
        ImageKind::Native { media_type } => Ok(Attachment::image(media_type.to_owned(), bytes)),
        ImageKind::NeedsConversion => {
            let png_bytes = converter
                .convert_to_png_bytes(&bytes)
                .map_err(|_conv| ImageBytesError::ConversionUnavailable)?;
            Ok(Attachment::image(String::from("image/png"), png_bytes))
        }
        ImageKind::NotAnImage => Err(ImageBytesError::NotAnImage),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "test code"
    )]

    use std::sync::{Arc, Mutex};

    use error_stack::Report;
    use marked_path::MarkedPathAccess;
    use rstest::rstest;

    use super::*;
    use crate::image_convert::UnavailableConverter;
    use crate::image_convert::converter::{
        FallbackConverter, ImageConversionError, ImageConverter,
    };

    /// A fake converter that returns canned PNG bytes or fails, recording its
    /// calls so tests can assert conversion was/wasn't attempted.
    #[derive(Default)]
    struct FakeConverter {
        available: bool,
        fail: bool,
        calls: Mutex<Vec<MarkedPathBuf<Absolute>>>,
    }

    impl ImageConverter for FakeConverter {
        fn name(&self) -> &'static str {
            "Fake"
        }
        fn convert_to_png(
            &self,
            input: &MarkedPathBuf<Absolute>,
        ) -> Result<Vec<u8>, Report<ImageConversionError>> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(input.clone());
            if !self.available {
                return Err(Report::new(ImageConversionError));
            }
            if self.fail {
                Err(Report::new(ImageConversionError))
            } else {
                Ok(b"\x89PNG\r\n\x1a\nfake".to_vec())
            }
        }
        fn is_available(&self) -> bool {
            self.available
        }
    }

    fn service(available: bool, fail: bool) -> ImageConverterService {
        ImageConverterService::new(Arc::new(FakeConverter {
            available,
            fail,
            calls: Mutex::new(Vec::new()),
        }))
    }

    fn png_bytes() -> Vec<u8> {
        b"\x89PNG\r\n\x1a\nbody".to_vec()
    }

    // -- ingest_image_bytes_blocking (bytes-based ingestion) ---------------

    #[rstest]
    fn ingest_bytes_attaches_native_png_as_is() {
        // Given native PNG bytes and a converter that would fail if called.
        let bytes = png_bytes();
        let converter = service(false, false);

        // When ingesting the bytes.
        let result = ingest_image_bytes_blocking(bytes.clone(), &converter);

        // Then the attachment carries the original bytes and media type —
        // native formats never touch the converter.
        let attachment = result.expect("native png attaches");
        assert_eq!(attachment.media_type(), "image/png");
        assert_eq!(attachment.data(), bytes.as_slice());
    }

    #[rstest]
    fn ingest_bytes_transcodes_recognizable_non_native_image() {
        // Given HEIC-shaped bytes (ftyp + heic brand — recognizable,
        // non-native) and a working converter.
        let mut heic = vec![0x00, 0x00, 0x00, 0x08];
        heic.extend_from_slice(b"ftypheicpayload");
        let converter = service(true, false);

        // When ingesting the bytes.
        let result = ingest_image_bytes_blocking(heic, &converter);

        // Then the attachment is the converter's PNG output.
        let attachment = result.expect("heic transcodes");
        assert_eq!(attachment.media_type(), "image/png");
        assert_eq!(attachment.data(), b"\x89PNG\r\n\x1a\nfake");
    }

    #[rstest]
    fn ingest_bytes_refuses_unrecognizable_bytes() {
        // Given bytes that are not any known image format.
        let bytes = b"<html>not an image</html>".to_vec();
        let converter = service(true, false);

        // When ingesting the bytes.
        let result = ingest_image_bytes_blocking(bytes, &converter);

        // Then the refusal names the bytes not-an-image (the composer's
        // send boundary surfaces this to the page as a refusal).
        assert_eq!(result.unwrap_err(), ImageBytesError::NotAnImage);
    }

    #[rstest]
    fn ingest_bytes_reports_conversion_unavailability() {
        // Given HEIC-shaped bytes and a converter whose chain fails.
        let mut heic = vec![0x00, 0x00, 0x00, 0x08];
        heic.extend_from_slice(b"ftypheicpayload");
        let converter = service(false, false);

        // When ingesting the bytes.
        let result = ingest_image_bytes_blocking(heic, &converter);

        // Then the refusal is the typed conversion failure, not NotAnImage.
        assert_eq!(result.unwrap_err(), ImageBytesError::ConversionUnavailable);
    }

    /// Wraps a resolved path in a `PendingPath` with the basename as the raw
    /// token body — sufficient for resolver tests (only `abs` drives I/O).
    fn pending(path: impl Into<MarkedPathBuf<Absolute>>) -> PendingPath {
        let abs = path.into();
        let raw = abs
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        PendingPath { raw, abs }
    }
    #[rstest::rstest]
    #[test]
    fn native_png_attaches_without_conversion() {
        // Given a native PNG file.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("native.png")
            .expect("temp root joins a bare name");
        std::fs::write(&path, png_bytes()).expect("write");
        let converter = service(true, false);

        // When resolving.
        let result = resolve_attachments_blocking(&[pending(path)], &converter);

        // Then exactly one image/png attachment is returned (none degraded).
        let outcome = result.expect("resolve");
        assert_eq!(outcome.attachments.len(), 1);
        assert_eq!(outcome.attachments[0].media_type(), "image/png");
        assert_eq!(outcome.degraded, [] as [jinn_core_types::ResolvedToken; 0]);
    }

    #[rstest::rstest]
    #[test]
    fn non_native_image_is_converted_when_converter_available() {
        // Given a recognizable-but-non-native image (HEIC magic bytes).
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("photo.heic")
            .expect("temp root joins a bare name");
        // ftyp box: [size][ftyp][brand=heic]
        let mut heic = vec![0x00, 0x00, 0x00, 0x08];
        heic.extend_from_slice(b"ftyp");
        heic.extend_from_slice(b"heic");
        heic.extend_from_slice(b"payload");
        std::fs::write(&path, &heic).expect("write");
        let converter = service(true, false);

        // When resolving.
        let result = resolve_attachments_blocking(&[pending(path)], &converter);

        // Then a converted image/png attachment is returned (none degraded).
        let outcome = result.expect("resolve");
        assert_eq!(outcome.attachments.len(), 1);
        assert_eq!(outcome.attachments[0].media_type(), "image/png");
        assert_eq!(outcome.degraded, [] as [jinn_core_types::ResolvedToken; 0]);
    }

    #[rstest::rstest]
    #[test]
    fn non_native_image_errors_when_converter_unavailable() {
        // Given a non-native image and an unavailable converter.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("photo.heic")
            .expect("temp root joins a bare name");
        let mut heic = vec![0x00, 0x00, 0x00, 0x08];
        heic.extend_from_slice(b"ftypheicpayload");
        std::fs::write(&path, &heic).expect("write");
        let converter = service(false, false);

        // When resolving.
        let result = resolve_attachments_blocking(&[pending(path)], &converter);

        // Then it errors.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn non_native_image_errors_when_conversion_fails() {
        // Given a non-native image and a failing converter.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("photo.heic")
            .expect("temp root joins a bare name");
        let mut heic = vec![0x00, 0x00, 0x00, 0x08];
        heic.extend_from_slice(b"ftypheicpayload");
        std::fs::write(&path, &heic).expect("write");
        let converter = service(true, true);

        // When resolving.
        let result = resolve_attachments_blocking(&[pending(path)], &converter);

        // Then it errors.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn not_an_image_degrades() {
        // Given a non-image file.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("notes.txt")
            .expect("temp root joins a bare name");
        std::fs::write(&path, b"hello world").expect("write");
        let converter = service(true, false);

        // When resolving.
        let result = resolve_attachments_blocking(&[pending(path.clone())], &converter);

        // Then it degrades: no error, no attachment, path in degraded set.
        let outcome = result.expect("resolve");
        assert_eq!(outcome.attachments, [] as [jinn_core_types::Attachment; 0]);
        assert_eq!(outcome.degraded.len(), 1);
        assert_eq!(outcome.degraded[0].abs, path);
    }

    #[rstest::rstest]
    #[test]
    fn a_webm_file_attaches_as_a_video_clip() {
        // Given a file whose bytes are an EBML (WebM) header.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("take.webm")
            .expect("temp root joins a bare name");
        std::fs::write(&path, [0x1A, 0x45, 0xDF, 0xA3, 0x00, 0x01]).expect("write");
        let converter = service(false, false);

        // When resolving it as an `@path`.
        let outcome =
            resolve_attachments_blocking(&[pending(path.clone())], &converter).expect("resolve");

        // Then it is a video attachment with the file's bytes — no converter ran.
        assert_eq!(outcome.attachments.len(), 1);
        assert!(outcome.attachments[0].is_video());
        assert_eq!(outcome.attachments[0].media_type(), "video/webm");
        assert_eq!(outcome.attachments[0].data().len(), 6);
        assert_eq!(outcome.degraded, [] as [jinn_core_types::ResolvedToken; 0]);
    }

    #[rstest::rstest]
    #[test]
    fn a_wav_file_attaches_as_an_audio_clip() {
        // Given a file whose bytes are a RIFF/WAVE header.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("note.wav")
            .expect("temp root joins a bare name");
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&[0x24, 0, 0, 0]);
        bytes.extend_from_slice(b"WAVEfmt ");
        std::fs::write(&path, bytes).expect("write");
        let converter = service(false, false);

        // When resolving it as an `@path`.
        let outcome = resolve_attachments_blocking(&[pending(path)], &converter).expect("resolve");

        // Then it is an audio attachment.
        assert_eq!(outcome.attachments.len(), 1);
        assert!(outcome.attachments[0].is_audio());
        assert_eq!(outcome.attachments[0].media_type(), "audio/wav");
    }

    #[rstest::rstest]
    #[test]
    fn an_audio_clip_over_its_cap_is_a_hard_error_naming_size_and_cap() {
        // Given a WAV file of 20 MB + 1 bytes.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("long.wav")
            .expect("temp root joins a bare name");
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&[0x24, 0, 0, 0]);
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.resize(crate::media::MAX_AUDIO_BYTES + 1, 0);
        std::fs::write(&path, &bytes).expect("write");
        let converter = service(false, false);

        // When resolving it as an `@path`.
        let report =
            resolve_attachments_blocking(&[pending(path)], &converter).expect_err("over the cap");

        // Then the error's sentence names the size and the cap — a clip the
        // user meant to attach is never silently dropped.
        let sentence = format_attachment_error(&report);
        assert!(sentence.contains("20.0 MB"), "{sentence}");
        assert!(sentence.contains("the limit is 20.0 MB"), "{sentence}");
    }

    #[rstest::rstest]
    #[test]
    fn missing_file_degrades() {
        // Given a path to a nonexistent file under a temp root.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join_all(["nonexistent", "x.png"])
            .expect("name joins keep the base absolute");
        let converter = service(true, false);

        // When resolving.
        let result = resolve_attachments_blocking(&[pending(path.clone())], &converter);

        // Then it degrades: no error, no attachment, path in degraded set.
        let outcome = result.expect("resolve");
        assert_eq!(outcome.attachments, [] as [jinn_core_types::Attachment; 0]);
        assert_eq!(outcome.degraded.len(), 1);
        assert_eq!(outcome.degraded[0].abs, path);
    }

    #[rstest::rstest]
    #[test]
    fn mixed_native_and_non_native_all_resolve() {
        // Given one native PNG and one non-native HEIC.
        let tmp = jinn_testutil::tempdir();
        let png_path = tmp.path.join("a.png").expect("temp root joins a bare name");
        std::fs::write(&png_path, png_bytes()).expect("write");
        let heic_path = tmp
            .path
            .join("b.heic")
            .expect("temp root joins a bare name");
        let mut heic = vec![0x00, 0x00, 0x00, 0x08];
        heic.extend_from_slice(b"ftypheicpayload");
        std::fs::write(&heic_path, &heic).expect("write");
        let converter = service(true, false);

        // When resolving both.
        let result =
            resolve_attachments_blocking(&[pending(png_path), pending(heic_path)], &converter);

        // Then two image/png attachments are returned (none degraded).
        let outcome = result.expect("resolve");
        assert_eq!(outcome.attachments.len(), 2);
        assert_eq!(outcome.attachments[0].media_type(), "image/png");
        assert_eq!(outcome.attachments[1].media_type(), "image/png");
        assert_eq!(outcome.degraded, [] as [jinn_core_types::ResolvedToken; 0]);
    }

    #[rstest::rstest]
    #[test]
    fn mixed_native_png_and_missing_path_attaches_and_degrades() {
        // Given one native PNG and one nonexistent path in the same batch.
        let tmp = jinn_testutil::tempdir();
        let png_path = tmp.path.join("a.png").expect("temp root joins a bare name");
        std::fs::write(&png_path, png_bytes()).expect("write");
        let missing_path = tmp
            .path
            .join_all(["nonexistent", "b.png"])
            .expect("name joins keep the base absolute");
        let converter = service(true, false);

        // When resolving both.
        let result = resolve_attachments_blocking(
            &[pending(png_path), pending(missing_path.clone())],
            &converter,
        );

        // Then one attachment and one degraded path; no error.
        let outcome = result.expect("resolve");
        assert_eq!(outcome.attachments.len(), 1);
        assert_eq!(outcome.attachments[0].media_type(), "image/png");
        assert_eq!(outcome.degraded.len(), 1);
        assert_eq!(outcome.degraded[0].abs, missing_path);
    }

    /// A minimal valid 1x1 24-bit BMP (BITMAPINFOHEADER, bottom-up, no
    /// compression), generated once with `magick -size 1x1 xc:lime -depth 8
    /// BMP3:` and inlined so tests never shell out. 58 bytes, matching the
    /// header's declared file size (bytes 2–6) and pixel-data offset 54; the
    /// 4-byte pixel row is one lime pixel in BGR (`00 ff 00`) plus its pad.
    /// The `image` crate decodes BMP in-process, so a BMP input proves the
    /// production chain's primary stage converted it.
    const BMP1X1: &[u8] = &[
        0x42, 0x4d, 0x3a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x00, 0x28,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x18, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00,
    ];

    /// The production conversion chain with an unavailable fallback stage —
    /// the strictest possible version of "ImageMagick missing".
    fn production_chain_without_fallback() -> ImageConverterService {
        ImageConverterService::new(Arc::new(FallbackConverter::with_fallback(Arc::new(
            UnavailableConverter,
        ))))
    }

    #[rstest::rstest]
    #[test]
    fn bmp_file_resolves_through_the_rust_decoder_without_imagemagick() {
        // Given a BMP file and the production chain whose fallback is
        // unavailable.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("tiny.bmp")
            .expect("temp root joins a bare name");
        std::fs::write(&path, BMP1X1).expect("write bmp");
        let converter = production_chain_without_fallback();

        // When resolving the single file.
        let resolved = resolve_image_file_blocking(&path, &converter).expect("resolves");

        // Then it came back as PNG — the primary Rust decoder converted it,
        // since the fallback stage can convert nothing.
        assert_eq!(resolved.media_type, "image/png");
        assert!(resolved.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[rstest::rstest]
    #[test]
    fn bmp_attachment_converts_through_the_rust_decoder_without_imagemagick() {
        // Given a BMP file and the production chain whose fallback is
        // unavailable.
        let tmp = jinn_testutil::tempdir();
        let path = tmp
            .path
            .join("tiny.bmp")
            .expect("temp root joins a bare name");
        std::fs::write(&path, BMP1X1).expect("write bmp");
        let converter = production_chain_without_fallback();

        // When resolving it through the batch `@path` resolver.
        let outcome =
            resolve_attachments_blocking(&[pending(path.clone())], &converter).expect("resolves");

        // Then exactly one image/png attachment is returned (none degraded) —
        // the primary Rust decoder did the conversion.
        assert_eq!(outcome.attachments.len(), 1);
        assert_eq!(outcome.attachments[0].media_type(), "image/png");
        assert_eq!(outcome.degraded, [] as [jinn_core_types::ResolvedToken; 0]);
    }
}
