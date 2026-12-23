//! The code tables of ITU-T T.4 (run lengths) and T.6 (two-dimensional modes), written as the bit
//! strings the Recommendations print, so a reader checks them against the tables by eye.
//!
//! Table numbers differ between editions, so the tables are named by what they hold:
//!
//! - Terminating codes, runs 0 to 63 (T.4 §4.1.2): `WHITE_TERMINATING`, `BLACK_TERMINATING`.
//! - Make-up codes, runs 64 to 1728 in steps of 64 (T.4 §4.1.2): `WHITE_MAKEUP`, `BLACK_MAKEUP`.
//! - Extended make-up codes, runs 1792 to 2560, shared by both colours (T.4 §4.1.2): `EXTENDED_MAKEUP`.
//! - The two-dimensional mode codes (T.6 §2.2.4): `PASS`, `HORIZONTAL`, `VERTICAL`.

/// White terminating codes, index = run length 0..=63.
#[rustfmt::skip]
pub const WHITE_TERMINATING: [&str; 64] = [
    "00110101", "000111", "0111", "1000", "1011", "1100", "1110", "1111", // 0-7
    "10011", "10100", "00111", "01000", "001000", "000011", "110100", "110101", // 8-15
    "101010", "101011", "0100111", "0001100", "0001000", "0010111", "0000011", "0000100", // 16-23
    "0101000", "0101011", "0010011", "0100100", "0011000", "00000010", "00000011", "00011010", // 24-31
    "00011011", "00010010", "00010011", "00010100", "00010101", "00010110", "00010111", "00101000", // 32-39
    "00101001", "00101010", "00101011", "00101100", "00101101", "00000100", "00000101", "00001010", // 40-47
    "00001011", "01010010", "01010011", "01010100", "01010101", "00100100", "00100101", "01011000", // 48-55
    "01011001", "01011010", "01011011", "01001010", "01001011", "00110010", "00110011", "00110100", // 56-63
];

/// Black terminating codes, index = run length 0..=63.
#[rustfmt::skip]
pub const BLACK_TERMINATING: [&str; 64] = [
    "0000110111", "010", "11", "10", "011", "0011", "0010", "00011", // 0-7
    "000101", "000100", "0000100", "0000101", "0000111", "00000100", "00000111", "000011000", // 8-15
    "0000010111", "0000011000", "0000001000", "00001100111", "00001101000", "00001101100", "00000110111", "00000101000", // 16-23
    "00000010111", "00000011000", "000011001010", "000011001011", "000011001100", "000011001101", "000001101000", "000001101001", // 24-31
    "000001101010", "000001101011", "000011010010", "000011010011", "000011010100", "000011010101", "000011010110", "000011010111", // 32-39
    "000001101100", "000001101101", "000011011010", "000011011011", "000001010100", "000001010101", "000001010110", "000001010111", // 40-47
    "000001100100", "000001100101", "000001010010", "000001010011", "000000100100", "000000110111", "000000111000", "000000100111", // 48-55
    "000000101000", "000001011000", "000001011001", "000000101011", "000000101100", "000001011010", "000001100110", "000001100111", // 56-63
];

/// White make-up codes, index `n` = run length `64 * (n + 1)`, 64..=1728.
#[rustfmt::skip]
pub const WHITE_MAKEUP: [&str; 27] = [
    "11011", "10010", "010111", "0110111", "00110110", "00110111", "01100100", "01100101", // 64-512
    "01101000", "01100111", "011001100", "011001101", "011010010", "011010011", "011010100", "011010101", // 576-1024
    "011010110", "011010111", "011011000", "011011001", "011011010", "011011011", "010011000", "010011001", // 1088-1536
    "010011010", "011000", "010011011", // 1600-1728
];

/// Black make-up codes, index `n` = run length `64 * (n + 1)`, 64..=1728.
#[rustfmt::skip]
pub const BLACK_MAKEUP: [&str; 27] = [
    "0000001111", "000011001000", "000011001001", "000001011011", "000000110011", "000000110100", "000000110101", "0000001101100", // 64-512
    "0000001101101", "0000001001010", "0000001001011", "0000001001100", "0000001001101", "0000001110010", "0000001110011", "0000001110100", // 576-1024
    "0000001110101", "0000001110110", "0000001110111", "0000001010010", "0000001010011", "0000001010100", "0000001010101", "0000001011010", // 1088-1536
    "0000001011011", "0000001100100", "0000001100101", // 1600-1728
];

/// Extended make-up codes for both colours, index `n` = run length `1792 + 64 * n`, 1792..=2560.
#[rustfmt::skip]
pub const EXTENDED_MAKEUP: [&str; 13] = [
    "00000001000", "00000001100", "00000001101", "000000010010", "000000010011", "000000010100", "000000010101", "000000010110", // 1792-2240
    "000000010111", "000000011100", "000000011101", "000000011110", "000000011111", // 2304-2560
];

/// T.6 pass mode.
pub const PASS: &str = "0001";
/// T.6 horizontal mode, followed by the two runs.
pub const HORIZONTAL: &str = "001";
/// T.6 vertical modes, index = `a1 - b1 + 3`: VL3, VL2, VL1, V0, VR1, VR2, VR3.
pub const VERTICAL: [&str; 7] = ["0000010", "000010", "010", "1", "011", "000011", "0000011"];
/// The T.4 end-of-line code. T.6 ends a page with two of them (EOFB).
pub const EOL: &str = "000000000001";

/// The longest run one make-up code can cover.
pub const LONGEST_MAKEUP: u32 = 2560;

#[cfg(test)]
mod tests {
    use super::*;

    fn is_bits(code: &str) -> bool {
        !code.is_empty() && code.bytes().all(|bit| bit == b'0' || b'1' == bit)
    }

    /// No code may be a prefix of another that can appear in the same place, or a decoder cannot tell
    /// them apart. Checking this catches a mistyped table entry without trusting our own decoder.
    fn assert_prefix_free(name: &str, codes: &[&str]) {
        for (i, first) in codes.iter().enumerate() {
            assert!(
                is_bits(first),
                "{name}[{i}] = {first:?} is not a bit string"
            );
            for (j, second) in codes.iter().enumerate() {
                if i != j {
                    assert!(
                        !second.starts_with(first),
                        "{name}: {first} (entry {i}) is a prefix of {second} (entry {j})"
                    );
                }
            }
        }
    }

    #[test]
    fn white_run_codes_are_prefix_free_where_a_white_run_may_start() {
        let mut codes: Vec<&str> = WHITE_TERMINATING.to_vec();
        codes.extend(WHITE_MAKEUP);
        codes.extend(EXTENDED_MAKEUP);
        codes.push(EOL);
        assert_prefix_free("white", &codes);
    }

    #[test]
    fn black_run_codes_are_prefix_free_where_a_black_run_may_start() {
        let mut codes: Vec<&str> = BLACK_TERMINATING.to_vec();
        codes.extend(BLACK_MAKEUP);
        codes.extend(EXTENDED_MAKEUP);
        codes.push(EOL);
        assert_prefix_free("black", &codes);
    }

    #[test]
    fn mode_codes_are_prefix_free_with_the_end_of_line() {
        let mut codes = vec![PASS, HORIZONTAL, EOL];
        codes.extend(VERTICAL);
        assert_prefix_free("modes", &codes);
    }
}
