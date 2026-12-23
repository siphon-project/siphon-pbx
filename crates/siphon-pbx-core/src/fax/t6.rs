//! ITU-T T.6 (MMR, "Group 4") encoding of a bilevel page.
//!
//! Every line is coded against the line above it (the first against an imaginary all-white line) in one
//! of three modes, T.6 §2.2:
//!
//! - **pass** when the reference line's next run ends before the coding line changes colour;
//! - **vertical** when the coding line's change `a1` is within three pixels of the reference line's
//!   matching change `b1`;
//! - **horizontal** otherwise, with both runs written as T.4 run-length codes.
//!
//! The page ends with EOFB (two EOL codes) and is padded with zero bits to a whole byte. Bits are written
//! most significant first (TIFF `FillOrder` 1). There is no end-of-line code between lines and no byte
//! alignment of lines: that is plain T.6, what TIFF `Compression` 4 and PDF `/K -1` both mean.

use super::bitmap::Bitmap;
use super::codes;

/// Encode the page as T.6. Infallible: every [`Bitmap`] is a valid page.
pub fn encode(page: &Bitmap) -> Vec<u8> {
    let width = page.width() as usize;
    let mut writer = BitWriter::default();
    // An imaginary white line above the first: T.6 §2.2.1.
    let mut reference = vec![false; width];
    let mut coding = vec![false; width];
    for y in 0..page.height() {
        for (x, pixel) in coding.iter_mut().enumerate() {
            *pixel = page.is_black(x as u32, y);
        }
        encode_line(&mut writer, &reference, &coding);
        std::mem::swap(&mut reference, &mut coding);
    }
    writer.put(codes::EOL);
    writer.put(codes::EOL);
    writer.finish()
}

/// One coding line against its reference line, both `width` pixels, `true` black.
fn encode_line(writer: &mut BitWriter, reference: &[bool], coding: &[bool]) {
    let width = coding.len();
    // `a0` starts on the imaginary white pixel before the line; `None` stands for that position, so the
    // first run is measured from pixel 0 and every search starts at pixel 0.
    let mut a0: Option<usize> = None;
    let mut colour = false;
    loop {
        let from = a0.map_or(0, |position| position + 1);
        let a1 = next_of_colour(coding, from, !colour);
        let b1 = next_change_to(reference, from, !colour);
        // Past the end (`b1` = width) there is nothing left to find, so `b2` is the width too.
        let b2 = next_of_colour(reference, b1 + 1, colour);
        if b2 < a1 {
            writer.put(codes::PASS);
            a0 = Some(b2);
        } else if a1.abs_diff(b1) <= 3 {
            let index = 3 + a1 as isize - b1 as isize;
            writer.put(codes::VERTICAL[index as usize]);
            a0 = Some(a1);
            colour = !colour;
        } else {
            let a2 = next_of_colour(coding, a1 + 1, colour);
            let start = a0.unwrap_or(0);
            writer.put(codes::HORIZONTAL);
            put_run(writer, colour, a1 - start);
            put_run(writer, !colour, a2.min(width) - a1);
            a0 = Some(a2);
        }
        if a0.is_some_and(|position| position >= width) {
            return;
        }
    }
}

/// The first position at or after `from` whose pixel is `colour`, or the line's width when there is none
/// (the imaginary changing element past the last pixel).
fn next_of_colour(line: &[bool], from: usize, colour: bool) -> usize {
    line.iter()
        .skip(from)
        .position(|pixel| *pixel == colour)
        .map_or(line.len(), |offset| from + offset)
}

/// `b1`: the first changing element at or after `from` on the reference line that turns to `colour`
/// (a pixel of `colour` whose left neighbour is not; left of pixel 0 is white), or the width.
fn next_change_to(line: &[bool], from: usize, colour: bool) -> usize {
    (from..line.len())
        .find(|&position| {
            let left = position.checked_sub(1).is_some_and(|left| line[left]);
            line[position] == colour && left != colour
        })
        .unwrap_or(line.len())
}

/// One run of `length` pixels of `colour` (`true` black): make-up codes as needed, then a terminating code.
fn put_run(writer: &mut BitWriter, black: bool, length: usize) {
    let mut remaining = length as u32;
    while remaining > codes::LONGEST_MAKEUP {
        writer.put(makeup(black, codes::LONGEST_MAKEUP));
        remaining -= codes::LONGEST_MAKEUP;
    }
    if remaining >= 64 {
        let makeup_length = remaining - remaining % 64;
        writer.put(makeup(black, makeup_length));
        remaining -= makeup_length;
    }
    let terminating = if black {
        &codes::BLACK_TERMINATING
    } else {
        &codes::WHITE_TERMINATING
    };
    writer.put(terminating[remaining as usize]);
}

/// The make-up code for a multiple of 64 between 64 and 2560.
fn makeup(black: bool, length: u32) -> &'static str {
    let step = (length / 64) as usize;
    if length <= 1728 {
        let table = if black {
            &codes::BLACK_MAKEUP
        } else {
            &codes::WHITE_MAKEUP
        };
        table[step - 1]
    } else {
        codes::EXTENDED_MAKEUP[step - 28]
    }
}

/// Bits packed most significant first.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    used: u8,
}

impl BitWriter {
    /// Append a code given as its printed bit string. The tables hold only `0` and `1`, which their tests
    /// check, so any other character is written as `0` rather than refused at run time.
    fn put(&mut self, code: &str) {
        for bit in code.bytes() {
            self.current = (self.current << 1) | u8::from(bit == b'1');
            self.used += 1;
            if self.used == 8 {
                self.bytes.push(self.current);
                self.current = 0;
                self.used = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.used > 0 {
            self.bytes.push(self.current << (8 - self.used));
        }
        self.bytes
    }
}

#[cfg(test)]
#[path = "t6_tests.rs"]
mod tests;
