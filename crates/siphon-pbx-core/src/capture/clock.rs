//! The clock an audio stream's RTP timestamps run on, read from the SDP captured with the call.
//!
//! Interarrival jitter in an RTCP report is counted in RTP timestamp units (RFC 3550 section
//! 6.4.1), so turning it into milliseconds needs the clock rate of the payload type the stream
//! carries: 8000 for G.711, 48000 for Opus, and so on.

/// What a call is read against when its SDP was not captured or names no usable audio payload:
/// narrowband telephony, which is what a PBX mostly carries. A guess, and only ever the last resort.
pub const FALLBACK_CLOCK_RATE: u32 = 8000;

/// The clock rate of the audio payload an SDP body negotiates: that of the first payload type on its
/// first `m=audio` line that carries speech (`telephone-event` and comfort noise do not, so they
/// never decide it). `None` when the body has no audio line or names nothing usable.
pub fn audio_clock_rate(sdp: &str) -> Option<u32> {
    let mut payload_types: Option<Vec<u8>> = None;
    let mut mappings: Vec<(u8, &str, u32)> = Vec::new();
    for line in sdp.lines() {
        let line = line.trim_end();
        if let Some(media) = line.strip_prefix("m=audio ") {
            if payload_types.is_none() {
                // m=audio <port> <protocol> <payload types...>
                payload_types = Some(
                    media
                        .split_whitespace()
                        .skip(2)
                        .filter_map(|token| token.parse().ok())
                        .collect(),
                );
            }
        } else if let Some(mapping) = line.strip_prefix("a=rtpmap:") {
            // a=rtpmap:<payload type> <encoding>/<clock rate>[/<channels>]
            let mut parts = mapping.splitn(2, ' ');
            let (Some(payload_type), Some(encoding)) = (parts.next(), parts.next()) else {
                continue;
            };
            let mut fields = encoding.trim().split('/');
            let (Some(name), Some(rate)) = (fields.next(), fields.next()) else {
                continue;
            };
            if let (Ok(payload_type), Ok(rate)) = (payload_type.parse(), rate.parse()) {
                mappings.push((payload_type, name, rate));
            }
        }
    }
    payload_types?.into_iter().find_map(|payload_type| {
        let mapped = mappings
            .iter()
            .find(|(candidate, _, _)| *candidate == payload_type);
        match mapped {
            Some((_, name, rate)) => rate_of(name, *rate),
            None => static_clock_rate(payload_type),
        }
    })
}

/// The RTP clock rate of an encoding, or `None` for one that carries no speech.
fn rate_of(name: &str, announced: u32) -> Option<u32> {
    if name.eq_ignore_ascii_case("telephone-event") || name.eq_ignore_ascii_case("CN") {
        return None;
    }
    // RFC 3551 section 4.5.2: G.722 samples at 16 kHz but its RTP clock is 8000, an error kept for
    // compatibility. A peer that writes 16000 in its rtpmap is still counting on the 8000 clock.
    if name.eq_ignore_ascii_case("G722") {
        return Some(8000);
    }
    (announced > 0).then_some(announced)
}

/// Static payload types (RFC 3551 table 4) that carry audio, which need no `a=rtpmap` line.
fn static_clock_rate(payload_type: u8) -> Option<u32> {
    match payload_type {
        // PCMU, GSM, G723, DVI4 8k, LPC, PCMA, G722 (8000 by RFC 3551), G728, G729.
        0 | 3 | 4 | 5 | 7 | 8 | 9 | 15 | 18 => Some(8000),
        6 => Some(16_000),
        16 => Some(11_025),
        17 => Some(22_050),
        // L16 stereo and mono.
        10 | 11 => Some(44_100),
        // 13 is comfort noise, and the rest are not audio or not assigned.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_static_payload_type_needs_no_rtpmap() {
        assert_eq!(
            audio_clock_rate("v=0\r\nm=audio 4000 RTP/AVP 0 8\r\n"),
            Some(8000)
        );
        assert_eq!(
            audio_clock_rate("m=audio 4000 RTP/AVP 11\r\n"),
            Some(44_100)
        );
    }

    #[test]
    fn opus_runs_on_a_48_khz_clock() {
        let sdp = "v=0\r\nm=audio 4000 RTP/SAVPF 111 63 0\r\na=rtpmap:111 opus/48000/2\r\na=rtpmap:63 red/48000/2\r\na=rtpmap:0 PCMU/8000\r\n";
        assert_eq!(audio_clock_rate(sdp), Some(48_000));
    }

    #[test]
    fn g722_is_8000_whatever_the_rtpmap_says() {
        // RFC 3551: the sampling rate is 16 kHz, the RTP clock is 8 kHz.
        assert_eq!(
            audio_clock_rate("m=audio 4000 RTP/AVP 9\r\na=rtpmap:9 G722/8000\r\n"),
            Some(8000)
        );
        assert_eq!(
            audio_clock_rate("m=audio 4000 RTP/AVP 9\r\na=rtpmap:9 G722/16000\r\n"),
            Some(8000)
        );
        assert_eq!(audio_clock_rate("m=audio 4000 RTP/AVP 9\r\n"), Some(8000));
    }

    #[test]
    fn telephone_event_and_comfort_noise_never_decide_the_clock() {
        let sdp = "m=audio 4000 RTP/AVP 101 13 111\r\na=rtpmap:101 telephone-event/8000\r\na=rtpmap:111 opus/48000/2\r\n";
        assert_eq!(audio_clock_rate(sdp), Some(48_000));
        assert_eq!(
            audio_clock_rate("m=audio 4000 RTP/AVP 101\r\na=rtpmap:101 telephone-event/8000\r\n"),
            None
        );
        assert_eq!(audio_clock_rate("m=audio 4000 RTP/AVP 13\r\n"), None);
    }

    #[test]
    fn a_body_without_usable_audio_names_no_clock() {
        assert_eq!(audio_clock_rate(""), None);
        assert_eq!(
            audio_clock_rate("m=video 4002 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n"),
            None
        );
        // A dynamic payload type with no rtpmap says nothing about its rate.
        assert_eq!(audio_clock_rate("m=audio 4000 RTP/AVP 96\r\n"), None);
    }

    #[test]
    fn only_the_first_audio_line_counts_and_video_is_ignored() {
        let sdp = "m=video 4002 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\nm=audio 4000 RTP/AVP 0\r\nm=audio 4004 RTP/AVP 111\r\na=rtpmap:111 opus/48000/2\r\n";
        assert_eq!(audio_clock_rate(sdp), Some(8000));
    }
}
