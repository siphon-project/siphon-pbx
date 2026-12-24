//! A fax as a PDF, without decoding it.
//!
//! Each page's coded strip goes into the PDF unchanged, as an image under `/CCITTFaxDecode`, which every
//! PDF reader decodes itself. Nothing is decoded or re-encoded on the way, so a received page reaches the
//! reader bit for bit as the far end sent it, and wrapping costs a copy rather than a codec.
//!
//! The output is deterministic: no timestamps, no document identifier, no producer string. The same pages
//! always give the same bytes.

use std::fmt;

use super::bitmap::{MAX_HEIGHT, MAX_WIDTH};
use super::tiff::{Compression, MAX_PAGES, Page};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfError {
    /// No page at all.
    NoPages,
    /// More than [`MAX_PAGES`] pages.
    TooManyPages,
    /// A page whose resolution is not a positive, finite number of dots per inch, so it has no size.
    Resolution,
    /// A page with no pixels, more than the bitmap caps, or a size outside the 3 to 14 400 points a side
    /// that PDF readers are required to handle (PDF 1.7, Annex C.2).
    PageSize,
    /// A document too large for the ten-digit offsets of a PDF cross-reference table.
    TooLarge,
}

impl fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPages => formatter.write_str("no pages"),
            Self::TooManyPages => write!(formatter, "more than {MAX_PAGES} pages"),
            Self::Resolution => formatter.write_str("a page has no usable resolution"),
            Self::PageSize => formatter.write_str("a page's size is outside what a PDF can hold"),
            Self::TooLarge => formatter.write_str("the document is too large for a PDF"),
        }
    }
}

impl std::error::Error for PdfError {}

/// Points per inch, the unit of PDF user space.
const POINTS_PER_INCH: f64 = 72.0;

/// The page sides, in points, every PDF reader must accept (PDF 1.7, Annex C.2).
const SMALLEST_SIDE: f64 = 3.0;
const LARGEST_SIDE: f64 = 14_400.0;

/// The largest byte offset a cross-reference entry can hold: its field is exactly ten digits.
const LARGEST_OFFSET: u64 = 9_999_999_999;

/// More than everything a page adds besides its strip (its three objects, its entry in the page tree and
/// its three cross-reference entries come to well under 1 KiB), and more than the document's own header,
/// catalog and trailer.
const OVERHEAD: u64 = 1024;

/// Wrap `pages` as one PDF, one PDF page per fax page, in order.
///
/// Each page's size comes from its pixels and its resolution, so a standard-resolution page (half the
/// lines of a fine one) is as tall on screen as a fine one and is not squashed.
pub fn to_pdf(pages: &[Page<'_>]) -> Result<Vec<u8>, PdfError> {
    if pages.is_empty() {
        return Err(PdfError::NoPages);
    }
    if pages.len() > MAX_PAGES {
        return Err(PdfError::TooManyPages);
    }
    // Checked before anything is copied, so a document that cannot be written is never assembled.
    let largest = pages.iter().fold(OVERHEAD, |total, page| {
        total.saturating_add(OVERHEAD.saturating_add(page.data.len() as u64))
    });
    if largest > LARGEST_OFFSET {
        return Err(PdfError::TooLarge);
    }
    // Objects 1 and 2 are the catalog and the page tree; page n (from 0) then takes three objects: the
    // page, its image and its content stream.
    let page_object = |index: usize| 3 + 3 * index;
    let kids = (0..pages.len())
        .map(|index| format!("{} 0 R", page_object(index)))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).into_bytes(),
    ];
    for (index, page) in pages.iter().enumerate() {
        let (width, height) = size_in_points(page)?;
        let (image, contents) = (page_object(index) + 1, page_object(index) + 2);
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
                 /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {contents} 0 R >>"
            )
            .into_bytes(),
        );
        objects.push(image_object(page));
        let drawing = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q");
        objects.push(stream(
            &format!("<< /Length {} >>", drawing.len()),
            drawing.as_bytes(),
        ));
    }
    Ok(assemble(&objects))
}

/// The page's size in points, as PDF numbers, rounded down to a millionth of a point.
///
/// Down, never to nearest: a fax page's size in points is rarely a finite decimal (1728 dots at 204 dpi is
/// 609.88235294... points), and a renderer sizes its raster by rounding the page up. Rounded to nearest,
/// 609.882353 points at 204 dpi is 1728.0000002 pixels, which poppler renders 1729 wide with a blank
/// column; rounded down it stays 1728. A millionth of a point is far inside one device pixel at any
/// resolution a fax is viewed or printed at.
fn size_in_points(page: &Page<'_>) -> Result<(String, String), PdfError> {
    let (x_dpi, y_dpi) = page.dots_per_inch();
    if !(x_dpi.is_finite() && x_dpi > 0.0 && y_dpi.is_finite() && y_dpi > 0.0) {
        return Err(PdfError::Resolution);
    }
    if page.width == 0 || page.length == 0 || page.width > MAX_WIDTH || page.length > MAX_HEIGHT {
        return Err(PdfError::PageSize);
    }
    let points = |pixels: u32, dpi: f64| {
        let points = f64::from(pixels) / dpi * POINTS_PER_INCH;
        if (SMALLEST_SIDE..=LARGEST_SIDE).contains(&points) {
            Ok(number(points))
        } else {
            Err(PdfError::PageSize)
        }
    };
    Ok((points(page.width, x_dpi)?, points(page.length, y_dpi)?))
}

/// A non-negative PDF real, rounded down to at most six decimals, with no trailing zeros (PDF has no
/// exponent notation).
fn number(value: f64) -> String {
    let fixed = format!("{:.6}", (value * 1e6).floor() / 1e6);
    let trimmed = fixed.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_owned()
}

/// The image XObject: the strip as stored, described by the `/CCITTFaxDecode` parameters that match it.
fn image_object(page: &Page<'_>) -> Vec<u8> {
    // `/K`: negative is T.6, zero is T.4 one-dimensional, positive is T.4 with two-dimensional lines,
    // each line's mode then given by the tag bit after its EOL.
    let k = match page.compression {
        Compression::Mmr => -1,
        Compression::Mh => 0,
        Compression::Mr => 1,
    };
    // A T.4 strip in TIFF carries an EOL before every line (TIFF 6.0 section 11), so it is described with
    // `/EndOfLine true`. The PDF reference says a decoder accepts EOLs even when this is false, but
    // decoders differ: measured on Ghostscript's T.4 files, MuPDF decodes the wrong pixels from
    // byte-aligned T.4 described with `/EndOfLine false`, poppler the right ones; with `true` both match.
    let end_of_line = page.compression != Compression::Mmr;
    // `/EndOfBlock false`: `/Rows` is exact, and a TIFF strip need not end in RTC or EOFB (RFC 2306
    // section 3.8.5), which the default `true` would promise.
    let dictionary = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray \
         /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K {k} /Columns {width} \
         /Rows {height} /BlackIs1 false /EndOfLine {end_of_line} /EncodedByteAlign {byte_aligned} \
         /EndOfBlock false >> /Length {length} >>",
        width = page.width,
        height = page.length,
        byte_aligned = page.byte_aligned,
        length = page.data.len(),
    );
    if page.reversed_bits {
        // `FillOrder` 2 stores each byte least significant bit first; CCITTFaxDecode reads most
        // significant first, and has no parameter for the other order.
        let data: Vec<u8> = page.data.iter().map(|byte| byte.reverse_bits()).collect();
        stream(&dictionary, &data)
    } else {
        stream(&dictionary, page.data)
    }
}

fn stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
    let mut object = Vec::with_capacity(dictionary.len() + data.len() + 20);
    object.extend_from_slice(dictionary.as_bytes());
    object.extend_from_slice(b"\nstream\n");
    object.extend_from_slice(data);
    object.extend_from_slice(b"\nendstream");
    object
}

/// Number the objects from 1, then write the cross-reference table and trailer that locate them.
fn assemble(objects: &[Vec<u8>]) -> Vec<u8> {
    // The comment of four bytes above 127 on the second line marks the file as binary for transfer
    // programs that guess (PDF 1.7, section 7.5.2).
    let mut pdf = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let size = objects.len() + 1;
    // Each entry is exactly 20 bytes, its end of line the two bytes space and newline.
    pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    pdf
}

#[cfg(test)]
#[path = "pdf_tests.rs"]
mod tests;
