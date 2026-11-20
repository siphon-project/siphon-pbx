//! Converting an uploaded prompt to 16-bit PCM.
//!
//! Prompts are uploaded as WAV files in whichever uncompressed encoding they were saved in, and
//! stored as 16-bit PCM at their own sample rate and channel count: siphon-rtp plays that, and so
//! does every browser, which matters because the prompts page plays prompts back and browsers do not
//! play G.711 WAV. This walks the RIFF structure, refuses what it cannot convert, converts every
//! sample and measures how long the prompt plays, which the simulator needs for timing.
//!
//! Layout (RIFF, "WAVE" form): a `RIFF` header with the form type, then chunks, each a four-byte id,
//! a little-endian 32-bit size and that many bytes, padded to an even length. `fmt ` describes the
//! samples (format tag 1 is PCM, 3 IEEE floating point, 6 A-law and 7 µ-law; 0xFFFE is
//! WAVE_FORMAT_EXTENSIBLE, whose sub-format GUID starts with the real tag); `data` holds them,
//! little-endian and interleaved by channel. Other chunks (`LIST`, `fact`, ...) are skipped, and the
//! converted file has only the canonical 44-byte header in front of its samples.
//!
//! Each sample becomes a signed 16-bit one:
//! - 8-bit PCM is unsigned with silence at 128: `(sample - 128) << 8`;
//! - 16-bit PCM is kept as it is;
//! - 24-bit and 32-bit PCM are shifted right, arithmetically, by 8 and 16 bits;
//! - floating point, nominally within ±1.0, is multiplied by 32768, rounded to the nearest integer
//!   (ties to even) and clipped to the 16-bit range, which is how ffmpeg converts it; NaN is silence;
//! - A-law and µ-law are expanded as ITU-T G.711 specifies.

use std::ops::RangeInclusive;

use serde::Serialize;

/// The format tag for PCM.
const FORMAT_PCM: u16 = 0x0001;
/// The format tag for IEEE floating point.
const FORMAT_IEEE_FLOAT: u16 = 0x0003;
/// The format tag for A-law.
const FORMAT_ALAW: u16 = 0x0006;
/// The format tag for µ-law.
const FORMAT_MULAW: u16 = 0x0007;
/// The format tag saying "see the sub-format GUID".
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// The tail every standard sub-format GUID shares after its two-byte format tag.
const SUBFORMAT_GUID_TAIL: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Sample rates a prompt may use, from narrowband telephony to high-resolution studio audio.
const SAMPLE_RATES: RangeInclusive<u32> = 8_000..=192_000;
/// Channel counts a prompt may have, up to 7.1 surround.
const CHANNELS: RangeInclusive<u16> = 1..=8;
/// The length of the header in front of the converted samples.
const PCM_HEADER_LEN: usize = 44;

/// What an uploaded file turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// How long the audio plays, rounded down to the millisecond.
    pub duration_ms: u64,
}

/// Why a file was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WavError {
    #[error("the file is not a WAV file")]
    NotWav,
    #[error("the WAV file is cut short")]
    Truncated,
    #[error("the WAV file has no {0} chunk")]
    MissingChunk(&'static str),
    #[error("the WAV file's fmt chunk is malformed")]
    MalformedFormat,
    #[error(
        "the WAV file holds compressed {0} audio, which is not supported; save the prompt as PCM, \
         floating point, A-law or µ-law"
    )]
    CompressedEncoding(&'static str),
    #[error(
        "the WAV file uses format tag {0:#06x}, which is not supported; save the prompt as PCM, \
         floating point, A-law or µ-law"
    )]
    UnknownEncoding(u16),
    #[error(
        "{bits}-bit {encoding} samples are not supported; PCM may be 8, 16, 24 or 32-bit, floating \
         point 32 or 64-bit, and A-law or µ-law 8-bit"
    )]
    UnsupportedBits { encoding: &'static str, bits: u16 },
    #[error("{0} channels are not supported; a prompt has 1 to 8")]
    UnsupportedChannels(u16),
    #[error("a sample rate of {0} Hz is not supported; a prompt is 8 to 192 kHz")]
    UnsupportedSampleRate(u32),
    #[error("the WAV file holds no audio")]
    Empty,
    #[error("the WAV file is too large to convert")]
    TooLarge,
}

/// A name for each compressed encoding found in WAV files, by the format tag ffmpeg writes for it,
/// so that a refusal says what the file holds.
fn compressed_encoding(tag: u16) -> Option<&'static str> {
    Some(match tag {
        0x0002 => "ADPCM",
        0x0011 => "IMA ADPCM",
        0x0031 => "GSM 6.10",
        0x0045 => "G.726",
        0x0050 => "MP2",
        0x0055 => "MP3",
        0x00FF => "AAC",
        0x028F => "G.722",
        0xF1AC => "FLAC",
        _ => return None,
    })
}

/// A sample encoding that converts to 16-bit PCM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Unsigned8,
    Signed16,
    Signed24,
    Signed32,
    Float32,
    Float64,
    ALaw,
    MuLaw,
}

impl Encoding {
    fn of(format: &Format) -> Result<Self, WavError> {
        let bits = format.bits_per_sample;
        let unsupported = |encoding| WavError::UnsupportedBits { encoding, bits };
        match (format.tag, bits) {
            (FORMAT_PCM, 8) => Ok(Self::Unsigned8),
            (FORMAT_PCM, 16) => Ok(Self::Signed16),
            (FORMAT_PCM, 24) => Ok(Self::Signed24),
            (FORMAT_PCM, 32) => Ok(Self::Signed32),
            (FORMAT_PCM, _) => Err(unsupported("PCM")),
            (FORMAT_IEEE_FLOAT, 32) => Ok(Self::Float32),
            (FORMAT_IEEE_FLOAT, 64) => Ok(Self::Float64),
            (FORMAT_IEEE_FLOAT, _) => Err(unsupported("floating point")),
            (FORMAT_ALAW, 8) => Ok(Self::ALaw),
            (FORMAT_ALAW, _) => Err(unsupported("A-law")),
            (FORMAT_MULAW, 8) => Ok(Self::MuLaw),
            (FORMAT_MULAW, _) => Err(unsupported("µ-law")),
            (other, _) => Err(match compressed_encoding(other) {
                Some(name) => WavError::CompressedEncoding(name),
                None => WavError::UnknownEncoding(other),
            }),
        }
    }

    fn bytes_per_sample(self) -> u16 {
        match self {
            Self::Unsigned8 | Self::ALaw | Self::MuLaw => 1,
            Self::Signed16 => 2,
            Self::Signed24 => 3,
            Self::Signed32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    /// Append `samples`, whole samples in this encoding, to `output` as 16-bit PCM.
    fn convert(self, samples: &[u8], output: &mut Vec<u8>) {
        match self {
            Self::Unsigned8 => push_samples(
                output,
                samples.iter().map(|&sample| (i16::from(sample) - 128) << 8),
            ),
            Self::Signed16 => output.extend_from_slice(samples),
            // Shifting right by 8 (24-bit) or 16 (32-bit) bits keeps the top two bytes.
            Self::Signed24 => push_samples(
                output,
                samples
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[_, middle, top]| i16::from_le_bytes([middle, top])),
            ),
            Self::Signed32 => push_samples(
                output,
                samples
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[_, _, middle, top]| i16::from_le_bytes([middle, top])),
            ),
            Self::Float32 => push_samples(
                output,
                samples
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&bytes| float_to_pcm16(f64::from(f32::from_le_bytes(bytes)))),
            ),
            Self::Float64 => push_samples(
                output,
                samples
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|&bytes| float_to_pcm16(f64::from_le_bytes(bytes))),
            ),
            Self::ALaw => push_samples(output, samples.iter().copied().map(a_law_to_linear)),
            Self::MuLaw => push_samples(output, samples.iter().copied().map(mu_law_to_linear)),
        }
    }
}

/// Append 16-bit samples to `output`, little-endian.
fn push_samples(output: &mut Vec<u8>, samples: impl Iterator<Item = i16>) {
    for sample in samples {
        output.extend_from_slice(&sample.to_le_bytes());
    }
}

/// A floating-point sample as 16-bit PCM: scaled by 32768, rounded to the nearest integer with ties
/// to even (as ffmpeg's `lrint` does) and clipped to the 16-bit range.
fn float_to_pcm16(sample: f64) -> i16 {
    // After the clamp the cast is exact; a NaN passes through the clamp and casts to 0, silence.
    (sample * 32768.0)
        .round_ties_even()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// ITU-T G.711 A-law expansion to 16-bit linear. Every other bit is inverted on the wire (the XOR
/// with 0x55). After that the top bit is the sign, set for positive, the next three bits pick the
/// segment and the low four the step within it; the value is the middle of that step, scaled from
/// G.711's 13-bit range to 16 bits.
fn a_law_to_linear(code: u8) -> i16 {
    let code = code ^ 0x55;
    let segment = (code >> 4) & 0x07;
    let step = i16::from(code & 0x0F);
    let magnitude = match segment {
        0 => (step << 4) + 0x08,
        _ => ((step << 4) + 0x108) << (segment - 1),
    };
    if code & 0x80 == 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// ITU-T G.711 µ-law expansion to 16-bit linear. Every bit is inverted on the wire. After that the
/// top bit is the sign, set for negative, the next three bits pick the segment and the low four the
/// step within it. Segments double in size and are offset by a bias (33 at G.711's scale, 0x84 at
/// this one) so that they join up at zero.
fn mu_law_to_linear(code: u8) -> i16 {
    let code = !code;
    let segment = (code >> 4) & 0x07;
    let step = i16::from(code & 0x0F);
    let magnitude = (((step << 3) + 0x84) << segment) - 0x84;
    if code & 0x80 == 0 {
        magnitude
    } else {
        -magnitude
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

struct Format {
    tag: u16,
    channels: u16,
    sample_rate: u32,
    byte_rate: u32,
    block_align: u16,
    bits_per_sample: u16,
}

fn parse_format(chunk: &[u8]) -> Result<Format, WavError> {
    if chunk.len() < 16 {
        return Err(WavError::MalformedFormat);
    }
    let field16 = |offset| u16_at(chunk, offset).ok_or(WavError::MalformedFormat);
    let field32 = |offset| u32_at(chunk, offset).ok_or(WavError::MalformedFormat);
    let mut tag = field16(0)?;
    if tag == FORMAT_EXTENSIBLE {
        // cbSize (2), valid bits (2), channel mask (4), then the 16-byte sub-format GUID.
        let guid = chunk.get(24..40).ok_or(WavError::MalformedFormat)?;
        if guid[2..] != SUBFORMAT_GUID_TAIL {
            return Err(WavError::MalformedFormat);
        }
        tag = u16::from_le_bytes([guid[0], guid[1]]);
    }
    Ok(Format {
        tag,
        channels: field16(2)?,
        sample_rate: field32(4)?,
        byte_rate: field32(8)?,
        block_align: field16(12)?,
        bits_per_sample: field16(14)?,
    })
}

/// Find a WAV file's format and its audio.
fn chunks(bytes: &[u8]) -> Result<(Format, &[u8]), WavError> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(WavError::NotWav);
    }
    let mut format: Option<Format> = None;
    let mut data: Option<&[u8]> = None;
    let mut offset = 12;
    while offset < bytes.len() {
        let id = bytes.get(offset..offset + 4).ok_or(WavError::Truncated)?;
        let size = u32_at(bytes, offset + 4).ok_or(WavError::Truncated)?;
        let size = usize::try_from(size).map_err(|_| WavError::Truncated)?;
        let body_start = offset + 8;
        let body_end = body_start.checked_add(size).ok_or(WavError::Truncated)?;
        match id {
            b"fmt " => {
                // Deliberately NOT clamped, unlike the audio below. This chunk is fixed-length
                // metadata a writer knows in full before it emits its first byte, so one that is
                // short is corruption rather than a stream still in progress, and reading a sample
                // rate or a bit depth out of bytes that are not there would mis-decode every sample
                // after it. A wrong answer about the format is worse than a refusal.
                let body = bytes.get(body_start..body_end).ok_or(WavError::Truncated)?;
                format = Some(parse_format(body)?);
            }
            b"data" => {
                // Clamped to the bytes actually present, because a writer that streams cannot seek
                // back to patch a length it had not finished producing and so leaves a placeholder
                // there: 0xFFFFFFFF is the usual one, but any size that overshoots says the same
                // thing. Nothing is lost by clamping — a declared size can only exceed what is
                // present when this chunk is the last thing in the file, so there is no following
                // chunk for those bytes to have belonged to. Established readers do the same.
                //
                // A declared size of *zero* is a different thing and is left alone: it is exact, so it
                // yields an empty slice and `Empty` rather than this refusal. That is the discriminator
                // if one of these is ever diagnosed from a log line: "holds no audio" is a writer that
                // produced none, "cut short" is a length nobody went back to patch.
                let end = body_end.min(bytes.len());
                data = Some(bytes.get(body_start..end).ok_or(WavError::Truncated)?);
                // Audio comes after the format; nothing past it matters here.
                break;
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        offset = body_end + (size & 1);
    }
    let format = format.ok_or(WavError::MissingChunk("fmt"))?;
    let data = data.ok_or(WavError::MissingChunk("data"))?;
    Ok((format, data))
}

/// How much of a file's head [`head_as_hex`] writes out.
const DIAGNOSTIC_HEAD_BYTES: usize = 64;
/// The most chunks [`chunk_map`] describes, so that a garbled file cannot write an unbounded log line.
const DIAGNOSTIC_CHUNKS: usize = 8;

/// The first bytes of a file as lower-case hex, for a log line about audio that would not parse.
///
/// The head only. The RIFF size, the whole `fmt ` chunk and, in the plain layout, the `data` header
/// live there, while the samples after them say nothing about why a file was refused.
pub fn head_as_hex(bytes: &[u8]) -> String {
    crate::password::to_hex(bytes.get(..DIAGNOSTIC_HEAD_BYTES).unwrap_or(bytes))
}

/// What a file's chunk table declares, beside how many bytes actually follow each header:
/// `RIFF declared=4294967295 present=34626; fmt  declared=16 present=34618; …`.
///
/// This is the diagnosis [`head_as_hex`] cannot give on its own, because a single `LIST` chunk between
/// the format and the audio pushes the `data` header past the `DIAGNOSTIC_HEAD_BYTES` head — and that is
/// exactly the layout a streaming writer emits. A declared size larger than the bytes present is the
/// placeholder case, which the chunk walk clamps; sizes that all agree mean the refusal was about the
/// format or about a chunk table that does not walk, and says to read the hex instead.
pub fn chunk_map(bytes: &[u8]) -> String {
    let mut description = String::new();
    let mut offset: usize = 0;
    for described in 0..DIAGNOSTIC_CHUNKS {
        let Some(header_end) = offset.checked_add(8).filter(|end| *end <= bytes.len()) else {
            break;
        };
        let (Some(id), Some(size)) = (bytes.get(offset..offset + 4), u32_at(bytes, offset + 4))
        else {
            break;
        };
        if described > 0 {
            description.push_str("; ");
        }
        // A chunk identifier is four bytes out of the file, so it is not necessarily text; anything
        // that is not printable is written as a question mark rather than reaching a log line raw.
        description.extend(id.iter().map(|&byte| {
            let character = char::from(byte);
            if character.is_ascii_graphic() || character == ' ' {
                character
            } else {
                '?'
            }
        }));
        description.push_str(" declared=");
        description.push_str(&size.to_string());
        description.push_str(" present=");
        description.push_str(&(bytes.len() - header_end).to_string());
        // The RIFF chunk holds the form type and then every other chunk, so walk into it rather than
        // over it. The rest are walked over, padded to an even length as the format requires.
        offset = if id == b"RIFF" {
            header_end.saturating_add(4)
        } else {
            header_end
                .saturating_add(usize::try_from(size).unwrap_or(usize::MAX))
                .saturating_add(usize::from(size & 1 == 1))
        };
    }
    description
}

/// The canonical 44-byte header of a 16-bit PCM WAV file holding `data_size` bytes of samples, which is
/// what every prompt is stored behind. `None` when the sizes do not fit the format's 32 bits. Shared by
/// [`normalise`] and by anything else that produces a prompt's WAV, so there is one header.
pub(crate) fn pcm16_header(
    channels: u16,
    sample_rate: u32,
    data_size: u32,
) -> Option<[u8; PCM_HEADER_LEN]> {
    // The RIFF size counts everything after its own field: the form type, fmt and data.
    let riff_size = data_size.checked_add(36)?;
    let block_align = channels.checked_mul(2)?;
    let byte_rate = sample_rate.checked_mul(u32::from(block_align))?;
    let mut header = Vec::with_capacity(PCM_HEADER_LEN);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&riff_size.to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16_u32.to_le_bytes());
    header.extend_from_slice(&FORMAT_PCM.to_le_bytes());
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&block_align.to_le_bytes());
    header.extend_from_slice(&16_u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_size.to_le_bytes());
    header.try_into().ok()
}

/// Convert a WAV file to 16-bit PCM at its own sample rate and channel count, and work out how long
/// it plays. The result is a whole WAV file: the canonical 44-byte header, then the samples.
pub fn normalise(bytes: &[u8]) -> Result<(Vec<u8>, WavInfo), WavError> {
    let (format, data) = chunks(bytes)?;
    let encoding = Encoding::of(&format)?;
    if !CHANNELS.contains(&format.channels) {
        return Err(WavError::UnsupportedChannels(format.channels));
    }
    if !SAMPLE_RATES.contains(&format.sample_rate) {
        return Err(WavError::UnsupportedSampleRate(format.sample_rate));
    }
    let block_align = format.channels * encoding.bytes_per_sample();
    if format.block_align != block_align
        || format.byte_rate != format.sample_rate * u32::from(block_align)
    {
        return Err(WavError::MalformedFormat);
    }
    // A partial frame at the end is dropped.
    let frames = data.len() / usize::from(block_align);
    if frames == 0 {
        return Err(WavError::Empty);
    }
    let samples = data
        .get(..frames * usize::from(block_align))
        .ok_or(WavError::Truncated)?;

    let pcm_block_align = format.channels * 2;
    let data_len = frames
        .checked_mul(usize::from(pcm_block_align))
        .ok_or(WavError::TooLarge)?;
    let data_size = u32::try_from(data_len).map_err(|_| WavError::TooLarge)?;
    let header =
        pcm16_header(format.channels, format.sample_rate, data_size).ok_or(WavError::TooLarge)?;
    let mut audio = Vec::with_capacity(data_len.saturating_add(PCM_HEADER_LEN));
    audio.extend_from_slice(&header);
    encoding.convert(samples, &mut audio);

    let frames = u64::try_from(frames).map_err(|_| WavError::TooLarge)?;
    Ok((
        audio,
        WavInfo {
            sample_rate: format.sample_rate,
            channels: format.channels,
            duration_ms: frames * 1000 / u64::from(format.sample_rate),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
            .collect()
    }

    /// A header followed by `data_len` bytes of audio.
    fn with_audio(header_hex: &str, data_len: usize) -> Vec<u8> {
        let mut bytes = hex(header_hex);
        bytes.extend(std::iter::repeat_n(0x11, data_len));
        bytes
    }

    /// What a file converts to, leaving out the audio.
    fn info(bytes: &[u8]) -> Result<WavInfo, WavError> {
        normalise(bytes).map(|(_, info)| info)
    }

    /// Little-endian 16-bit samples.
    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| i16::from_le_bytes(pair))
            .collect()
    }

    /// A fmt chunk body in the plain layout.
    fn format_chunk(tag: u16, channels: u16, sample_rate: u32, bits: u16) -> Vec<u8> {
        let block_align = channels * bits.div_ceil(8);
        let mut chunk = tag.to_le_bytes().to_vec();
        chunk.extend(channels.to_le_bytes());
        chunk.extend(sample_rate.to_le_bytes());
        chunk.extend((sample_rate * u32::from(block_align)).to_le_bytes());
        chunk.extend(block_align.to_le_bytes());
        chunk.extend(bits.to_le_bytes());
        chunk
    }

    /// A WAV file of a fmt chunk body and the audio.
    fn riff(format: &[u8], data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend(
            u32::try_from(20 + format.len() + data.len())
                .unwrap()
                .to_le_bytes(),
        );
        bytes.extend(b"WAVEfmt ");
        bytes.extend(u32::try_from(format.len()).unwrap().to_le_bytes());
        bytes.extend(format);
        bytes.extend(b"data");
        bytes.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        bytes.extend(data);
        bytes
    }

    /// A file built field by field from the plain fmt layout.
    fn plain(tag: u16, channels: u16, sample_rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        riff(&format_chunk(tag, channels, sample_rate, bits), data)
    }

    /// The same as WAVE_FORMAT_EXTENSIBLE, with `tag` at the start of the sub-format GUID.
    fn extensible(tag: u16, channels: u16, sample_rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut format = format_chunk(FORMAT_EXTENSIBLE, channels, sample_rate, bits);
        // cbSize, valid bits, channel mask (front centre for mono, front left and right for stereo).
        format.extend(22u16.to_le_bytes());
        format.extend(bits.to_le_bytes());
        format.extend(
            match channels {
                1 => 0x4u32,
                2 => 0x3,
                _ => 0,
            }
            .to_le_bytes(),
        );
        format.extend(tag.to_le_bytes());
        format.extend(SUBFORMAT_GUID_TAIL);
        riff(&format, data)
    }

    // Headers written by Python's `wave` module (an independent encoder), for 1234 frames of 8 kHz
    // mono and 48000 frames of 16 kHz stereo.
    const PYTHON_8K_MONO: &str =
        "52494646c809000057415645666d74201000000001000100401f0000803e00000200100064617461a4090000";
    const PYTHON_16K_STEREO: &str =
        "5249464624ee020057415645666d74201000000001000200803e000000fa0000040010006461746100ee0200";
    // Python's `wave` headers for 16-bit PCM at 8 kHz: 20000 and 12000 frames of mono, and 160
    // frames of mono, stereo and three channels.
    const PYTHON_8K_MONO_20000_FRAMES: &str =
        "52494646649c000057415645666d74201000000001000100401f0000803e00000200100064617461409c0000";
    const PYTHON_8K_MONO_12000_FRAMES: &str =
        "52494646e45d000057415645666d74201000000001000100401f0000803e00000200100064617461c05d0000";
    const PYTHON_8K_MONO_160_FRAMES: &str =
        "524946466401000057415645666d74201000000001000100401f0000803e0000020010006461746140010000";
    const PYTHON_8K_STEREO_160_FRAMES: &str =
        "52494646a402000057415645666d74201000000001000200401f0000007d0000040010006461746180020000";
    const PYTHON_8K_3_CHANNELS_160_FRAMES: &str =
        "52494646e403000057415645666d74201000000001000300401f000080bb00000600100064617461c0030000";
    // Written by ffmpeg for a 2.5 s sine at 8 kHz mono: a LIST/INFO chunk (with an odd-length,
    // padded ISFT entry) sits between fmt and data. ffprobe reports 2.500000 s for the file.
    const FFMPEG_8K_MONO_WITH_LIST: &str = "52494646869c000057415645666d74201000000001000100401f0000803e0000020010004c4953541a000000494e464f495346540d0000004c61766636322e332e313030000064617461409c0000";
    // ffmpeg's A-law output for 1.5 s at 8 kHz: format tag 6, an 18-byte fmt chunk, then fact and
    // LIST chunks before the 12000 bytes of data.
    const FFMPEG_ALAW: &str = "52494646342f000057415645666d74201200000006000100401f0000401f00000100080000006661637404000000e02e00004c4953541a000000494e464f495346540d0000004c61766636322e332e313030000064617461e02e0000";
    // The 78 bytes ffmpeg 8.0.1 wrote in front of 0.72 s of 24 kHz 16-bit mono when its output was a
    // PIPE, so it could not seek back to patch a length it had not finished producing. Both the RIFF
    // size and the `data` size are the 0xFFFFFFFF placeholder that leaves behind, and a LIST/INFO
    // chunk sits between the format and the audio, which puts the `data` header 78 bytes in.
    //
    // That is the shape of any writer that streams its output, which is how a speech endpoint answers,
    // and this file is what the parser used to refuse as cut short although every sample was present.
    // Captured from the encoder rather than built here: the declared lengths are the whole bug, so a
    // header written to our own assumptions would have proved nothing.
    const FFMPEG_STREAMED_24K_MONO: &str = "52494646ffffffff57415645666d74201000000001000100c05d000080bb0000020010004c4953541a000000494e464f495346540d0000004c61766636322e332e313030000064617461ffffffff";
    /// How many frames followed that header in the captured file.
    const FFMPEG_STREAMED_FRAMES: usize = 17_280;

    #[test]
    fn a_plain_pcm_header_gives_rate_channels_and_length() {
        let info_mono = info(&with_audio(PYTHON_8K_MONO, 1234 * 2)).expect("valid");
        assert_eq!(
            info_mono,
            WavInfo {
                sample_rate: 8000,
                channels: 1,
                duration_ms: 154,
            }
        );
        let stereo = info(&with_audio(PYTHON_16K_STEREO, 48_000 * 4)).expect("valid");
        assert_eq!(stereo.channels, 2);
        assert_eq!(stereo.duration_ms, 3000);
    }

    #[test]
    fn sixteen_bit_pcm_comes_out_as_python_writes_it() {
        // Python's header is the 44-byte one written here, so its files convert to themselves.
        for (header, data_len) in [(PYTHON_8K_MONO, 1234 * 2), (PYTHON_16K_STEREO, 48_000 * 4)] {
            let file = with_audio(header, data_len);
            assert_eq!(normalise(&file).expect("valid").0, file);
        }
        // ffmpeg's LIST chunk is left behind; the samples are kept.
        let (audio, _) = normalise(&with_audio(FFMPEG_8K_MONO_WITH_LIST, 40_000)).expect("valid");
        assert_eq!(audio, with_audio(PYTHON_8K_MONO_20000_FRAMES, 40_000));
    }

    #[test]
    fn chunks_between_fmt_and_data_are_skipped() {
        let info = info(&with_audio(FFMPEG_8K_MONO_WITH_LIST, 40_000)).expect("valid");
        assert_eq!(info.duration_ms, 2500);
    }

    #[test]
    fn a_law_from_ffmpeg_with_fact_and_list_chunks_becomes_16_bit_pcm() {
        let (audio, info) = normalise(&with_audio(FFMPEG_ALAW, 12_000)).expect("a-law");
        assert_eq!(
            info,
            WavInfo {
                sample_rate: 8000,
                channels: 1,
                duration_ms: 1500,
            }
        );
        // One byte per sample becomes two.
        assert_eq!(audio.len(), 44 + 24_000);
        assert_eq!(audio[..44], hex(PYTHON_8K_MONO_12000_FRAMES)[..]);
    }

    #[test]
    fn wave_format_extensible_carrying_pcm_is_pcm() {
        // Built from the WAVEFORMATEXTENSIBLE layout: tag 0xFFFE, 1 channel, 8000 Hz, 16000 B/s,
        // block 2, 16 bits, cbSize 22, 16 valid bits, mask 0x4 (front centre), KSDATAFORMAT_SUBTYPE_PCM.
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x28\0\0\0".to_vec();
        bytes.extend(hex(
            "feff0100401f0000803e000002001000160010000400000001000000000010008000",
        ));
        bytes.extend(hex("00aa00389b71"));
        bytes.extend(b"data\x40\x1f\0\0");
        bytes.extend(std::iter::repeat_n(0, 8000));
        assert_eq!(info(&bytes).expect("valid").duration_ms, 500);
    }

    #[test]
    fn what_is_not_a_complete_wav_is_refused() {
        assert_eq!(info(b"ID3\x04 an mp3 file"), Err(WavError::NotWav));
        // A data chunk declaring more than is present is NOT here: that is a streaming writer's
        // placeholder and is clamped, in the four tests below.
        assert_eq!(
            info(&with_audio(PYTHON_8K_MONO, 0)[..20]),
            Err(WavError::Truncated)
        );
        let mut no_data = hex(PYTHON_8K_MONO);
        no_data.truncate(36);
        assert_eq!(info(&no_data), Err(WavError::MissingChunk("data")));
        let mut empty = hex(PYTHON_8K_MONO);
        let data_size = empty.len() - 4;
        empty[data_size..].copy_from_slice(&[0, 0, 0, 0]);
        assert_eq!(info(&empty), Err(WavError::Empty));
    }

    #[test]
    fn a_streaming_writers_placeholder_length_is_clamped_to_the_audio_that_is_there() {
        let audio_len = FFMPEG_STREAMED_FRAMES * 2;
        let file = with_audio(FFMPEG_STREAMED_24K_MONO, audio_len);
        // Both lengths in the captured header are the placeholder. The RIFF one has never been read,
        // which is why only the data chunk needed clamping.
        assert_eq!(file[4..8], [0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(file[74..78], [0xFF, 0xFF, 0xFF, 0xFF]);
        let (audio, info) = normalise(&file).expect("a streamed wav file");
        assert_eq!(
            info,
            WavInfo {
                sample_rate: 24_000,
                channels: 1,
                duration_ms: 720,
            }
        );
        // Every sample that arrived is kept and none is invented: the clamp takes the bytes present,
        // not some guess at the declared length.
        assert_eq!(audio.len(), PCM_HEADER_LEN + audio_len);
        assert_eq!(audio[PCM_HEADER_LEN..], file[file.len() - audio_len..]);
    }

    #[test]
    fn a_data_size_that_overshoots_by_a_little_is_clamped_as_well() {
        // Not every writer reaches for 0xFFFFFFFF; an overshoot of a few frames says the same thing.
        let frames = 1234 - 4;
        let (audio, info) = normalise(&with_audio(PYTHON_8K_MONO, frames * 2)).expect("clamped");
        assert_eq!(info.duration_ms, 153);
        assert_eq!(audio.len(), PCM_HEADER_LEN + frames * 2);
    }

    #[test]
    fn the_other_placeholder_lengths_in_circulation_are_clamped_too() {
        // 0xFFFFFFFF is the usual placeholder and 0x7FFFFFFF the other, being the largest length a
        // signed 32-bit field can carry. The data size sits at 40 in the plain 44-byte header.
        for placeholder in [0xFFFF_FFFFu32, 0x7FFF_FFFF] {
            let mut file = with_audio(PYTHON_8K_MONO, 1234 * 2);
            file[40..44].copy_from_slice(&placeholder.to_le_bytes());
            assert_eq!(
                info(&file).expect("clamped").duration_ms,
                154,
                "{placeholder:#010x} was not clamped"
            );
        }
    }

    #[test]
    fn a_data_size_that_is_exactly_right_is_left_exactly_alone() {
        // The control beside the three clamps above: a correct file has to come through untouched, so
        // this assertion holds whether the clamp is present or not, and the three above do not.
        let file = with_audio(PYTHON_8K_MONO, 1234 * 2);
        let (audio, info) = normalise(&file).expect("valid");
        assert_eq!(audio, file);
        assert_eq!(info.duration_ms, 154);
    }

    #[test]
    fn a_file_that_ends_inside_its_fmt_chunk_is_still_refused() {
        // The clamp is for the audio and for the audio alone. A fmt chunk is fixed-length metadata a
        // writer holds in full before it emits a byte, so one that runs off the end of the file is
        // corruption rather than a stream in progress. Clamping it would answer MalformedFormat here
        // and, where bytes did follow, would read a sample rate out of whatever they were: a wrong
        // answer about the format mis-decodes every sample after it, which a refusal does not.
        let whole = with_audio(PYTHON_8K_MONO, 0);
        for present in [20, 23, 35] {
            assert_eq!(
                info(&whole[..present]),
                Err(WavError::Truncated),
                "{present} bytes of a 36-byte format was not refused"
            );
        }
    }

    #[test]
    fn the_diagnostic_names_each_declared_size_beside_the_bytes_that_follow_it() {
        // What a log line has to show to diagnose this without the file in hand: for the captured
        // streamed header, that data declares 4294967295 bytes with 34560 present.
        let file = with_audio(FFMPEG_STREAMED_24K_MONO, FFMPEG_STREAMED_FRAMES * 2);
        assert_eq!(
            chunk_map(&file),
            "RIFF declared=4294967295 present=34630; fmt  declared=16 present=34618; \
             LIST declared=26 present=34594; data declared=4294967295 present=34560"
        );
        // And on a sound file every declared size fits inside what follows it, which is what tells an
        // administrator to look at the format rather than at the lengths.
        assert_eq!(
            chunk_map(&with_audio(PYTHON_8K_MONO, 1234 * 2)),
            "RIFF declared=2504 present=2504; fmt  declared=16 present=2492; \
             data declared=2468 present=2468"
        );
        assert_eq!(chunk_map(b"RIFF"), "");
    }

    #[test]
    fn the_diagnostic_head_is_bounded_and_stops_before_the_samples() {
        let file = with_audio(FFMPEG_STREAMED_24K_MONO, FFMPEG_STREAMED_FRAMES * 2);
        let head = head_as_hex(&file);
        assert_eq!(head, FFMPEG_STREAMED_24K_MONO[..DIAGNOSTIC_HEAD_BYTES * 2]);
        assert_eq!(head.len(), DIAGNOSTIC_HEAD_BYTES * 2);
        // The head reaches the RIFF size and the whole format, but not this layout's `data` header,
        // which sits 70 bytes in. That is the reason `chunk_map` exists beside it.
        assert_eq!(file[70..74], *b"data");
        assert!(!head.contains("64617461"), "{head}");
        // A file shorter than the head gives what there is, rather than nothing.
        assert_eq!(head_as_hex(b"RIFF"), "52494646");
        assert_eq!(head_as_hex(b""), "");
    }

    #[test]
    fn the_diagnostic_holds_a_garbled_chunk_table_to_printable_text() {
        // A chunk identifier is four bytes out of a file, so a garbled table must not put raw bytes
        // into a log line, and must not run away either.
        let mut file = with_audio(PYTHON_8K_MONO, 32);
        file[36..40].copy_from_slice(&[0x00, 0x01, 0xFF, b'x']);
        let map = chunk_map(&file);
        assert!(map.contains("???x declared="), "{map}");
        assert!(
            map.chars()
                .all(|character| character.is_ascii_graphic() || character == ' '),
            "{map}"
        );
    }

    #[test]
    fn sample_formats_that_do_not_convert_are_refused() {
        let silence = |len| vec![0; len];
        let duration = |info: WavInfo| info.duration_ms;
        assert_eq!(
            info(&plain(FORMAT_PCM, 1, 8000, 16, &silence(16_000))).map(duration),
            Ok(1000)
        );
        assert_eq!(
            info(&plain(FORMAT_PCM, 1, 8000, 12, &silence(8))),
            Err(WavError::UnsupportedBits {
                encoding: "PCM",
                bits: 12
            })
        );
        assert_eq!(
            info(&plain(FORMAT_IEEE_FLOAT, 1, 8000, 16, &silence(8))),
            Err(WavError::UnsupportedBits {
                encoding: "floating point",
                bits: 16
            })
        );
        assert_eq!(
            info(&plain(FORMAT_MULAW, 1, 8000, 16, &silence(8))),
            Err(WavError::UnsupportedBits {
                encoding: "µ-law",
                bits: 16
            })
        );
        assert_eq!(
            info(&plain(FORMAT_PCM, 9, 8000, 16, &silence(18))),
            Err(WavError::UnsupportedChannels(9))
        );
        assert_eq!(
            info(&plain(FORMAT_PCM, 0, 8000, 16, &silence(2))),
            Err(WavError::UnsupportedChannels(0))
        );
        assert_eq!(
            info(&plain(FORMAT_PCM, 1, 7_999, 16, &silence(2))),
            Err(WavError::UnsupportedSampleRate(7_999))
        );
        assert_eq!(
            info(&plain(FORMAT_PCM, 1, 192_001, 16, &silence(2))),
            Err(WavError::UnsupportedSampleRate(192_001))
        );
        // Any rate in the range, not only the usual ones, and up to eight channels, kept as they are.
        assert_eq!(
            info(&plain(FORMAT_PCM, 8, 12_000, 16, &silence(16 * 12_000))),
            Ok(WavInfo {
                sample_rate: 12_000,
                channels: 8,
                duration_ms: 1000,
            })
        );
        assert_eq!(
            info(&plain(FORMAT_PCM, 1, 192_000, 16, &silence(2 * 192_000))).map(duration),
            Ok(1000)
        );
        // A block alignment or byte rate that does not follow from the format.
        let mut wrong_block_align = plain(FORMAT_PCM, 1, 8000, 24, &silence(3));
        wrong_block_align[32..34].copy_from_slice(&4u16.to_le_bytes());
        assert_eq!(info(&wrong_block_align), Err(WavError::MalformedFormat));
        let mut wrong_byte_rate = plain(FORMAT_ALAW, 1, 8000, 8, &silence(8));
        wrong_byte_rate[28..32].copy_from_slice(&16_000u32.to_le_bytes());
        assert_eq!(info(&wrong_byte_rate), Err(WavError::MalformedFormat));
    }

    #[test]
    fn compressed_encodings_are_refused_by_name() {
        // The format tags ffmpeg writes for each, read back from files it wrote.
        for (tag, name) in [
            (0x0002, "ADPCM"),
            (0x0011, "IMA ADPCM"),
            (0x0031, "GSM 6.10"),
            (0x0045, "G.726"),
            (0x0050, "MP2"),
            (0x0055, "MP3"),
            (0x00FF, "AAC"),
            (0x028F, "G.722"),
            (0xF1AC, "FLAC"),
        ] {
            let error = info(&plain(tag, 1, 8000, 4, &[0; 64])).expect_err(name);
            assert_eq!(error, WavError::CompressedEncoding(name));
            let message = error.to_string();
            assert!(message.contains(name), "{message}");
            assert!(message.contains("A-law or µ-law"), "{message}");
        }
        let unknown = info(&extensible(0x1234, 1, 8000, 16, &[0; 2])).expect_err("unknown");
        assert_eq!(unknown, WavError::UnknownEncoding(0x1234));
        assert!(unknown.to_string().contains("0x1234"), "{unknown}");
    }

    // ffmpeg's decoding to 16-bit PCM of every A-law code and every µ-law code, 0x00 to 0xFF in
    // order. The inputs were 8 kHz mono WAV files with a plain 16-byte fmt chunk (tag 6 or 7, 8 bits)
    // holding the 256 codes, the bytes `plain` builds below, decoded with
    //
    //   ffmpeg -i alaw-codes.wav -c:a pcm_s16le -f s16le alaw-codes.s16
    //   ffmpeg -i mulaw-codes.wav -c:a pcm_s16le -f s16le mulaw-codes.s16
    //
    // by ffmpeg 8.0.1.
    const FFMPEG_A_LAW: [i16; 256] = [
        -5504, -5248, -6016, -5760, -4480, -4224, -4992, -4736, -7552, -7296, -8064, -7808, -6528,
        -6272, -7040, -6784, -2752, -2624, -3008, -2880, -2240, -2112, -2496, -2368, -3776, -3648,
        -4032, -3904, -3264, -3136, -3520, -3392, -22016, -20992, -24064, -23040, -17920, -16896,
        -19968, -18944, -30208, -29184, -32256, -31232, -26112, -25088, -28160, -27136, -11008,
        -10496, -12032, -11520, -8960, -8448, -9984, -9472, -15104, -14592, -16128, -15616, -13056,
        -12544, -14080, -13568, -344, -328, -376, -360, -280, -264, -312, -296, -472, -456, -504,
        -488, -408, -392, -440, -424, -88, -72, -120, -104, -24, -8, -56, -40, -216, -200, -248,
        -232, -152, -136, -184, -168, -1376, -1312, -1504, -1440, -1120, -1056, -1248, -1184,
        -1888, -1824, -2016, -1952, -1632, -1568, -1760, -1696, -688, -656, -752, -720, -560, -528,
        -624, -592, -944, -912, -1008, -976, -816, -784, -880, -848, 5504, 5248, 6016, 5760, 4480,
        4224, 4992, 4736, 7552, 7296, 8064, 7808, 6528, 6272, 7040, 6784, 2752, 2624, 3008, 2880,
        2240, 2112, 2496, 2368, 3776, 3648, 4032, 3904, 3264, 3136, 3520, 3392, 22016, 20992,
        24064, 23040, 17920, 16896, 19968, 18944, 30208, 29184, 32256, 31232, 26112, 25088, 28160,
        27136, 11008, 10496, 12032, 11520, 8960, 8448, 9984, 9472, 15104, 14592, 16128, 15616,
        13056, 12544, 14080, 13568, 344, 328, 376, 360, 280, 264, 312, 296, 472, 456, 504, 488,
        408, 392, 440, 424, 88, 72, 120, 104, 24, 8, 56, 40, 216, 200, 248, 232, 152, 136, 184,
        168, 1376, 1312, 1504, 1440, 1120, 1056, 1248, 1184, 1888, 1824, 2016, 1952, 1632, 1568,
        1760, 1696, 688, 656, 752, 720, 560, 528, 624, 592, 944, 912, 1008, 976, 816, 784, 880,
        848,
    ];
    const FFMPEG_MU_LAW: [i16; 256] = [
        -32124, -31100, -30076, -29052, -28028, -27004, -25980, -24956, -23932, -22908, -21884,
        -20860, -19836, -18812, -17788, -16764, -15996, -15484, -14972, -14460, -13948, -13436,
        -12924, -12412, -11900, -11388, -10876, -10364, -9852, -9340, -8828, -8316, -7932, -7676,
        -7420, -7164, -6908, -6652, -6396, -6140, -5884, -5628, -5372, -5116, -4860, -4604, -4348,
        -4092, -3900, -3772, -3644, -3516, -3388, -3260, -3132, -3004, -2876, -2748, -2620, -2492,
        -2364, -2236, -2108, -1980, -1884, -1820, -1756, -1692, -1628, -1564, -1500, -1436, -1372,
        -1308, -1244, -1180, -1116, -1052, -988, -924, -876, -844, -812, -780, -748, -716, -684,
        -652, -620, -588, -556, -524, -492, -460, -428, -396, -372, -356, -340, -324, -308, -292,
        -276, -260, -244, -228, -212, -196, -180, -164, -148, -132, -120, -112, -104, -96, -88,
        -80, -72, -64, -56, -48, -40, -32, -24, -16, -8, 0, 32124, 31100, 30076, 29052, 28028,
        27004, 25980, 24956, 23932, 22908, 21884, 20860, 19836, 18812, 17788, 16764, 15996, 15484,
        14972, 14460, 13948, 13436, 12924, 12412, 11900, 11388, 10876, 10364, 9852, 9340, 8828,
        8316, 7932, 7676, 7420, 7164, 6908, 6652, 6396, 6140, 5884, 5628, 5372, 5116, 4860, 4604,
        4348, 4092, 3900, 3772, 3644, 3516, 3388, 3260, 3132, 3004, 2876, 2748, 2620, 2492, 2364,
        2236, 2108, 1980, 1884, 1820, 1756, 1692, 1628, 1564, 1500, 1436, 1372, 1308, 1244, 1180,
        1116, 1052, 988, 924, 876, 844, 812, 780, 748, 716, 684, 652, 620, 588, 556, 524, 492, 460,
        428, 396, 372, 356, 340, 324, 308, 292, 276, 260, 244, 228, 212, 196, 180, 164, 148, 132,
        120, 112, 104, 96, 88, 80, 72, 64, 56, 48, 40, 32, 24, 16, 8, 0,
    ];

    #[test]
    fn g711_expands_every_code_as_ffmpeg_does() {
        let codes: Vec<u8> = (0..=255).collect();
        for (tag, expected) in [(FORMAT_ALAW, FFMPEG_A_LAW), (FORMAT_MULAW, FFMPEG_MU_LAW)] {
            let (audio, info) = normalise(&plain(tag, 1, 8000, 8, &codes)).expect("g711");
            assert_eq!(info.duration_ms, 32);
            assert_eq!(samples(&audio[44..]), expected);
        }
        // The classic reference points of the G.711 expansion, in the tables and in ours.
        assert_eq!(
            [
                FFMPEG_MU_LAW[0x00],
                FFMPEG_MU_LAW[0x80],
                FFMPEG_MU_LAW[0xFF]
            ],
            [-32124, 32124, 0]
        );
        assert_eq!(
            [
                mu_law_to_linear(0x00),
                mu_law_to_linear(0x80),
                mu_law_to_linear(0xFF)
            ],
            [-32124, 32124, 0]
        );
        assert_eq!(
            [
                FFMPEG_A_LAW[0x55],
                FFMPEG_A_LAW[0xD5],
                FFMPEG_A_LAW[0xAA],
                FFMPEG_A_LAW[0x2A]
            ],
            [-8, 8, 32256, -32256]
        );
        assert_eq!(
            [
                a_law_to_linear(0x55),
                a_law_to_linear(0xD5),
                a_law_to_linear(0xAA),
                a_law_to_linear(0x2A)
            ],
            [-8, 8, 32256, -32256]
        );
    }

    // Short sines ffmpeg wrote in each encoding, and ffmpeg's own decoding of each to 16-bit PCM (the
    // .s16 file of the same name), made by ffmpeg 8.0.1:
    //
    //   ffmpeg -f lavfi -i "aevalsrc=exprs=0.9*sin(2*PI*440*t)+0.05*sin(2*PI*1330*t):s=8000:d=0.02" -c:a pcm_u8 -fflags +bitexact -flags:a +bitexact sine-u8-mono.wav
    //   ffmpeg -f lavfi -i "aevalsrc=exprs=0.9*sin(2*PI*440*t)+0.05*sin(2*PI*1330*t)|0.7*sin(2*PI*620*t):s=8000:d=0.02" -c:a pcm_s24le -fflags +bitexact -flags:a +bitexact sine-s24-stereo.wav
    //   ffmpeg -f lavfi -i "aevalsrc=exprs=0.9*sin(2*PI*440*t)+0.05*sin(2*PI*1330*t):s=8000:d=0.02" -c:a pcm_s32le -fflags +bitexact -flags:a +bitexact sine-s32-mono.wav
    //   ffmpeg -f lavfi -i "aevalsrc=exprs=1.2*sin(2*PI*440*t):s=8000:d=0.02" -c:a pcm_f32le -fflags +bitexact -flags:a +bitexact sine-f32-mono.wav
    //   ffmpeg -f lavfi -i "aevalsrc=exprs=1.2*sin(2*PI*440*t):s=8000:d=0.02" -c:a pcm_f64le -fflags +bitexact -flags:a +bitexact sine-f64-mono.wav
    //   ffmpeg -f lavfi -i "aevalsrc=exprs=0.9*sin(2*PI*440*t)|0.7*sin(2*PI*620*t)|0.5*sin(2*PI*950*t):s=8000:d=0.02" -c:a pcm_s16le -fflags +bitexact -flags:a +bitexact sine-s16-3ch.wav
    //   ffmpeg -i sine-u8-mono.wav -c:a pcm_s16le -f s16le sine-u8-mono.s16    (and so on for each)
    //
    // ffmpeg writes 8-bit PCM and floating point with a plain fmt chunk, and 24-bit, 32-bit and
    // three-channel PCM as WAVE_FORMAT_EXTENSIBLE. The floating-point sine peaks at 1.2, so ffmpeg's
    // decoding of it clips.
    const SINE_U8_MONO: &[u8] = include_bytes!("../tests/fixtures/sine-u8-mono.wav");
    const SINE_U8_MONO_S16: &[u8] = include_bytes!("../tests/fixtures/sine-u8-mono.s16");
    const SINE_S24_STEREO: &[u8] = include_bytes!("../tests/fixtures/sine-s24-stereo.wav");
    const SINE_S24_STEREO_S16: &[u8] = include_bytes!("../tests/fixtures/sine-s24-stereo.s16");
    const SINE_S32_MONO: &[u8] = include_bytes!("../tests/fixtures/sine-s32-mono.wav");
    const SINE_S32_MONO_S16: &[u8] = include_bytes!("../tests/fixtures/sine-s32-mono.s16");
    const SINE_F32_MONO: &[u8] = include_bytes!("../tests/fixtures/sine-f32-mono.wav");
    const SINE_F32_MONO_S16: &[u8] = include_bytes!("../tests/fixtures/sine-f32-mono.s16");
    const SINE_F64_MONO: &[u8] = include_bytes!("../tests/fixtures/sine-f64-mono.wav");
    const SINE_F64_MONO_S16: &[u8] = include_bytes!("../tests/fixtures/sine-f64-mono.s16");
    const SINE_S16_3_CHANNELS: &[u8] = include_bytes!("../tests/fixtures/sine-s16-3ch.wav");
    const SINE_S16_3_CHANNELS_S16: &[u8] = include_bytes!("../tests/fixtures/sine-s16-3ch.s16");

    /// `wav` converts to 20 ms at 8 kHz with Python's header for it and ffmpeg's samples.
    fn assert_converts_like_ffmpeg(name: &str, wav: &[u8], ffmpeg: &[u8], python_header: &str) {
        let (audio, info) = normalise(wav).expect(name);
        assert_eq!((info.sample_rate, info.duration_ms), (8000, 20), "{name}");
        assert_eq!(audio[..44], hex(python_header)[..], "{name}");
        assert_eq!(samples(&audio[44..]), samples(ffmpeg), "{name}");
    }

    /// The last `len` bytes of a fixture, which are its samples: ffmpeg writes the data chunk last.
    fn data_of(wav: &[u8], len: usize) -> &[u8] {
        &wav[wav.len() - len..]
    }

    #[test]
    fn integer_pcm_converts_exactly_as_ffmpeg_decodes_it() {
        let cases = [
            (
                "u8",
                SINE_U8_MONO,
                SINE_U8_MONO_S16,
                PYTHON_8K_MONO_160_FRAMES,
            ),
            (
                "s24 stereo",
                SINE_S24_STEREO,
                SINE_S24_STEREO_S16,
                PYTHON_8K_STEREO_160_FRAMES,
            ),
            (
                "s32",
                SINE_S32_MONO,
                SINE_S32_MONO_S16,
                PYTHON_8K_MONO_160_FRAMES,
            ),
            (
                "s16 three channels",
                SINE_S16_3_CHANNELS,
                SINE_S16_3_CHANNELS_S16,
                PYTHON_8K_3_CHANNELS_160_FRAMES,
            ),
        ];
        for (name, wav, ffmpeg, python_header) in cases {
            assert_converts_like_ffmpeg(name, wav, ffmpeg, python_header);
        }
    }

    #[test]
    fn floating_point_converts_as_ffmpeg_decodes_it_clipping_included() {
        for (name, wav, ffmpeg) in [
            ("f32", SINE_F32_MONO, SINE_F32_MONO_S16),
            ("f64", SINE_F64_MONO, SINE_F64_MONO_S16),
        ] {
            let expected = samples(ffmpeg);
            assert!(
                expected.contains(&i16::MAX) && expected.contains(&i16::MIN),
                "{name} clips"
            );
            assert_converts_like_ffmpeg(name, wav, ffmpeg, PYTHON_8K_MONO_160_FRAMES);
        }
    }

    #[test]
    fn plain_and_extensible_fmt_chunks_convert_alike() {
        // The fixtures' samples under the other fmt layout. ffmpeg decodes files rewrapped like this
        // to the same .s16 as the ones it wrote.
        assert_converts_like_ffmpeg(
            "plain s24 stereo",
            &plain(FORMAT_PCM, 2, 8000, 24, data_of(SINE_S24_STEREO, 960)),
            SINE_S24_STEREO_S16,
            PYTHON_8K_STEREO_160_FRAMES,
        );
        assert_converts_like_ffmpeg(
            "plain s32",
            &plain(FORMAT_PCM, 1, 8000, 32, data_of(SINE_S32_MONO, 640)),
            SINE_S32_MONO_S16,
            PYTHON_8K_MONO_160_FRAMES,
        );
        assert_converts_like_ffmpeg(
            "extensible f32",
            &extensible(FORMAT_IEEE_FLOAT, 1, 8000, 32, data_of(SINE_F32_MONO, 640)),
            SINE_F32_MONO_S16,
            PYTHON_8K_MONO_160_FRAMES,
        );
        let codes: Vec<u8> = (0..=255).collect();
        let (audio, _) = normalise(&extensible(FORMAT_MULAW, 1, 8000, 8, &codes)).expect("µ-law");
        assert_eq!(samples(&audio[44..]), FFMPEG_MU_LAW);
    }
}
