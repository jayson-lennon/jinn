//! Multimodal content attachments for LLM messages.
//!
//! [`Attachment`] is the protocol-level representation of non-text content
//! (images, video clips, and audio clips) carried alongside the text of an
//! [`crate::llm_message::LlmMessage::User`] message. It is provider-agnostic: raw bytes are
//! stored, and per-provider encoding happens in the request builders.
//!
//! The bytes are a shared handle ([`ImageBytes`]), not an owned vector. A
//! session's history is cloned whole on about a dozen per-turn paths — the
//! save snapshot, prompt assembly, the context-size pass — and every clone of
//! an entry used to carry a full copy of each image on it. A clone now copies
//! a pointer; one allocation of each attachment's bytes lives as long as any
//! entry, snapshot, or message still refers to it. The bytes are immutable,
//! so sharing them cannot let one holder observe another's edit.

use std::num::NonZeroU64;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// The kind of media an [`Attachment`] carries.
///
/// The one name every surface uses for "what the bytes are": the dispatch
/// gate maps it to the modality a model must declare, the provider wires map
/// it to their block shape, and the renderers map it to a player or a
/// placeholder. Kept beside the attachment rather than in the provider
/// crate's `Modality` so the core types stay free of that dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    /// A still image.
    Image,
    /// A video clip.
    Video,
    /// An audio clip.
    Audio,
}

impl AttachmentKind {
    /// The kind every stored row of this media type is, decided by the
    /// type's prefix: `image/…`, `video/…`, or `audio/…`.
    ///
    /// The session store keeps only a media type per blob row, so this is
    /// the one place a row's type becomes a variant. A type with none of
    /// the three prefixes is an image — the kind every row was before clips
    /// existed, so an unknown type on an old row reads back as what it was
    /// written as.
    #[must_use]
    pub fn of_media_type(media_type: &str) -> Self {
        if media_type.starts_with("video/") {
            Self::Video
        } else if media_type.starts_with("audio/") {
            Self::Audio
        } else {
            Self::Image
        }
    }

    /// The kind's name as the persisted form and the wire spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }
}

impl std::fmt::Display for AttachmentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A non-text content attachment on a user message.
///
/// Three kinds: a still [`Attachment::Image`], a [`Attachment::Video`]
/// clip, and an [`Attachment::Audio`] clip. Each carries its media type and
/// its bytes on a shared handle; a clip also carries how long it plays,
/// when the source knew. The `LlmMessage::User` / `ChatEntryKind::User`
/// shapes that carry `Vec<Attachment>` name no kind, so a new one is a
/// change here and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Attachment {
    /// An image attachment.
    Image {
        /// The image MIME type (e.g. `"image/png"`, `"image/jpeg"`).
        ///
        /// Guides the provider request block shape and the serialized data URL.
        media_type: String,
        /// The image's raw decoded bytes, shared across every holder.
        ///
        /// Serialized as the byte array it always was, so the stored form is
        /// unchanged; base64 encoding is applied only when building provider
        /// HTTP request bodies.
        data: ImageBytes,
    },
    /// A video clip.
    Video {
        /// The clip's MIME type (e.g. `"video/webm"`, `"video/mp4"`).
        media_type: String,
        /// The clip's bytes, shared across every holder exactly as an
        /// image's are.
        data: ImageBytes,
        /// How long the clip plays, in milliseconds — `None` when the
        /// source did not say (a file picked without a readable header).
        ///
        /// Carried so the transcript's placeholder and the composer's chip
        /// can say `0:12` without decoding anything. Held as a
        /// [`NonZeroU64`] so the `Option` fits in the `u64`'s own width:
        /// every entry clone copies this enum, and a wider `Option<u64>`
        /// measurably grew a turn's allocations.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "duration_ms_serde"
        )]
        duration_ms: Option<NonZeroU64>,
    },
    /// An audio clip.
    Audio {
        /// The clip's MIME type (e.g. `"audio/webm"`, `"audio/mp4"`).
        media_type: String,
        /// The clip's bytes, shared across every holder exactly as an
        /// image's are.
        data: ImageBytes,
        /// How long the clip plays, in milliseconds — `None` when the
        /// source did not say.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "duration_ms_serde"
        )]
        duration_ms: Option<NonZeroU64>,
    },
}

/// The persisted form of a clip's duration: a plain millisecond count, or
/// the field's absence — exactly what an `Option<u64>` would write.
mod duration_ms_serde {
    use std::num::NonZeroU64;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    // The two signature lints are the shape `serde(with)` requires: the
    // serialize hook takes the field by reference, whatever its width.
    #[expect(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's with-hook signature is fixed: the field arrives by reference"
    )]
    pub(crate) fn serialize<S: Serializer>(
        duration_ms: &Option<NonZeroU64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        duration_ms.map(NonZeroU64::get).serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<NonZeroU64>, D::Error> {
        // A stored zero reads as unknown: no clip plays for no time.
        Ok(Option::<u64>::deserialize(deserializer)?.and_then(NonZeroU64::new))
    }
}

/// The stored form of a duration in milliseconds, as the constructors take
/// it: `None` or a count.
fn duration_to_stored(duration_ms: Option<u64>) -> Option<NonZeroU64> {
    duration_ms.and_then(NonZeroU64::new)
}

/// An image's immutable bytes, shared by every entry, snapshot, and message
/// that carries the image.
///
/// Cloning is a pointer copy. The one allocation is freed when the last
/// holder drops — when no loaded session shows the image's entry any more.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ImageBytes(#[serde(with = "image_bytes_serde")] Arc<[u8]>);

mod image_bytes_serde {
    //! The persisted form of [`super::ImageBytes`]: a plain JSON byte array,
    //! exactly what the owned `Vec<u8>` wrote before the bytes were shared.

    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub(super) fn serialize<S: Serializer>(
        bytes: &Arc<[u8]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        bytes.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<[u8]>, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        Ok(Arc::from(bytes))
    }
}

impl ImageBytes {
    /// Wraps owned bytes as the one shared allocation.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::from(bytes))
    }

    /// The image's bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// The image's size in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the image holds no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The number of holders of this allocation, including this one.
    ///
    /// A test seam: it is how a test proves two entries share one copy
    /// instead of two.
    #[must_use]
    pub fn sharing_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

impl From<Vec<u8>> for ImageBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(bytes)
    }
}

impl From<ImageBytes> for Vec<u8> {
    fn from(bytes: ImageBytes) -> Self {
        bytes.0.to_vec()
    }
}

impl AsRef<[u8]> for ImageBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl PartialEq<[u8]> for ImageBytes {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

impl Deref for ImageBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl Attachment {
    /// Constructs an image attachment from raw bytes and a media type.
    #[must_use]
    pub fn image(media_type: String, data: Vec<u8>) -> Self {
        Self::Image {
            media_type,
            data: ImageBytes::new(data),
        }
    }

    /// Constructs a video clip attachment from raw bytes, a media type,
    /// and its playing time in milliseconds when known.
    #[must_use]
    pub fn video(media_type: String, data: Vec<u8>, duration_ms: Option<u64>) -> Self {
        Self::Video {
            media_type,
            data: ImageBytes::new(data),
            duration_ms: duration_to_stored(duration_ms),
        }
    }

    /// Constructs an audio clip attachment from raw bytes, a media type,
    /// and its playing time in milliseconds when known.
    #[must_use]
    pub fn audio(media_type: String, data: Vec<u8>, duration_ms: Option<u64>) -> Self {
        Self::Audio {
            media_type,
            data: ImageBytes::new(data),
            duration_ms: duration_to_stored(duration_ms),
        }
    }

    /// Constructs the attachment a stored blob row describes: a media type
    /// and bytes, routed to the kind the type's prefix names.
    ///
    /// The session store's read path. A row written before clips existed
    /// carries an `image/…` type and comes back an image, byte for byte.
    #[must_use]
    pub fn from_stored(media_type: String, data: Vec<u8>) -> Self {
        Self::from_stored_with_duration(media_type, data, None)
    }

    /// [`Self::from_stored`], with the clip's playing time the row kept
    /// beside its bytes. An image ignores the duration; a clip keeps it.
    #[must_use]
    pub fn from_stored_with_duration(
        media_type: String,
        data: Vec<u8>,
        duration_ms: Option<u64>,
    ) -> Self {
        match AttachmentKind::of_media_type(&media_type) {
            AttachmentKind::Image => Self::image(media_type, data),
            AttachmentKind::Video => Self::video(media_type, data, duration_ms),
            AttachmentKind::Audio => Self::audio(media_type, data, duration_ms),
        }
    }

    /// Parses a `data:<media_type>;base64,<payload>` URL into an image
    /// attachment — the inverse of [`Self::data_url`].
    ///
    /// Returns `None` for anything that is not a base64 data URL: a remote
    /// `http(s)://` URL, a relative path, or a non-base64 data URL. Only
    /// inline bytes round-trip; a model that references a remote image is
    /// told so by the importer rather than silently dropped.
    #[must_use]
    pub fn from_data_url(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("data:")?;
        let (media_type, payload) = rest.split_once(";base64,")?;
        if media_type.is_empty() || payload.is_empty() {
            return None;
        }
        let data = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .ok()?
        };
        Some(Self::from_stored(media_type.to_owned(), data))
    }

    /// Returns the MIME media type of this attachment.
    #[must_use]
    pub fn media_type(&self) -> &str {
        match self {
            Self::Image { media_type, .. }
            | Self::Video { media_type, .. }
            | Self::Audio { media_type, .. } => media_type,
        }
    }

    /// Returns the raw (unencoded) bytes of this attachment.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        match self {
            Self::Image { data, .. } | Self::Video { data, .. } | Self::Audio { data, .. } => {
                data.as_slice()
            }
        }
    }

    /// The attachment's bytes as the shared handle every holder refers to.
    ///
    /// Equal handles — the same allocation — mean one copy of the bytes
    /// wherever two entries, snapshots, or messages hold it.
    #[must_use]
    pub fn bytes(&self) -> &ImageBytes {
        match self {
            Self::Image { data, .. } | Self::Video { data, .. } | Self::Audio { data, .. } => data,
        }
    }

    /// Whether this attachment and `other` refer to the same byte
    /// allocation: one copy of the bytes behind both.
    #[must_use]
    pub fn shares_bytes_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image { data: a, .. }, Self::Image { data: b, .. })
            | (Self::Video { data: a, .. }, Self::Video { data: b, .. })
            | (Self::Audio { data: a, .. }, Self::Audio { data: b, .. }) => {
                std::ptr::eq(a.as_slice(), b.as_slice())
            }
            _ => false,
        }
    }

    /// The kind of media this attachment carries.
    #[must_use]
    pub fn kind(&self) -> AttachmentKind {
        match self {
            Self::Image { .. } => AttachmentKind::Image,
            Self::Video { .. } => AttachmentKind::Video,
            Self::Audio { .. } => AttachmentKind::Audio,
        }
    }

    /// Returns `true` if this is an image attachment.
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self, Self::Image { .. })
    }

    /// Returns `true` if this is a video clip.
    #[must_use]
    pub fn is_video(&self) -> bool {
        matches!(self, Self::Video { .. })
    }

    /// Returns `true` if this is an audio clip.
    #[must_use]
    pub fn is_audio(&self) -> bool {
        matches!(self, Self::Audio { .. })
    }

    /// How long a clip plays, in milliseconds — `None` for an image, and
    /// for a clip whose source did not say.
    #[must_use]
    pub fn duration_ms(&self) -> Option<u64> {
        match self {
            Self::Image { .. } => None,
            Self::Video { duration_ms, .. } | Self::Audio { duration_ms, .. } => {
                duration_ms.map(u64::from)
            }
        }
    }

    /// The base64 of the attachment's bytes, with no prefix — the payload
    /// a provider's `input_audio.data` field takes.
    #[must_use]
    pub fn base64(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(self.data())
    }

    /// Renders this attachment as a base64 data URL (e.g.
    /// `data:image/png;base64,iVBOR...`).
    ///
    /// Used by provider request builders and the HTML export, which embed
    /// bytes inline.
    #[must_use]
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type(), self.base64())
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
    use super::*;

    #[rstest::rstest]
    fn image_attachment_roundtrips() {
        // Given an image attachment.
        let attachment = Attachment::image("image/png".to_owned(), vec![1, 2, 3]);

        // When serializing and deserializing.
        let json = serde_json::to_string(&attachment).expect("serialize");
        let back: Attachment = serde_json::from_str(&json).expect("deserialize");

        // Then it roundtrips.
        assert_eq!(back, attachment);
    }

    #[rstest::rstest]
    fn image_attachment_tagged_with_kind() {
        // Given an image attachment.
        let attachment = Attachment::image("image/png".to_owned(), vec![]);

        // When serializing.
        let json = serde_json::to_string(&attachment).expect("serialize");

        // Then the JSON is tagged with "kind": "image".
        assert!(json.contains(r#""kind":"image""#));
        assert!(json.contains(r#""media_type":"image/png""#));
    }

    #[rstest::rstest]
    fn accessors_return_image_fields() {
        // Given an image attachment.
        let attachment = Attachment::image("image/jpeg".to_owned(), vec![10, 20, 30]);

        // When reading the accessors.
        // Then they return the expected fields.
        assert_eq!(attachment.media_type(), "image/jpeg");
        assert_eq!(attachment.data(), &[10, 20, 30]);
        assert!(attachment.is_image());
    }

    #[rstest::rstest]
    fn data_url_emits_base64_data_url() {
        // Given an image attachment.
        let attachment = Attachment::image("image/png".to_owned(), vec![1, 2, 3]);

        // When rendering the data URL.
        let url = attachment.data_url();

        // Then it is a base64 data URL with the media type.
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.ends_with("AQID"));
    }

    /// The attachments on a user entry's clone.
    fn attachments_of_image(entry: &crate::ChatEntry) -> Vec<Attachment> {
        let crate::ChatEntryKind::User { attachments, .. } = &entry.kind else {
            panic!("expected a user entry");
        };
        attachments.clone()
    }

    #[rstest::rstest]
    fn cloning_an_attachment_shares_the_bytes() {
        // Given an attachment holding one image.
        let attachment = Attachment::image("image/png".to_owned(), vec![1, 2, 3]);

        // When cloning it.
        let clone = attachment.clone();

        // Then both refer to the one allocation.
        assert!(attachment.shares_bytes_with(&clone));
        // And that allocation has exactly two holders.
        assert_eq!(attachment.bytes().sharing_count(), 2);
    }

    #[rstest::rstest]
    fn image_bytes_are_freed_with_the_last_holder() {
        // Given bytes whose only other holder is dropped.
        let bytes = ImageBytes::new(vec![1, 2, 3]);
        let weak = {
            let held = bytes.clone();
            assert_eq!(held.sharing_count(), 2);
            std::sync::Arc::downgrade(&held.0)
        };

        // When the last holder drops.
        drop(bytes);

        // Then the allocation is gone.
        assert!(weak.upgrade().is_none());
    }

    #[rstest::rstest]
    fn image_bytes_serialize_as_the_byte_array_they_always_did() {
        // Given an attachment holding one image.
        let attachment = Attachment::image("image/png".to_owned(), vec![1, 2, 3]);

        // When serializing it.
        let json = serde_json::to_string(&attachment).expect("serialize");

        // Then the form is the stored one: a JSON number array, byte for byte.
        assert_eq!(
            json,
            r#"{"kind":"image","media_type":"image/png","data":[1,2,3]}"#
        );
    }

    #[rstest::rstest]
    fn a_user_entry_clone_shares_the_image_with_its_source() {
        // Given a user entry carrying one image.
        let entry = crate::ChatEntry::user_with_attachments(
            "look",
            vec![Attachment::image("image/png".to_owned(), vec![7; 128])],
        );

        // When cloning the entry.
        let clone = entry.clone();

        let crate::ChatEntryKind::User { attachments, .. } = &entry.kind else {
            panic!("expected a user entry");
        };

        // Then the clone's image is the source's allocation, not a copy.
        assert!(attachments[0].shares_bytes_with(&attachments_of_image(&clone)[0]));
    }

    #[rstest::rstest]
    #[case(Attachment::image("image/png".to_owned(), vec![1]), AttachmentKind::Image, "image")]
    #[case(
        Attachment::video("video/webm".to_owned(), vec![2], Some(12_000)),
        AttachmentKind::Video,
        "video"
    )]
    #[case(
        Attachment::audio("audio/webm".to_owned(), vec![3], Some(90_000)),
        AttachmentKind::Audio,
        "audio"
    )]
    fn each_kind_roundtrips_through_serde(
        #[case] attachment: Attachment,
        #[case] kind: AttachmentKind,
        #[case] tag: &str,
    ) {
        // Given one attachment of the kind.
        // When serializing and deserializing.
        let json = serde_json::to_string(&attachment).expect("serialize");
        let back: Attachment = serde_json::from_str(&json).expect("deserialize");

        // Then it comes back the same, tagged with its kind.
        assert_eq!(back, attachment);
        assert_eq!(back.kind(), kind);
        assert!(json.contains(&format!(r#""kind":"{tag}""#)));
    }

    #[rstest::rstest]
    #[case("image/png", AttachmentKind::Image)]
    #[case("video/webm", AttachmentKind::Video)]
    #[case("video/mp4", AttachmentKind::Video)]
    #[case("audio/webm", AttachmentKind::Audio)]
    #[case("audio/mp4", AttachmentKind::Audio)]
    #[case("audio/wav", AttachmentKind::Audio)]
    fn a_media_types_prefix_decides_its_kind(
        #[case] media_type: &str,
        #[case] kind: AttachmentKind,
    ) {
        // Given a media type.
        // When asking its kind.
        // Then the prefix decides.
        assert_eq!(AttachmentKind::of_media_type(media_type), kind);
    }

    #[rstest::rstest]
    #[case("video/webm", vec![9, 9], AttachmentKind::Video)]
    #[case("audio/ogg", vec![7], AttachmentKind::Audio)]
    #[case("image/png", vec![8, 8, 8], AttachmentKind::Image)]
    fn a_stored_row_comes_back_as_its_kind(
        #[case] media_type: &str,
        #[case] data: Vec<u8>,
        #[case] kind: AttachmentKind,
    ) {
        // Given a media type and bytes as a blob row carries them.
        // When building the attachment.
        let attachment = Attachment::from_stored(media_type.to_owned(), data.clone());

        // Then it is the kind the type names, with the type and the bytes.
        assert_eq!(attachment.kind(), kind);
        assert_eq!(attachment.media_type(), media_type);
        assert_eq!(attachment.data(), data);
        assert_eq!(attachment.duration_ms(), None);
    }

    #[rstest::rstest]
    fn a_clip_clone_shares_the_bytes_like_an_image() {
        // Given a video clip attachment.
        let clip = Attachment::video("video/webm".to_owned(), vec![1, 2, 3], Some(1_000));

        // When cloning it.
        let clone = clip.clone();

        // Then both refer to the one allocation.
        assert!(clip.shares_bytes_with(&clone));
        assert_eq!(clip.bytes().sharing_count(), 2);
        assert_eq!(clone.duration_ms(), Some(1_000));
    }

    #[rstest::rstest]
    fn a_data_url_carries_the_media_type_for_every_kind() {
        // Given an audio clip.
        let clip = Attachment::audio("audio/wav".to_owned(), vec![1, 2, 3], None);

        // When rendering the data URL.
        // Then it is a base64 data URL for that type.
        assert_eq!(clip.data_url(), "data:audio/wav;base64,AQID");
        assert_eq!(clip.base64(), "AQID");
    }
}
