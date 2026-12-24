//! TIFF Class F: the container the media engine writes a received fax in and reads a fax to send from.
//!
//! The reader is deliberately narrow. It accepts what a fax is (bilevel, one sample, CCITT T.4 or T.6,
//! `PhotometricInterpretation` 0) and only one strip per page, which is how the engine writes a received
//! page and how [`write_mmr`] writes one to send. A page's strip is then exactly one page's coded data,
//! which the PDF wrapper carries without decoding. Everything else is refused with a reason, not guessed
//! at.
//!
//! Hostile input is expected (the file comes off a call). Every offset is bounds-checked, an IFD chain
//! that loops is refused, and the page count and page size are capped before anything is allocated.

use std::collections::HashSet;
use std::fmt;

use super::bitmap::{Bitmap, MAX_HEIGHT, MAX_WIDTH};
use super::t6;

/// The most pages one file may hold. A fax that long is already unusual; the cap stops a crafted IFD
/// chain from making the reader walk forever.
pub const MAX_PAGES: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// T.4 one-dimensional (Modified Huffman): `Compression` 3, `T4Options` bit 0 clear.
    Mh,
    /// T.4 two-dimensional (Modified READ): `Compression` 3, `T4Options` bit 0 set.
    Mr,
    /// T.6 (Modified Modified READ): `Compression` 4.
    Mmr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionUnit {
    Inch,
    Centimetre,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational {
    pub numerator: u32,
    pub denominator: u32,
}

impl Rational {
    fn value(self) -> f64 {
        f64::from(self.numerator) / f64::from(self.denominator)
    }
}

/// One page of a fax file: its coded data, borrowed from the file, and what a decoder needs to read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<'a> {
    pub width: u32,
    pub length: u32,
    pub compression: Compression,
    /// `T4Options` bit 2: fill bits before each EOL so that every EOL ends on a byte boundary.
    pub byte_aligned: bool,
    /// `FillOrder` 2: the bits of each byte are stored least significant first.
    pub reversed_bits: bool,
    pub x_resolution: Rational,
    pub y_resolution: Rational,
    pub unit: ResolutionUnit,
    pub data: &'a [u8],
}

impl Page<'_> {
    /// Horizontal and vertical resolution in dots per inch, whatever unit the file used.
    pub fn dots_per_inch(&self) -> (f64, f64) {
        let scale = match self.unit {
            ResolutionUnit::Inch => 1.0,
            ResolutionUnit::Centimetre => 2.54,
        };
        (
            self.x_resolution.value() * scale,
            self.y_resolution.value() * scale,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TiffError {
    /// Not a TIFF at all: no `II*\0` / `MM\0*` header.
    NotTiff,
    /// A BigTIFF (version 43). No fax engine writes one.
    BigTiff,
    /// An offset or length points outside the file.
    Truncated(&'static str),
    /// The IFD chain comes back to an IFD it has already visited.
    Loop,
    /// More than [`MAX_PAGES`] pages.
    TooManyPages,
    /// No page at all (a writer given nothing to write).
    NoPages,
    /// A tag a fax page cannot do without is absent.
    Missing(&'static str),
    /// A tag holds a value this reader does not take, such as a second strip or 8-bit samples.
    Unsupported { tag: &'static str, value: u32 },
    /// A value that cannot be right whatever the reader supported: a zero resolution, a zero-length
    /// strip, a page larger than the caps.
    Invalid(&'static str),
}

impl fmt::Display for TiffError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotTiff => formatter.write_str("not a TIFF file"),
            Self::BigTiff => formatter.write_str("a BigTIFF file, which no fax uses"),
            Self::Truncated(what) => write!(formatter, "the file ends inside {what}"),
            Self::Loop => formatter.write_str("the page chain loops back on itself"),
            Self::TooManyPages => write!(formatter, "more than {MAX_PAGES} pages"),
            Self::NoPages => formatter.write_str("no pages"),
            Self::Missing(tag) => write!(formatter, "a page has no {tag}"),
            Self::Unsupported { tag, value } => {
                write!(
                    formatter,
                    "{tag} {value} is not a fax page this reader takes"
                )
            }
            Self::Invalid(what) => write!(formatter, "invalid {what}"),
        }
    }
}

impl std::error::Error for TiffError {}

/// The resolution a page is written at, in dots per inch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolution {
    pub x_dpi: u32,
    pub y_dpi: u32,
}

impl Resolution {
    /// T.30 fine: 204 by 196 dpi (8 by 7.7 lines per millimetre).
    pub const FINE: Self = Self {
        x_dpi: 204,
        y_dpi: 196,
    };
    /// T.30 standard: 204 by 98 dpi.
    pub const STANDARD: Self = Self {
        x_dpi: 204,
        y_dpi: 98,
    };
}

/// Read every page of a fax file.
pub fn read(bytes: &[u8]) -> Result<Vec<Page<'_>>, TiffError> {
    let file = File::open(bytes)?;
    let mut pages = Vec::new();
    let mut visited = HashSet::new();
    let mut next = file.u32_at(4, "the header")?;
    while next != 0 {
        if !visited.insert(next) {
            return Err(TiffError::Loop);
        }
        if pages.len() == MAX_PAGES {
            return Err(TiffError::TooManyPages);
        }
        let (page, following) = file.page(next as usize)?;
        pages.push(page);
        next = following;
    }
    if pages.is_empty() {
        return Err(TiffError::NoPages);
    }
    Ok(pages)
}

/// Write `pages` as one TIFF Class F file: little-endian, T.6 coded, one strip per page, `FillOrder` 1,
/// `PhotometricInterpretation` 0 (min-is-white). This is the media engine's input profile for sending.
pub fn write_mmr(pages: &[Bitmap], resolution: Resolution) -> Result<Vec<u8>, TiffError> {
    if pages.is_empty() {
        return Err(TiffError::NoPages);
    }
    if resolution.x_dpi == 0 || resolution.y_dpi == 0 {
        return Err(TiffError::Invalid("resolution"));
    }
    let total = u16::try_from(pages.len())
        .ok()
        .filter(|count| usize::from(*count) <= MAX_PAGES)
        .ok_or(TiffError::TooManyPages)?;
    let mut out = b"II*\0".to_vec();
    // Where the offset of the next IFD goes: the header's first, then each IFD's last four bytes.
    let mut link = out.len();
    out.extend_from_slice(&[0; 4]);
    for (number, page) in (0..total).zip(pages) {
        let data = t6::encode(page);
        let data_offset = offset(&out)?;
        out.extend_from_slice(&data);
        if out.len() % 2 == 1 {
            // An IFD starts on a word boundary (TIFF 6.0, section 2).
            out.push(0);
        }
        let ifd = offset(&out)?;
        patch(&mut out, link, ifd);
        // The IFD and the two rationals after it must still sit below 4 GiB, or their offsets wrap.
        let rationals = ifd
            .checked_add(2 + 12 * IFD_ENTRIES + 4)
            .filter(|start| start.checked_add(16).is_some())
            .ok_or(TiffError::Invalid("file size over 4 GiB"))?;
        let length = u32::try_from(data.len()).map_err(|_| TiffError::Invalid("page data size"))?;
        let entries: [(u16, u16, u32, [u8; 4]); IFD_ENTRIES as usize] = [
            (254, LONG, 1, long(2)), // NewSubfileType: one page of a multi-page document
            (256, LONG, 1, long(page.width())),
            (257, LONG, 1, long(page.height())),
            (258, SHORT, 1, short(1)),                  // BitsPerSample
            (259, SHORT, 1, short(4)),                  // Compression: T.6
            (262, SHORT, 1, short(0)),                  // PhotometricInterpretation: min-is-white
            (266, SHORT, 1, short(1)),                  // FillOrder: most significant bit first
            (273, LONG, 1, long(data_offset)),          // StripOffsets
            (274, SHORT, 1, short(1)),                  // Orientation: top left
            (277, SHORT, 1, short(1)),                  // SamplesPerPixel
            (278, LONG, 1, long(page.height())),        // RowsPerStrip: the whole page
            (279, LONG, 1, long(length)),               // StripByteCounts
            (282, RATIONAL, 1, long(rationals)),        // XResolution
            (283, RATIONAL, 1, long(rationals + 8)),    // YResolution
            (293, LONG, 1, long(0)),                    // T6Options: no uncompressed mode
            (296, SHORT, 1, short(2)),                  // ResolutionUnit: inch
            (297, SHORT, 2, two_shorts(number, total)), // PageNumber
        ];
        out.extend_from_slice(&(IFD_ENTRIES as u16).to_le_bytes());
        for (tag, kind, count, value) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&value);
        }
        link = out.len();
        out.extend_from_slice(&[0; 4]);
        for dpi in [resolution.x_dpi, resolution.y_dpi] {
            out.extend_from_slice(&dpi.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
        }
    }
    Ok(out)
}

const SHORT: u16 = 3;
const LONG: u16 = 4;
const RATIONAL: u16 = 5;
const IFD_ENTRIES: u32 = 17;

fn long(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

fn short(value: u16) -> [u8; 4] {
    let [low, high] = value.to_le_bytes();
    [low, high, 0, 0]
}

fn two_shorts(first: u16, second: u16) -> [u8; 4] {
    let [a, b] = first.to_le_bytes();
    let [c, d] = second.to_le_bytes();
    [a, b, c, d]
}

fn offset(out: &[u8]) -> Result<u32, TiffError> {
    u32::try_from(out.len()).map_err(|_| TiffError::Invalid("file size over 4 GiB"))
}

fn patch(out: &mut [u8], at: usize, value: u32) {
    if let Some(slot) = out.get_mut(at..at + 4) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

/// The file being read and its byte order.
struct File<'a> {
    bytes: &'a [u8],
    big_endian: bool,
}

/// One IFD entry: its type, count and where its value (or the offset of its value) sits.
#[derive(Clone, Copy)]
struct Entry {
    kind: u16,
    count: u32,
    field: usize,
}

impl<'a> File<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, TiffError> {
        let big_endian = match bytes.get(0..2) {
            Some(b"II") => false,
            Some(b"MM") => true,
            _ => return Err(TiffError::NotTiff),
        };
        let file = Self { bytes, big_endian };
        match file.u16_at(2, "the header")? {
            42 => Ok(file),
            43 => Err(TiffError::BigTiff),
            _ => Err(TiffError::NotTiff),
        }
    }

    fn slice(&self, at: usize, length: usize, what: &'static str) -> Result<&'a [u8], TiffError> {
        at.checked_add(length)
            .and_then(|end| self.bytes.get(at..end))
            .ok_or(TiffError::Truncated(what))
    }

    fn u16_at(&self, at: usize, what: &'static str) -> Result<u16, TiffError> {
        let bytes: [u8; 2] = self
            .slice(at, 2, what)?
            .try_into()
            .map_err(|_| TiffError::Truncated(what))?;
        Ok(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn u32_at(&self, at: usize, what: &'static str) -> Result<u32, TiffError> {
        let bytes: [u8; 4] = self
            .slice(at, 4, what)?
            .try_into()
            .map_err(|_| TiffError::Truncated(what))?;
        Ok(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    /// The page described by the IFD at `at`, and the offset of the next IFD (0 for the last).
    fn page(&self, at: usize) -> Result<(Page<'a>, u32), TiffError> {
        let count = usize::from(self.u16_at(at, "a page directory")?);
        let mut entries = std::collections::BTreeMap::new();
        for index in 0..count {
            let start = at + 2 + 12 * index;
            let tag = self.u16_at(start, "a page directory")?;
            let entry = Entry {
                kind: self.u16_at(start + 2, "a page directory")?,
                count: self.u32_at(start + 4, "a page directory")?,
                field: start + 8,
            };
            // The first of a repeated tag wins, as in libtiff.
            entries.entry(tag).or_insert(entry);
        }
        let next = self.u32_at(at + 2 + 12 * count, "a page directory")?;
        let tags = Tags {
            file: self,
            entries,
        };

        let width = tags.required_number(256, "ImageWidth")?;
        let length = tags.required_number(257, "ImageLength")?;
        if width == 0 || length == 0 || width > MAX_WIDTH || length > MAX_HEIGHT {
            return Err(TiffError::Invalid("page size"));
        }
        tags.expect(258, "BitsPerSample", 1, 1)?;
        tags.expect(277, "SamplesPerPixel", 1, 1)?;
        // Only top-left: a rotated or mirrored page would read as upright, and nothing downstream could
        // tell (RFC 2306 section 3.5).
        tags.expect(274, "Orientation", 1, 1)?;
        let photometric = tags.required_number(262, "PhotometricInterpretation")?;
        if photometric != 0 {
            return Err(TiffError::Unsupported {
                tag: "PhotometricInterpretation",
                value: photometric,
            });
        }
        let reversed_bits = match tags.number(266, "FillOrder")?.unwrap_or(1) {
            1 => false,
            2 => true,
            other => {
                return Err(TiffError::Unsupported {
                    tag: "FillOrder",
                    value: other,
                });
            }
        };
        let (compression, byte_aligned) = match tags.required_number(259, "Compression")? {
            3 => {
                let options = tags.number(292, "T4Options")?.unwrap_or(0);
                if options & !0b101 != 0 {
                    // Bit 1 is uncompressed mode; higher bits are undefined.
                    return Err(TiffError::Unsupported {
                        tag: "T4Options",
                        value: options,
                    });
                }
                let compression = if options & 1 == 1 {
                    Compression::Mr
                } else {
                    Compression::Mh
                };
                (compression, options & 0b100 != 0)
            }
            4 => {
                let options = tags.number(293, "T6Options")?.unwrap_or(0);
                if options != 0 {
                    return Err(TiffError::Unsupported {
                        tag: "T6Options",
                        value: options,
                    });
                }
                (Compression::Mmr, false)
            }
            other => {
                return Err(TiffError::Unsupported {
                    tag: "Compression",
                    value: other,
                });
            }
        };
        let rows_per_strip = tags.number(278, "RowsPerStrip")?.unwrap_or(u32::MAX);
        if rows_per_strip < length {
            return Err(TiffError::Unsupported {
                tag: "RowsPerStrip",
                value: rows_per_strip,
            });
        }
        let strip_offset = tags.single_strip(273, "StripOffsets")?;
        let strip_length = tags.single_strip(279, "StripByteCounts")?;
        if strip_length == 0 {
            return Err(TiffError::Invalid("an empty strip"));
        }
        let data = self.slice(
            strip_offset as usize,
            strip_length as usize,
            "a page's data",
        )?;
        let x_resolution = tags.resolution(282, "XResolution")?;
        let y_resolution = tags.resolution(283, "YResolution")?;
        let unit = match tags.number(296, "ResolutionUnit")?.unwrap_or(2) {
            2 => ResolutionUnit::Inch,
            3 => ResolutionUnit::Centimetre,
            other => {
                return Err(TiffError::Unsupported {
                    tag: "ResolutionUnit",
                    value: other,
                });
            }
        };
        let page = Page {
            width,
            length,
            compression,
            byte_aligned,
            reversed_bits,
            x_resolution,
            y_resolution,
            unit,
            data,
        };
        Ok((page, next))
    }
}

/// The tags of one IFD.
struct Tags<'f, 'a> {
    file: &'f File<'a>,
    entries: std::collections::BTreeMap<u16, Entry>,
}

impl Tags<'_, '_> {
    /// A single SHORT or LONG value, if the tag is present.
    fn number(&self, tag: u16, name: &'static str) -> Result<Option<u32>, TiffError> {
        let Some(entry) = self.entries.get(&tag) else {
            return Ok(None);
        };
        if entry.count != 1 {
            return Err(TiffError::Unsupported {
                tag: name,
                value: entry.count,
            });
        }
        self.value(*entry, 0, name).map(Some)
    }

    fn required_number(&self, tag: u16, name: &'static str) -> Result<u32, TiffError> {
        self.number(tag, name)?.ok_or(TiffError::Missing(name))
    }

    /// A tag that is optional but, when present, must hold `expected` (its default is `default`).
    fn expect(
        &self,
        tag: u16,
        name: &'static str,
        expected: u32,
        default: u32,
    ) -> Result<(), TiffError> {
        let value = self.number(tag, name)?.unwrap_or(default);
        if value == expected {
            Ok(())
        } else {
            Err(TiffError::Unsupported { tag: name, value })
        }
    }

    /// The one value of a strip tag: a page in more than one strip is refused.
    fn single_strip(&self, tag: u16, name: &'static str) -> Result<u32, TiffError> {
        let entry = self.entries.get(&tag).ok_or(TiffError::Missing(name))?;
        if entry.count != 1 {
            return Err(TiffError::Unsupported {
                tag: name,
                value: entry.count,
            });
        }
        self.value(*entry, 0, name)
    }

    /// Value `index` of a SHORT or LONG entry. Values that fit in four bytes sit in the entry itself.
    fn value(&self, entry: Entry, index: u32, name: &'static str) -> Result<u32, TiffError> {
        let size = match entry.kind {
            SHORT => 2,
            LONG => 4,
            other => {
                return Err(TiffError::Unsupported {
                    tag: name,
                    value: u32::from(other),
                });
            }
        };
        let total = size * entry.count as usize;
        let base = if total <= 4 {
            entry.field
        } else {
            self.file.u32_at(entry.field, "a tag value")? as usize
        };
        let at = base + size * index as usize;
        if size == 2 {
            self.file.u16_at(at, "a tag value").map(u32::from)
        } else {
            self.file.u32_at(at, "a tag value")
        }
    }

    fn resolution(&self, tag: u16, name: &'static str) -> Result<Rational, TiffError> {
        let entry = self.entries.get(&tag).ok_or(TiffError::Missing(name))?;
        if entry.kind != RATIONAL || entry.count != 1 {
            return Err(TiffError::Unsupported {
                tag: name,
                value: u32::from(entry.kind),
            });
        }
        let at = self.file.u32_at(entry.field, "a resolution")? as usize;
        let rational = Rational {
            numerator: self.file.u32_at(at, "a resolution")?,
            denominator: self.file.u32_at(at + 4, "a resolution")?,
        };
        if rational.numerator == 0 || rational.denominator == 0 {
            return Err(TiffError::Invalid("resolution"));
        }
        Ok(rational)
    }
}

#[cfg(test)]
#[path = "tiff_tests.rs"]
mod tests;
