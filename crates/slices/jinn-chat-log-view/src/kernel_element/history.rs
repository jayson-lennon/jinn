//! Renders the conversation history.
//!
//! Each entry in the chat log is displayed with a distinct visual style so the user
//! can tell them apart at a glance:
//!
//! - **User messages** appear as white text on a dark gray background block.
//! - **System messages** appear muted in dark gray.
//! - **Actor messages** appear highlighted with the actor's name and content.
//! - **Assistant messages** appear in white with no background.
//! - **Tool calls** appear as dark text on a dark green background block.
//! - **Tool results** appear as dark text on a dark green (success) or dark red
//!   (failure) background block.
//!
//! A 2-column gutter on the left shows a dark gray background by default,
//! and turns yellow when the cursor selects an entry. Pinned entries show
//! a 📌 emoji in the gutter. When a pinned entry is selected, the gutter
//! background changes to the focus accent color (yellow by default) so the
//! pin highlight is unmistakable.
//!
//! The gutter is rendered as a separate column from the content so that
//! line wrapping does not break the gutter display.
//!
//! Text wraps within the available space.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jinn_chat_log_view_msg::{
    DEFAULT_MIN_COLLAPSE_COUNT, PROXIMITY_COUNT, VisualItem, build_visual_items,
};
use jinn_core_types::EntryTiming;
use jinn_core_types::SessionId;
use jinn_core_types::ToolCallId;
use jinn_kernel::common::app_state::AppState;
use jinn_kernel::common::render_ctx::RenderCtx;
use jinn_kernel::common::ui_element::UiElement;
use jinn_kernel::protocol::ToolResultStatus;
use jinn_kernel::protocol::{ChatEntry, ChatEntryId, ChatEntryKind};
use jinn_session_state::ChatSessionState;
use jinn_slices::DrawContext;
use jinn_slices::PhaseView;
use jinn_theme::Theme;
use jinn_tools_msg::SPAWN_SUBAGENT_TOOL_NAME;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use super::loading_indicator::LoadingIndicator;
use crate::chat_log::{
    EntryGraphics, GUTTER_WIDTH, GutterStyle, RenderContext, ScrollState, build_blank_gutter_lines,
    build_collapsed_block_gutter_line, build_entry_gutter_lines, compute_scroll,
    entry_to_lines_with_slots, find_visible_indices, render_scroll_indicator, wrapped_slot_offsets,
};
use jinn_chat_log_view_msg::{EntryLineCache, ImageKey, ImageSlot};
use jinn_preferences_config::schemas::ChatLogConfig;
use jinn_preferences_config::schemas::GraphicsConfig;

/// Default number of lines to show for tool entries (calls and results) before truncating.
const DEFAULT_TOOL_ENTRY_MAX_LINES: u16 = 6;

/// Shortest gap between two renders of the streaming entry.
///
/// One frame at the TUI's redraw cadence. It is not configurable: if the
/// interval ever needs to change, it changes here and nowhere else.
pub(crate) const STREAM_RENDER_INTERVAL: Duration = Duration::from_millis(16);

// alternatives: |❚┃╏⣿𜺏░▒▓
const GUTTER_STR: &str = "𜺏 ";

/// Hash of the status-derived render inputs that change an entry's rendered
/// lines without changing its content fingerprint (paired tool-result
/// background tint, streaming flag, subagent-waiting line). Used as the
/// render-variant component of the entry line cache key so the cache
/// invalidates when any of them flips.
///
/// Shared with the off-thread layout worker, which must produce byte-identical
/// variants or every count it publishes would miss.
pub(crate) fn render_variant(
    paired_status: Option<ToolResultStatus>,
    is_streaming: bool,
    is_waiting_on_subagent: bool,
    graphics: &EntryGraphics,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (paired_status, is_streaming, is_waiting_on_subagent).hash(&mut hasher);
    // The graphics epoch and slot rows ride the variant: a `[graphics]`
    // config flip (epoch bump) or a rows change (image decoded, cap
    // edited) invalidates every affected entry's cached count.
    graphics.epoch.hash(&mut hasher);
    graphics.rows.hash(&mut hasher);
    hasher.finish()
}

/// The per-entry render inputs that live in application state rather than in
/// the history itself.
///
/// Snapshotted once per layout job so the off-thread measurement sees a stable
/// set: the render pass gathers the same three things every frame, and a
/// measurement taken across a state change would produce counts that no frame
/// could ever hit.
pub(crate) struct LayoutInputs {
    /// Theme colors, cloned once per job rather than once per entry.
    theme: Theme,
    /// Entries whose tool result content is expanded.
    expanded: HashSet<ChatEntryId>,
    /// Tool call entries still streaming their arguments.
    streaming: HashSet<ChatEntryId>,
    /// Child sessions loaded and actively running, by session id.
    running_children: HashSet<SessionId>,
    /// Graphics inputs: the epoch plus per-entry slot rows, snapshotted off
    /// the graphics cell. The worker measures with exactly what the render
    /// pass last rendered; where they disagree (a just-attached image the
    /// worker saw before the decode landed), the variant hash — which folds
    /// these rows — forces the miss and the render pass's count wins.
    graphics_epoch: u64,
    graphics_rows: HashMap<ChatEntryId, Vec<u16>>,
}

/// The per-entry render key for one visible entry, copied out of the
/// entry before the `&mut self` render helpers run (they re-resolve the
/// entry from its history index; these fields are the borrowed reads).
struct EntryRenderInputs {
    is_selected: bool,
    is_expanded: bool,
    max_lines: u16,
    variant: u64,
    is_pinned: bool,
    is_included_in_context: bool,
}

impl LayoutInputs {
    /// Whether these inputs carry image rows for any entry: the witness
    /// that a snapshot which decoded nothing still saw the images.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn names_an_image(&self) -> bool {
        self.graphics_rows.values().any(|rows| !rows.is_empty())
    }

    /// Snapshots the layout inputs for one session.
    pub(crate) fn snapshot(state: &AppState, session_id: &SessionId) -> Self {
        use jinn_slices::PhaseView;

        let running_children = state
            .session
            .iter()
            .filter(|(_, child)| {
                matches!(
                    child.phase(),
                    PhaseView::Streaming | PhaseView::Working | PhaseView::Cancelling
                )
            })
            .map(|(id, _)| id.clone())
            .collect();

        let session = state.session.get(session_id);
        let (graphics_epoch, graphics_rows) = graphics_snapshot(state, session_id);
        Self {
            theme: state.frontend.theme.clone(),
            expanded: session.map_or_else(HashSet::new, ChatSessionState::expanded_entry_ids),
            streaming: session.map_or_else(HashSet::new, ChatSessionState::streaming_tool_call_ids),
            running_children,
            graphics_epoch,
            graphics_rows,
        }
    }

    /// The graphics inputs for one entry: epoch plus its slot rows, from
    /// this snapshot. Inactive (`rows` empty) when graphics are off or the
    /// snapshot holds no rows for the entry.
    pub(crate) fn graphics_for(&self, entry: &ChatEntry) -> EntryGraphics {
        EntryGraphics {
            epoch: self.graphics_epoch,
            rows: self
                .graphics_rows
                .get(&entry.id)
                .cloned()
                .unwrap_or_default(),
        }
    }

    /// Whether this entry's tool result content is expanded.
    pub(crate) fn is_expanded(&self, id: &ChatEntryId) -> bool {
        self.expanded.contains(id)
    }

    /// The theme to render this job's entries with.
    pub(crate) fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Whether this tool call's arguments render through the streaming path.
    ///
    /// Takes the entry rather than its id because the abandoned-partial case
    /// reads the entry's timing and context membership; the live case is a set
    /// lookup. Delegates to [`is_streaming_tool_call`] so the render pass and
    /// the layout worker cannot disagree.
    pub(crate) fn is_streaming(&self, entry: &ChatEntry) -> bool {
        is_streaming_tool_call(entry, &self.streaming)
    }

    /// Whether this `spawn_subagent` call is waiting on a loaded, running child session.
    pub(crate) fn is_task_waiting(
        &self,
        entry: &ChatEntry,
        tool_result_statuses: &HashMap<ToolCallId, ToolResultStatus>,
    ) -> bool {
        let ChatEntryKind::ToolCall {
            id,
            name,
            child_session,
            ..
        } = &entry.kind
        else {
            return false;
        };
        if name != SPAWN_SUBAGENT_TOOL_NAME {
            return false;
        }
        // A paired result means the tool already finished.
        if tool_result_statuses.contains_key(id) {
            return false;
        }
        child_session
            .as_ref()
            .is_some_and(|child| self.running_children.contains(child))
    }
}

/// Display element for the full conversation history.
#[derive(Debug, Default)]
pub struct ChatLogElement {
    /// The loading status line shown while a session loads.
    loading: LoadingIndicator,
    /// The terminal row each image slot painted at last frame, keyed by
    /// image key. Test observation only — the real paint target is the
    /// terminal, which a `TestBackend` cannot capture for graphics
    /// protocols (the glyphs/escapes a real terminal shows never appear in
    /// the test buffer), so placement asserts against this instead.
    painted_slots: Vec<(ImageKey, i16)>,
    /// The streaming entry's previous rendering, carried between frames so a
    /// throttled frame can paint the previous text instead of re-deriving it.
    ///
    /// Held on the element rather than in `paint` because the element is one
    /// long-lived instance registered with the registry: a local would not
    /// survive to the next frame, and would throttle nothing.
    stream_lines: Option<StreamedLines>,
}

/// The previous frame's rendering of the streaming entry.
///
/// Reused verbatim while a frame is throttled. Dropped as soon as the entry
/// stops streaming, so a settled entry can never paint from it.
#[derive(Debug)]
struct StreamedLines {
    /// The entry these lines belong to.
    id: ChatEntryId,
    /// The wrapped line count they occupy.
    wrapped_count: u32,
    /// The rendered lines themselves.
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    lines: Arc<Vec<Line<'static>>>,
    /// When they were rendered.
    rendered_at: Instant,
}

impl ChatLogElement {
    /// Create a new chat log element.
    #[must_use]
    pub fn new() -> Self {
        Self {
            loading: LoadingIndicator::default(),
            stream_lines: None,
            painted_slots: Vec::new(),
        }
    }

    /// Whether the streaming entry is due a re-render.
    ///
    /// Every streamed token changes that entry's content fingerprint, so its
    /// cache entry misses and the whole entry re-renders inline: markdown
    /// parse, every code block re-highlighted, a wrap count, and a clone.
    /// Bounding that to one render per frame interval keeps the redraw
    /// cadence — which is what the eye tracks — rather than the token rate.
    pub(crate) fn stream_render_due(&self) -> bool {
        self.stream_lines
            .as_ref()
            .is_none_or(|streamed| streamed.rendered_at.elapsed() >= STREAM_RENDER_INTERVAL)
    }

    /// The throttled lines reusable for `id`, if any.
    ///
    /// `None` whenever there is no previous render to reuse, which sends the
    /// caller down the real render path — suppression is an optimisation and
    /// must never be the reason an entry has no lines to paint.
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    pub(crate) fn reusable_stream_lines(
        &self,
        id: &ChatEntryId,
    ) -> Option<(u32, Arc<Vec<Line<'static>>>)> {
        let streamed = self.stream_lines.as_ref()?;
        (streamed.id == *id).then(|| (streamed.wrapped_count, Arc::clone(&streamed.lines)))
    }

    /// Record the streaming entry's rendering, stamped with this instant.
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    fn record_stream_lines(
        &mut self,
        id: ChatEntryId,
        wrapped_count: u32,
        lines: Arc<Vec<Line<'static>>>,
    ) {
        self.stream_lines = Some(StreamedLines {
            id,
            wrapped_count,
            lines,
            rendered_at: Instant::now(),
        });
    }

    /// Forget the streaming entry's rendering.
    fn forget_stream_lines(&mut self) {
        self.stream_lines = None;
    }
}

impl UiElement for ChatLogElement {
    fn name(&self) -> String {
        "chat-log".to_owned()
    }

    fn is_selectable(&self) -> bool {
        true
    }

    fn render(&mut self, frame: &mut Frame<'_>, area: Rect, ctx: &RenderCtx) {
        self.paint(frame, area, ctx as &dyn DrawContext<AppState>);
    }
}

impl ChatLogElement {
    /// The terminal rows image slots painted at last frame — test
    /// observation of the paint geometry, which a `TestBackend` buffer
    /// cannot capture for graphics protocols.
    #[doc(hidden)]
    #[must_use]
    pub fn painted_slots(&self) -> &[(ImageKey, i16)] {
        &self.painted_slots
    }

    /// Paints the conversation history into `area`.
    ///
    /// The registered draw function calls this against the slice's one
    /// element instance, so the loading throbber's animation state
    /// advances across frames rather than being rebuilt per frame.
    ///
    /// Takes the draw context as a trait object: the registry is keyed
    /// on the state type so it can live in a `'static` cell, and this
    /// is the only context the render pass builds.
    pub fn paint(&mut self, frame: &mut Frame<'_>, area: Rect, ctx: &dyn DrawContext<AppState>) {
        let state = ctx.state();
        if state.session.is_loading() {
            self.loading.paint(frame, area, &state.frontend.theme);
            return;
        }

        let painted_slots: std::rc::Rc<std::cell::RefCell<Vec<(ImageKey, i16)>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut render = HistoryRender::new(
            state,
            area,
            ctx.config(),
            std::rc::Rc::clone(&painted_slots),
        );
        render.prepare_graphics(state);
        render.compute_visual_items();
        render.build_tool_result_map();

        // The entry accumulating assistant content is the one entry whose
        // content changes every frame, so it is the only one worth throttling.
        // `None` when nothing is streaming, which disables the throttle
        // entirely — settled history always renders when asked to.
        let streaming_id = render.streaming_entry_id();
        let throttled: Option<(u32, Arc<Vec<Line<'static>>>)> = match &streaming_id {
            Some(id) if self.stream_render_due() => None,
            Some(id) => self.reusable_stream_lines(id),
            None => {
                // Streaming stopped; never paint a settled entry from this.
                self.forget_stream_lines();
                None
            }
        };

        if let Some(cell) = state.frontend.line_cache_cell() {
            cell.update(|cache| {
                render.compute_line_ranges(cache, streaming_id.as_ref(), throttled.as_ref());
                render.compute_scroll();

                {
                    let session = state.active_session();
                    session.set_last_max_offset(render.scroll.max_offset);
                    session.set_entry_line_ranges_if_changed(&render.entry_line_ranges);
                    session.set_viewport_height(area.height);
                    session.set_blank_count(render.scroll.blank_count as u32);
                    session.set_rendered_scroll_offset(render.scroll.clamped);
                    // Published so a session loaded later measures at the width
                    // this frame used, instead of being measured at a guessed
                    // width and thrown away as stale.
                    session.set_content_width(render.content_width);
                    // The same arrangement for the collapse threshold: the
                    // coverage probe runs off the render thread and must build
                    // the same visual items this frame built.
                    session.set_min_collapse_count(render.min_collapse_count);
                }

                render.find_visible_indices();
                render.build_blank_lines();
                render.render_visible_entries(cache);
            });

            // Only an actual render stamps the interval, and only for the
            // entry that was actually rendered. A frame that fell through to
            // render still produces reusable lines, so it stamps too.
            if let (Some(id), Some((wrapped_count, lines))) =
                (streaming_id, render.stream_rendered())
            {
                self.record_stream_lines(id, wrapped_count, lines);
            }
        }
        render.paint(frame);
        self.painted_slots.clone_from(&painted_slots.borrow());
    }
}

// ---------------------------------------------------------------------------
// Measurement coverage
// ---------------------------------------------------------------------------

/// Whether every line the chat log would draw for `session_id` is already
/// measured at `content_width`.
///
/// The frontend calls this before switching to a session, to decide whether the
/// switch needs a measurement dispatched or can happen outright. A `true`
/// answer means the next frame's layout pass hits the cache for every item and
/// costs a hash lookup per entry; a `false` answer means it would re-render
/// the whole history inline, which is what freezes the UI on a large session.
///
/// Lives beside [`render_variant`] rather than in the `jinn-chat-log-view`
/// slice deliberately: a coverage answer is only meaningful if it computes the
/// same cache key the render pass computes, and the slice cannot see the
/// domain-side render variant. The two loops are therefore kept adjacent and
/// pinned together by tests.
pub fn is_session_measured(
    cache: &mut EntryLineCache,
    state: &AppState,
    session_id: &SessionId,
    content_width: u16,
) -> bool {
    // Probed as a side effect: a width the cache has not seen clears it, and
    // the first probe then misses. Skipping the probe would make a resize look
    // like a warm cache, and the next frame would then do the full inline pass
    // this function exists to avoid.
    let Some(session) = state.session.get(session_id) else {
        return false;
    };
    let probe = CoverageProbe::new(state, session, content_width);
    probe.all_cached(cache)
}

/// The per-session inputs a coverage check resolves, gathered once so the walk
/// below reads as a single pass over the visual items.
struct CoverageProbe<'a> {
    history: &'a [ChatEntry],
    tool_result_statuses: HashMap<ToolCallId, ToolResultStatus>,
    streaming_tool_call_ids: HashSet<ChatEntryId>,
    running_children: HashSet<SessionId>,
    expanded: HashSet<ChatEntryId>,
    shown_ignored_blocks: HashSet<ChatEntryId>,
    content_width: u16,
    min_collapse_count: usize,
    /// Graphics rows per entry, resolved exactly as the render pass and the
    /// layout worker resolve them.
    graphics_rows: HashMap<ChatEntryId, Vec<u16>>,
    graphics_epoch: u64,
}

impl<'a> CoverageProbe<'a> {
    /// Resolves the same inputs [`HistoryRender::compute_line_ranges`] resolves.
    ///
    fn new(state: &'a AppState, session: &'a ChatSessionState, content_width: u16) -> Self {
        let (graphics_epoch, graphics_rows) = graphics_snapshot(state, session.session_id());
        Self {
            history: session.history(),
            tool_result_statuses: tool_result_statuses_of(session.history()),
            streaming_tool_call_ids: session.streaming_tool_call_ids(),
            running_children: running_session_ids(state),
            expanded: session.expanded_entry_ids(),
            shown_ignored_blocks: session.shown_ignored_blocks_snapshot(),
            content_width,
            // Read back from the last render rather than from the
            // configuration layer: this runs off the render thread, where no
            // config handle is in scope, and a threshold that disagreed with
            // the frame's would make the probe count items that frame will
            // never build. `None` before the first render, which is also the
            // built-in default.
            min_collapse_count: session
                .min_collapse_count()
                .unwrap_or(DEFAULT_MIN_COLLAPSE_COUNT),
            graphics_rows,
            graphics_epoch,
        }
    }

    /// Whether every visual item resolves to a cache hit at the probed width.
    ///
    /// One `for` loop: the walk is the whole check.
    fn all_cached(&self, cache: &mut EntryLineCache) -> bool {
        let visual_items = build_visual_items(
            self.history,
            &self.shown_ignored_blocks,
            PROXIMITY_COUNT,
            self.min_collapse_count,
        );
        visual_items.iter().all(|item| match item {
            // A collapsed block is always exactly one line and is never stored
            // in the cache, so probing it would report a miss that no
            // measurement could ever fix.
            VisualItem::CollapsedIgnoredBlock { .. } => true,
            VisualItem::Entry(history_index) => {
                let Some(entry) = self.history.get(*history_index) else {
                    return false;
                };
                cache
                    .probe(
                        entry,
                        self.expanded.contains(&entry.id),
                        self.variant_of(entry),
                        self.content_width,
                    )
                    .hit
                    .is_some()
            }
        })
    }

    /// The render-variant key this entry would be probed under, computed
    /// exactly as the render pass and the layout worker compute it.
    fn variant_of(&self, entry: &ChatEntry) -> u64 {
        render_variant(
            paired_status_for(entry, &self.tool_result_statuses),
            is_streaming_tool_call(entry, &self.streaming_tool_call_ids),
            is_task_waiting(entry, &self.tool_result_statuses, &self.running_children),
            &self.entry_graphics(entry),
        )
    }

    /// The graphics inputs for one entry, from this probe's snapshot.
    fn entry_graphics(&self, entry: &ChatEntry) -> EntryGraphics {
        EntryGraphics {
            epoch: self.graphics_epoch,
            rows: self
                .graphics_rows
                .get(&entry.id)
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// Pairs tool call IDs with their result status for background coloring.
fn tool_result_statuses_of(history: &[ChatEntry]) -> HashMap<ToolCallId, ToolResultStatus> {
    history
        .iter()
        .filter_map(|entry| match &entry.kind {
            ChatEntryKind::ToolResult { id, status, .. } => Some((id.clone(), *status)),
            _ => None,
        })
        .collect()
}

/// Snapshots the graphics state for layout work: the epoch and the resolved
/// slot rows per entry of the named session.
///
/// The worker measures with exactly what the render pass last established;
/// where a just-attached image has not been decoded yet, the worker's rows
/// differ from the render pass's and the variant hash (which folds these
/// rows) forces the miss, so the render pass's count wins.
fn graphics_snapshot(
    state: &AppState,
    session_id: &SessionId,
) -> (u64, HashMap<ChatEntryId, Vec<u16>>) {
    let Some(cell) = state.frontend.graphics_cell() else {
        return (0, HashMap::new());
    };
    cell.update(|graphics| {
        // The render pass re-applies `[graphics]` every frame, so the
        // last-applied copy here is at most one frame stale; the epoch bump
        // from the render pass's own apply forces this snapshot to re-run.
        let applied = graphics.applied_config().clone();
        let _changed = graphics.apply_config(&applied);
        let mut rows = HashMap::new();
        let Some(session) = state.session.get(session_id) else {
            return (graphics.epoch(), rows);
        };
        // The viewport the render pass last published for this session, so
        // the worker's rows are the frame's rows.
        let viewport_height = session.viewport_height_value();
        let Some(geometry) = graphics
            .geometry(viewport_height)
            .filter(|_| applied.enabled)
        else {
            return (graphics.epoch(), rows);
        };
        for entry in session.history() {
            let images = match &entry.kind {
                ChatEntryKind::User { attachments, .. }
                | ChatEntryKind::ToolResult { attachments, .. } => attachments
                    .iter()
                    .filter(|a| a.is_image())
                    .enumerate()
                    .collect::<Vec<_>>(),
                _ => continue,
            };
            if images.is_empty() {
                continue;
            }
            let mut entry_rows = Vec::with_capacity(images.len());
            for (i, attachment) in images {
                let key = ImageKey::new(session_id, &entry.id, i);
                let dims = graphics.dimensions_of(&key, || attachment_dimensions(attachment));
                entry_rows.push(dims.map_or(0, |(w, h)| geometry.rows_for_image(w, h)));
            }
            rows.insert(entry.id.clone(), entry_rows);
        }
        (graphics.epoch(), rows)
    })
}

/// An attachment's pixel dimensions, read from its file header alone.
///
/// Layout needs a height to reserve rows, and every decoder the `image`
/// crate speaks names its dimensions in a header it can read without
/// producing a pixel. `None` when the bytes carry no readable header: the
/// verdict a decode would reach for a corrupt or non-image attachment.
fn attachment_dimensions(
    attachment: &jinn_core_types::attachment::Attachment,
) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(attachment.data()))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// The ids of every session that is loaded and actively running.
fn running_session_ids(state: &AppState) -> HashSet<SessionId> {
    state
        .session
        .iter()
        .filter(|(_, child)| {
            matches!(
                child.phase(),
                PhaseView::Streaming | PhaseView::Working | PhaseView::Cancelling
            )
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The paired tool result status for an entry, if it has one.
fn paired_status_for(
    entry: &ChatEntry,
    tool_result_statuses: &HashMap<ToolCallId, ToolResultStatus>,
) -> Option<ToolResultStatus> {
    match &entry.kind {
        ChatEntryKind::ToolCall { id, .. } => tool_result_statuses.get(id).copied(),
        ChatEntryKind::ToolResult { status, .. } => Some(*status),
        _ => None,
    }
}

/// Whether `entry` is a `ToolCall` whose arguments render through the
/// streaming path.
///
/// True for a call the phase machine still reports as streaming, and for one
/// that was abandoned mid-arguments: streamed, never finished, and forced out
/// of context. A turn that is interrupted or retried after a stall clears the
/// live streaming set but leaves the partial entry in history, and an
/// abandoned call is exactly as unfinished as a live one — collapsing it would
/// truncate arguments the user still needs to read.
///
/// The abandoned test requires `Streamed` timing: an `Instant`-timed call has
/// no finish stamp either, but it was never streaming to begin with.
fn is_streaming_tool_call(entry: &ChatEntry, streaming: &HashSet<ChatEntryId>) -> bool {
    if !matches!(&entry.kind, ChatEntryKind::ToolCall { .. }) {
        return false;
    }
    if streaming.contains(&entry.id) {
        return true;
    }
    matches!(entry.timing, EntryTiming::Streamed { .. })
        && entry.timing.finished_at().is_none()
        && !entry.is_in_context()
}

/// Whether this `spawn_subagent` call is still awaiting its result while its linked child
/// session is loaded and actively running.
fn is_task_waiting(
    entry: &ChatEntry,
    tool_result_statuses: &HashMap<ToolCallId, ToolResultStatus>,
    running_children: &HashSet<SessionId>,
) -> bool {
    let ChatEntryKind::ToolCall {
        id,
        name,
        child_session,
        ..
    } = &entry.kind
    else {
        return false;
    };
    if name != SPAWN_SUBAGENT_TOOL_NAME {
        return false;
    }
    // A paired result means the tool already finished.
    if tool_result_statuses.contains_key(id) {
        return false;
    }
    child_session
        .as_ref()
        .is_some_and(|child| running_children.contains(child))
}

// ---------------------------------------------------------------------------
// History render pipeline
// ---------------------------------------------------------------------------

/// Accumulates state across the two-pass render pipeline.
///
/// The render pipeline is:
/// 1. `build_tool_result_map` - pair tool calls with their result status
/// 2. `compute_line_ranges` - cache-aware entry line counting (pass 1)
/// 3. `compute_scroll` - blank count, max offset, clamp, scroll-to-selected
/// 4. `find_visible_indices` - determine which entries overlap the viewport
/// 5. `build_blank_lines` - push blank spacer lines above content
/// 6. `render_visible_entries` - build content + gutter lines for visible entries (pass 2)
/// 7. `paint` - render the final paragraph widgets to the frame
struct HistoryRender<'a> {
    // Inputs (set once at construction)
    history: &'a [ChatEntry],
    visual_items: Vec<VisualItem>,
    selected_idx: Option<usize>,
    state: &'a AppState,
    /// This frame's chat-log settings, read once from the configuration
    /// layer. Resolving once per frame rather than per entry keeps the
    /// three call sites below consistent with each other even if a
    /// `reload` lands mid-frame. A shared handle to the layer's memoized
    /// value, so the read copies nothing.
    config: std::sync::Arc<ChatLogConfig>,
    content_width: u16,
    theme: Theme,
    area: Rect,
    gutter_area: Rect,
    content_area: Rect,

    // Built by pipeline steps
    /// The collapse threshold `compute_visual_items` resolved, published to
    /// the session so the off-thread coverage probe can match it.
    min_collapse_count: usize,
    tool_result_statuses: HashMap<ToolCallId, ToolResultStatus>,
    /// Ids of the `ToolCall` entries streaming arguments right now.
    ///
    /// Snapshotted once per frame so layout can test membership per entry instead of
    /// scanning the whole history for each tool call.
    streaming_tool_call_ids: HashSet<ChatEntryId>,
    /// Child sessions loaded and actively running, by session id.
    ///
    /// Snapshotted for the same reason as the streaming set: the render pass
    /// tests membership per tool call, and scanning the session map inside that
    /// test would be O(entries x sessions) on every frame.
    running_children: HashSet<SessionId>,
    /// Per-visual-item wrapped line ranges: `entry_line_ranges[vi_idx] = (start, end)`.
    entry_line_ranges: Vec<(u32, u32)>,
    miss_lines: HashMap<usize, Vec<Line<'static>>>,
    /// Image slots produced by `render_miss_entry` for the entry it just
    /// rendered. `render_miss_entry` borrows `self` mutably, so it cannot
    /// take the caller's local `new_slots` map; it parks its slots here and
    /// the caller drains them into `new_slots`.
    miss_slots: HashMap<usize, Vec<ImageSlot>>,
    /// Image slots recorded this frame, keyed by visual-item index. Consumed
    /// by the paint step to draw the images over their reserved rows.
    image_slots: HashMap<usize, Vec<ImageSlot>>,
    /// This frame's graphics snapshot: the epoch and the per-entry slot rows
    /// it resolved, taken once in [`Self::prepare_graphics`]. `None` when the
    /// graphics cell is absent or the state is inactive — every entry then
    /// renders graphics-off.
    frame_graphics: Option<(u64, HashMap<ChatEntryId, Vec<u16>>)>,
    /// The `[graphics]` config read with the snapshot, for the live-apply
    /// compare and the paint pass's slot gating.
    graphics_config: std::sync::Arc<GraphicsConfig>,
    /// Shared sink the image paint appends computed rows to; the element
    /// owns the same handle and reads it after `paint` for test
    /// observation.
    painted_slots: std::rc::Rc<std::cell::RefCell<Vec<(ImageKey, i16)>>>,
    /// Whether a forced protocol degrades this frame to fallbacks (the
    /// config's `protocol` override names something the terminal lacks).
    /// Slots stay inactive; the paint pass skips them.
    forced_protocol_unavailable: bool,
    /// The live configuration layer `[graphics]` is re-read from each frame.
    config_layer: jinn_config::ConfigLayer,
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    cached_lines: HashMap<usize, Arc<Vec<Line<'static>>>>,
    total_wrapped: u32,
    scroll: ScrollState,
    visible_indices: Vec<usize>,
    content_lines: Vec<Line<'static>>,
    gutter_lines: Vec<Line<'static>>,
    lines_before_viewport: u32,
    /// Rows of blank pad `build_blank_lines` prepended to the paragraph this
    /// frame (the bottom-anchored spacer above short history). The image
    /// paint adds it to slot positions so reserved rows and glyphs agree.
    blank_pad: u32,
    /// The streaming entry's rendering, set only on a frame that actually
    /// rendered it. Read back by [`Self::stream_rendered`] so the caller can
    /// carry it into the next frame.
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    stream_rendered: Option<(u32, Arc<Vec<Line<'static>>>)>,
}

impl<'a> HistoryRender<'a> {
    fn new(
        state: &'a AppState,
        area: Rect,
        config: &jinn_config::ConfigLayer,
        painted_slots: std::rc::Rc<std::cell::RefCell<Vec<(ImageKey, i16)>>>,
    ) -> Self {
        let gutter_area = Rect {
            x: area.x,
            y: area.y,
            width: GUTTER_WIDTH,
            height: area.height,
        };
        let content_area = Rect {
            x: area.x + GUTTER_WIDTH,
            y: area.y,
            width: area.width.saturating_sub(GUTTER_WIDTH),
            height: area.height,
        };
        let streaming_tool_call_ids = state.active_session().streaming_tool_call_ids();
        let running_children = running_session_ids(state);
        Self {
            history: state.active_session().history(),
            selected_idx: state.active_session().selected_entry_index(),
            state,
            config: config.read::<ChatLogConfig>(),
            content_width: content_area.width,
            min_collapse_count: DEFAULT_MIN_COLLAPSE_COUNT,
            theme: state.frontend.theme.clone(),
            area,
            gutter_area,
            content_area,
            tool_result_statuses: HashMap::new(),
            streaming_tool_call_ids,
            running_children,
            entry_line_ranges: Vec::new(),
            miss_lines: HashMap::new(),
            miss_slots: HashMap::new(),
            image_slots: HashMap::new(),
            painted_slots,
            frame_graphics: None,
            graphics_config: std::sync::Arc::new(GraphicsConfig::default()),
            forced_protocol_unavailable: false,
            config_layer: config.clone(),
            cached_lines: HashMap::new(),
            total_wrapped: 0,
            scroll: ScrollState {
                blank_count: 0,
                max_offset: 0,
                clamped: 0,
            },
            visible_indices: Vec::new(),
            content_lines: Vec::new(),
            gutter_lines: Vec::new(),
            lines_before_viewport: 0,
            blank_pad: 0,
            visual_items: Vec::new(),
            stream_rendered: None,
        }
    }

    /// Reads `[graphics]` live, applies it to the graphics cell, and takes
    /// this frame's graphics snapshot.
    ///
    /// This is the Event-Dependent config stage: the render pass runs every
    /// frame, so the compare-and-apply here makes a `[graphics]` edit take
    /// effect at the next frame — no bus handler, no restart. The apply
    /// clears the protocol state and bumps the epoch whenever the config
    /// changed or a lifecycle edge (suspend/restore) marked the state dirty;
    /// the epoch then rides every entry's render variant, forcing a re-render.
    fn prepare_graphics(&mut self, state: &AppState) {
        self.graphics_config = self.config_layer.read::<GraphicsConfig>();
        let Some(cell) = state.frontend.graphics_cell() else {
            self.frame_graphics = None;
            self.forced_protocol_unavailable = false;
            return;
        };
        let session_id = state.active_session().session_id().clone();
        let snapshot = cell.update(|graphics| {
            graphics.evict_other_sessions(&session_id);
            let _changed = graphics.apply_config(&self.graphics_config);
            let unavailable = graphics.forced_protocol_unavailable();
            let geometry = graphics.geometry(self.area.height);
            (graphics.epoch(), geometry, unavailable)
        });
        self.forced_protocol_unavailable = snapshot.2;
        let (epoch, geometry, _) = snapshot;
        let Some(geometry) = geometry
            .filter(|_| self.graphics_config.enabled)
            .filter(|_| !self.forced_protocol_unavailable)
        else {
            self.frame_graphics = None;
            return;
        };
        // Resolve rows per entry off the session's history, from each
        // image's header: a frame never decodes for layout, so its cost
        // does not grow with the pixel size of anything in the session.
        let mut rows_by_entry: HashMap<ChatEntryId, Vec<u16>> = HashMap::new();
        for entry in state.active_session().history() {
            let image_attachments = match &entry.kind {
                ChatEntryKind::User { attachments, .. }
                | ChatEntryKind::ToolResult { attachments, .. } => attachments
                    .iter()
                    .filter(|a| a.is_image())
                    .enumerate()
                    .collect::<Vec<_>>(),
                _ => continue,
            };
            if image_attachments.is_empty() {
                continue;
            }
            let mut rows = Vec::with_capacity(image_attachments.len());
            for (i, attachment) in image_attachments {
                let key = ImageKey::new(&session_id, &entry.id, i);
                let dims = cell.update(|graphics| {
                    graphics.dimensions_of(&key, || attachment_dimensions(attachment))
                });
                rows.push(dims.map_or(0, |(w, h)| geometry.rows_for_image(w, h)));
            }
            rows_by_entry.insert(entry.id.clone(), rows);
        }
        self.frame_graphics = Some((epoch, rows_by_entry));
    }

    /// Compute visual items from flat history and store on session state.
    ///
    /// Must be called before `compute_line_ranges`. The computed list is
    /// published to the session's view state only when it differs from the
    /// stored one, so a frame over unchanged history does not copy the list
    /// back.
    fn compute_visual_items(&mut self) {
        let shown_ignored_blocks = {
            let session = self.state.active_session();
            session.shown_ignored_blocks_snapshot()
        };
        let min_collapse = self
            .config
            .min_collapse_count
            .unwrap_or(DEFAULT_MIN_COLLAPSE_COUNT);
        self.min_collapse_count = min_collapse;
        let visual_items = build_visual_items(
            self.history,
            &shown_ignored_blocks,
            PROXIMITY_COUNT,
            min_collapse,
        );
        self.state
            .active_session()
            .set_visual_items_if_changed(&visual_items);
        self.visual_items = visual_items;
    }

    // -----------------------------------------------------------------------
    // Step 1: Build tool result status map
    // -----------------------------------------------------------------------

    /// The id of the entry currently accumulating assistant content, if the
    /// session is streaming.
    ///
    /// This is the single entry whose content fingerprint changes on every
    /// streamed token. Keying the throttle on the entry id rather than a
    /// history index keeps it correct when the history shifts underneath a
    /// frame.
    fn streaming_entry_id(&self) -> Option<ChatEntryId> {
        let session = self.state.active_session();
        if !matches!(session.phase(), PhaseView::Streaming) {
            return None;
        }
        let hist_idx = session.streaming_entry_index()?;
        self.history.get(hist_idx).map(|entry| entry.id.clone())
    }

    /// The streaming entry's rendering, if this frame actually rendered it.
    ///
    /// Consumed by the caller so it can carry the lines into the next frame.
    /// `None` on a frame that reused the previous rendering instead.
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    fn stream_rendered(&mut self) -> Option<(u32, Arc<Vec<Line<'static>>>)> {
        self.stream_rendered.take()
    }

    /// Whether `entry` is a `ToolCall` still streaming arguments.
    fn is_streaming_tool_call(&self, entry: &ChatEntry) -> bool {
        is_streaming_tool_call(entry, &self.streaming_tool_call_ids)
    }

    /// Pair tool call IDs with their result status for background coloring.
    fn build_tool_result_map(&mut self) {
        self.tool_result_statuses = tool_result_statuses_of(self.history);
    }

    // -----------------------------------------------------------------------
    // Step 2: Pass 1 - compute entry line ranges
    // -----------------------------------------------------------------------

    /// Walk all entries, compute wrapped line counts (using cache where possible),
    /// and record the (start, end) wrapped-line range for each entry.
    ///
    /// On a cache hit with rendered lines, the lines are stored in `cached_lines`
    /// for reuse in Pass 2. On a miss, lines are rendered, stored in both the cache
    /// (via `insert_with_lines`) and `miss_lines`.
    ///
    /// `streaming_id` names the entry accumulating assistant content, and
    /// `throttled` carries the previous frame's rendering of it. When both are
    /// present, that entry is painted from the previous rendering instead of
    /// being re-rendered: its line range is still recorded, so scroll state,
    /// the minimap, and the scrollbar stay in step with the entries around it.
    ///
    /// Renders one entry that missed the line cache: builds the render
    /// context, produces the entry's lines and image slots, records the
    /// throttle hand-back and the cache insert, and returns the wrapped
    /// row count plus the rendered lines.
    #[expect(clippy::expect_used, reason = "infallible")]
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    fn render_miss_entry(
        &mut self,
        cache: &mut EntryLineCache,
        hist_idx: usize,
        vi_idx: usize,
        probe_content: jinn_chat_log_view_msg::ContentIdentity,
        is_expanded: bool,
    ) -> (u32, Arc<Vec<Line<'static>>>) {
        let entry = self
            .history
            .get(hist_idx)
            .expect("hist_idx from visual_items");
        let is_selected = self.selected_idx == Some(vi_idx);
        let max_lines = self
            .config
            .tool_entry_max_lines
            .unwrap_or(DEFAULT_TOOL_ENTRY_MAX_LINES);
        let paired_status = self.paired_status_for_entry(entry);
        let is_streaming = self.is_streaming_tool_call(entry);
        let is_waiting_on_subagent = self.is_task_waiting(entry);
        let graphics = self.entry_graphics(entry);
        let variant = render_variant(
            paired_status,
            is_streaming,
            is_waiting_on_subagent,
            &graphics,
        );
        let ctx = RenderContext {
            session_id: self.state.active_session().session_id().clone(),
            content_width: self.content_width,
            is_selected,
            is_expanded,
            tool_entry_max_lines: max_lines,
            theme: self.theme.clone(),
            paired_status,
            is_streaming,
            is_waiting_on_subagent,
            graphics,
        };
        let mut slots = Vec::new();
        let lines = entry_to_lines_with_slots(entry, &ctx, &mut slots);
        // Convert to wrapped offsets here too: this pass renders entries
        // the paint pass never revisits (outside `visible_indices`), and
        // paint slices by these indices — an unwrapped index paints the
        // image mid-entry when the body wraps.
        wrapped_slot_offsets(&lines, &mut slots, self.content_width);
        if !slots.is_empty() {
            self.miss_slots.insert(vi_idx, slots);
        }
        let wrapped_count: u32 = if self.content_width == 0 {
            lines.len() as u32
        } else {
            Paragraph::new(lines.clone())
                .wrap(Wrap { trim: false })
                .line_count(self.content_width) as u32
        };

        cache.insert_with_lines(
            entry,
            probe_content,
            is_expanded,
            variant,
            self.content_width,
            wrapped_count,
            Arc::new(lines.clone()),
        );

        (wrapped_count, Arc::new(lines))
    }

    #[expect(clippy::expect_used, reason = "infallible")]
    #[expect(
        clippy::rc_buffer,
        reason = "Arc keeps cloning a rendered entry's line buffer O(1) where a plain Vec would deep-copy every line on each cache hit"
    )]
    fn compute_line_ranges(
        &mut self,
        cache: &mut EntryLineCache,
        streaming_id: Option<&ChatEntryId>,
        throttled: Option<&(u32, Arc<Vec<Line<'static>>>)>,
    ) {
        let mut wrapped_cursor: u32 = 0;
        self.miss_slots = HashMap::new();

        for vi_idx in 0..self.visual_items.len() {
            match self.visual_items.get(vi_idx) {
                Some(VisualItem::Entry(hist_idx)) => {
                    let entry = self
                        .history
                        .get(*hist_idx)
                        .expect("hist_idx from visual_items");
                    let entry_id = entry.id.clone();
                    let is_expanded = self.state.active_session().is_entry_expanded(&entry_id);

                    // Paint the streaming entry from the previous frame rather
                    // than re-rendering it. Checked before the cache probe
                    // because the probe would miss anyway: the content really
                    // did change, which is the whole reason for throttling.
                    if let (Some(throttle_id), Some((wrapped_count, lines))) =
                        (streaming_id, throttled)
                        && entry_id == *throttle_id
                    {
                        let start = wrapped_cursor;
                        let end = wrapped_cursor + wrapped_count;
                        self.entry_line_ranges.push((start, end));
                        wrapped_cursor = end;
                        self.cached_lines.insert(vi_idx, Arc::clone(lines));
                        continue;
                    }

                    // Variant hash covers status-derived look inputs; a
                    // changed variant forces a re-render even when the
                    // entry's content fingerprint is unchanged.
                    let variant = self.variant_of(entry);
                    let probe = cache.probe(entry, is_expanded, variant, self.content_width);
                    let (probe_content, probe_hit) = (probe.content, probe.hit);
                    if let Some(hit) = probe_hit {
                        let start = wrapped_cursor;
                        let end = wrapped_cursor + hit.wrapped_count;
                        self.entry_line_ranges.push((start, end));
                        wrapped_cursor = end;
                        if let Some(lines) = hit.lines {
                            self.cached_lines.insert(vi_idx, lines);
                        }
                    } else {
                        // Handed back to the caller so the next frame has
                        // something to reuse if this one is throttled.
                        let (wrapped_count, lines) = self.render_miss_entry(
                            cache,
                            *hist_idx,
                            vi_idx,
                            probe_content,
                            is_expanded,
                        );
                        if streaming_id.is_some_and(|id| *id == entry_id) {
                            self.stream_rendered = Some((wrapped_count, Arc::clone(&lines)));
                        }

                        let start = wrapped_cursor;
                        let end = wrapped_cursor + wrapped_count;
                        self.entry_line_ranges.push((start, end));
                        wrapped_cursor = end;

                        self.miss_lines.insert(vi_idx, Arc::unwrap_or_clone(lines));
                    }
                }
                Some(VisualItem::CollapsedIgnoredBlock { .. }) => {
                    // Collapsed block is exactly 1 line.
                    let start = wrapped_cursor;
                    let end = wrapped_cursor + 1;
                    self.entry_line_ranges.push((start, end));
                    wrapped_cursor = end;
                }
                None => {}
            }
        }

        self.total_wrapped = wrapped_cursor;
        cache.evict_if_needed();
    }

    /// The render-variant key this entry is probed under, from this frame's
    /// graphics snapshot.
    fn variant_of(&self, entry: &ChatEntry) -> u64 {
        render_variant(
            self.paired_status_for_entry(entry),
            self.is_streaming_tool_call(entry),
            self.is_task_waiting(entry),
            &self.entry_graphics(entry),
        )
    }

    /// Look up the paired tool result status for an entry (if applicable).
    fn paired_status_for_entry(&self, entry: &ChatEntry) -> Option<ToolResultStatus> {
        paired_status_for(entry, &self.tool_result_statuses)
    }

    /// The graphics inputs for one entry, from this frame's snapshot.
    /// Inactive on every entry when graphics are off, undetected, or the
    /// terminal carries no images.
    fn entry_graphics(&self, entry: &ChatEntry) -> EntryGraphics {
        self.frame_graphics
            .as_ref()
            .map_or_else(EntryGraphics::default, |(epoch, rows)| EntryGraphics {
                epoch: *epoch,
                rows: rows.get(&entry.id).cloned().unwrap_or_default(),
            })
    }

    /// Whether this entry is a `spawn_subagent` tool call still awaiting its result
    /// while its linked child session is loaded in memory and actively
    /// running (sending or streaming).
    ///
    /// Drives the "Waiting for subagent session to complete" render line.
    fn is_task_waiting(&self, entry: &ChatEntry) -> bool {
        is_task_waiting(entry, &self.tool_result_statuses, &self.running_children)
    }

    // -----------------------------------------------------------------------
    // Step 3: Scroll math (delegates to the chat-log-view slice)
    // -----------------------------------------------------------------------

    fn compute_scroll(&mut self) {
        self.scroll = compute_scroll(
            self.area.height,
            self.total_wrapped,
            self.selected_idx,
            &self.entry_line_ranges,
            self.state.active_session().scroll_offset(),
        );
    }

    // -----------------------------------------------------------------------
    // Step 4: Find visible entries (delegates to the chat-log-view slice)
    // -----------------------------------------------------------------------

    fn find_visible_indices(&mut self) {
        self.visible_indices = find_visible_indices(
            &self.entry_line_ranges,
            self.scroll.blank_count,
            self.scroll.clamped,
            self.area.height,
        );
    }

    // -----------------------------------------------------------------------
    // Step 5: Blank lines above content
    // -----------------------------------------------------------------------

    /// Push blank spacer lines above the content when history is shorter than viewport.
    fn build_blank_lines(&mut self) {
        let blank_count = self.scroll.blank_count;
        let viewport_top = self.scroll.clamped;

        self.blank_pad = if blank_count > 0 && viewport_top < blank_count as u32 {
            for _ in 0..blank_count {
                self.content_lines.push(Line::from(""));
            }
            self.gutter_lines.extend(build_blank_gutter_lines(
                blank_count,
                &self.theme,
                GUTTER_STR,
            ));
            self.lines_before_viewport = viewport_top;
            blank_count as u32
        } else {
            0
        };
    }

    // -----------------------------------------------------------------------
    // Step 6: Pass 2 - render visible entries
    // -----------------------------------------------------------------------

    /// Store freshly painted lines for an entry and mark them as recently used.
    ///
    /// The wrapped count is read back from the range Pass 1 computed, so the
    /// cache never disagrees with the layout that was just used to paint.
    fn cache_lines(
        &self,
        cache: &mut EntryLineCache,
        entry: &ChatEntry,
        vi_idx: usize,
        is_expanded: bool,
        variant: u64,
        lines: Vec<Line<'static>>,
    ) {
        let wrapped_count = self
            .entry_line_ranges
            .get(vi_idx)
            .map_or(0, |(start, end)| end - start);
        let content = cache
            .probe(entry, is_expanded, variant, self.content_width)
            .content;
        cache.insert_with_lines(
            entry,
            content,
            is_expanded,
            variant,
            self.content_width,
            wrapped_count,
            Arc::new(lines),
        );
        cache.touch(&entry.id);
    }

    /// Content lines for one visible entry: the cached lines when this
    /// frame's layout pass rendered it, the miss lines otherwise, and a
    /// fresh render when neither exists. Each source also feeds the cache
    /// so a scroll away and back stays cheap.
    fn entry_content_lines(
        &mut self,
        cache: &mut EntryLineCache,
        entry: &ChatEntry,
        vi_idx: usize,
        is_expanded: bool,
        variant: u64,
        max_lines: u16,
        new_slots: &mut HashMap<usize, Vec<ImageSlot>>,
    ) -> Vec<Line<'static>> {
        if let Some(lines) = self.cached_lines.remove(&vi_idx) {
            // Painted from the cache, so this entry counts as used. Its
            // slots come from the frame's graphics rows: the lines already
            // reserve them, so no re-render is needed to draw the image.
            cache.touch(&entry.id);
            new_slots.extend(self.tail_slots(vi_idx, entry, lines.len() as u32));
            Arc::unwrap_or_clone(lines)
        } else if let Some(lines) = self.miss_lines.remove(&vi_idx) {
            // Freshly rendered during layout this frame; store it so a
            // scroll away and back can reuse it.
            self.cache_lines(cache, entry, vi_idx, is_expanded, variant, lines.clone());
            new_slots.extend(self.tail_slots(vi_idx, entry, lines.len() as u32));
            lines
        } else {
            // Nothing available: render, then cache for the next frame.
            let paired_status = self.paired_status_for_entry(entry);
            let is_streaming = self.is_streaming_tool_call(entry);
            let is_waiting_on_subagent = self.is_task_waiting(entry);
            let ctx = RenderContext {
                session_id: self.state.active_session().session_id().clone(),
                content_width: self.content_width,
                is_selected: self.selected_idx == Some(vi_idx),
                is_expanded,
                tool_entry_max_lines: max_lines,
                theme: self.theme.clone(),
                paired_status,
                is_streaming,
                is_waiting_on_subagent,
                graphics: self.entry_graphics(entry),
            };
            let mut slots = Vec::new();
            let lines = entry_to_lines_with_slots(entry, &ctx, &mut slots);
            wrapped_slot_offsets(&lines, &mut slots, self.content_width);
            if !slots.is_empty() {
                new_slots.insert(vi_idx, slots);
            }
            self.cache_lines(cache, entry, vi_idx, is_expanded, variant, lines.clone());
            lines
        }
    }

    /// Content and gutter lines for one visible entry row, appended to this
    /// frame's line buffers. `render_inputs` is the per-entry render key
    /// copied out before the `&mut self` calls (the id, its pin and
    /// context-inclusion flags, and the variant probe hash).
    #[expect(clippy::expect_used, reason = "infallible")]
    fn render_visible_entry(
        &mut self,
        cache: &mut EntryLineCache,
        hist_idx: usize,
        vi_idx: usize,
        inputs: &EntryRenderInputs,
        entry_start: u32,
        entry_end: u32,
        abs_entry_start: u32,
        viewport_top: u32,
        chat_log_active: bool,
        cursor_color: ratatui::style::Color,
        new_slots: &mut HashMap<usize, Vec<ImageSlot>>,
    ) {
        let entry = self
            .history
            .get(hist_idx)
            .expect("hist_idx from visual_items");
        let entry_content_lines = self.entry_content_lines(
            cache,
            entry,
            vi_idx,
            inputs.is_expanded,
            inputs.variant,
            inputs.max_lines,
            new_slots,
        );

        // Build gutter lines for this entry.
        let gutter_ctx = GutterStyle {
            is_pinned: inputs.is_pinned,
            is_selected: inputs.is_selected,
            chat_log_active,
            content_width: self.content_width,
            // Pass 1 already measured how many rows this entry
            // wraps to at this width.
            wrapped_count: entry_end - entry_start,
            theme: &self.theme,
            cursor_color,
            is_included_in_context: inputs.is_included_in_context,
            gutter_context_color: self.theme.gutter_context_included,
        };
        let entry_gutter_lines = build_entry_gutter_lines(&entry_content_lines, &gutter_ctx);

        // Track lines above viewport for scroll calculation.
        // The clamped difference is how many rows of this entry
        // sit above the viewport; a negative raw value means the
        // entry straddles the top, which contributes nothing.
        // `saturating_sub` is exact here, never a clamp artifact.
        if abs_entry_start < viewport_top {
            self.lines_before_viewport += viewport_top.saturating_sub(abs_entry_start);
        }

        self.content_lines.extend(entry_content_lines);
        self.gutter_lines.extend(entry_gutter_lines);
    }

    /// Build content and gutter lines for all visible entries, and collect
    /// the image slots among them.
    ///
    /// This walk is the only place slots are collected, and it visits only
    /// the entries on screen — so the paint pass below works on the images a
    /// frame can actually draw, never on every image in the session. A slot
    /// for an entry scrolled off is dropped with this frame's set.
    #[expect(clippy::expect_used, reason = "infallible")]
    fn render_visible_entries(&mut self, cache: &mut EntryLineCache) {
        let viewport_top = self.scroll.clamped;
        let chat_log_active =
            matches!(self.state.frontend.scope(), jinn_slices::FocusScope::Normal);
        let cursor_color = self.theme.focus_accent;
        // Slots accumulate here so the loop can borrow self immutably; they
        // replace self.image_slots after the walk.
        let mut new_slots: HashMap<usize, Vec<ImageSlot>> = HashMap::new();

        for vi_idx in 0..self.visible_indices.len() {
            let vi_idx = self
                .visible_indices
                .get(vi_idx)
                .copied()
                .expect("index from len");
            let (entry_start, entry_end) = self
                .entry_line_ranges
                .get(vi_idx)
                .copied()
                .expect("vi_idx from visible_indices");
            let abs_entry_start = entry_start + self.scroll.blank_count as u32;

            match self.visual_items.get(vi_idx) {
                Some(VisualItem::Entry(hist_idx)) => {
                    let entry = self
                        .history
                        .get(*hist_idx)
                        .expect("hist_idx from visual_items");
                    // The per-entry render key, copied out before the
                    // &mut self helper calls (the helper re-resolves the
                    // entry from hist_idx internally).
                    let inputs = EntryRenderInputs {
                        is_selected: self.selected_idx == Some(vi_idx),
                        is_expanded: self.state.active_session().is_entry_expanded(&entry.id),
                        max_lines: self
                            .config
                            .tool_entry_max_lines
                            .unwrap_or(DEFAULT_TOOL_ENTRY_MAX_LINES),
                        variant: render_variant(
                            self.paired_status_for_entry(entry),
                            self.is_streaming_tool_call(entry),
                            self.is_task_waiting(entry),
                            &self.entry_graphics(entry),
                        ),
                        is_pinned: entry.pin_position.is_some(),
                        is_included_in_context: entry.is_in_context(),
                    };
                    let hist_idx = *hist_idx;
                    self.render_visible_entry(
                        cache,
                        hist_idx,
                        vi_idx,
                        &inputs,
                        entry_start,
                        entry_end,
                        abs_entry_start,
                        viewport_top,
                        chat_log_active,
                        cursor_color,
                        &mut new_slots,
                    );
                }
                Some(VisualItem::CollapsedIgnoredBlock { count, .. }) => {
                    let is_selected = self.selected_idx == Some(vi_idx);

                    // Content: gray summary line.
                    let text = format!("{count} hidden entries (press h to show)");
                    let style = Style::default().fg(self.theme.border_unfocused);
                    let line = Line::from(Span::styled(text, style));
                    self.content_lines.push(line);

                    // Gutter: gray indicator with optional cursor.
                    let gutter_line = build_collapsed_block_gutter_line(
                        is_selected,
                        chat_log_active,
                        &self.theme,
                        cursor_color,
                    );
                    self.gutter_lines.push(gutter_line);

                    // Track lines above viewport.
                    if abs_entry_start < viewport_top {
                        self.lines_before_viewport += viewport_top.saturating_sub(abs_entry_start);
                    }
                }
                None => {}
            }
        }

        // An entry whose text has scrolled past the viewport top can leave
        // its image slot straddling it: the entry is not visible, but part
        // of the slot still is, and the paint slices what shows. A slot is
        // at most the row cap tall, so the walk back from the first visible
        // entry stops once more rows than that lie above the viewport.
        for vi_idx in self.first_straddling_index()..self.visible_first() {
            new_slots.extend(self.tail_slots_of(vi_idx));
        }

        self.image_slots = new_slots;
    }

    /// The lowest visual index that could still hold a slot reaching the
    /// viewport: walking up from the first visible entry, entries are
    /// skipped until the rows above the viewport exceed the tallest slot.
    ///
    /// Counted in rows rather than entries, because an entry is as tall as
    /// its content: one long tool result above the viewport spans more rows
    /// than any image, and three empty ones span fewer than the smallest.
    fn first_straddling_index(&self) -> usize {
        let max_rows = self.max_slot_rows();
        let mut vi_idx = self.visible_first();
        let mut rows_above = 0u32;
        while vi_idx > 0 && rows_above <= max_rows {
            vi_idx -= 1;
            rows_above = rows_above.saturating_add(self.wrapped_count_of(vi_idx).unwrap_or(0));
        }
        vi_idx
    }

    /// The most rows any slot can reserve this frame, across every entry the
    /// graphics rows name.
    fn max_slot_rows(&self) -> u32 {
        self.frame_graphics.as_ref().map_or(0, |(_, rows)| {
            rows.values()
                .flat_map(|entry_rows| entry_rows.iter())
                .copied()
                .max()
                .map_or(0, u32::from)
        })
    }

    /// The first visible entry's visual index, or the end of the list when
    /// nothing is visible.
    fn visible_first(&self) -> usize {
        self.visible_indices
            .first()
            .copied()
            .unwrap_or(self.visual_items.len())
    }

    /// One not-visible entry's slots, when its reserved rows intersect the
    /// viewport. Built from the frame's graphics rows and the wrapped count
    /// the line pass recorded, so a cached entry is not re-rendered for it.
    fn tail_slots_of(&self, vi_idx: usize) -> Option<(usize, Vec<ImageSlot>)> {
        let VisualItem::Entry(hist_idx) = self.visual_items.get(vi_idx)? else {
            return None;
        };
        let entry = self.history.get(*hist_idx)?;
        let (_, end) = self.entry_line_ranges.get(vi_idx).copied()?;
        let wrapped_count = self.wrapped_count_of(vi_idx)?;
        let slots = self.tail_slots(vi_idx, entry, wrapped_count)?.1;
        let touches_viewport = slots.iter().any(|slot| {
            let slot_top = i64::from(self.blank_pad)
                + i64::from(end - wrapped_count)
                + i64::from(slot.line_index)
                - i64::from(self.scroll.clamped);
            let slot_bottom = slot_top + i64::from(slot.rows);
            // Inclusive at both edges: a slot ending exactly on the viewport
            // top, or beginning exactly on its bottom, still reaches the
            // paint pass — the widget slices what is off-screen, and leaving
            // it out would abandon whatever it drew there last frame.
            slot_top <= i64::from(self.area.height) && slot_bottom >= 0
        });
        (touches_viewport && !slots.is_empty()).then_some((vi_idx, slots))
    }

    /// An entry's wrapped line count, as the line pass recorded it.
    fn wrapped_count_of(&self, vi_idx: usize) -> Option<u32> {
        self.entry_line_ranges
            .get(vi_idx)
            .map(|(start, end)| end.saturating_sub(*start))
    }

    /// Draws each recorded image slot over its reserved terminal rows.
    ///
    /// Slot geometry: a slot's line index is known absolutely within the
    /// entry's rendered lines and the entry's start row is known absolutely
    /// within the session, so the terminal position falls out of the same
    /// line math the paragraph used. The sliced-image widget handles partial
    /// visibility (skip-top/drop-bottom) itself, so a half-scrolled image
    /// renders its visible slice without re-transmitting.
    fn paint_image_slots(&mut self, frame: &mut Frame<'_>) {
        let Some(cell) = self.state.frontend.graphics_cell() else {
            return;
        };
        // Finished decodes are stored before any slot asks, so an image that
        // landed since the last frame is drawn on this one. `false` means the
        // decode thread is gone: nothing will ever be decoded again, and the
        // slots stay on their text placeholders.
        let worker_alive = cell.update(|graphics| {
            graphics.begin_frame();
            graphics.collect_decodes()
        });

        // One box for every slot this frame. An image kept for another box
        // is not drawn: it was fitted to a size this frame no longer has.
        let pixel_box = cell
            .read()
            .pixel_box(self.content_area.width, self.area.height);

        // Taken out so `self` is free while the cell is updated.
        let slots = std::mem::take(&mut self.image_slots);
        let mut to_draw = Vec::new();
        for (vi_idx, entry_slots) in slots {
            let Some(&(start, _)) = self.entry_line_ranges.get(vi_idx) else {
                continue;
            };
            for slot in entry_slots {
                // The slot's first row within the viewport: its absolute row
                // (blank pad + entry start + line index) less the
                // scrolled-off top. Negative when the slot straddles the
                // viewport top; the sliced widget skips that many of the
                // image's own rows, so the sign must survive the i16
                // boundary (`unwrap_or(0)` would pin a half-scrolled image
                // to the viewport top).
                let slot_top =
                    i64::from(self.blank_pad) + i64::from(start) + i64::from(slot.line_index)
                        - i64::from(self.scroll.clamped);
                let position = i16::try_from(slot_top).unwrap_or(i16::MIN);
                self.painted_slots
                    .borrow_mut()
                    .push((slot.key.clone(), position));
                to_draw.push((slot, position));
            }
        }

        // Ask for each slot's image and keep the ones that are ready. The
        // rest are recorded as wanted and painted blank until they land.
        let mut ready = Vec::new();
        if let Some(pixel_box) = pixel_box.filter(|_| worker_alive) {
            for (slot, position) in to_draw {
                let kept = cell.update(|graphics| graphics.request_decode(&slot.key, pixel_box));
                if let Some(kept) = kept {
                    ready.push((slot, position, kept));
                }
            }
            self.dispatch_decodes(&cell);
        }
        // The asks are done: what this frame asked for is the screen. Past
        // this point an image it stopped showing can be evicted. Runs even
        // when nothing could be asked for, so a frame that draws no images
        // unpins them all.
        cell.update(jinn_chat_log_view_msg::GraphicsState::end_frame);

        // Draw what is ready. A slot whose bytes would not decode has no
        // kept image and never reaches this loop: its reserved rows keep the
        // text placeholder the line pass drew.
        for (slot, position, kept) in ready {
            let holder = cell
                .update(|graphics| graphics.protocol_for(&slot.key, slot.rows, &kept.image))
                .filter(|_| !self.forced_protocol_unavailable);
            let Some(holder) = holder else {
                continue;
            };
            frame.render_widget(
                ratatui_image::sliced::SlicedImage::new(
                    &holder.protocol,
                    ratatui_image::sliced::SignedPosition::from((0, position)),
                ),
                self.content_area,
            );
        }
    }

    /// Hands the frame's recorded asks to the decode thread, looking each
    /// image's stored bytes up by the entry and index its key names.
    fn dispatch_decodes(
        &self,
        cell: &jinn_slices::TypedCell<jinn_chat_log_view_msg::GraphicsState>,
    ) {
        cell.update(|graphics| {
            graphics.dispatch_decodes(|key| {
                self.history
                    .iter()
                    .find(|entry| entry.id == key.entry)
                    .and_then(|entry| match &entry.kind {
                        ChatEntryKind::User { attachments, .. }
                        | ChatEntryKind::ToolResult { attachments, .. } => {
                            attachments.get(key.attachment_index)
                        }
                        _ => None,
                    })
                    .filter(|attachment| attachment.is_image())
                    .map(|attachment| attachment.image_bytes().clone())
            });
        });
    }

    /// Rebuilds a visible entry's slot records from the frame's graphics
    /// rows and the entry's wrapped count, for an entry whose lines were
    /// reused rather than rendered this frame.
    ///
    /// Slot rows always land at the tail of an entry's rendered lines (the
    /// user block's images follow the message text; the tool result's slots
    /// follow its content), and each slot line wraps to exactly one row, so
    /// the first slot's wrapped offset is `wrapped_count − rows_total` and
    /// each later slot follows the previous by its own rows. No re-render,
    /// no second count pass.
    fn tail_slots(
        &self,
        vi_idx: usize,
        entry: &ChatEntry,
        wrapped_count: u32,
    ) -> Option<(usize, Vec<ImageSlot>)> {
        let (_, rows) = self.frame_graphics.as_ref()?;
        let entry_rows = rows.get(&entry.id)?;
        let rows_total = u32::from(entry_rows.iter().copied().sum::<u16>());
        if rows_total == 0 || rows_total > wrapped_count {
            return None;
        }
        let session_id = self.state.active_session().session_id().clone();
        let entry_id = &entry.id;
        let mut slots = Vec::with_capacity(entry_rows.len());
        let mut cursor = wrapped_count - rows_total;
        for (i, &row_count) in entry_rows.iter().enumerate() {
            if row_count == 0 {
                continue;
            }
            // entry_rows is in image-attachment order, so the enumerate
            // position is the image index the ImageKey counts.
            slots.push(ImageSlot {
                key: ImageKey::new(&session_id, entry_id, i),
                line_index: cursor,
                rows: row_count,
            });
            cursor += u32::from(row_count);
        }
        (!slots.is_empty()).then_some((vi_idx, slots))
    }

    // -----------------------------------------------------------------------
    // Step 7: Paint
    // -----------------------------------------------------------------------

    /// Render the final gutter and content paragraph widgets to the frame,
    /// then draw every visible image slot over its reserved rows.
    fn paint(mut self, frame: &mut Frame<'_>) {
        // ratatui's `Paragraph::scroll` takes u16, so the u32 line math is
        // narrowed at this boundary. A session long enough to overflow u16 rows
        // cannot be scrolled to in one frame anyway.
        let paragraph_scroll = u16::try_from(self.lines_before_viewport).unwrap_or(u16::MAX);

        // Render gutter column.
        let gutter_widget = Paragraph::new(self.gutter_lines.as_slice())
            .block(Block::default().borders(Borders::NONE))
            .scroll((paragraph_scroll, 0));
        frame.render_widget(gutter_widget, self.gutter_area);

        // Render content column. Borrowed so image slots can read the
        // ranges after the render.
        let chat_widget = Paragraph::new(self.content_lines.as_slice())
            .block(Block::default().borders(Borders::NONE))
            .wrap(Wrap { trim: false })
            .scroll((paragraph_scroll, 0));
        frame.render_widget(chat_widget, self.content_area);

        // Draw images over their reserved rows. Runs after the paragraph
        // render so the image's glyphs win over any placeholder content.
        if !self.image_slots.is_empty() && self.graphics_config.enabled {
            self.paint_image_slots(frame);
        }

        // Render scroll indicator (delegates to the chat-log-view slice).
        // The indicator is a u16 widget; clamping both values preserves the
        // `clamped >= max_offset` "at the bottom" check it relies on.
        render_scroll_indicator(
            frame,
            self.area,
            u16::try_from(self.scroll.clamped).unwrap_or(u16::MAX),
            u16::try_from(self.scroll.max_offset).unwrap_or(u16::MAX),
            &self.theme,
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, reason = "test code")]

    use jinn_core_types::EntryTiming;
    use jinn_core_types::context_override::ContextOverride;

    use super::{ChatEntry, is_streaming_tool_call};
    use std::collections::HashSet;

    /// An abandoned partial tool call: streamed, never finished, out of context.
    fn abandoned_partial() -> ChatEntry {
        let mut entry = ChatEntry::tool_call("call-1", "edit", "{\"file_path\":\"src/a.ts\"");
        entry.timing = EntryTiming::streamed(jiff::Timestamp::now());
        entry.context_override = ContextOverride::ForcedExclude;
        entry
    }

    #[rstest::rstest]
    #[test]
    fn abandoned_partial_tool_call_renders_through_the_streaming_path() {
        // Given a tool call that was interrupted mid-arguments and then excluded.
        let entry = abandoned_partial();

        // When testing whether its arguments render streaming.
        let streaming = is_streaming_tool_call(&entry, &HashSet::new());

        // Then it streams, so the arguments are not collapsed.
        assert!(streaming);
    }

    #[rstest::rstest]
    #[test]
    fn finalized_tool_call_renders_collapsed() {
        // Given a tool call that ran to completion.
        let mut entry = abandoned_partial();
        entry.timing.finish();
        entry.context_override = ContextOverride::Default;

        // When testing whether its arguments render streaming.
        let streaming = is_streaming_tool_call(&entry, &HashSet::new());

        // Then it does not stream, so it collapses.
        assert!(!streaming);
    }

    #[rstest::rstest]
    #[test]
    fn live_partial_tool_call_renders_through_the_streaming_path() {
        // Given a tool call the phase machine still reports as streaming.
        let mut entry = abandoned_partial();
        entry.context_override = ContextOverride::Default;
        let streaming = HashSet::from([entry.id.clone()]);

        // When testing whether its arguments render streaming.
        let is_streaming = is_streaming_tool_call(&entry, &streaming);

        // Then it streams on the strength of the live set alone.
        assert!(is_streaming);
    }

    #[rstest::rstest]
    #[test]
    fn pinned_abandoned_partial_tool_call_renders_collapsed() {
        // Given an interrupted tool call that was pinned back into context.
        let mut entry = abandoned_partial();
        entry.context_override = ContextOverride::ForcedInclude;

        // When testing whether its arguments render streaming.
        let streaming = is_streaming_tool_call(&entry, &HashSet::new());

        // Then it does not stream, because a pinned entry is not abandoned.
        assert!(!streaming);
    }

    #[rstest::rstest]
    #[test]
    fn instant_timed_excluded_tool_call_renders_collapsed() {
        // Given an excluded tool call that never went through a streaming lifecycle.
        let mut entry = ChatEntry::tool_call("call-1", "edit", "{}");
        entry.context_override = ContextOverride::ForcedExclude;

        // When testing whether its arguments render streaming.
        let streaming = is_streaming_tool_call(&entry, &HashSet::new());

        // Then it does not stream: it has no finish stamp but never streamed either.
        assert!(!streaming);
    }

    #[rstest::rstest]
    #[test]
    fn abandoned_partial_user_entry_renders_collapsed() {
        // Given an excluded user message carrying streamed timing.
        let mut entry = ChatEntry::user("hello");
        entry.timing = EntryTiming::streamed(jiff::Timestamp::now());
        entry.context_override = ContextOverride::ForcedExclude;

        // When testing whether it renders streaming.
        let streaming = is_streaming_tool_call(&entry, &HashSet::new());

        // Then the streaming path is tool-call-only, so this message does not take it.
        assert!(!streaming);
    }
}
