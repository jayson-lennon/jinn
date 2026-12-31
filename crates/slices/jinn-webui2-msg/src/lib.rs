//! The wire contract for the web UI.
//!
//! Everything the browser and the server exchange is one of two tagged
//! enums: [`ClientMsg`] (browser → server, an imperative per variant) and
//! [`ServerMsg`] (server → browser, a noun or past-tense fact per
//! variant). Both ride a single WebSocket as JSON tagged by `type`.
//!
//! The contract crate holds data and pure functions only — no actor, no
//! behavior trait — so the entry and session vocabulary rides in from the
//! core types crate unchanged: a `ChatEntry` on the wire is the same shape
//! the bus already serializes.

pub mod client;
pub mod payload;
pub mod server;

pub use client::ClientMsg;
pub use payload::{
    AppletRowBody, AppletRowsBody, ClipRefBody, ContextUsageBody, CwdBody, CwdCheckBody,
    CwdVerdict, DashMcpRowBody, DashMcpRowsBody, DashPinRowBody, DashPinRowsBody,
    DashTaskPhaseBody, DashTaskRowBody, DashTasksBody, DeltaField, DetailSortBody, DetailViewBody,
    EntriesPageBody, EntryDeltaBody, EntryEnvelope, EntryUpsertBody, ErrorBody, HoldEndedBody,
    ImageUploadBody, LifecycleOptionBody, MarketDetailBody, MarketDirBody, MarketEndpointBody,
    MarketMixBody, MarketRowBody, MarketRowsBody, MarketSortBody, MarketStaleBody, MarketViewBody,
    McpBadgeBody, McpRowBody, McpRowsBody, ModelBody, ModelRowBody, ModelRowsBody,
    NewSessionOptionsBody, PersonaRowBody, PersonaRowsBody, PhaseBody, PickerRowBody,
    PickerRowsBody, ProfileResultBody, ProfileRowBody, ProfileRowsBody, PromptTemplateBody,
    PromptTemplatesBody, PushInfoBody, PushKeysBody, PushSubscriptionBody, SessionMetaBody,
    SessionRowBody, SessionRowOrigin, SessionStatsBody, SessionsBody, SkillRowBody, SkillRowsBody,
    TAIL_MAX_BYTES, TAIL_MAX_ENTRIES, TextRunBody, ThemeBody, TitleBody, ToolRowBody, ToolRowsBody,
    TranscriptTailBody, TreeStatsBody, WireEntry, wire_entry,
};
pub use server::ServerMsg;

#[cfg(test)]
mod wire_tests;

/// The protocol version the server stamps into every [`SessionMetaBody`].
///
/// A page built against a different major version refuses to apply a
/// snapshot rather than half-render it; the browser checks it on connect.
pub const WEBUI2_PROTOCOL_VERSION: u16 = 8;
