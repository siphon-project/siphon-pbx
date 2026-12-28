//! Binary PBM (Netpbm `P4`), the format the rasteriser hands pages back in: one image after another, each
//! a short text header and then the packed raster, 1 black, most significant bit first, rows padded to a
//! whole byte. That is exactly [`Bitmap`]'s layout, so a page is a copy.
//!
//! Strict, since the bytes cross a process boundary: exactly `P4`, then width and height in decimal
//! separated by whitespace (comments allowed, as the format permits), then one whitespace byte, then
//! exactly the raster. Sizes are capped by [`Bitmap`]'s own caps before anything is allocated.

use std::fmt;

use super::bitmap::{Bitmap, BitmapError, MAX_HEIGHT, MAX_WIDTH};
use super::tiff::MAX_PAGES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PbmError {
    /// Nothing at all.
    Empty,
    /// An image that does not start with `P4`.
    NotPbm,
    /// A header that ends early or holds something other than a decimal number.
    Header,
    /// A width or height of zero or over the bitmap caps.
    Size {
        width: u64,
        height: u64,
    },
    /// The bytes end inside an image's raster.
    Truncated,
    /// More than [`MAX_PAGES`] images.
    TooManyPages,
    Bitmap(BitmapError),
}

impl fmt::Display for PbmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("no image"),
            Self::NotPbm => formatter.write_str("not a binary PBM image"),
            Self::Header => formatter.write_str("a malformed PBM header"),
            Self::Size { width, height } => write!(formatter, "a {width} x {height} image"),
            Self::Truncated => formatter.write_str("the image data ends early"),
            Self::TooManyPages => write!(formatter, "more than {MAX_PAGES} images"),
            Self::Bitmap(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for PbmError {}

/// Every image in `bytes`, in order.
pub fn parse_all(bytes: &[u8]) -> Result<Vec<Bitmap>, PbmError> {
    if bytes.is_empty() {
        return Err(PbmError::Empty);
    }
    let mut images = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        if images.len() == MAX_PAGES {
            return Err(PbmError::TooManyPages);
        }
        let (image, next) = parse_one(bytes, position)?;
        images.push(image);
        position = next;
        // Whitespace between images is tolerated, as Netpbm's own tools do.
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
    }
    Ok(images)
}

/// The image starting at `start`, and where the next one starts.
fn parse_one(bytes: &[u8], start: usize) -> Result<(Bitmap, usize), PbmError> {
    if bytes.get(start..start + 2) != Some(b"P4") {
        return Err(PbmError::NotPbm);
    }
    let mut position = start + 2;
    let width = number(bytes, &mut position)?;
    let height = number(bytes, &mut position)?;
    if width == 0 || height == 0 || width > u64::from(MAX_WIDTH) || height > u64::from(MAX_HEIGHT) {
        return Err(PbmError::Size { width, height });
    }
    // Exactly one whitespace byte ends the header.
    if !bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
        return Err(PbmError::Header);
    }
    position += 1;
    // Both within the caps, so these fit in u32 and the product in usize.
    let (width, height) = (width as u32, height as u32);
    let length = width.div_ceil(8) as usize * height as usize;
    let raster = bytes
        .get(position..position + length)
        .ok_or(PbmError::Truncated)?;
    let image = Bitmap::from_packed(width, height, raster.to_vec()).map_err(PbmError::Bitmap)?;
    Ok((image, position + length))
}

/// Skip whitespace and comments, then read a decimal number that ends at whitespace.
fn number(bytes: &[u8], position: &mut usize) -> Result<u64, PbmError> {
    loop {
        match bytes.get(*position) {
            Some(byte) if byte.is_ascii_whitespace() => *position += 1,
            Some(b'#') => {
                while bytes.get(*position).is_some_and(|byte| *byte != b'\n') {
                    *position += 1;
                }
            }
            Some(byte) if byte.is_ascii_digit() => break,
            _ => return Err(PbmError::Header),
        }
    }
    let mut value: u64 = 0;
    while let Some(byte) = bytes.get(*position).filter(|byte| byte.is_ascii_digit()) {
        // Anything past the caps is refused anyway; stop growing well before overflow.
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .filter(|value| *value <= u64::from(u32::MAX))
            .ok_or(PbmError::Size {
                width: u64::MAX,
                height: u64::MAX,
            })?;
        *position += 1;
    }
    Ok(value)
}

#[cfg(test)]
#[path = "pbm_tests.rs"]
mod tests;
