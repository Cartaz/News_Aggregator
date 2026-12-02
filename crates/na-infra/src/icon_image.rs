//! Bounded decoding of raster favicons downloaded from untrusted sites.

use std::io::Cursor;

use image::imageops::FilterType;

/// Largest accepted icon side: a tiny compressed file can otherwise expand
/// to hundreds of megabytes of pixels.
const MAX_ICON_SIDE: u32 = 1024;

fn decode(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = image::io::Reader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(MAX_ICON_SIDE);
    limits.max_image_height = Some(MAX_ICON_SIDE);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

/// True when `bytes` is an image the UI can actually show.
pub fn is_decodable(bytes: &[u8]) -> bool {
    decode(bytes).is_some()
}

/// Decode and scale to fit `size`, returning `(width, height, rgba)`.
pub fn decode_scaled_rgba(bytes: &[u8], size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let image = decode(bytes)?
        .resize(size, size, FilterType::Lanczos3)
        .into_rgba8();
    let (width, height) = image.dimensions();
    Some((width, height, image.into_raw()))
}
