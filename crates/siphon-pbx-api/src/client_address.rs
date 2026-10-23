//! Which address a request is from: the address that connected, unless that is one of the deployment's
//! trusted proxies, in which case it is the address the proxy says it served.
//!
//! The proxy says so in `X-Forwarded-For`, which every hop appends the address it accepted to. Only the
//! entries a trusted proxy wrote can be believed, and those are the ones at the right-hand end: so the
//! list is read from the right, past every entry that is itself a trusted proxy, and the first that is not
//! is the client. Whatever a client wrote into the header before sending it sits further left and is
//! never reached. A client that connects to the HTTP port directly, from outside the trusted networks,
//! is its own address whatever header it sends.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use siphon_pbx_core::trunks::SourceNetwork;

use crate::{ApiError, AppState};

/// The header a proxy names the client in.
pub const FORWARDED_FOR: &str = "x-forwarded-for";

/// The address a request is from, as [`client_address`] decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddress(pub IpAddr);

/// The address a request is from, given the address that connected (`peer`), the request's headers and the
/// trusted proxies.
///
/// An IPv4 address written as IPv6 (`::ffff:192.0.2.1`, which a dual-stack listener reports for an IPv4
/// peer) is read as the IPv4 address it is, so it is compared with IPv4 networks and counted as one
/// address rather than two. An entry that is not an address stops the walk at the hop that forwarded it:
/// that hop is trusted and the entry is not, so the hop is the nearest address that is known.
pub fn client_address(peer: IpAddr, headers: &HeaderMap, trusted: &[SourceNetwork]) -> IpAddr {
    let is_trusted = |address: IpAddr| trusted.iter().any(|network| network.contains(address));
    let mut client = peer.to_canonical();
    if !is_trusted(client) {
        return client;
    }
    // Several header lines are one list, in the order they arrived (RFC 9110 section 5.3).
    let entries: Vec<&str> = headers
        .get_all(FORWARDED_FOR)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();
    for entry in entries.iter().rev() {
        let Ok(address) = entry.parse::<IpAddr>() else {
            return client;
        };
        client = address.to_canonical();
        if !is_trusted(client) {
            return client;
        }
    }
    client
}

impl ClientAddress {
    /// The address a request with these extensions and headers is from. The one way this crate tells, used
    /// by the extractor and by the middleware that has the whole request rather than its parts.
    pub(crate) fn of(
        extensions: &axum::http::Extensions,
        headers: &HeaderMap,
        path: &str,
        state: &AppState,
    ) -> Result<Self, ApiError> {
        // The server is always served with the connecting address; without it every request would be one
        // address's, and a throttle keyed on it would refuse everybody for one client's mistakes. So its
        // absence is a fault in how the server was started, answered as one rather than guessed around.
        let Some(ConnectInfo(peer)) = extensions.get::<ConnectInfo<SocketAddr>>() else {
            tracing::error!(
                path,
                "the HTTP server was started without the connecting address, so this request's client cannot be told"
            );
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the server cannot tell which address this request is from",
            ));
        };
        Ok(Self(client_address(
            peer.ip(),
            headers,
            &state.trusted_proxies,
        )))
    }
}

impl FromRequestParts<AppState> for ClientAddress {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        Self::of(&parts.extensions, &parts.headers, parts.uri.path(), state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn networks(texts: &[&str]) -> Vec<SourceNetwork> {
        texts
            .iter()
            .map(|text| SourceNetwork::parse_deployment_network(text).expect("network"))
            .collect()
    }

    fn address(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    fn forwarded(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(FORWARDED_FOR, HeaderValue::from_str(value).expect("header"));
        }
        headers
    }

    #[test]
    fn a_peer_that_is_no_trusted_proxy_is_the_client_whatever_it_forwards() {
        let trusted = networks(&["10.0.0.0/8"]);
        let headers = forwarded(&["203.0.113.9"]);
        assert_eq!(
            client_address(address("198.51.100.7"), &headers, &trusted),
            address("198.51.100.7")
        );
        // The positive control: the same header from a trusted peer is believed.
        assert_eq!(
            client_address(address("10.0.0.2"), &headers, &trusted),
            address("203.0.113.9")
        );
    }

    #[test]
    fn the_rightmost_entry_that_is_no_trusted_proxy_is_the_client() {
        let trusted = networks(&["10.0.0.0/8"]);
        // The client wrote 192.0.2.1 itself; the proxy appended what it saw.
        let headers = forwarded(&["192.0.2.1, 203.0.113.9, 10.0.0.5"]);
        assert_eq!(
            client_address(address("10.0.0.2"), &headers, &trusted),
            address("203.0.113.9")
        );
        // Split over two lines it is the same list.
        let split = forwarded(&["192.0.2.1", "203.0.113.9, 10.0.0.5"]);
        assert_eq!(
            client_address(address("10.0.0.2"), &split, &trusted),
            address("203.0.113.9")
        );
    }

    #[test]
    fn a_trusted_peer_with_nothing_forwarded_is_the_client_itself() {
        let trusted = networks(&["127.0.0.0/8"]);
        assert_eq!(
            client_address(address("127.0.0.1"), &HeaderMap::new(), &trusted),
            address("127.0.0.1")
        );
        // Every entry a trusted proxy: the furthest one is the nearest thing to a client there is.
        let chain = forwarded(&["127.0.0.3, 127.0.0.2"]);
        assert_eq!(
            client_address(address("127.0.0.1"), &chain, &trusted),
            address("127.0.0.3")
        );
    }

    #[test]
    fn an_entry_that_is_not_an_address_stops_at_the_hop_that_forwarded_it() {
        let trusted = networks(&["10.0.0.0/8"]);
        let headers = forwarded(&["203.0.113.9, unknown, 10.0.0.5"]);
        assert_eq!(
            client_address(address("10.0.0.2"), &headers, &trusted),
            address("10.0.0.5")
        );
    }

    #[test]
    fn an_ipv4_address_written_as_ipv6_is_the_ipv4_address() {
        let trusted = networks(&["10.0.0.0/8"]);
        let headers = forwarded(&["::ffff:203.0.113.9"]);
        // A dual-stack listener reports an IPv4 proxy this way; it is still trusted.
        assert_eq!(
            client_address(address("::ffff:10.0.0.2"), &headers, &trusted),
            address("203.0.113.9")
        );
        assert_eq!(
            client_address(address("::ffff:198.51.100.7"), &HeaderMap::new(), &trusted),
            address("198.51.100.7")
        );
    }
}
