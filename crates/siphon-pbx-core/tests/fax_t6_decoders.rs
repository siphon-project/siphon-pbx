//! Our T.6 encoder, decoded by two implementations that share none of its code: poppler (`pdfimages`)
//! and MuPDF (`mutool draw`). A round trip through a decoder of our own would prove nothing, since a
//! shared misreading of the tables would pass it.
//!
//! The pass condition is pixel-exact: what each decoder hands back equals the bitmap we encoded.

#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "support/pdf_tools.rs"]
mod pdf_tools;

use pdf_tools::{Pbm, busy_page, ccitt_pdf, mupdf_render, poppler_image, scratch};
use siphon_pbx_core::fax::{Bitmap, t6};

fn assert_same(decoder: &str, decoded: &Pbm, page: &Bitmap) {
    assert_eq!(
        (decoded.width, decoded.height),
        (page.width(), page.height()),
        "{decoder}: dimensions"
    );
    if decoded.rows != page.packed() {
        let stride = page.stride();
        let first = decoded
            .rows
            .chunks(stride)
            .zip(page.packed().chunks(stride))
            .position(|(left, right)| left != right);
        panic!("{decoder}: pixels differ, first at row {first:?}");
    }
}

/// Encode `page`, wrap it, and require both decoders to hand back exactly its pixels.
fn assert_both_decoders_read(name: &str, page: &Bitmap) {
    let directory = scratch(name);
    let pdf = directory.join("page.pdf");
    std::fs::write(
        &pdf,
        ccitt_pdf(&t6::encode(page), page.width(), page.height(), -1),
    )
    .unwrap();
    assert_same("poppler pdfimages", &poppler_image(&directory, &pdf), page);
    assert_same("mupdf mutool draw", &mupdf_render(&directory, &pdf), page);
}

#[test]
fn a_busy_a4_fine_page_decodes_pixel_exact_in_poppler_and_mupdf() {
    assert_both_decoders_read("t6-a4-fine", &busy_page(1728, 2292, 0x5eed_0001));
}

#[test]
fn awkward_widths_decode_pixel_exact_in_poppler_and_mupdf() {
    for (width, seed) in [
        (1, 11),
        (7, 12),
        (9, 13),
        (63, 14),
        (64, 15),
        (65, 16),
        (2432, 17),
    ] {
        assert_both_decoders_read(&format!("t6-width-{width}"), &busy_page(width, 40, seed));
    }
}

#[test]
fn runs_past_1728_and_2560_decode_pixel_exact_in_poppler_and_mupdf() {
    // A mostly white wide page with isolated pixels far apart: white runs that need the extended make-up
    // codes and, past 2560, more than one of them.
    let mut page = Bitmap::white(5300, 6).unwrap();
    for (x, y) in [
        (1800, 0),
        (2600, 1),
        (5200, 2),
        (0, 3),
        (5299, 4),
        (2560, 5),
        (2561, 5),
    ] {
        page.set(x, y, true);
    }
    // And a long black run.
    for x in 100..5000 {
        page.set(x, 3, true);
    }
    assert_both_decoders_read("t6-long-runs", &page);
}

#[test]
fn all_white_and_all_black_pages_decode_pixel_exact_in_poppler_and_mupdf() {
    assert_both_decoders_read("t6-white", &Bitmap::white(1728, 10).unwrap());
    let black = Bitmap::from_packed(1728, 10, vec![0xFF; 216 * 10]).unwrap();
    assert_both_decoders_read("t6-black", &black);
}

/// The positive control for the comparison itself: a page whose encoding is damaged must NOT come back
/// identical, or the checks above would pass whatever we wrote.
#[test]
fn a_damaged_encoding_is_caught_by_the_comparison() {
    let page = busy_page(1728, 200, 0x5eed_0002);
    let mut encoded = t6::encode(&page);
    let middle = encoded.len() / 2;
    encoded[middle] ^= 0x5A;
    let directory = scratch("t6-damaged");
    let pdf = directory.join("page.pdf");
    std::fs::write(&pdf, ccitt_pdf(&encoded, page.width(), page.height(), -1)).unwrap();
    let decoded = mupdf_render(&directory, &pdf);
    assert_ne!(
        decoded.rows,
        page.packed(),
        "a damaged stream decoded to the original pixels"
    );
}
