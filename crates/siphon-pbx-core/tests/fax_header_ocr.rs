//! The header line, read back by an implementation that shares nothing with ours: Tesseract.
//!
//! The glyph table was generated from the misc-fixed font; if a glyph came out shifted, mirrored or
//! swapped, the stamped header would still pass every test that compares our renderer with itself. Here
//! an OCR engine has to read a whole stamped header back, character for character, as the text we meant.
//!
//! What is read is a real header line, not the alphabet: Tesseract reads one-dot-stroke letters well in
//! words and numbers but guesses at a run of unrelated capitals (measured: `Z` as `2` at every scale
//! tried), which would test Tesseract rather than us. Every glyph was instead compared with FreeType's
//! rendering of the font file when the table was made (`fax/font.rs`). The band is drawn at twice its
//! size, where Tesseract 5.5.0 reads this line exactly in both of Ubuntu 26.04's builds, amd64 and
//! amd64v3 (measured). At three times the amd64v3 build reads `0199` as `oO199` and the amd64 build reads
//! it right; at four and more both misread digits. OCR is the variable here, not the bitmap: the same
//! image, two builds of one Tesseract version.
//!
//! **A missing Tesseract FAILS the test**, as a missing PDF decoder does (`support/pdf_tools.rs`).

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "support/pdf_tools.rs"]
mod pdf_tools;

use std::path::Path;
use std::process::Command;

use pdf_tools::scratch;
use siphon_pbx_core::fax::Bitmap;
use siphon_pbx_core::fax::page::{self, HEADER_BAND, Header, PAGE_WIDTH};

const INSTALL: &str = "install it with: sudo DEBIAN_FRONTEND=noninteractive apt-get install -y \
     --no-install-recommends tesseract-ocr tesseract-ocr-eng";

/// The header band of `page`, each dot drawn `scale` x `scale` (OCR wants taller text than 18 lines;
/// whole-number scaling copies the glyphs' shapes exactly), with a white border, as a binary PBM.
fn write_band(page: &Bitmap, scale: u32, path: &Path) {
    let border = 20;
    let width = PAGE_WIDTH * scale + 2 * border;
    let height = HEADER_BAND * scale + 2 * border;
    let stride = width.div_ceil(8) as usize;
    let mut raster = vec![0_u8; stride * height as usize];
    for y in 0..height {
        for x in 0..width {
            let inside = x >= border && y >= border && x < width - border && y < height - border;
            if inside && page.is_black((x - border) / scale, (y - border) / scale) {
                raster[y as usize * stride + x as usize / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    let mut file = format!("P4\n{width} {height}\n").into_bytes();
    file.extend_from_slice(&raster);
    std::fs::write(path, file).unwrap();
}

/// What Tesseract reads in the image, as one line with runs of spaces collapsed.
fn read_line(image: &Path) -> String {
    let output = Command::new("tesseract")
        .args([image.to_str().unwrap(), "stdout", "--psm", "7", "-l", "eng"])
        .output()
        .unwrap_or_else(|error| panic!("`tesseract` did not start ({error}); {INSTALL}"));
    assert!(
        output.status.success(),
        "tesseract exited {}: {}; {INSTALL}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn header() -> Header<'static> {
    Header {
        sent_at: jiff::civil::date(2026, 12, 24).at(9, 5, 0, 0),
        from: "Example Ltd",
        station_id: "+1 202 555 0100",
        to: "+1 202 555 0199",
    }
}

fn stamped_band(header: &Header<'_>, number_of_pages: usize, name: &str) -> String {
    let pages = vec![Bitmap::white(8, 8).unwrap(); number_of_pages];
    let composed = page::compose(&pages, header).unwrap();
    let directory = scratch(name);
    let image = directory.join("band.pbm");
    write_band(composed.last().unwrap(), 2, &image);
    read_line(&image)
}

#[test]
fn tesseract_reads_the_stamped_header_as_written() {
    assert_eq!(
        stamped_band(&header(), 3, "ocr-header"),
        "2026-12-24 09:05 FROM: Example Ltd +1 202 555 0100 TO: +1 202 555 0199 PAGE 3/3"
    );
}

/// The positive control for the comparison: a different header reads differently, so the test above
/// is not passing on whatever Tesseract returns.
#[test]
fn tesseract_reads_a_different_header_differently() {
    let other = Header {
        from: "Sales Desk",
        ..header()
    };
    let read = stamped_band(&other, 2, "ocr-header-other");
    assert!(read.contains("FROM: Sales Desk"), "{read}");
    assert!(read.ends_with("PAGE 2/2"), "{read}");
}
