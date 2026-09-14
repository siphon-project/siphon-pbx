//! A CBOR decoder (RFC 8949) for what WebAuthn sends: attestation objects, credential public keys and
//! authenticator extension outputs.
//!
//! It reads integers, byte and text strings, arrays, maps and simple values, each with a definite length.
//! Indefinite lengths, tags and floating-point numbers are refused: WebAuthn's CBOR has none of them.
//! What a browser relays is written by an authenticator nobody vouches for, so the decoder is bounded: the
//! input's size, how deep it nests and how many items it has are capped, a map may not name a key twice,
//! and a length is checked against the bytes that are really there before anything is allocated for it.

/// The largest input decoded. An attestation object with no attestation statement is well under a
/// kilobyte, even for an RSA key.
pub const MAX_BYTES: usize = 16 * 1024;
/// How many arrays and maps deep an item may nest.
pub const MAX_DEPTH: usize = 16;
/// How many items an input may have, counting every element of an array and every key and value of a map.
pub const MAX_ITEMS: usize = 1024;

/// A decoded data item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// An unsigned integer (major type 0).
    Unsigned(u64),
    /// A negative integer (major type 1): the value is -1 minus this.
    Negative(u64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Value>),
    /// A map's pairs in the order they were sent.
    Map(Vec<(Value, Value)>),
    Bool(bool),
    Null,
    Undefined,
    /// Any other simple value (major type 7).
    Simple(u8),
}

impl Value {
    /// The integer this is, if it is one.
    pub fn integer(&self) -> Option<i128> {
        match self {
            Self::Unsigned(value) => Some(i128::from(*value)),
            Self::Negative(value) => Some(-1 - i128::from(*value)),
            _ => None,
        }
    }

    /// The bytes this is, if it is a byte string.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// The text this is, if it is a text string.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The value under the integer key `key`, if this is a map that has it.
    pub fn get_integer_key(&self, key: i128) -> Option<&Value> {
        match self {
            Self::Map(pairs) => pairs
                .iter()
                .find(|(candidate, _)| candidate.integer() == Some(key))
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The value under the text key `key`, if this is a map that has it.
    pub fn get_text_key(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Map(pairs) => pairs
                .iter()
                .find(|(candidate, _)| candidate.text() == Some(key))
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

/// Why an input is not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CborError {
    #[error("the CBOR ends in the middle of an item")]
    Truncated,
    #[error("bytes follow the CBOR item")]
    TrailingBytes,
    #[error("the CBOR is larger than {MAX_BYTES} bytes")]
    TooLarge,
    #[error("the CBOR nests deeper than {MAX_DEPTH} levels")]
    TooDeep,
    #[error("the CBOR has more than {MAX_ITEMS} items")]
    TooManyItems,
    #[error("the CBOR has an indefinite length, which is not accepted")]
    IndefiniteLength,
    #[error("the CBOR has a tag, which is not accepted")]
    Tag,
    #[error("the CBOR has a floating-point number, which is not accepted")]
    Float,
    #[error("the CBOR is not well-formed: {0}")]
    Malformed(&'static str),
    #[error("a CBOR text string is not UTF-8")]
    InvalidText,
    #[error("a CBOR map has the same key twice")]
    DuplicateKey,
}

/// Decode `bytes` as exactly one data item.
pub fn decode(bytes: &[u8]) -> Result<Value, CborError> {
    let (value, used) = decode_prefix(bytes)?;
    if used == bytes.len() {
        Ok(value)
    } else {
        Err(CborError::TrailingBytes)
    }
}

/// Decode the data item `bytes` starts with: the item, and how many bytes it took. What follows is the
/// caller's.
pub fn decode_prefix(bytes: &[u8]) -> Result<(Value, usize), CborError> {
    if bytes.len() > MAX_BYTES {
        return Err(CborError::TooLarge);
    }
    let mut reader = Reader {
        bytes,
        position: 0,
        items: 0,
    };
    let value = reader.item(0)?;
    Ok((value, reader.position))
}

/// Where decoding is in its input, and how many items it has read.
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
    items: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn byte(&mut self) -> Result<u8, CborError> {
        let byte = *self.bytes.get(self.position).ok_or(CborError::Truncated)?;
        self.position += 1;
        Ok(byte)
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], CborError> {
        let taken = self
            .bytes
            .get(self.position..self.position.saturating_add(count))
            .ok_or(CborError::Truncated)?;
        self.position += count;
        Ok(taken)
    }

    /// The argument of an item (RFC 8949 section 3): the additional information itself below 24, else the
    /// one, two, four or eight bytes after the initial byte, big-endian.
    fn argument(&mut self, additional: u8) -> Result<u64, CborError> {
        let width = match additional {
            0..=23 => return Ok(u64::from(additional)),
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            _ => {
                return Err(CborError::Malformed(
                    "a reserved additional information value",
                ));
            }
        };
        Ok(self
            .take(width)?
            .iter()
            .fold(0u64, |value, byte| (value << 8) | u64::from(*byte)))
    }

    /// A length or an element count, refused when the bytes left cannot hold that many elements of at
    /// least `bytes_each`, so nothing is ever allocated for more than is there.
    fn length(&mut self, additional: u8, bytes_each: usize) -> Result<usize, CborError> {
        let argument = self.argument(additional)?;
        usize::try_from(argument)
            .ok()
            .filter(|length| {
                length
                    .checked_mul(bytes_each)
                    .is_some_and(|needed| needed <= self.remaining())
            })
            .ok_or(CborError::Truncated)
    }

    /// Check an array or map `depth` levels down may be entered, and that its `elements` fit the item cap.
    fn enter(&self, depth: usize, elements: usize) -> Result<(), CborError> {
        if depth >= MAX_DEPTH {
            return Err(CborError::TooDeep);
        }
        if self.items.saturating_add(elements) > MAX_ITEMS {
            return Err(CborError::TooManyItems);
        }
        Ok(())
    }

    /// One data item, `depth` arrays and maps down.
    fn item(&mut self, depth: usize) -> Result<Value, CborError> {
        self.items += 1;
        if self.items > MAX_ITEMS {
            return Err(CborError::TooManyItems);
        }
        let initial = self.byte()?;
        let major = initial >> 5;
        let additional = initial & 0x1f;
        if additional == 31 {
            return Err(match major {
                2..=5 => CborError::IndefiniteLength,
                6 => CborError::Tag,
                7 => CborError::Malformed("a break outside an indefinite length"),
                _ => CborError::Malformed("a reserved additional information value"),
            });
        }
        match major {
            0 => Ok(Value::Unsigned(self.argument(additional)?)),
            1 => Ok(Value::Negative(self.argument(additional)?)),
            2 => {
                let length = self.length(additional, 1)?;
                Ok(Value::Bytes(self.take(length)?.to_vec()))
            }
            3 => {
                let length = self.length(additional, 1)?;
                String::from_utf8(self.take(length)?.to_vec())
                    .map(Value::Text)
                    .map_err(|_| CborError::InvalidText)
            }
            4 => {
                let count = self.length(additional, 1)?;
                self.enter(depth, count)?;
                let mut elements = Vec::with_capacity(count);
                for _ in 0..count {
                    elements.push(self.item(depth + 1)?);
                }
                Ok(Value::Array(elements))
            }
            5 => {
                let count = self.length(additional, 2)?;
                self.enter(depth, count * 2)?;
                let mut pairs: Vec<(Value, Value)> = Vec::with_capacity(count);
                for _ in 0..count {
                    let key = self.item(depth + 1)?;
                    let value = self.item(depth + 1)?;
                    if pairs.iter().any(|(existing, _)| *existing == key) {
                        return Err(CborError::DuplicateKey);
                    }
                    pairs.push((key, value));
                }
                Ok(Value::Map(pairs))
            }
            6 => Err(CborError::Tag),
            _ => self.simple(additional),
        }
    }

    /// A simple value or float (major type 7), whose additional information is below 31.
    fn simple(&mut self, additional: u8) -> Result<Value, CborError> {
        match additional {
            20 => Ok(Value::Bool(false)),
            21 => Ok(Value::Bool(true)),
            22 => Ok(Value::Null),
            23 => Ok(Value::Undefined),
            24 => match self.byte()? {
                value if value < 32 => {
                    Err(CborError::Malformed("a simple value below 32 in two bytes"))
                }
                value => Ok(Value::Simple(value)),
            },
            25..=27 => Err(CborError::Float),
            28..=31 => Err(CborError::Malformed(
                "a reserved additional information value",
            )),
            value => Ok(Value::Simple(value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::from_hex;

    fn decoded(hex: &str) -> Result<Value, CborError> {
        decode(&from_hex(hex).expect("hex"))
    }

    fn text(value: &str) -> Value {
        Value::Text(value.to_owned())
    }

    #[test]
    fn integers_match_rfc_8949_appendix_a() {
        // RFC 8949 appendix A, table 6: the diagnostic notation and the encoding in hex.
        for (encoded, value, integer) in [
            ("00", Value::Unsigned(0), 0),
            ("01", Value::Unsigned(1), 1),
            ("0a", Value::Unsigned(10), 10),
            ("17", Value::Unsigned(23), 23),
            ("1818", Value::Unsigned(24), 24),
            ("1819", Value::Unsigned(25), 25),
            ("1864", Value::Unsigned(100), 100),
            ("1903e8", Value::Unsigned(1000), 1000),
            ("1a000f4240", Value::Unsigned(1000000), 1000000),
            (
                "1b000000e8d4a51000",
                Value::Unsigned(1000000000000),
                1000000000000,
            ),
            (
                "1bffffffffffffffff",
                Value::Unsigned(18446744073709551615),
                18446744073709551615,
            ),
            (
                "3bffffffffffffffff",
                Value::Negative(18446744073709551615),
                -18446744073709551616,
            ),
            ("20", Value::Negative(0), -1),
            ("29", Value::Negative(9), -10),
            ("3863", Value::Negative(99), -100),
            ("3903e7", Value::Negative(999), -1000),
        ] {
            let found = decoded(encoded).unwrap_or_else(|error| panic!("{encoded}: {error}"));
            assert_eq!(found, value, "{encoded}");
            assert_eq!(found.integer(), Some(integer), "{encoded}");
        }
    }

    #[test]
    fn simple_values_match_rfc_8949_appendix_a() {
        for (encoded, value) in [
            ("f4", Value::Bool(false)),
            ("f5", Value::Bool(true)),
            ("f6", Value::Null),
            ("f7", Value::Undefined),
            ("f0", Value::Simple(16)),
            ("f8ff", Value::Simple(255)),
        ] {
            assert_eq!(decoded(encoded), Ok(value), "{encoded}");
        }
    }

    #[test]
    fn byte_and_text_strings_match_rfc_8949_appendix_a() {
        for (encoded, value) in [
            ("40", Value::Bytes(Vec::new())),
            ("4401020304", Value::Bytes(vec![1, 2, 3, 4])),
            ("60", text("")),
            ("6161", text("a")),
            ("6449455446", text("IETF")),
            ("62225c", text("\"\\")),
            ("62c3bc", text("\u{00fc}")),
            ("63e6b0b4", text("\u{6c34}")),
            ("64f0908591", text("\u{10151}")),
        ] {
            assert_eq!(decoded(encoded), Ok(value), "{encoded}");
        }
    }

    #[test]
    fn arrays_and_maps_match_rfc_8949_appendix_a() {
        let unsigned = Value::Unsigned;
        let array = Value::Array;
        for (encoded, value) in [
            ("80", array(vec![])),
            (
                "83010203",
                array(vec![unsigned(1), unsigned(2), unsigned(3)]),
            ),
            (
                "8301820203820405",
                array(vec![
                    unsigned(1),
                    array(vec![unsigned(2), unsigned(3)]),
                    array(vec![unsigned(4), unsigned(5)]),
                ]),
            ),
            (
                "98190102030405060708090a0b0c0d0e0f101112131415161718181819",
                array((1..=25).map(unsigned).collect()),
            ),
            ("a0", Value::Map(vec![])),
            (
                "a201020304",
                Value::Map(vec![(unsigned(1), unsigned(2)), (unsigned(3), unsigned(4))]),
            ),
            (
                "a26161016162820203",
                Value::Map(vec![
                    (text("a"), unsigned(1)),
                    (text("b"), array(vec![unsigned(2), unsigned(3)])),
                ]),
            ),
            (
                "826161a161626163",
                array(vec![text("a"), Value::Map(vec![(text("b"), text("c"))])]),
            ),
            (
                "a56161614161626142616361436164614461656145",
                Value::Map(
                    ["a", "b", "c", "d", "e"]
                        .into_iter()
                        .map(|key| (text(key), text(&key.to_uppercase())))
                        .collect(),
                ),
            ),
        ] {
            assert_eq!(decoded(encoded), Ok(value), "{encoded}");
        }
        let map = decoded("a26161016162820203").expect("a map");
        assert_eq!(map.get_text_key("a"), Some(&unsigned(1)));
        assert_eq!(map.get_text_key("c"), None);
        let map = decoded("a201020304").expect("a map");
        assert_eq!(map.get_integer_key(3), Some(&unsigned(4)));
        assert_eq!(map.get_integer_key(2), None);
    }

    #[test]
    fn tags_floats_and_indefinite_lengths_from_rfc_8949_appendix_a_are_refused() {
        // The rest of appendix A: bignums and other tags, floating-point numbers, and indefinite lengths,
        // including one nested inside a definite-length array.
        for encoded in [
            "c249010000000000000000",
            "c349010000000000000000",
            "c074323031332d30332d32315432303a30343a30305a",
            "c11a514b67b0",
            "c1fb41d452d9ec200000",
            "d74401020304",
            "d818456449455446",
            "d82076687474703a2f2f7777772e6578616d706c652e636f6d",
        ] {
            assert_eq!(decoded(encoded), Err(CborError::Tag), "{encoded}");
        }
        for encoded in [
            "f90000",
            "f98000",
            "f93c00",
            "fb3ff199999999999a",
            "f93e00",
            "f97bff",
            "fa47c35000",
            "fa7f7fffff",
            "fb7e37e43c8800759c",
            "f90001",
            "f90400",
            "f9c400",
            "fbc010666666666666",
            "f97c00",
            "f97e00",
            "f9fc00",
            "fa7f800000",
            "fa7fc00000",
            "faff800000",
            "fb7ff0000000000000",
            "fb7ff8000000000000",
            "fbfff0000000000000",
        ] {
            assert_eq!(decoded(encoded), Err(CborError::Float), "{encoded}");
        }
        for encoded in [
            "5f42010243030405ff",
            "7f657374726561646d696e67ff",
            "9fff",
            "9f018202039f0405ffff",
            "9f01820203820405ff",
            "83018202039f0405ff",
            "83019f0203ff820405",
            "9f0102030405060708090a0b0c0d0e0f101112131415161718181819ff",
            "bf61610161629f0203ffff",
            "826161bf61626163ff",
            "bf6346756ef563416d7421ff",
        ] {
            assert_eq!(
                decoded(encoded),
                Err(CborError::IndefiniteLength),
                "{encoded}"
            );
        }
    }

    #[test]
    fn malformed_input_is_refused() {
        for (encoded, error) in [
            ("", CborError::Truncated),
            ("18", CborError::Truncated),
            ("4401020304ff", CborError::TrailingBytes),
            ("0000", CborError::TrailingBytes),
            ("820102ff", CborError::TrailingBytes),
            (
                "1c",
                CborError::Malformed("a reserved additional information value"),
            ),
            (
                "3f",
                CborError::Malformed("a reserved additional information value"),
            ),
            (
                "ff",
                CborError::Malformed("a break outside an indefinite length"),
            ),
            (
                "f818",
                CborError::Malformed("a simple value below 32 in two bytes"),
            ),
            ("62c328", CborError::InvalidText),
            ("a201020103", CborError::DuplicateKey),
            ("a2616101616102", CborError::DuplicateKey),
        ] {
            assert_eq!(decoded(encoded), Err(error), "{encoded:?}");
        }
    }

    #[test]
    fn a_hostile_length_or_count_is_refused_before_anything_is_allocated_for_it() {
        // A byte string, a text string, an array and a map each claiming far more than is there.
        for encoded in [
            "5bffffffffffffffff",
            "5affffffff00",
            "7bffffffffffffffff41",
            "9bffffffffffffffff",
            "9a7fffffff0000",
            "bbffffffffffffffff",
            "b90100",
        ] {
            assert_eq!(decoded(encoded), Err(CborError::Truncated), "{encoded}");
        }
    }

    #[test]
    fn nesting_items_and_size_are_capped() {
        let nested = |levels: usize| format!("{}00", "81".repeat(levels));
        assert!(decoded(&nested(MAX_DEPTH)).is_ok());
        assert_eq!(decoded(&nested(MAX_DEPTH + 1)), Err(CborError::TooDeep));

        // An array of 1023 zeros is 1024 items with the array itself; one more zero is one too many.
        let array = |count: u16| {
            let mut bytes = vec![0x99];
            bytes.extend(count.to_be_bytes());
            bytes.extend(std::iter::repeat_n(0, usize::from(count)));
            bytes
        };
        assert!(decode(&array(1023)).is_ok());
        assert_eq!(decode(&array(1024)), Err(CborError::TooManyItems));

        let mut large = vec![0x59, 0x40, 0x00];
        large.extend(std::iter::repeat_n(0, MAX_BYTES - 3));
        assert_eq!(large.len(), MAX_BYTES);
        assert_eq!(decode(&large), Err(CborError::Truncated));
        large.push(0);
        assert_eq!(decode(&large), Err(CborError::TooLarge));
    }

    #[test]
    fn a_prefix_is_one_item_and_the_bytes_it_took() {
        let bytes = from_hex("8201026161").expect("hex");
        assert_eq!(
            decode_prefix(&bytes),
            Ok((
                Value::Array(vec![Value::Unsigned(1), Value::Unsigned(2)]),
                3
            ))
        );
        assert_eq!(decode_prefix(&bytes[3..]), Ok((text("a"), 2)));
        assert_eq!(decode_prefix(&[]), Err(CborError::Truncated));
    }
}
