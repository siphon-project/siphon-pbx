//! The Solidity contract ABI: what an `eth_call` sends and what it answers, with no I/O.
//!
//! Arnacon's push plans need more of it than the one `ownerOf` call the verifier makes: a plan is fetched by
//! calling the notifier's `getApplicationTokenPlan(string,string,string,uint8)`, which answers an array of
//! eight-string tuples, and a plan's own `CLIENT_ABI_ENCODE` and `CLIENT_ABI_DECODE` steps encode a call to
//! any function and decode any single value. This is the encoding as the Solidity ABI specification defines
//! it (`docs/abi-spec.rst` in the Solidity repository): a head of 32-byte words, where a dynamic value
//! (`bytes`, `string`, `T[]`, or a tuple or fixed array holding one) is an offset into a tail.
//!
//! The types are the ones the specification lists that a plan can name: `uint<M>`, `int<M>`, `address`,
//! `bool`, `bytes<M>`, `bytes`, `string`, `T[]`, `T[k]` and tuples. `uint` and `int` are read as their
//! canonical `uint256` and `int256`, and a function's selector is taken over the canonical form, as ethers
//! does. Fixed-point types and functions are not.
//!
//! Decoding is bounded by the data: every offset and every length is checked against the bytes actually
//! there before anything is allocated, so an answer that claims a billion elements is refused rather than
//! believed.

use crate::arnacon_signature::{Address, hex, keccak256};

/// How deep types may nest: far deeper than any plan's, and shallow enough that a hostile type string
/// cannot exhaust the stack.
const MAX_DEPTH: usize = 16;

/// One ABI word.
const WORD: usize = 32;

/// Why something could not be encoded or decoded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AbiError {
    #[error("{0:?} is not an ABI type")]
    Type(String),
    #[error("{0}")]
    Value(String),
    #[error("the data is not a valid encoding: {0}")]
    Data(&'static str),
}

/// An ABI type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiType {
    /// `uint<M>`, M in bits.
    Uint(u16),
    /// `int<M>`, M in bits.
    Int(u16),
    Address,
    Bool,
    /// `bytes<M>`, M in bytes.
    FixedBytes(u8),
    Bytes,
    String,
    /// `T[]`.
    Array(Box<AbiType>),
    /// `T[k]`.
    FixedArray(Box<AbiType>, usize),
    /// `(T1,...,Tn)`.
    Tuple(Vec<AbiType>),
}

/// A value of an [`AbiType`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiValue {
    /// Big-endian, 32 bytes.
    Uint([u8; 32]),
    /// Big-endian two's complement, 32 bytes.
    Int([u8; 32]),
    Address(Address),
    Bool(bool),
    /// Exactly as many bytes as the type has.
    FixedBytes(Vec<u8>),
    Bytes(Vec<u8>),
    String(String),
    /// The elements of a `T[]` or a `T[k]`.
    Array(Vec<AbiValue>),
    Tuple(Vec<AbiValue>),
}

impl AbiType {
    /// Read a type as a signature writes it: `uint256`, `bytes3[2]`, `(string,uint8)[]`, `tuple(string)`.
    pub fn parse(text: &str) -> Result<AbiType, AbiError> {
        parse_type(text.trim(), 0)
    }

    /// Read the comma-separated types between a signature's parentheses; empty is none.
    pub fn parse_list(text: &str) -> Result<Vec<AbiType>, AbiError> {
        parse_list(text, 0)
    }

    /// The canonical form the selector is taken over: `uint` as `uint256`, a tuple as `(T1,...,Tn)`.
    pub fn canonical(&self) -> String {
        match self {
            AbiType::Uint(bits) => format!("uint{bits}"),
            AbiType::Int(bits) => format!("int{bits}"),
            AbiType::Address => "address".to_owned(),
            AbiType::Bool => "bool".to_owned(),
            AbiType::FixedBytes(size) => format!("bytes{size}"),
            AbiType::Bytes => "bytes".to_owned(),
            AbiType::String => "string".to_owned(),
            AbiType::Array(element) => format!("{}[]", element.canonical()),
            AbiType::FixedArray(element, length) => format!("{}[{length}]", element.canonical()),
            AbiType::Tuple(members) => format!("({})", canonical_list(members)),
        }
    }

    /// Whether its encoding sits in the tail, behind an offset in the head.
    fn is_dynamic(&self) -> bool {
        match self {
            AbiType::Bytes | AbiType::String | AbiType::Array(_) => true,
            AbiType::FixedArray(element, _) => element.is_dynamic(),
            AbiType::Tuple(members) => members.iter().any(AbiType::is_dynamic),
            _ => false,
        }
    }

    /// How many bytes it takes in a head: one word for anything dynamic, its whole encoding otherwise.
    fn head_size(&self) -> usize {
        if self.is_dynamic() {
            return WORD;
        }
        match self {
            AbiType::FixedArray(element, length) => element.head_size().saturating_mul(*length),
            AbiType::Tuple(members) => members.iter().map(AbiType::head_size).sum(),
            _ => WORD,
        }
    }
}

/// The types of a list, as their canonical forms joined by commas.
pub fn canonical_list(types: &[AbiType]) -> String {
    types
        .iter()
        .map(AbiType::canonical)
        .collect::<Vec<_>>()
        .join(",")
}

/// A function's selector: the first four bytes of the keccak-256 of its canonical signature.
pub fn selector(name: &str, types: &[AbiType]) -> [u8; 4] {
    let hash = keccak256(format!("{name}({})", canonical_list(types)).as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

/// The calldata of a call to `name` with `values` of `types`: its selector, then the arguments encoded as one
/// tuple.
pub fn call_data(name: &str, types: &[AbiType], values: &[AbiValue]) -> Result<Vec<u8>, AbiError> {
    let mut data = selector(name, types).to_vec();
    data.extend(encode(types, values)?);
    Ok(data)
}

fn parse_type(text: &str, depth: usize) -> Result<AbiType, AbiError> {
    if depth > MAX_DEPTH {
        return Err(AbiError::Type(text.to_owned()));
    }
    let refused = || AbiError::Type(text.to_owned());
    // An array suffix binds last: `(uint8,string)[2][]` is an array of pairs of `(uint8,string)`.
    if let Some(open) = text.strip_suffix(']').and_then(|rest| rest.rfind('[')) {
        let element = parse_type(&text[..open], depth + 1)?;
        let length = &text[open + 1..text.len() - 1];
        if length.is_empty() {
            return Ok(AbiType::Array(Box::new(element)));
        }
        let length: usize = digits(length).ok_or_else(refused)?;
        return Ok(AbiType::FixedArray(Box::new(element), length));
    }
    let inner = text
        .strip_prefix("tuple")
        .unwrap_or(text)
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'));
    if let Some(inner) = inner {
        return Ok(AbiType::Tuple(parse_list(inner, depth + 1)?));
    }
    let sized = |prefix: &str| text.strip_prefix(prefix).map(str::to_owned);
    match text {
        "address" => return Ok(AbiType::Address),
        "bool" => return Ok(AbiType::Bool),
        "bytes" => return Ok(AbiType::Bytes),
        "string" => return Ok(AbiType::String),
        "uint" => return Ok(AbiType::Uint(256)),
        "int" => return Ok(AbiType::Int(256)),
        _ => {}
    }
    if let Some(bits) = sized("uint") {
        let bits: u16 = digits(&bits).ok_or_else(refused)?;
        return integer_bits(bits).map(AbiType::Uint).ok_or_else(refused);
    }
    if let Some(bits) = sized("int") {
        let bits: u16 = digits(&bits).ok_or_else(refused)?;
        return integer_bits(bits).map(AbiType::Int).ok_or_else(refused);
    }
    if let Some(size) = sized("bytes") {
        let size: u8 = digits(&size).ok_or_else(refused)?;
        return (1..=32)
            .contains(&size)
            .then_some(AbiType::FixedBytes(size))
            .ok_or_else(refused);
    }
    Err(refused())
}

/// The types of a comma-separated list, splitting only at the commas outside parentheses.
fn parse_list(text: &str, depth: usize) -> Result<Vec<AbiType>, AbiError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut types = Vec::new();
    let mut nesting = 0usize;
    let mut start = 0;
    for (index, character) in text.char_indices() {
        match character {
            '(' => nesting += 1,
            ')' => {
                nesting = nesting
                    .checked_sub(1)
                    .ok_or_else(|| AbiError::Type(text.to_owned()))?;
            }
            ',' if nesting == 0 => {
                types.push(parse_type(text[start..index].trim(), depth)?);
                start = index + 1;
            }
            _ => {}
        }
    }
    if nesting != 0 {
        return Err(AbiError::Type(text.to_owned()));
    }
    types.push(parse_type(text[start..].trim(), depth)?);
    Ok(types)
}

/// Decimal digits, and nothing else (no sign, no space).
fn digits<T: std::str::FromStr>(text: &str) -> Option<T> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// An integer type's width: a multiple of 8 from 8 to 256.
fn integer_bits(bits: u16) -> Option<u16> {
    (bits.is_multiple_of(8) && (8..=256).contains(&bits)).then_some(bits)
}

/// Encode `values` of `types` as one tuple, the way a call's arguments are.
pub fn encode(types: &[AbiType], values: &[AbiValue]) -> Result<Vec<u8>, AbiError> {
    if types.len() != values.len() {
        return Err(AbiError::Value(format!(
            "{} values for {} types",
            values.len(),
            types.len()
        )));
    }
    let pairs: Vec<(&AbiType, &AbiValue)> = types.iter().zip(values).collect();
    encode_sequence(&pairs)
}

/// The head-and-tail encoding of a sequence: a tuple's members, or an array's elements.
fn encode_sequence(pairs: &[(&AbiType, &AbiValue)]) -> Result<Vec<u8>, AbiError> {
    let head_length: usize = pairs.iter().map(|(kind, _)| kind.head_size()).sum();
    let mut head = Vec::with_capacity(head_length);
    let mut tail = Vec::new();
    for (kind, value) in pairs {
        let encoded = encode_one(kind, value)?;
        if kind.is_dynamic() {
            head.extend(word_of(head_length + tail.len()));
            tail.extend(encoded);
        } else {
            head.extend(encoded);
        }
    }
    head.extend(tail);
    Ok(head)
}

fn encode_one(kind: &AbiType, value: &AbiValue) -> Result<Vec<u8>, AbiError> {
    let mismatch = || {
        AbiError::Value(format!(
            "{value:?} is not a value of type {}",
            kind.canonical()
        ))
    };
    match (kind, value) {
        (AbiType::Uint(bits), AbiValue::Uint(word)) => {
            if !fits_unsigned(word, *bits) {
                return Err(AbiError::Value(format!(
                    "{} does not fit a uint{bits}",
                    decimal(word)
                )));
            }
            Ok(word.to_vec())
        }
        (AbiType::Int(bits), AbiValue::Int(word)) => {
            if !fits_signed(word, *bits) {
                return Err(AbiError::Value(format!(
                    "{} does not fit an int{bits}",
                    signed_decimal(word)
                )));
            }
            Ok(word.to_vec())
        }
        (AbiType::Address, AbiValue::Address(address)) => {
            let mut word = vec![0u8; 12];
            word.extend_from_slice(&address.0);
            Ok(word)
        }
        (AbiType::Bool, AbiValue::Bool(flag)) => Ok(word_of(usize::from(*flag)).to_vec()),
        (AbiType::FixedBytes(size), AbiValue::FixedBytes(bytes)) => {
            if bytes.len() != usize::from(*size) {
                return Err(AbiError::Value(format!(
                    "{} bytes for a bytes{size}",
                    bytes.len()
                )));
            }
            Ok(padded(bytes))
        }
        (AbiType::Bytes, AbiValue::Bytes(bytes)) => Ok(length_prefixed(bytes)),
        (AbiType::String, AbiValue::String(text)) => Ok(length_prefixed(text.as_bytes())),
        (AbiType::Array(element), AbiValue::Array(elements)) => {
            let mut encoded = word_of(elements.len()).to_vec();
            let pairs: Vec<_> = elements.iter().map(|item| (&**element, item)).collect();
            encoded.extend(encode_sequence(&pairs)?);
            Ok(encoded)
        }
        (AbiType::FixedArray(element, length), AbiValue::Array(elements)) => {
            if elements.len() != *length {
                return Err(AbiError::Value(format!(
                    "{} elements for {}",
                    elements.len(),
                    kind.canonical()
                )));
            }
            let pairs: Vec<_> = elements.iter().map(|item| (&**element, item)).collect();
            encode_sequence(&pairs)
        }
        (AbiType::Tuple(members), AbiValue::Tuple(values)) => {
            if members.len() != values.len() {
                return Err(mismatch());
            }
            let pairs: Vec<_> = members.iter().zip(values).collect();
            encode_sequence(&pairs)
        }
        _ => Err(mismatch()),
    }
}

/// `value` as a big-endian word.
fn word_of(value: usize) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[24..].copy_from_slice(&(value as u64).to_be_bytes());
    word
}

/// `bytes` padded on the right to a whole number of words.
fn padded(bytes: &[u8]) -> Vec<u8> {
    let mut padded = bytes.to_vec();
    padded.resize(bytes.len().div_ceil(WORD) * WORD, 0);
    padded
}

fn length_prefixed(bytes: &[u8]) -> Vec<u8> {
    let mut encoded = word_of(bytes.len()).to_vec();
    encoded.extend(padded(bytes));
    encoded
}

/// Decode a tuple of `types` from `data`, the way a call's answer is.
pub fn decode(types: &[AbiType], data: &[u8]) -> Result<Vec<AbiValue>, AbiError> {
    let kinds: Vec<&AbiType> = types.iter().collect();
    decode_sequence(&kinds, data, 0, 0)
}

/// A sequence of `kinds` whose head starts at `base` in `data`.
fn decode_sequence(
    kinds: &[&AbiType],
    data: &[u8],
    base: usize,
    depth: usize,
) -> Result<Vec<AbiValue>, AbiError> {
    if depth > MAX_DEPTH {
        return Err(AbiError::Data("nested too deeply"));
    }
    let mut values = Vec::with_capacity(kinds.len());
    let mut at = base;
    for kind in kinds {
        let value = if kind.is_dynamic() {
            let offset = offset_at(data, at)?;
            let start = base
                .checked_add(offset)
                .filter(|start| *start <= data.len())
                .ok_or(AbiError::Data("an offset points past the data"))?;
            decode_one(kind, data, start, depth)?
        } else {
            decode_one(kind, data, at, depth)?
        };
        values.push(value);
        at += kind.head_size();
    }
    Ok(values)
}

fn decode_one(kind: &AbiType, data: &[u8], at: usize, depth: usize) -> Result<AbiValue, AbiError> {
    match kind {
        AbiType::Uint(bits) => {
            let mut word = word_at(data, at)?;
            mask_unsigned(&mut word, *bits);
            Ok(AbiValue::Uint(word))
        }
        AbiType::Int(bits) => {
            let word = word_at(data, at)?;
            if !fits_signed(&word, *bits) {
                return Err(AbiError::Data("a signed integer is wider than its type"));
            }
            Ok(AbiValue::Int(word))
        }
        AbiType::Address => {
            let word = word_at(data, at)?;
            crate::arnacon_signature::address_word(&word)
                .map(AbiValue::Address)
                .ok_or(AbiError::Data(
                    "an address word has bits above its 20 bytes",
                ))
        }
        AbiType::Bool => Ok(AbiValue::Bool(
            word_at(data, at)?.iter().any(|byte| *byte != 0),
        )),
        AbiType::FixedBytes(size) => {
            let word = word_at(data, at)?;
            Ok(AbiValue::FixedBytes(word[..usize::from(*size)].to_vec()))
        }
        AbiType::Bytes => Ok(AbiValue::Bytes(length_prefixed_at(data, at)?.to_vec())),
        AbiType::String => {
            let bytes = length_prefixed_at(data, at)?;
            String::from_utf8(bytes.to_vec())
                .map(AbiValue::String)
                .map_err(|_| AbiError::Data("a string is not UTF-8"))
        }
        AbiType::Array(element) => {
            let length = offset_at(data, at)?;
            let base = at + WORD;
            // Each element takes at least its head in the data, so a length the data cannot hold is refused
            // before anything is allocated for it.
            let needed = length
                .checked_mul(element.head_size())
                .and_then(|size| size.checked_add(base))
                .ok_or(AbiError::Data(
                    "an array claims more elements than the data holds",
                ))?;
            if needed > data.len() {
                return Err(AbiError::Data(
                    "an array claims more elements than the data holds",
                ));
            }
            let kinds = vec![&**element; length];
            decode_sequence(&kinds, data, base, depth + 1).map(AbiValue::Array)
        }
        AbiType::FixedArray(element, length) => {
            let needed = length
                .checked_mul(element.head_size())
                .and_then(|size| size.checked_add(at))
                .ok_or(AbiError::Data("a fixed array is larger than the data"))?;
            if needed > data.len() {
                return Err(AbiError::Data("a fixed array is larger than the data"));
            }
            let kinds = vec![&**element; *length];
            decode_sequence(&kinds, data, at, depth + 1).map(AbiValue::Array)
        }
        AbiType::Tuple(members) => {
            let kinds: Vec<&AbiType> = members.iter().collect();
            decode_sequence(&kinds, data, at, depth + 1).map(AbiValue::Tuple)
        }
    }
}

fn word_at(data: &[u8], at: usize) -> Result<[u8; 32], AbiError> {
    let end = at
        .checked_add(WORD)
        .filter(|end| *end <= data.len())
        .ok_or(AbiError::Data("the data ends inside a word"))?;
    let mut word = [0u8; 32];
    word.copy_from_slice(&data[at..end]);
    Ok(word)
}

/// A word read as an offset or a length: it must fit the address space and the data.
fn offset_at(data: &[u8], at: usize) -> Result<usize, AbiError> {
    let word = word_at(data, at)?;
    if word[..24].iter().any(|byte| *byte != 0) {
        return Err(AbiError::Data(
            "an offset or a length is larger than the data",
        ));
    }
    let mut low = [0u8; 8];
    low.copy_from_slice(&word[24..]);
    usize::try_from(u64::from_be_bytes(low))
        .ok()
        .filter(|value| *value <= data.len())
        .ok_or(AbiError::Data(
            "an offset or a length is larger than the data",
        ))
}

fn length_prefixed_at(data: &[u8], at: usize) -> Result<&[u8], AbiError> {
    let length = offset_at(data, at)?;
    let start = at + WORD;
    start
        .checked_add(length)
        .filter(|end| *end <= data.len())
        .map(|end| &data[start..end])
        .ok_or(AbiError::Data("a byte string runs past the data"))
}

/// Whether `word` is below 2^bits.
fn fits_unsigned(word: &[u8; 32], bits: u16) -> bool {
    let unused = 32 - usize::from(bits / 8);
    word[..unused].iter().all(|byte| *byte == 0)
}

/// Clear the bits above `bits`, as ethers reads a `uint<M>` answer.
fn mask_unsigned(word: &mut [u8; 32], bits: u16) {
    let unused = 32 - usize::from(bits / 8);
    word[..unused].fill(0);
}

/// Whether the two's-complement `word` is a value of an `int<bits>`: everything above the type's top bit is
/// a copy of it.
fn fits_signed(word: &[u8; 32], bits: u16) -> bool {
    let used = usize::from(bits / 8);
    let negative = word[32 - used] & 0x80 != 0;
    let fill = if negative { 0xff } else { 0x00 };
    word[..32 - used].iter().all(|byte| *byte == fill)
}

/// An unsigned integer written in decimal, or in hex after `0x`, as a word.
pub fn unsigned_word(text: &str) -> Result<[u8; 32], AbiError> {
    let text = text.trim();
    let refused = || AbiError::Value(format!("{text:?} is not an unsigned integer"));
    if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        let digits = if digits.len() % 2 == 1 {
            format!("0{digits}")
        } else {
            digits.to_owned()
        };
        let bytes = crate::arnacon_signature::unhex(&digits)
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(refused)?;
        let significant: Vec<u8> = bytes
            .iter()
            .copied()
            .skip_while(|byte| *byte == 0)
            .collect();
        if significant.len() > 32 {
            return Err(AbiError::Value(format!("{text} is wider than 256 bits")));
        }
        let mut word = [0u8; 32];
        word[32 - significant.len()..].copy_from_slice(&significant);
        return Ok(word);
    }
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(refused());
    }
    let mut word = [0u8; 32];
    for digit in text.bytes() {
        // word = word * 10 + digit, refusing a carry out of the top byte.
        let mut carry = u16::from(digit - b'0');
        for byte in word.iter_mut().rev() {
            let product = u16::from(*byte) * 10 + carry;
            *byte = (product & 0xff) as u8;
            carry = product >> 8;
        }
        if carry != 0 {
            return Err(AbiError::Value(format!("{text} is wider than 256 bits")));
        }
    }
    Ok(word)
}

/// A signed integer, a leading `-` and then what [`unsigned_word`] reads, as a two's-complement word.
pub fn signed_word(text: &str) -> Result<[u8; 32], AbiError> {
    let text = text.trim();
    let (negative, magnitude) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut word = unsigned_word(magnitude)?;
    let top_set = word[0] & 0x80 != 0;
    if !negative {
        if top_set {
            return Err(AbiError::Value(format!("{text} is wider than an int256")));
        }
        return Ok(word);
    }
    // -2^255 is the one magnitude with its top bit set that still fits.
    let minimum = word[0] == 0x80 && word[1..].iter().all(|byte| *byte == 0);
    if top_set && !minimum {
        return Err(AbiError::Value(format!("{text} is wider than an int256")));
    }
    negate(&mut word);
    Ok(word)
}

/// Two's-complement negation in place.
fn negate(word: &mut [u8; 32]) {
    for byte in word.iter_mut() {
        *byte = !*byte;
    }
    for byte in word.iter_mut().rev() {
        let (sum, overflow) = byte.overflowing_add(1);
        *byte = sum;
        if !overflow {
            break;
        }
    }
}

/// A big-endian unsigned word in decimal.
pub fn decimal(word: &[u8; 32]) -> String {
    let mut remaining = *word;
    let mut digits = Vec::new();
    while remaining.iter().any(|byte| *byte != 0) {
        // remaining = remaining / 10, keeping the remainder as the next digit.
        let mut remainder = 0u16;
        for byte in remaining.iter_mut() {
            let current = (remainder << 8) | u16::from(*byte);
            *byte = (current / 10) as u8;
            remainder = current % 10;
        }
        digits.push(b'0' + remainder as u8);
    }
    if digits.is_empty() {
        return "0".to_owned();
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

/// A two's-complement word in decimal.
pub fn signed_decimal(word: &[u8; 32]) -> String {
    if word[0] & 0x80 == 0 {
        return decimal(word);
    }
    let mut magnitude = *word;
    negate(&mut magnitude);
    format!("-{}", decimal(&magnitude))
}

/// An address in its EIP-55 mixed-case checksum form, as ethers writes one.
pub fn checksummed(address: &Address) -> String {
    let lower = hex(&address.0);
    let hash = keccak256(lower.as_bytes());
    let mut text = String::with_capacity(42);
    text.push_str("0x");
    for (index, character) in lower.chars().enumerate() {
        let nibble = (hash[index / 2] >> if index % 2 == 0 { 4 } else { 0 }) & 0x0f;
        if character.is_ascii_alphabetic() && nibble >= 8 {
            text.push(character.to_ascii_uppercase());
        } else {
            text.push(character);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arnacon_signature::unhex;

    fn bytes_of(text: &str) -> Vec<u8> {
        let digits: String = text
            .trim()
            .trim_start_matches("0x")
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        unhex(&digits).expect("hex")
    }

    fn uint(value: u64) -> AbiValue {
        AbiValue::Uint(word_of(value as usize))
    }

    fn types(text: &str) -> Vec<AbiType> {
        AbiType::parse_list(text).expect("types")
    }

    // The worked examples of the Solidity ABI specification (docs/abi-spec.rst, "Examples" and "Use of
    // Dynamic Types"), selector included.

    #[test]
    fn the_specifications_baz_example_encodes_a_uint32_and_a_bool() {
        let data = call_data(
            "baz",
            &types("uint32,bool"),
            &[uint(69), AbiValue::Bool(true)],
        )
        .expect("encodes");
        assert_eq!(
            data,
            bytes_of(
                "0xcdcd77c000000000000000000000000000000000000000000000000000000000000000450000000000000000000000000000000000000000000000000000000000000001"
            )
        );
    }

    #[test]
    fn the_specifications_bar_example_encodes_a_fixed_array_of_bytes3() {
        let data = call_data(
            "bar",
            &types("bytes3[2]"),
            &[AbiValue::Array(vec![
                AbiValue::FixedBytes(b"abc".to_vec()),
                AbiValue::FixedBytes(b"def".to_vec()),
            ])],
        )
        .expect("encodes");
        assert_eq!(
            data,
            bytes_of(
                "0xfce353f661626300000000000000000000000000000000000000000000000000000000006465660000000000000000000000000000000000000000000000000000000000"
            )
        );
    }

    #[test]
    fn the_specifications_sam_example_canonicalises_uint_and_encodes_dynamic_values() {
        let kinds = types("bytes,bool,uint[]");
        assert_eq!(canonical_list(&kinds), "bytes,bool,uint256[]");
        let values = [
            AbiValue::Bytes(b"dave".to_vec()),
            AbiValue::Bool(true),
            AbiValue::Array(vec![uint(1), uint(2), uint(3)]),
        ];
        let expected = bytes_of(
            "0xa5643bf20000000000000000000000000000000000000000000000000000000000000060000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000a0000000000000000000000000000000000000000000000000000000000000000464617665000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000003000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000003",
        );
        assert_eq!(
            call_data("sam", &kinds, &values).expect("encodes"),
            expected
        );
        assert_eq!(decode(&kinds, &expected[4..]).expect("decodes"), values);
    }

    #[test]
    fn the_specifications_f_example_mixes_static_and_dynamic_arguments() {
        let kinds = types("uint256,uint32[],bytes10,bytes");
        let values = [
            uint(0x123),
            AbiValue::Array(vec![uint(0x456), uint(0x789)]),
            AbiValue::FixedBytes(b"1234567890".to_vec()),
            AbiValue::Bytes(b"Hello, world!".to_vec()),
        ];
        let expected = bytes_of(
            "0x8be65246
              0000000000000000000000000000000000000000000000000000000000000123
              0000000000000000000000000000000000000000000000000000000000000080
              3132333435363738393000000000000000000000000000000000000000000000
              00000000000000000000000000000000000000000000000000000000000000e0
              0000000000000000000000000000000000000000000000000000000000000002
              0000000000000000000000000000000000000000000000000000000000000456
              0000000000000000000000000000000000000000000000000000000000000789
              000000000000000000000000000000000000000000000000000000000000000d
              48656c6c6f2c20776f726c642100000000000000000000000000000000000000",
        );
        assert_eq!(call_data("f", &kinds, &values).expect("encodes"), expected);
        assert_eq!(decode(&kinds, &expected[4..]).expect("decodes"), values);
    }

    #[test]
    fn the_specifications_g_example_nests_dynamic_arrays_and_strings() {
        let kinds = types("uint256[][],string[]");
        let values = [
            AbiValue::Array(vec![
                AbiValue::Array(vec![uint(1), uint(2)]),
                AbiValue::Array(vec![uint(3)]),
            ]),
            AbiValue::Array(
                ["one", "two", "three"]
                    .map(|text| AbiValue::String(text.to_owned()))
                    .to_vec(),
            ),
        ];
        let expected = bytes_of(
            "0x2289b18c
              0000000000000000000000000000000000000000000000000000000000000040
              0000000000000000000000000000000000000000000000000000000000000140
              0000000000000000000000000000000000000000000000000000000000000002
              0000000000000000000000000000000000000000000000000000000000000040
              00000000000000000000000000000000000000000000000000000000000000a0
              0000000000000000000000000000000000000000000000000000000000000002
              0000000000000000000000000000000000000000000000000000000000000001
              0000000000000000000000000000000000000000000000000000000000000002
              0000000000000000000000000000000000000000000000000000000000000001
              0000000000000000000000000000000000000000000000000000000000000003
              0000000000000000000000000000000000000000000000000000000000000003
              0000000000000000000000000000000000000000000000000000000000000060
              00000000000000000000000000000000000000000000000000000000000000a0
              00000000000000000000000000000000000000000000000000000000000000e0
              0000000000000000000000000000000000000000000000000000000000000003
              6f6e650000000000000000000000000000000000000000000000000000000000
              0000000000000000000000000000000000000000000000000000000000000003
              74776f0000000000000000000000000000000000000000000000000000000000
              0000000000000000000000000000000000000000000000000000000000000005
              7468726565000000000000000000000000000000000000000000000000000000",
        );
        assert_eq!(call_data("g", &kinds, &values).expect("encodes"), expected);
        assert_eq!(decode(&kinds, &expected[4..]).expect("decodes"), values);
    }

    #[test]
    fn types_parse_to_their_canonical_forms_and_nonsense_is_refused() {
        for (text, canonical) in [
            ("uint", "uint256"),
            ("int", "int256"),
            ("uint8", "uint8"),
            ("bytes32", "bytes32"),
            ("tuple(string,uint8)[]", "(string,uint8)[]"),
            ("(address,(bool,bytes)[2])[]", "(address,(bool,bytes)[2])[]"),
            ("string[][3]", "string[][3]"),
        ] {
            assert_eq!(
                AbiType::parse(text).expect(text).canonical(),
                canonical,
                "{text}"
            );
        }
        for refused in [
            "uint7",
            "uint264",
            "int0",
            "bytes0",
            "bytes33",
            "float",
            "uint256[x]",
            "(uint8",
            "",
            "uint8[-1]",
        ] {
            assert!(AbiType::parse(refused).is_err(), "{refused}");
        }
        let deep = format!("{}uint8{}", "(".repeat(40), ")".repeat(40));
        assert!(AbiType::parse(&deep).is_err());
    }

    #[test]
    fn integers_read_in_decimal_and_hex_and_write_in_decimal() {
        assert_eq!(unsigned_word("69").expect("decimal"), word_of(69));
        assert_eq!(unsigned_word("0x123").expect("hex"), word_of(0x123));
        let maximum =
            "115792089237316195423570985008687907853269984665640564039457584007913129639935";
        assert_eq!(unsigned_word(maximum).expect("2^256-1"), [0xff; 32]);
        assert_eq!(decimal(&[0xff; 32]), maximum);
        assert_eq!(decimal(&[0; 32]), "0");
        assert!(
            unsigned_word(
                "115792089237316195423570985008687907853269984665640564039457584007913129639936"
            )
            .is_err()
        );
        for refused in ["", "-1", "12a", "0x", "1e3"] {
            assert!(unsigned_word(refused).is_err(), "{refused}");
        }
        // The specification: a negative int is its two's complement, padded with 0xff.
        assert_eq!(signed_word("-1").expect("-1"), [0xff; 32]);
        assert_eq!(signed_decimal(&[0xff; 32]), "-1");
        let mut minimum = [0u8; 32];
        minimum[0] = 0x80;
        assert_eq!(
            signed_decimal(&minimum),
            "-57896044618658097711785492504343953926634992332820282019728792003956564819968"
        );
        assert_eq!(
            signed_word(
                "-57896044618658097711785492504343953926634992332820282019728792003956564819968"
            )
            .expect("-2^255"),
            minimum
        );
        assert!(
            signed_word(
                "57896044618658097711785492504343953926634992332820282019728792003956564819968"
            )
            .is_err()
        );
    }

    #[test]
    fn a_value_wider_than_its_type_is_refused_on_both_sides() {
        assert!(encode(&types("uint8"), &[uint(256)]).is_err());
        assert!(encode(&types("uint8"), &[uint(255)]).is_ok());
        assert!(
            encode(
                &types("int8"),
                &[AbiValue::Int(signed_word("-129").expect("w"))]
            )
            .is_err()
        );
        assert!(
            encode(
                &types("int8"),
                &[AbiValue::Int(signed_word("-128").expect("w"))]
            )
            .is_ok()
        );
        assert!(encode(&types("bytes3"), &[AbiValue::FixedBytes(b"ab".to_vec())]).is_err());
        assert!(encode(&types("string"), &[AbiValue::Bool(true)]).is_err());
        assert!(decode(&types("address"), &[0xff; 32]).is_err());
    }

    #[test]
    fn decoding_refuses_offsets_and_lengths_the_data_cannot_hold() {
        // A string whose offset points past the end.
        let mut past = word_of(64).to_vec();
        past.extend(word_of(1));
        assert!(decode(&types("string"), &past).is_err());
        // An array claiming 2^40 elements in two words.
        let mut huge = word_of(32).to_vec();
        huge.extend(word_of(1 << 40));
        assert!(decode(&types("uint256[]"), &huge).is_err());
        // A string whose length runs past the data.
        let mut long = word_of(32).to_vec();
        long.extend(word_of(33));
        long.extend([0x61; 32]);
        assert!(decode(&types("string"), &long).is_err());
        // Truncated inside a word.
        assert!(decode(&types("uint256"), &[0; 31]).is_err());
        // Not UTF-8.
        let mut latin = word_of(32).to_vec();
        latin.extend(word_of(1));
        latin.extend(padded(&[0xff]));
        assert!(decode(&types("string"), &latin).is_err());
        // The control: the same shape, well formed, decodes.
        let mut fine = word_of(32).to_vec();
        fine.extend(word_of(1));
        fine.extend(padded(b"a"));
        assert_eq!(
            decode(&types("string"), &fine).expect("decodes"),
            [AbiValue::String("a".to_owned())]
        );
    }

    /// EIP-55's own test vectors (its "Test Cases" section).
    #[test]
    fn addresses_are_written_in_their_eip_55_checksum_form() {
        for expected in [
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
            "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
            "0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB",
            "0xD1220A0cf47c7B9Be7A2E6BA89F429762e7b9aDb",
            "0x52908400098527886E0F7030069857D2E4169EE7",
            "0x8617E340B3D01FA5F11F306F4090FD50E238070D",
            "0xde709f2102306220921060314715629080e2fb77",
            "0x27b1fdb04752bbc536007a920d24acb045561c26",
        ] {
            let address = Address::parse(expected).expect("an address");
            assert_eq!(checksummed(&address), expected);
        }
    }
}
