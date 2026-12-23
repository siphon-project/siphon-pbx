//! Hand-worked T.6 vectors: each expected bit string is derived from the mode rules of T.6 §2.2 and the
//! T.4 tables, written out in the comment beside it. The independent decode (poppler and MuPDF) is in
//! `tests/fax_t6_decoders.rs`.

use super::*;

/// The bits of `bytes`, as a string, cut to `bits` long.
fn bit_string(bytes: &[u8], bits: usize) -> String {
    bytes
        .iter()
        .flat_map(|byte| {
            (0..8)
                .rev()
                .map(move |shift| if byte >> shift & 1 == 1 { '1' } else { '0' })
        })
        .take(bits)
        .collect()
}

/// The expected encoding: the line codes, then EOFB, then zero padding to a whole byte.
fn expect_page(lines: &str) -> (String, usize) {
    let body = format!("{lines}{eol}{eol}", eol = codes::EOL);
    let padded = body.len().div_ceil(8) * 8;
    (format!("{body:0<padded$}"), padded)
}

fn page(width: u32, rows: &[&str]) -> Bitmap {
    let mut bitmap = Bitmap::white(width, rows.len() as u32).unwrap();
    for (y, row) in rows.iter().enumerate() {
        for (x, pixel) in row.bytes().enumerate() {
            bitmap.set(x as u32, y as u32, pixel == b'#');
        }
    }
    bitmap
}

fn assert_encodes(bitmap: &Bitmap, lines: &str) {
    let (expected, bits) = expect_page(lines);
    let encoded = encode(bitmap);
    assert_eq!(encoded.len() * 8, bits, "byte length");
    assert_eq!(bit_string(&encoded, bits), expected);
}

#[test]
fn an_all_white_line_is_one_vertical_zero() {
    // a1 = b1 = width (no change on either line): V0 = "1".
    assert_encodes(&page(8, &["........"]), "1");
    // And as bytes: 1, EOL, EOL, padding -> 0x80 0x08 0x00 0x80.
    assert_eq!(
        encode(&page(8, &["........"])),
        vec![0x80, 0x08, 0x00, 0x80]
    );
}

#[test]
fn an_all_black_first_line_is_horizontal_white_zero_then_black_eight() {
    // a1 = 0, b1 = 8 (white reference): |a1 - b1| > 3 -> H, white 0 "00110101", black 8 "000101".
    assert_encodes(
        &page(8, &["########"]),
        "001 00110101 000101".replace(' ', "").as_str(),
    );
}

#[test]
fn a_line_identical_to_the_one_above_is_all_vertical_zero() {
    // Line 1: a1 = 2 vs b1 = 8 -> H white 2 "0111", black 3 "10"; a0 = 5, a1 = 8 = b1 -> V0.
    // Line 2: a1 = 2 = b1 -> V0; a1 = 5 = b1 (b1 = the change back to white) -> V0; a1 = 8 = b1 -> V0.
    let lines = ["0010111", "10", "1", "1", "1", "1"].concat();
    assert_encodes(&page(8, &["..###...", "..###..."]), &lines);
}

#[test]
fn a_change_within_three_pixels_of_the_reference_is_vertical() {
    // Line 1: H white 4 "1011", black 2 "11"; then a1 = 8 = b1 -> V0.
    // Line 2 "...###..": a1 = 3, b1 = 4 -> VL1 "010"; a1 = 6, b1 = 6 -> V0; a1 = 8 = b1 -> V0.
    let lines = ["001", "1011", "11", "1", "010", "1", "1"].concat();
    assert_encodes(&page(8, &["....##..", "...###.."]), &lines);
    // Three to the right while the reference run is still open: line 1 "....####....": H white 4 "1011",
    // black 4 "011", then V0. Line 2 ".......#####": a1 = 7, b1 = 4, b2 = 8 (not < a1) -> VR3 "0000011";
    // then black from a0 = 7: a1 = 12, b1 = 8, b2 = 12 -> H black 5 "0011", white 0 "00110101".
    let lines = [
        "001", "1011", "011", "1", "0000011", "001", "0011", "00110101",
    ]
    .concat();
    assert_encodes(&page(12, &["....####....", ".......#####"]), &lines);
}

#[test]
fn pass_takes_precedence_over_a_vertical_change() {
    // Line 2 ".......#" under "....##..": a1 = 7, b1 = 4, b2 = 6 < a1 -> P, although |a1 - b1| = 3.
    // Then a0 = 6: a1 = 7, b1 = 8 -> VL1 "010"; a0 = 7 black: a1 = 8 = b1 -> V0.
    let lines = ["001", "1011", "11", "1", "0001", "010", "1"].concat();
    assert_encodes(&page(8, &["....##..", ".......#"]), &lines);
}

#[test]
fn a_reference_run_that_ends_before_the_coding_line_changes_is_a_pass() {
    // Line 1 ".##.....": H white 1 "000111", black 2 "11"; a0 = 3, a1 = 8 = b1 -> V0.
    // Line 2 "........" over it, width 12 to keep a1 far: b1 = 1, b2 = 3 < a1 = 12 -> P "0001", a0 = 3;
    // then b1 = 12 = a1 -> V0.
    let lines = ["001", "000111", "11", "1", "0001", "1"].concat();
    assert_encodes(&page(12, &[".##.........", "............"]), &lines);
}

#[test]
fn a_run_past_1728_uses_the_extended_makeup_and_past_2560_repeats_it() {
    // One black pixel at 2600 on a 2700-wide first line: H, white 2600 = 2560 ext "000000011111" then
    // terminating 40 "00101001"; black 1 = "010". Then a0 = 2601, a1 = 2700 = b1 -> V0.
    let mut bitmap = Bitmap::white(2700, 1).unwrap();
    bitmap.set(2600, 0, true);
    let lines = ["001", "000000011111", "00101001", "010", "1"].concat();
    assert_encodes(&bitmap, &lines);
    // At 1800: white 1800 = ext 1792 "00000001000" + terminating 8 "10011".
    let mut bitmap = Bitmap::white(2700, 1).unwrap();
    bitmap.set(1800, 0, true);
    let lines = ["001", "00000001000", "10011", "010", "1"].concat();
    assert_encodes(&bitmap, &lines);
    // At 5200 on a wide line: 2560 + 2560 + 80 -> ext 2560 twice, make-up 64 "11011", terminating 16.
    let mut bitmap = Bitmap::white(5300, 1).unwrap();
    bitmap.set(5200, 0, true);
    let lines = [
        "001",
        "000000011111",
        "000000011111",
        "11011",
        "101010",
        "010",
        "1",
    ]
    .concat();
    assert_encodes(&bitmap, &lines);
}

#[test]
fn a_run_of_exactly_sixty_four_is_a_makeup_then_terminating_zero() {
    // White 64 = make-up "11011" + terminating 0 "00110101".
    let mut bitmap = Bitmap::white(100, 1).unwrap();
    bitmap.set(64, 0, true);
    let lines = ["001", "11011", "00110101", "010", "1"].concat();
    assert_encodes(&bitmap, &lines);
}

#[test]
fn every_page_ends_on_a_whole_byte_after_two_end_of_line_codes() {
    for width in [1, 7, 8, 9, 1728, 2432] {
        let encoded = encode(&Bitmap::white(width, 3).unwrap());
        // "111" + EOL + EOL = 27 bits, padded to 32:
        // 11100000 00000010 00000000 00100000.
        assert_eq!(encoded, vec![0xE0, 0x02, 0x00, 0x20], "width {width}");
    }
}
