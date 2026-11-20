//! Turning the audio a remote announcement endpoint answers with into the WAV the media engine plays.
//!
//! siphon-rtp plays WAV and nothing else, and every prompt is stored as 16-bit PCM
//! ([`crate::wav::normalise`]). An endpoint may answer in either of two containers, told apart **by the
//! bytes** (a `Content-Type` is the endpoint's claim, not the file's): `RIFF` is a WAV, `OggS` is an Ogg
//! file, which must hold one Opus logical stream (RFC 7845). A WAV goes through [`crate::wav::normalise`]
//! exactly as it always has; an Ogg Opus stream is decoded here, in process, to the same kind of WAV, so
//! what is played and how is unchanged.
//!
//! Decoding is RFC 6716 in siphon-rtp's pure-Rust codec crate, conformance-tested there against all twelve
//! reference vectors. This module owns what surrounds it:
//!
//!   * **One stream, Opus only.** Vorbis, FLAC, Speex, a chained or multiplexed file and anything whose
//!     first page is not an `OpusHead` are refused, as is channel mapping other than family 0
//!     ([`crate::ogg_opus`]; the same parser that measures a recording).
//!   * **Pre-skip and end trimming** (RFC 7845 section 4): the first `pre_skip` decoded samples are the
//!     decoder's warm-up and are dropped, and the output stops at the final granule position, which is
//!     where the encoder says the audio ended inside its last packet.
//!   * **48 kHz mono.** An Opus decoder runs at 48 kHz whatever rate the source had (the header's input
//!     rate is informational), so nothing is resampled here and nothing is lost; a stereo stream is folded
//!     to mono by the mean of its channels. The media engine resamples to the call's codec as it does for
//!     any prompt.
//!   * **The prompt's size limit, enforced twice.** A WAV prompt may not exceed
//!     [`crate::prompts::MAX_PROMPT_BYTES`], and a decoded stream becomes one, so the longest stream
//!     accepted is the one whose WAV fits that. A stream whose own granule position declares more is
//!     refused **before** any decoding, and decoding itself stops once the output would pass the limit, so
//!     a granule position that lies low cannot make the output bigger than the limit either.
//!
//! Everything refused is an [`AnswerAudioError`] saying why, and the caller takes the block's
//! `unavailable` port.

use siphon_rtp_codec::downmix_to_mono;
use siphon_rtp_codec::opus::decoder::{MAX_PACKET_SAMPLES, OpusDecoder};

use crate::ogg_opus::{self, OggOpusError};
use crate::prompts::MAX_PROMPT_BYTES;
use crate::wav::{self, WavError, WavInfo};

/// The rate an Opus stream is decoded at, and the rate of the WAV made from it: the rate Opus works in,
/// and the one RFC 7845 counts pre-skip and granule positions in.
pub const DECODED_SAMPLE_RATE: u32 = 48_000;

/// The size of the canonical header in front of a prompt's samples.
const WAV_HEADER_BYTES: usize = 44;

/// How many mono 48 kHz samples fit in a prompt: what is left of [`MAX_PROMPT_BYTES`] after the header,
/// at two bytes a sample. At 48 kHz that is a little over three and a half minutes.
pub const MAX_DECODED_SAMPLES: usize = (MAX_PROMPT_BYTES - WAV_HEADER_BYTES) / 2;

/// Why an endpoint's answer cannot be played.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnswerAudioError {
    #[error("the audio is neither a WAV file nor an Ogg Opus file")]
    UnknownFormat,
    #[error("{0}")]
    Wav(WavError),
    #[error(
        "the Ogg file does not hold Opus audio; only Opus is supported (an Ogg Vorbis, FLAC or Speex file is not)"
    )]
    NotOpus,
    #[error("the Ogg Opus stream cannot be played: {0}")]
    UnsupportedOpus(&'static str),
    #[error("the Ogg Opus file is cut short")]
    Truncated,
    #[error("the Ogg Opus file is corrupt: {0}")]
    Corrupt(String),
    #[error("the Ogg Opus file holds no audio")]
    Empty,
    #[error(
        "the Ogg Opus audio is too long: it plays for {seconds} s and a prompt may be {limit_seconds} s"
    )]
    TooLong { seconds: u64, limit_seconds: u64 },
    #[error("the Ogg Opus audio decodes to more than a prompt may be")]
    DecodedTooLarge,
}

impl From<OggOpusError> for AnswerAudioError {
    fn from(error: OggOpusError) -> Self {
        match error {
            OggOpusError::NotOgg => Self::UnknownFormat,
            OggOpusError::NoOpusHead => Self::NotOpus,
            OggOpusError::Unsupported(reason) => Self::UnsupportedOpus(reason),
            OggOpusError::Unfinished => Self::Truncated,
            OggOpusError::Corrupt(reason) => Self::Corrupt(reason.to_owned()),
        }
    }
}

/// Make a prompt's WAV of whatever an endpoint answered: a WAV through [`wav::normalise`], an Ogg Opus
/// stream decoded to 48 kHz mono 16-bit PCM. The result is a whole WAV file with the canonical 44-byte
/// header, and the same [`WavInfo`] [`wav::normalise`] gives.
///
/// The format is read from the bytes. The result is not checked against [`MAX_PROMPT_BYTES`] for a WAV (the
/// caller does, as for every prompt); an Ogg Opus result never exceeds it.
pub fn normalise(bytes: &[u8]) -> Result<(Vec<u8>, WavInfo), AnswerAudioError> {
    normalise_within(bytes, MAX_DECODED_SAMPLES)
}

/// [`normalise`] with the Ogg Opus sample limit as a parameter, which is how a test reaches the limit
/// without a twenty megabyte file.
fn normalise_within(
    bytes: &[u8],
    max_samples: usize,
) -> Result<(Vec<u8>, WavInfo), AnswerAudioError> {
    if bytes.starts_with(b"OggS") {
        decode_ogg_opus(bytes, max_samples)
    } else {
        wav::normalise(bytes).map_err(|error| match error {
            WavError::NotWav => AnswerAudioError::UnknownFormat,
            other => AnswerAudioError::Wav(other),
        })
    }
}

fn decode_ogg_opus(
    bytes: &[u8],
    max_samples: usize,
) -> Result<(Vec<u8>, WavInfo), AnswerAudioError> {
    let stream = ogg_opus::read_stream(bytes)?;
    let pre_skip = usize::from(stream.info.pre_skip);
    // What the stream says it plays, taken from its last granule position (RFC 7845 section 4.4).
    let declared = usize::try_from(stream.end_granule)
        .unwrap_or(usize::MAX)
        .saturating_sub(pre_skip);
    if declared == 0 {
        return Err(AnswerAudioError::Empty);
    }
    if declared > max_samples {
        let rate = u64::from(DECODED_SAMPLE_RATE);
        return Err(AnswerAudioError::TooLong {
            seconds: declared as u64 / rate,
            limit_seconds: max_samples as u64 / rate,
        });
    }
    let channels = usize::from(stream.info.channels);
    let mut decoder = OpusDecoder::new(DECODED_SAMPLE_RATE, channels)
        .map_err(|error| AnswerAudioError::Corrupt(error.to_string()))?;
    let mut frame = vec![0_i16; MAX_PACKET_SAMPLES * channels];
    let mut samples: Vec<i16> = Vec::with_capacity(declared);
    let mut decoded = 0_usize;
    // One packet may legitimately run past the granule position, which is where the encoder trimmed it.
    let ceiling = max_samples
        .saturating_add(pre_skip)
        .saturating_add(MAX_PACKET_SAMPLES);
    for packet in &stream.packets {
        if packet.is_empty() {
            return Err(AnswerAudioError::Corrupt(
                "an audio packet is empty".to_owned(),
            ));
        }
        let per_channel = decoder
            .decode(Some(packet), &mut frame, MAX_PACKET_SAMPLES, false)
            .map_err(|error| AnswerAudioError::Corrupt(error.to_string()))?;
        let interleaved = frame
            .get_mut(..per_channel * channels)
            .ok_or_else(|| AnswerAudioError::Corrupt("a packet decoded too long".to_owned()))?;
        let mono_samples = downmix_to_mono(interleaved, stream.info.channels);
        let mono = interleaved
            .get(..mono_samples)
            .ok_or_else(|| AnswerAudioError::Corrupt("a packet decoded too long".to_owned()))?;
        // The decoder's warm-up comes off the front, and what the granule position does not cover off the end.
        let skipped = pre_skip.saturating_sub(decoded).min(mono.len());
        decoded = decoded.saturating_add(mono.len());
        if decoded > ceiling {
            return Err(AnswerAudioError::DecodedTooLarge);
        }
        let room = declared.saturating_sub(samples.len());
        if let Some(kept) = mono.get(skipped..) {
            samples.extend(kept.iter().take(room));
        }
    }
    if samples.is_empty() {
        return Err(AnswerAudioError::Empty);
    }
    let data_size =
        u32::try_from(samples.len() * 2).map_err(|_| AnswerAudioError::DecodedTooLarge)?;
    let header = wav::pcm16_header(1, DECODED_SAMPLE_RATE, data_size)
        .ok_or(AnswerAudioError::DecodedTooLarge)?;
    let mut audio = Vec::with_capacity(WAV_HEADER_BYTES + samples.len() * 2);
    audio.extend_from_slice(&header);
    for sample in &samples {
        audio.extend_from_slice(&sample.to_le_bytes());
    }
    let duration_ms = samples.len() as u64 * 1000 / u64::from(DECODED_SAMPLE_RATE);
    Ok((
        audio,
        WavInfo {
            sample_rate: DECODED_SAMPLE_RATE,
            channels: 1,
            duration_ms,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ogg_opus::test_support;

    // Fixtures `ffmpeg` (libopus and libvorbis) wrote, which share nothing with the decoder under test.
    //
    // ```text
    // ffmpeg -f lavfi -i sine=frequency=440:duration=1.5:sample_rate=48000 -c:a libopus -b:a 24k -ac 1 mono_48k.opus
    // ffmpeg -f lavfi -i sine=frequency=440:duration=1.5:sample_rate=48000 -c:a libvorbis -ac 1 mono_48k.vorbis.ogg
    // ```
    //
    // `stereo_48k.opus`, `mono_16k.opus` and `mono_8k_odd.opus` are described in `ogg_opus`. The
    // reference decodes are what libopus, the reference implementation, makes of the same files through
    // ffmpeg, as 48 kHz mono s16le (`-c:a libopus` is deliberate: without it ffmpeg uses its own native
    // Opus decoder, which differs from libopus for the first 0.35 s of a stream by about 12% of the signal
    // and is not the reference):
    //
    // ```text
    // ffmpeg -c:a libopus -i mono_48k.opus   -f s16le -ac 1 -ar 48000 mono_48k.ref.s16le
    // ffmpeg -c:a libopus -i stereo_48k.opus -f s16le -ac 1 -ar 48000 stereo_48k_mono.ref.s16le
    // ```
    const MONO_48K: &[u8] = include_bytes!("../tests/fixtures/ogg_opus/mono_48k.opus");
    const MONO_16K: &[u8] = include_bytes!("../tests/fixtures/ogg_opus/mono_16k.opus");
    const MONO_8K_ODD: &[u8] = include_bytes!("../tests/fixtures/ogg_opus/mono_8k_odd.opus");
    const STEREO_48K: &[u8] = include_bytes!("../tests/fixtures/ogg_opus/stereo_48k.opus");
    const VORBIS: &[u8] = include_bytes!("../tests/fixtures/ogg_opus/mono_48k.vorbis.ogg");
    const MONO_48K_REFERENCE: &[u8] =
        include_bytes!("../tests/fixtures/ogg_opus/mono_48k.ref.s16le");
    const STEREO_48K_REFERENCE: &[u8] =
        include_bytes!("../tests/fixtures/ogg_opus/stereo_48k_mono.ref.s16le");

    fn samples(wav: &[u8]) -> Vec<i16> {
        reference(&wav[44..])
    }

    fn reference(bytes: &[u8]) -> Vec<i16> {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| i16::from_le_bytes(pair))
            .collect()
    }

    /// Signal to noise ratio of `decoded` against `expected`, in dB: the energy of the reference over the
    /// energy of the difference.
    fn snr_db(expected: &[i16], decoded: &[i16]) -> f64 {
        assert_eq!(expected.len(), decoded.len());
        let signal: f64 = expected.iter().map(|&s| f64::from(s).powi(2)).sum();
        let noise: f64 = expected
            .iter()
            .zip(decoded)
            .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
            .sum();
        10.0 * (signal / noise.max(1e-9)).log10()
    }

    fn packets_of(bytes: &[u8]) -> Vec<Vec<u8>> {
        ogg_opus::read_stream(bytes).unwrap().packets
    }

    // ── known answers ──────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_mono_stream_decodes_to_granule_minus_pre_skip_samples_at_48_khz() {
        // The final granule position is 72312 and the pre-skip 312, so exactly 1.5 s: 72000 samples.
        let (wav, info) = normalise(MONO_48K).unwrap();
        assert_eq!(
            info,
            WavInfo {
                sample_rate: 48_000,
                channels: 1,
                duration_ms: 1500
            }
        );
        assert_eq!(samples(&wav).len(), 72_000);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(wav.len(), 44 + 72_000 * 2);
    }

    #[test]
    fn the_wav_header_is_the_one_a_prompt_has_and_normalising_it_changes_nothing() {
        let (wav, info) = normalise(MONO_48K).unwrap();
        let (again, again_info) = crate::wav::normalise(&wav).unwrap();
        assert_eq!(again, wav);
        assert_eq!(again_info, info);
    }

    #[test]
    fn every_source_rate_is_decoded_at_48_khz_with_the_sample_count_the_granule_gives() {
        // `ffmpeg -i x.opus -f s16le` counted 72000, 72000 and 65760 samples per channel for these three
        // (ogg_opus), whatever rate they were encoded from: the 8 kHz one is 1.37 s.
        for (name, bytes, count) in [
            ("mono_16k", MONO_16K, 72_000),
            ("mono_8k_odd", MONO_8K_ODD, 65_760),
            ("stereo_48k", STEREO_48K, 72_000),
        ] {
            let (wav, info) = normalise(bytes).unwrap();
            assert_eq!(samples(&wav).len(), count, "{name}");
            assert_eq!(info.sample_rate, 48_000, "{name}");
            assert_eq!(info.channels, 1, "{name}: stereo is folded to mono");
        }
    }

    /// The decode against what libopus makes of the same file, at 48 kHz, so that no resampler is involved
    /// on either side. RFC 6716 section 6 defines conformance by a perceptual metric rather than bit
    /// exactness, and the two decoders do float to 16-bit rounding their own way, so the samples are
    /// compared with a tolerance: at most one least significant bit apart anywhere, and a signal to noise
    /// ratio of at least 70 dB. Measured: the mono file differs in 8 samples of 72000, each by one (about
    /// 108 dB); the stereo file, whose mean the fold truncates toward zero where the reference rounds it, in
    /// about half its samples by one (72 dB, which is what a rounding difference of that size makes of a
    /// signal this quiet). 70 dB is far above anything audible, while a wrong pre-skip, channel fold or
    /// gain falls below 30 dB (the control below).
    const MINIMUM_SNR_DB: f64 = 70.0;

    fn assert_matches_reference(decoded: &[i16], expected: &[i16], what: &str) {
        let ratio = snr_db(expected, decoded);
        let widest = expected
            .iter()
            .zip(decoded)
            .map(|(&a, &b)| (i32::from(a) - i32::from(b)).abs())
            .max()
            .unwrap_or_default();
        assert!(
            ratio >= MINIMUM_SNR_DB && widest <= 1,
            "{what}: {ratio:.1} dB, widest difference {widest}"
        );
    }

    #[test]
    fn a_mono_decode_matches_the_reference_decoder() {
        let (wav, _) = normalise(MONO_48K).unwrap();
        assert_matches_reference(&samples(&wav), &reference(MONO_48K_REFERENCE), "mono");
    }

    #[test]
    fn a_stereo_decode_folded_to_mono_matches_the_reference_decoder() {
        // The two channels carry different tones (440 and 880 Hz), so a fold that took one channel, or
        // summed without halving, would be far from the reference, which folds with the mean.
        let (wav, _) = normalise(STEREO_48K).unwrap();
        assert_matches_reference(&samples(&wav), &reference(STEREO_48K_REFERENCE), "stereo");
    }

    #[test]
    fn the_snr_check_is_able_to_fail() {
        // A control for the two above: the reference shifted by 24 samples (half a millisecond, a pre-skip
        // that was wrong by that much) is a different signal and the metric says so, so a high ratio is
        // not a property of the metric.
        let expected = reference(MONO_48K_REFERENCE);
        let mut shifted = expected.clone();
        shifted.rotate_left(24);
        assert!(snr_db(&expected, &shifted) < 30.0);
        assert_matches_reference(&expected, &expected, "the reference against itself");
    }

    // ── pre-skip and end trimming ───────────────────────────────────────────────────────────────

    #[test]
    fn the_end_is_trimmed_to_the_final_granule_position() {
        // The same packets, said to end 1000 samples sooner: the output is 1000 samples shorter and is the
        // head of the full decode, which also shows pre-skip is applied in both.
        let packets = packets_of(MONO_48K);
        let full = samples(&normalise(MONO_48K).unwrap().0);
        let trimmed = test_support::stream(1, 312, &packets, 72_312 - 1000);
        let (wav, info) = normalise(&trimmed).unwrap();
        assert_eq!(samples(&wav), full[..71_000]);
        assert_eq!(info.duration_ms, 1479);
    }

    #[test]
    fn the_pre_skip_is_dropped_from_the_front() {
        // A different pre-skip over the same packets and the same final position shifts the start.
        let packets = packets_of(MONO_48K);
        let full = samples(&normalise(MONO_48K).unwrap().0);
        let shifted = test_support::stream(1, 412, &packets, 72_312);
        let (wav, _) = normalise(&shifted).unwrap();
        assert_eq!(samples(&wav), full[100..]);
    }

    #[test]
    fn a_stream_that_ends_inside_its_pre_skip_holds_no_audio() {
        let packets = packets_of(MONO_48K);
        let stream = test_support::stream(1, 312, &packets, 312);
        assert_eq!(normalise(&stream), Err(AnswerAudioError::Empty));
        // Control: one granule more is audio.
        let stream = test_support::stream(1, 312, &packets, 313);
        assert_eq!(samples(&normalise(&stream).unwrap().0).len(), 1);
    }

    // ── what is refused, each beside a file that plays ───────────────────────────────────────────

    #[test]
    fn a_vorbis_file_is_refused_and_an_opus_one_beside_it_plays() {
        assert!(normalise(MONO_48K).is_ok(), "control");
        assert_eq!(normalise(VORBIS), Err(AnswerAudioError::NotOpus));
    }

    #[test]
    fn a_stream_cut_short_is_refused_and_the_whole_file_plays() {
        assert!(normalise(STEREO_48K).is_ok(), "control");
        for length in [30, 100, STEREO_48K.len() / 2, STEREO_48K.len() - 1] {
            assert_eq!(
                normalise(&STEREO_48K[..length]),
                Err(AnswerAudioError::Truncated),
                "{length} bytes"
            );
        }
    }

    #[test]
    fn a_page_with_a_bad_checksum_is_refused_and_the_clean_file_plays() {
        assert!(normalise(MONO_48K).is_ok(), "control");
        let mut corrupt = MONO_48K.to_vec();
        let middle = corrupt.len() / 2;
        corrupt[middle] ^= 0x55;
        assert!(matches!(
            normalise(&corrupt),
            Err(AnswerAudioError::Corrupt(reason)) if reason.contains("checksum")
        ));
    }

    #[test]
    fn a_packet_that_is_not_opus_is_refused_with_a_good_checksum_and_the_real_packets_play() {
        assert!(normalise(MONO_48K).is_ok(), "control");
        let mut packets = packets_of(MONO_48K);
        // A code 3 TOC byte that says 63 frames follow, which no Opus packet of this size can hold.
        packets[10] = vec![0b0000_0011, 63];
        let stream = test_support::stream(1, 312, &packets, 72_312);
        assert!(matches!(
            normalise(&stream),
            Err(AnswerAudioError::Corrupt(_))
        ));
        packets[10] = Vec::new();
        let stream = test_support::stream(1, 312, &packets, 72_312);
        assert!(matches!(
            normalise(&stream),
            Err(AnswerAudioError::Corrupt(reason)) if reason.contains("empty")
        ));
    }

    #[test]
    fn a_stream_declaring_more_than_a_prompt_may_be_is_refused_before_it_is_decoded() {
        let packets = packets_of(MONO_48K);
        // One sample over the limit, then exactly the limit: the second is not refused for its length. The
        // limit is a parameter so the file need not be twenty megabytes; the packets are only 1.5 s, so
        // an accepted one decodes to what they hold.
        let over = test_support::stream(1, 312, &packets, 312 + 72_000 + 1);
        assert_eq!(
            normalise_within(&over, 72_000),
            Err(AnswerAudioError::TooLong {
                seconds: 1,
                limit_seconds: 1
            })
        );
        let at = test_support::stream(1, 312, &packets, 312 + 72_000);
        assert_eq!(
            samples(&normalise_within(&at, 72_000).unwrap().0).len(),
            72_000
        );
        // And with the real limit: a stream declaring a day of audio.
        let day = test_support::stream(1, 312, &packets, 48_000 * 86_400);
        assert!(matches!(
            normalise(&day),
            Err(AnswerAudioError::TooLong {
                seconds: 86_399..=86_400,
                ..
            })
        ));
        // Not decoded: the refusal needs no valid audio, so garbage packets get the same answer.
        let garbage = test_support::stream(1, 312, &[vec![0xff; 40]], 48_000 * 86_400);
        assert!(matches!(
            normalise(&garbage),
            Err(AnswerAudioError::TooLong { .. })
        ));
    }

    #[test]
    fn a_granule_that_lies_low_cannot_make_the_decode_bigger_than_the_limit() {
        let packets = packets_of(MONO_48K);
        // The stream says it is 0.2 s long and holds 1.5 s of packets, with a limit of 0.5 s: past the
        // check on the declared length, so only the decode-time limit stops it.
        let lying = test_support::stream(1, 312, &packets, 312 + 9_600);
        assert_eq!(
            normalise_within(&lying, 24_000),
            Err(AnswerAudioError::DecodedTooLarge)
        );
        // Control: the same limit and the same stream, told honestly, is within the limit and plays; and
        // so does the lying stream when the limit is big enough to hold what it carries.
        let honest = test_support::stream(1, 312, &packets[..20], 312 + 9_600);
        assert!(normalise_within(&honest, 24_000).is_ok());
        assert_eq!(
            samples(&normalise_within(&lying, 72_000).unwrap().0).len(),
            9_600,
            "trimmed to what it declares"
        );
    }

    #[test]
    fn a_stream_shorter_than_it_declares_plays_what_it_holds() {
        let packets = packets_of(MONO_48K);
        let short = test_support::stream(1, 312, &packets[..10], 312 + 72_000);
        let (wav, _) = normalise(&short).unwrap();
        // Ten 20 ms packets are 9600 samples and the first 312 are warm-up.
        assert_eq!(samples(&wav).len(), 9_600 - 312);
    }

    #[test]
    fn a_stream_with_no_audio_packets_is_empty() {
        let none = test_support::stream(1, 312, &[], 0);
        // Not valid as a stream (no EOS page), so it is cut short rather than empty.
        assert_eq!(normalise(&none), Err(AnswerAudioError::Truncated));
        let one = test_support::stream(1, 312, &[vec![0xf8, 0xff, 0xfe]], 0);
        assert_eq!(normalise(&one), Err(AnswerAudioError::Empty));
    }

    // ── the format is read from the bytes ───────────────────────────────────────────────────────

    /// A whole 16-bit mono 8 kHz WAV of `count` samples.
    fn a_wav(count: u32) -> Vec<u8> {
        let mut wav = crate::wav::pcm16_header(1, 8_000, count * 2)
            .unwrap()
            .to_vec();
        wav.extend((0..count).flat_map(|sample| ((sample % 100) as i16).to_le_bytes()));
        wav
    }

    #[test]
    fn a_wav_is_normalised_exactly_as_it_always_was() {
        let wav = a_wav(800);
        assert_eq!(
            normalise(&wav).unwrap(),
            crate::wav::normalise(&wav).unwrap()
        );
        // A WAV in another encoding goes through the same conversion.
        let mut mulaw = b"RIFF".to_vec();
        mulaw.extend_from_slice(&(36_u32 + 8).to_le_bytes());
        mulaw.extend_from_slice(b"WAVEfmt ");
        mulaw.extend_from_slice(&16_u32.to_le_bytes());
        mulaw.extend_from_slice(&7_u16.to_le_bytes());
        mulaw.extend_from_slice(&1_u16.to_le_bytes());
        mulaw.extend_from_slice(&8_000_u32.to_le_bytes());
        mulaw.extend_from_slice(&8_000_u32.to_le_bytes());
        mulaw.extend_from_slice(&1_u16.to_le_bytes());
        mulaw.extend_from_slice(&8_u16.to_le_bytes());
        mulaw.extend_from_slice(b"data");
        mulaw.extend_from_slice(&8_u32.to_le_bytes());
        mulaw.extend_from_slice(&[0xff; 8]);
        assert_eq!(
            normalise(&mulaw).unwrap(),
            crate::wav::normalise(&mulaw).unwrap()
        );
    }

    #[test]
    fn a_wav_refusal_keeps_its_own_reason_and_garbage_is_neither_format() {
        assert_eq!(
            normalise(&a_wav(0)[..30]),
            Err(AnswerAudioError::Wav(WavError::Truncated))
        );
        assert_eq!(
            normalise(b"this is not audio"),
            Err(AnswerAudioError::UnknownFormat)
        );
        assert_eq!(normalise(b""), Err(AnswerAudioError::UnknownFormat));
        assert!(normalise(&a_wav(80)).is_ok(), "control");
    }

    #[test]
    fn the_format_is_decided_by_the_bytes_not_by_a_name() {
        // An Ogg Opus file is Ogg Opus however it is labelled, and a WAV is a WAV: there is no label here to
        // consult, so the same bytes give the same answer.
        assert!(normalise(MONO_48K).is_ok());
        assert!(normalise(&a_wav(80)).is_ok());
        let mut relabelled = MONO_48K.to_vec();
        relabelled[..4].copy_from_slice(b"RIFF");
        assert_eq!(normalise(&relabelled), Err(AnswerAudioError::UnknownFormat));
    }

    #[test]
    fn what_an_ogg_opus_decode_takes_is_what_a_prompt_may_be() {
        // The limit is the prompt's own: a stream filling it exactly makes a WAV of exactly the limit.
        assert_eq!(WAV_HEADER_BYTES + MAX_DECODED_SAMPLES * 2, MAX_PROMPT_BYTES);
    }
}
