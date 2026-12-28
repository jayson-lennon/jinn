//! Provider-config crossing contracts — the models.dev reference-file
//! refresh, as one command and one event.
//!
//! The reference file (`~/.cache/jinn/models.dev.json`) is the fallback
//! every model-metadata consumer reads, and nothing refreshed it on its
//! own: it was written only by `jinn fetch models`, so a file months old
//! silently blocked every model published since. One actor now owns the
//! fetch. It has no timer — it refreshes when the application touches
//! model metadata — so these two schemas are how the rest of the system
//! asks it to.
//!
//! The crossing-schema ids ("RefreshModelsDev", "ModelsDevRefreshed")
//! derive from the type names, so they are part of the wire contract and
//! must not be renamed.

use jinn_slices::BusMessage;

/// Force a models.dev refetch now, regardless of the file's age.
///
/// The kind is a Command, and it stays one: an imperative instruction
/// ("refresh now") is not a fact about the past. This schema has exactly
/// one handler — the models.dev refresh actor — so the route resolves to
/// that actor and the delivery is unambiguous. A second declarant would
/// route round-robin and silently lose presses, which is why the
/// age-restricted path subscribes to other actors' *events* instead of
/// sharing this command.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, trouper::schema::Command,
)]
#[schema(description = "Refetch the models.dev reference file regardless of its age.")]
pub struct RefreshModelsDev;

impl BusMessage for RefreshModelsDev {}

/// The models.dev refresh actor has finished a pass.
///
/// Emitted by that actor alone, and the fact every consumer that needs the
/// current reference file waits on. `refreshed` says whether this pass
/// rewrote the file: `true` after a successful fetch, `false` when the
/// file was already fresh or the fetch failed and the standing file was
/// kept. Discovery chains off this event so a `<c-r>` press enriches from
/// the file the press fetched, not the one it replaced.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, trouper::schema::Event,
)]
#[schema(
    description = "A models.dev refresh pass finished; the reference file on disk is current."
)]
pub struct ModelsDevRefreshed {
    /// Whether this pass rewrote `models.dev.json`.
    pub refreshed: bool,
}

impl BusMessage for ModelsDevRefreshed {}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use super::*;

    #[rstest::rstest]
    fn the_refresh_event_round_trips_its_flag() {
        // Given a refresh event that rewrote the file.
        let event = ModelsDevRefreshed { refreshed: true };

        // When serializing and deserializing it.
        let restored: ModelsDevRefreshed =
            serde_json::from_str(&serde_json::to_string(&event).expect("serialize"))
                .expect("parse");

        // Then the flag survives.
        assert!(restored.refreshed);
    }

    #[rstest::rstest]
    fn the_command_is_the_unit_on_the_wire() {
        // Given the refresh command.
        // When serializing it.
        let wire = serde_json::to_string(&RefreshModelsDev).expect("serialize");

        // Then it carries no payload — the ask is the whole message.
        assert_eq!(wire, "null");
    }
}
