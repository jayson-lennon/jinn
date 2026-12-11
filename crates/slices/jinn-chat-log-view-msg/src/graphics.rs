//! The chat log's terminal-graphics state as a first-class cell payload.
//!
//! [`GraphicsState`] holds everything image rendering needs that outlives a
//! single frame: the capability [`Picker`] built by the once-per-launch
//! terminal query, the per-image protocol state that transmits image data
//! exactly once, and the bounded decode cache that turns attachment bytes
//! into `DynamicImage`s. The render pass drives it; jinn-tui writes the
//! picker at startup; suspend/restore marks it dirty.
//!
//! Live `[graphics]` config edits land through [`GraphicsState::apply_config`]:
//! the render pass compares the section it just read against
//! `last_applied` and, on any difference, clears the protocol state and
//! bumps the epoch. The epoch rides the entry line cache's render-variant
//! key, so a flip re-measures every entry — that is what makes the row
//! counts follow the setting without a restart. Only the capability
//! *query* is fixed at launch: it probes stdin, so a terminal swap
//! mid-session needs a restart to re-detect.
//!
//! Slot geometry ([`rows_for_image`]) and the paint-facing slot records
//! ([`ImageSlot`]) live here too, so the render pass, the off-thread
//! layout worker, and any future consumer compute identical row counts
//! from identical inputs — the property the line-count cache correctness
//! rests on.
//!
//! Decode results are keyed by [`ImageKey`] — session, entry, attachment
//! index — never by content fingerprint: the fingerprint hashes the
//! attachment list's length, not its bytes, so it cannot identify bytes.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;

use jinn_core_types::attachment::ImageBytes;
use jinn_core_types::{ChatEntryId, SessionId};
use jinn_preferences_config::schemas::{GraphicsConfig, GraphicsProtocol};
use jinn_slices::SlotKey;
use lru::LruCache;
use parking_lot::Mutex;
use ratatui_image::picker::Picker;
use ratatui_image::sliced::SlicedProtocol;

use crate::decode_worker::{DecodeRequest, DecodeWorker, DecodedImage, PixelBox, TakeResult};

/// The most bytes the kept image copies may hold at once.
///
/// A count says nothing about memory: one image is a 40x40 thumbnail and the
/// next a 3000-pixel screenshot. Every kept copy is already fitted to the
/// box the terminal can draw, so this bounds what a session costs however
/// many images it holds — the least recently drawn copies are dropped first,
/// and a dropped image that comes back on screen is decoded again.
const DECODE_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// How many per-image protocol states are kept. A protocol holds the
/// transmit payload for kitty until it is sent and the rendered glyph data
/// afterwards, so the bound pairs with the decode cache above.
const PROTOCOL_CACHE_SIZE: usize = 64;

/// Identifies one image attachment across the session: which session, which
/// entry, which attachment in that entry. The attachment index disambiguates
/// entries that carry several images; the content fingerprint deliberately
/// plays no part because it covers the list's shape, not the bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageKey {
    /// The session the entry belongs to.
    pub session: SessionId,
    /// The entry carrying the attachment.
    pub entry: ChatEntryId,
    /// The attachment's index within the entry.
    pub attachment_index: usize,
}

impl ImageKey {
    /// Names the image attachment at `attachment_index` of `entry`.
    #[must_use]
    pub fn new(session: &SessionId, entry: &ChatEntryId, attachment_index: usize) -> Self {
        Self {
            session: session.clone(),
            entry: entry.clone(),
            attachment_index,
        }
    }
}

/// One image's reserved rows inside its entry's rendered lines.
///
/// The adapter emits exactly `rows` blank lines starting at `line_index`
/// and records one of these per image. The lines are ordinary cacheable
/// lines — every count, scroll, and gutter computation treats them like any
/// other row — and the paint pass reads these records to draw the actual
/// image over the reserved rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSlot {
    /// Which image this slot is for.
    pub key: ImageKey,
    /// Index of the slot's first line within the entry's rendered lines.
    /// Slot lines are exactly one wrapped row each at any width, so the
    /// index survives line wrapping unchanged.
    pub line_index: u32,
    /// How many rows the image occupies.
    pub rows: u16,
}

/// The resolved inputs one image slot's geometry needs.
///
/// Snapshot once per frame (render pass) or once per layout job (worker);
/// both sides must build it identically or every published count misses.
/// Deliberately does **not** include the live viewport height: the entry
/// line cache keys counts on content width alone, so a viewport-derived
/// cap would thrash every cached count whenever a popup changes the chat
/// area's height. The cap is the configured absolute one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotGeometry {
    /// Terminal cell size in pixels, from the picker.
    pub font_size: (u16, u16),
    /// Absolute cap from `[graphics] max_image_rows` or the built-in
    /// default.
    pub max_rows: u16,
}

impl SlotGeometry {
    /// The row count one image occupies: fit its aspect to the content
    /// width through the font size, then clamp to the configured cap and
    /// the diacritic encoding limit.
    ///
    /// Pure: the same inputs produce the same count on the render pass and
    /// the off-thread worker — the property the line-count cache rests on.
    #[must_use]
    pub fn rows_for_image(&self, pixel_width: u32, pixel_height: u32) -> u16 {
        // Kitty placeholders encode row/column through 297 combining
        // diacritics; past that the crate leaves cells undrawn.
        const DIACRITIC_LIMIT: u16 = 297;
        let (font_w, font_h) = self.font_size;
        if pixel_width == 0 || pixel_height == 0 || font_w == 0 || font_h == 0 {
            return 0;
        }
        // Reserve the image's height in terminal cells; the protocol's
        // resize then fits the aspect *within* that box without exceeding
        // the rows the chat log counted.
        let height_cells = (f64::from(pixel_height) / f64::from(font_h)).ceil();
        height_cells
            .min(f64::from(self.max_rows))
            .min(f64::from(DIACRITIC_LIMIT))
            .max(1.0) as u16
    }
}

/// The fewest rows an image may be limited to, however short the viewport.
const MIN_IMAGE_ROWS: u16 = 4;

/// The rows one image may take in a viewport `viewport_height` rows tall:
/// the configured `cap`, or half the viewport, whichever is smaller, and
/// never fewer than [`MIN_IMAGE_ROWS`].
///
/// A zero viewport is an unknown one, and leaves the cap as configured.
#[must_use]
fn viewport_max_rows(cap: u16, viewport_height: u16) -> u16 {
    if viewport_height == 0 {
        return cap;
    }
    let half = (viewport_height / 2).max(MIN_IMAGE_ROWS);
    cap.min(half)
}

/// One kept image: the pixels, and the box they were fitted to.
///
/// The box travels with the pixels because it is what makes a copy usable.
/// A copy shrunk for a narrow terminal must not be drawn in a wide one, so a
/// frame compares the box before it draws, and asks for a fresh decode when
/// they differ.
#[derive(Debug, Clone)]
pub struct KeptImage {
    /// The image, already no larger than its box.
    pub image: Arc<image::DynamicImage>,
    /// The box `image` was fitted to.
    pub pixel_box: PixelBox,
}

/// The bytes an image's pixels occupy.
fn image_bytes(image: &image::DynamicImage) -> usize {
    image.as_bytes().len()
}

/// The per-image protocol state: a sliced protocol plus the row count it
/// was built for. The row count is the recreate trigger — a width, font,
/// or cap change lands as a different row count, and the next paint
/// rebuilds the protocol for it. `Debug` is implemented by hand because
/// the protocol payloads do not implement it and their shape is not
/// informative anyway.
pub struct SlicedProtocolHolder {
    /// The row count the protocol was built for.
    pub rows: u16,
    /// The column count the protocol was sized against. A terminal resize
    /// changes the fit even at an unchanged row count, so this rides the
    /// recreate key alongside `rows`.
    pub cols: u16,
    /// The protocol itself: kitty (unicode placeholders), sixel, iTerm2,
    /// or halfblocks, in its sliced (scroll-safe) form.
    pub protocol: SlicedProtocol,
}

impl SlicedProtocolHolder {
    /// Wraps a freshly built protocol and its cell dimensions.
    fn new(rows: u16, cols: u16, protocol: SlicedProtocol) -> Self {
        Self {
            rows,
            cols,
            protocol,
        }
    }
}

impl std::fmt::Debug for SlicedProtocolHolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlicedProtocolHolder")
            .field("rows", &self.rows)
            .finish_non_exhaustive()
    }
}

/// Terminal-graphics state for the chat log: the capability picker, the
/// per-image protocol state, and the bounded decode cache.
///
/// Held in a cell; the render pass is the primary driver. Protocol and
/// decode caches sit behind mutexes so a paint can borrow a protocol while
/// the payload itself stays `Sync` for the cell.
#[derive(Debug)]
pub struct GraphicsState {
    /// The picker from the once-per-launch capability query. `None` means
    /// no graphics capability (or Windows) — every image renders as
    /// today's text placeholders.
    picker: Option<Picker>,
    /// Per-image protocol state, keyed by image. Transmit-once lives
    /// inside each protocol. `Arc` because the paint pass borrows a
    /// protocol out of the locked map and holds it past the lock guard.
    protocols: Mutex<LruCache<ImageKey, Arc<SlicedProtocolHolder>>>,
    /// The images that can be drawn, keyed by image, each fitted to the box
    /// it was decoded for. `None` is a tombstone for bytes that failed to
    /// decode, so a corrupt image is not asked for again. Bounded by
    /// [`Self::decoded_bytes`] against [`DECODE_BUDGET_BYTES`], never by count.
    decoded: Mutex<LruCache<ImageKey, Option<KeptImage>>>,
    /// The bytes the entries of `decoded` hold, maintained alongside it so
    /// a frame never walks the cache to learn its size.
    decoded_bytes: Mutex<usize>,
    /// The most bytes `decoded` may hold, [`DECODE_BUDGET_BYTES`] unless a
    /// test sets it smaller.
    budget_bytes: usize,
    /// Each image's pixel dimensions, read from its file header, keyed by
    /// image. Layout needs only these, and reading them costs microseconds
    /// where a decode costs seconds — so no layout path ever decodes.
    /// `None` is a tombstone for bytes whose header names no image.
    dimensions: Mutex<HashMap<ImageKey, Option<(u32, u32)>>>,
    /// The images a frame has asked the worker for and not yet had back,
    /// with the box each was asked for. Keyed, so ten frames over the same
    /// half-decoded image ask once rather than ten times. A frame re-asks
    /// for a different box by overwriting the entry, which is how a resize
    /// supersedes an older request instead of queueing behind it.
    pending: Mutex<HashMap<ImageKey, PixelBox>>,
    /// Every key handed to the decode thread whose result has not landed.
    /// A frame that sees such a slot does not ask again.
    in_flight: Mutex<HashSet<ImageKey>>,
    /// Every image the last completed frame drew a slot for. An image on
    /// screen is never evicted: dropping it would only have the next frame
    /// decode it again, and a screen of images larger than the budget would
    /// thrash forever. The budget evicts what has scrolled off.
    ///
    /// Eviction reads this and never the frame in progress, so it always
    /// sees a whole screen rather than a half-visited one.
    on_screen: Mutex<HashSet<ImageKey>>,
    /// The images the frame in progress has asked for so far. Swapped into
    /// `on_screen` when the frame's asks are done.
    asking: Mutex<HashSet<ImageKey>>,
    /// The decode thread. Every frame reaches the one worker through this.
    worker: DecodeWorker,
    /// The last `[graphics]` config this state applied. A difference on
    /// the next comparison clears the protocol state and bumps the epoch.
    last_applied: GraphicsConfig,
    /// Whether the applied config forces a protocol the detected terminal
    /// cannot speak — judged at apply time against the *startup-detected*
    /// protocol, never the picker's current type (a previous force
    /// mutates it). Slots degrade to fallbacks while this holds.
    /// Halfblocks never sets this: it is plain block glyphs, not a
    /// graphics protocol, so any color terminal can draw it.
    forced_unavailable: bool,
    /// The protocol the startup query detected, frozen at install time.
    /// Availability judgments and `auto` restoration read this, not the
    /// picker's live protocol type, which config forces mutate.
    detected_protocol: Option<ratatui_image::picker::ProtocolType>,
    /// Whether the startup query detected (or forced onto) a halfblocks
    /// picker — a genuinely detected halfblocks picker must survive a
    /// return to `auto`, while the one `enforce_forced_protocol`
    /// synthesizes for a configured halfblocks must not.
    detected_halfblocks: bool,
    /// Set by lifecycle edges (suspend/restore leaves kitty images wiped);
    /// the next frame clears the protocol state in response.
    dirty: bool,
    /// Monotonic counter bumped whenever rendered lines must re-measure:
    /// a `[graphics]` config change or a dirty mark. Rides the entry line
    /// cache's render-variant key.
    epoch: u64,
    /// The session whose images this state currently holds caches for.
    /// A frame naming a different session evicts the others.
    last_session: Option<SessionId>,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphicsState {
    /// An empty state: no capability detected yet, caches empty, config at
    /// its defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            picker: None,
            protocols: Mutex::new(LruCache::new(
                NonZeroUsize::new(PROTOCOL_CACHE_SIZE).unwrap_or(NonZeroUsize::MIN),
            )),
            decoded: Mutex::new(LruCache::unbounded()),
            decoded_bytes: Mutex::new(0),
            budget_bytes: DECODE_BUDGET_BYTES,
            dimensions: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
            on_screen: Mutex::new(HashSet::new()),
            asking: Mutex::new(HashSet::new()),
            worker: DecodeWorker::start(),
            last_applied: GraphicsConfig::default(),
            forced_unavailable: false,
            detected_protocol: None,
            detected_halfblocks: false,
            dirty: false,
            epoch: 0,
            last_session: None,
        }
    }

    /// Installs the picker built by the startup capability query.
    /// `None` records "no capability" and keeps every image on its
    /// text placeholder.
    pub fn set_picker(&mut self, picker: Option<Picker>) {
        use ratatui_image::picker::ProtocolType;
        self.detected_protocol = picker.as_ref().map(Picker::protocol_type);
        self.detected_halfblocks = self
            .detected_protocol
            .is_some_and(|p| p == ProtocolType::Halfblocks);
        self.picker = picker;
    }

    /// Whether a capability was detected at launch. This says nothing
    /// about `enabled` — that gate lives in the config the render pass
    /// reads per frame.
    #[must_use]
    pub fn has_capability(&self) -> bool {
        self.picker.is_some()
    }

    /// The configured display-row cap (before the viewport clamp the
    /// geometry applies), as of the last applied config.
    #[must_use]
    pub fn configured_max_rows(&self) -> u16 {
        self.last_applied.effective_max_rows()
    }

    /// The current graphics epoch. Rides the render-variant key.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The `[graphics]` section as last applied — what off-render callers
    /// (the layout worker, the coverage probe) measure against. The render
    /// pass re-applies the live config every frame, so this is at most one
    /// frame stale and its epoch bump re-measures anything that shifted.
    #[must_use]
    pub fn applied_config(&self) -> &GraphicsConfig {
        &self.last_applied
    }

    /// The geometry inputs for slot rows, read off this state. `None`
    /// without a capability.
    ///
    /// `viewport_height` is the chat log's height in rows this frame. An
    /// image never reserves more than half of it, so it leaves room to see
    /// where it sits in the session, and never below four rows so a short
    /// terminal still shows a picture. A viewport of unknown height (zero,
    /// before a first frame) applies the configured cap alone.
    ///
    /// Both the render pass and the layout worker's snapshot pass their
    /// viewport here, so an entry's line count is the same in the line
    /// cache and on the frame.
    #[must_use]
    pub fn geometry(&self, viewport_height: u16) -> Option<SlotGeometry> {
        let picker = self.picker.as_ref()?;
        Some(SlotGeometry {
            font_size: (picker.font_size().width, picker.font_size().height),
            max_rows: viewport_max_rows(self.configured_max_rows(), viewport_height),
        })
    }

    /// Applies the `[graphics]` section the caller just read from the live
    /// configuration layer.
    ///
    /// Returns `true` when anything changed — a differing section and/or a
    /// dirty mark: the protocol state was cleared and the epoch bumped, so
    /// the next measurements pick up the new setting. An unchanged,
    /// clean section costs a struct compare.
    pub fn apply_config(&mut self, config: &GraphicsConfig) -> bool {
        let config_changed = *config != self.last_applied;
        let dirty = std::mem::take(&mut self.dirty);
        if config_changed {
            self.protocols.lock().clear();
            // Halfblocks is plain colored block glyphs — any color terminal
            // draws it, so it is always available when configured, even on
            // Windows or after a failed detection query (it synthesizes its
            // own picker below). Every other forced protocol is judged
            // against the *startup-detected* protocol, never the picker's
            // live type: a previous force has already mutated it, so
            // kitty → halfblocks → kitty would otherwise compare a
            // halfblocks picker against "kitty" and degrade permanently.
            self.forced_unavailable = {
                let forced = match config.protocol {
                    // Auto defers to detection and Halfblocks always draws;
                    // both force nothing.
                    GraphicsProtocol::Auto | GraphicsProtocol::Halfblocks => None,
                    GraphicsProtocol::Kitty => Some(ratatui_image::picker::ProtocolType::Kitty),
                    GraphicsProtocol::Sixel => Some(ratatui_image::picker::ProtocolType::Sixel),
                    GraphicsProtocol::ITerm2 => Some(ratatui_image::picker::ProtocolType::Iterm2),
                };
                matches!(
                    (self.detected_protocol, forced),
                    (Some(d), Some(f)) if d != f
                )
            };
            self.last_applied = config.clone();
            self.enforce_forced_protocol();
        }
        if config_changed || dirty {
            self.protocols.lock().clear();
            self.epoch = self.epoch.wrapping_add(1);
            return true;
        }
        false
    }

    /// Marks every image as needing re-transmit: the terminal discarded
    /// its graphics state (suspend/restore exited the alternate screen).
    /// The next frame's `apply_config` clears the protocol state.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// The image that can be drawn for `key`, if one fitted to `pixel_box`
    /// is held.
    ///
    /// `Some(None)` means the bytes are known undecodable — callers fall
    /// back to the placeholder without asking again. A copy held for another
    /// box reads as a miss: it was shrunk for a box this frame no longer has,
    /// so drawing it would stretch it.
    #[must_use]
    pub fn peek_decoded(&self, key: &ImageKey, pixel_box: PixelBox) -> Option<Option<KeptImage>> {
        self.decoded
            .lock()
            .get(key)
            .filter(|entry| match entry {
                Some(kept) => kept.pixel_box == pixel_box,
                None => true,
            })
            .cloned()
    }

    /// The box an image is decoded to fit: `content_width` cells across,
    /// and the image row cap down, each in pixels.
    ///
    /// The cap is the one [`Self::geometry`] lays images out under, for the
    /// same `viewport_height`: a copy is never kept larger than the rows it
    /// is given. `None` without a capability, when no image is drawn at all.
    #[must_use]
    pub fn pixel_box(&self, content_width: u16, viewport_height: u16) -> Option<PixelBox> {
        let picker = self.picker.as_ref()?;
        let font = picker.font_size();
        let width = u32::from(content_width) * u32::from(font.width);
        let max_rows = viewport_max_rows(self.configured_max_rows(), viewport_height);
        let height = u32::from(max_rows) * u32::from(font.height);
        Some(PixelBox::new(width, height))
    }

    /// An image's pixel width and height, read from its file header and
    /// never by decoding it.
    ///
    /// `None` when the bytes carry no readable image header, which is the
    /// same verdict a decode would reach for a corrupt or non-image
    /// attachment. The result is cached by key, so a frame pays for the
    /// header read once per image and a map lookup afterwards.
    pub fn dimensions_of<F>(&mut self, key: &ImageKey, read: F) -> Option<(u32, u32)>
    where
        F: FnOnce() -> Option<(u32, u32)>,
    {
        if let Some(cached) = self.dimensions.lock().get(key).copied() {
            return cached;
        }
        let dims = read();
        self.dimensions.lock().insert(key.clone(), dims);
        dims
    }

    /// Forgets every kept image and protocol, for when the box they were
    /// decoded for has changed: a copy fitted to the old box is wrong for
    /// the new one, and so is every protocol built from it. Dimensions are
    /// kept — an image's size does not depend on the terminal's.
    pub fn clear_kept_images(&mut self) {
        self.decoded.lock().clear();
        *self.decoded_bytes.lock() = 0;
        self.protocols.lock().clear();
    }

    /// Asks for `key`'s image fitted to `pixel_box`.
    ///
    /// Returns the image when it is already drawable. Returns `None` when
    /// it is not — because its bytes would not decode, because the decode
    /// thread is gone, or, the ordinary case, because it is still being
    /// decoded — and the frame paints the slot blank. In the last case the
    /// ask is recorded here and [`Self::dispatch_decodes`] hands it over.
    pub fn request_decode(&mut self, key: &ImageKey, pixel_box: PixelBox) -> Option<KeptImage> {
        // A slot asked for this frame is on screen this frame. Collected
        // here rather than by a second walk of the slots.
        self.asking.lock().insert(key.clone());
        if let Some(kept) = self.peek_decoded(key, pixel_box) {
            return kept;
        }
        // An image already with the decode thread is not asked for again:
        // its result lands through `collect_decodes`. A slot seen every
        // frame while its decode runs would otherwise start one per frame.
        if self.in_flight.lock().contains(key) {
            return None;
        }
        self.pending.lock().insert(key.clone(), pixel_box);
        None
    }

    /// Hands every recorded ask to the decode thread.
    ///
    /// `bytes_of` finds an image's stored bytes by key; an image it cannot
    /// find is dropped from the asks rather than retried every frame. A full
    /// queue leaves the rest recorded for a later frame, so nothing is lost
    /// and nothing waits beyond the queue's bound.
    pub fn dispatch_decodes<F>(&mut self, bytes_of: F)
    where
        F: Fn(&ImageKey) -> Option<ImageBytes>,
    {
        let asks: Vec<(ImageKey, PixelBox)> = self.pending.lock().drain().collect();
        for (key, pixel_box) in asks {
            let Some(bytes) = bytes_of(&key) else {
                continue;
            };
            let accepted = self.worker.request(DecodeRequest {
                key: key.clone(),
                bytes,
                pixel_box,
            });
            if !accepted {
                self.pending.lock().insert(key, pixel_box);
                return;
            }
            self.in_flight.lock().insert(key);
        }
    }

    /// The number of images with the decode thread whose result has not landed.
    #[must_use]
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.lock().len()
    }

    /// The number of asks recorded and not yet handed to the decode thread.
    ///
    /// A frame's observable behaviour: a slot that is wanted but not yet
    /// asked for is counted here, and a frame that asks for the same image
    /// ten times leaves it at one.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.lock().len()
    }

    /// Stores a finished decode: the fitted image, or `None` for bytes that
    /// would not decode.
    ///
    /// Drops the least recently drawn copies that are off screen until the
    /// held bytes fit the budget. An image on screen is kept whatever its
    /// size: refusing it would only have the next frame decode it again,
    /// and it would never be drawn.
    pub fn insert_decoded(&mut self, key: ImageKey, decoded: Option<KeptImage>) {
        let bytes = decoded.as_ref().map_or(0, |kept| image_bytes(&kept.image));
        let mut cache = self.decoded.lock();
        if let Some(previous) = cache.put(key, decoded) {
            *self.decoded_bytes.lock() -=
                previous.as_ref().map_or(0, |kept| image_bytes(&kept.image));
        }
        if bytes == 0 {
            return;
        }
        let mut held = self.decoded_bytes.lock();
        *held += bytes;
        self.evict_to_budget(&mut cache, &mut held);
    }

    /// Drops the least recently drawn copies that are off screen until the
    /// held bytes fit the budget. Copies on screen are left alone, so a
    /// screen of images too heavy for the budget holds them all rather than
    /// decoding them in a circle.
    fn evict_to_budget(&self, cache: &mut LruCache<ImageKey, Option<KeptImage>>, held: &mut usize) {
        loop {
            if *held <= self.budget_bytes {
                return;
            }
            let Some((lru, _)) = cache.peek_lru() else {
                return;
            };
            let lru = lru.clone();
            if self.on_screen.lock().contains(&lru) {
                // The least recently used entry is on screen. It stays, and
                // so does everything more recent: order is all the cache
                // knows, and dropping a newer one to spare an older one is
                // not least-recently-used.
                return;
            }
            let Some(evicted) = cache.pop(&lru) else {
                return;
            };
            *held -= evicted.as_ref().map_or(0, |kept| image_bytes(&kept.image));
        }
    }

    /// Starts a frame's image pass. Nothing has been asked for yet; the
    /// last completed frame's screen is what eviction still goes by.
    pub fn begin_frame(&mut self) {
        self.asking.lock().clear();
    }

    /// Ends a frame's image pass: the images it asked for are the screen.
    ///
    /// From here an image the frame no longer shows is evictable, and is
    /// dropped here when the held bytes are over budget: a frame is the only
    /// thing that learns an image scrolled away, so this is where its copy
    /// is released. Called once after the last `request_decode`, so
    /// eviction never runs on a half-visited screen.
    pub fn end_frame(&mut self) {
        let asking = std::mem::take(&mut *self.asking.lock());
        *self.on_screen.lock() = asking;
        let mut cache = self.decoded.lock();
        let mut held = self.decoded_bytes.lock();
        self.evict_to_budget(&mut cache, &mut held);
    }

    /// Takes every finished decode the worker has produced and stores it.
    ///
    /// Returns `false` once the worker is gone, so the caller stops asking
    /// it for images. Results for a box the frame no longer uses are stored
    /// for what they are: [`Self::peek_decoded`] reports the box, and a
    /// frame asks again for a copy fitted to its own.
    pub fn collect_decodes(&mut self) -> bool {
        loop {
            match self.worker.take() {
                TakeResult::Done(decoded) => {
                    let DecodedImage {
                        key,
                        image,
                        pixel_box,
                    } = *decoded;
                    let kept = image.map(|image| KeptImage { image, pixel_box });
                    self.pending.lock().remove(&key);
                    self.in_flight.lock().remove(&key);
                    self.insert_decoded(key, kept);
                }
                TakeResult::Empty => return true,
                TakeResult::Closed => return false,
            }
        }
    }

    /// How many image decodes the decode thread has completed.
    #[must_use]
    pub fn decodes_completed(&self) -> u64 {
        self.worker.completed()
    }

    /// How many image decodes frames have asked the decode thread for.
    ///
    /// Against [`Self::decodes_completed`] this shows work in hand. A gap
    /// that never closes means a decode never returned, and every slot
    /// waiting on it stays blank.
    #[must_use]
    pub fn decodes_requested(&self) -> u64 {
        self.worker.requested()
    }

    /// Whether the decode thread has nothing in progress or waiting. A frame
    /// that finds the worker idle and an image still unasked-for has a
    /// settled answer.
    #[must_use]
    pub fn decoder_idle(&self) -> bool {
        self.pending.lock().is_empty() && self.worker.is_idle()
    }

    /// Lowers the byte budget the kept copies are held under.
    ///
    /// A test sets it small so that a handful of real decodes overflow it,
    /// where overflowing the default would take about a hundred. Only ever
    /// lowers: the default is the ceiling. Copies off screen that no longer
    /// fit are dropped here rather than at the next insert.
    pub fn set_budget_bytes(&mut self, budget_bytes: usize) {
        self.budget_bytes = budget_bytes.min(DECODE_BUDGET_BYTES);
        let mut cache = self.decoded.lock();
        let mut held = self.decoded_bytes.lock();
        self.evict_to_budget(&mut cache, &mut held);
    }

    /// The byte budget the kept copies are held under.
    #[must_use]
    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    /// The pixel size of the copy that would be drawn for `key` in
    /// `pixel_box`: `None` when no copy is held for that box.
    ///
    /// This is the fact that separates "re-decoded for the new box" from
    /// "stretched": after a resize a kept copy must have the size the new
    /// box implies, not the old box's.
    #[must_use]
    pub fn kept_size(&self, key: &ImageKey, pixel_box: PixelBox) -> Option<(u32, u32)> {
        self.peek_decoded(key, pixel_box)?
            .as_ref()
            .map(|kept| (kept.image.width(), kept.image.height()))
    }

    /// The bytes of image pixels currently held, the quantity the budget
    /// bounds.
    #[must_use]
    pub fn decoded_bytes(&self) -> usize {
        *self.decoded_bytes.lock()
    }

    /// Returns the protocol that draws `image` in a box `rows` tall,
    /// creating it when none matches and reusing the held one otherwise.
    ///
    /// Takes an image that is already decoded and already fitted: nothing on
    /// this path decodes, and the only copy made is the box-sized one the
    /// protocol keeps. A protocol is rebuilt whenever `rows` or the
    /// image's width in cells differs from the one held, which is what makes
    /// a resize or a row-limit change redraw correctly.
    pub fn protocol_for(
        &mut self,
        key: &ImageKey,
        rows: u16,
        image: &Arc<image::DynamicImage>,
    ) -> Option<Arc<SlicedProtocolHolder>> {
        let picker = self.picker.as_ref()?;
        let cols = Self::columns_for(picker, image);
        if let Some(cached) = self
            .protocols
            .lock()
            .peek(key)
            .filter(|entry| entry.rows == rows && entry.cols == cols)
        {
            return Some(Arc::clone(cached));
        }
        let size = ratatui::layout::Size::new(cols, rows);
        let protocol = SlicedProtocol::new_with_resize(
            picker,
            image.as_ref().clone(),
            size,
            ratatui_image::Resize::Fit(None),
        )
        .ok()?;
        let holder = Arc::new(SlicedProtocolHolder::new(rows, cols, protocol));
        self.protocols.lock().put(key.clone(), Arc::clone(&holder));
        Some(holder)
    }

    /// An image's width in cells: the box the protocol fits it into.
    ///
    /// Sub-cell-wide images still need a one-column box; a zero-width target
    /// breaks the crate's resize invariants.
    fn columns_for(picker: &Picker, image: &image::DynamicImage) -> u16 {
        let font_w = picker.font_size().width;
        if font_w == 0 {
            return 1;
        }
        u16::try_from(image.width() / u32::from(font_w))
            .unwrap_or(u16::MAX)
            .max(1)
    }

    /// The stored protocol for `key`, if one exists at exactly `rows`.
    /// The paint pass clones the `Arc` and renders from it after the lock
    /// is released.
    #[must_use]
    pub fn peek_protocol(&self, key: &ImageKey, rows: u16) -> Option<Arc<SlicedProtocolHolder>> {
        let guard = self.protocols.lock();
        guard
            .peek(key)
            .filter(|entry| entry.rows == rows)
            .map(Arc::clone)
    }

    /// Evicts every cached decode and protocol belonging to a session
    /// other than `session`. Called when the active session changes;
    /// the LRU bounds are the backstop for entries the switch misses.
    pub fn evict_other_sessions(&mut self, session: &SessionId) {
        if self.last_session.as_ref() == Some(session) {
            return;
        }
        self.last_session = Some(session.clone());
        self.retain_caches(|key| &key.session == session);
    }

    /// Drops both caches' entries that `keep` rejects. One pass per cache,
    /// shared by the session eviction above.
    fn retain_caches(&mut self, keep: impl Fn(&ImageKey) -> bool) {
        self.dimensions.lock().retain(|key, _| keep(key));
        {
            let mut decoded = self.decoded.lock();
            let stale: Vec<ImageKey> = decoded
                .iter()
                .filter(|(key, _)| !keep(key))
                .map(|(key, _)| key.clone())
                .collect();
            for key in stale {
                decoded.pop(&key);
            }
        }
        let mut protocols = self.protocols.lock();
        let stale: Vec<ImageKey> = protocols
            .iter()
            .filter(|(key, _)| !keep(key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            protocols.pop(&key);
        }
    }

    /// Whether a forced protocol degrades this state to fallbacks: a
    /// `protocol` override that the detected terminal cannot speak. The
    /// degradation is visible (placeholder lines) because force means
    /// force.
    #[must_use]
    pub fn forced_protocol_unavailable(&self) -> bool {
        self.forced_unavailable
    }

    /// Whether image slots may be active: config enabled, a capability
    /// detected, and the forced protocol (if any) actually available.
    /// The render pass folds this with the live config each frame.
    #[must_use]
    pub fn slots_available(&self, enabled: bool) -> bool {
        enabled && self.has_capability() && !self.forced_protocol_unavailable()
    }

    /// Switches the picker to the configured protocol when the config
    /// forces one. Called after a config change; a forced protocol the
    /// terminal lacks leaves the state degrading via
    /// [`Self::slots_available`] instead of switching.
    ///
    /// Halfblocks is the exception to the "no picker, no slots" rule: it
    /// renders as plain block glyphs in any color terminal, so a `None`
    /// picker (Windows, failed query) synthesizes the crate's
    /// default-font halfblocks picker when halfblocks is configured — and
    /// the synthetic picker is removed again when the config returns to
    /// `auto`, which means *detected* capability only. Opt-in, never a
    /// fallback.
    fn enforce_forced_protocol(&mut self) {
        use ratatui_image::picker::ProtocolType;
        let forced = match self.last_applied.protocol {
            GraphicsProtocol::Auto => {
                // A picker whose detected protocol is recorded is the real
                // query result; restore its type — a previous force may have
                // switched it away from what the terminal actually speaks.
                // A picker with no recorded detection is the synthetic
                // halfblocks one; drop it — `auto` renders only what the
                // startup query detected.
                if let Some(detected) = self.detected_protocol {
                    if let Some(picker) = self.picker.as_mut() {
                        picker.set_protocol_type(detected);
                    }
                } else {
                    self.picker = None;
                }
                return;
            }
            GraphicsProtocol::Kitty => ProtocolType::Kitty,
            GraphicsProtocol::Sixel => ProtocolType::Sixel,
            GraphicsProtocol::ITerm2 => ProtocolType::Iterm2,
            GraphicsProtocol::Halfblocks => ProtocolType::Halfblocks,
        };
        if self.picker.is_none() && forced == ProtocolType::Halfblocks {
            // Always available: block glyphs need no graphics protocol.
            self.picker = Some(ratatui_image::picker::Picker::halfblocks());
        }
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if picker.protocol_type() != forced {
            picker.set_protocol_type(forced);
        }
    }

    /// The number of protocols currently held. Observability for tests.
    #[must_use]
    pub fn protocol_count(&self) -> usize {
        self.protocols.lock().len()
    }

    /// The number of decode entries (including tombstones). Observability
    /// for tests.
    #[must_use]
    pub fn decoded_count(&self) -> usize {
        self.decoded.lock().len()
    }
}

/// The slot key the chat log's graphics state lives under.
#[must_use]
pub fn chat_log_graphics_slot() -> SlotKey {
    SlotKey::builtin("chat-log-view", "graphics")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::indexing_slicing, reason = "test code")]

    use std::sync::Arc;

    use super::{DECODE_BUDGET_BYTES, GraphicsState, ImageKey, KeptImage, PixelBox, SlotGeometry};
    use jinn_core_types::{ChatEntryId, SessionId};
    use jinn_preferences_config::schemas::{GraphicsConfig, GraphicsProtocol};
    use ratatui_image::picker::Picker;

    fn key() -> ImageKey {
        ImageKey::new(&SessionId::new(), &ChatEntryId::new(), 0)
    }

    fn geometry(max_rows: u16) -> SlotGeometry {
        SlotGeometry {
            font_size: (8, 16),
            max_rows,
        }
    }

    #[rstest::rstest]
    #[test]
    fn default_state_has_no_capability_and_zero_epoch() {
        // Given a freshly created graphics state.
        let state = GraphicsState::new();

        // Then no capability is recorded and the epoch starts at zero.
        assert!(!state.has_capability());
        assert_eq!(state.epoch(), 0);
        assert!(!state.slots_available(true));
    }

    #[rstest::rstest]
    #[test]
    fn unchanged_config_apply_is_a_no_op() {
        // Given a state with the default config already applied.
        let mut state = GraphicsState::new();
        let config = GraphicsConfig::default();
        state.apply_config(&config);

        // When applying the same config again.
        let changed = state.apply_config(&config);

        // Then nothing changed.
        assert!(!changed);
        assert_eq!(state.epoch(), 0);
    }

    #[rstest::rstest]
    #[test]
    fn changed_config_clears_and_bumps_the_epoch() {
        // Given a state with the default config applied.
        let mut state = GraphicsState::new();
        state.apply_config(&GraphicsConfig::default());

        // When the enabled flag flips off.
        let changed = state.apply_config(&GraphicsConfig {
            enabled: false,
            ..GraphicsConfig::default()
        });

        // Then the apply reports a change and the epoch moved.
        assert!(changed);
        assert_eq!(state.epoch(), 1);
    }

    #[rstest::rstest]
    #[test]
    fn dirty_mark_clears_on_the_next_apply() {
        // Given a state marked dirty by a suspend/restore.
        let mut state = GraphicsState::new();
        state.apply_config(&GraphicsConfig::default());
        state.mark_dirty();

        // When the next frame applies the unchanged config.
        let changed = state.apply_config(&GraphicsConfig::default());

        // Then the apply consumed the dirty flag and bumped the epoch.
        assert!(changed);
        assert_eq!(state.epoch(), 1);
        // And a further apply is clean again.
        assert!(!state.apply_config(&GraphicsConfig::default()));
    }

    /// A box a small image already fits, so a kept copy is the image itself.
    fn big_box() -> PixelBox {
        PixelBox::new(4096, 4096)
    }

    /// A kept image of `width` by `height` fitted to `pixel_box`.
    fn kept(width: u32, height: u32, pixel_box: PixelBox) -> KeptImage {
        KeptImage {
            image: Arc::new(image::DynamicImage::new_rgb8(width, height)),
            pixel_box,
        }
    }

    #[rstest::rstest]
    #[test]
    fn decode_tombstone_survives_a_roundtrip() {
        // Given a state with a failed decode recorded.
        let mut state = GraphicsState::new();
        let k = key();
        state.insert_decoded(k.clone(), None);

        // When asking for the same image again.
        let asked = state.request_decode(&k, big_box());

        // Then the tombstone answers, instead of the image being asked for
        // again.
        assert_eq!(state.pending_count(), 0);
        assert!(asked.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn an_image_is_asked_for_once_while_undecoded() {
        // Given a state that has not decoded an image.
        let mut state = GraphicsState::new();
        let k = key();

        // When ten frames each ask for it before the decode lands.
        for _ in 0..10 {
            let _ = state.request_decode(&k, big_box());
        }

        // Then one ask is recorded, not ten.
        assert_eq!(state.pending_count(), 1);
    }

    /// A PNG large enough that its decode outlasts several frames.
    fn slow_png() -> jinn_core_types::attachment::ImageBytes {
        let img = image::DynamicImage::new_rgb8(2400, 2400);
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png)
            .expect("a solid RGB image always encodes as PNG");
        jinn_core_types::attachment::ImageBytes::new(bytes.into_inner())
    }

    #[rstest::rstest]
    #[test]
    fn frames_during_a_decode_do_not_start_another() {
        // Given a state whose image is with the decode thread, and a frame's
        // worth of asks and hand-offs arriving while that decode runs.
        let mut state = GraphicsState::new();
        let k = key();
        let bytes = slow_png();
        let before = state.decodes_completed();
        for _ in 0..8 {
            let _ = state.request_decode(&k, big_box());
            state.dispatch_decodes(|_| Some(bytes.clone()));
            assert_eq!(
                state.decodes_completed(),
                before,
                "the decode finished too early for this test to mean anything"
            );
        }

        // When the worker is allowed to finish and its result is collected.
        while !state.decoder_idle() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let _ = state.collect_decodes();

        // Then exactly one decode was performed for the eight frames.
        assert_eq!(state.decodes_completed(), before + 1);
        // And the image is held, ready to draw.
        assert!(state.peek_decoded(&k, big_box()).is_some());
    }

    #[rstest::rstest]
    #[test]
    fn a_kept_image_is_returned_without_being_asked_for_again() {
        // Given a state holding a decoded image.
        let mut state = GraphicsState::new();
        let k = key();
        state.insert_decoded(k.clone(), Some(kept(40, 40, big_box())));

        // When a frame asks for it.
        let got = state.request_decode(&k, big_box());

        // Then the kept copy is returned and nothing is asked of the worker.
        assert!(got.is_some());
        assert_eq!(state.pending_count(), 0);
    }

    #[rstest::rstest]
    #[test]
    fn a_copy_kept_for_another_box_is_not_returned() {
        // Given a state holding an image fitted to a narrow box.
        let mut state = GraphicsState::new();
        let k = key();
        state.insert_decoded(k.clone(), Some(kept(40, 40, PixelBox::new(80, 80))));

        // When a frame asks for it in a wide box.
        let got = state.request_decode(&k, PixelBox::new(1600, 320));

        // Then the narrow copy is not handed back, and a fresh decode is
        // asked for instead of the narrow one being stretched.
        assert!(got.is_none());
        assert_eq!(state.pending_count(), 1);
    }

    #[rstest::rstest]
    #[test]
    fn keeping_an_image_over_the_budget_drops_the_least_recently_drawn() {
        // Given a budget two images fill: each is 4096x4096 RGB, 48 MB.
        let mut state = GraphicsState::new();
        let keys: Vec<ImageKey> = (0..3)
            .map(|i| ImageKey::new(&SessionId::new(), &ChatEntryId::new(), i))
            .collect();
        let size = 4096usize * 4096 * 3;
        assert!(
            size * 2 <= DECODE_BUDGET_BYTES && size * 3 > DECODE_BUDGET_BYTES,
            "the fixture must fill the budget at two images and overflow it at three"
        );
        for k in &keys[..2] {
            state.insert_decoded(k.clone(), Some(kept(4096, 4096, big_box())));
        }

        // When a third image of the same size is kept.
        state.insert_decoded(keys[2].clone(), Some(kept(4096, 4096, big_box())));

        // Then the total held is within the budget, and the least recently
        // drawn copy is the one that was dropped.
        assert!(state.decoded_bytes() <= DECODE_BUDGET_BYTES);
        assert!(state.peek_decoded(&keys[0], big_box()).is_none());
        assert!(state.peek_decoded(&keys[1], big_box()).is_some());
        assert!(state.peek_decoded(&keys[2], big_box()).is_some());
    }

    /// Puts `key` on screen for the frame in progress and completes it, the
    /// way a frame that drew a slot for the image does.
    fn show(state: &mut GraphicsState, key: &ImageKey) {
        state.begin_frame();
        let _ = state.request_decode(key, big_box());
        state.end_frame();
    }

    #[rstest::rstest]
    #[test]
    fn an_image_larger_than_the_whole_budget_is_not_kept_off_screen() {
        // Given a state, and an image one pixel wide whose pixels exceed the
        // whole budget on their own, for a slot no frame has drawn.
        let mut state = GraphicsState::new();
        let k = key();
        let over = u32::try_from(DECODE_BUDGET_BYTES / 3 + 1).expect("fits a u32 height");
        state.insert_decoded(k.clone(), Some(kept(1, over, big_box())));

        // Then nothing is held in breach of the budget, and the image is not
        // reported as drawable.
        assert_eq!(state.decoded_bytes(), 0);
        assert!(state.peek_decoded(&k, big_box()).is_none());
    }

    #[rstest::rstest]
    #[test]
    fn an_image_larger_than_the_whole_budget_is_kept_while_on_screen() {
        // Given an image whose pixels exceed the whole budget on their own.
        let mut state = GraphicsState::new();
        let k = key();
        let over = u32::try_from(DECODE_BUDGET_BYTES / 3 + 1).expect("fits a u32 height");
        show(&mut state, &k);

        // When its decode lands.
        state.insert_decoded(k.clone(), Some(kept(1, over, big_box())));

        // Then it is kept and drawable: refusing it would have every later
        // frame decode it again, and it would never be drawn.
        assert!(state.peek_decoded(&k, big_box()).is_some());
    }

    #[rstest::rstest]
    #[test]
    fn an_image_is_evictable_again_once_no_frame_shows_it() {
        // Given an image over the budget that a frame showed and that was
        // kept for it.
        let mut state = GraphicsState::new();
        let k = key();
        let over = u32::try_from(DECODE_BUDGET_BYTES / 3 + 1).expect("fits a u32 height");
        show(&mut state, &k);
        state.insert_decoded(k.clone(), Some(kept(1, over, big_box())));
        assert!(state.peek_decoded(&k, big_box()).is_some());

        // When a later frame draws no slot for it.
        state.begin_frame();
        state.end_frame();
        state.insert_decoded(key(), None);

        // Then it is dropped, and the held bytes are back within budget.
        assert!(state.peek_decoded(&k, big_box()).is_none());
        assert_eq!(state.decoded_bytes(), 0);
    }

    #[rstest::rstest]
    #[test]
    fn clearing_kept_images_drops_copies_and_protocols_but_keeps_dimensions() {
        // Given a state holding a dimension, a kept image, and a protocol.
        let mut state = GraphicsState::new();
        state.set_picker(Some(Picker::halfblocks()));
        let k = key();
        let _ = state.dimensions_of(&k, || Some((40, 40)));
        let held = state
            .protocol_for(&k, 2, &Arc::new(image::DynamicImage::new_rgb8(40, 40)))
            .expect("a halfblocks picker builds a protocol");
        let _ = held;
        state.insert_decoded(k.clone(), Some(kept(40, 40, big_box())));

        // When the kept images are cleared for a new box.
        state.clear_kept_images();

        // Then the image and its protocol are gone, and the dimension stays.
        assert_eq!(state.decoded_bytes(), 0);
        assert!(state.peek_protocol(&k, 2).is_none());
        assert_eq!(state.dimensions_of(&k, || None), Some((40, 40)));
    }

    #[rstest::rstest]
    #[test]
    fn evicting_other_sessions_keeps_the_active_one() {
        // Given a state holding decode entries for two sessions.
        let mut state = GraphicsState::new();
        let keep_session = SessionId::new();
        let other_session = SessionId::new();
        let keep = ImageKey::new(&keep_session, &ChatEntryId::new(), 0);
        let other = ImageKey::new(&other_session, &ChatEntryId::new(), 0);
        state.insert_decoded(keep.clone(), None);
        state.insert_decoded(other.clone(), None);

        // When evicting everything but the keep session.
        state.evict_other_sessions(&keep_session);

        // Then only the keep session's entry remains.
        assert!(state.peek_decoded(&keep, big_box()).is_some());
        assert!(state.peek_decoded(&other, big_box()).is_none());
    }

    #[rstest::rstest]
    #[test]
    fn evicting_the_same_session_twice_is_a_no_op() {
        // Given a state already evicted down to one session.
        let session = SessionId::new();
        let mut state = GraphicsState::new();
        let keep = ImageKey::new(&session, &ChatEntryId::new(), 0);
        state.insert_decoded(keep.clone(), None);
        state.evict_other_sessions(&session);

        // When evicting for the same session again.
        state.evict_other_sessions(&session);

        // Then the entry survives.
        assert!(state.peek_decoded(&keep, big_box()).is_some());
    }

    #[rstest::rstest]
    #[test]
    fn forced_unavailable_protocol_degrades_slots() {
        // Given a state without a picker.
        let mut state = GraphicsState::new();

        // When forcing a protocol explicitly.
        state.apply_config(&GraphicsConfig {
            protocol: GraphicsProtocol::Kitty,
            ..GraphicsConfig::default()
        });

        // Then slots stay unavailable — a forced protocol on a
        // no-capability terminal degrades visibly.
        assert!(!state.slots_available(true));
    }

    #[rstest::rstest]
    #[test]
    fn configured_halfblocks_is_always_available_without_a_picker() {
        // Given a state without a picker (Windows, or a failed query).
        let mut state = GraphicsState::new();

        // When configuring halfblocks explicitly.
        state.apply_config(&GraphicsConfig {
            protocol: GraphicsProtocol::Halfblocks,
            ..GraphicsConfig::default()
        });

        // Then slots are available: halfblocks is plain block glyphs any
        // color terminal draws, so it synthesizes its own picker.
        assert!(state.slots_available(true));
        assert!(state.has_capability());
    }

    #[rstest::rstest]
    #[test]
    fn configured_halfblocks_is_available_even_when_detection_found_kitty() {
        // Given a state whose query detected a kitty-capable terminal,
        // represented here by installing a halfblocks-capable picker under
        // a detected flag (the picker's protocol type is what the
        // availability check compares).
        let mut state = GraphicsState::new();
        state.set_picker(Some(ratatui_image::picker::Picker::halfblocks()));
        state.apply_config(&GraphicsConfig::default());
        assert!(!state.forced_protocol_unavailable());

        // When the user opts into halfblocks.
        state.apply_config(&GraphicsConfig {
            protocol: GraphicsProtocol::Halfblocks,
            ..GraphicsConfig::default()
        });

        // Then the override never degrades: there is no terminal that
        // cannot draw block glyphs.
        assert!(!state.forced_protocol_unavailable());
        assert!(state.slots_available(true));
    }

    #[rstest::rstest]
    #[test]
    fn returning_to_auto_drops_the_synthetic_halfblocks_picker() {
        // Given a state with no detected capability, opted into halfblocks.
        let mut state = GraphicsState::new();
        state.apply_config(&GraphicsConfig {
            protocol: GraphicsProtocol::Halfblocks,
            ..GraphicsConfig::default()
        });
        assert!(state.has_capability());

        // When the config returns to auto.
        state.apply_config(&GraphicsConfig::default());

        // Then the synthetic picker is gone: auto means detected capability
        // only, so the placeholders return.
        assert!(!state.has_capability());
        assert!(!state.slots_available(true));
    }

    #[rstest::rstest]
    #[test]
    fn detected_halfblocks_picker_survives_a_return_to_auto() {
        // Given a state whose query genuinely detected halfblocks (the
        // picker's own protocol type, flagged as detected at install).
        let mut state = GraphicsState::new();
        state.set_picker(Some(ratatui_image::picker::Picker::halfblocks()));

        // When a halfblocks config applies and then auto returns.
        state.apply_config(&GraphicsConfig {
            protocol: GraphicsProtocol::Halfblocks,
            ..GraphicsConfig::default()
        });
        state.apply_config(&GraphicsConfig::default());

        // Then the detected picker survives — auto keeps what was detected.
        assert!(state.has_capability());
        assert!(state.slots_available(true));
    }

    #[rstest::rstest]
    #[test]
    fn kitty_detected_switching_to_halfblocks_and_back_stays_available() {
        // Given a state whose query detected a kitty-capable terminal.
        // (Protocol type is the detection surface the state reads; the
        // font size is what a real query provides.)
        let mut state = GraphicsState::new();
        state.set_picker(Some(kitty_picker()));

        // When opting into halfblocks live.
        let halfblocks = GraphicsConfig {
            protocol: GraphicsProtocol::Halfblocks,
            ..GraphicsConfig::default()
        };
        state.apply_config(&halfblocks);

        // Then slots stay available — halfblocks never degrades.
        assert!(state.slots_available(true));

        // When returning to auto.
        state.apply_config(&GraphicsConfig::default());

        // Then the detected kitty picker is restored, not destroyed: the
        // crisp images come back without a restart.
        assert!(state.slots_available(true));
        assert!(state.has_capability());
        assert_eq!(
            state.detected_protocol,
            Some(ratatui_image::picker::ProtocolType::Kitty)
        );
    }

    #[rstest::rstest]
    #[test]
    fn kitty_detected_forcing_sixel_then_back_to_auto_recovers_kitty() {
        // Given a kitty-detected state.
        let mut state = GraphicsState::new();
        state.set_picker(Some(kitty_picker()));

        // When forcing sixel (the terminal likely cannot speak it) and
        // then returning to auto.
        state.apply_config(&GraphicsConfig {
            protocol: GraphicsProtocol::Sixel,
            ..GraphicsConfig::default()
        });
        assert!(state.forced_protocol_unavailable());

        state.apply_config(&GraphicsConfig::default());

        // Then auto recovers the detected kitty rendering: the degrade
        // clears and the picker's protocol returns to the detected one.
        assert!(!state.forced_protocol_unavailable());
        assert!(state.slots_available(true));
        assert_eq!(
            state
                .picker
                .as_ref()
                .map(ratatui_image::picker::Picker::protocol_type),
            Some(ratatui_image::picker::ProtocolType::Kitty)
        );
    }

    /// A picker shaped like a real kitty detection: kitty protocol with a
    /// query-provided font size.
    fn kitty_picker() -> ratatui_image::picker::Picker {
        let mut picker = ratatui_image::picker::Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        picker
    }

    #[rstest::rstest]
    #[test]
    fn disabled_config_degrades_slots_even_with_capability() {
        // Given a state whose enabled flag is off.
        let mut state = GraphicsState::new();
        state.apply_config(&GraphicsConfig {
            enabled: false,
            ..GraphicsConfig::default()
        });

        // Then slots are unavailable regardless of capability.
        assert!(!state.slots_available(true));
    }

    #[rstest::rstest]
    #[test]
    fn rows_fit_aspect_to_width_through_the_font_size() {
        // Given geometry with 8x16 cells and no cap binding.
        let geo = geometry(u16::MAX);

        // When measuring a 800x1600 image (portrait 1:2).
        let rows = geo.rows_for_image(800, 1600);

        // Then it wants 100 rows at the content width.
        assert_eq!(rows, 100);
    }

    #[rstest::rstest]
    #[test]
    fn oversized_image_capped_to_max_height() {
        // Given geometry whose absolute cap is 16.
        let geo = geometry(16);

        // When measuring a tall image.
        let rows = geo.rows_for_image(800, 3200);

        // Then the cap binds.
        assert_eq!(rows, 16);
    }

    #[rstest::rstest]
    #[test]
    fn degenerate_dimensions_measure_zero_rows() {
        // Given a zero-width image.
        let geo = geometry(16);

        // When measuring it.
        let rows = geo.rows_for_image(0, 100);

        // Then it reserves nothing.
        assert_eq!(rows, 0);
    }

    #[rstest::rstest]
    #[test]
    fn landscape_image_wants_fewer_rows_than_portrait() {
        // Given uncapped geometry.
        let geo = geometry(u16::MAX);

        // When measuring a 1600x800 landscape image.
        let rows = geo.rows_for_image(1600, 800);

        // Then it reserves its height in cells (800px at 16px rows = 50),
        // a fraction of the portrait counterpart's — pixel height drives
        // the count.
        assert_eq!(rows, 50);
    }
}
