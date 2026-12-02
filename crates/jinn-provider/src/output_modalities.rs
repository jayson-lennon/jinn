//! Output modalities a model produces (text, and decisions).
//!
//! A **decision model** answers typed questions with calibrated
//! probabilities instead of prose. It is a model kind separate from a chat
//! model: a decision model cannot complete a prompt, and a chat model
//! cannot return a distribution. Discovery marks each cached model with the
//! kind it produces, and every surface that lists chat models reads the mark
//! to keep the two apart.
//!
//! [`OutputModalities`] is a small flags newtype over a private `u8`, the
//! same shape as [`super::InputModalities`]. All access goes through the
//! [`OutputModality`] enum. On the wire and in the model cache it is spelled
//! in OpenRouter's own vocabulary — a list of `"text"` / `"decisions"` — so a
//! cache entry and the provider's listing cannot disagree about the spelling.

/// A single output modality a model may produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputModality {
    /// Prose: chat completions, tool calls, streaming text.
    Text,
    /// Typed answers: yes/no, pick-one, on-a-scale, each with probabilities.
    Decisions,
}

impl OutputModality {
    /// The wire and cache spelling, verbatim from OpenRouter's
    /// `architecture.output_modalities`.
    const fn as_str(self) -> &'static str {
        match self {
            OutputModality::Text => "text",
            OutputModality::Decisions => "decisions",
        }
    }

    /// The internal bit position for this modality.
    const fn bit(self) -> u8 {
        match self {
            OutputModality::Text => 1 << 0,
            OutputModality::Decisions => 1 << 1,
        }
    }

    /// The modality a wire spelling names, or `None` for one jinn does not
    /// know. An unknown spelling is ignored rather than refused, so a
    /// provider adding a kind costs nothing here.
    fn from_wire(spelling: &str) -> Option<Self> {
        match spelling {
            "text" => Some(OutputModality::Text),
            "decisions" => Some(OutputModality::Decisions),
            _ => None,
        }
    }
}

/// The set of output modalities a model produces.
///
/// Stored as a private `u8`; query and mutate exclusively through
/// [`OutputModality`]. The default is text-only, which is what every model
/// was before decision models existed — so a cache written before the field
/// loads with every entry reading as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct OutputModalities(u8);

impl OutputModalities {
    /// Text-only — every chat model.
    #[must_use]
    pub const fn text() -> Self {
        Self(OutputModality::Text.bit())
    }

    /// Returns `true` if `modality` is present.
    #[must_use]
    pub const fn contains(self, modality: OutputModality) -> bool {
        (self.0 & modality.bit()) != 0
    }

    /// Adds `modality` to the set if not already present.
    pub fn insert(&mut self, modality: OutputModality) {
        self.0 |= modality.bit();
    }

    /// `true` when the model answers decision questions — whether or not it
    /// also completes text. The one question every chat-model surface asks.
    #[must_use]
    pub const fn is_decision_model(self) -> bool {
        self.contains(OutputModality::Decisions)
    }

    /// The wire spelling, in fixed order (text first).
    #[must_use]
    pub fn as_wire_list(self) -> Vec<&'static str> {
        [OutputModality::Text, OutputModality::Decisions]
            .into_iter()
            .filter(|modality| self.contains(*modality))
            .map(OutputModality::as_str)
            .collect()
    }
}

impl serde::Serialize for OutputModalities {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.as_wire_list().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for OutputModalities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let spellings: Vec<String> = Vec::deserialize(deserializer)?;
        let mut modalities = Self::default();
        for spelling in &spellings {
            if let Some(modality) = OutputModality::from_wire(spelling) {
                modalities.insert(modality);
            }
        }
        Ok(modalities)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    fn text_default_contains_only_text() {
        // Given text-only output modalities.
        let modalities = OutputModalities::text();

        // When checking the contained modalities.
        let has_text = modalities.contains(OutputModality::Text);
        let has_decisions = modalities.contains(OutputModality::Decisions);

        // Then text is present and decisions is absent.
        assert!(has_text);
        // And decisions is absent.
        assert!(!has_decisions);
    }

    #[rstest::rstest]
    fn a_decisions_model_is_marked_as_one() {
        // Given a model that produces decisions.
        let mut modalities = OutputModalities::text();
        modalities.insert(OutputModality::Decisions);

        // When asking whether it is a decision model.
        let is_decision = modalities.is_decision_model();

        // Then it is.
        assert!(is_decision);
    }

    #[rstest::rstest]
    fn a_text_only_model_is_not_a_decision_model() {
        // Given a text-only model.
        let modalities = OutputModalities::text();

        // When asking whether it is a decision model.
        let is_decision = modalities.is_decision_model();

        // Then it is not.
        assert!(!is_decision);
    }

    #[rstest::rstest]
    fn serializes_in_openrouters_vocabulary() {
        // Given a decisions model.
        let mut modalities = OutputModalities::default();
        modalities.insert(OutputModality::Decisions);

        // When serializing.
        let value = serde_json::to_value(modalities).expect("serialize");

        // Then the wire spelling is OpenRouter's own list.
        assert_eq!(value, serde_json::json!(["decisions"]));
    }

    #[rstest::rstest]
    fn deserializes_openrouters_decisions_listing() {
        // Given the listing shape OpenRouter returns for a decision model.
        let value = serde_json::json!(["decisions"]);

        // When deserializing.
        let modalities: OutputModalities = serde_json::from_value(value).expect("deserialize");

        // Then the entry is marked as a decision model.
        assert!(modalities.is_decision_model());
    }

    #[rstest::rstest]
    fn an_empty_listing_reads_as_text() {
        // Given an empty modality list, which the default flags value
        // represents.
        let modalities = OutputModalities::default();

        // When serializing it.
        let value = serde_json::to_value(modalities).expect("serialize");

        // Then nothing is listed, and it does not read as a decision model.
        assert_eq!(value, serde_json::json!([]));
        assert!(!modalities.is_decision_model());
    }

    #[rstest::rstest]
    fn an_unknown_spelling_is_ignored() {
        // Given a listing naming a kind jinn does not know beside text.
        let value = serde_json::json!(["text", "audio"]);

        // When deserializing.
        let modalities: OutputModalities = serde_json::from_value(value).expect("deserialize");

        // Then text is kept and the unknown kind costs nothing.
        assert!(modalities.contains(OutputModality::Text));
        assert!(!modalities.is_decision_model());
    }

    #[rstest::rstest]
    fn round_trip_preserves_the_decisions_mark() {
        // Given a decisions model.
        let mut modalities = OutputModalities::default();
        modalities.insert(OutputModality::Decisions);

        // When serializing to a string and back.
        let raw = serde_json::to_string(&modalities).expect("serialize");
        let restored: OutputModalities = serde_json::from_str(&raw).expect("deserialize");

        // Then the mark survives the round trip.
        assert!(restored.is_decision_model());
    }
}
