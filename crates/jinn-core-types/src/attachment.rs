//! Multimodal content attachments for LLM messages.
//!
//! [`Attachment`] is the protocol-level representation of non-text content
//! (images, and future media types) carried alongside the text of an
//! [`crate::llm_message::LlmMessage::User`] message. It is provider-agnostic: raw bytes are
//! stored, and per-provider base64 encoding happens in the request builders.
//!
//! The bytes are a shared handle ([`ImageBytes`]), not an owned vector. A
//! session's history is cloned whole on about a dozen per-turn paths — the
//! save snapshot, prompt assembly, the context-size pass — and every clone of
//! an entry used to carry a full copy of each image on it. A clone now copies
//! a pointer; one allocation of each image's bytes lives as long as any
//! entry, snapshot, or message still refers to it. The bytes are immutable,
//! so sharing them cannot let one holder observe another's edit.

use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// A non-text content attachment on a user message.
///
/// Designed as an extensible enum: only [`Attachment::Image`] is populated
/// today, but future variants (e.g. `Audio`) can be added without changing the
/// `LlmMessage::User` / `ChatEntryKind::User` shapes that carry `Vec<Attachment>`.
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
        Some(Self::Image {
            media_type: media_type.to_owned(),
            data: ImageBytes::new(data),
        })
    }

    /// Returns the MIME media type of this attachment.
    #[must_use]
    pub fn media_type(&self) -> &str {
        match self {
            Self::Image { media_type, .. } => media_type,
        }
    }

    /// Returns the raw (unencoded) bytes of this attachment.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        match self {
            Self::Image { data, .. } => data.as_slice(),
        }
    }

    /// The image's bytes as the shared handle every holder refers to.
    ///
    /// Equal handles — the same allocation — mean one copy of the image
    /// wherever two entries, snapshots, or messages hold it.
    #[must_use]
    pub fn image_bytes(&self) -> &ImageBytes {
        match self {
            Self::Image { data, .. } => data,
        }
    }

    /// Whether this attachment and `other` refer to the same image
    /// allocation: one copy of the bytes behind both.
    #[must_use]
    pub fn shares_bytes_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image { data: a, .. }, Self::Image { data: b, .. }) => {
                std::ptr::eq(a.as_slice(), b.as_slice())
            }
        }
    }

    /// Returns `true` if this is an image attachment.
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self, Self::Image { .. })
    }

    /// Renders this attachment as a base64 data URL (e.g.
    /// `data:image/png;base64,iVBOR...`).
    ///
    /// Used by provider request builders that embed image bytes inline.
    #[must_use]
    pub fn data_url(&self) -> String {
        use base64::Engine as _;
        match self {
            Self::Image { media_type, data } => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(data.as_slice());
                format!("data:{media_type};base64,{encoded}")
            }
        }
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
        assert_eq!(attachment.image_bytes().sharing_count(), 2);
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
}
