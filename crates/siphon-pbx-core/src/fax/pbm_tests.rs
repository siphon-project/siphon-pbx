#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;

fn image(header: &str, raster: &[u8]) -> Vec<u8> {
    let mut bytes = header.as_bytes().to_vec();
    bytes.extend_from_slice(raster);
    bytes
}

#[test]
fn one_image_reads_to_its_pixels() {
    // 10 x 2: row 0 is black at x 0 and x 9; row 1 is all black.
    let pages = parse_all(&image("P4\n10 2\n", &[0x80, 0x40, 0xFF, 0xC0])).unwrap();
    assert_eq!(pages.len(), 1);
    let page = &pages[0];
    assert_eq!((page.width(), page.height()), (10, 2));
    let row0: Vec<bool> = (0..10).map(|x| page.is_black(x, 0)).collect();
    assert_eq!(
        row0,
        [
            true, false, false, false, false, false, false, false, false, true
        ]
    );
    assert!((0..10).all(|x| page.is_black(x, 1)));
}

#[test]
fn padding_bits_are_not_pixels() {
    // poppler writes the bits that pad a row to a byte as 1; they must not become ink.
    let pages = parse_all(&image("P4\n3 1\n", &[0xFF])).unwrap();
    assert_eq!(pages[0].packed(), [0xE0]);
}

#[test]
fn images_one_after_another_are_read_in_order() {
    let mut bytes = image("P4\n8 1\n", &[0xF0]);
    bytes.extend(image("P4 8 2\n", &[0x0F, 0x01]));
    let pages = parse_all(&bytes).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].packed(), [0xF0]);
    assert_eq!(
        (pages[1].height(), pages[1].packed()),
        (2, &[0x0F, 0x01][..])
    );
}

#[test]
fn comments_and_spacing_in_the_header_are_allowed() {
    let pages = parse_all(&image("P4\n# made by a test\n8  # width\n\t1\n", &[0xAA])).unwrap();
    assert_eq!(pages[0].packed(), [0xAA]);
}

#[test]
fn the_raster_starts_after_exactly_one_whitespace_byte() {
    // A raster that begins with a byte that looks like whitespace (0x0A) is data, not header.
    let pages = parse_all(&image("P4\n8 2\n", &[0x0A, 0x20])).unwrap();
    assert_eq!(pages[0].packed(), [0x0A, 0x20]);
}

#[test]
fn malformed_input_is_refused_and_the_sound_form_is_not() {
    assert_eq!(parse_all(b""), Err(PbmError::Empty));
    assert_eq!(parse_all(b"P1\n8 1\n0"), Err(PbmError::NotPbm), "plain PBM");
    assert_eq!(parse_all(b"P5\n8 1\n255\n\0"), Err(PbmError::NotPbm), "PGM");
    assert_eq!(parse_all(b"P4\n8"), Err(PbmError::Header));
    assert_eq!(parse_all(b"P4\nx 1\n\0"), Err(PbmError::Header));
    assert_eq!(
        parse_all(b"P4\n8 1"),
        Err(PbmError::Header),
        "no byte after the height"
    );
    assert_eq!(parse_all(b"P4\n16 2\n\0\0\0"), Err(PbmError::Truncated));
    assert!(
        parse_all(b"P4\n16 2\n\0\0\0\0").is_ok(),
        "positive control: the whole raster"
    );
    let mut trailing = image("P4\n8 1\n", &[0]);
    trailing.extend_from_slice(b"junk");
    assert_eq!(
        parse_all(&trailing),
        Err(PbmError::NotPbm),
        "something after the image"
    );
}

#[test]
fn a_size_outside_the_caps_is_refused_before_allocating() {
    assert!(matches!(
        parse_all(b"P4\n0 1\n"),
        Err(PbmError::Size { .. })
    ));
    assert!(matches!(
        parse_all(b"P4\n1 0\n"),
        Err(PbmError::Size { .. })
    ));
    let wide = format!("P4\n{} 1\n", MAX_WIDTH + 1);
    assert!(matches!(
        parse_all(wide.as_bytes()),
        Err(PbmError::Size { .. })
    ));
    let tall = format!("P4\n1 {}\n", MAX_HEIGHT + 1);
    assert!(matches!(
        parse_all(tall.as_bytes()),
        Err(PbmError::Size { .. })
    ));
    assert!(matches!(
        parse_all(b"P4\n99999999999999999999999 1\n"),
        Err(PbmError::Size { .. })
    ));
    // The caps themselves are accepted (and the raster then has to be there).
    let at_cap = format!("P4\n{MAX_WIDTH} 1\n");
    let mut bytes = at_cap.into_bytes();
    bytes.resize(bytes.len() + (MAX_WIDTH / 8) as usize, 0);
    assert!(
        parse_all(&bytes).is_ok(),
        "positive control: exactly the width cap"
    );
}

#[test]
fn more_than_the_page_cap_is_refused() {
    let one = image("P4\n8 1\n", &[0]);
    let at_cap = one.repeat(MAX_PAGES);
    assert_eq!(parse_all(&at_cap).unwrap().len(), MAX_PAGES);
    let over = one.repeat(MAX_PAGES + 1);
    assert_eq!(parse_all(&over), Err(PbmError::TooManyPages));
}
