//! Virtualized Slint `Model` implementations for 20,000+ books and lazy page thumbnails.

mod detail_thumb_model;
mod grid_model;
mod strip_model;

pub use detail_thumb_model::DetailThumbRowModel;
pub use grid_model::BookGridRowModel;
pub use strip_model::StripPageModel;

use doujinvault_core::cache::DecodedImage;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Convert a `DecodedImage` (RGBA8888) into a `slint::Image`.
pub fn decoded_to_slint_image(img: &DecodedImage) -> Image {
    if img.width == 0 || img.height == 0 {
        return Image::default();
    }
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&img.rgba, img.width, img.height);
    Image::from_rgba8(buf)
}
