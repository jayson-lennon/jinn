//! A provider's opaque reasoning item, kept with the tool call it precedes.
//!
//! OpenAI's Responses API returns a hidden `reasoning` item ahead of each tool
//! call a reasoning model makes, and refuses the next request — the one
//! carrying the tool's result — unless that item is sent back verbatim. With
//! `store: false` the item is an encrypted blob the client cannot read, only
//! carry. [`ReasoningItem`] is that carrier: the item's JSON, held once and
//! shared by every entry, snapshot, and message that refers to it.
//!
//! The item belongs to one backend's wire. Every other backend ignores it,
//! and nothing outside the Responses request builder reads inside it.

use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The `media_type` a persisted reasoning item is stored under in
/// `entry_blobs`, distinguishing it from an image attachment's row.
pub const REASONING_ITEM_MEDIA_TYPE: &str = "application/vnd.jinn.reasoning-item+json";

/// A provider reasoning item, as the JSON the provider returned.
///
/// The text is shared: cloning copies a pointer, so the per-turn paths that
/// clone a whole history carry no copy of the blob. An item is parsed once,
/// on construction, so a holder can trust the text is well-formed JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningItem(Arc<str>);

/// An item's text was not a JSON object.
#[derive(Debug, wherror::Error)]
#[error(debug)]
pub struct ReasoningItemParseError;

impl ReasoningItem {
    /// Wraps a reasoning item's JSON, verifying it is a JSON object.
    ///
    /// # Errors
    ///
    /// Returns [`ReasoningItemParseError`] when `json` is not a JSON object.
    pub fn new<S>(json: S) -> Result<Self, ReasoningItemParseError>
    where
        S: AsRef<str>,
    {
        let json = json.as_ref();
        if !serde_json::from_str::<serde_json::Value>(json).is_ok_and(|value| value.is_object()) {
            return Err(ReasoningItemParseError);
        }
        Ok(Self(Arc::from(json)))
    }

    /// The item's JSON exactly as the provider returned it.
    #[must_use]
    pub fn as_json(&self) -> &str {
        &self.0
    }

    /// The number of holders of this item's text, including this one.
    ///
    /// A test seam: it is how a test proves two entries share one copy of
    /// the item instead of two.
    #[must_use]
    pub fn sharing_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// Whether `other` is the same allocation as this item.
    #[must_use]
    pub fn shares_text_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Deref for ReasoningItem {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_json()
    }
}

/// The persisted and wire form is the bare JSON string, so an item is
/// re-parsed on the way back in and a corrupt one fails its entry's load
/// rather than becoming an empty carrier.
impl Serialize for ReasoningItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ReasoningItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = String::deserialize(deserializer)?;
        Self::new(json).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, reason = "test code")]
    use super::*;

    #[rstest::rstest]
    fn a_json_object_becomes_an_item() {
        // Given a reasoning item's JSON object.
        // When constructing the item.
        let item = ReasoningItem::new(r#"{"type":"reasoning","id":"rs_1"}"#);

        // Then it is an item carrying that exact text.
        assert_eq!(
            item.expect("parses").as_json(),
            r#"{"type":"reasoning","id":"rs_1"}"#
        );
    }

    #[rstest::rstest]
    #[case(r#"["not","an","object"]"#)]
    #[case(r#""a string""#)]
    #[case("not json")]
    fn anything_but_a_json_object_is_refused(#[case] json: &str) {
        // Given text that is not a JSON object.
        // When constructing the item.
        let item = ReasoningItem::new(json);

        // Then construction fails.
        assert!(item.is_err());
    }

    #[rstest::rstest]
    fn a_clone_shares_the_one_text() {
        // Given an item.
        let item = ReasoningItem::new("{}").expect("parses");

        // When cloning it.
        let clone = item.clone();

        // Then both refer to the one allocation.
        assert!(item.shares_text_with(&clone));
        assert_eq!(item.sharing_count(), 2);
    }

    #[rstest::rstest]
    fn an_item_round_trips_as_its_bare_json() {
        // Given an item.
        let item = ReasoningItem::new(r#"{"type":"reasoning"}"#).expect("parses");

        // When serializing and deserializing it.
        let json = serde_json::to_string(&item).expect("serialize");
        let back: ReasoningItem = serde_json::from_str(&json).expect("deserialize");

        // Then the item comes back equal.
        assert_eq!(back, item);
    }
}
