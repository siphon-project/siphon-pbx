//! Showing a SIP-over-TLS leg at the PBX's public address rather than at the proxy's internal hop.
//!
//! A phone's TLS is terminated by the TLS proxy, which re-encrypts onto a listener of siphon-sip's own
//! (`Telephony::tls_listen`). On the host's network namespace that listener is bound to the internal
//! address on a port of its own, so siphon-sip's HEP reports the local end of that hop: the internal
//! address and its port. An operator reading a trace, or opening the exported pcap in an analyser, would
//! see the PBX at an address nobody dials. This module swaps the hop's own end for the public side: the
//! address siphon-sip advertises and the port the proxy serves. The far end (the phone, or the PROXY
//! protocol's view of it) is never touched, and neither is any packet that is not on the hop.
//!
//! It runs once, at ingest, after attribution, so the stored rows, the capture page and the pcap export
//! all agree. Rows stored before a deployment sets this up keep the address they were captured with.

use std::net::{IpAddr, SocketAddr};

use super::Packet;
use super::hep;
use crate::siphon_sip::PUBLIC_SIP_TLS_PORT;

/// The proxy-to-siphon-sip hop, and what to show in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsHop {
    internal: SocketAddr,
    public: IpAddr,
}

impl TlsHop {
    /// Read the hop from where siphon-sip's TLS listener binds (`SIPHON_PBX_SIP_TLS_LISTEN`) and the
    /// address phones reach the PBX at (`SIPHON_PBX_SIP_ADDRESS`).
    ///
    /// `None` when there is nothing to swap, which is deliberate rather than a failure:
    /// - the listener is unset, or binds every interface (the compose network, where the proxy is
    ///   another container and the reported end is whatever address the bridge gave siphon-sip, which
    ///   is not known here, so no address can be told from a carrier's);
    /// - the advertised address is not an IP address (a name cannot be written into a pcap).
    pub fn new(tls_listen: Option<&str>, advertised_address: Option<&str>) -> Option<Self> {
        let internal: SocketAddr = tls_listen?.trim().parse().ok()?;
        if internal.ip().is_unspecified() {
            return None;
        }
        let public: IpAddr = advertised_address?.trim().parse().ok()?;
        Some(Self { internal, public })
    }

    fn is_internal(&self, address: &str, port: i32) -> bool {
        port == i32::from(self.internal.port()) && address == self.internal.ip().to_string()
    }
}

impl Packet {
    /// Show a SIP-over-TLS leg's PBX end as the public address and port, when that end is the hop's.
    /// Anything else (UDP, RTCP, a phone's or a trunk's end) is left exactly as it was.
    pub fn present_tls_hop(&mut self, hop: &TlsHop) {
        if self.protocol != i16::from(hep::PROTOCOL_SIP)
            || self.transport != i16::from(hep::TRANSPORT_TCP)
        {
            return;
        }
        let public = hop.public.to_string();
        let port = i32::from(PUBLIC_SIP_TLS_PORT);
        if hop.is_internal(&self.source_address, self.source_port) {
            self.source_address.clone_from(&public);
            self.source_port = port;
        }
        if hop.is_internal(&self.destination_address, self.destination_port) {
            self.destination_address = public;
            self.destination_port = port;
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;

    fn packet(
        transport: u8,
        source: (&str, i32),
        destination: (&str, i32),
        protocol: u8,
    ) -> Packet {
        Packet {
            captured_at: Timestamp::UNIX_EPOCH,
            call_id: "call".to_owned(),
            protocol: i16::from(protocol),
            transport: i16::from(transport),
            source_address: source.0.to_owned(),
            source_port: source.1,
            destination_address: destination.0.to_owned(),
            destination_port: destination.1,
            capture_id: 1,
            node: None,
            summary: None,
            payload: b"INVITE sip:a@example.com SIP/2.0\r\n\r\n".to_vec(),
            attribution: None,
        }
    }

    fn hop() -> TlsHop {
        TlsHop::new(Some("127.0.0.1:5062"), Some("192.0.2.10")).expect("a hop")
    }

    #[test]
    fn an_inbound_tls_leg_shows_the_public_address_as_its_destination() {
        let mut inbound = packet(
            hep::TRANSPORT_TCP,
            ("198.51.100.7", 50_000),
            ("127.0.0.1", 5062),
            hep::PROTOCOL_SIP,
        );
        inbound.present_tls_hop(&hop());
        assert_eq!(inbound.destination_address, "192.0.2.10");
        assert_eq!(inbound.destination_port, 5061);
        assert_eq!(inbound.source_address, "198.51.100.7");
        assert_eq!(inbound.source_port, 50_000);
    }

    #[test]
    fn an_outbound_tls_leg_shows_the_public_address_as_its_source() {
        let mut outbound = packet(
            hep::TRANSPORT_TCP,
            ("127.0.0.1", 5062),
            ("198.51.100.7", 50_000),
            hep::PROTOCOL_SIP,
        );
        outbound.present_tls_hop(&hop());
        assert_eq!(outbound.source_address, "192.0.2.10");
        assert_eq!(outbound.source_port, 5061);
        assert_eq!(outbound.destination_address, "198.51.100.7");
        assert_eq!(outbound.destination_port, 50_000);
    }

    #[test]
    fn a_packet_not_on_the_hop_is_left_exactly_as_it_was() {
        let cases = [
            // UDP on the same address and port.
            packet(
                hep::TRANSPORT_UDP,
                ("127.0.0.1", 5062),
                ("198.51.100.7", 5060),
                hep::PROTOCOL_SIP,
            ),
            // RTCP over the same pair.
            packet(
                hep::TRANSPORT_TCP,
                ("127.0.0.1", 5062),
                ("198.51.100.7", 5060),
                hep::PROTOCOL_RTCP,
            ),
            // A trunk's own TLS leg: another address, and the same port as the hop on a far end.
            packet(
                hep::TRANSPORT_TCP,
                ("192.0.2.10", 40_000),
                ("203.0.113.9", 5062),
                hep::PROTOCOL_SIP,
            ),
            // Loopback with another port.
            packet(
                hep::TRANSPORT_TCP,
                ("127.0.0.1", 9999),
                ("198.51.100.7", 50_000),
                hep::PROTOCOL_SIP,
            ),
        ];
        for case in cases {
            let mut presented = case.clone();
            presented.present_tls_hop(&hop());
            assert_eq!(presented, case);
        }
    }

    #[test]
    fn nothing_is_swapped_without_a_specific_hop_and_an_address_to_show() {
        assert!(TlsHop::new(Some("0.0.0.0:5061"), Some("192.0.2.10")).is_none());
        assert!(TlsHop::new(None, Some("192.0.2.10")).is_none());
        assert!(TlsHop::new(Some("127.0.0.1:5062"), None).is_none());
        assert!(TlsHop::new(Some("127.0.0.1:5062"), Some("pbx.example.com")).is_none());
        // The positive control: the same listener with an address to show is a hop.
        assert!(TlsHop::new(Some("127.0.0.1:5062"), Some("192.0.2.10")).is_some());
    }
}
