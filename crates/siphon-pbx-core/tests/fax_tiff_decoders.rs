//! The TIFF reader and writer, checked by implementations that share none of their code.
//!
//! - **Reader:** every page of Ghostscript's fixtures (T.6, T.4 1D and 2D, `FillOrder` 2, fine and
//!   standard) is handed, as the reader extracted it, to poppler and to MuPDF. Their decoded pixels must
//!   hash to Ghostscript's own rendering of the same page (`tests/fixtures/fax/README.md`). So the reader
//!   found the right bytes and reported the right parameters, judged by three outside implementations.
//! - **Writer:** MuPDF opens our TIFF as an image document and must render exactly the pages we wrote.

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "support/pdf_tools.rs"]
mod pdf_tools;

use pdf_tools::{
    Pbm, busy_page, ccitt_pdf_aligned, mupdf_render, poppler_image, read_pbm, run, scratch,
};
use siphon_pbx_core::fax::Bitmap;
use siphon_pbx_core::fax::tiff::{self, Compression, Resolution};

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

/// Read `fixture`, wrap each page's strip as the reader describes it, and require both decoders to
/// produce Ghostscript's pixels for that page.
fn assert_pages_decode_to(fixture: &str, expected: [&str; 2]) {
    let path = format!(
        "{}/tests/fixtures/fax/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(&path).unwrap();
    let pages = tiff::read(&bytes).unwrap();
    assert_eq!(pages.len(), expected.len(), "{fixture}: pages");
    for (number, (page, hash)) in pages.iter().zip(expected).enumerate() {
        // CCITTFaxDecode reads most significant bit first.
        let data: Vec<u8> = if page.reversed_bits {
            page.data.iter().map(|byte| byte.reverse_bits()).collect()
        } else {
            page.data.to_vec()
        };
        let k = match page.compression {
            Compression::Mh => 0,
            Compression::Mr => 1,
            Compression::Mmr => -1,
        };
        let directory = scratch(&format!("tiff-{fixture}-{number}"));
        let pdf = directory.join("page.pdf");
        std::fs::write(
            &pdf,
            ccitt_pdf_aligned(&data, page.width, page.length, k, page.byte_aligned),
        )
        .unwrap();
        for (decoder, decoded) in [
            ("poppler", poppler_image(&directory, &pdf)),
            ("mupdf", mupdf_render(&directory, &pdf)),
        ] {
            assert_eq!(
                (decoded.width, decoded.height),
                (page.width, page.length),
                "{fixture} page {number} {decoder}: size"
            );
            assert_eq!(
                sha256(&decoded.rows),
                hash,
                "{fixture} page {number} {decoder}: pixels"
            );
        }
    }
}

#[test]
fn ghostscript_t6_pages_decode_to_ghostscripts_own_pixels() {
    assert_pages_decode_to("g4-fine.tif", FINE);
}

#[test]
fn ghostscript_t6_pages_in_fill_order_two_decode_to_the_same_pixels() {
    assert_pages_decode_to("g4-fine-fillorder2.tif", FINE);
}

#[test]
fn ghostscript_one_dimensional_standard_pages_decode_to_ghostscripts_own_pixels() {
    assert_pages_decode_to("g3-mh-standard.tif", STANDARD);
}

#[test]
fn ghostscript_two_dimensional_fine_pages_decode_to_ghostscripts_own_pixels() {
    assert_pages_decode_to("g3-mr-fine.tif", FINE);
}

/// The positive control for the hash comparison: a different page's hash must not match.
#[test]
fn the_hash_comparison_tells_pages_apart() {
    assert_ne!(FINE[0], FINE[1]);
    let bytes = std::fs::read(format!(
        "{}/tests/fixtures/fax/g4-fine.tif",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let pages = tiff::read(&bytes).unwrap();
    let directory = scratch("tiff-control");
    let pdf = directory.join("page.pdf");
    std::fs::write(
        &pdf,
        ccitt_pdf_aligned(pages[1].data, pages[1].width, pages[1].length, -1, false),
    )
    .unwrap();
    assert_ne!(sha256(&poppler_image(&directory, &pdf).rows), FINE[0]);
}

/// Render page `number` (1-based) of a TIFF with MuPDF at `dpi`, anti-aliasing off. At the file's own
/// square resolution one pixel of the image is one pixel of the render.
fn mupdf_tiff_page(
    directory: &std::path::Path,
    file: &std::path::Path,
    number: usize,
    dpi: u32,
) -> Pbm {
    let output = directory.join(format!("page-{number}.pbm"));
    run(
        "mutool",
        &[
            "draw",
            "-q",
            "-A",
            "0",
            "-r",
            &dpi.to_string(),
            "-o",
            output.to_str().unwrap(),
            file.to_str().unwrap(),
            &number.to_string(),
        ],
    );
    read_pbm(&output)
}

#[test]
fn mupdf_reads_every_page_of_our_tiff_pixel_exact() {
    pdf_tools::require("mutool");
    let pages = [
        busy_page(1728, 300, 0x71ff_0001),
        busy_page(1728, 120, 0x71ff_0002),
        Bitmap::white(1728, 50).unwrap(),
    ];
    // A square resolution, so MuPDF maps image pixels one to one at that dpi.
    let resolution = Resolution {
        x_dpi: 200,
        y_dpi: 200,
    };
    let directory = scratch("tiff-writer");
    let file = directory.join("fax.tif");
    std::fs::write(&file, tiff::write_mmr(&pages, resolution).unwrap()).unwrap();
    for (index, page) in pages.iter().enumerate() {
        let decoded = mupdf_tiff_page(&directory, &file, index + 1, 200);
        assert_eq!(
            (decoded.width, decoded.height),
            (page.width(), page.height()),
            "page {index}: size"
        );
        assert!(decoded.rows == page.packed(), "page {index}: pixels differ");
    }
}

#[test]
fn mupdf_sizes_our_fine_tiff_from_its_non_square_resolution() {
    pdf_tools::require("mutool");
    // 1728 x 2292 at 204 x 196 dpi is an A4 page: 8.47 x 11.69 inches. Rendered at 72 dpi it must come out
    // about 610 x 842, which it only does if MuPDF read both resolutions as we wrote them.
    let page = Bitmap::white(1728, 2292).unwrap();
    let directory = scratch("tiff-fine-size");
    let file = directory.join("fax.tif");
    std::fs::write(&file, tiff::write_mmr(&[page], Resolution::FINE).unwrap()).unwrap();
    let decoded = mupdf_tiff_page(&directory, &file, 1, 72);
    let expected = (1728.0 / 204.0 * 72.0, 2292.0 / 196.0 * 72.0);
    assert!(
        (f64::from(decoded.width) - expected.0).abs() <= 1.0
            && (f64::from(decoded.height) - expected.1).abs() <= 1.0,
        "rendered {}x{}, expected about {:.0}x{:.0}",
        decoded.width,
        decoded.height,
        expected.0,
        expected.1
    );
}
