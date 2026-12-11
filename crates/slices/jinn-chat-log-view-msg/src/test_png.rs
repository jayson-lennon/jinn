//! Test fixtures: PNG bytes for the tests that decode images.
//!
//! Shared by every module's tests, so one encoder serves them all.

#![allow(clippy::expect_used, reason = "test code")]

/// A solid RGB PNG of `width` by `height` pixels, all one colour.
///
/// A solid image compresses to almost nothing whatever its dimensions,
/// so a picture whose whole decode is hundreds of megabytes is a
/// few-kilobyte fixture. It is written through the encoder's stream
/// writer, one scanline at a time, so building it never holds the whole
/// image either.
pub(crate) fn solid_png(width: u32, height: u32, colour: [u8; 3]) -> Vec<u8> {
    use std::io::Write;

    let mut bytes = std::io::Cursor::new(Vec::new());
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("a PNG header writes");
    // One scanline of pixels. The stream writer supplies each row's
    // filter byte itself: it takes raw pixels, not filtered scanlines.
    let scanline: Vec<u8> = colour
        .iter()
        .copied()
        .cycle()
        .take(width as usize * 3)
        .collect();
    let mut stream = writer.stream_writer().expect("a stream writer opens");
    for _ in 0..height {
        stream.write_all(&scanline).expect("a scanline writes");
    }
    stream.finish().expect("the image data finishes");
    drop(writer);
    bytes.into_inner()
}
