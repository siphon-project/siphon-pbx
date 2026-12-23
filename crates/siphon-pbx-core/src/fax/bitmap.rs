//! A bilevel page image: one bit per pixel, rows packed most significant bit first, `1` black.
//!
//! `1` black is this module's convention, the one PBM (P4) uses. A fax encoding is defined over runs of
//! white and black, so it never depends on the convention; only the containers that carry it
//! (TIFF `PhotometricInterpretation`, PDF `BlackIs1`) do, and those say so where they are written.

use std::fmt;

/// The widest page accepted, in pixels: four times an A3 fax line (4864 pixels at 400 dpi), so a hostile
/// size never turns into a huge allocation.
pub const MAX_WIDTH: u32 = 4 * 4864;
/// The tallest page accepted, in lines: about two metres at 400 lines per inch.
pub const MAX_HEIGHT: u32 = 32_768;

#[derive(Clone, PartialEq, Eq)]
pub struct Bitmap {
    width: u32,
    height: u32,
    /// Bytes per row: `width` rounded up to whole bytes. The padding bits of each row are always `0`.
    stride: usize,
    bits: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitmapError {
    /// A width or height of zero, or above [`MAX_WIDTH`] / [`MAX_HEIGHT`].
    Size { width: u32, height: u32 },
    /// Packed rows whose length is not `height * stride`.
    Length { expected: usize, actual: usize },
}

impl fmt::Display for BitmapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size { width, height } => write!(
                formatter,
                "a {width}x{height} page is outside 1..={MAX_WIDTH} by 1..={MAX_HEIGHT} pixels"
            ),
            Self::Length { expected, actual } => {
                write!(
                    formatter,
                    "packed rows hold {actual} bytes where {expected} were expected"
                )
            }
        }
    }
}

impl std::error::Error for BitmapError {}

impl Bitmap {
    /// An all-white page.
    pub fn white(width: u32, height: u32) -> Result<Self, BitmapError> {
        let stride = stride_for(width, height)?;
        Ok(Self {
            width,
            height,
            stride,
            bits: vec![0; stride * height as usize],
        })
    }

    /// A page from rows already packed most significant bit first, `1` black, each row padded to whole
    /// bytes. Padding bits are cleared, so two bitmaps of the same pixels always compare equal.
    pub fn from_packed(width: u32, height: u32, mut bits: Vec<u8>) -> Result<Self, BitmapError> {
        let stride = stride_for(width, height)?;
        let expected = stride * height as usize;
        if bits.len() != expected {
            return Err(BitmapError::Length {
                expected,
                actual: bits.len(),
            });
        }
        let used = width % 8;
        if used != 0 {
            let mask = 0xFF_u8 << (8 - used);
            for row in bits.chunks_mut(stride) {
                if let Some(last) = row.last_mut() {
                    *last &= mask;
                }
            }
        }
        Ok(Self {
            width,
            height,
            stride,
            bits,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Bytes per packed row.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// The packed rows, `height * stride` bytes.
    pub fn packed(&self) -> &[u8] {
        &self.bits
    }

    /// One packed row. `None` past the last row.
    pub fn row(&self, y: u32) -> Option<&[u8]> {
        if y >= self.height {
            return None;
        }
        let start = y as usize * self.stride;
        self.bits.get(start..start + self.stride)
    }

    /// Whether the pixel is black. Outside the page reads as white, the colour T.4 gives the imaginary
    /// pixels around a line.
    pub fn is_black(&self, x: u32, y: u32) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        let index = y as usize * self.stride + (x / 8) as usize;
        self.bits
            .get(index)
            .is_some_and(|byte| byte & (0x80 >> (x % 8)) != 0)
    }

    /// Set one pixel. Outside the page is ignored: a drawing clipped at the edge is not an error.
    pub fn set(&mut self, x: u32, y: u32, black: bool) {
        if x >= self.width || y >= self.height {
            return;
        }
        let index = y as usize * self.stride + (x / 8) as usize;
        if let Some(byte) = self.bits.get_mut(index) {
            let mask = 0x80 >> (x % 8);
            if black {
                *byte |= mask;
            } else {
                *byte &= !mask;
            }
        }
    }
}

impl fmt::Debug for Bitmap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Bitmap")
            .field("width", &self.width)
            .field("height", &self.height)
            .field(
                "black_pixels",
                &self.bits.iter().map(|byte| byte.count_ones()).sum::<u32>(),
            )
            .finish()
    }
}

fn stride_for(width: u32, height: u32) -> Result<usize, BitmapError> {
    if width == 0 || height == 0 || width > MAX_WIDTH || height > MAX_HEIGHT {
        return Err(BitmapError::Size { width, height });
    }
    Ok(width.div_ceil(8) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_page_is_white_and_sized_to_whole_bytes() {
        let page = Bitmap::white(1728, 3).unwrap();
        assert_eq!(page.stride(), 216);
        assert_eq!(page.packed().len(), 216 * 3);
        assert!(page.packed().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn a_pixel_set_black_reads_back_and_only_that_pixel_changes() {
        let mut page = Bitmap::white(10, 2).unwrap();
        page.set(9, 1, true);
        assert!(page.is_black(9, 1));
        assert!(!page.is_black(8, 1));
        assert_eq!(page.row(1).unwrap(), &[0x00, 0x40]);
        page.set(9, 1, false);
        assert!(!page.is_black(9, 1));
    }

    #[test]
    fn outside_the_page_reads_white_and_writes_nothing() {
        let mut page = Bitmap::white(8, 1).unwrap();
        page.set(8, 0, true);
        page.set(0, 1, true);
        assert!(!page.is_black(8, 0));
        assert!(page.packed().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn padding_bits_are_cleared_so_equal_pixels_compare_equal() {
        let dirty = Bitmap::from_packed(4, 1, vec![0xFF]).unwrap();
        let clean = Bitmap::from_packed(4, 1, vec![0xF0]).unwrap();
        assert_eq!(dirty, clean);
    }

    #[test]
    fn a_zero_or_oversized_page_is_refused_beside_one_that_fits() {
        assert!(Bitmap::white(MAX_WIDTH, 1).is_ok());
        assert_eq!(
            Bitmap::white(0, 1),
            Err(BitmapError::Size {
                width: 0,
                height: 1
            })
        );
        assert!(Bitmap::white(MAX_WIDTH + 1, 1).is_err());
        assert!(Bitmap::white(1, MAX_HEIGHT + 1).is_err());
    }

    #[test]
    fn packed_rows_of_the_wrong_length_are_refused() {
        assert_eq!(
            Bitmap::from_packed(9, 2, vec![0; 3]),
            Err(BitmapError::Length {
                expected: 4,
                actual: 3
            })
        );
        assert!(Bitmap::from_packed(9, 2, vec![0; 4]).is_ok());
    }
}
