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
//!
//! The set carries exactly what a listing names and nothing more. Its
//! default is **empty**, meaning unknown: a listing that names only kinds
//! jinn has no bit for, or none at all, leaves the model untagged rather
//! than guessed at. The one place text is still assigned without a listing
//! saying so is [`super::ModelInfo`]'s serde default, for a cache entry
//! written before the field existed — that cache held only chat models,
//! so the absence there is knowledge, not a gap.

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
/// [`OutputModality`]. The default is empty — unknown — so a reader that
/// folds a listing into the set starts from nothing and ends with exactly
/// what the listing named. A plain chat model's value is [`Self::text`],
/// which a listing earns by naming `"text"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputModalities(u8);

impl Default for OutputModalities {
    fn default() -> Self {
        Self::empty()
    }
}

impl OutputModalities {
    /// Empty — unknown. Neither text nor decisions; the model belongs to
    /// no picker until something learns what it produces.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Text-only — every chat model.
    #[must_use]
    pub const fn text() -> Self {
        Self(OutputModality::Text.bit())
    }

    /// `true` when no modality is set: the model's output is unknown.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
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
        // From empty, so the result is exactly what the list names: a
        // decisions-only listing stays decisions-only, and a list of
        // unknown kinds leaves the model unknown rather than text.
        let mut modalities = Self::empty();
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
        // Given a decisions model that also completes text.
        let mut modalities = OutputModalities::text();
        modalities.insert(OutputModality::Decisions);

        // When serializing.
        let value = serde_json::to_value(modalities).expect("serialize");

        // Then the wire spelling is OpenRouter's own list, text first.
        assert_eq!(value, serde_json::json!(["text", "decisions"]));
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
    fn the_default_is_empty() {
        // Given the default output modalities.
        let modalities = OutputModalities::default();

        // When asking what it contains.
        let has_text = modalities.contains(OutputModality::Text);
        let has_decisions = modalities.contains(OutputModality::Decisions);

        // Then it is the unknown value: no bit set, and reported empty.
        assert!(modalities.is_empty());
        assert!(!has_text);
        assert!(!has_decisions);
    }

    #[rstest::rstest]
    fn an_empty_wire_listing_reads_as_unknown() {
        // Given a listing whose modality array is empty.
        let modalities: OutputModalities =
            serde_json::from_value(serde_json::json!([])).expect("deserialize");

        // When asking what it contains.
        let has_text = modalities.contains(OutputModality::Text);

        // Then nothing is inferred — the model is unknown, not text.
        assert!(!has_text);
        assert!(modalities.is_empty());
    }

    #[rstest::rstest]
    fn a_decisions_only_listing_carries_no_text_bit() {
        // Given the listing shape OpenRouter returns for a decision model.
        let value = serde_json::json!(["decisions"]);

        // When deserializing.
        let modalities: OutputModalities = serde_json::from_value(value).expect("deserialize");

        // Then the set is exactly what the listing named.
        assert!(modalities.is_decision_model());
        assert!(!modalities.contains(OutputModality::Text));
    }

    #[rstest::rstest]
    fn a_listing_of_only_unknown_kinds_reads_as_unknown() {
        // Given a listing naming a kind jinn has no bit for, and nothing else.
        let value = serde_json::json!(["audio"]);

        // When deserializing.
        let modalities: OutputModalities = serde_json::from_value(value).expect("deserialize");

        // Then the model is unknown rather than guessed to be text.
        assert!(modalities.is_empty());
        assert!(!modalities.contains(OutputModality::Text));
    }

    #[rstest::rstest]
    fn an_empty_set_serializes_as_an_empty_list() {
        // Given the unknown value.
        let modalities = OutputModalities::empty();

        // When serializing and reading back.
        let raw = serde_json::to_string(&modalities).expect("serialize");
        let restored: OutputModalities = serde_json::from_str(&raw).expect("deserialize");

        // Then it round-trips as an empty list and stays unknown.
        assert_eq!(raw, "[]");
        assert!(restored.is_empty());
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
        let mut modalities = OutputModalities::text();
        modalities.insert(OutputModality::Decisions);

        // When serializing to a string and back.
        let raw = serde_json::to_string(&modalities).expect("serialize");
        let restored: OutputModalities = serde_json::from_str(&raw).expect("deserialize");

        // Then the mark survives the round trip.
        assert!(restored.is_decision_model());
    }
}
