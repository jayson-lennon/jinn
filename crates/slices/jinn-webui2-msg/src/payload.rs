//! The payload types carried by the two message enums.
//!
//! Every field is plain data the browser can render without another round
//! trip: entries ride as a wire projection of the core `ChatEntry` (its
//! `kind` tag intact), the phase as the core `PhaseView`, and ids as the
//! core newtypes.

use jiff::Timestamp;
use jinn_core_types::chat_entry::{AttachmentOutcome, ChatEntryKind};
use jinn_core_types::tool_types::TruncationMeta;
use jinn_core_types::{
    Attachment, ChatEntry, ChatEntryId, ContextChangeEvent, ContextOverride, EntryTiming,
    PinPosition, SessionId, ToolResultStatus,
};
use jinn_session_store_msg::SessionState;
use jinn_tools_msg::TaskStatus;
use serde::{Deserialize, Serialize};

/// The most entries a snapshot's transcript tail, or one page of older
/// entries, carries.
pub const TAIL_MAX_ENTRIES: usize = 200;

/// The most wire bytes a snapshot's transcript tail, or one page of older
/// entries, carries — whichever limit is hit first ends the page.
pub const TAIL_MAX_BYTES: usize = 1_048_576;

/// Which entry field an [`EntryDeltaBody`]'s chunk extends.
///
/// Exactly the four fields the session grows incrementally: assistant
/// text, reasoning text, a tool call's argument JSON, and a tool result's
/// output. Every other entry change is a whole-entry
/// [`EntryUpsertBody`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DeltaField {
    /// The assistant entry's text.
    Text,
    /// The thinking entry's text.
    Thinking,
    /// A tool-call entry's argument JSON.
    Args,
    /// A tool-result entry's output.
    Output,
}

/// The kind of session a rail row is, as the core's origin spells it on
/// the wire.
///
/// A local twin of the session crate's `SessionOrigin`, byte for byte
/// (`snake_case`, the same five names): a message crate never depends on
/// another message crate, so the contract cannot name the original, and a
/// twin that drifted from it would put one word in the store and another
/// on the socket. The server converts at the row; the browser only reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRowOrigin {
    /// Created by the user.
    #[default]
    User,
    /// Created by forking a session.
    Fork,
    /// Spawned as a child by another session.
    Subagent,
    /// A peer session that runs against a parent.
    Bot,
    /// Created by a scripted `POST /run`.
    Automated,
}

/// One row of the session list the sidebar shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRowBody {
    /// The session's id.
    pub session_id: SessionId,
    /// The session's title (the "Untitled Session" fallback is the
    /// browser's to render).
    pub title: String,
    /// Whether this session is the instance's active one.
    pub is_active: bool,
    /// Whether a turn is running (any phase other than idle).
    pub is_busy: bool,
    /// Whether the session's teardown command is running.
    ///
    /// Independent of `is_busy`: a teardown does not change the session's
    /// phase, so a session can be tearing down and not busy. Defaults to
    /// false, so a frame from a server built before teardown still reads.
    #[serde(default)]
    pub is_tearing_down: bool,
    /// Whether the session is a library member. A member is listed under
    /// the Library view and hidden from the Sessions view.
    pub in_library: bool,
    /// When the session last landed on Idle — the end of a turn.
    ///
    /// `None` when the session has not settled since the server started,
    /// and always for a subagent, bot, or automated session. The page
    /// compares it against its own last-seen time to decide whether the row
    /// is unread.
    pub last_settled_at: Option<Timestamp>,
    /// The session's persisted direct parent, when it was forked or
    /// spawned under one.
    #[serde(default)]
    pub parent_session: Option<SessionId>,
    /// What kind of session this is — the fact behind the row's kind line
    /// and the viewed session's label above the composer.
    #[serde(default)]
    pub origin: SessionRowOrigin,
    /// The row's depth in the Sessions list's tree: 0 for a root, one more
    /// per level under a listed parent. The server sends the order and the
    /// depth; the browser indents and builds no tree of its own. Always 0
    /// for a library row, whose list is flat.
    #[serde(default)]
    pub depth: u32,
    /// Whether the session is a record a user opens to read and never
    /// types into — today, the record of a decision call. The page
    /// disables the composer for it. Defaults to false, so a frame from a
    /// server built before decision records still reads.
    #[serde(default)]
    pub read_only: bool,
}

/// The viewed session's header: which session the page is now looking at,
/// and everything about it that is not its transcript.
///
/// Sent on a fresh connect, on a reconnect that cannot resume, and whenever
/// the active session changes — always between a [`SessionsBody`] and a
/// [`TranscriptTailBody`]. It is small, so it lands on a slow link long
/// before the transcript behind it does.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetaBody {
    /// The protocol version the server speaks.
    pub protocol: u16,
    /// The instance's active session, or `None` when none is active.
    pub session_id: Option<SessionId>,
    /// The active session's phase (`Idle` when no session is active).
    pub phase: PhaseBody,
    /// The active session's current model label (empty when none).
    pub model_label: String,
    /// The active model's input modalities, in OpenRouter's vocabulary —
    /// `text`, `image`, `video`, `audio`. Empty when no session is active.
    /// Carried beside the label so the page holds the fact from the
    /// moment it lands or switches, with no dash to open first.
    /// Serde-defaulted: an older server's frame reads as naming none.
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// The active session's title (empty when no session is active).
    pub title: String,
    /// The active session's persona name (empty when no session is active).
    pub persona: String,
    /// The active session's context usage figure, as the terminal's own
    /// function formats it (empty when no session is active). The status bar
    /// shows it beside the persona. The header carries it so the bar is
    /// whole the moment a page lands or switches: the tick that pushes the
    /// figure only speaks when it changes, and an idle session never does.
    pub context_label: String,
    /// The name of the session profile the active session was last loaded
    /// from, as the status bar shows it beside the persona. Empty when the
    /// session names none, and when no session is active.
    pub profile_name: String,
    /// The active session's history revision. The page echoes it back
    /// in `Hello` so the server can tell a safe incremental resume from
    /// one that needs the whole transcript again.
    pub revision: u64,
    /// The persisted color mode — `light`, `dark`, or `system` — applied
    /// before the transcript's first paint.
    pub theme: String,
    /// The active session's prompt templates, in the store's own order —
    /// what the composer's `#` popup filters as the user types. Empty when
    /// no session is active or none has been discovered.
    pub prompt_templates: Vec<PromptTemplateBody>,
}

/// The viewed session's transcript, newest part first: the frame a page's
/// `SessionMeta` header leaves it waiting for.
///
/// It is sent after the header, as its own frame, because it is the one
/// large frame a fresh page needs — at most [`TAIL_MAX_ENTRIES`] entries or
/// [`TAIL_MAX_BYTES`] of wire bytes, whichever comes first. Split from the
/// header, the sidebar and model label are usable before it lands; kept
/// whole, it is the slow link's whole problem. Older entries load a page
/// at a time through `MoreEntries`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptTailBody {
    /// The session the entries belong to: a page that has already switched
    /// away drops the frame rather than show them under another header.
    pub session_id: SessionId,
    /// The newest part of the transcript, in order.
    pub entries: Vec<EntryEnvelope>,
    /// How many entries precede the oldest one carried — how much older
    /// history a scroll to the top can still load.
    pub entries_before: usize,
}

/// One transcript entry on the wire.
///
/// The core entry's own serde form is the session store's **persisted**
/// format, and that format is deliberately lossy in one direction: a
/// `Transient` entry is never persisted, so its deserializer has no arm
/// for it and would read it back as `System`. The browser needs the kind
/// to survive, so the envelope names it explicitly with the core's own
/// `kind_str` vocabulary (`snake_case`) and the browser dispatches on
/// that name — never on the persisted map's tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryEnvelope {
    /// The kind's stable snake_case name, from the core `kind_str`.
    pub kind: String,
    /// The entry, in its wire projection (see [`wire_entry`]).
    pub entry: WireEntry,
    /// Whether the entry is in the model's context right now: the core's
    /// `is_in_context` — pin, override, and the kind's default together.
    /// The browser reads it to dim an excluded entry and to word the
    /// context toggle, and never re-derives it. A frame written before
    /// this field existed deserializes as in context.
    #[serde(default = "default_true")]
    pub in_context: bool,
}

/// The `in_context` default for an envelope that predates the field.
fn default_true() -> bool {
    true
}

impl EntryEnvelope {
    /// Wraps an entry, deriving its kind name from the core vocabulary and
    /// carrying its wire projection.
    #[must_use]
    pub fn new(entry: &ChatEntry) -> Self {
        Self {
            kind: entry.kind_str().to_owned(),
            entry: WireEntry::project(entry),
            in_context: entry.is_in_context(),
        }
    }

    /// The entry's id, read back out of the projection.
    ///
    /// A projected entry always carries its id: it is the persisted serde
    /// form, which has one for every kind. The fallback below is
    /// unreachable for an envelope this crate built, and is a nil id
    /// rather than a panic so a hand-built frame can still be inspected.
    #[must_use]
    pub fn id(&self) -> ChatEntryId {
        self.entry
            .0
            .get("id")
            .and_then(serde_json::Value::as_str)
            .and_then(ChatEntryId::try_from_string)
            .unwrap_or_default()
    }

    /// The entry's primary text — what a user or assistant entry says, or
    /// a tool result's (truncated) output. Empty for kinds with none.
    #[must_use]
    pub fn entry_text(&self) -> &str {
        self.entry
            .0
            .get("kind")
            .and_then(|kind| kind.as_object())
            .and_then(|kind| kind.values().next())
            .and_then(|body| {
                body.get("display")
                    .or_else(|| body.get("text"))
                    .or_else(|| body.get("content"))
                    .or_else(|| body.get("expanded"))
            })
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
    }
}

/// The entry as the browser needs it: the persisted serde form with two
/// heavy fields removed — see [`wire_entry`] for which and why.
///
/// A newtype over the projected JSON rather than a bare `ChatEntry`, so
/// the projection cannot be bypassed by constructing an envelope from the
/// raw entry. It serializes as the JSON it holds (transparent), and
/// deserializes from the same shape, so every frame round-trips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireEntry(serde_json::Value);

impl WireEntry {
    /// Projects an entry for the wire.
    #[must_use]
    pub fn project(entry: &ChatEntry) -> Self {
        Self(wire_entry(entry))
    }

    /// The projected entry as JSON, for a size measurement or a test.
    #[must_use]
    pub fn as_json(&self) -> &serde_json::Value {
        &self.0
    }
}

impl Serialize for WireEntry {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WireEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(Self(serde_json::Value::deserialize(deserializer)?))
    }
}

/// An attachment as the wire carries it: its kind and media type, and no
/// bytes.
///
/// The browser fetches an attachment from the attachment route, which needs
/// an address rather than the bytes themselves. This is built by hand from
/// an [`Attachment`] and never serializes one, so an image's or a clip's
/// bytes are not so much as visited on the way to a frame — a 50 MB video
/// never becomes a frame, however the socket is sized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireAttachment {
    /// The attachment's kind, spelled as the persisted form spells it:
    /// `image`, `video`, or `audio`. The page picks its element by it.
    pub kind: &'static str,
    /// The MIME type (e.g. `"image/png"`, `"video/webm"`, `"audio/webm"`).
    pub media_type: String,
}

impl From<&Attachment> for WireAttachment {
    fn from(attachment: &Attachment) -> Self {
        Self {
            kind: attachment.kind().as_str(),
            media_type: attachment.media_type().to_owned(),
        }
    }
}

/// The attachments of an entry kind that carries them, projected for the
/// wire: a media type per attachment, and no bytes.
fn wire_attachments(attachments: &[Attachment]) -> Vec<WireAttachment> {
    attachments.iter().map(WireAttachment::from).collect()
}

/// A user entry as the wire carries it.
#[derive(Serialize)]
struct WireUser<'a> {
    display: &'a str,
    expanded: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<WireAttachment>,
    #[serde(skip_serializing_if = "AttachmentOutcome::is_empty")]
    outcome: &'a AttachmentOutcome,
}

/// A tool result as the wire carries it.
#[derive(Serialize)]
struct WireToolResult<'a> {
    id: String,
    name: &'a str,
    content: &'a str,
    status: ToolResultStatus,
    /// Present whenever there is a full output to fetch; the output itself
    /// is never carried here, only served by the tool-output route.
    #[serde(skip_serializing_if = "Option::is_none")]
    truncation: Option<&'a TruncationMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pin_position: Option<PinPosition>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_alert: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<WireAttachment>,
}

/// A tool call as the wire carries it.
#[derive(Serialize)]
struct WireToolCall<'a> {
    id: String,
    name: &'a str,
    arguments: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    child_session: Option<SessionId>,
}

/// The kind of an entry as the wire carries it.
///
/// Every variant is the persisted serde form with three differences: the
/// two kinds that carry attachments carry them as [`WireAttachment`]s — no
/// bytes — a tool result's `full_content` is left out, and a tool call's
/// reasoning-item marker is left out, since the browser never replays one.
/// Every other variant serializes through its own `Serialize`, untouched.
enum WireKind<'a> {
    User(WireUser<'a>),
    ToolCall(WireToolCall<'a>),
    ToolResult(WireToolResult<'a>),
    Other(&'a ChatEntryKind),
}

impl Serialize for WireKind<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            // The persisted form is a one-key map: `{"User": {...}}`.
            Self::User(user) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("User", user)?;
                map.end()
            }
            Self::ToolCall(call) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("ToolCall", call)?;
                map.end()
            }
            Self::ToolResult(result) => {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("ToolResult", result)?;
                map.end()
            }
            Self::Other(kind) => kind.serialize(serializer),
        }
    }
}

/// A [`ChatEntry`] whose `kind` is projected for the wire.
///
/// Its fields are the entry's own, restated here, because the entry's
/// `Serialize` cannot be asked for everything-but-`kind`: serializing the
/// real entry would serialize its attachments. A test pins this list to the
/// core type, so a field added there fails there instead of silently
/// vanishing from the page.
#[derive(Serialize)]
struct WireEntryRef<'a> {
    id: &'a ChatEntryId,
    kind: WireKind<'a>,
    timing: &'a EntryTiming,
    #[serde(default)]
    pin_position: Option<PinPosition>,
    #[serde(default)]
    context_override: ContextOverride,
    #[serde(default)]
    context_history: &'a [ContextChangeEvent],
    #[serde(default)]
    token_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_used: Option<&'a str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_requested: Option<&'a str>,
}

/// Projects one entry onto the web UI's wire: the entry's persisted serde
/// form minus the fields the browser never reads from the socket.
///
/// - `ToolResult.full_content` — a tool result's full untruncated output,
///   up to hundreds of kilobytes the page only shows inside a collapsed
///   disclosure. The page fetches it on demand from the tool-output route
///   when the disclosure opens; `truncation` stays, because its presence
///   is how the page knows there is a full output to fetch.
/// - `attachments[*].data` — an attachment's raw bytes, on a user entry or
///   a tool result alike. The page fetches each image from the attachment
///   route, because an `<img>` needs an address. The bytes are not
///   serialized and then removed: they are never serialized at all, so a
///   3 MB image never becomes a twelve-million-element number tree on its
///   way to a frame.
///
/// The projection is wire-only. The core types' serde form is the session
/// store's on-disk format and is never changed by this.
#[must_use]
pub fn wire_entry(entry: &ChatEntry) -> serde_json::Value {
    let kind = wire_kind(&entry.kind);
    serde_json::to_value(WireEntryRef {
        id: &entry.id,
        kind,
        timing: &entry.timing,
        pin_position: entry.pin_position,
        context_override: entry.context_override,
        context_history: &entry.context_history,
        token_count: entry.token_count,
        model_used: entry.model_used.as_deref(),
        model_requested: entry.model_requested.as_deref(),
    })
    .unwrap_or(serde_json::Value::Null)
}

/// The wire form of an entry's kind.
fn wire_kind(kind: &ChatEntryKind) -> WireKind<'_> {
    match kind {
        ChatEntryKind::User {
            display,
            expanded,
            attachments,
            outcome,
        } => WireKind::User(WireUser {
            display,
            expanded,
            attachments: wire_attachments(attachments),
            outcome,
        }),
        ChatEntryKind::ToolCall {
            id,
            name,
            arguments,
            child_session,
            ..
        } => WireKind::ToolCall(WireToolCall {
            id: id.as_str().to_owned(),
            name,
            arguments,
            child_session: child_session.clone(),
        }),
        ChatEntryKind::ToolResult {
            id,
            name,
            content,
            status,
            truncation,
            pin_position,
            is_alert,
            attachments,
            ..
        } => WireKind::ToolResult(WireToolResult {
            id: id.as_str().to_owned(),
            name,
            content,
            status: *status,
            truncation: truncation.as_ref(),
            pin_position: *pin_position,
            is_alert: *is_alert,
            attachments: wire_attachments(attachments),
        }),
        other => WireKind::Other(other),
    }
}

/// A whole entry, placed at its position in the transcript.
///
/// Sent on add and on any non-streaming rewrite (a tool result's status,
/// a model stamp, a context override). The browser replaces whatever it
/// holds at that id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryUpsertBody {
    /// The session the entry belongs to, so a page that has switched
    /// sessions can discard a late frame.
    pub session_id: SessionId,
    /// The entry's index in the session's history.
    pub index: usize,
    /// The entry.
    pub entry: EntryEnvelope,
}

/// One page of older entries, answering a `MoreEntries` request.
///
/// The entries end just before the entry the page named, in history
/// order, bounded by the same 200-entries-or-1-MB rule as a snapshot's
/// tail. `entries_before` counts what precedes the oldest entry in *this*
/// page, so the browser knows whether another scroll can load more.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntriesPageBody {
    /// The session the entries belong to: a page that has switched
    /// sessions drops the frame.
    pub session_id: SessionId,
    /// The older entries, in history order.
    pub entries: Vec<EntryEnvelope>,
    /// How many entries precede the oldest one carried.
    pub entries_before: usize,
}

/// A text chunk extending one of the four streamed entry fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryDeltaBody {
    /// The session the entry belongs to (see [`EntryUpsertBody::session_id`]).
    pub session_id: SessionId,
    /// The entry the chunk extends.
    pub entry_id: ChatEntryId,
    /// Which field the chunk extends.
    pub field: DeltaField,
    /// Where the chunk starts, as a byte offset into the field's UTF-8 text.
    ///
    /// A streaming entry reaches the page two ways at once: this delta, and
    /// a whole-entry upsert sent whenever the entry changed. The two are not
    /// ordered, so a delta can arrive after an upsert that already delivered
    /// part of what it carries. The page applies a chunk by this offset
    /// rather than appending it, so the words land once whatever the order.
    /// It is bytes, not characters, because the server's own cursor is; the
    /// page converts it to its string's index.
    pub offset_bytes: usize,
    /// The text the field holds from that offset on.
    pub chunk: String,
}

/// The session's phase, as the UI reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseBody {
    /// The session the phase belongs to.
    pub session_id: SessionId,
    /// The phase.
    pub phase: jinn_slices::PhaseView,
    /// How many messages are waiting behind the running turn. The page
    /// shows it so a queued message is not simply gone: a queued entry
    /// does not enter the transcript until its turn runs.
    pub queue_len: usize,
}

/// The current model label, corrected by the server when a switch lands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelBody {
    /// The session the model belongs to.
    pub session_id: SessionId,
    /// The human-readable model label.
    pub label: String,
    /// The model's input modalities, in OpenRouter's vocabulary — `text`,
    /// `image`, `video`, `audio` — so the page knows what it may attach
    /// without a dash. Text-only for a model no listing describes.
    /// Serde-defaulted: an older server's frame reads as naming none.
    #[serde(default)]
    pub input_modalities: Vec<String>,
}

/// The session's title, after a rename lands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitleBody {
    /// The session that was renamed.
    pub session_id: SessionId,
    /// The new title.
    pub title: String,
}

/// A session's status-bar facts, pushed when any of them changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsageBody {
    /// The session the facts describe, so a page that has switched
    /// sessions drops a late frame.
    pub session_id: SessionId,
    /// The persona the session is running, as the status bar shows it.
    pub persona: String,
    /// The context usage figure, already formatted by the terminal's own
    /// shared function — the page renders the string and computes nothing.
    pub label: String,
    /// The name of the session profile the session was last loaded from,
    /// as the status bar shows it beside the persona. Empty when the
    /// session names none.
    pub profile_name: String,
}

/// One row of the profile picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRowBody {
    /// The profile's name — what a `LoadProfile`, `SaveProfile`, or
    /// `DeleteProfile` sends back.
    pub name: String,
    /// Whether this is the profile the active session was last loaded from.
    pub is_active: bool,
    /// The name, split into matched and plain runs for the filter the rows
    /// answer. One plain run when the filter is empty.
    pub name_runs: Vec<TextRunBody>,
}

/// The profile picker's rows for one filter.
///
/// Carries no session: saved profiles belong to the instance, not to one
/// session. The filter is echoed so a page that has re-filtered drops a
/// late frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRowsBody {
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// The rows, in the saved profiles' own order, filtered by name.
    pub rows: Vec<ProfileRowBody>,
}

/// The answer to a profile load, save, or delete.
///
/// A refusal is a message here rather than an `error` frame, because it is
/// shown inside the surface that asked — the name prompt for a save — and
/// that surface must be able to tell its own answer from any other error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileResultBody {
    /// Which request this answers, so a surface shows only its own
    /// refusal: `load`, `save`, or `delete`.
    pub request: String,
    /// Empty when the request succeeded; otherwise the sentence to show.
    pub message: String,
    /// The picker's rows as they stand after the request, in the filter the
    /// picker last asked for.
    pub filter: String,
    /// The rows answering `filter`.
    pub rows: Vec<ProfileRowBody>,
}

/// One row of the stored-session picker.
///
/// Richer than a sidebar row: the picker shows sessions that are not
/// loaded, so it carries the stored state, the parent, and the project.
/// The rows are a tree in display order: each names its `depth` so the
/// browser can indent a forked session under its parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerRowBody {
    /// The session.
    pub session_id: SessionId,
    /// Its stored title.
    pub title: String,
    /// Whether it is loaded in memory or only archived on disk.
    pub state: SessionState,
    /// The session this one was forked from, when it was.
    pub parent_id: Option<SessionId>,
    /// The project directory's display name, when the session has one.
    pub project: Option<String>,
    /// How deep the row sits in the visible tree: 0 for a root, one more
    /// for each level under a parent.
    pub depth: usize,
    /// When the session was last modified, as the store holds it. The
    /// browser formats it in its own zone.
    pub updated_at: jiff::Timestamp,
    /// The title, split into matched and plain runs for the filter.
    pub title_runs: Vec<TextRunBody>,
}

/// The stored-session picker's rows for one filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerRowsBody {
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// At most fifty rows.
    pub rows: Vec<PickerRowBody>,
}

/// The rows the model picker shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRowsBody {
    /// The session whose models these are. An open picker drops rows for
    /// a session the page has left — the same reason [`SkillRowsBody`]
    /// carries one.
    pub session_id: SessionId,
    /// The filter the rows answer.
    pub filter: String,
    /// The rows, available first, the active model first among them.
    pub rows: Vec<ModelRowBody>,
}

/// The loaded sessions the sidebar shows, re-sent whenever the list or a
/// row's phase changes.
///
/// A named struct rather than a bare `Vec` inside the tagged enum: an
/// internally tagged variant has nowhere to put its `type` tag when the
/// payload is a sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsBody {
    /// The rows, in the sidebar's order. Library members are excluded.
    pub rows: Vec<SessionRowBody>,
    /// The library members, in the Library view's order.
    pub library: Vec<SessionRowBody>,
    /// Whether the instance is still loading its saved sessions at startup —
    /// the same fact the snapshot's `hydrating` carries, so a page that
    /// connected mid-hydration learns when the list is complete.
    pub hydrating: bool,
}

/// A refused request, with the reason the browser shows the user.
///
/// A named struct for the same reason as [`SessionsBody`]: a bare string
/// cannot carry the internal `type` tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Why the request was refused.
    pub message: String,
}

/// A session's message hold is over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldEndedBody {
    /// The session whose hold settled.
    pub session_id: SessionId,
    /// Why nothing was sent, when nothing was: a hook aborted the message,
    /// or failed. `None` when the message went on to send.
    pub error: Option<String>,
}

/// One row of the model picker.
///
/// The model and provider names arrive split into matched and plain runs
/// so the browser can highlight what the filter hit — the same split the
/// terminal picker draws, from the same shared filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRowBody {
    /// The full row id — what a `SwitchModel` sends back.
    pub provider_id: String,
    /// The model identifier, the row's primary text.
    pub model: String,
    /// The provider block name.
    pub provider_name: String,
    /// Whether the provider is usable (a key is present or unneeded).
    pub is_available: bool,
    /// Whether this row is the session's current model.
    pub is_active: bool,
    /// The model name, split into runs the filter matched and plain runs.
    pub model_runs: Vec<TextRunBody>,
    /// The provider name, split the same way.
    pub provider_runs: Vec<TextRunBody>,
}

// ── Model market ─────────────────────────────────────────────────────
//
// The OpenRouter model market's frames. The rows are the server's own,
// built through the contract crate's projection in the view the page
// last asked for, and every frame echoes that view so the page can drop
// a late answer to text the user typed past.

/// The view the market's rows answer: the filter, the sort column and
/// direction, and the projection mix. A twin of the market contract's
/// own enums — a message crate never depends on another message crate —
/// converted at the server's boundary, like [`SessionRowOrigin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketViewBody {
    /// The filter the rows answer (empty for the unfiltered catalog).
    pub filter: String,
    /// The column the rows are sorted by.
    pub sort: MarketSortBody,
    /// The sort direction.
    pub dir: MarketDirBody,
    /// Where the PROJ column's token mix comes from.
    pub mix: MarketMixBody,
}

/// Which market column the sort is keyed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketSortBody {
    /// Projected $/turn under the active mix — the default.
    Proj,
    /// Prompt price, $/M.
    In,
    /// Completion price, $/M.
    Out,
    /// Cached-input read price, $/M.
    Cache,
    /// Epoch Capabilities Index.
    Eci,
    /// Vals Index overall accuracy.
    Vals,
    /// `author/slug[:variant]`, lexicographic.
    Model,
}

/// The market's sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketDirBody {
    /// Ascending.
    Asc,
    /// Descending.
    Desc,
}

/// Which detail column the endpoint rows are sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailSortBody {
    /// The endpoint's display name, lexicographic.
    Endpoint,
    /// Projected $/turn under the active mix — the default.
    Proj,
    /// Endpoint prompt price, $/M.
    In,
    /// Endpoint completion price, $/M.
    Out,
    /// Endpoint cached-input read price, $/M.
    Cache,
    /// Median time-to-first-token, ms.
    Lat,
    /// Median output throughput, tok/s.
    Tp,
    /// One-day uptime fraction.
    Up,
}

/// The detail page's sort: the column and its direction. The Default
/// row is pinned to the top in every sort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailViewBody {
    pub sort: DetailSortBody,
    pub dir: MarketDirBody,
}

impl Default for DetailViewBody {
    fn default() -> Self {
        Self {
            sort: DetailSortBody::Proj,
            dir: MarketDirBody::Asc,
        }
    }
}

/// Where the market's PROJ mix comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketMixBody {
    /// The shipped constant mix — the default.
    Fixed,
    /// The session tree's measured usage.
    Usage,
}

/// The market's rows for one view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketRowsBody {
    /// The session the page was viewing when it asked. A frame for a
    /// session the page has left is dropped — the mix is tree-derived.
    pub session_id: SessionId,
    /// The view the rows answer.
    pub view: MarketViewBody,
    /// The rows, filtered and sorted under the view.
    pub rows: Vec<MarketRowBody>,
    /// How many listings the catalog holds before the filter.
    pub total: u32,
    /// True while a models fetch is in flight.
    pub loading: bool,
    /// When the catalog was last fetched, as the server's own "Xh ago"
    /// string — `None` before the first load.
    pub updated: Option<String>,
    /// The resolved mix as a display label (`fixed 10M·98%·50k`), so the
    /// page renders the status line and computes nothing.
    pub mix_label: String,
    /// The session's current model id, when it is a single selection —
    /// the row the list marks as current. `None` for an alloy or none.
    pub active_id: Option<String>,
    /// The view asked for the session tree's usage but the tree has no
    /// measured usage yet, so the mix fell back to the fixed constant —
    /// the label reads `fixed` while the toggle reads `usage`.
    pub mix_degraded: bool,
}

/// One market row, as the wire carries it: the numbers pre-formatted by
/// the same formatters the terminal's table renders through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketRowBody {
    /// The full selection id (`openrouter/{author}/{slug}[:variant]`).
    pub id: String,
    /// The listing's author namespace.
    pub author: String,
    /// The model's slug.
    pub slug: String,
    /// The variant suffix (`free`, `thinking`), without the colon.
    pub variant: Option<String>,
    /// The name's base (`author/slug`), split into runs the filter
    /// matched and plain.
    pub name_runs: Vec<TextRunBody>,
    /// The `:variant` suffix as its own runs, so the page dims it while
    /// the filter's highlight rides over it. Empty when no variant.
    pub variant_runs: Vec<TextRunBody>,
    /// Projected $/turn under the active mix (e.g. `$0.5100`).
    pub proj: String,
    /// Prompt price, $/M.
    pub in_m: String,
    /// Completion price, $/M.
    pub out_m: String,
    /// Cached-input read price, $/M (`-` when unpublished).
    pub cache_m: String,
    /// ECI score (`-` when unmatched).
    pub eci: String,
    /// Vals Index accuracy (`-` when unmatched).
    pub vals: String,
    /// Whether this row is the session's current model.
    pub is_active: bool,
}

/// One model's endpoint detail, as the wire carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketDetailBody {
    /// The session the page was viewing when it asked.
    pub session_id: SessionId,
    /// The model the detail belongs to.
    pub model_id: String,
    /// The detail sort the endpoints answer — the echo that lets the
    /// page drop a frame for a sort it has moved past.
    pub view: DetailViewBody,
    /// Advertised context window, in tokens.
    pub context_length: Option<u32>,
    /// The listing id ends in `:free`.
    pub is_free: bool,
    /// The listing advertises conditional pricing overrides.
    pub has_overrides: bool,
    /// The auto-route sentinel first, then every endpoint.
    pub endpoints: Vec<MarketEndpointBody>,
    /// True while the endpoint fetch is in flight.
    pub loading: bool,
    /// The routing tag seeded for this model in `providers.toml`, or
    /// `None` when it auto-routes. The page needs it to tell a no-op
    /// "use" (the Default row on the active, unseeded model) from an
    /// un-seed (the Default row on the active, seeded model).
    pub pinned_tag: Option<String>,
}

/// One endpoint row of the detail page. The sentinel's prices come from
/// the model's own listing; an endpoint's are its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketEndpointBody {
    /// The routing tag, `None` for the auto-route sentinel.
    pub tag: Option<String>,
    /// The display name: the provider's name plus the tag.
    pub name: String,
    /// Projected $/turn under the active mix.
    pub proj: String,
    /// Prompt price, $/M.
    pub in_m: String,
    /// Completion price, $/M.
    pub out_m: String,
    /// Cached-input read price, $/M (`-` when unpublished).
    pub cache_m: String,
    /// Median time-to-first-token, ms (`-` when unpublished).
    pub latency: String,
    /// Median output throughput, tok/s (`-` when unpublished).
    pub throughput: String,
    /// One-day uptime, percent (`-` when unpublished).
    pub uptime: String,
    /// Whether this is the auto-route sentinel.
    pub is_default: bool,
}

/// A market refresh step failed; stale data stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketStaleBody {
    /// The failure, as the status line and the toast show it.
    pub message: String,
}

/// One run of a skill row's text: a stretch the filter matched, or did
/// not. The browser renders the matched runs highlighted and the rest
/// plain; the split is the shared filter's, cut on grapheme boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRunBody {
    /// The run's text.
    pub text: String,
    /// Whether the filter matched this run.
    pub matched: bool,
}

/// One row of the skills modal.
///
/// Everything the browser needs to draw the row and decide what a click
/// does: whether the skill is enabled (the marker), whether it is already
/// loaded into context (a loaded skill cannot be toggled), and where it
/// was discovered from (only a project-scoped skill shows a badge). The
/// skill's body is deliberately absent — the browser never needs it, and
/// a load pins it server-side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRowBody {
    /// The skill's name — what a `ToggleSkill` or `LoadSkill` sends back.
    pub name: String,
    /// The skill's description.
    pub description: String,
    /// Whether the skill passes the session's skill filter.
    pub enabled: bool,
    /// Whether the skill's body is already loaded into the session's context.
    pub loaded: bool,
    /// Whether the skill was discovered from a project-local directory,
    /// as opposed to the user's global skills directory.
    pub is_project: bool,
    /// The name, split into matched and plain runs for the filter the rows
    /// answer. One plain run when the filter is empty.
    pub name_runs: Vec<TextRunBody>,
    /// The description, split the same way.
    pub description_runs: Vec<TextRunBody>,
}

/// The skills modal's rows for one filter.
///
/// Carries the session the rows describe: an open modal must ignore rows
/// for a session the page has left. The filter is echoed so a page that
/// has typed past it can drop the frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRowsBody {
    /// The session whose skills these are.
    pub session_id: SessionId,
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// The rows, sorted by skill name, filtered by the shared filter.
    pub rows: Vec<SkillRowBody>,
}

/// One prompt template, as the composer's `#` popup lists it.
///
/// The name is what a `#name` token spells; the description sits beside it.
/// Never the body: the body reaches the model through the expansion every
/// user entry gets at send time, so the page has no use for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTemplateBody {
    /// The template's name, as the `#name` token spells it.
    pub name: String,
    /// The template's description.
    pub description: String,
}

/// A session's prompt templates, in the store's own order.
///
/// Carries the session it describes: a page must ignore it for a session
/// it has left. It rides every snapshot and is pushed again when the
/// session's scan finishes, so a page always holds the list of the session
/// it views. Nothing is filtered here — the page filters as the user
/// types, so the server is asked nothing per keystroke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTemplatesBody {
    /// The session whose templates these are.
    pub session_id: SessionId,
    /// The templates, name and description, in the store's own order.
    pub templates: Vec<PromptTemplateBody>,
}

/// One row of the tools modal.
///
/// Everything the browser needs to draw the row and decide what a click
/// does. `enabled` is the session's live tool filter read at row build —
/// the same predicate the prompt's gate applies — so the mark the page
/// shows is the truth the model sees. The description is the definition's
/// first sentence, the scannable form the shared row builder truncates
/// to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRowBody {
    /// The tool's name — what a `ToggleTool` sends back.
    pub name: String,
    /// The description's first sentence.
    pub description: String,
    /// Whether the session's tool filter currently permits the tool.
    pub enabled: bool,
    /// The name, split into matched and plain runs for the filter the rows
    /// answer. One plain run when the filter is empty.
    pub name_runs: Vec<TextRunBody>,
    /// The description, split the same way.
    pub description_runs: Vec<TextRunBody>,
}

/// The tools modal's rows for one filter.
///
/// Carries the session and echoes the filter for the same reasons
/// [`SkillRowsBody`] does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRowsBody {
    /// The session whose tools these are.
    pub session_id: SessionId,
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// The rows, sorted case-insensitively by name, filtered by the shared
    /// filter.
    pub rows: Vec<ToolRowBody>,
}

/// One row of the applets modal.
///
/// Everything the browser needs to draw the row and decide what a click
/// does. `href` is the saved applet's URL on the applets server while it
/// is serving — `http://<bind>/applets/<id>/`, opening a new tab — and
/// `None` while the server is offline or the id fails the validity gate,
/// in which case the row renders disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppletRowBody {
    /// The applet's directory id — its URL path segment.
    pub id: String,
    /// The applet's display title.
    pub title: String,
    /// The title, split into matched and plain runs for the filter the rows
    /// answer. One plain run when the filter is empty.
    pub title_runs: Vec<TextRunBody>,
    /// Where the row opens, or `None` for a disabled row.
    pub href: Option<String>,
}

/// The applets modal's rows for one filter, with the server's serving phase.
///
/// The applets catalog is instance-wide, so unlike the other rows bodies
/// this one names no session: a frame answers whichever page asked, and the
/// browser matches it to the filter it is holding. `bind` is the resolved
/// `host:port` while `serving`, and empty while offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppletRowsBody {
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// Whether applets are reachable (the web UI has bound).
    pub serving: bool,
    /// The web UI origin applets serve from (`http://host:port`); empty
    /// while offline.
    pub origin: String,
    /// The rows, newest first, filtered by the shared fuzzy filter.
    pub rows: Vec<AppletRowBody>,
}

/// The display state of one MCP server row's status badge.
///
/// The shared derivation's four states, as the wire carries them. The
/// browser renders the word; it never derives the badge itself, because a
/// disabled server is `off` no matter what its connection last reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpBadgeBody {
    /// Disabled for the session — no connection wanted.
    Off,
    /// Enabled and coming up, or not yet reported.
    Starting,
    /// Enabled, live connection.
    Running,
    /// Enabled; the connection failed or was torn down.
    Dead,
}

/// One row of the MCP servers modal.
///
/// The name, the launch summary, the session's enablement mark, and the
/// badge the shared derivation produced from the runtime cell's effective
/// status projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRowBody {
    /// The server name — the `[mcp.<name>]` table key, and what a
    /// `ToggleMcp` sends back.
    pub name: String,
    /// The launch summary (command and args).
    pub description: String,
    /// Whether the session has this server enabled.
    pub enabled: bool,
    /// The status badge the row shows.
    pub badge: McpBadgeBody,
    /// The name, split into matched and plain runs for the filter the rows
    /// answer. One plain run when the filter is empty.
    pub name_runs: Vec<TextRunBody>,
    /// The description, split the same way.
    pub description_runs: Vec<TextRunBody>,
}

/// The MCP servers modal's rows for one filter.
///
/// Carries the session and echoes the filter for the same reasons
/// [`SkillRowsBody`] does. A push after a runtime-cell write answers the
/// filter that session's modal last asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRowsBody {
    /// The session whose MCP servers these are.
    pub session_id: SessionId,
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// The rows, sorted case-insensitively by name, filtered by the shared
    /// filter.
    pub rows: Vec<McpRowBody>,
}

/// One row of the persona modal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaRowBody {
    /// The persona's name — what a `SwitchPersona` sends back.
    pub name: String,
    /// Short description shown after the name.
    pub description: String,
    /// Whether this row is the session's current persona.
    pub is_active: bool,
    /// The name, split into matched and plain runs for the filter the rows
    /// answer. One plain run when the filter is empty.
    pub name_runs: Vec<TextRunBody>,
    /// The description, split the same way.
    pub description_runs: Vec<TextRunBody>,
}

/// The persona modal's rows for one filter.
///
/// Carries the session and echoes the filter for the same reasons
/// [`SkillRowsBody`] does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonaRowsBody {
    /// The session whose persona choice these rows mark.
    pub session_id: SessionId,
    /// The filter the rows answer (empty for the unfiltered list).
    pub filter: String,
    /// The rows, in the personas' own (name-sorted) order, filtered by the
    /// shared filter.
    pub rows: Vec<PersonaRowBody>,
}

/// The page's color mode after a theme change lands.
///
/// Carries no session: the mode is the instance's, not one session's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeBody {
    /// The mode — `light`, `dark`, or `system`.
    pub theme: String,
}

/// One pending composer image on the wire, from a paste, a picked file,
/// or a scanned URL.
///
/// Deliberately one shape for all three: the browser holds every pending
/// image as base64 bytes and a name, and the server ingests them the same
/// way whatever their source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUploadBody {
    /// A display name for the chip (the picked file's name, or
    /// "pasted image" for a paste).
    pub name: String,
    /// The base64-encoded image bytes, with no data-URL prefix.
    pub data_base64: String,
}

/// One clip the page has already uploaded, named on a send by its id.
///
/// A video or audio clip's bytes went over the upload route and wait under
/// `id`; the send carries the id and the name the chip showed, never the
/// bytes. The server takes the staged clip when it builds the entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipRefBody {
    /// The id the upload route answered with.
    pub id: String,
    /// A display name for the transcript, as the chip showed it.
    pub name: String,
}

/// The new-session form's choices, read from the live configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSessionOptionsBody {
    /// The configured `[[project.entry]]` paths, as the form shows them.
    /// An empty list renders the "no projects configured" refusal.
    pub projects: Vec<String>,
    /// The configured lifecycle names, each paired with the argument
    /// count its setup declares (0 for a lifecycle that takes none).
    /// The blank lifecycle is the form's own first row and is not listed.
    pub lifecycles: Vec<LifecycleOptionBody>,
}

/// One project or lifecycle option the new-session form lists.
///
/// A named struct: a tuple has no field names on the wire, and the
/// browser reads `name`, `param_count`, and `params` by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleOptionBody {
    /// The lifecycle's name — what a `CreateSession` sends back.
    pub name: String,
    /// How many arguments its setup requires. 0 hides the arguments field.
    pub param_count: usize,
    /// Each argument as the setup's template spells it, in order — `<branch>`
    /// for a named placeholder, `$1` for a positional one. What the page
    /// shows so the user knows which argument is which; a count alone
    /// cannot say.
    pub params: Vec<String>,
}

// ---------------------------------------------------------------------------
// The dash
// ---------------------------------------------------------------------------

/// The whole session tree's totals, as the terminal status bar aggregates
/// them. Only sent while the tree has more than one session — the bar's
/// own rule — so a lone session never sees the block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeStatsBody {
    /// How many sessions the tree holds.
    pub session_count: usize,
    /// The tree's cache-hit percentage; absent when no measured turn in the
    /// tree reported a cache hit.
    pub cache_hit_percent: Option<u32>,
    pub tokens_sent: String,
    pub tokens_received: String,
    pub cost: String,
    pub turn_count: u32,
    /// `HH:MM:SS`.
    pub working: String,
}

/// Every figure the terminal status bar shows for the active session, each
/// already formatted by the shared statistics function — the page renders
/// the strings and computes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStatsBody {
    /// The session the figures describe, so a page that has switched
    /// sessions drops a late frame.
    pub session_id: SessionId,
    /// `true` for a decision record, whose line carries only the tokens,
    /// the cost and the model — the terminal bar's own rule. A record has
    /// no context in use, no turns and no working time, so the page hides
    /// those rows. Serde-defaulted: an older server's frame reads as a
    /// conversation.
    #[serde(default)]
    pub is_record: bool,
    /// The working directory, shortened as the terminal shows it.
    pub cwd: String,
    /// The cache-hit percentage; absent when no measured turn reported a
    /// cache hit, in which case the page shows no cache row.
    pub cache_hit_percent: Option<u32>,
    pub tokens_sent: String,
    pub tokens_received: String,
    /// The context usage figure, the same string the status bar shows.
    pub context_label: String,
    pub cost: String,
    pub turn_count: u32,
    /// `HH:MM:SS`.
    pub working: String,
    /// The provider, model, reasoning effort and modalities, as the bar's
    /// right side shows them.
    pub model: String,
    /// The active model's input modalities, in OpenRouter's vocabulary —
    /// `text`, `image`, `video`, `audio` — spelled out beside the glyphs
    /// the label carries. Serde-defaulted: an older server's frame reads as
    /// naming none, and the page keeps what it holds.
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// The tree's totals; absent while the tree has one session.
    pub tree: Option<TreeStatsBody>,
    /// The session's canvas page — the absolute URL the `canvas` tool
    /// answered with — while that page is served; absent when the session
    /// has no canvas, so the dash shows no row. A bound canvas comes back on
    /// its own when the session is loaded, so this is the dash's standing
    /// link to the page, not only the moment it was first served.
    /// Serde-defaulted: an older server's frame carries no canvas row.
    #[serde(default)]
    pub canvas: Option<String>,
}

/// A directory-path verdict, resolved by the server through the terminal
/// cwd popup's own resolver.
///
/// Internally tagged by `kind`, so a verdict reads as one word on the wire
/// (`ok`, `empty`, `not_a_directory`) with its path flattened beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CwdVerdict {
    /// Resolved to an existing directory; carries the canonical path.
    Ok {
        /// The canonical path the input resolved to.
        path: String,
    },
    /// Empty or whitespace-only input.
    Empty,
    /// Does not exist or is not a directory; carries the offending path.
    NotADirectory {
        /// The path as it resolved, which names what is wrong.
        path: String,
    },
}

/// The answer to a `CheckCwd`: the verdict for exactly the text asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CwdCheckBody {
    /// The session whose cwd was the resolve base, so a page that has
    /// switched sessions drops a late frame.
    pub session_id: SessionId,
    /// The text the check resolved, verbatim as the page sent it. The page
    /// drops a reply whose text is not its current draft, so an older reply
    /// never overwrites a newer one.
    pub text: String,
    pub verdict: CwdVerdict,
}

/// A session's working directory changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CwdBody {
    /// The session whose cwd changed.
    pub session_id: SessionId,
    /// The new working directory, shortened as the dash shows it.
    pub cwd: String,
}

/// One pinned entry, as the terminal sidebar's pins section labels it: the
/// badge, the kind prefix, and the truncated content, already assembled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashPinRowBody {
    /// The entry a tap jumps the transcript to.
    pub entry_id: ChatEntryId,
    pub text: String,
}

/// The dash's pinned rows for one session, in the sidebar's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashPinRowsBody {
    pub session_id: SessionId,
    pub rows: Vec<DashPinRowBody>,
}

/// One task under a phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashTaskRowBody {
    pub description: String,
    pub status: TaskStatus,
}

/// One phase and the tasks beneath it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashTaskPhaseBody {
    pub description: String,
    pub tasks: Vec<DashTaskRowBody>,
    /// Whether this is the list's active phase.
    pub is_active: bool,
    /// Whether any task in this phase is still pending or postponed.
    pub has_pending_work: bool,
}

/// The dash's task list for one session: every phase with its tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashTasksBody {
    pub session_id: SessionId,
    pub phases: Vec<DashTaskPhaseBody>,
    /// How many tasks are done, and how many there are.
    pub done: usize,
    pub total: usize,
}

/// One enabled MCP server and its live status, as the terminal sidebar
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashMcpRowBody {
    pub name: String,
    pub badge: McpBadgeBody,
}

/// The dash's MCP rows for one session: the enabled servers only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashMcpRowsBody {
    pub session_id: SessionId,
    pub rows: Vec<DashMcpRowBody>,
}

/// What the page needs to subscribe this browser to push: whether the
/// server can send pushes at all, and the key it signs them with.
///
/// The public key is a runtime fact, never a build constant: each instance
/// generates its own key pair, so the page can only learn it from the
/// server it is talking to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushInfoBody {
    /// Whether the server holds a key pair and can therefore send pushes.
    /// False when the data dir could not be read or written; the page then
    /// reports notifications as unavailable, which is a different state
    /// from a page served over plain http.
    pub supported: bool,
    /// The application server (VAPID) public key: the uncompressed P-256
    /// point as unpadded base64url — the form `pushManager.subscribe`'s
    /// `applicationServerKey` takes. `None` when `supported` is false.
    pub public_key: Option<String>,
}

/// One browser's push subscription, as its push manager issued it.
///
/// The endpoint is a bearer capability — whoever holds it can send to that
/// browser — so the server stores it as a secret and never logs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscriptionBody {
    /// The push service's address for this subscription, verbatim. The host
    /// names the browser vendor's service; the path is the browser's own.
    pub endpoint: String,
    /// The keys the payload is encrypted with.
    pub keys: PushKeysBody,
}

/// A push subscription's encryption keys, each base64url-encoded as the
/// browser issued it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushKeysBody {
    /// The subscription's P-256 public key, for the ECDH agreement.
    #[serde(rename = "p256dh")]
    pub p256dh: String,
    /// The authentication secret, mixed into the key derivation.
    pub auth: String,
}
