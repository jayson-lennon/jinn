//! How much memory one turn allocates in a session full of images.
//!
//! A session's whole history is cloned on about a dozen per-turn paths —
//! the save snapshot, the prompt-assembly projection, the read projection.
//! Before an image's bytes were shared, every one of those clones copied
//! every image on every entry, so a turn in an image-heavy session moved
//! hundreds of megabytes and briefly held each image many times over.
//!
//! This is the one measurement of the whole arrangement rather than of any
//! one path: it reproduces the shape of the heaviest real session (96
//! images, 599 entries) and runs one turn's worth of those clones, behind
//! an allocator that counts. It is its own test binary because a global
//! allocator is per-binary, and counting must not tax every other test.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: assertions need expect, and an index into a built history is itself the claim"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use jinn_core_types::{Attachment, ChatEntry};
use jinn_session_state::ChatSessionState;

/// The image count and entry count of the heaviest real session measured.
const IMAGE_COUNT: usize = 96;
const ENTRY_COUNT: usize = 599;
/// That session's average image, in bytes.
const IMAGE_BYTES: usize = 192_933;
/// The whole-history clones one turn makes across the per-turn paths.
const CLONES_PER_TURN: usize = 12;

/// An allocator that counts the bytes it is asked for.
struct Counting;

/// Bytes allocated since the counter was last reset.
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every method forwards to `System` with its arguments unchanged,
// so this allocator upholds `GlobalAlloc`'s contract exactly as `System`
// does; the byte counter is a relaxed atomic and performs no allocation.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for
        // `layout`, which is exactly what `System::alloc` requires.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller guarantees `ptr` was returned by this
        // allocator for `layout`, and every allocation here is a `System`
        // one, so `System` can free it.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATED.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: the caller guarantees `ptr` was returned by this
        // allocator for `layout`, and every allocation here is a `System`
        // one, so `System` can grow it.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// One user entry carrying one image of `IMAGE_BYTES`.
fn image_entry(index: usize) -> ChatEntry {
    ChatEntry::user_with_attachments(
        format!("look at image {index}"),
        vec![Attachment::image(
            "image/png".to_owned(),
            vec![u8::try_from(index % 251).unwrap_or_default(); IMAGE_BYTES],
        )],
    )
}

/// A session shaped like the heaviest real one: `IMAGE_COUNT` images
/// spread across `ENTRY_COUNT` entries.
fn image_heavy_session() -> ChatSessionState {
    let mut session = ChatSessionState::new();
    for index in 0..ENTRY_COUNT {
        if index % (ENTRY_COUNT / IMAGE_COUNT) == 0 {
            session.push_entry(image_entry(index));
        } else {
            session.push_entry(ChatEntry::user(format!("message {index}")));
        }
    }
    session
}

/// Bytes one turn's worth of whole-history clones allocates in `session`.
///
/// The same twelve clones the per-turn paths make: the snapshot a save
/// takes and the history a projection copies.
fn bytes_for_one_turn(session: &ChatSessionState) -> usize {
    ALLOCATED.store(0, Ordering::Relaxed);
    for _ in 0..CLONES_PER_TURN {
        let snapshot = session.capture_snapshot();
        let history: Vec<ChatEntry> = session.history().to_vec();
        std::hint::black_box((snapshot, history));
    }
    ALLOCATED.load(Ordering::Relaxed)
}

/// A session with the heaviest session's shape but no images at all.
fn text_only_session() -> ChatSessionState {
    let mut session = ChatSessionState::new();
    for index in 0..ENTRY_COUNT {
        session.push_entry(ChatEntry::user(format!("message {index}")));
    }
    session
}

/// How far above the image-free baseline an image session's turn may
/// allocate, in total.
///
/// The real cost is the attachment on each image entry, re-created by each
/// clone: a media-type string, a shared handle, and the enum's tag — the
/// attachment is one of three kinds, and the tag has no niche to hide in.
/// Measured at 184,800 bytes across the whole turn, for 96 images cloned
/// twelve times. One copied image — the smallest regression this test
/// exists to catch — would add 192,933 bytes on its own, so the bound sits
/// between the two: above the real cost, below a single copied image. It
/// is in bytes rather than a round binary size for exactly that reason.
const ALLOWANCE: usize = 190_000;

#[rstest::rstest]
#[test]
fn one_turn_in_an_image_heavy_session_allocates_no_more_than_an_image_free_turn() {
    // Given the same turn run on two sessions of identical shape: one
    // holding 96 images, one holding none.
    let without_images = bytes_for_one_turn(&text_only_session());
    let with_images = bytes_for_one_turn(&image_heavy_session());

    // Then the images add no more than the attachment bookkeeping to the
    // turn — not one copy of any image.
    assert!(
        with_images <= without_images + ALLOWANCE,
        "with images the turn allocated {with_images} bytes, without {without_images}; \
         the images added {} bytes, over the {ALLOWANCE} byte allowance",
        with_images.saturating_sub(without_images)
    );
}

#[rstest::rstest]
#[test]
fn one_copied_image_would_exceed_the_allowance() {
    // Given the allowance, and what the smallest regression would add: one
    // image, copied once, on one of the turn's clones.
    let one_copied_image = IMAGE_BYTES;

    // Then that regression does not fit under the allowance, so the bound
    // above cannot be met while any image is copied even once.
    assert!(
        one_copied_image > ALLOWANCE,
        "a copied image adds {one_copied_image} bytes, within the {ALLOWANCE} byte allowance"
    );
}
