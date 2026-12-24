//! Pages to send: a rasterised document fitted onto fax pages with a header line stamped on each.
//!
//! The input is the rasteriser's output, one bitmap per document page at T.30 fine resolution (204 by 196
//! dpi), at the page's true size. Each comes out as an A4 fax page at fine resolution: 1728 dots by 2292
//! lines, with the header in a band across the top and the document below it.
//!
//! - **Never cropped, never stretched.** A page larger than the area under the header is shrunk to fit,
//!   by one factor in both directions measured in inches (the dots are not square), so its shape is
//!   kept. A page that fits is copied pixel for pixel.
//! - **Landscape is turned** a quarter turn anticlockwise, the top edge to the left as a printer does,
//!   when that lets it be shrunk less; A4 landscape then fills the page as A4 portrait does.
//! - **Centred across, set at the top.** A short page reads like the top of a page, not a slip floating
//!   in the middle of one.
//! - **The header covers nothing.** The document is fitted below the band, so a page printed to its top
//!   edge loses no line to the header. An A4 page shrinks by under 2% for it.
//!
//! The date is passed in, never read from a clock, so the same pages and header give the same bitmaps.

use std::fmt;

use jiff::civil::DateTime;

use super::bitmap::{Bitmap, BitmapError};
use super::font;
use super::tiff::{MAX_PAGES, Resolution};

/// The resolution every composed page is at, and the rasteriser renders at.
pub const RESOLUTION: Resolution = Resolution::FINE;
/// Dots across a fax page (T.4: 1728 over 215 mm).
pub const PAGE_WIDTH: u32 = 1728;
/// Lines down an A4 page at fine resolution: 297 mm at 196 lines per inch.
pub const PAGE_HEIGHT: u32 = 2292;
/// Lines from the top of the page to the top of the header text.
pub const HEADER_TOP: u32 = 12;
/// Lines the header band takes: the space above the text, the text, and a gap of ten below it.
pub const HEADER_BAND: u32 = HEADER_TOP + font::HEIGHT + 10;
/// Dots left blank at either side of the header text (36 dots, 4.5 mm).
pub const HEADER_MARGIN: u32 = 36;
/// The area under the header that a document page is fitted into.
pub const CONTENT_WIDTH: u32 = PAGE_WIDTH;
pub const CONTENT_HEIGHT: u32 = PAGE_HEIGHT - HEADER_BAND;
/// Characters across the header line.
pub const HEADER_COLUMNS: usize = ((PAGE_WIDTH - 2 * HEADER_MARGIN) / font::WIDTH) as usize;

/// What the header line on every page says, beside the page number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header<'a> {
    /// When the fax is sent, in the time zone the sender reads it in.
    pub sent_at: DateTime,
    /// Who it is from, as the sender names themselves.
    pub from: &'a str,
    /// The sending station's number, as the T.30 TSI carries it.
    pub station_id: &'a str,
    /// The number it is sent to.
    pub to: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeError {
    /// No page at all.
    NoPages,
    /// More than [`MAX_PAGES`] pages.
    TooManyPages,
    /// A page bitmap could not be made. Not reachable with the fixed page size; carried rather than
    /// unwrapped.
    Bitmap(BitmapError),
}

impl fmt::Display for ComposeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPages => formatter.write_str("no pages"),
            Self::TooManyPages => write!(formatter, "more than {MAX_PAGES} pages"),
            Self::Bitmap(error) => write!(formatter, "a page could not be made: {error}"),
        }
    }
}

impl std::error::Error for ComposeError {}

/// Fit each rasterised page onto a fax page and stamp the header, numbering the pages `n/total`.
pub fn compose(pages: &[Bitmap], header: &Header<'_>) -> Result<Vec<Bitmap>, ComposeError> {
    if pages.is_empty() {
        return Err(ComposeError::NoPages);
    }
    if pages.len() > MAX_PAGES {
        return Err(ComposeError::TooManyPages);
    }
    let total = pages.len();
    pages
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let mut page = Bitmap::white(PAGE_WIDTH, PAGE_HEIGHT).map_err(ComposeError::Bitmap)?;
            place(source, &mut page);
            let (left, right) = header_text(header, index + 1, total);
            draw_text(&mut page, HEADER_MARGIN, HEADER_TOP, &left);
            let right_width = right.chars().count() as u32 * font::WIDTH;
            draw_text(
                &mut page,
                PAGE_WIDTH - HEADER_MARGIN - right_width,
                HEADER_TOP,
                &right,
            );
            Ok(page)
        })
        .collect()
}

/// The header line of page `number` of `total`: the text set from the left margin, and the page number
/// set against the right one. Every character the font cannot draw is already a `?`, and the left part
/// is cut, never the page number, so the line fits [`HEADER_COLUMNS`] with two spaces between them.
pub fn header_text(header: &Header<'_>, number: usize, total: usize) -> (String, String) {
    let when = header.sent_at;
    let mut left = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        when.year(),
        when.month(),
        when.day(),
        when.hour(),
        when.minute()
    );
    for (label, value) in [
        ("FROM: ", header.from),
        ("", header.station_id),
        ("TO: ", header.to),
    ] {
        let value = value.trim();
        if !value.is_empty() {
            left.push_str("  ");
            left.push_str(label);
            left.push_str(value);
        }
    }
    let right = format!("PAGE {number}/{total}");
    let room = HEADER_COLUMNS.saturating_sub(right.chars().count() + 2);
    let left = left.chars().take(room).map(drawable).collect();
    (left, right.chars().map(drawable).collect())
}

fn drawable(character: char) -> char {
    if font::is_drawable(character) {
        character
    } else {
        '?'
    }
}

/// Draw `text` with the top of its first glyph cell at (`x`, `top`). Ink past the page edge is dropped.
fn draw_text(page: &mut Bitmap, x: u32, top: u32, text: &str) {
    for (column, character) in (0_u32..).zip(text.chars()) {
        let glyph = font::glyph(character);
        let left = x + column * font::WIDTH;
        for (line, row) in (0_u32..).zip(glyph.iter()) {
            for dot in 0..font::WIDTH {
                if row & (1 << (font::WIDTH - 1 - dot)) != 0 {
                    page.set(left + dot, top + line, true);
                }
            }
        }
    }
}

/// Where a document page lands: its size on the fax page and whether it is turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    pub width: u32,
    pub height: u32,
    pub turned: bool,
}

/// How a `width` x `height` page at [`RESOLUTION`] fits under the header.
pub fn fit(width: u32, height: u32) -> Fit {
    let x_dpi = f64::from(RESOLUTION.x_dpi);
    let y_dpi = f64::from(RESOLUTION.y_dpi);
    // Sizes in inches, since a dot is not as tall as it is wide.
    let (area_width, area_height) = (
        f64::from(CONTENT_WIDTH) / x_dpi,
        f64::from(CONTENT_HEIGHT) / y_dpi,
    );
    let (page_width, page_height) = (f64::from(width) / x_dpi, f64::from(height) / y_dpi);
    let scale = |across: f64, down: f64| (area_width / across).min(area_height / down).min(1.0);
    let upright = scale(page_width, page_height);
    let turned = scale(page_height, page_width);
    if turned > upright {
        Fit {
            width: dots(page_height * turned * x_dpi, CONTENT_WIDTH),
            height: dots(page_width * turned * y_dpi, CONTENT_HEIGHT),
            turned: true,
        }
    } else if upright >= 1.0 {
        // Fits as it is: copied, not resampled.
        Fit {
            width,
            height,
            turned: false,
        }
    } else {
        Fit {
            width: dots(page_width * upright * x_dpi, CONTENT_WIDTH),
            height: dots(page_height * upright * y_dpi, CONTENT_HEIGHT),
            turned: false,
        }
    }
}

/// A length in dots, rounded down so the page never outgrows the area, and at least one.
fn dots(length: f64, most: u32) -> u32 {
    // The small allowance keeps an exact fit (2252.0 computed as 2251.9999999) from losing a line.
    let rounded = (length + 1e-6).floor();
    (rounded as u32).clamp(1, most)
}

/// Put `source` onto `page` under the header, fitted, centred across and set at the top.
fn place(source: &Bitmap, page: &mut Bitmap) {
    let fit = fit(source.width(), source.height());
    let left = (CONTENT_WIDTH - fit.width) / 2;
    let top = HEADER_BAND;
    if !fit.turned && fit.width == source.width() && fit.height == source.height() {
        for y in 0..source.height() {
            for x in 0..source.width() {
                if source.is_black(x, y) {
                    page.set(left + x, top + y, true);
                }
            }
        }
        return;
    }
    // Each result dot is black when black covers enough of the source under it, weighed by area. The
    // bar is half the shrink: a strict majority at a slight shrink, lower as the shrink deepens. That is
    // the least that keeps a one-dot line, because such a line falls across at most two result dots and
    // the larger part always covers half a source dot's width, which is half the shrink of a result dot.
    let (across, down) = if fit.turned {
        (source.height(), source.width())
    } else {
        (source.width(), source.height())
    };
    // Anticlockwise: the result's columns run down the source, and its rows run from the source's right
    // edge to its left.
    let columns = weights(fit.width, across, false);
    let rows = weights(fit.height, down, fit.turned);
    let (out_across, out_down) = (u64::from(fit.width), u64::from(fit.height));
    let (across, down) = (u64::from(across), u64::from(down));
    // In the units `weights` measures in, a result dot covers `across` x `down`; the bar is that area
    // times half the smallest of the two shrinks, never more than half.
    let bar = (out_across * down)
        .min(out_down * across)
        .min(across * down);
    for (out_y, row) in (0_u32..).zip(&rows) {
        for (out_x, column) in (0_u32..).zip(&columns) {
            let mut black = 0_u64;
            for &(along_row, height) in row {
                for &(along_column, width) in column {
                    let (x, y) = if fit.turned {
                        (along_row, along_column)
                    } else {
                        (along_column, along_row)
                    };
                    if source.is_black(x, y) {
                        black += width * height;
                    }
                }
            }
            if 2 * black >= bar {
                page.set(left + out_x, top + out_y, true);
            }
        }
    }
}

/// For each of `out` result dots shrunk from `source` dots, the source dots under it and how much of
/// each, in units where a result dot is `source` long and a source dot `out` long, so every overlap is a
/// whole number. `mirrored` counts the source from its far end: result dot 0 then lies over the last.
fn weights(out: u32, source: u32, mirrored: bool) -> Vec<Vec<(u32, u64)>> {
    let (result_dot, source_dot) = (u64::from(source), u64::from(out));
    (0..u64::from(out))
        .map(|index| {
            let (start, end) = (index * result_dot, (index + 1) * result_dot);
            (start / source_dot..end.div_ceil(source_dot))
                .filter_map(|dot| {
                    let overlap = end.min((dot + 1) * source_dot) - start.max(dot * source_dot);
                    let dot = u32::try_from(dot).ok()?;
                    let dot = if mirrored {
                        source.checked_sub(1 + dot)?
                    } else {
                        dot
                    };
                    (overlap > 0).then_some((dot, overlap))
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
#[path = "page_tests.rs"]
mod tests;
