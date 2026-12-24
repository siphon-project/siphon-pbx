#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use crate::fax::tiff::{Rational, ResolutionUnit};

const DATA: &[u8] = &[0x01, 0x80, 0xFF, 0x00, 0x0F];

fn page(
    compression: Compression,
    width: u32,
    length: u32,
    x_dpi: u32,
    y_dpi: u32,
) -> Page<'static> {
    Page {
        width,
        length,
        compression,
        byte_aligned: false,
        reversed_bits: false,
        x_resolution: Rational {
            numerator: x_dpi,
            denominator: 1,
        },
        y_resolution: Rational {
            numerator: y_dpi,
            denominator: 1,
        },
        unit: ResolutionUnit::Inch,
        data: DATA,
    }
}

fn fine() -> Page<'static> {
    page(Compression::Mmr, 1728, 2292, 204, 196)
}

fn text(pdf: &[u8]) -> String {
    String::from_utf8_lossy(pdf).into_owned()
}

/// The body of object `number`, between `N 0 obj\n` and `\nendobj`.
fn object(pdf: &[u8], number: usize) -> Vec<u8> {
    let header = format!("{number} 0 obj\n");
    let start = find(pdf, header.as_bytes()).expect("object present") + header.len();
    let end = start + find(&pdf[start..], b"\nendobj").expect("object ends");
    pdf[start..end].to_vec()
}

/// The data of the stream in object `number`, its length taken from its `/Length`.
fn stream_data(pdf: &[u8], number: usize) -> Vec<u8> {
    let body = object(pdf, number);
    let dictionary = text(&body[..find(&body, b"\nstream\n").unwrap()]);
    let length: usize = dictionary
        .rsplit("/Length ")
        .next()
        .unwrap()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let start = find(&body, b"\nstream\n").unwrap() + b"\nstream\n".len();
    assert_eq!(
        &body[start + length..],
        b"\nendstream",
        "object {number}: /Length matches its data"
    );
    body[start..start + length].to_vec()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
fn no_pages_is_refused() {
    assert_eq!(to_pdf(&[]), Err(PdfError::NoPages));
}

#[test]
fn more_than_the_page_cap_is_refused_and_the_cap_itself_is_not() {
    let pages = vec![fine(); MAX_PAGES + 1];
    assert_eq!(to_pdf(&pages), Err(PdfError::TooManyPages));
    assert!(
        to_pdf(&pages[..MAX_PAGES]).is_ok(),
        "positive control: exactly the cap"
    );
}

#[test]
fn a_page_without_a_usable_resolution_is_refused() {
    // The reader refuses a zero resolution, but `Page` is public and can be built by hand.
    let mut broken = fine();
    broken.y_resolution.denominator = 0;
    assert_eq!(to_pdf(&[broken]), Err(PdfError::Resolution));
    let mut zero = fine();
    zero.x_resolution.numerator = 0;
    assert_eq!(to_pdf(&[zero]), Err(PdfError::Resolution));
    assert!(
        to_pdf(&[fine()]).is_ok(),
        "positive control: the same page, sound"
    );
}

#[test]
fn the_cross_reference_table_locates_every_object_and_itself() {
    let pdf = to_pdf(&[fine(), page(Compression::Mh, 1728, 1146, 204, 98)]).unwrap();
    let body = text(&pdf);
    let startxref: usize = body
        .rsplit("startxref\n")
        .next()
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(pdf[startxref..].starts_with(b"xref\n0 9\n0000000000 65535 f \n"));
    // Sliced from the bytes: the lossy text replaces the binary marker on line two and shifts offsets.
    let table = text(&pdf[startxref + "xref\n0 9\n".len()..]);
    let entries: Vec<&str> = table.split('\n').skip(1).take(8).collect();
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(
            entry.len(),
            19,
            "entry {index} plus its newline is 20 bytes"
        );
        let offset: usize = entry[..10].parse().unwrap();
        let header = format!("{} 0 obj\n", index + 1);
        assert!(
            pdf[offset..].starts_with(header.as_bytes()),
            "entry {} points at its object",
            index + 1
        );
    }
    assert!(body.contains("trailer\n<< /Size 9 /Root 1 0 R >>"));
    assert!(body.ends_with("%%EOF\n"));
}

#[test]
fn pages_appear_in_order_in_the_page_tree() {
    let pdf = to_pdf(&[fine(), fine(), fine()]).unwrap();
    assert_eq!(
        text(&object(&pdf, 2)),
        "<< /Type /Pages /Kids [3 0 R 6 0 R 9 0 R] /Count 3 >>"
    );
    for page_object in [3, 6, 9] {
        let body = text(&object(&pdf, page_object));
        assert!(body.starts_with("<< /Type /Page /Parent 2 0 R"), "{body}");
        assert!(
            body.contains(&format!("/Im0 {} 0 R", page_object + 1)),
            "{body}"
        );
        assert!(
            body.contains(&format!("/Contents {} 0 R", page_object + 2)),
            "{body}"
        );
    }
}

#[test]
fn a_standard_page_is_as_tall_as_a_fine_one() {
    // 2292 fine lines and 1146 standard lines are both an A4 page's height: 11.69 inches.
    for (lines, y_dpi) in [(2292, 196), (1146, 98)] {
        let pdf = to_pdf(&[page(Compression::Mmr, 1728, lines, 204, y_dpi)]).unwrap();
        let body = text(&object(&pdf, 3));
        assert!(
            body.contains("/MediaBox [0 0 609.882352 841.959183]"),
            "{lines} lines at {y_dpi} dpi: {body}"
        );
        assert_eq!(
            text(&stream_data(&pdf, 5)),
            "q 609.882352 0 0 841.959183 0 0 cm /Im0 Do Q",
            "the image fills the page"
        );
    }
}

#[test]
fn a_resolution_in_centimetres_is_converted_to_points() {
    // 8 dots per millimetre is 80 per centimetre, 203.2 per inch: 1728 dots is 8.5039 inches.
    let mut metric = fine();
    metric.unit = ResolutionUnit::Centimetre;
    metric.x_resolution = Rational {
        numerator: 80,
        denominator: 1,
    };
    metric.y_resolution = Rational {
        numerator: 385,
        denominator: 5,
    };
    let pdf = to_pdf(&[metric]).unwrap();
    // 1728 / 203.2 * 72 = 612.2834645...; 2292 / 195.58 * 72 = 843.7672563..., each rounded down.
    assert!(
        text(&object(&pdf, 3)).contains("/MediaBox [0 0 612.283464 843.767256]"),
        "{}",
        text(&object(&pdf, 3))
    );
}

#[test]
fn each_coding_is_described_by_its_own_decode_parameters() {
    for (compression, k, end_of_line) in [
        (Compression::Mmr, -1, false),
        (Compression::Mh, 0, true),
        (Compression::Mr, 1, true),
    ] {
        for byte_aligned in [false, true] {
            let mut coded = page(compression, 1728, 1146, 204, 98);
            coded.byte_aligned = byte_aligned;
            let pdf = to_pdf(&[coded]).unwrap();
            let image = text(&object(&pdf, 4));
            let expected = format!(
                "/DecodeParms << /K {k} /Columns 1728 /Rows 1146 /BlackIs1 false /EndOfLine {end_of_line} \
                 /EncodedByteAlign {byte_aligned} /EndOfBlock false >>"
            );
            assert!(image.contains(&expected), "{compression:?}: {image}");
            assert!(
                image.contains(
                    "/Width 1728 /Height 1146 /ColorSpace /DeviceGray /BitsPerComponent 1"
                )
            );
            assert!(image.contains("/Filter /CCITTFaxDecode"));
        }
    }
}

#[test]
fn the_strip_is_carried_unchanged() {
    let pdf = to_pdf(&[fine()]).unwrap();
    assert_eq!(stream_data(&pdf, 4), DATA);
}

#[test]
fn a_least_significant_bit_first_strip_is_reversed_into_reading_order() {
    let mut reversed = fine();
    reversed.reversed_bits = true;
    let pdf = to_pdf(&[reversed]).unwrap();
    assert_eq!(stream_data(&pdf, 4), [0x80, 0x01, 0xFF, 0x00, 0xF0]);
}

#[test]
fn the_same_pages_always_give_the_same_bytes_and_no_date() {
    let pages = [fine(), page(Compression::Mr, 1728, 2292, 204, 196)];
    let first = to_pdf(&pages).unwrap();
    assert_eq!(first, to_pdf(&pages).unwrap());
    let body = text(&first);
    for absent in ["/CreationDate", "/ModDate", "/ID", "/Producer", "/Info"] {
        assert!(!body.contains(absent), "{absent} present");
    }
}

#[test]
fn numbers_are_written_as_plain_pdf_reals_rounded_down() {
    assert_eq!(number(72.0), "72");
    assert_eq!(number(0.5), "0.5");
    assert_eq!(number(609.882_352_941), "609.882352");
    assert_eq!(number(1_000.000_000_1), "1000");
    // Down, not to nearest: a page must never come out larger than its pixels.
    assert_eq!(number(0.999_999_9), "0.999999");
}

#[test]
fn a_page_without_pixels_or_over_the_caps_is_refused() {
    let mut empty = fine();
    empty.width = 0;
    assert_eq!(to_pdf(&[empty]), Err(PdfError::PageSize));
    let mut no_lines = fine();
    no_lines.length = 0;
    assert_eq!(to_pdf(&[no_lines]), Err(PdfError::PageSize));
    // MAX_WIDTH pixels at 2000 dpi is still a valid PDF size, so only the cap refuses one more.
    let mut wide = page(Compression::Mmr, MAX_WIDTH + 1, 2292, 2000, 196);
    assert_eq!(to_pdf(&[wide.clone()]), Err(PdfError::PageSize));
    wide.width = MAX_WIDTH;
    assert!(to_pdf(&[wide]).is_ok(), "positive control: exactly the cap");
}

#[test]
fn a_page_too_small_to_have_a_size_is_refused() {
    // One pixel at 204 dpi is 0.35 points, below the 3 points a side PDF readers must take.
    assert_eq!(
        to_pdf(&[page(Compression::Mmr, 1, 2292, 204, 196)]),
        Err(PdfError::PageSize)
    );
    // Nine pixels is 3.18 points.
    assert!(
        to_pdf(&[page(Compression::Mmr, 9, 2292, 204, 196)]).is_ok(),
        "positive control: just over the smallest side"
    );
}

#[test]
fn a_page_longer_than_a_pdf_page_may_be_is_refused() {
    // The tallest page the bitmap allows, at standard resolution, is 334 inches: 24 076 points.
    assert_eq!(
        to_pdf(&[page(Compression::Mmr, 1728, MAX_HEIGHT, 204, 98)]),
        Err(PdfError::PageSize)
    );
    // The same lines at fine resolution are 12 038 points, inside the 14 400 limit.
    assert!(
        to_pdf(&[page(Compression::Mmr, 1728, MAX_HEIGHT, 204, 196)]).is_ok(),
        "positive control: the same page at fine resolution"
    );
}

#[test]
fn a_document_past_ten_digit_offsets_is_refused_before_it_is_built() {
    // 500 pages of 20 MB is 10 GB: past the largest offset a cross-reference entry can hold. The refusal
    // comes from adding up lengths, so nothing of that size is allocated.
    let strip = vec![0_u8; 20_000_000];
    let mut large = fine();
    large.data = &strip;
    let pages = vec![large; MAX_PAGES];
    assert_eq!(to_pdf(&pages), Err(PdfError::TooLarge));
    assert!(
        to_pdf(&pages[..2]).is_ok(),
        "positive control: the same strip on two pages"
    );
}
