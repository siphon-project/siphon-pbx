//! The TIFF-F to PDF wrapper, checked by implementations that share none of its code.
//!
//! Every Ghostscript fixture (T.6, T.4 1D and 2D, `FillOrder` 1 and 2, fine and standard) is read and
//! wrapped. poppler must then report the right page count, page sizes and image parameters; and
//! poppler's raw image extraction, poppler's renderer and MuPDF's renderer must all produce Ghostscript's
//! own pixels for each page (`tests/fixtures/fax/README.md`). Pages from our own T.6 writer go through
//! the same three decoders and must come back as the bitmaps we wrote.

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "support/pdf_tools.rs"]
mod pdf_tools;

use std::path::Path;

use pdf_tools::{busy_page, read_pbm, require, run, run_output, scratch};
use siphon_pbx_core::fax::Bitmap;
use siphon_pbx_core::fax::pdf;
use siphon_pbx_core::fax::tiff::{self, Resolution};

const FINE: [&str; 2] = [
    "96bd87a97169b97cb29d2d00db038fdcd9cc4c287f3517e7be56023eddbc3390",
    "3ca5d756d2ed106df86f6497af6eb09028bdc4f94e996203315db9f186d4b559",
];
const STANDARD: [&str; 2] = [
    "c213fe237381ecca553e746e694bca56e13a561260db7846bcb42413eff7d998",
    "4e7580e0874ad847864a6ec4adc86b087906701249c9410c2b37064d33f85f41",
];

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// What each decoder made of every page, as `(decoder, page index, width, height, sha256 of the rows)`.
fn decode_every_page(
    directory: &Path,
    file: &Path,
    pages: usize,
    width: u32,
    height: u32,
    y_dpi: u32,
) -> Vec<(&'static str, usize, u32, u32, String)> {
    require("pdfimages");
    require("pdftoppm");
    require("mutool");
    let mut decoded = Vec::new();
    // poppler's extraction: the decoded samples, with no rendering in between.
    run(
        "pdfimages",
        &[text(file), text(&directory.join("extracted"))],
    );
    // poppler's renderer at the page's own resolution: one image pixel per device pixel.
    run(
        "pdftoppm",
        &[
            "-mono",
            "-rx",
            "204",
            "-ry",
            &y_dpi.to_string(),
            text(file),
            text(&directory.join("poppler")),
        ],
    );
    // MuPDF's renderer, told the exact pixel size so its non-square scaling is one to one.
    run(
        "mutool",
        &[
            "draw",
            "-q",
            "-A",
            "0",
            "-f",
            "-w",
            &width.to_string(),
            "-h",
            &height.to_string(),
            "-o",
            text(&directory.join("mupdf-%d.pbm")),
            text(file),
        ],
    );
    for index in 0..pages {
        for (decoder, name) in [
            ("pdfimages", format!("extracted-{index:03}.pbm")),
            ("pdftoppm", format!("poppler-{}.pbm", index + 1)),
            ("mutool", format!("mupdf-{}.pbm", index + 1)),
        ] {
            let image = read_pbm(&directory.join(name));
            decoded.push((
                decoder,
                index,
                image.width,
                image.height,
                sha256(&image.rows),
            ));
        }
    }
    decoded
}

/// `pdfinfo`'s page count and each page's size in points.
fn page_sizes(file: &Path, pages: usize) -> (usize, Vec<(f64, f64)>) {
    require("pdfinfo");
    let report = run_output(
        "pdfinfo",
        &["-f", "1", "-l", &pages.to_string(), text(file)],
    );
    let count = report
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let sizes = report
        .lines()
        .filter(|line| line.starts_with("Page ") && line.contains(" size: "))
        .map(|line| {
            let numbers: Vec<f64> = line
                .split(" size: ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .filter_map(|word| word.parse().ok())
                .collect();
            (numbers[0], numbers[1])
        })
        .collect();
    (count, sizes)
}

/// `pdfimages -list` rows as `(page, width, height, bpc, encoding, x-ppi, y-ppi)`.
fn image_list(file: &Path) -> Vec<(usize, u32, u32, u32, String, u32, u32)> {
    run_output("pdfimages", &["-list", text(file)])
        .lines()
        .skip(2)
        .map(|line| {
            let field: Vec<&str> = line.split_whitespace().collect();
            (
                field[0].parse().unwrap(),
                field[3].parse().unwrap(),
                field[4].parse().unwrap(),
                field[7].parse().unwrap(),
                field[8].to_owned(),
                field[12].parse().unwrap(),
                field[13].parse().unwrap(),
            )
        })
        .collect()
}

fn assert_fixture_wraps_to(fixture: &str, height: u32, y_dpi: u32, expected: [&str; 2]) {
    let bytes = std::fs::read(format!(
        "{}/tests/fixtures/fax/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let pages = tiff::read(&bytes).unwrap();
    let directory = scratch(&format!("pdf-{fixture}"));
    let file = directory.join("fax.pdf");
    std::fs::write(&file, pdf::to_pdf(&pages).unwrap()).unwrap();

    // 1728 dots at 204 dpi is 8.47 inches; 2292 fine or 1146 standard lines is 11.69 inches.
    let (count, sizes) = page_sizes(&file, 2);
    assert_eq!(count, 2, "{fixture}: pages");
    assert_eq!(sizes.len(), 2, "{fixture}: a size line per page");
    for (index, (width, length)) in sizes.iter().enumerate() {
        assert!(
            (width - 609.88).abs() < 0.01 && (length - 841.96).abs() < 0.01,
            "{fixture} page {index}: {width} x {length} pts"
        );
    }
    assert_eq!(
        image_list(&file),
        vec![
            (1, 1728, height, 1, "ccitt".to_owned(), 204, y_dpi),
            (2, 1728, height, 1, "ccitt".to_owned(), 204, y_dpi),
        ],
        "{fixture}: images"
    );
    let decoded = decode_every_page(&directory, &file, 2, 1728, height, y_dpi);
    assert_eq!(decoded.len(), 6, "{fixture}: three decoders, two pages");
    for (decoder, index, width, decoded_height, hash) in decoded {
        assert_eq!(
            (width, decoded_height),
            (1728, height),
            "{fixture} page {index} {decoder}: size"
        );
        assert_eq!(
            hash, expected[index],
            "{fixture} page {index} {decoder}: pixels"
        );
    }
}

#[test]
fn ghostscript_t6_fine_wraps_to_ghostscripts_own_pixels() {
    assert_fixture_wraps_to("g4-fine.tif", 2292, 196, FINE);
}

#[test]
fn ghostscript_t6_in_fill_order_two_wraps_to_the_same_pixels() {
    assert_fixture_wraps_to("g4-fine-fillorder2.tif", 2292, 196, FINE);
}

#[test]
fn ghostscript_one_dimensional_standard_wraps_to_ghostscripts_own_pixels() {
    assert_fixture_wraps_to("g3-mh-standard.tif", 1146, 98, STANDARD);
}

#[test]
fn ghostscript_two_dimensional_fine_wraps_to_ghostscripts_own_pixels() {
    assert_fixture_wraps_to("g3-mr-fine.tif", 2292, 196, FINE);
}

/// The positive control for the fill-order test: the same strips without the reversal do not decode to
/// those pixels, so the test above proves the reversal rather than passing whatever we did.
#[test]
fn fill_order_two_strips_left_unreversed_do_not_decode_to_the_page() {
    let bytes = std::fs::read(format!(
        "{}/tests/fixtures/fax/g4-fine-fillorder2.tif",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let mut pages = tiff::read(&bytes).unwrap();
    assert!(pages.iter().all(|page| page.reversed_bits));
    for page in &mut pages {
        page.reversed_bits = false;
    }
    let directory = scratch("pdf-unreversed");
    let file = directory.join("fax.pdf");
    std::fs::write(&file, pdf::to_pdf(&pages).unwrap()).unwrap();
    require("pdfimages");
    // poppler decodes the garbled strip without complaint (it exits 0 and writes an image), so the
    // control is that image: the right size, the wrong pixels.
    run(
        "pdfimages",
        &[text(&file), text(&directory.join("extracted"))],
    );
    let extracted = read_pbm(&directory.join("extracted-000.pbm"));
    assert_eq!((extracted.width, extracted.height), (1728, 2292));
    assert_ne!(sha256(&extracted.rows), FINE[0]);
}

#[test]
fn pages_from_our_own_writer_come_back_as_written() {
    let pages = [
        busy_page(1728, 2292, 0x7df0_0001),
        busy_page(1728, 2292, 0x7df0_0002),
        Bitmap::white(1728, 2292).unwrap(),
    ];
    let file_bytes = tiff::write_mmr(&pages, Resolution::FINE).unwrap();
    let read_back = tiff::read(&file_bytes).unwrap();
    let directory = scratch("pdf-own-writer");
    let file = directory.join("fax.pdf");
    std::fs::write(&file, pdf::to_pdf(&read_back).unwrap()).unwrap();
    let decoded = decode_every_page(&directory, &file, 3, 1728, 2292, 196);
    assert_eq!(decoded.len(), 9, "three decoders, three pages");
    for (decoder, index, width, height, hash) in decoded {
        assert_eq!(
            (width, height),
            (1728, 2292),
            "page {index} {decoder}: size"
        );
        assert_eq!(
            hash,
            sha256(pages[index].packed()),
            "page {index} {decoder}: pixels"
        );
    }
}
