//! Clip upload: a video or audio recording's bytes reach the server over
//! HTTP and wait, under an id, for the send that carries them.
//!
//! A clip is too large for a WebSocket frame — a minute of video is tens of
//! megabytes, and a frame that size would stall every other message on the
//! socket for seconds — so the page `POST`s the bytes here and the `Send`
//! that follows names the upload by id. The socket never carries a clip's
//! bytes at any size. The image path is unchanged: an image is small, rides
//! base64 on the socket as it always has, and never touches this module.
//!
//! What happens at the boundary, in order: the body is read whole (bounded
//! by [`MAX_UPLOAD_BYTES`], so a browser that lies about its size cannot
//! make the server hold more than the largest clip it would accept), the
//! kind is decided by the `Content-Type` prefix, and the kind's cap is
//! applied before anything is kept. A clip over its cap is refused with one
//! sentence naming its size and the cap; a kept clip is staged under a
//! fresh id and the id is the whole response.
//!
//! A staged clip lives until the send that names it takes it, or until the
//! instance stops. Nothing writes a clip to disk here: a clip enters history
//! only through the send that attaches it, so a refusal never leaves a
//! partial attachment in `entry_blobs`.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use jinn_core_types::attachment::{Attachment, AttachmentKind};

/// The most bytes a video clip may hold — the shared cap every path that
/// takes a clip applies. `doc/media-limits.md` has the comparison.
pub const MAX_VIDEO_BYTES: usize = jinn_llm_support::media::MAX_VIDEO_BYTES;

/// The most bytes an audio clip may hold — the shared cap, named here so
/// the slice's own tests and `doc/media-limits.md` read one spelling.
#[cfg(test)]
pub const MAX_AUDIO_BYTES: usize = jinn_llm_support::media::MAX_AUDIO_BYTES;

/// The most bytes the upload route will read from one request: the larger
/// cap, so the route can measure an oversized clip and name its size in the
/// refusal rather than cut the read short.
pub const MAX_UPLOAD_BYTES: usize = MAX_VIDEO_BYTES + 1024 * 1024;

/// One clip waiting for its send: the attachment it will become, and the
/// name the chip showed.
#[derive(Debug, Clone)]
pub struct StagedClip {
    /// The attachment the send will carry.
    pub attachment: Attachment,
}

/// Every clip waiting for its send, by id.
///
/// Shared by the HTTP handler that stages and the dispatch that takes, so
/// the two do not need to meet. A clip is taken — removed — by the send
/// that names it, so one upload is one send.
#[derive(Debug, Clone, Default)]
pub struct UploadStaging(Arc<Mutex<HashMap<String, StagedClip>>>);

impl UploadStaging {
    /// Stages a clip under a fresh id, and returns the id.
    pub fn stage(&self, clip: StagedClip) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.clone(), clip);
        id
    }

    /// Takes every staged clip the ids name, in order, or `None` when any
    /// id names nothing — in which case nothing is taken at all.
    ///
    /// All-or-nothing on purpose: a send that names three clips and finds
    /// two is refused whole, and the two it would have taken stay staged
    /// under the ids the page still holds, for the retry that follows.
    pub fn take_all(&self, ids: &[String]) -> Option<Vec<StagedClip>> {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if ids.iter().any(|id| !map.contains_key(id)) {
            return None;
        }
        Some(ids.iter().filter_map(|id| map.remove(id)).collect())
    }

    /// Whether a staged clip is held under this id.
    #[must_use]
    pub fn peek(&self, id: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }

    /// Takes the staged clip an id names, removing it from the staging.
    #[cfg(test)]
    pub fn take(&self, id: &str) -> Option<StagedClip> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id)
    }

    /// How many clips are waiting.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

/// Whether a clip of `bytes` bytes in `kind` fits its cap, and the refusal
/// sentence when it does not: the size, the cap, and the way out.
fn check_cap(kind: AttachmentKind, bytes: usize) -> Result<(), String> {
    let cap = jinn_llm_support::media::cap_for(kind).unwrap_or(0);
    if bytes > cap {
        return Err(format!(
            "this {kind} clip is {} but the limit is {} — trim it and try again",
            jinn_llm_support::media::human_size(bytes),
            jinn_llm_support::media::human_size(cap)
        ));
    }
    Ok(())
}

/// Builds the attachment an upload becomes, or the refusal sentence.
///
/// The one decision the route and the send share: the kind is the media
/// type's prefix, the cap is the kind's, and the duration is whatever the
/// page measured (absent when it could not).
pub fn staged_attachment(
    media_type: &str,
    duration_ms: Option<u64>,
    bytes: Vec<u8>,
) -> Result<Attachment, String> {
    let media_type = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    match AttachmentKind::of_media_type(&media_type) {
        AttachmentKind::Video => {
            check_cap(AttachmentKind::Video, bytes.len())?;
            Ok(Attachment::video(media_type, bytes, duration_ms))
        }
        AttachmentKind::Audio => {
            check_cap(AttachmentKind::Audio, bytes.len())?;
            Ok(Attachment::audio(media_type, bytes, duration_ms))
        }
        AttachmentKind::Image => {
            Err("this route takes a video or audio clip; an image rides the send".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[test]
    fn an_audio_clip_one_byte_over_its_cap_is_refused_naming_size_and_cap() {
        // Given an audio clip one byte over the cap.
        let bytes = vec![0u8; MAX_AUDIO_BYTES + 1];

        // When staging it.
        let refusal = staged_attachment("audio/webm", Some(1_000), bytes).expect_err("refuses");

        // Then the sentence names the kind, its size, and the cap.
        assert!(
            refusal.starts_with("this audio clip is 20.0 MB"),
            "{refusal}"
        );
        assert!(refusal.contains("the limit is 20.0 MB"), "{refusal}");
    }

    #[rstest]
    #[test]
    fn a_video_clip_one_byte_over_its_cap_is_refused() {
        // Given a video clip one byte over the cap.
        let bytes = vec![0u8; MAX_VIDEO_BYTES + 1];

        // When staging it.
        let refusal = staged_attachment("video/webm", None, bytes).expect_err("refuses");

        // Then the sentence names the kind and the cap.
        assert!(refusal.starts_with("this video clip is"), "{refusal}");
        assert!(refusal.contains("the limit is 50.0 MB"), "{refusal}");
    }

    #[rstest]
    #[test]
    fn an_audio_clip_at_exactly_its_cap_is_kept() {
        // Given an audio clip exactly at the cap.
        let bytes = vec![0u8; MAX_AUDIO_BYTES];

        // When staging it.
        let clip = staged_attachment("audio/webm", Some(90_000), bytes).expect("kept");

        // Then it is an audio attachment with its duration.
        assert!(clip.is_audio());
        assert_eq!(clip.duration_ms(), Some(90_000));
    }

    #[rstest]
    #[test]
    fn a_video_upload_becomes_a_video_attachment_with_its_type_and_duration() {
        // Given a video upload with a codec parameter on its type.
        let clip =
            staged_attachment("video/webm;codecs=vp8", Some(12_345), vec![1, 2]).expect("kept");

        // Then the attachment is a video with the bare type and the duration.
        assert!(clip.is_video());
        assert_eq!(clip.media_type(), "video/webm");
        assert_eq!(clip.duration_ms(), Some(12_345));
    }

    #[rstest]
    #[test]
    fn an_image_upload_is_refused_with_the_route_it_belongs_on() {
        // Given bytes typed as an image.
        // When staging them.
        let refusal = staged_attachment("image/png", None, vec![1]).expect_err("refuses");

        // Then the refusal says an image rides the send.
        assert!(refusal.contains("an image rides the send"), "{refusal}");
    }

    #[rstest]
    #[test]
    fn take_all_takes_nothing_when_one_id_is_missing() {
        // Given one staged clip, and a send naming it and an id that names nothing.
        let staging = UploadStaging::default();
        let kept = staging.stage(StagedClip {
            attachment: Attachment::video("video/webm".to_owned(), vec![1], None),
        });

        // When taking both.
        let taken = staging.take_all(&[kept.clone(), "no-such-id".to_owned()]);

        // Then nothing is taken and the staged clip is still there.
        assert!(taken.is_none());
        assert!(staging.take(&kept).is_some());
    }

    #[rstest]
    #[test]
    fn take_all_returns_the_clips_in_the_order_the_ids_name() {
        // Given two staged clips.
        let staging = UploadStaging::default();
        let first = staging.stage(StagedClip {
            attachment: Attachment::audio("audio/wav".to_owned(), vec![1], None),
        });
        let second = staging.stage(StagedClip {
            attachment: Attachment::audio("audio/wav".to_owned(), vec![2], None),
        });

        // When taking them in the other order.
        let taken = staging.take_all(&[second, first]).expect("both");

        // Then the clips come back in the order asked.
        let [later, earlier] = taken.as_slice() else {
            panic!("two staged clips, got {}", taken.len());
        };
        assert_eq!(later.attachment.data(), &[2]);
        assert_eq!(earlier.attachment.data(), &[1]);
    }

    #[rstest]
    #[test]
    fn a_staged_clip_is_taken_once_by_its_id() {
        // Given a staged clip.
        let staging = UploadStaging::default();
        let id = staging.stage(StagedClip {
            attachment: Attachment::video("video/webm".to_owned(), vec![1], None),
        });

        // When taking it twice.
        let first = staging.take(&id);
        let second = staging.take(&id);

        // Then the first take has it and the second finds nothing.
        assert!(first.is_some());
        assert!(second.is_none());
        assert_eq!(staging.len(), 0);
    }
}
