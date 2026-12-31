//! Input modalities a model accepts (text, image, video, audio, file).
//!
//! [`InputModalities`] is a small flags newtype over a private `u8`. All access
//! goes through the [`Modality`] enum; the bit layout is an implementation
//! detail that is never exposed. On the wire and in the model cache the set is
//! spelled in OpenRouter's own vocabulary — a list of `"text"` / `"image"` /
//! `"video"` / `"audio"` / `"file"` — so a cache entry and the provider's
//! listing cannot disagree about the spelling. A cache written before the
//! wire spelling existed holds a bare integer, and still loads: the
//! deserializer accepts both.
//!
//! New modalities are added by extending the enum, its glyph table, and its
//! bit table. **New bits are appended, never inserted**: the integer form is
//! what older caches hold, so a bit inserted mid-table would reinterpret
//! every one of them.

/// A single input modality a model may support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Modality {
    /// Text input.
    Text,
    /// Image input (vision).
    Image,
    /// Video input.
    Video,
    /// Audio input.
    Audio,
    /// OpenRouter's `"file"` tag: a file object the provider parses
    /// server-side.
    ///
    /// Captured, never shown. The tag is a category error beside the
    /// other four — text, image, video, and audio each name *what the
    /// bytes are*, while "file" only says *that there are bytes*, so
    /// anything at all qualifies and a user reading it learns nothing.
    /// The bit is kept so a cache records exactly what the listing said
    /// and nothing is reduced on read; it is kept out of [`Modality::SHOWN`]
    /// so no surface promises a capability the name cannot describe.
    File,
}

impl Modality {
    /// Every modality, in bit order: text first, then the order the bits
    /// were appended. The one order the wire list is written in.
    const ALL: [Self; 5] = [
        Modality::Text,
        Modality::Image,
        Modality::Video,
        Modality::Audio,
        Modality::File,
    ];

    /// The modalities a surface shows, in display order: text first, then
    /// the appended order — minus [`Modality::File`], whose variant doc
    /// says why. A set may hold more than this shows; it never shows more
    /// than it holds.
    const SHOWN: [Self; 4] = [
        Modality::Text,
        Modality::Image,
        Modality::Video,
        Modality::Audio,
    ];

    /// The single-character glyph used in compact status displays.
    const fn glyph(self) -> char {
        match self {
            Modality::Text => 't',
            Modality::Image => 'i',
            Modality::Video => 'v',
            Modality::Audio => 'a',
            Modality::File => 'f',
        }
    }

    /// The wire spelling, verbatim from OpenRouter's
    /// `architecture.input_modalities` and from `providers.toml`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Modality::Text => "text",
            Modality::Image => "image",
            Modality::Video => "video",
            Modality::Audio => "audio",
            Modality::File => "file",
        }
    }

    /// The modality a wire spelling names, or `None` for one jinn does not
    /// know. An unknown spelling is ignored rather than refused, so a
    /// provider adding a kind costs nothing here.
    #[must_use]
    pub fn from_wire(spelling: &str) -> Option<Self> {
        match spelling {
            "text" => Some(Modality::Text),
            "image" => Some(Modality::Image),
            "video" => Some(Modality::Video),
            "audio" => Some(Modality::Audio),
            "file" => Some(Modality::File),
            _ => None,
        }
    }

    /// The internal bit position for this modality. Bits 0 and 1 are the
    /// two a pre-wire cache holds; the rest were appended after them.
    const fn bit(self) -> u8 {
        match self {
            Modality::Text => 1 << 0,
            Modality::Image => 1 << 1,
            Modality::Video => 1 << 2,
            Modality::Audio => 1 << 3,
            Modality::File => 1 << 4,
        }
    }
}

/// The set of input modalities a model supports.
///
/// Stored as a private `u8`; query and mutate exclusively through
/// [`Modality`]. Display order is fixed (text first) so the compact status
/// glyph is deterministic regardless of insertion order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct InputModalities(u8);

impl InputModalities {
    /// Text-only — every model accepts text.
    #[must_use]
    pub const fn text() -> Self {
        Self(Modality::Text.bit())
    }

    /// Returns `true` if `modality` is present.
    #[must_use]
    pub const fn contains(self, modality: Modality) -> bool {
        (self.0 & modality.bit()) != 0
    }

    /// Adds `modality` to the set if not already present.
    pub fn insert(&mut self, modality: Modality) {
        self.0 |= modality.bit();
    }

    /// Adds every modality `more` holds that this set lacks. A set is never
    /// reduced: no bit already present is cleared.
    pub fn union_with(&mut self, more: Self) {
        self.0 |= more.0;
    }

    /// `true` when text is the only modality present.
    #[must_use]
    pub const fn is_text_only(self) -> bool {
        self.0 == Modality::Text.bit()
    }

    /// The wire spelling, in fixed order (text first).
    #[must_use]
    pub fn as_wire_list(self) -> Vec<&'static str> {
        Modality::ALL
            .into_iter()
            .filter(|modality| self.contains(*modality))
            .map(Modality::as_str)
            .collect()
    }

    /// Parses a wire list into a set. Unknown spellings are ignored; an
    /// empty or all-unknown list yields the empty set, which callers that
    /// want a model's default turn into [`Self::text`].
    #[must_use]
    pub fn from_wire_list<S: AsRef<str>>(spellings: &[S]) -> Self {
        let mut out = Self::default();
        for spelling in spellings {
            if let Some(modality) = Modality::from_wire(spelling.as_ref()) {
                out.insert(modality);
            }
        }
        out
    }

    /// The wire spellings of the modalities a surface shows, in display
    /// order (text first), `file` left out for the reason [`display`]
    /// leaves it out. Empty when no modalities are set.
    ///
    /// [`display`]: Self::display
    #[must_use]
    pub fn shown_wire_list(self) -> Vec<&'static str> {
        Modality::SHOWN
            .into_iter()
            .filter(|modality| self.contains(*modality))
            .map(Modality::as_str)
            .collect()
    }

    /// Compact ordered display, e.g. `"ti"` (text then image).
    ///
    /// Always text-first, then the appended order, over [`Modality::SHOWN`]
    /// rather than [`Modality::ALL`]: a model OpenRouter tags `file` shows
    /// `tiva`, not `tivaf`, because "file" names nothing a user can act
    /// on (see the variant). Empty when no modalities are set (only
    /// possible for a `Default`/serde-fallback value; callers that want to
    /// always show text should construct via [`InputModalities::text`]).
    #[must_use]
    pub fn display(self) -> String {
        Modality::SHOWN
            .into_iter()
            .filter(|modality| self.contains(*modality))
            .map(Modality::glyph)
            .collect()
    }
}

/// The input modalities an OpenRouter-style listing entry names, read off
/// its `architecture.input_modalities`.
///
/// The one function both listing readers call — discovery's
/// `openai_compat::models` and the model market's catalog — so a model the
/// two sources both name carries the same set from each. An entry that
/// publishes no list, an empty list, or only unknown spellings is
/// **text-only**: every non-OpenRouter listing publishes none, and every
/// chat model accepts text. Unknown spellings are ignored, never refused.
#[must_use]
pub fn input_modalities_from_listing<S: AsRef<str>>(spellings: Option<&[S]>) -> InputModalities {
    let Some(spellings) = spellings else {
        return InputModalities::text();
    };
    let parsed = InputModalities::from_wire_list(spellings);
    if parsed == InputModalities::text() || parsed == InputModalities::default() {
        InputModalities::text()
    } else {
        parsed
    }
}

impl serde::Serialize for InputModalities {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.as_wire_list().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for InputModalities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // The wire form is a list of spellings. The integer form is what a
        // cache written before the wire spelling existed holds, so it is
        // read through the same bit table the list resolves against.
        let raw: serde_json::Value = serde_json::Value::deserialize(deserializer)?;
        let modalities = match raw {
            serde_json::Value::Array(spellings) => Self::from_wire_list(
                &spellings
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>(),
            ),
            serde_json::Value::Number(bits) => bits
                .as_u64()
                .and_then(|bits| u8::try_from(bits).ok())
                .map_or_else(Self::text, Self),
            _ => Self::text(),
        };
        Ok(modalities)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;

    fn all_five() -> InputModalities {
        let mut m = InputModalities::text();
        m.insert(Modality::Image);
        m.insert(Modality::Video);
        m.insert(Modality::Audio);
        m.insert(Modality::File);
        m
    }

    #[rstest::rstest]
    fn text_default_contains_only_text() {
        // Given text-only input modalities.
        let modalities = InputModalities::text();

        // When checking the contained modalities and their display.
        let has_text = modalities.contains(Modality::Text);
        let has_image = modalities.contains(Modality::Image);
        let display = modalities.display();

        // Then text is present and image is absent, displaying "t".
        assert!(has_text);
        // And image is absent.
        assert!(!has_image);
        // And the display is "t".
        assert_eq!(display, "t");
    }

    #[rstest::rstest]
    #[test]
    fn insert_image_keeps_text() {
        // Given text-only modalities.
        let mut modalities = InputModalities::text();

        // When inserting image.
        modalities.insert(Modality::Image);

        // Then both text and image are present.
        assert!(modalities.contains(Modality::Text));
        assert!(modalities.contains(Modality::Image));
    }

    #[rstest::rstest]
    #[test]
    fn display_order_is_text_then_image_regardless_of_insert_order() {
        // Given modalities with image inserted before text.
        let mut modalities = InputModalities::text();
        modalities.insert(Modality::Image);

        // When displaying.
        let display = modalities.display();

        // Then the order is text-then-image ("ti"), not insertion order.
        assert_eq!(display, "ti");
    }

    #[rstest::rstest]
    #[test]
    fn serde_roundtrip_preserves_flags() {
        // Given modalities with both text and image set.
        let mut modalities = InputModalities::text();
        modalities.insert(Modality::Image);

        // When serializing to a wire list and back.
        let value = serde_json::to_value(modalities).expect("serialize");
        let restored: InputModalities = serde_json::from_value(value).expect("deserialize");

        // Then both flags survive the round trip.
        assert!(restored.contains(Modality::Text));
        assert!(restored.contains(Modality::Image));
    }

    #[rstest::rstest]
    #[test]
    fn wire_list_serializes_every_bit_in_bit_order() {
        // Given a model with every modality.
        let modalities = all_five();

        // When serializing.
        let value = serde_json::to_value(modalities).expect("serialize");

        // Then the wire list names every bit the set holds, `file` included —
        // the cache records what the listing said, whatever a surface shows.
        assert_eq!(
            value,
            serde_json::json!(["text", "image", "video", "audio", "file"])
        );
    }

    #[rstest::rstest]
    #[case(1, "t")]
    #[case(3, "ti")]
    #[case(7, "tiv")]
    #[case(31, "tiva")]
    fn an_integer_form_resolves_through_the_bit_table(#[case] bits: u8, #[case] shown: &str) {
        // Given a cache value in the pre-wire integer form.
        let raw = serde_json::json!(bits);

        // When deserializing.
        let modalities: InputModalities = serde_json::from_value(raw).expect("deserialize");

        // Then its bits resolve through the same table the wire list uses.
        assert_eq!(modalities.display(), shown);
    }

    #[rstest::rstest]
    #[case(&["text", "image", "video"][..], "tiv")]
    #[case(&["video", "text"][..], "tv")]
    #[case(&["text", "hologram"][..], "t")]
    #[case(&[][..], "")]
    fn a_wire_list_resolves_to_display_order(#[case] spellings: &[&str], #[case] shown: &str) {
        // Given a wire list in any order, with any unknown spellings.
        // When parsing it.
        let modalities = InputModalities::from_wire_list(spellings);

        // Then known spellings land in display order and unknown ones are dropped.
        assert_eq!(modalities.display(), shown);
    }

    #[rstest::rstest]
    #[test]
    fn an_integer_written_before_the_wire_form_round_trips_through_a_model_info() {
        // Given a cache entry in the exact shape an older jinn wrote.
        let entry: crate::ModelInfo = serde_json::from_str(
            r#"{"id":"moonshotai/kimi-k3.2-flash","context_length":1048576,"input_modalities":1}"#,
        )
        .expect("parse");

        // When reading its input modalities.
        let shown = entry.input_modalities.display();

        // Then the integer resolves, so the entry is text-only as it was written.
        assert_eq!(shown, "t");
    }

    #[rstest::rstest]
    #[test]
    fn display_shows_one_glyph_per_shown_modality_in_fixed_order() {
        // Given a model with every modality.
        let modalities = all_five();

        // When displaying.
        let display = modalities.display();

        // Then each shown modality has one glyph, text first, in appended order.
        assert_eq!(display, "tiva");
    }

    #[rstest::rstest]
    #[test]
    fn the_file_bit_is_held_but_never_shown() {
        // Given a model whose only non-text modality is `file`.
        let mut modalities = InputModalities::text();
        modalities.insert(Modality::File);

        // When displaying it, and when asking what it holds.
        let display = modalities.display();
        let holds_file = modalities.contains(Modality::File);

        // Then the bit is in the set — the cache records what the listing said —
        // And the display shows text alone, because "file" names nothing a user can act on.
        assert!(holds_file);
        assert_eq!(display, "t");
    }

    #[rstest::rstest]
    #[test]
    fn union_with_adds_missing_modalities_and_clears_none() {
        // Given a text-only set and a set holding image and video.
        let mut mine = InputModalities::text();
        let mut more = InputModalities::default();
        more.insert(Modality::Image);
        more.insert(Modality::Video);

        // When taking the union.
        mine.union_with(more);

        // Then every bit from both sides is present and nothing was reduced.
        assert_eq!(mine.display(), "tiv");
    }

    #[rstest::rstest]
    #[test]
    fn is_text_only_is_true_only_for_text_alone() {
        // Given text alone, and text plus image.
        let text_only = InputModalities::text();
        let mut plus_image = InputModalities::text();
        plus_image.insert(Modality::Image);

        // When asking whether each is text-only.
        // Then only the bare text set answers true.
        assert!(text_only.is_text_only());
        assert!(!plus_image.is_text_only());
    }

    #[rstest::rstest]
    #[case(Some(&["text", "image", "video"][..]), "tiv")]
    #[case(Some(&["text", "image", "video", "audio", "file"][..]), "tiva")]
    #[case(Some(&["image", "text"][..]), "ti")]
    fn a_listing_sets_exactly_the_modalities_it_names(
        #[case] spellings: Option<&[&str]>,
        #[case] shown: &str,
    ) {
        // Given a listing's `architecture.input_modalities`.
        // When reading the model's input modalities off it.
        let modalities = input_modalities_from_listing(spellings);

        // Then the set is exactly what the listing named.
        assert_eq!(modalities.display(), shown);
    }

    #[rstest::rstest]
    #[case(None)]
    #[case(Some(&[][..]))]
    #[case(Some(&["hologram"][..]))]
    fn a_listing_that_names_nothing_reads_as_text_only(#[case] spellings: Option<&[&str]>) {
        // Given a listing with no input list, an empty one, or only unknowns.
        // When reading the model's input modalities off it.
        let modalities = input_modalities_from_listing(spellings);

        // Then the model is text-only, as every non-OpenRouter listing is.
        assert_eq!(modalities.display(), "t");
    }
}
