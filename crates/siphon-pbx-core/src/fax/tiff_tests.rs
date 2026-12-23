//! The reader against Ghostscript's TIFF (`tests/fixtures/fax`, see its README), and against those same
//! files with one defect patched in. Each defect has its positive control beside it: the unpatched file
//! parses, so a refusal is the defect's doing and not the reader refusing everything.
//!
//! The pixels inside the pages are checked by independent decoders in `tests/fax_tiff_decoders.rs`.

use super::*;

const G4_FINE: &[u8] = include_bytes!("../../tests/fixtures/fax/g4-fine.tif");
const G4_FILLORDER2: &[u8] = include_bytes!("../../tests/fixtures/fax/g4-fine-fillorder2.tif");
const G3_MH_STANDARD: &[u8] = include_bytes!("../../tests/fixtures/fax/g3-mh-standard.tif");
const G3_MR_FINE: &[u8] = include_bytes!("../../tests/fixtures/fax/g3-mr-fine.tif");

// Little-endian helpers for patching the fixtures, which Ghostscript writes little-endian.
fn le16(bytes: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn le32(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn first_ifd(bytes: &[u8]) -> usize {
    le32(bytes, 4)
}

/// Where the offset of the IFD after the one at `ifd` is stored.
fn next_link(bytes: &[u8], ifd: usize) -> usize {
    ifd + 2 + 12 * le16(bytes, ifd)
}

/// The position of the 12-byte entry for `tag` in the IFD at `ifd`.
fn entry(bytes: &[u8], ifd: usize, tag: u16) -> usize {
    (0..le16(bytes, ifd))
        .map(|index| ifd + 2 + 12 * index)
        .find(|&at| le16(bytes, at) == usize::from(tag))
        .unwrap_or_else(|| panic!("tag {tag} not in the IFD at {ifd}"))
}

/// The fixture with the inline value of `tag` on the first page set to `value`.
fn with_value(tag: u16, value: u32) -> Vec<u8> {
    let mut bytes = G4_FINE.to_vec();
    let at = entry(&bytes, first_ifd(&bytes), tag);
    put32(&mut bytes, at + 8, value);
    bytes
}

#[test]
fn a_ghostscript_t6_file_reads_as_two_fine_pages() {
    let pages = read(G4_FINE).unwrap();
    assert_eq!(pages.len(), 2);
    let ifd = first_ifd(G4_FINE);
    for page in &pages {
        assert_eq!((page.width, page.length), (1728, 2292));
        assert_eq!(page.compression, Compression::Mmr);
        assert!(!page.byte_aligned);
        assert!(!page.reversed_bits);
        assert_eq!(page.unit, ResolutionUnit::Inch);
        assert_eq!(page.dots_per_inch(), (204.0, 196.0));
    }
    // The first page's data is exactly the strip the file names, read here without the reader.
    let offset = le32(G4_FINE, entry(G4_FINE, ifd, 273) + 8);
    let length = le32(G4_FINE, entry(G4_FINE, ifd, 279) + 8);
    assert_eq!(pages[0].data, &G4_FINE[offset..offset + length]);
}

#[test]
fn a_ghostscript_one_dimensional_file_reads_as_standard_byte_aligned_mh() {
    let pages = read(G3_MH_STANDARD).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!((pages[0].width, pages[0].length), (1728, 1146));
    assert_eq!(pages[0].compression, Compression::Mh);
    assert!(pages[0].byte_aligned);
    assert_eq!(pages[0].dots_per_inch(), (204.0, 98.0));
}

#[test]
fn a_ghostscript_two_dimensional_file_reads_as_byte_aligned_mr() {
    let pages = read(G3_MR_FINE).unwrap();
    assert_eq!(pages[0].compression, Compression::Mr);
    assert!(pages[0].byte_aligned);
}

#[test]
fn fill_order_two_is_reported_so_the_bits_can_be_reversed() {
    let pages = read(G4_FILLORDER2).unwrap();
    assert!(pages[0].reversed_bits);
    // The same image coded MSB first, so the two strips are bit reversals of each other.
    let plain = read(G4_FINE).unwrap();
    let reversed: Vec<u8> = pages[0]
        .data
        .iter()
        .map(|byte| byte.reverse_bits())
        .collect();
    assert_eq!(reversed, plain[0].data);
}

#[test]
fn our_writer_reads_back_with_its_profile_and_its_t6_data() {
    let mut first = Bitmap::white(1728, 40).unwrap();
    first.set(100, 10, true);
    let second = Bitmap::white(1728, 20).unwrap();
    let file = write_mmr(&[first.clone(), second.clone()], Resolution::FINE).unwrap();
    let pages = read(&file).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].data, t6::encode(&first).as_slice());
    assert_eq!(pages[1].data, t6::encode(&second).as_slice());
    assert_eq!((pages[1].width, pages[1].length), (1728, 20));
    assert_eq!(pages[0].compression, Compression::Mmr);
    assert_eq!(pages[0].dots_per_inch(), (204.0, 196.0));
    let ifd = first_ifd(&file);
    assert_eq!(ifd % 2, 0, "an IFD starts on a word boundary");
    assert_eq!(
        le32(&file, entry(&file, ifd, 297) + 8),
        2 << 16,
        "PageNumber 0 of 2"
    );
}

#[test]
fn the_writer_refuses_no_pages_and_a_zero_resolution() {
    assert_eq!(write_mmr(&[], Resolution::FINE), Err(TiffError::NoPages));
    let page = Bitmap::white(8, 1).unwrap();
    assert!(write_mmr(std::slice::from_ref(&page), Resolution::STANDARD).is_ok());
    assert_eq!(
        write_mmr(
            &[page],
            Resolution {
                x_dpi: 0,
                y_dpi: 98
            }
        ),
        Err(TiffError::Invalid("resolution"))
    );
}

#[test]
fn something_that_is_not_a_tiff_is_refused() {
    assert!(read(G4_FINE).is_ok());
    assert_eq!(read(b"%PDF-1.4"), Err(TiffError::NotTiff));
    assert_eq!(read(b""), Err(TiffError::NotTiff));
    let mut wrong_version = G4_FINE.to_vec();
    wrong_version[2] = 41;
    assert_eq!(read(&wrong_version), Err(TiffError::NotTiff));
    let mut big = G4_FINE.to_vec();
    big[2] = 43;
    assert_eq!(read(&big), Err(TiffError::BigTiff));
}

#[test]
fn a_file_cut_short_is_refused_at_every_length() {
    assert!(read(G4_FINE).is_ok());
    // Every prefix fails cleanly, none panics, none reads as a complete file.
    for length in 0..G4_FINE.len() {
        assert!(
            read(&G4_FINE[..length]).is_err(),
            "a {length}-byte prefix was accepted"
        );
    }
}

#[test]
fn an_ifd_chain_that_loops_is_refused() {
    assert!(
        read(G4_FINE).is_ok(),
        "positive control: the unpatched file reads"
    );
    let mut bytes = G4_FINE.to_vec();
    let first = first_ifd(&bytes);
    let second = le32(&bytes, next_link(&bytes, first));
    let link = next_link(&bytes, second);
    assert_eq!(le32(&bytes, link), 0, "the second page is the last");
    put32(&mut bytes, link, first as u32);
    assert_eq!(read(&bytes), Err(TiffError::Loop));
}

#[test]
fn a_page_count_over_the_cap_is_refused_beside_one_at_the_cap() {
    let page = Bitmap::white(8, 1).unwrap();
    let at_cap = write_mmr(&vec![page.clone(); MAX_PAGES], Resolution::FINE).unwrap();
    assert_eq!(read(&at_cap).unwrap().len(), MAX_PAGES);
    assert_eq!(
        write_mmr(&vec![page; MAX_PAGES + 1], Resolution::FINE),
        Err(TiffError::TooManyPages)
    );
    // A file one past the cap: a copy of the last IFD appended and linked after it. Its value offsets
    // are absolute, so the copy is a valid page.
    let mut bytes = at_cap.clone();
    let mut last = first_ifd(&bytes);
    while le32(&bytes, next_link(&bytes, last)) != 0 {
        last = le32(&bytes, next_link(&bytes, last));
    }
    let size = 2 + 12 * le16(&bytes, last) + 4;
    let copy = bytes.len();
    let ifd: Vec<u8> = bytes[last..last + size].to_vec();
    bytes.extend_from_slice(&ifd);
    let link = next_link(&bytes, last);
    put32(&mut bytes, link, copy as u32);
    assert_eq!(read(&bytes), Err(TiffError::TooManyPages));
}

#[test]
fn a_file_whose_first_page_offset_is_zero_has_no_pages() {
    assert!(
        read(G4_FINE).is_ok(),
        "positive control: the unpatched file reads"
    );
    let mut bytes = G4_FINE.to_vec();
    put32(&mut bytes, 4, 0);
    assert_eq!(read(&bytes), Err(TiffError::NoPages));
}

#[test]
fn a_page_in_two_strips_is_refused() {
    assert!(
        read(G4_FINE).is_ok(),
        "positive control: the unpatched file reads"
    );
    let mut bytes = G4_FINE.to_vec();
    let at = entry(&bytes, first_ifd(&bytes), 273);
    put32(&mut bytes, at + 4, 2);
    assert_eq!(
        read(&bytes),
        Err(TiffError::Unsupported {
            tag: "StripOffsets",
            value: 2
        })
    );
    // RowsPerStrip shorter than the page says the same thing.
    assert_eq!(
        read(&with_value(278, 1000)),
        Err(TiffError::Unsupported {
            tag: "RowsPerStrip",
            value: 1000
        })
    );
}

#[test]
fn values_a_fax_page_never_holds_are_refused() {
    // The positive control: the fixture as Ghostscript wrote it, every one of these tags at its fax value.
    assert!(read(G4_FINE).is_ok());
    for (tag, value, name) in [
        (262, 1, "PhotometricInterpretation"),
        (258, 8, "BitsPerSample"),
        (277, 3, "SamplesPerPixel"),
        (259, 5, "Compression"),
        (266, 3, "FillOrder"),
        (293, 2, "T6Options"),
        (296, 1, "ResolutionUnit"),
        (274, 3, "Orientation"),
    ] {
        assert_eq!(
            read(&with_value(tag, value)),
            Err(TiffError::Unsupported { tag: name, value }),
            "{name} {value}"
        );
    }
}

#[test]
fn uncompressed_mode_in_t4_options_is_refused() {
    assert!(
        read(G3_MH_STANDARD).is_ok(),
        "positive control: the unpatched file reads"
    );
    let mut bytes = G3_MH_STANDARD.to_vec();
    let at = entry(&bytes, first_ifd(&bytes), 292);
    put32(&mut bytes, at + 8, 0b110);
    assert_eq!(
        read(&bytes),
        Err(TiffError::Unsupported {
            tag: "T4Options",
            value: 0b110
        })
    );
}

#[test]
fn a_page_of_zero_or_oversized_dimensions_is_refused() {
    assert!(
        read(G4_FINE).is_ok(),
        "positive control: the unpatched file reads"
    );
    assert_eq!(
        read(&with_value(256, 0)),
        Err(TiffError::Invalid("page size"))
    );
    assert_eq!(
        read(&with_value(257, MAX_HEIGHT + 1)),
        Err(TiffError::Invalid("page size"))
    );
}

#[test]
fn a_strip_outside_the_file_or_empty_is_refused() {
    assert!(
        read(G4_FINE).is_ok(),
        "positive control: the unpatched file reads"
    );
    assert_eq!(
        read(&with_value(273, G4_FINE.len() as u32)),
        Err(TiffError::Truncated("a page's data"))
    );
    assert_eq!(
        read(&with_value(279, 0)),
        Err(TiffError::Invalid("an empty strip"))
    );
}

#[test]
fn a_missing_or_zero_resolution_is_refused() {
    assert!(
        read(G4_FINE).is_ok(),
        "positive control: the unpatched file reads"
    );
    let mut bytes = G4_FINE.to_vec();
    let at = entry(&bytes, first_ifd(&bytes), 282);
    bytes[at..at + 2].copy_from_slice(&999_u16.to_le_bytes());
    assert_eq!(read(&bytes), Err(TiffError::Missing("XResolution")));

    let mut bytes = G4_FINE.to_vec();
    let at = entry(&bytes, first_ifd(&bytes), 283);
    let value = le32(&bytes, at + 8);
    put32(&mut bytes, value, 0);
    assert_eq!(read(&bytes), Err(TiffError::Invalid("resolution")));
}

#[test]
fn a_big_endian_file_reads_the_same_pages() {
    // Rewrite our writer's little-endian output field by field as big-endian, then read both.
    let mut page = Bitmap::white(64, 4).unwrap();
    page.set(3, 1, true);
    let little = write_mmr(std::slice::from_ref(&page), Resolution::FINE).unwrap();
    let mut big = little.clone();
    big[0..4].copy_from_slice(b"MM\0*");
    let swap32 = |bytes: &mut Vec<u8>, at: usize| bytes[at..at + 4].reverse();
    swap32(&mut big, 4);
    let ifd = first_ifd(&little);
    let count = le16(&little, ifd);
    big[ifd..ifd + 2].reverse();
    for index in 0..count {
        let at = ifd + 2 + 12 * index;
        big[at..at + 2].reverse();
        big[at + 2..at + 4].reverse();
        swap32(&mut big, at + 4);
        let kind = le16(&little, at + 2);
        let values = le32(&little, at + 4);
        match (kind, values) {
            (3, 1) => big[at + 8..at + 10].reverse(),
            (3, 2) => {
                big[at + 8..at + 10].reverse();
                big[at + 10..at + 12].reverse();
            }
            (4, 1) | (5, 1) => swap32(&mut big, at + 8),
            other => panic!("unexpected entry shape {other:?}"),
        }
        if kind == 5 {
            let rational = le32(&little, at + 8);
            swap32(&mut big, rational);
            swap32(&mut big, rational + 4);
        }
    }
    swap32(&mut big, next_link(&little, ifd));
    let pages = read(&big).unwrap();
    assert_eq!(pages, read(&little).unwrap());
}
