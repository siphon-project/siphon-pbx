//! Reading HEP3 packets.
//!
//! HEP (the Homer Encapsulation Protocol) is what siphon-sip and siphon-rtp send a capture
//! collector: one datagram per SIP message or RTCP report, wrapped in a small header that says where
//! it came from, when, and which call it belongs to. Version 3 is all this speaks; versions 1 and 2
//! are long superseded.
//!
//! Layout: the four bytes `HEP3`, a 16-bit total length, then chunks until the end. A chunk is a
//! 16-bit vendor, a 16-bit type, a 16-bit length that counts its own six-byte header, and the value.
//! Generic chunks are vendor 0; a vendor's own chunks are skipped here.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Chunk types under vendor 0, from the HEP3 specification.
mod chunk {
    pub const IP_FAMILY: u16 = 0x0001;
    pub const IP_PROTOCOL: u16 = 0x0002;
    pub const IPV4_SOURCE: u16 = 0x0003;
    pub const IPV4_DESTINATION: u16 = 0x0004;
    pub const IPV6_SOURCE: u16 = 0x0005;
    pub const IPV6_DESTINATION: u16 = 0x0006;
    pub const SOURCE_PORT: u16 = 0x0007;
    pub const DESTINATION_PORT: u16 = 0x0008;
    pub const TIMESTAMP_SECONDS: u16 = 0x0009;
    pub const TIMESTAMP_MICROSECONDS: u16 = 0x000a;
    pub const PROTOCOL_TYPE: u16 = 0x000b;
    pub const CAPTURE_AGENT_ID: u16 = 0x000c;
    pub const AUTHENTICATE_KEY: u16 = 0x000e;
    pub const PAYLOAD: u16 = 0x000f;
    pub const COMPRESSED_PAYLOAD: u16 = 0x0010;
    pub const CORRELATION_ID: u16 = 0x0011;
    pub const NODE_NAME: u16 = 0x0013;
}

/// The transport the captured packet travelled on.
pub const TRANSPORT_TCP: u8 = 6;
pub const TRANSPORT_UDP: u8 = 17;

/// What the payload is, from the HEP3 protocol-type chunk.
pub const PROTOCOL_SIP: u8 = 1;
pub const PROTOCOL_RTCP: u8 = 5;

/// Why a datagram was not a HEP3 packet this can store.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HepError {
    #[error("not a HEP3 packet")]
    NotHep3,
    #[error("the HEP3 packet says it is {declared} bytes but {actual} arrived")]
    LengthMismatch { declared: usize, actual: usize },
    #[error("a HEP3 chunk runs past the end of the packet")]
    TruncatedChunk,
    #[error("a HEP3 chunk of type {chunk:#06x} is {length} bytes, which does not fit its meaning")]
    MalformedChunk { chunk: u16, length: usize },
    #[error("the HEP3 packet carries a compressed payload, which is not supported")]
    CompressedPayload,
    #[error("the HEP3 packet has no {0} chunk")]
    Missing(&'static str),
}

/// One captured packet, as HEP delivered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub source: IpAddr,
    pub source_port: u16,
    pub destination: IpAddr,
    pub destination_port: u16,
    /// Seconds since the epoch, from the sender's clock.
    pub seconds: u32,
    pub microseconds: u32,
    /// SIP, RTCP, and so on (see [`PROTOCOL_SIP`]).
    pub protocol: u8,
    /// UDP or TCP (see [`TRANSPORT_UDP`]).
    pub transport: u8,
    /// Which capture agent sent it.
    pub capture_id: u32,
    /// The call this belongs to: the Call-ID for SIP, the correlation chunk for media.
    pub correlation_id: Option<String>,
    /// The sending node's name, when it sends one.
    pub node: Option<String>,
    pub payload: Vec<u8>,
}

fn take(bytes: &[u8], at: usize, length: usize) -> Result<&[u8], HepError> {
    bytes
        .get(at..at.checked_add(length).ok_or(HepError::TruncatedChunk)?)
        .ok_or(HepError::TruncatedChunk)
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, HepError> {
    let slice = take(bytes, at, 2)?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn value_u8(value: &[u8], chunk: u16) -> Result<u8, HepError> {
    match value {
        [single] => Ok(*single),
        other => Err(HepError::MalformedChunk {
            chunk,
            length: other.len(),
        }),
    }
}

fn value_u16(value: &[u8], chunk: u16) -> Result<u16, HepError> {
    match value {
        [high, low] => Ok(u16::from_be_bytes([*high, *low])),
        other => Err(HepError::MalformedChunk {
            chunk,
            length: other.len(),
        }),
    }
}

fn value_u32(value: &[u8], chunk: u16) -> Result<u32, HepError> {
    match value {
        [a, b, c, d] => Ok(u32::from_be_bytes([*a, *b, *c, *d])),
        other => Err(HepError::MalformedChunk {
            chunk,
            length: other.len(),
        }),
    }
}

fn value_text(value: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(value);
    let trimmed = text.trim_end_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Read a HEP3 datagram. The authentication key chunk, if any, is checked against `expected_key`
/// when one is configured; a packet with the wrong key is refused.
pub fn parse(bytes: &[u8], expected_key: Option<&str>) -> Result<Captured, HepError> {
    if bytes.get(0..4) != Some(b"HEP3") {
        return Err(HepError::NotHep3);
    }
    let declared = usize::from(u16_at(bytes, 4)?);
    if declared != bytes.len() {
        return Err(HepError::LengthMismatch {
            declared,
            actual: bytes.len(),
        });
    }

    let mut source: Option<IpAddr> = None;
    let mut destination: Option<IpAddr> = None;
    let mut source_port = None;
    let mut destination_port = None;
    let mut seconds = None;
    let mut microseconds = 0;
    let mut protocol = None;
    let mut transport = TRANSPORT_UDP;
    let mut capture_id = 0;
    let mut correlation_id = None;
    let mut node = None;
    let mut payload = None;
    let mut key = None;

    let mut at = 6;
    while at < bytes.len() {
        let vendor = u16_at(bytes, at)?;
        let kind = u16_at(bytes, at + 2)?;
        let length = usize::from(u16_at(bytes, at + 4)?);
        if length < 6 {
            return Err(HepError::MalformedChunk {
                chunk: kind,
                length,
            });
        }
        let value = take(bytes, at + 6, length - 6)?;
        at += length;
        if vendor != 0 {
            continue;
        }
        match kind {
            // The family is implied by which address chunks arrive; it is only checked for shape.
            chunk::IP_FAMILY => {
                let _ = value_u8(value, kind)?;
            }
            chunk::IP_PROTOCOL => transport = value_u8(value, kind)?,
            chunk::IPV4_SOURCE => source = Some(ipv4(value, kind)?),
            chunk::IPV4_DESTINATION => destination = Some(ipv4(value, kind)?),
            chunk::IPV6_SOURCE => source = Some(ipv6(value, kind)?),
            chunk::IPV6_DESTINATION => destination = Some(ipv6(value, kind)?),
            chunk::SOURCE_PORT => source_port = Some(value_u16(value, kind)?),
            chunk::DESTINATION_PORT => destination_port = Some(value_u16(value, kind)?),
            chunk::TIMESTAMP_SECONDS => seconds = Some(value_u32(value, kind)?),
            chunk::TIMESTAMP_MICROSECONDS => microseconds = value_u32(value, kind)?,
            chunk::PROTOCOL_TYPE => protocol = Some(value_u8(value, kind)?),
            chunk::CAPTURE_AGENT_ID => capture_id = value_u32(value, kind)?,
            chunk::AUTHENTICATE_KEY => key = value_text(value),
            chunk::PAYLOAD => payload = Some(value.to_vec()),
            chunk::COMPRESSED_PAYLOAD => return Err(HepError::CompressedPayload),
            chunk::CORRELATION_ID => correlation_id = value_text(value),
            chunk::NODE_NAME => node = value_text(value),
            _ => {}
        }
    }

    if let Some(expected) = expected_key
        && key.as_deref() != Some(expected)
    {
        return Err(HepError::Missing("matching authenticate key"));
    }

    Ok(Captured {
        source: source.ok_or(HepError::Missing("source address"))?,
        source_port: source_port.ok_or(HepError::Missing("source port"))?,
        destination: destination.ok_or(HepError::Missing("destination address"))?,
        destination_port: destination_port.ok_or(HepError::Missing("destination port"))?,
        seconds: seconds.ok_or(HepError::Missing("timestamp"))?,
        microseconds,
        protocol: protocol.ok_or(HepError::Missing("protocol type"))?,
        transport,
        capture_id,
        correlation_id,
        node,
        payload: payload.ok_or(HepError::Missing("payload"))?,
    })
}

fn ipv4(value: &[u8], chunk: u16) -> Result<IpAddr, HepError> {
    match value {
        [a, b, c, d] => Ok(IpAddr::V4(Ipv4Addr::new(*a, *b, *c, *d))),
        other => Err(HepError::MalformedChunk {
            chunk,
            length: other.len(),
        }),
    }
}

fn ipv6(value: &[u8], chunk: u16) -> Result<IpAddr, HepError> {
    let octets: [u8; 16] = value.try_into().map_err(|_| HepError::MalformedChunk {
        chunk,
        length: value.len(),
    })?;
    Ok(IpAddr::V6(Ipv6Addr::from(octets)))
}

/// The Call-ID of a SIP message, for packets whose sender left the correlation chunk out.
///
/// The first line is the request or status line, not a header, and a header line that carries no
/// colon is malformed rather than the end of the headers, so neither stops the search.
pub fn sip_call_id(payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?;
    for line in text.lines().skip(1) {
        if line.is_empty() {
            break; // the blank line before the body
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        // `i` is the compact form of Call-ID (RFC 3261 section 20).
        if name == "call-id" || name == "i" {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// The method of the transaction a SIP message belongs to, uppercase.
///
/// A request says it on its first line. A response does not: its status line names neither a method nor
/// a URI, and the only place it says which request it answers is `CSeq`. So a filter reading request
/// lines alone would drop a request and keep every answer to it, which is how a keepalive that is not
/// stored still fills a table with `200 OK`.
///
/// `CSeq` has no compact form (RFC 3261 section 20), so the full name is the only one to look for.
/// `None` when the payload is not SIP text, or a response carries no readable `CSeq`.
pub fn sip_transaction_method(payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?;
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    if first.is_empty() {
        return None;
    }
    if !first.starts_with("SIP/2.0 ") {
        return Some(first.split_whitespace().next()?.to_ascii_uppercase());
    }
    for line in lines {
        if line.is_empty() {
            break; // the blank line before the body
        }
        let Some((name, value)) = line.split_once(':') else {
            continue; // a malformed header line is not the end of the headers
        };
        if name.trim().eq_ignore_ascii_case("cseq") {
            // `CSeq: 102 OPTIONS`: the sequence number, then the method.
            return value.split_whitespace().nth(1).map(str::to_ascii_uppercase);
        }
    }
    None
}

/// The first line of a SIP message, for the capture list: `INVITE sip:...` or `200 OK`.
pub fn sip_summary(payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?;
    let first = text.lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    Some(match first.strip_prefix("SIP/2.0 ") {
        Some(status) => status.to_owned(),
        None => first
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a HEP3 packet the way a sender does, from the chunk table in the specification.
    fn hep3(chunks: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (kind, value) in chunks {
            body.extend(0u16.to_be_bytes());
            body.extend(kind.to_be_bytes());
            let length = u16::try_from(value.len() + 6).expect("chunk fits");
            body.extend(length.to_be_bytes());
            body.extend(value);
        }
        let mut packet = b"HEP3".to_vec();
        let total = u16::try_from(body.len() + 6).expect("packet fits");
        packet.extend(total.to_be_bytes());
        packet.extend(body);
        packet
    }

    const INVITE: &[u8] = b"INVITE sip:201@pbx.example SIP/2.0\r\nCall-ID: 3c26700a1e91@192.0.2.10\r\nCSeq: 1 INVITE\r\n\r\n";

    fn sip_packet() -> Vec<u8> {
        hep3(&[
            (chunk::IP_FAMILY, vec![2]),
            (chunk::IP_PROTOCOL, vec![TRANSPORT_UDP]),
            (chunk::IPV4_SOURCE, vec![192, 0, 2, 10]),
            (chunk::IPV4_DESTINATION, vec![192, 0, 2, 20]),
            (chunk::SOURCE_PORT, 5060u16.to_be_bytes().to_vec()),
            (chunk::DESTINATION_PORT, 5060u16.to_be_bytes().to_vec()),
            (
                chunk::TIMESTAMP_SECONDS,
                1_789_000_000u32.to_be_bytes().to_vec(),
            ),
            (
                chunk::TIMESTAMP_MICROSECONDS,
                250_000u32.to_be_bytes().to_vec(),
            ),
            (chunk::PROTOCOL_TYPE, vec![PROTOCOL_SIP]),
            (chunk::CAPTURE_AGENT_ID, 2001u32.to_be_bytes().to_vec()),
            (chunk::NODE_NAME, b"siphon-sip".to_vec()),
            (chunk::PAYLOAD, INVITE.to_vec()),
        ])
    }

    #[test]
    fn a_sip_packet_comes_back_field_for_field() {
        let captured = parse(&sip_packet(), None).expect("parses");
        assert_eq!(
            captured.source,
            "192.0.2.10".parse::<IpAddr>().expect("address")
        );
        assert_eq!(captured.source_port, 5060);
        assert_eq!(
            captured.destination,
            "192.0.2.20".parse::<IpAddr>().expect("address")
        );
        assert_eq!(captured.destination_port, 5060);
        assert_eq!(captured.seconds, 1_789_000_000);
        assert_eq!(captured.microseconds, 250_000);
        assert_eq!(captured.protocol, PROTOCOL_SIP);
        assert_eq!(captured.transport, TRANSPORT_UDP);
        assert_eq!(captured.capture_id, 2001);
        assert_eq!(captured.node.as_deref(), Some("siphon-sip"));
        assert_eq!(captured.payload, INVITE);
        // No correlation chunk: the Call-ID is the call.
        assert_eq!(captured.correlation_id, None);
        assert_eq!(
            sip_call_id(&captured.payload).as_deref(),
            Some("3c26700a1e91@192.0.2.10")
        );
        assert_eq!(
            sip_summary(&captured.payload).as_deref(),
            Some("INVITE sip:201@pbx.example")
        );
    }

    #[test]
    fn an_rtcp_packet_carries_its_correlation_id_and_stays_binary() {
        let report = vec![0x81, 0xc9, 0x00, 0x07, 0xde, 0xad, 0xbe, 0xef];
        let packet = hep3(&[
            (chunk::IP_FAMILY, vec![10]),
            (chunk::IP_PROTOCOL, vec![TRANSPORT_UDP]),
            (
                chunk::IPV6_SOURCE,
                "2001:db8::1"
                    .parse::<Ipv6Addr>()
                    .expect("address")
                    .octets()
                    .to_vec(),
            ),
            (
                chunk::IPV6_DESTINATION,
                "2001:db8::2"
                    .parse::<Ipv6Addr>()
                    .expect("address")
                    .octets()
                    .to_vec(),
            ),
            (chunk::SOURCE_PORT, 16385u16.to_be_bytes().to_vec()),
            (chunk::DESTINATION_PORT, 16386u16.to_be_bytes().to_vec()),
            (
                chunk::TIMESTAMP_SECONDS,
                1_789_000_005u32.to_be_bytes().to_vec(),
            ),
            (chunk::PROTOCOL_TYPE, vec![PROTOCOL_RTCP]),
            (chunk::CORRELATION_ID, b"3c26700a1e91@192.0.2.10".to_vec()),
            (chunk::PAYLOAD, report.clone()),
        ]);
        let captured = parse(&packet, None).expect("parses");
        assert_eq!(captured.protocol, PROTOCOL_RTCP);
        assert_eq!(
            captured.source,
            "2001:db8::1".parse::<IpAddr>().expect("address")
        );
        assert_eq!(
            captured.correlation_id.as_deref(),
            Some("3c26700a1e91@192.0.2.10")
        );
        assert_eq!(
            captured.microseconds, 0,
            "a missing microseconds chunk is zero"
        );
        assert_eq!(captured.payload, report);
        assert_eq!(sip_call_id(&captured.payload), None);
    }

    #[test]
    fn a_response_is_filed_under_its_call_id_too() {
        // The status line carries no colon; the headers after it do.
        let trying =
            b"SIP/2.0 100 Trying\r\nCall-ID: 3c26700a1e91@192.0.2.10\r\nCSeq: 1 INVITE\r\n\r\n";
        assert_eq!(
            sip_call_id(trying).as_deref(),
            Some("3c26700a1e91@192.0.2.10")
        );
        assert_eq!(sip_summary(trying).as_deref(), Some("100 Trying"));
        // The compact form, and a malformed line in the way.
        let compact = b"SIP/2.0 200 OK\r\nnonsense\r\ni: compact@192.0.2.10\r\n\r\n";
        assert_eq!(sip_call_id(compact).as_deref(), Some("compact@192.0.2.10"));
        // A body that happens to contain a Call-ID line does not count: headers end at the blank line.
        let with_body = b"SIP/2.0 200 OK\r\nCSeq: 1 INVITE\r\n\r\nCall-ID: not-a-header\r\n";
        assert_eq!(sip_call_id(with_body), None);
    }

    #[test]
    fn the_transaction_method_is_the_request_line_or_what_cseq_names() {
        let options = b"OPTIONS sip:pbx.example SIP/2.0\r\nCSeq: 1 OPTIONS\r\n\r\n";
        assert_eq!(
            sip_transaction_method(options).as_deref(),
            Some("OPTIONS"),
            "a request says it on its first line"
        );
        // A response says it nowhere but CSeq, whatever its status.
        for response in [
            &b"SIP/2.0 200 OK\r\nCall-ID: a@192.0.2.10\r\nCSeq: 1 OPTIONS\r\n\r\n"[..],
            &b"SIP/2.0 401 Unauthorized\r\nCSeq: 17 OPTIONS\r\n\r\n"[..],
            // The header name is case-insensitive and may be padded; the method may be lowercase.
            &b"SIP/2.0 200 OK\r\n cseq : 1 options\r\n\r\n"[..],
            // A malformed line before it is not the end of the headers.
            &b"SIP/2.0 200 OK\r\nnonsense\r\nCSeq: 1 OPTIONS\r\n\r\n"[..],
        ] {
            assert_eq!(
                sip_transaction_method(response).as_deref(),
                Some("OPTIONS"),
                "{}",
                String::from_utf8_lossy(response)
            );
        }
        assert_eq!(
            sip_transaction_method(
                b"SIP/2.0 180 Ringing\r\nCall-ID: c@192.0.2.10\r\nCSeq: 2 INVITE\r\n\r\n"
            )
            .as_deref(),
            Some("INVITE")
        );
        // A body that happens to hold a CSeq line does not count: headers end at the blank line.
        assert_eq!(
            sip_transaction_method(b"SIP/2.0 200 OK\r\n\r\nCSeq: 1 OPTIONS\r\n"),
            None
        );
        // Nothing readable: a response with no CSeq, an empty first line, and bytes that are not text.
        assert_eq!(
            sip_transaction_method(b"SIP/2.0 200 OK\r\nCall-ID: a@192.0.2.10\r\n\r\n"),
            None
        );
        assert_eq!(
            sip_transaction_method(b"SIP/2.0 200 OK\r\nCSeq: 1\r\n\r\n"),
            None
        );
        assert_eq!(sip_transaction_method(b"\r\nOPTIONS\r\n"), None);
        assert_eq!(sip_transaction_method(&[0x81, 0xc9, 0xff, 0xfe]), None);
    }

    #[test]
    fn a_vendors_own_chunks_are_skipped() {
        let mut packet = sip_packet();
        // Append a vendor chunk (vendor 42, type 1, four bytes) and fix the total length.
        let mut vendor = Vec::new();
        vendor.extend(42u16.to_be_bytes());
        vendor.extend(1u16.to_be_bytes());
        vendor.extend(10u16.to_be_bytes());
        vendor.extend([1, 2, 3, 4]);
        packet.extend(&vendor);
        let total = u16::try_from(packet.len()).expect("fits");
        packet[4..6].copy_from_slice(&total.to_be_bytes());
        assert_eq!(parse(&packet, None).expect("parses").payload, INVITE);
    }

    #[test]
    fn the_authenticate_key_is_checked_when_one_is_configured() {
        let mut chunks = vec![
            (chunk::IP_FAMILY, vec![2]),
            (chunk::IPV4_SOURCE, vec![192, 0, 2, 10]),
            (chunk::IPV4_DESTINATION, vec![192, 0, 2, 20]),
            (chunk::SOURCE_PORT, 5060u16.to_be_bytes().to_vec()),
            (chunk::DESTINATION_PORT, 5060u16.to_be_bytes().to_vec()),
            (
                chunk::TIMESTAMP_SECONDS,
                1_789_000_000u32.to_be_bytes().to_vec(),
            ),
            (chunk::PROTOCOL_TYPE, vec![PROTOCOL_SIP]),
            (chunk::PAYLOAD, INVITE.to_vec()),
        ];
        chunks.push((chunk::AUTHENTICATE_KEY, b"shared-secret".to_vec()));
        let packet = hep3(&chunks);
        assert!(parse(&packet, Some("shared-secret")).is_ok());
        assert!(parse(&packet, Some("another")).is_err());
        assert!(
            parse(&packet, None).is_ok(),
            "no key configured means no check"
        );
    }

    #[test]
    fn malformed_packets_are_refused_rather_than_guessed_at() {
        assert_eq!(parse(b"HEP2\0\x06", None), Err(HepError::NotHep3));
        assert_eq!(parse(b"", None), Err(HepError::NotHep3));
        let mut short = sip_packet();
        short.pop();
        assert!(matches!(
            parse(&short, None),
            Err(HepError::LengthMismatch { .. })
        ));
        let mut wrong_length = sip_packet();
        wrong_length[10..12].copy_from_slice(&3u16.to_be_bytes());
        assert!(matches!(
            parse(&wrong_length, None),
            Err(HepError::MalformedChunk { .. })
        ));
        let compressed = hep3(&[(chunk::COMPRESSED_PAYLOAD, vec![0x78, 0x9c])]);
        assert_eq!(parse(&compressed, None), Err(HepError::CompressedPayload));
        let no_payload = hep3(&[
            (chunk::IPV4_SOURCE, vec![192, 0, 2, 10]),
            (chunk::IPV4_DESTINATION, vec![192, 0, 2, 20]),
            (chunk::SOURCE_PORT, 5060u16.to_be_bytes().to_vec()),
            (chunk::DESTINATION_PORT, 5060u16.to_be_bytes().to_vec()),
            (chunk::TIMESTAMP_SECONDS, 1u32.to_be_bytes().to_vec()),
            (chunk::PROTOCOL_TYPE, vec![PROTOCOL_SIP]),
        ]);
        assert_eq!(parse(&no_payload, None), Err(HepError::Missing("payload")));
    }
}
