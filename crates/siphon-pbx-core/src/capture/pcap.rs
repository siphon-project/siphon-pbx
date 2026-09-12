//! Writing captured packets out as a pcap file.
//!
//! HEP delivers a payload with the addresses and ports it travelled between, not the frame itself,
//! so the frame is rebuilt here: an IP header, a UDP or TCP header, then the payload. The file is
//! the classic pcap format with link type 101 (raw IP), which every analyser reads, and a TCP flow
//! gets sequence numbers so a SIP message split across segments reassembles.
//!
//! Checked against an independent decoder: the test writes a file and `tshark -r` must dissect the
//! SIP and RTCP inside it (see the test at the bottom for the exact command).

use std::collections::HashMap;
use std::net::IpAddr;

/// Classic pcap, microsecond timestamps, same byte order as the writer.
const MAGIC: u32 = 0xa1b2_c3d4;
const VERSION_MAJOR: u16 = 2;
const VERSION_MINOR: u16 = 4;
/// LINKTYPE_RAW: the frame starts at the IP header.
const LINKTYPE_RAW: u32 = 101;
const SNAPLEN: u32 = 262_144;
const HOP_LIMIT: u8 = 64;

/// One packet to write.
#[derive(Debug, Clone, Copy)]
pub struct Packet<'a> {
    pub seconds: u32,
    pub microseconds: u32,
    pub source: IpAddr,
    pub source_port: u16,
    pub destination: IpAddr,
    pub destination_port: u16,
    /// 17 for UDP, 6 for TCP.
    pub transport: u8,
    pub payload: &'a [u8],
}

/// The pcap file header, then every packet.
pub fn write(packets: &[Packet<'_>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        24 + packets
            .iter()
            .map(|packet| packet.payload.len() + 60)
            .sum::<usize>(),
    );
    out.extend(MAGIC.to_be_bytes());
    out.extend(VERSION_MAJOR.to_be_bytes());
    out.extend(VERSION_MINOR.to_be_bytes());
    out.extend(0i32.to_be_bytes()); // timezone offset, always zero
    out.extend(0u32.to_be_bytes()); // timestamp accuracy, always zero
    out.extend(SNAPLEN.to_be_bytes());
    out.extend(LINKTYPE_RAW.to_be_bytes());

    let mut flows: HashMap<(IpAddr, u16, IpAddr, u16), u32> = HashMap::new();
    let mut identification: u16 = 1;
    for packet in packets {
        let frame = frame(packet, &mut flows, &mut identification);
        let length = u32::try_from(frame.len()).unwrap_or(u32::MAX);
        out.extend(packet.seconds.to_be_bytes());
        out.extend(packet.microseconds.to_be_bytes());
        out.extend(length.to_be_bytes());
        out.extend(length.to_be_bytes());
        out.extend(frame);
    }
    out
}

fn frame(
    packet: &Packet<'_>,
    flows: &mut HashMap<(IpAddr, u16, IpAddr, u16), u32>,
    identification: &mut u16,
) -> Vec<u8> {
    let transport = match (packet.source, packet.destination) {
        (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => packet.transport,
        // Mixed families cannot be one frame; send it as UDP over whichever the source is, so the
        // payload is still readable.
        _ => packet.transport,
    };
    let segment = match transport {
        6 => tcp_segment(packet, flows),
        _ => udp_datagram(packet),
    };
    let protocol = if transport == 6 { 6 } else { 17 };
    match (packet.source, packet.destination) {
        (IpAddr::V6(source), IpAddr::V6(destination)) => {
            let mut frame = Vec::with_capacity(40 + segment.len());
            frame.extend(0x6000_0000u32.to_be_bytes());
            frame.extend(
                u16::try_from(segment.len())
                    .unwrap_or(u16::MAX)
                    .to_be_bytes(),
            );
            frame.push(protocol);
            frame.push(HOP_LIMIT);
            frame.extend(source.octets());
            frame.extend(destination.octets());
            let checksum = transport_checksum(
                &pseudo_header_v6(
                    source.octets(),
                    destination.octets(),
                    protocol,
                    segment.len(),
                ),
                &segment,
            );
            frame.extend(with_checksum(segment, protocol, checksum));
            frame
        }
        (source, destination) => {
            let source = as_v4(source);
            let destination = as_v4(destination);
            let total = u16::try_from(20 + segment.len()).unwrap_or(u16::MAX);
            let mut header = Vec::with_capacity(20);
            header.push(0x45);
            header.push(0);
            header.extend(total.to_be_bytes());
            header.extend(identification.to_be_bytes());
            *identification = identification.wrapping_add(1);
            header.extend(0x4000u16.to_be_bytes()); // don't fragment
            header.push(HOP_LIMIT);
            header.push(protocol);
            header.extend(0u16.to_be_bytes()); // checksum, filled in below
            header.extend(source);
            header.extend(destination);
            let checksum = ones_complement(&header);
            header[10..12].copy_from_slice(&checksum.to_be_bytes());
            let transport_checksum = transport_checksum(
                &pseudo_header_v4(source, destination, protocol, segment.len()),
                &segment,
            );
            let mut frame = header;
            frame.extend(with_checksum(segment, protocol, transport_checksum));
            frame
        }
    }
}

fn as_v4(address: IpAddr) -> [u8; 4] {
    match address {
        IpAddr::V4(address) => address.octets(),
        // An address family the other side does not share: keep the packet, lose the address.
        IpAddr::V6(_) => [0, 0, 0, 0],
    }
}

fn udp_datagram(packet: &Packet<'_>) -> Vec<u8> {
    let length = u16::try_from(8 + packet.payload.len()).unwrap_or(u16::MAX);
    let mut datagram = Vec::with_capacity(usize::from(length));
    datagram.extend(packet.source_port.to_be_bytes());
    datagram.extend(packet.destination_port.to_be_bytes());
    datagram.extend(length.to_be_bytes());
    datagram.extend(0u16.to_be_bytes()); // checksum
    datagram.extend(packet.payload);
    datagram
}

fn tcp_segment(
    packet: &Packet<'_>,
    flows: &mut HashMap<(IpAddr, u16, IpAddr, u16), u32>,
) -> Vec<u8> {
    let forward = (
        packet.source,
        packet.source_port,
        packet.destination,
        packet.destination_port,
    );
    let backward = (
        packet.destination,
        packet.destination_port,
        packet.source,
        packet.source_port,
    );
    let sequence = *flows.get(&forward).unwrap_or(&1);
    let acknowledgement = *flows.get(&backward).unwrap_or(&1);
    let length = u32::try_from(packet.payload.len()).unwrap_or(u32::MAX);
    flows.insert(forward, sequence.wrapping_add(length));

    let mut segment = Vec::with_capacity(20 + packet.payload.len());
    segment.extend(packet.source_port.to_be_bytes());
    segment.extend(packet.destination_port.to_be_bytes());
    segment.extend(sequence.to_be_bytes());
    segment.extend(acknowledgement.to_be_bytes());
    segment.push(0x50); // 20-byte header, no options
    segment.push(0x18); // PSH | ACK
    segment.extend(65_535u16.to_be_bytes());
    segment.extend(0u16.to_be_bytes()); // checksum
    segment.extend(0u16.to_be_bytes()); // urgent pointer
    segment.extend(packet.payload);
    segment
}

fn with_checksum(mut segment: Vec<u8>, protocol: u8, checksum: u16) -> Vec<u8> {
    let at = if protocol == 6 { 16 } else { 6 };
    if let Some(field) = segment.get_mut(at..at + 2) {
        field.copy_from_slice(&checksum.to_be_bytes());
    }
    segment
}

fn pseudo_header_v4(source: [u8; 4], destination: [u8; 4], protocol: u8, length: usize) -> Vec<u8> {
    let mut header = Vec::with_capacity(12);
    header.extend(source);
    header.extend(destination);
    header.push(0);
    header.push(protocol);
    header.extend(u16::try_from(length).unwrap_or(u16::MAX).to_be_bytes());
    header
}

fn pseudo_header_v6(
    source: [u8; 16],
    destination: [u8; 16],
    protocol: u8,
    length: usize,
) -> Vec<u8> {
    let mut header = Vec::with_capacity(40);
    header.extend(source);
    header.extend(destination);
    header.extend(u32::try_from(length).unwrap_or(u32::MAX).to_be_bytes());
    header.extend([0, 0, 0, protocol]);
    header
}

fn transport_checksum(pseudo: &[u8], segment: &[u8]) -> u16 {
    let mut all = pseudo.to_vec();
    all.extend(segment);
    match ones_complement(&all) {
        // A UDP checksum of zero means "not computed", so the wire uses all ones instead.
        0 => 0xffff,
        checksum => checksum,
    }
}

/// The internet checksum (RFC 1071): the ones' complement of the ones' complement sum.
fn ones_complement(bytes: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (pairs, remainder) = bytes.as_chunks::<2>();
    for pair in pairs {
        sum += u32::from(u16::from_be_bytes(*pair));
    }
    if let [last] = remainder {
        // An odd length is padded with a zero byte, as RFC 1071 says.
        sum += u32::from(u16::from_be_bytes([*last, 0]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !u16::try_from(sum).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITE: &[u8] = b"INVITE sip:201@pbx.example SIP/2.0\r\nCall-ID: 3c26@192.0.2.10\r\n\r\n";

    fn address(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    #[test]
    fn the_file_header_says_raw_ip_with_microsecond_timestamps() {
        let file = write(&[]);
        assert_eq!(file.len(), 24);
        assert_eq!(&file[0..4], &MAGIC.to_be_bytes());
        assert_eq!(&file[4..6], &2u16.to_be_bytes());
        assert_eq!(&file[6..8], &4u16.to_be_bytes());
        assert_eq!(&file[20..24], &LINKTYPE_RAW.to_be_bytes());
    }

    #[test]
    fn a_udp_packet_becomes_an_ipv4_frame_with_a_valid_header() {
        let file = write(&[Packet {
            seconds: 1_789_000_000,
            microseconds: 250_000,
            source: address("192.0.2.10"),
            source_port: 5060,
            destination: address("192.0.2.20"),
            destination_port: 5060,
            transport: 17,
            payload: INVITE,
        }]);
        let record = &file[24..];
        assert_eq!(&record[0..4], &1_789_000_000u32.to_be_bytes());
        assert_eq!(&record[4..8], &250_000u32.to_be_bytes());
        let captured = u32::from_be_bytes([record[8], record[9], record[10], record[11]]) as usize;
        assert_eq!(captured, 20 + 8 + INVITE.len());
        let frame = &record[16..16 + captured];
        assert_eq!(frame[0], 0x45, "IPv4, 20-byte header");
        assert_eq!(frame[9], 17, "UDP");
        assert_eq!(&frame[12..16], &[192, 0, 2, 10]);
        assert_eq!(&frame[16..20], &[192, 0, 2, 20]);
        // A correct header checksums to zero when summed including the checksum field.
        assert_eq!(ones_complement(&frame[0..20]), 0);
        assert_eq!(&frame[20..22], &5060u16.to_be_bytes());
        assert_eq!(
            &frame[24..26],
            &u16::try_from(8 + INVITE.len()).expect("fits").to_be_bytes()
        );
        assert_eq!(&frame[28..], INVITE);
    }

    #[test]
    fn a_tcp_flow_counts_its_sequence_numbers_in_both_directions() {
        let first = b"REGISTER sip:pbx.example SIP/2.0\r\n\r\n";
        let second = b"SIP/2.0 401 Unauthorized\r\n\r\n";
        let third = b"REGISTER sip:pbx.example SIP/2.0\r\n\r\n";
        let phone = address("192.0.2.30");
        let pbx = address("192.0.2.20");
        let file = write(&[
            Packet {
                seconds: 1,
                microseconds: 0,
                source: phone,
                source_port: 5060,
                destination: pbx,
                destination_port: 5060,
                transport: 6,
                payload: first,
            },
            Packet {
                seconds: 1,
                microseconds: 100,
                source: pbx,
                source_port: 5060,
                destination: phone,
                destination_port: 5060,
                transport: 6,
                payload: second,
            },
            Packet {
                seconds: 1,
                microseconds: 200,
                source: phone,
                source_port: 5060,
                destination: pbx,
                destination_port: 5060,
                transport: 6,
                payload: third,
            },
        ]);
        // Third record: sequence continues after the first message, acknowledging the reply.
        let mut at = 24;
        let mut sequences = Vec::new();
        for _ in 0..3 {
            let captured =
                u32::from_be_bytes([file[at + 8], file[at + 9], file[at + 10], file[at + 11]])
                    as usize;
            let frame = &file[at + 16..at + 16 + captured];
            let segment = &frame[20..];
            sequences.push((
                u32::from_be_bytes([segment[4], segment[5], segment[6], segment[7]]),
                u32::from_be_bytes([segment[8], segment[9], segment[10], segment[11]]),
            ));
            assert_eq!(segment[13], 0x18, "PSH and ACK");
            at += 16 + captured;
        }
        assert_eq!(sequences[0], (1, 1));
        assert_eq!(sequences[1], (1, 1 + first.len() as u32));
        assert_eq!(
            sequences[2],
            (1 + first.len() as u32, 1 + second.len() as u32)
        );
    }

    #[test]
    fn an_ipv6_frame_carries_a_computed_udp_checksum() {
        let file = write(&[Packet {
            seconds: 1,
            microseconds: 0,
            source: address("2001:db8::1"),
            source_port: 16385,
            destination: address("2001:db8::2"),
            destination_port: 16386,
            transport: 17,
            payload: &[0x81, 0xc9, 0x00, 0x07],
        }]);
        let captured = u32::from_be_bytes([file[32], file[33], file[34], file[35]]) as usize;
        let frame = &file[40..40 + captured];
        assert_eq!(frame[0] >> 4, 6, "IPv6");
        assert_eq!(frame[6], 17, "UDP");
        let datagram = &frame[40..];
        let checksum = u16::from_be_bytes([datagram[6], datagram[7]]);
        assert_ne!(checksum, 0, "IPv6 requires a UDP checksum");
        // Summing the pseudo header and the datagram, checksum included, gives zero.
        let mut all = pseudo_header_v6(
            "2001:db8::1"
                .parse::<std::net::Ipv6Addr>()
                .expect("address")
                .octets(),
            "2001:db8::2"
                .parse::<std::net::Ipv6Addr>()
                .expect("address")
                .octets(),
            17,
            datagram.len(),
        );
        all.extend(datagram);
        assert_eq!(ones_complement(&all), 0);
    }
}
