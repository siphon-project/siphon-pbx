//! Reading the header of an uploaded prompt.
//!
//! Prompts are uploaded as WAV files and stored as they are. This reads just enough of the RIFF
//! structure to refuse what is not 16-bit PCM and to know how long the prompt plays, which the
//! simulator needs for timing. It does not decode audio.
//!
//! Layout (RIFF, "WAVE" form): a `RIFF` header with the form type, then chunks, each a four-byte id,
//! a little-endian 32-bit size and that many bytes, padded to an even length. `fmt ` describes the
//! samples (format tag 1 is PCM; 0xFFFE is WAVE_FORMAT_EXTENSIBLE, whose sub-format GUID starts
//! with the real tag); `data` holds them. Other chunks (`LIST`, `fact`, ...) are skipped.

use serde::Serialize;

/// The format tag for PCM.
const FORMAT_PCM: u16 = 0x0001;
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

/// Sample rates a prompt may use, from narrowband telephony to studio audio.
const SAMPLE_RATES: [u32; 6] = [8_000, 11_025, 16_000, 22_050, 44_100, 48_000];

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
    #[error("{0} WAV files are not supported yet; convert the prompt to 16-bit PCM")]
    UnsupportedEncoding(&'static str),
    #[error("the WAV file uses format tag {0:#06x}; convert the prompt to 16-bit PCM")]
    UnknownEncoding(u16),
    #[error("{0}-bit samples are not supported; convert the prompt to 16-bit PCM")]
    UnsupportedBits(u16),
    #[error("{0} channels are not supported; a prompt is mono or stereo")]
    UnsupportedChannels(u16),
    #[error("a sample rate of {0} Hz is not supported")]
    UnsupportedSampleRate(u32),
    #[error("the WAV file holds no audio")]
    Empty,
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

/// Read a WAV file's header and work out how long it plays.
pub fn inspect(bytes: &[u8]) -> Result<WavInfo, WavError> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(WavError::NotWav);
    }
    let mut format: Option<Format> = None;
    let mut data_len: Option<usize> = None;
    let mut offset = 12;
    while offset < bytes.len() {
        let id = bytes.get(offset..offset + 4).ok_or(WavError::Truncated)?;
        let size = u32_at(bytes, offset + 4).ok_or(WavError::Truncated)?;
        let size = usize::try_from(size).map_err(|_| WavError::Truncated)?;
        let body_start = offset + 8;
        let body_end = body_start.checked_add(size).ok_or(WavError::Truncated)?;
        match id {
            b"fmt " => {
                let body = bytes.get(body_start..body_end).ok_or(WavError::Truncated)?;
                format = Some(parse_format(body)?);
            }
            b"data" => {
                if body_end > bytes.len() {
                    return Err(WavError::Truncated);
                }
                data_len = Some(size);
                // Audio comes after the format; nothing past it matters here.
                break;
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        offset = body_end + (size & 1);
    }
    let format = format.ok_or(WavError::MissingChunk("fmt"))?;
    let data_len = data_len.ok_or(WavError::MissingChunk("data"))?;

    match format.tag {
        FORMAT_PCM => {}
        FORMAT_ALAW => return Err(WavError::UnsupportedEncoding("A-law")),
        FORMAT_MULAW => return Err(WavError::UnsupportedEncoding("µ-law")),
        other => return Err(WavError::UnknownEncoding(other)),
    }
    if format.bits_per_sample != 16 {
        return Err(WavError::UnsupportedBits(format.bits_per_sample));
    }
    if !(1..=2).contains(&format.channels) {
        return Err(WavError::UnsupportedChannels(format.channels));
    }
    if !SAMPLE_RATES.contains(&format.sample_rate) {
        return Err(WavError::UnsupportedSampleRate(format.sample_rate));
    }
    let block_align = format.channels * 2;
    if format.block_align != block_align
        || format.byte_rate != format.sample_rate * u32::from(block_align)
    {
        return Err(WavError::MalformedFormat);
    }
    let frames =
        u64::try_from(data_len / usize::from(block_align)).map_err(|_| WavError::Truncated)?;
    if frames == 0 {
        return Err(WavError::Empty);
    }
    Ok(WavInfo {
        sample_rate: format.sample_rate,
        channels: format.channels,
        duration_ms: frames * 1000 / u64::from(format.sample_rate),
    })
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

    // Headers written by Python's `wave` module (an independent encoder), for 1234 frames of 8 kHz
    // mono and 48000 frames of 16 kHz stereo.
    const PYTHON_8K_MONO: &str =
        "52494646c809000057415645666d74201000000001000100401f0000803e00000200100064617461a4090000";
    const PYTHON_16K_STEREO: &str =
        "5249464624ee020057415645666d74201000000001000200803e000000fa0000040010006461746100ee0200";
    // Written by ffmpeg for a 2.5 s sine at 8 kHz mono: a LIST/INFO chunk (with an odd-length,
    // padded ISFT entry) sits between fmt and data. ffprobe reports 2.500000 s for the file.
    const FFMPEG_8K_MONO_WITH_LIST: &str = "52494646869c000057415645666d74201000000001000100401f0000803e0000020010004c4953541a000000494e464f495346540d0000004c61766636322e332e313030000064617461409c0000";
    // ffmpeg's A-law output for 1.5 s at 8 kHz: format tag 6, an 18-byte fmt chunk, then fact and
    // LIST chunks before the 12000 bytes of data.
    const FFMPEG_ALAW: &str = "52494646342f000057415645666d74201200000006000100401f0000401f00000100080000006661637404000000e02e00004c4953541a000000494e464f495346540d0000004c61766636322e332e313030000064617461e02e0000";

    #[test]
    fn a_plain_pcm_header_gives_rate_channels_and_length() {
        let info = inspect(&with_audio(PYTHON_8K_MONO, 1234 * 2)).expect("valid");
        assert_eq!(
            info,
            WavInfo {
                sample_rate: 8000,
                channels: 1,
                duration_ms: 154,
            }
        );
        let stereo = inspect(&with_audio(PYTHON_16K_STEREO, 48_000 * 4)).expect("valid");
        assert_eq!(stereo.channels, 2);
        assert_eq!(stereo.duration_ms, 3000);
    }

    #[test]
    fn chunks_between_fmt_and_data_are_skipped() {
        let info = inspect(&with_audio(FFMPEG_8K_MONO_WITH_LIST, 40_000)).expect("valid");
        assert_eq!(info.duration_ms, 2500);
    }

    #[test]
    fn g711_is_refused_with_a_way_forward() {
        let error = inspect(&with_audio(FFMPEG_ALAW, 12_000)).expect_err("a-law");
        assert_eq!(error, WavError::UnsupportedEncoding("A-law"));
        assert!(error.to_string().contains("16-bit PCM"));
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
        assert_eq!(inspect(&bytes).expect("valid").duration_ms, 500);
    }

    #[test]
    fn what_is_not_a_complete_wav_is_refused() {
        assert_eq!(inspect(b"ID3\x04 an mp3 file"), Err(WavError::NotWav));
        assert_eq!(
            inspect(&with_audio(PYTHON_8K_MONO, 100)),
            Err(WavError::Truncated)
        );
        assert_eq!(
            inspect(&with_audio(PYTHON_8K_MONO, 0)[..20]),
            Err(WavError::Truncated)
        );
        let mut no_data = hex(PYTHON_8K_MONO);
        no_data.truncate(36);
        assert_eq!(inspect(&no_data), Err(WavError::MissingChunk("data")));
        let mut empty = hex(PYTHON_8K_MONO);
        let data_size = empty.len() - 4;
        empty[data_size..].copy_from_slice(&[0, 0, 0, 0]);
        assert_eq!(inspect(&empty), Err(WavError::Empty));
    }

    /// A PCM file built field by field from the fmt layout, with `data_len` bytes of audio.
    fn pcm(channels: u16, sample_rate: u32, bits: u16, data_len: u32) -> Vec<u8> {
        let block_align = channels * bits / 8;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(FORMAT_PCM.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(sample_rate.to_le_bytes());
        bytes.extend((sample_rate * u32::from(block_align)).to_le_bytes());
        bytes.extend(block_align.to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_len.to_le_bytes());
        bytes.extend(std::iter::repeat_n(0, data_len as usize));
        bytes
    }

    #[test]
    fn unusual_sample_formats_are_refused() {
        assert_eq!(
            inspect(&pcm(1, 8000, 16, 16_000)).map(|info| info.duration_ms),
            Ok(1000)
        );
        assert_eq!(
            inspect(&pcm(1, 8000, 8, 8)),
            Err(WavError::UnsupportedBits(8))
        );
        assert_eq!(
            inspect(&pcm(6, 8000, 16, 12)),
            Err(WavError::UnsupportedChannels(6))
        );
        assert_eq!(
            inspect(&pcm(1, 12_000, 16, 2)),
            Err(WavError::UnsupportedSampleRate(12_000))
        );
    }
}
