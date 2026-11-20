//! In-memory inspection of a single, finished Ogg Opus logical stream: how many channels it holds and how
//! long it plays, measured from the file and never taken on trust.
//!
//! What the media engine writes for a recorded call is one Ogg Opus stream (RFC 3533 pages, RFC 7845
//! mapping): an `OpusHead` page, an `OpusTags` page and then the audio, the last page carrying the
//! end-of-stream flag once the engine has closed the file. That flag is how a file still being written is
//! told from a finished one, so [`inspect`] answers [`OggOpusError::Unfinished`] for the former and the
//! caller reads it again.
//!
//! [`read_stream`] is the same walk that also hands back the audio packets, for a caller that decodes them
//! (a remote announcement's answer). There is one parser: [`inspect`] is that walk without collecting.
//!
//! The reader is hand-written over `std` rather than a crate: it only has to walk page headers, check each
//! page's CRC and read two fields, and a dependency would be a larger decision than that.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OggOpusInfo {
    pub channels: u8,
    pub pre_skip: u16,
    pub input_sample_rate: u32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OggOpusError {
    NotOgg,
    NoOpusHead,
    Unsupported(&'static str),
    Unfinished,
    Corrupt(&'static str),
}

impl fmt::Display for OggOpusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOgg => formatter.write_str("input does not start with an Ogg page"),
            Self::NoOpusHead => formatter.write_str("first page lacks a valid BOS OpusHead"),
            Self::Unsupported(reason) => write!(formatter, "unsupported Ogg Opus stream: {reason}"),
            Self::Unfinished => formatter.write_str("Ogg Opus stream is unfinished"),
            Self::Corrupt(reason) => write!(formatter, "corrupt Ogg Opus stream: {reason}"),
        }
    }
}

impl std::error::Error for OggOpusError {}

fn field<const SIZE: usize>(bytes: &[u8], offset: usize) -> Result<[u8; SIZE], OggOpusError> {
    let end = offset
        .checked_add(SIZE)
        .ok_or(OggOpusError::Corrupt("field offset overflow"))?;
    bytes
        .get(offset..end)
        .and_then(|value| value.try_into().ok())
        .ok_or(OggOpusError::Corrupt("missing field"))
}

/// The CRC-32 of RFC 3533 section 6: polynomial 0x04C11DB7, initial value 0, not reflected, no final xor.
const CHECKSUM_TABLE: [u32; 256] = {
    let mut table = [0_u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut checksum = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            checksum = if checksum & 0x8000_0000 != 0 {
                (checksum << 1) ^ 0x04c1_1db7
            } else {
                checksum << 1
            };
            bit += 1;
        }
        table[index] = checksum;
        index += 1;
    }
    table
};

/// The checksum of a whole page, computed with its four CRC bytes (offsets 22 to 25) taken as zero.
fn page_checksum(bytes: &[u8]) -> u32 {
    let mut checksum = 0_u32;
    for (offset, &byte) in bytes.iter().enumerate() {
        let byte = if (22..26).contains(&offset) { 0 } else { byte };
        let index = usize::from((checksum >> 24) as u8 ^ byte);
        checksum = (checksum << 8) ^ CHECKSUM_TABLE.get(index).copied().unwrap_or_default();
    }
    checksum
}

struct Page<'a> {
    flags: u8,
    granule: i64,
    serial_number: u32,
    sequence_number: u32,
    segments: &'a [u8],
    body: &'a [u8],
    length: usize,
}

fn read_page(bytes: &[u8], first_page: bool) -> Result<Page<'_>, OggOpusError> {
    // Short tails are unfinished even when they do not contain a capture pattern.
    if first_page && bytes.get(..4) != Some(b"OggS".as_slice()) {
        return Err(OggOpusError::NotOgg);
    }
    if bytes.len() < 27 {
        return Err(OggOpusError::Unfinished);
    }
    if bytes.get(..4) != Some(b"OggS".as_slice()) {
        return Err(OggOpusError::Corrupt("invalid page capture pattern"));
    }
    let [segment_count] = field::<1>(bytes, 26)?;
    let body_offset = 27_usize
        .checked_add(usize::from(segment_count))
        .ok_or(OggOpusError::Corrupt("segment table overflow"))?;
    let segments = bytes.get(27..body_offset).ok_or(OggOpusError::Unfinished)?;
    let body_length = segments.iter().try_fold(0_usize, |length, &segment| {
        length
            .checked_add(usize::from(segment))
            .ok_or(OggOpusError::Corrupt("body length overflow"))
    })?;
    let length = body_offset
        .checked_add(body_length)
        .ok_or(OggOpusError::Corrupt("page length overflow"))?;
    let whole_page = bytes.get(..length).ok_or(OggOpusError::Unfinished)?;
    if page_checksum(whole_page) != u32::from_le_bytes(field(bytes, 22)?) {
        return Err(OggOpusError::Corrupt("page checksum mismatch"));
    }
    if field::<1>(bytes, 4)? != [0] {
        return Err(OggOpusError::Corrupt("invalid Ogg page version"));
    }
    let [flags] = field::<1>(bytes, 5)?;
    if flags & !0x07 != 0 {
        return Err(OggOpusError::Corrupt("reserved page flags are set"));
    }
    let granule = i64::from_le_bytes(field(bytes, 6)?);
    if granule < -1 {
        return Err(OggOpusError::Corrupt("negative granule position"));
    }
    Ok(Page {
        flags,
        granule,
        serial_number: u32::from_le_bytes(field(bytes, 14)?),
        sequence_number: u32::from_le_bytes(field(bytes, 18)?),
        segments,
        body: whole_page
            .get(body_offset..)
            .ok_or(OggOpusError::Corrupt("missing page body"))?,
        length,
    })
}

fn read_opus_head(page: &Page<'_>) -> Result<OggOpusInfo, OggOpusError> {
    if page.flags & 0x02 == 0 || page.flags & 0x01 != 0 {
        return Err(OggOpusError::NoOpusHead);
    }
    let mut packet_length = 0_usize;
    let mut packet_finished = false;
    for &segment in page.segments {
        packet_length = packet_length
            .checked_add(usize::from(segment))
            .ok_or(OggOpusError::Corrupt("header packet length overflow"))?;
        if segment < 255 {
            packet_finished = true;
            break;
        }
    }
    let head = page
        .body
        .get(..packet_length)
        .ok_or(OggOpusError::NoOpusHead)?;
    if !packet_finished || head.len() < 19 || head.get(..8) != Some(b"OpusHead".as_slice()) {
        return Err(OggOpusError::NoOpusHead);
    }
    let [version] = field::<1>(head, 8)?;
    if version >= 16 {
        return Err(OggOpusError::Unsupported("OpusHead major version"));
    }
    let [channels] = field::<1>(head, 9)?;
    if channels == 0 || channels > 2 {
        return Err(OggOpusError::Unsupported(
            "channel count must be one or two",
        ));
    }
    if field::<1>(head, 18)? != [0] {
        return Err(OggOpusError::Unsupported(
            "channel mapping family must be zero",
        ));
    }
    Ok(OggOpusInfo {
        channels,
        pre_skip: u16::from_le_bytes(field(head, 10)?),
        input_sample_rate: u32::from_le_bytes(field(head, 12)?),
        duration_ms: 0,
    })
}

/// A finished Ogg Opus stream read whole: what [`inspect`] reports, plus the audio packets to decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OggOpusStream {
    pub info: OggOpusInfo,
    /// The audio packets in order, after the `OpusHead` and `OpusTags` packets.
    pub packets: Vec<Vec<u8>>,
    /// The granule position of the last page that has one: the number of 48 kHz samples per channel the
    /// stream plays *including* the pre-skip (RFC 7845 section 4). A page that carries none is skipped.
    pub end_granule: i64,
}

/// Inspect every complete page, verifying checksums before interpreting its contents.
/// A partial first capture pattern is `NotOgg`; a recognized but truncated page is
/// `Unfinished`. Later tails shorter than a page header are also `Unfinished`.
pub fn inspect(bytes: &[u8]) -> Result<OggOpusInfo, OggOpusError> {
    walk(bytes, None).map(|(information, _)| information)
}

/// Read a finished stream like [`inspect`] does, with every check it makes, and keep the audio packets.
///
/// The second packet must be `OpusTags` (RFC 7845 section 5.2), which [`inspect`] does not insist on, so a
/// stream that has an `OpusHead` and then something else is refused here.
pub fn read_stream(bytes: &[u8]) -> Result<OggOpusStream, OggOpusError> {
    let mut packets = Vec::new();
    let (info, end_granule) = walk(bytes, Some(&mut packets))?;
    let mut packets = packets.into_iter();
    // The first is the OpusHead, which `walk` has already read from its page.
    packets.next();
    match packets.next() {
        Some(tags) if tags.starts_with(b"OpusTags") => {}
        Some(_) => return Err(OggOpusError::Corrupt("second packet is not OpusTags")),
        None => return Err(OggOpusError::Corrupt("missing OpusTags packet")),
    }
    Ok(OggOpusStream {
        info,
        packets: packets.collect(),
        end_granule,
    })
}

/// Walk every page. With `packets`, each complete packet is appended to it, in order, the two header
/// packets included; the lacing values of RFC 3533 section 6 end one at the first value under 255.
fn walk(
    bytes: &[u8],
    mut packets: Option<&mut Vec<Vec<u8>>>,
) -> Result<(OggOpusInfo, i64), OggOpusError> {
    let first_page = read_page(bytes, true)?;
    if first_page.sequence_number != 0 {
        return Err(OggOpusError::Corrupt("first page sequence must be zero"));
    }
    let mut information = read_opus_head(&first_page)?;
    let serial_number = first_page.serial_number;
    let mut remaining = bytes;
    let mut page_number = 0_u64;
    let mut packet_pending = false;
    let mut current_packet = Vec::new();
    let mut end_granule = 0_i64;
    let mut ended = false;
    while !remaining.is_empty() {
        let page = if page_number == 0 {
            read_page(remaining, true)?
        } else {
            read_page(remaining, false)?
        };
        if ended {
            return Err(OggOpusError::Corrupt("page follows EOS"));
        }
        if page.serial_number != serial_number {
            return Err(OggOpusError::Corrupt(
                "logical stream serial number changed",
            ));
        }
        if u64::from(page.sequence_number) != page_number {
            return Err(OggOpusError::Corrupt("page sequence is not consecutive"));
        }
        if page_number != 0 && page.flags & 0x02 != 0 {
            return Err(OggOpusError::Corrupt("second BOS page"));
        }
        if (page.flags & 0x01 != 0) != packet_pending {
            return Err(OggOpusError::Corrupt("packet continuation flag mismatch"));
        }
        if let Some(&last_segment) = page.segments.last() {
            packet_pending = last_segment == 255;
        }
        if let Some(packets) = packets.as_deref_mut() {
            let mut body = page.body;
            for &segment in page.segments {
                let (part, rest) =
                    body.split_at_checked(usize::from(segment))
                        .ok_or(OggOpusError::Corrupt(
                            "segment table is longer than the page body",
                        ))?;
                current_packet.extend_from_slice(part);
                body = rest;
                if segment < 255 {
                    packets.push(std::mem::take(&mut current_packet));
                }
            }
        }
        ended = page.flags & 0x04 != 0;
        if ended && packet_pending {
            return Err(OggOpusError::Corrupt("EOS leaves an incomplete packet"));
        }
        if page.granule != -1 {
            end_granule = page.granule;
        }
        remaining = remaining
            .get(page.length..)
            .ok_or(OggOpusError::Corrupt("page boundary overflow"))?;
        page_number = page_number
            .checked_add(1)
            .ok_or(OggOpusError::Corrupt("page count overflow"))?;
    }
    if !ended {
        return Err(OggOpusError::Unfinished);
    }
    let played_samples = u64::try_from(
        end_granule
            .saturating_sub(i64::from(information.pre_skip))
            .max(0),
    )
    .map_err(|_| OggOpusError::Corrupt("invalid played sample count"))?;
    // Divide first to avoid overflow even for the largest signed granule position.
    information.duration_ms =
        (played_samples / 48_000) * 1_000 + ((played_samples % 48_000) * 1_000) / 48_000;
    Ok((information, end_granule))
}

/// Streams built by hand for tests of whatever reads this module's output.
#[cfg(test)]
pub(crate) mod test_support {
    use super::page_checksum;

    fn page(sequence_number: u32, flags: u8, granule: i64, packet: &[u8]) -> Vec<u8> {
        // RFC 3533 lacing: 255 for every full segment, then the remainder, which ends the packet.
        let mut segments = vec![255_u8; packet.len() / 255];
        segments.push((packet.len() % 255) as u8);
        assert!(
            segments.len() <= 255,
            "a packet this test builds fits one page"
        );
        let mut bytes = b"OggS".to_vec();
        bytes.extend_from_slice(&[0, flags]);
        bytes.extend_from_slice(&granule.to_le_bytes());
        bytes.extend_from_slice(&7_u32.to_le_bytes());
        bytes.extend_from_slice(&sequence_number.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.push(segments.len() as u8);
        bytes.extend_from_slice(&segments);
        bytes.extend_from_slice(packet);
        let checksum = page_checksum(&bytes);
        bytes[22..26].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    /// A finished stream of `packets` (one to a page) behind an `OpusHead` and an `OpusTags`, ending at
    /// `final_granule`. The packets are the caller's, so a test can take them from a file an independent
    /// encoder wrote and say something different about how long they play.
    pub(crate) fn stream(
        channels: u8,
        pre_skip: u16,
        packets: &[Vec<u8>],
        final_granule: i64,
    ) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, channels]);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000_u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let mut bytes = page(0, 2, 0, &head);
        bytes.extend(page(1, 0, 0, b"OpusTags\0\0\0\0\0\0\0\0"));
        for (index, packet) in packets.iter().enumerate() {
            let last = index + 1 == packets.len();
            let sequence_number = u32::try_from(index + 2).unwrap_or(u32::MAX);
            bytes.extend(page(
                sequence_number,
                if last { 4 } else { 0 },
                if last { final_granule } else { -1 },
                packet,
            ));
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files written by `ffmpeg` (libopus), an encoder that shares nothing with this reader. Each was
    /// decoded back to s16le with `ffmpeg` and the samples counted: 72000, 72000 and 65760 per channel.
    ///
    /// ```text
    /// ffmpeg -f lavfi -i sine=frequency=440:duration=1.5:sample_rate=48000 \
    ///        -f lavfi -i sine=frequency=880:duration=1.5:sample_rate=48000 \
    ///        -filter_complex "[0:a][1:a]join=inputs=2:channel_layout=stereo" -c:a libopus -b:a 32k stereo_48k.opus
    /// ffmpeg -f lavfi -i sine=frequency=440:duration=1.5:sample_rate=16000 -c:a libopus -b:a 16k -ac 1 mono_16k.opus
    /// ffmpeg -f lavfi -i sine=frequency=440:duration=1.37:sample_rate=8000 -c:a libopus -b:a 16k -ac 1 mono_8k_odd.opus
    /// ```
    ///
    /// `ffprobe` reports 1.5065 s for the first two, which is the last granule position without the
    /// 312-sample pre-skip taken off; the decoder's output is the 1.5 s asserted here.
    fn fixture(name: &str) -> Vec<u8> {
        match name {
            "stereo_48k.opus" => {
                include_bytes!("../tests/fixtures/ogg_opus/stereo_48k.opus").to_vec()
            }
            "mono_16k.opus" => include_bytes!("../tests/fixtures/ogg_opus/mono_16k.opus").to_vec(),
            "mono_8k_odd.opus" => {
                include_bytes!("../tests/fixtures/ogg_opus/mono_8k_odd.opus").to_vec()
            }
            other => panic!("no fixture named {other}"),
        }
    }

    fn page_ranges(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
        let mut ranges = Vec::new();
        let mut offset = 0;
        while offset < bytes.len() {
            let page = read_page(&bytes[offset..], offset == 0).unwrap();
            ranges.push(offset..offset + page.length);
            offset += page.length;
        }
        ranges
    }

    fn recompute_page_checksum(bytes: &mut [u8]) {
        let checksum = page_checksum(bytes);
        bytes[22..26].copy_from_slice(&checksum.to_le_bytes());
    }

    fn build_page(sequence_number: u32, flags: u8, granule: i64, body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 255);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"OggS");
        bytes.extend_from_slice(&[0, flags]);
        bytes.extend_from_slice(&granule.to_le_bytes());
        bytes.extend_from_slice(&123_u32.to_le_bytes());
        bytes.extend_from_slice(&sequence_number.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.push(u8::from(!body.is_empty()));
        if !body.is_empty() {
            bytes.push(body.len() as u8);
        }
        bytes.extend_from_slice(body);
        recompute_page_checksum(&mut bytes);
        bytes
    }

    fn minimal_stream(granule: i64) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 2]);
        head.extend_from_slice(&312_u16.to_le_bytes());
        head.extend_from_slice(&48_000_u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let mut bytes = build_page(0, 2, 0, &head);
        bytes.extend(build_page(1, 0, 0, b"OpusTags\0\0\0\0\0\0\0\0"));
        bytes.extend(build_page(2, 4, granule, &[]));
        bytes
    }

    #[test]
    fn known_answers() {
        for (name, channels, input_sample_rate, duration_ms) in [
            ("stereo_48k.opus", 2, 48_000, 1500),
            ("mono_16k.opus", 1, 16_000, 1500),
            ("mono_8k_odd.opus", 1, 8_000, 1370),
        ] {
            assert_eq!(
                inspect(&fixture(name)),
                Ok(OggOpusInfo {
                    channels,
                    pre_skip: 312,
                    input_sample_rate,
                    duration_ms
                })
            );
        }
    }

    #[test]
    fn empty_and_garbage_are_not_ogg() {
        let bytes = minimal_stream(1272);
        assert!(inspect(&bytes).is_ok());
        assert_eq!(inspect(&bytes[..0]), Err(OggOpusError::NotOgg));
        let mut garbage = bytes;
        garbage[..4].copy_from_slice(b"nope");
        assert_eq!(inspect(&garbage), Err(OggOpusError::NotOgg));
    }

    #[test]
    fn truncations() {
        let bytes = fixture("stereo_48k.opus");
        assert!(inspect(&bytes).is_ok());
        let ranges = page_ranges(&bytes);
        let last = ranges.last().unwrap();
        // Fewer than four capture bytes are NotOgg; all recognized partial
        // pages and complete prefixes lacking EOS are Unfinished.
        for length in [1, 3] {
            assert_eq!(inspect(&bytes[..length]), Err(OggOpusError::NotOgg));
        }
        for length in [
            4,
            20,
            27,
            ranges[0].end - 1,
            ranges[0].end,
            ranges[1].end,
            last.start + 10,
            last.start + (last.end - last.start) / 2,
            bytes.len() - 1,
        ] {
            assert_eq!(
                inspect(&bytes[..length]),
                Err(OggOpusError::Unfinished),
                "prefix {length}"
            );
        }
        let mut trailing = bytes;
        trailing.extend_from_slice(b"tail");
        assert_eq!(inspect(&trailing), Err(OggOpusError::Unfinished));
    }

    #[test]
    fn missing_eos() {
        let mut bytes = fixture("stereo_48k.opus");
        assert!(inspect(&bytes).is_ok());
        let last = page_ranges(&bytes).pop().unwrap();
        bytes[last.start + 5] &= !4;
        recompute_page_checksum(&mut bytes[last]);
        assert_eq!(inspect(&bytes), Err(OggOpusError::Unfinished));
    }

    #[test]
    fn flipped_body_byte() {
        let mut bytes = fixture("stereo_48k.opus");
        assert!(inspect(&bytes).is_ok());
        let last = page_ranges(&bytes).pop().unwrap();
        bytes[last.end - 1] ^= 1;
        assert!(matches!(inspect(&bytes), Err(OggOpusError::Corrupt(_))));
    }

    #[test]
    fn wrong_serial_on_second_page() {
        let mut bytes = fixture("stereo_48k.opus");
        assert!(inspect(&bytes).is_ok());
        let second = page_ranges(&bytes)[1].clone();
        bytes[second.start + 14] ^= 1;
        recompute_page_checksum(&mut bytes[second]);
        assert!(matches!(inspect(&bytes), Err(OggOpusError::Corrupt(_))));
    }

    #[test]
    fn minimal_duration_and_empty_stream() {
        assert_eq!(inspect(&minimal_stream(960 + 312)).unwrap().duration_ms, 20);
        assert_eq!(inspect(&minimal_stream(0)).unwrap().duration_ms, 0);
        assert_eq!(inspect(&minimal_stream(311)).unwrap().duration_ms, 0);
        assert_eq!(
            inspect(&minimal_stream(i64::MAX)).unwrap().duration_ms,
            ((i64::MAX as u128 - 312) * 1000 / 48_000) as u64
        );
    }

    #[test]
    fn unsupported_head_fields() {
        let original = minimal_stream(1272);
        assert!(inspect(&original).is_ok());
        for (field_offset, value) in [(18, 1), (9, 3), (9, 0), (8, 16)] {
            let mut bytes = original.clone();
            let first = page_ranges(&bytes)[0].clone();
            bytes[28 + field_offset] = value;
            recompute_page_checksum(&mut bytes[first]);
            assert!(matches!(inspect(&bytes), Err(OggOpusError::Unsupported(_))));
        }
    }

    #[test]
    fn structural_errors_precede_missing_eos() {
        let original = minimal_stream(1272);
        assert!(inspect(&original).is_ok());
        for (offset, value) in [(4, 1), (5, 2), (18, 7)] {
            let mut bytes = original.clone();
            let second = page_ranges(&bytes)[1].clone();
            bytes.truncate(second.end);
            bytes[second.start + offset] = value;
            recompute_page_checksum(&mut bytes[second]);
            assert!(matches!(inspect(&bytes), Err(OggOpusError::Corrupt(_))));
        }
        let mut bytes = original;
        let last = page_ranges(&bytes).pop().unwrap();
        bytes[last.start + 6..last.start + 14].copy_from_slice(&(-2_i64).to_le_bytes());
        recompute_page_checksum(&mut bytes[last]);
        assert!(matches!(inspect(&bytes), Err(OggOpusError::Corrupt(_))));
    }

    #[test]
    fn missing_or_short_head() {
        let original = minimal_stream(1272);
        assert!(inspect(&original).is_ok());
        let mut bytes = original.clone();
        let first = page_ranges(&bytes)[0].clone();
        bytes[28] = b'x';
        recompute_page_checksum(&mut bytes[first.clone()]);
        assert_eq!(inspect(&bytes), Err(OggOpusError::NoOpusHead));
        let short = build_page(0, 2, 0, b"OpusHead");
        assert_eq!(inspect(&short), Err(OggOpusError::NoOpusHead));
        let mut bytes = original;
        bytes[5] = 0;
        recompute_page_checksum(&mut bytes[first]);
        assert_eq!(inspect(&bytes), Err(OggOpusError::NoOpusHead));
    }

    #[test]
    fn last_available_granule_and_trailing_head_bytes() {
        let mut bytes = minimal_stream(-1);
        let second = page_ranges(&bytes)[1].clone();
        bytes[second.start + 6..second.start + 14].copy_from_slice(&1272_i64.to_le_bytes());
        recompute_page_checksum(&mut bytes[second]);
        assert_eq!(inspect(&bytes).unwrap().duration_ms, 20);
        let first = page_ranges(&bytes)[0].clone();
        let mut head = bytes[28..first.end].to_vec();
        head.extend_from_slice(b"extension");
        let mut extended = build_page(0, 2, 0, &head);
        extended.extend_from_slice(&bytes[first.end..]);
        assert_eq!(inspect(&extended).unwrap().duration_ms, 20);
    }

    #[test]
    fn read_stream_yields_the_packets_an_independent_encoder_wrote() {
        // `ffprobe -count_packets -show_entries stream=nb_read_packets` on each file says 76, and it counts
        // audio packets only: the OpusHead and OpusTags are not among the packets read here either.
        for (name, audio_packets) in [("stereo_48k.opus", 76), ("mono_16k.opus", 76)] {
            let stream = read_stream(&fixture(name)).unwrap();
            assert_eq!(stream.packets.len(), audio_packets, "{name}");
            assert!(
                stream.packets.iter().all(|packet| !packet.is_empty()),
                "{name}"
            );
            assert_eq!(stream.end_granule, 72_312, "{name}");
            assert_eq!(stream.info, inspect(&fixture(name)).unwrap(), "{name}");
        }
    }

    #[test]
    fn read_stream_joins_a_packet_that_spans_pages() {
        // 600 bytes laced as 255 + 255 + 90 across two pages: the first page ends in a full segment, so the
        // packet continues on the next page, whose continuation flag says so.
        let head = {
            let mut head = b"OpusHead".to_vec();
            head.extend_from_slice(&[1, 1]);
            head.extend_from_slice(&312_u16.to_le_bytes());
            head.extend_from_slice(&48_000_u32.to_le_bytes());
            head.extend_from_slice(&[0, 0, 0]);
            head
        };
        let long_packet: Vec<u8> = (0..600_u32).map(|index| (index % 251) as u8).collect();
        let mut bytes = build_page(0, 2, 0, &head);
        bytes.extend(build_page(1, 0, 0, b"OpusTags\0\0\0\0\0\0\0\0"));
        let mut first = Vec::new();
        first.extend_from_slice(b"OggS");
        first.extend_from_slice(&[0, 0]);
        first.extend_from_slice(&(-1_i64).to_le_bytes());
        first.extend_from_slice(&123_u32.to_le_bytes());
        first.extend_from_slice(&2_u32.to_le_bytes());
        first.extend_from_slice(&[0; 4]);
        first.extend_from_slice(&[2, 255, 255]);
        first.extend_from_slice(&long_packet[..510]);
        recompute_page_checksum(&mut first);
        bytes.extend(first);
        let mut second = Vec::new();
        second.extend_from_slice(b"OggS");
        second.extend_from_slice(&[0, 1 | 4]);
        second.extend_from_slice(&1272_i64.to_le_bytes());
        second.extend_from_slice(&123_u32.to_le_bytes());
        second.extend_from_slice(&3_u32.to_le_bytes());
        second.extend_from_slice(&[0; 4]);
        second.extend_from_slice(&[1, 90]);
        second.extend_from_slice(&long_packet[510..]);
        recompute_page_checksum(&mut second);
        bytes.extend(second);
        let stream = read_stream(&bytes).unwrap();
        assert_eq!(stream.packets, vec![long_packet]);
        assert_eq!(stream.end_granule, 1272);
    }

    #[test]
    fn read_stream_insists_on_opus_tags_where_inspect_does_not() {
        let mut bytes = minimal_stream(1272);
        assert!(read_stream(&bytes).is_ok(), "control: the stream is valid");
        let second = page_ranges(&bytes)[1].clone();
        bytes[second.start + 28] = b'X';
        recompute_page_checksum(&mut bytes[second]);
        assert!(inspect(&bytes).is_ok());
        assert_eq!(
            read_stream(&bytes),
            Err(OggOpusError::Corrupt("second packet is not OpusTags"))
        );
    }

    #[test]
    fn read_stream_refuses_a_stream_with_no_opus_tags_packet() {
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 1]);
        head.extend_from_slice(&312_u16.to_le_bytes());
        head.extend_from_slice(&48_000_u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        let mut bytes = build_page(0, 2, 0, &head);
        bytes.extend(build_page(1, 4, 1272, &[]));
        assert!(inspect(&bytes).is_ok());
        assert_eq!(
            read_stream(&bytes),
            Err(OggOpusError::Corrupt("missing OpusTags packet"))
        );
    }
}
