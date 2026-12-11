//! The off-render-thread image decoder: one dedicated thread, fed by the
//! render pass, that turns stored bytes into an image fitted to the box the
//! terminal can draw.
//!
//! The render pass never decodes. It asks this worker for the images that
//! are on screen and finds the results on a later frame, so a keystroke
//! costs what it costs in a session without images.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use jinn_core_types::attachment::ImageBytes;

use super::ImageKey;

/// The pixel box one image is decoded to fit: the chat log's width in
/// pixels, and the image row cap in pixels.
///
/// An image is never drawn larger than this, so it is never kept larger
/// than this either: the full-size pixels exist only for the moment between
/// a decode and the shrink, and what outlives that moment fits the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelBox {
    /// The box's width in pixels: the chat log's width in cells times the
    /// terminal cell's width.
    pub width: u32,
    /// The box's height in pixels: the image row cap times the cell height.
    pub height: u32,
}

impl PixelBox {
    /// A box of at least one pixel on each side, so a degenerate terminal
    /// size still names a real image.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
        }
    }

    /// The dimensions an image of `image_width` by `image_height` keeps:
    /// its own when it already fits, and the fitted size when it does not.
    /// A small image is never enlarged.
    #[must_use]
    pub fn fitted(&self, image_width: u32, image_height: u32) -> (u32, u32) {
        if image_width == 0 || image_height == 0 {
            return (image_width, image_height);
        }
        let scale = f64::from(self.width) / f64::from(image_width);
        let scale = scale.min(f64::from(self.height) / f64::from(image_height));
        if scale >= 1.0 {
            return (image_width, image_height);
        }
        let fitted = |pixels: u32| {
            (f64::from(pixels) * scale)
                .round()
                .clamp(1.0, f64::from(pixels)) as u32
        };
        (fitted(image_width), fitted(image_height))
    }
}

/// What one decode was asked for: which image, its bytes, the box to fit it
/// to, and where the result goes.
#[derive(Debug)]
pub struct DecodeRequest {
    /// The image, as the caches key it.
    pub key: ImageKey,
    /// The image's stored bytes, shared with the session rather than copied.
    pub bytes: ImageBytes,
    /// The box the kept copy is fitted to.
    pub pixel_box: PixelBox,
}

/// What one decode produced.
#[derive(Debug)]
pub struct DecodedImage {
    /// The image, as the request named it.
    pub key: ImageKey,
    /// The fitted image, or `None` when the bytes would not decode: the
    /// verdict a corrupt or non-image attachment has always had.
    pub image: Option<Arc<image::DynamicImage>>,
    /// The box the image was fitted to, so a frame can tell a copy decoded
    /// for the current box from one decoded for an older one.
    pub pixel_box: PixelBox,
}

/// Decodes images off the render thread, one at a time.
///
/// A frame hands over the images it needs and never waits: it draws the
/// reserved rows blank, and a later frame finds the result. One at a time
/// bounds peak memory to a single image's full decode, whatever is on
/// screen, and the dedicated thread keeps pixel work off both the render
/// thread and the tokio workers the rest of the application runs on.
#[derive(Debug)]
pub struct DecodeWorker {
    requests: kanal::Sender<DecodeRequest>,
    results: kanal::Receiver<DecodedImage>,
    /// Every decode this thread has completed, finished or refused.
    completed: Arc<AtomicU64>,
    /// Every request handed to the thread, queued or being worked on.
    requested: Arc<AtomicU64>,
}

/// One finished decode, or why there is none to take.
#[derive(Debug)]
pub enum TakeResult {
    /// A decode finished.
    Done(Box<DecodedImage>),
    /// Nothing has finished yet; ask again next frame.
    Empty,
    /// The decode thread is gone, so no decode will ever finish.
    Closed,
}

impl DecodeWorker {
    /// Starts the decode thread. Results are read back through
    /// [`Self::take`].
    ///
    /// # Panics
    ///
    /// Panics if the thread cannot be started — the application cannot draw
    /// images without it, and a silent fallback would hide that.
    #[must_use]
    pub fn start() -> Self {
        Self::with_queue_size(DECODE_QUEUE_SIZE)
    }

    /// Starts the decode thread with a request queue of `queue_size`, so a
    /// test can show a full queue refusing work instead of growing.
    ///
    /// # Panics
    ///
    /// Panics if the thread cannot be started.
    #[must_use]
    pub fn with_queue_size(queue_size: usize) -> Self {
        let (requests, request_rx) = kanal::bounded(queue_size);
        let (results, result_rx) = kanal::bounded(queue_size);
        let completed = Arc::new(AtomicU64::new(0));
        let requested = Arc::new(AtomicU64::new(0));
        #[expect(
            clippy::expect_used,
            reason = "the thread is the only way images are decoded; a silent fallback would hide its absence"
        )]
        std::thread::Builder::new()
            .name("image-decode".to_owned())
            .spawn({
                let results = results.clone();
                let completed = Arc::clone(&completed);
                move || {
                    while let Ok(request) = request_rx.recv() {
                        let decoded = decode_and_fit(&request);
                        completed.fetch_add(1, Ordering::Relaxed);
                        // A dropped result only means nothing holds the
                        // other end any more: the work was unneeded.
                        let _ = results.send(decoded);
                    }
                }
            })
            .expect("the image decode thread starts");
        Self {
            requests,
            results: result_rx,
            completed,
            requested,
        }
    }

    /// Queues a decode. `false` when the queue is full: the frame keeps the
    /// slot blank and asks again on a later frame, so a fast scroll through
    /// a thousand images never queues a thousand decodes.
    ///
    /// A closed queue also reads as `false`, and can only follow the thread
    /// exiting, after which no image is decoded again.
    pub fn request(&self, request: DecodeRequest) -> bool {
        let accepted = self.requests.send(request).is_ok();
        if accepted {
            self.requested.fetch_add(1, Ordering::Relaxed);
        }
        accepted
    }

    /// How many decodes the thread has completed since it started.
    ///
    /// This is the count that matters when asking whether a frame decoded
    /// anything: read it, draw, read it again. A held image is replaced in
    /// place by a second decode, so the number held cannot show that.
    #[must_use]
    pub fn completed(&self) -> u64 {
        self.completed.load(Ordering::Relaxed)
    }

    /// How many requests have been handed to the thread, finished or not.
    ///
    /// Against [`Self::completed`] this is the thread's health: the two
    /// differ by exactly the work in hand, and a difference that never
    /// closes is a decode that never returns.
    #[must_use]
    pub fn requested(&self) -> u64 {
        self.requested.load(Ordering::Relaxed)
    }

    /// Whether every request handed to the thread has been finished.
    ///
    /// Counted rather than read off the queues, because a decode in progress
    /// is in neither: the thread has taken it and not yet returned it. The
    /// result may still be waiting to be collected; [`Self::take`] collects
    /// it.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.completed.load(Ordering::Relaxed) == self.requested.load(Ordering::Relaxed)
    }

    /// Takes one finished decode. Called by a frame until it reports
    /// [`TakeResult::Empty`], so every result the worker produced is stored
    /// before the frame looks for what is still missing.
    #[must_use]
    pub fn take(&self) -> TakeResult {
        // `Ok(None)` is "nothing waiting"; every error names a closed end.
        match self.results.try_recv() {
            Ok(Some(decoded)) => TakeResult::Done(Box::new(decoded)),
            Ok(None) => TakeResult::Empty,
            Err(_) => TakeResult::Closed,
        }
    }
}

/// How many decodes may wait at once. One is being worked while these wait;
/// a full queue refuses rather than grows.
const DECODE_QUEUE_SIZE: usize = 8;

/// The most bytes one decode may allocate at once.
///
/// The decoder refuses more, from the image header, before allocating
/// anything. The bound sits well above the largest real image: the biggest
/// full decode across every stored image was 147 MB, from a 1.7 MB file.
/// Past it an image is as undrawable as a corrupt one, because no decoder
/// here can produce fewer pixels than the file names.
const DECODE_ALLOCATION_LIMIT: u64 = 256 * 1024 * 1024;

/// Decodes one image and fits it to its box.
///
/// The ordinary route decodes the whole image and shrinks it. A PNG too
/// large for that, whose whole decode would exceed
/// [`DECODE_ALLOCATION_LIMIT`], is read one row at a time into a thinned
/// copy instead and shrunk from there: a reduced picture rather than none.
fn decode_and_fit(request: &DecodeRequest) -> DecodedImage {
    let bytes = request.bytes.as_ref();
    let image = decode_bounded(bytes)
        .map(|full| fit_to_box(full, request.pixel_box))
        .or_else(|| {
            is_png(bytes)
                .then(|| stream_thinned_png(bytes, request.pixel_box))
                .flatten()
        })
        .map(Arc::new);
    DecodedImage {
        key: request.key.clone(),
        image,
        pixel_box: request.pixel_box,
    }
}

/// Whether `bytes` are a PNG, from the signature every PNG begins with.
fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
}

/// Decodes stored image bytes under [`DECODE_ALLOCATION_LIMIT`].
fn decode_bounded(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(DECODE_ALLOCATION_LIMIT);
    reader.limits(limits);
    reader.decode().ok()
}

/// The most pixels a thinned PNG may hold before its final fit. Four times
/// the box on each side leaves the filter enough to work with, and keeps the
/// intermediate small whatever the source's size.
const THIN_TARGET_FACTOR: f64 = 4.0;

/// Reads a PNG one row at a time, keeping every `factor`-th row and column,
/// and fits what is kept to `pixel_box`.
///
/// The whole image is never in memory: one decoded source row and the
/// thinned copy are all this holds, so a picture of any size costs about
/// the same. Nearest-neighbour thinning is cruder than a filter over the
/// whole image, so the result is a little softer than the ordinary route;
/// this runs only where that route cannot run at all.
fn stream_thinned_png(bytes: &[u8], pixel_box: PixelBox) -> Option<image::DynamicImage> {
    let reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width == 0 || height == 0 {
        return None;
    }
    let (out_width, out_height) = pixel_box.fitted(width, height);
    let factor = thinning_factor(width, height, out_width, out_height);
    let mut reader = reader;
    let thinned = thin_rows(&mut reader, width, height, factor)?;
    Some(fit_to_box(
        image::DynamicImage::ImageRgb8(thinned),
        PixelBox::new(out_width, out_height),
    ))
}

/// How many source rows and columns make one of the thinned copy's, so the
/// copy is near [`THIN_TARGET_FACTOR`] times the box rather than the
/// source's full size.
fn thinning_factor(width: u32, height: u32, out_width: u32, out_height: u32) -> u32 {
    let shrink = (f64::from(width) / f64::from(out_width.max(1)))
        .min(f64::from(height) / f64::from(out_height.max(1)));
    (shrink / THIN_TARGET_FACTOR).floor().max(1.0) as u32
}

/// Reads `reader`'s rows into an RGB image of every `factor`-th row and
/// column.
///
/// `None` for a PNG whose rows are not 8-bit RGB or RGBA. The decoder
/// states what it will produce before the first row is read, so nothing
/// here infers a layout from a byte count: a 16-bit, grayscale or palette
/// image takes the text placeholder rather than a misread picture.
fn thin_rows(
    reader: &mut png::Reader<std::io::Cursor<&[u8]>>,
    width: u32,
    height: u32,
    factor: u32,
) -> Option<image::RgbImage> {
    let channels = match reader.output_color_type() {
        (png::ColorType::Rgb, png::BitDepth::Eight) => 3,
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        _ => return None,
    };
    let line_size = reader.output_line_size(width)?;
    let mut thinned = image::RgbImage::new(width.div_ceil(factor), height.div_ceil(factor));
    let mut kept_rows = 0u32;
    let stride = usize::try_from(factor).ok()?;
    for row_index in 0.. {
        // A row the decoder refuses to produce ends the picture: what was
        // read so far is not the whole image, so nothing is returned.
        let Some(row) = reader.next_row().ok()? else {
            break;
        };
        if row_index % stride != 0 {
            continue;
        }
        // The row is the shorter of what the decoder produced and the size
        // it announced; a row short of its pixels is refused below.
        let row_len = row.data().len().min(line_size);
        let source = row.data().get(..row_len)?;
        let out_row = thinned.rows_mut().nth(kept_rows as usize)?;
        for (column, pixel) in out_row.enumerate() {
            let source_x = (column * stride).min(usize::try_from(width - 1).ok()?);
            let start = source_x.checked_mul(channels)?;
            // The last pixel of a short row would read past its end.
            let [r, g, b] = source.get(start..start + 3)?.try_into().ok()?;
            *pixel = image::Rgb([r, g, b]);
        }
        kept_rows += 1;
        if kept_rows == thinned.height() {
            break;
        }
    }
    (kept_rows == thinned.height()).then_some(thinned)
}

/// Fits a decoded image to `pixel_box`, leaving one that already fits
/// untouched.
fn fit_to_box(full: image::DynamicImage, pixel_box: PixelBox) -> image::DynamicImage {
    let (width, height) = pixel_box.fitted(full.width(), full.height());
    if (width, height) == (full.width(), full.height()) {
        return full;
    }
    full.resize_exact(width, height, image::imageops::FilterType::Triangle)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "test code, panics are acceptable"
    )]
    use crate::test_png::solid_png;
    use image::GenericImageView;

    use super::*;

    /// Decodes `bytes` for a slot of `box_width` by `box_height` pixels.
    fn decode(bytes: Vec<u8>, box_width: u32, box_height: u32) -> Option<image::DynamicImage> {
        let request = DecodeRequest {
            key: ImageKey::new(
                &jinn_core_types::SessionId::new(),
                &jinn_core_types::ChatEntryId::new(),
                0,
            ),
            bytes: ImageBytes::new(bytes),
            pixel_box: PixelBox::new(box_width, box_height),
        };
        decode_and_fit(&request).image.map(|image| (*image).clone())
    }

    #[rstest::rstest]
    #[test]
    fn an_image_that_fits_its_box_is_kept_whole() {
        // Given a 40x40 image and a box it fits.
        let bytes = solid_png(40, 40, [10, 200, 30]);

        // When it is decoded.
        let image = decode(bytes, 464, 256).expect("a small image decodes");

        // Then it is its own size, unshrunk.
        assert_eq!((image.width(), image.height()), (40, 40));
    }

    #[rstest::rstest]
    #[test]
    fn an_image_larger_than_its_box_is_fitted_to_it() {
        // Given a 3000x1500 image and a 464x256 box.
        let bytes = solid_png(3000, 1500, [10, 200, 30]);

        // When it is decoded.
        let image = decode(bytes, 464, 256).expect("the image decodes");

        // Then it is no larger than the box on either side, and keeps its
        // proportions.
        assert!(image.width() <= 464 && image.height() <= 256);
        let (fitted_width, fitted_height) = (f64::from(image.width()), f64::from(image.height()));
        assert!((fitted_width / fitted_height - 2.0).abs() < 0.05);
    }

    /// The dimensions of the largest image in a real database, 147 MB
    /// decoded whole, under the 256 MB guard.
    const BIG_REAL: (u32, u32) = (11_400, 4_500);

    #[rstest::rstest]
    #[test]
    fn the_largest_real_image_decodes_through_the_ordinary_route() {
        // Given a PNG the size of the largest stored image.
        let bytes = solid_png(BIG_REAL.0, BIG_REAL.1, [10, 200, 30]);

        // When it is decoded.
        let image = decode(bytes, 464, 256).expect("the image decodes");

        // Then it is fitted to the box, and is the picture: the right colour.
        assert!(image.width() <= 464 && image.height() <= 256);
        assert_eq!(image.get_pixel(10, 10).0[..3], [10, 200, 30]);
    }

    /// Just over the guard, and no larger: about 264 MB decoded whole, where
    /// the guard is 256 MB. The smallest picture that takes the reduced
    /// route, so the test decodes as few rows as the case allows.
    const OVER_GUARD: (u32, u32) = (9_600, 9_600);

    #[rstest::rstest]
    #[test]
    fn an_image_too_large_to_decode_whole_is_still_shown() {
        // Given a PNG whose whole decode exceeds what the decoder will
        // allocate.
        let bytes = solid_png(OVER_GUARD.0, OVER_GUARD.1, [10, 200, 30]);

        // When it is decoded.
        let image = decode(bytes, 464, 256).expect("an oversized image is still a picture");

        // Then it is a picture of the right size and the right colour, not
        // a refusal.
        assert!(image.width() <= 464 && image.height() <= 256);
        assert_eq!(image.get_pixel(10, 10).0[..3], [10, 200, 30]);
    }

    #[rstest::rstest]
    #[test]
    fn a_corrupt_image_is_refused_rather_than_drawn_wrong() {
        // Given bytes that are not an image at all.
        let bytes = b"not an image".to_vec();

        // When it is decoded.
        let image = decode(bytes, 464, 256);

        // Then nothing is produced, and the slot keeps its placeholder.
        assert!(image.is_none());
    }
}
