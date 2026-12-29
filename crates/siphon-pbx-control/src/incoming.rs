//! What siphon-sip says about a call it hands over, read into what a flow routes on.
//!
//! The `StasisStart` payload carries the INVITE as siphon-sip received it (`invite.ruri` and every
//! header, in order), so the dialled number is the user part of the Request-URI and the caller is the
//! From header. Nothing is normalised here: a number is matched exactly as it arrived.

use std::net::IpAddr;

use crate::diversion::Received as Diverted;

/// Where a call came from, in the two shapes the lookups it feeds need.
///
/// One fact in two forms, because neither serves for both questions. The binding is the string the
/// registrar records a contact's source as, which is how a call is matched to the connection a phone
/// registered on. The address alone is what a trunk is recognised by — the address its SIP is already
/// sent to, or a source network an operator declared for it — and it cannot be read back out of the
/// binding, whose `ip:port` shape an IPv6 address does not survive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallSource<'a> {
    pub binding: Option<&'a str>,
    pub address: Option<IpAddr>,
    /// The extension the INVITE proved it is with a digest, when siphon-sip challenged it
    /// ([`IncomingCall::authenticated`]).
    pub authenticated: Option<Authenticated<'a>>,
}

/// Who an INVITE proved it is: the extension's digest credential, answered under its organisation's SIP
/// domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Authenticated<'a> {
    /// The credential's identity, the extension number (`sip_credentials.identity`).
    pub user: &'a str,
    /// The realm it was answered under: an organisation's SIP domain.
    pub realm: &'a str,
}

/// [`Authenticated`], owned by the call it arrived with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub user: String,
    pub realm: String,
}

/// The parts of a handed-over call a flow needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingCall {
    /// The Request-URI exactly as it arrived.
    pub request_uri: String,
    /// The user part of the Request-URI; none when the URI has no user part.
    pub dialled_number: Option<String>,
    /// The host part of the Request-URI (the domain the call was placed to), lower-cased; none when
    /// the URI has no host. It is how an internal call to an extension finds the organisation.
    pub dialled_domain: Option<String>,
    /// The user part of the From URI, empty when it has none.
    pub caller_number: String,
    /// The From display name, empty when none was sent.
    pub caller_name: String,
    /// The From URI as it arrived, without its tag or other header parameters. What a node ringing a phone
    /// for another node's hop shows that phone, so it sees the caller exactly as the calling node presented
    /// it.
    pub caller_uri: String,
    /// The caller's number as the INVITE asserts it: the user part of the first `P-Asserted-Identity`,
    /// or of the From when there is none. **Read, not believed:** what a call from Microsoft Teams names its
    /// Teams user by, and counted only for a call from Microsoft's own sources (see
    /// [`crate::resolve::FlowResolver::resolve`]). `None` when neither header names a user.
    pub asserted_caller: Option<String>,
    /// Whether the caller withheld their identity: a `Privacy` header asking for it, or an anonymous From.
    /// See `siphon_pbx_core::call_context::withheld` for exactly what counts. Read so that a voice bot told
    /// who called is told only that the caller withheld it; nothing else in a flow reads it yet.
    pub caller_withheld: bool,
    /// Whether the INVITE carries `Privacy: none`: the caller asks to be presented for this call whatever
    /// their line's default is (TS 24.607 temporary presentation). See
    /// `siphon_pbx_core::call_context::presents`.
    pub caller_presents: bool,
    /// The extension the INVITE authenticated as, when siphon-sip challenged it because it came on no
    /// registration's connection (siphon-sip's script hands it over with `vars.auth_user` and
    /// `vars.auth_realm`, set only after the digest passed). A SIP peer cannot write `vars`. Kept only when
    /// the From names the same user, so a phone cannot prove one extension and call as another.
    pub authenticated: Option<Digest>,
    /// Where the INVITE came from, written the way the registrar records a binding's source
    /// (`sip:<ip>:<port>;transport=<proto>`), so a call can be matched to the connection a phone
    /// registered on. `None` when the handover did not say.
    pub source: Option<String>,
    /// The address the INVITE came from, as the handover gave it, kept beside [`Self::source`]
    /// because that string's shape cannot be parsed back into one. `None` when the handover did not
    /// say.
    pub source_address: Option<IpAddr>,
    /// What the INVITE already said about the call having been diverted, if anything. A flow that
    /// diverts it again appends to this rather than replacing it, so a call forwarded twice arrives at
    /// the far end carrying both hops.
    pub diverted: Diverted,
    /// What the INVITE says about being handed over by an S-CSCF on ISC, when it carries a
    /// `P-Served-User` with a session case. **Read, not believed:** anybody can write the header, so
    /// whether it counts is the resolver's to settle against the configured S-CSCF sources, and from any
    /// other source it is ignored.
    pub isc: Option<IscRequest>,
    /// The value of another siphon-pbx node's signed hop header (`X-Siphon-Cluster`), when the INVITE
    /// carries one. **Read, not believed:** whether it counts is the resolver's to settle, from the source,
    /// the signature and the membership of the node it names, and a call that carries one is never routed
    /// any other way — it is acted on as a hop or dropped.
    pub cluster_hop: Option<String>,
    /// The value of the `X-Siphon-Web-Call-Token` header, **only when the INVITE arrived over WebSocket**
    /// (`ws` or `wss`): on any other transport the header is the sender's to write for nothing and is not
    /// read at all, so it can neither admit a call nor mark one. **Read, not believed:** whether it counts is
    /// settled against the database by [`crate::web_call`], and a call that carries one is never routed any
    /// other way.
    pub web_call_token: Option<String>,
    /// What an admitted web call says of itself, filled in by [`crate::web_call::serve`] once its token has
    /// been consumed: the brief and the call's record carry it. Never read from the INVITE.
    pub web_call: Option<siphon_pbx_core::calls::WebCallRef>,
}

/// Which side of a session the served user is on (RFC 5502 `sescase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCase {
    /// The served user placed the call: the PBX runs their organisation's dialling plan.
    Originating,
    /// The served user is being called: the PBX runs the flow the call to them enters.
    Terminating,
}

/// What an S-CSCF hands an application server with a request on ISC (TS 24.229 §5.4.3.2, §5.4.3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IscRequest {
    /// The served user's public identity, as `P-Served-User` names it, without its parameters.
    pub served_user: String,
    pub session_case: SessionCase,
    /// Every Route entry the request arrived with, in order and as written. Which of them are this
    /// server's own is not something the INVITE alone can say, so the way back is read off it with
    /// [`IscRequest::return_route`].
    pub route: Vec<String>,
    /// The first `P-Asserted-Identity`, as a URI: who the S-CSCF asserts the caller is.
    pub asserted_identity: Option<String>,
    /// The `P-Charging-Vector` as received, so the legs the PBX places keep the session's charging
    /// identifier (RFC 7315 §4.6).
    pub charging_vector: Option<String>,
    /// The Request-URI as received, which a session the PBX does not serve is sent on with unchanged.
    pub request_uri: String,
    /// Whether the caller asked for their identity to be withheld (`Privacy: id`, or the line's
    /// originating identification restriction arriving as an anonymous From), so every leg the PBX
    /// places for the session withholds it too (RFC 3323, RFC 3325 §9.3, TS 24.607).
    pub caller_withheld: bool,
}

impl IscRequest {
    /// The Route entries to copy onto every request sent back into the IMS: what the request arrived
    /// with, less the leading entries that name this server, whose host is `own_host` (compared
    /// without case, port or parameters). What is left starts with the S-CSCF's own entry, with the
    /// original dialog identifier in it, and a routing B2BUA copies it onto the request it sends on (TS
    /// 24.229 §5.7.5.2.1 step 4), which is how the S-CSCF knows which session that request continues.
    ///
    /// **Both shapes an S-CSCF sends are read.** TS 24.229 §5.4.3.2 step 5 has it put the AS URI on top
    /// of its own, and siphon-sip hands the INVITE over with that entry still in place. An S-CSCF that
    /// reaches the AS by next hop instead sends only its own entry, and an application server must not
    /// depend on which: skipping the top entry unconditionally threw the S-CSCF's away and left nothing
    /// to send back. So an entry is skipped only for naming this server, and a list whose top entry
    /// names somebody else is kept whole.
    ///
    /// Empty when nothing below this server's own entries is left, which cannot be continued.
    pub fn return_route(&self, own_host: &str) -> Vec<String> {
        let own_host = bare_host(own_host);
        self.route
            .iter()
            .skip_while(|entry| {
                !own_host.is_empty() && route_host(entry).is_some_and(|host| host == own_host)
            })
            .cloned()
            .collect()
    }
}

/// The host a Route entry names, lower-cased, without brackets, port or parameters. `None` for an entry
/// that is not a sip or sips URI.
fn route_host(entry: &str) -> Option<String> {
    let (uri, _parameters) = uri_and_parameters(entry);
    let (scheme, rest) = uri.split_once(':')?;
    if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
        return None;
    }
    let before_headers = rest.split('?').next().unwrap_or(rest);
    let hostport = match before_headers.rsplit_once('@') {
        Some((_userinfo, hostport)) => hostport,
        None => before_headers,
    };
    let hostport = hostport.split(';').next().unwrap_or_default();
    // An IPv6 reference is bracketed, and its colons are not a port's.
    let host = match hostport.strip_prefix('[') {
        Some(inner) => inner.split(']').next().unwrap_or_default(),
        None => hostport.split(':').next().unwrap_or_default(),
    };
    let host = bare_host(host);
    (!host.is_empty()).then_some(host)
}

/// A host as configured or as written in a URI, compared as RFC 3261 §19.1.4 compares one: without
/// case, and an IPv6 reference without its brackets.
fn bare_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

impl IncomingCall {
    /// Where the call came from, for the lookups that settle who is calling.
    pub fn source(&self) -> CallSource<'_> {
        CallSource {
            binding: self.source.as_deref(),
            address: self.source_address,
            authenticated: self.authenticated.as_ref().map(|digest| Authenticated {
                user: &digest.user,
                realm: &digest.realm,
            }),
        }
    }
}

/// Why a `StasisStart` payload could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IncomingError {
    #[error("the handover carries no INVITE")]
    NoInvite,
    #[error("the request URI {0:?} is not a sip, sips or tel URI")]
    UnsupportedUri(String),
    #[error("the INVITE has no From header")]
    NoFrom,
}

/// Read a `StasisStart` payload.
pub fn parse(payload: &serde_json::Value) -> Result<IncomingCall, IncomingError> {
    let invite = payload.get("invite").ok_or(IncomingError::NoInvite)?;
    let ruri = invite
        .get("ruri")
        .and_then(serde_json::Value::as_str)
        .ok_or(IncomingError::NoInvite)?;
    let dialled_number =
        uri_user(ruri).ok_or_else(|| IncomingError::UnsupportedUri(ruri.to_owned()))?;
    let from = invite
        .get("headers")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|header| {
            let pair = header.as_array()?;
            let name = pair.first()?.as_str()?;
            let value = pair.get(1)?.as_str()?;
            // RFC 3261 §7.3.3: `f` is the compact form of From.
            (name.eq_ignore_ascii_case("from") || name.eq_ignore_ascii_case("f")).then_some(value)
        })
        .ok_or(IncomingError::NoFrom)?;
    let (caller_name, from_uri) = siphon_pbx_core::name_addr::split(from);
    let caller_number = uri_user(from_uri).flatten().unwrap_or_default();
    let caller_withheld = siphon_pbx_core::call_context::withheld(
        header_values(invite, &["Privacy"]),
        &caller_number,
        &uri_host(from_uri).unwrap_or_default(),
    );
    // RFC 3325 §9.1: the first entry of the first P-Asserted-Identity is the one that names the party; a
    // second entry is the same party as a tel URI.
    let asserted_caller = header_values(invite, &["P-Asserted-Identity"])
        .flat_map(split_list)
        .next()
        .and_then(|identity| uri_user(uri_and_parameters(&identity).0).flatten())
        .or_else(|| (!caller_number.is_empty()).then(|| caller_number.clone()));
    let authenticated = authenticated(payload, &caller_number);
    Ok(IncomingCall {
        request_uri: ruri.to_owned(),
        asserted_caller,
        isc: isc_request(invite, ruri, caller_withheld),
        diverted: Diverted::from_headers(header_pairs(invite)),
        dialled_number,
        dialled_domain: uri_host(ruri),
        caller_number,
        caller_name,
        caller_uri: from_uri.trim().to_owned(),
        caller_withheld,
        caller_presents: siphon_pbx_core::call_context::presents(header_values(
            invite,
            &["Privacy"],
        )),
        cluster_hop: header_values(invite, &[siphon_pbx_core::cluster_hop::HEADER])
            .next()
            .map(str::to_owned),
        web_call_token: web_call_token(payload, invite),
        web_call: None,
        authenticated,
        source: source_of(payload),
        source_address: source_address_of(payload),
    })
}

/// The digest identity siphon-sip's script handed the call over with, when its From names the same user.
fn authenticated(payload: &serde_json::Value, caller_number: &str) -> Option<Digest> {
    let vars = payload.get("vars")?;
    let user = vars.get("auth_user")?.as_str()?.trim();
    let realm = vars.get("auth_realm")?.as_str()?.trim();
    if user.is_empty() || realm.is_empty() {
        return None;
    }
    if user != caller_number {
        tracing::warn!(
            authenticated = user,
            from = caller_number,
            "an INVITE authenticated as one extension and names another in its From; not taken as either"
        );
        return None;
    }
    Some(Digest {
        user: user.to_owned(),
        realm: bare_host(realm),
    })
}

/// Whether the handover says the INVITE arrived over WebSocket, plain or secure.
pub(crate) fn arrived_over_websocket(payload: &serde_json::Value) -> bool {
    payload
        .get("transport")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|transport| {
            transport.eq_ignore_ascii_case("ws") || transport.eq_ignore_ascii_case("wss")
        })
}

/// The web-call token an INVITE carries, and only one that arrived over WebSocket.
fn web_call_token(payload: &serde_json::Value, invite: &serde_json::Value) -> Option<String> {
    if !arrived_over_websocket(payload) {
        return None;
    }
    header_values(invite, &[siphon_pbx_core::web_calls::HEADER])
        .next()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

/// The ISC side of a handed-over INVITE: present only when a `P-Served-User` names a served user with a
/// session case this PBX acts on. A `P-Served-User` with no `sescase`, or one RFC 5502 does not define, is
/// not a request an application server can place on either side of a session, so it reads as none.
fn isc_request(
    invite: &serde_json::Value,
    ruri: &str,
    caller_withheld: bool,
) -> Option<IscRequest> {
    let served = header_values(invite, &["P-Served-User"]).next()?;
    let (served_user, parameters) = uri_and_parameters(served);
    let session_case = parameters.iter().find_map(|(name, value)| {
        if !name.eq_ignore_ascii_case("sescase") {
            return None;
        }
        match value.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("orig") => Some(SessionCase::Originating),
            Some("term") => Some(SessionCase::Terminating),
            _ => None,
        }
    })?;
    if served_user.is_empty() {
        return None;
    }
    let route: Vec<String> = header_values(invite, &["Route"])
        .flat_map(split_list)
        .collect();
    Some(IscRequest {
        served_user: served_user.to_owned(),
        session_case,
        route,
        asserted_identity: header_values(invite, &["P-Asserted-Identity"])
            .flat_map(split_list)
            .next()
            .map(|identity| uri_and_parameters(&identity).0.to_owned()),
        charging_vector: header_values(invite, &["P-Charging-Vector"])
            .next()
            .map(str::to_owned),
        request_uri: ruri.to_owned(),
        caller_withheld,
    })
}

/// Every value of the headers called any of `names`, whatever their case, in the order they arrived.
fn header_values<'a>(
    invite: &'a serde_json::Value,
    names: &'a [&'a str],
) -> impl Iterator<Item = &'a str> + 'a {
    header_pairs(invite).filter_map(move |(name, value)| {
        names
            .iter()
            .any(|wanted| wanted.eq_ignore_ascii_case(name))
            .then_some(value.trim())
    })
}

/// A header value that is a comma-separated list split into its entries, a comma inside angle brackets
/// or a quoted string not counting (RFC 3261 §7.3.1).
fn split_list(value: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = String::new();
    let mut in_angle = false;
    let mut in_quotes = false;
    let mut escaped = false;
    for character in value.chars() {
        match character {
            _ if escaped => escaped = false,
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '<' if !in_quotes => in_angle = true,
            '>' if !in_quotes => in_angle = false,
            ',' if !in_angle && !in_quotes => {
                let entry = current.trim();
                if !entry.is_empty() {
                    entries.push(entry.to_owned());
                }
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(character);
    }
    let entry = current.trim();
    if !entry.is_empty() {
        entries.push(entry.to_owned());
    }
    entries
}

/// A name-addr or addr-spec header value split into its URI and its header parameters. Without angle
/// brackets the first `;` starts the parameters, which is how RFC 3261 §20 reads an addr-spec in a header.
fn uri_and_parameters(value: &str) -> (&str, Vec<(String, Option<String>)>) {
    let value = value.trim();
    let (uri, rest) = match value.find('<') {
        Some(open) => {
            let inner = &value[open + 1..];
            match inner.split_once('>') {
                Some((uri, rest)) => (uri, rest),
                None => (inner, ""),
            }
        }
        None => match value.split_once(';') {
            Some((uri, rest)) => (uri, rest),
            None => (value, ""),
        },
    };
    let parameters = rest
        .split(';')
        .map(str::trim)
        .filter(|parameter| !parameter.is_empty())
        .map(|parameter| match parameter.split_once('=') {
            Some((name, value)) => (name.trim().to_owned(), Some(value.trim().to_owned())),
            None => (parameter.to_owned(), None),
        })
        .collect();
    (uri.trim(), parameters)
}

/// Every `[name, value]` header pair the handover carries, in the order they arrived. siphon-sip emits
/// one pair per header field value, so a header written twice arrives twice.
fn header_pairs(invite: &serde_json::Value) -> impl Iterator<Item = (&str, &str)> {
    invite
        .get("headers")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|header| {
            let pair = header.as_array()?;
            Some((pair.first()?.as_str()?, pair.get(1)?.as_str()?))
        })
}

/// The address the handover says the INVITE came from. Read from the same field [`source_of`] uses
/// rather than out of the string it builds: `sip:<ip>:<port>` is ambiguous for an IPv6 address, and
/// an address is the form every peer lookup that is not the registrar's wants.
pub(crate) fn source_address_of(payload: &serde_json::Value) -> Option<IpAddr> {
    payload
        .get("source_ip")
        .and_then(serde_json::Value::as_str)?
        .parse()
        .ok()
}

/// Where the handover says the INVITE came from, written the way the registrar records a binding's
/// source, so the two can be compared without either side guessing at the other's format.
fn source_of(payload: &serde_json::Value) -> Option<String> {
    let ip = payload
        .get("source_ip")
        .and_then(serde_json::Value::as_str)?;
    let port = payload
        .get("source_port")
        .and_then(serde_json::Value::as_u64)?;
    let transport = payload
        .get("transport")
        .and_then(serde_json::Value::as_str)?
        .to_ascii_lowercase();
    Some(format!("sip:{ip}:{port};transport={transport}"))
}

/// The host part of a sip or sips URI — the domain a call is going to — lower-cased, without a port or
/// parameters. `None` for a tel URI, another scheme, or a URI with no host.
pub(crate) fn uri_host(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once(':')?;
    if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
        return None;
    }
    let before_headers = rest.split('?').next().unwrap_or(rest);
    let hostport = match before_headers.split_once('@') {
        Some((_userinfo, hostport)) => hostport,
        None => before_headers,
    };
    let host = hostport.split([':', ';']).next().unwrap_or_default();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The user part of a sip, sips or tel URI: `Some(None)` when the URI has none, `None` when it is a
/// URI of another kind.
///
/// Shared with [`crate::transfer`], which reads a `Refer-To` with it: a transfer target is named the
/// same way a dialled number is, and reading it a second way is how the two would come to disagree
/// about a percent-encoded `+` or a user parameter.
pub(crate) fn uri_user(uri: &str) -> Option<Option<String>> {
    let (scheme, rest) = uri.split_once(':')?;
    if scheme.eq_ignore_ascii_case("tel") {
        let number = rest.split(';').next().unwrap_or_default();
        return Some((!number.is_empty()).then(|| percent_decode(number)));
    }
    if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
        return None;
    }
    let before_headers = rest.split('?').next().unwrap_or(rest);
    let Some((userinfo, _host)) = before_headers.split_once('@') else {
        return Some(None);
    };
    // RFC 3261 §19.1.1: userinfo is the user, then an optional `:password`; a telephone-subscriber
    // user carries its own `;` parameters.
    let user = userinfo.split([';', ':']).next().unwrap_or_default();
    Some((!user.is_empty()).then(|| percent_decode(user)))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).and_then(hex_value),
                bytes.get(index + 2).and_then(hex_value),
            )
        {
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: &u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload_with_headers(ruri: &str, headers: Vec<serde_json::Value>) -> serde_json::Value {
        json!({
            "invite": { "method": "INVITE", "ruri": ruri, "headers": headers, "body": null },
            "source_ip": "192.0.2.10",
            "source_port": 5060,
            "transport": "udp",
            "vars": {}
        })
    }

    fn payload(ruri: &str, from: &str) -> serde_json::Value {
        payload_with_headers(
            ruri,
            vec![
                json!(["Via", "SIP/2.0/UDP 192.0.2.10:5060;branch=z9hG4bK-1"]),
                json!(["From", from]),
                json!(["To", format!("<{ruri}>")]),
            ],
        )
    }

    const FROM: &str = "<sip:+15550142@example.com>;tag=1";

    #[test]
    fn the_digest_identity_the_script_handed_over_is_read_only_when_the_from_names_that_user() {
        let mut handed = payload("sip:202@office.test", "<sip:201@office.test>;tag=1");
        handed["vars"] = json!({ "auth_user": "201", "auth_realm": "Office.Test" });
        let call = parse(&handed).expect("parses");
        assert_eq!(
            call.authenticated,
            Some(Digest {
                user: "201".to_owned(),
                realm: "office.test".to_owned(),
            })
        );
        assert_eq!(
            call.source().authenticated,
            Some(Authenticated {
                user: "201",
                realm: "office.test"
            })
        );
        // Proving 201 and calling as 203 is neither.
        let mut other = payload("sip:202@office.test", "<sip:203@office.test>;tag=1");
        other["vars"] = handed["vars"].clone();
        assert_eq!(parse(&other).expect("parses").authenticated, None);
        // Nothing handed over, or half of it: nothing read.
        let plain = payload("sip:202@office.test", "<sip:201@office.test>;tag=1");
        assert_eq!(parse(&plain).expect("parses").authenticated, None);
        let mut half = plain.clone();
        half["vars"] = json!({ "auth_user": "201" });
        assert_eq!(parse(&half).expect("parses").authenticated, None);
        let mut empty = plain;
        empty["vars"] = json!({ "auth_user": "", "auth_realm": "office.test" });
        assert_eq!(parse(&empty).expect("parses").authenticated, None);
    }

    #[test]
    fn a_calls_source_names_a_websocket_transport_as_the_registrar_writes_it() {
        // The transport is whatever siphon-sip reports, lower-cased, so a browser's call is matched to its
        // binding (`...;transport=ws`) and an unknown name does not fail the parse.
        for (reported, written) in [
            ("WS", "ws"),
            ("wss", "wss"),
            ("udp", "udp"),
            ("Quic", "quic"),
        ] {
            let mut payload = payload("sip:202@office.test", FROM);
            payload["source_ip"] = json!("192.0.2.30");
            payload["source_port"] = json!(51000);
            payload["transport"] = json!(reported);
            assert_eq!(
                source_of(&payload),
                Some(format!("sip:192.0.2.30:51000;transport={written}")),
                "{reported}"
            );
        }
    }

    #[test]
    fn the_web_call_token_is_read_only_from_an_invite_that_arrived_over_websocket() {
        let token = format!("swc_{}", "ab".repeat(32));
        let with_token = |transport: &str| {
            let mut payload = payload_with_headers(
                "sip:web-call@office.test",
                vec![
                    json!(["From", FROM]),
                    json!(["x-siphon-web-call-token", format!(" {token} ")]),
                ],
            );
            payload["transport"] = json!(transport);
            parse(&payload).expect("parse").web_call_token
        };
        // Positive controls: both WebSocket spellings, whatever their case, hand the token over.
        assert_eq!(with_token("ws").as_deref(), Some(token.as_str()));
        assert_eq!(with_token("WSS").as_deref(), Some(token.as_str()));
        // The same header over any other transport is not read at all.
        for transport in ["udp", "tcp", "tls", "sctp"] {
            assert_eq!(with_token(transport), None, "{transport}");
        }
        // No header, no token, even over WebSocket; and an empty one is none.
        let mut bare = payload("sip:web-call@office.test", FROM);
        bare["transport"] = json!("wss");
        assert_eq!(parse(&bare).expect("parse").web_call_token, None);
    }

    #[test]
    fn another_nodes_hop_header_is_read_whatever_its_case_and_absent_otherwise() {
        let plain = parse(&payload("sip:202@office.test", FROM)).expect("parse");
        assert_eq!(plain.cluster_hop, None);
        let hopped = parse(&payload_with_headers(
            "sip:202@office.test;x-siphon-node=node-a",
            vec![
                json!(["From", "\"Test Caller\" <sip:201@office.test>;tag=9"]),
                json!([
                    "x-siphon-cluster",
                    " v1;from=node-a;kind=ext;aor=sip:202@office.test;ts=1;n=2;mac=00 "
                ]),
            ],
        ))
        .expect("parse");
        assert_eq!(
            hopped.cluster_hop.as_deref(),
            Some("v1;from=node-a;kind=ext;aor=sip:202@office.test;ts=1;n=2;mac=00")
        );
        // The From URI travels whole, without its tag, so the phone rung for the hop is shown what the
        // calling node presented.
        assert_eq!(hopped.caller_uri, "sip:201@office.test");
        assert_eq!(hopped.caller_name, "Test Caller");
    }

    #[test]
    fn the_dialled_number_is_the_user_part_of_the_request_uri() {
        let call = parse(&payload(
            "sip:+15550100@pbx.example.com;transport=udp",
            FROM,
        ))
        .expect("parse");
        assert_eq!(call.dialled_number.as_deref(), Some("+15550100"));
    }

    #[test]
    fn the_dialled_domain_is_the_host_of_the_request_uri_lower_cased_without_a_port() {
        for (ruri, expected) in [
            ("sip:202@Office.Test;transport=udp", Some("office.test")),
            ("sips:202@pbx.example.com:5061", Some("pbx.example.com")),
            ("sip:pbx.example.com", Some("pbx.example.com")),
            ("tel:+15550100", None),
        ] {
            let call = parse(&payload(ruri, FROM)).expect("parse");
            assert_eq!(call.dialled_domain.as_deref(), expected, "{ruri}");
        }
    }

    #[test]
    fn sips_uris_user_parameters_ports_and_percent_encoding_are_understood() {
        for (ruri, expected) in [
            ("sips:204@pbx.example.com", "204"),
            ("sip:+15550100;npdi@pbx.example.com", "+15550100"),
            ("sip:%2B15550100@pbx.example.com", "+15550100"),
            ("SIP:0201@pbx.example.com:5080", "0201"),
        ] {
            let call = parse(&payload(ruri, FROM)).expect("parse");
            assert_eq!(call.dialled_number.as_deref(), Some(expected), "{ruri}");
        }
    }

    #[test]
    fn a_tel_uri_gives_its_subscriber_number() {
        let call = parse(&payload("tel:+15550100;phone-context=example.com", FROM)).expect("parse");
        assert_eq!(call.dialled_number.as_deref(), Some("+15550100"));
    }

    #[test]
    fn a_request_uri_without_a_user_part_dials_nothing() {
        let call = parse(&payload("sip:pbx.example.com", FROM)).expect("parse");
        assert_eq!(call.dialled_number, None);
    }

    #[test]
    fn other_uri_schemes_are_refused() {
        assert_eq!(
            parse(&payload("urn:service:sos", FROM)),
            Err(IncomingError::UnsupportedUri("urn:service:sos".to_owned()))
        );
    }

    #[test]
    fn the_caller_is_the_from_header_with_its_display_name() {
        for (from, number, name) in [
            (
                "\"Test Caller\" <sip:+15550142@example.com>;tag=abc",
                "+15550142",
                "Test Caller",
            ),
            (
                "Test Caller <sip:+15550142@example.com>;tag=abc",
                "+15550142",
                "Test Caller",
            ),
            ("<sips:alice@example.com>;tag=abc", "alice", ""),
            ("sip:+15550142@example.com;tag=abc", "+15550142", ""),
            (
                "\"Say \\\"hi\\\"\" <tel:+15550142>",
                "+15550142",
                "Say \"hi\"",
            ),
            ("<sip:example.com>;tag=abc", "", ""),
        ] {
            let call = parse(&payload("sip:+15550100@pbx.example.com", from)).expect("parse");
            assert_eq!(call.caller_number, number, "{from}");
            assert_eq!(call.caller_name, name, "{from}");
        }
    }

    #[test]
    fn the_asserted_caller_is_the_first_asserted_identity_and_otherwise_the_from() {
        // The shape Microsoft Teams sends: a sip URI with user=phone, and the same party as a tel URI.
        let call = parse(&payload_with_headers(
            "sip:+15550100@office.sbc.example.test;user=phone",
            vec![
                json!([
                    "From",
                    "<sip:+15550111@sip.pstnhub.microsoft.com;user=phone>;tag=1"
                ]),
                json!([
                    "P-Asserted-Identity",
                    "<sip:+15550102@sip.pstnhub.microsoft.com;user=phone>, <tel:+15550199>"
                ]),
            ],
        ))
        .expect("parse");
        assert_eq!(call.asserted_caller.as_deref(), Some("+15550102"));
        // The From's own user is not what was asserted.
        assert_eq!(call.caller_number, "+15550111");
        // A tel URI is read as one too.
        let call = parse(&payload_with_headers(
            "sip:+15550100@office.sbc.example.test",
            vec![
                json!(["From", FROM]),
                json!(["p-asserted-identity", "<tel:+15550103>"]),
            ],
        ))
        .expect("parse");
        assert_eq!(call.asserted_caller.as_deref(), Some("+15550103"));
        // With no asserted identity, the From is all there is.
        let call = parse(&payload("sip:+15550100@pbx.example.com", FROM)).expect("parse");
        assert_eq!(call.asserted_caller.as_deref(), Some("+15550142"));
        // And with neither naming a user, nobody.
        let call = parse(&payload(
            "sip:+15550100@pbx.example.com",
            "<sip:example.com>;tag=1",
        ))
        .expect("parse");
        assert_eq!(call.asserted_caller, None);
    }

    #[test]
    fn the_request_uri_is_kept_exactly_as_it_arrived() {
        let ruri = "sip:+15550100@pbx.example.com:5060;transport=udp;user=phone";
        let call = parse(&payload(ruri, FROM)).expect("parse");
        assert_eq!(call.request_uri, ruri);
    }

    #[test]
    fn an_isc_request_carries_whether_the_caller_asked_for_privacy() {
        let served = json!([
            "P-Served-User",
            "<sip:+15550100@ims.example.test>;sescase=term;regstate=reg"
        ]);
        let mut with_privacy = isc_payload(vec![served.clone()]);
        with_privacy["invite"]["headers"]
            .as_array_mut()
            .expect("headers")
            .push(json!(["Privacy", "id"]));
        let asked = parse(&with_privacy).expect("parse").isc.expect("isc");
        assert!(asked.caller_withheld);
        let plain = parse(&isc_payload(vec![served]))
            .expect("parse")
            .isc
            .expect("isc");
        assert!(!plain.caller_withheld);
    }

    #[test]
    fn a_caller_who_withheld_their_identity_is_read_as_withheld() {
        for (from, privacy) in [
            ("<sip:+15550142@example.com>;tag=1", Some("id")),
            ("<sip:+15550142@example.com>;tag=1", Some("user;critical")),
            (
                "\"Anonymous\" <sip:anonymous@anonymous.invalid>;tag=1",
                None,
            ),
            ("<sip:anonymous@example.com>;tag=1", None),
        ] {
            let mut headers = vec![json!(["From", from])];
            if let Some(privacy) = privacy {
                headers.push(json!(["Privacy", privacy]));
            }
            let call = parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                headers,
            ))
            .expect("parse");
            assert!(call.caller_withheld, "{from} {privacy:?}");
        }
        // The controls: the same From with no privacy asked for, and a Privacy that says nothing about the
        // caller's identity.
        for privacy in [None, Some("none"), Some("session")] {
            let mut headers = vec![json!(["From", FROM])];
            if let Some(privacy) = privacy {
                headers.push(json!(["Privacy", privacy]));
            }
            let call = parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                headers,
            ))
            .expect("parse");
            assert!(!call.caller_withheld, "{privacy:?}");
            assert_eq!(call.caller_number, "+15550142");
        }
    }

    #[test]
    fn a_call_carrying_privacy_none_asks_to_be_presented_and_one_without_it_does_not() {
        let with = |privacy: Option<&str>| {
            let mut headers = vec![json!(["From", FROM])];
            if let Some(privacy) = privacy {
                headers.push(json!(["Privacy", privacy]));
            }
            parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                headers,
            ))
            .expect("parse")
        };
        assert!(with(Some("none")).caller_presents);
        // The controls: nothing, and a Privacy that withholds, are not a request to present.
        assert!(!with(None).caller_presents);
        assert!(!with(Some("id")).caller_presents);
    }

    #[test]
    fn header_names_match_whatever_their_case_and_the_compact_form_counts() {
        for name in ["from", "FROM", "f"] {
            let call = parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                vec![json!([name, FROM])],
            ))
            .expect("parse");
            assert_eq!(call.caller_number, "+15550142", "{name}");
        }
    }

    #[test]
    fn the_source_is_read_as_both_a_registrar_binding_and_an_address() {
        let call = parse(&payload("sip:+15550100@pbx.example.com", FROM)).expect("parse");
        assert_eq!(
            call.source.as_deref(),
            Some("sip:192.0.2.10:5060;transport=udp")
        );
        assert_eq!(
            call.source(),
            CallSource {
                binding: Some("sip:192.0.2.10:5060;transport=udp"),
                address: Some("192.0.2.10".parse().expect("address")),
                authenticated: None,
            }
        );
    }

    #[test]
    fn an_ipv6_source_gives_an_address_the_binding_string_could_not_be_parsed_back_into() {
        let mut payload = payload("sip:+15550100@pbx.example.com", FROM);
        payload["source_ip"] = json!("2001:db8::10");
        let call = parse(&payload).expect("parse");
        assert_eq!(
            call.source_address,
            Some("2001:db8::10".parse::<IpAddr>().expect("address"))
        );
    }

    #[test]
    fn a_handover_that_says_nothing_about_its_source_gives_neither_shape() {
        let mut payload = payload("sip:+15550100@pbx.example.com", FROM);
        payload
            .as_object_mut()
            .expect("object")
            .remove("source_ip")
            .expect("source_ip");
        let call = parse(&payload).expect("parse");
        assert_eq!(call.source(), CallSource::default());
    }

    fn isc_payload(extra: Vec<serde_json::Value>) -> serde_json::Value {
        let mut headers = vec![
            json!(["Via", "SIP/2.0/UDP 192.0.2.30:5060;branch=z9hG4bK-isc"]),
            json!(["Route", "<sip:192.0.2.40:5060;lr>"]),
            json!(["Route", "<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>"]),
            json!(["From", "<sip:+15550142@ims.example.test>;tag=1"]),
            json!(["To", "<sip:+15550100@ims.example.test>"]),
            json!([
                "P-Asserted-Identity",
                "<sip:+15550142@ims.example.test>, <tel:+15550142>"
            ]),
            json!([
                "P-Charging-Vector",
                "icid-value=abc123;orig-ioi=ims.example.test"
            ]),
        ];
        headers.extend(extra);
        payload_with_headers("sip:+15550100@ims.example.test;user=phone", headers)
    }

    #[test]
    fn an_s_cscf_handover_says_whose_call_it_is_and_the_way_back() {
        let call = parse(&isc_payload(vec![json!([
            "P-Served-User",
            "<sip:+15550100@ims.example.test>;sescase=term;regstate=reg"
        ])]))
        .expect("parse");
        assert_eq!(
            call.isc,
            Some(IscRequest {
                served_user: "sip:+15550100@ims.example.test".to_owned(),
                session_case: SessionCase::Terminating,
                route: vec![
                    "<sip:192.0.2.40:5060;lr>".to_owned(),
                    "<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>".to_owned()
                ],
                asserted_identity: Some("sip:+15550142@ims.example.test".to_owned()),
                charging_vector: Some("icid-value=abc123;orig-ioi=ims.example.test".to_owned()),
                request_uri: "sip:+15550100@ims.example.test;user=phone".to_owned(),
                caller_withheld: false,
            })
        );
    }

    #[test]
    fn the_session_case_is_read_whatever_its_spelling_and_a_bare_uri_carries_it_too() {
        for (served, expected) in [
            (
                "<sip:+15550101@ims.example.test>;sescase=orig",
                SessionCase::Originating,
            ),
            (
                "<sip:+15550101@ims.example.test>;SESCASE=ORIG",
                SessionCase::Originating,
            ),
            (
                "sip:+15550101@ims.example.test;sescase=term;regstate=unreg",
                SessionCase::Terminating,
            ),
        ] {
            let call = parse(&isc_payload(vec![json!(["P-Served-User", served])])).expect("parse");
            let isc = call.isc.expect(served);
            assert_eq!(isc.session_case, expected, "{served}");
            assert_eq!(
                isc.served_user, "sip:+15550101@ims.example.test",
                "{served}"
            );
        }
    }

    #[test]
    fn a_route_set_written_as_one_header_is_split_into_its_entries() {
        let mut payload = isc_payload(vec![json!([
            "P-Served-User",
            "<sip:+15550101@ims.example.test>;sescase=orig"
        ])]);
        let headers = payload["invite"]["headers"]
            .as_array_mut()
            .expect("headers");
        headers.retain(|header| header[0] != "Route");
        headers.push(json!([
            "Route",
            "<sip:192.0.2.40;lr>, <sip:orig@192.0.2.30;lr;odi=77>, <sip:bgcf.example.test;lr>"
        ]));
        let isc = parse(&payload).expect("parse").isc.expect("isc");
        assert_eq!(
            isc.return_route(OWN_HOST),
            [
                "<sip:orig@192.0.2.30;lr;odi=77>",
                "<sip:bgcf.example.test;lr>"
            ]
        );
    }

    /// The host this server's own Route entries name in [`isc_payload`].
    const OWN_HOST: &str = "192.0.2.40";

    /// An ISC request that arrived with `route`, for the tests of the way back.
    fn routed(route: &[&str]) -> IscRequest {
        let mut payload = isc_payload(vec![json!([
            "P-Served-User",
            "<sip:+15550101@ims.example.test>;sescase=term"
        ])]);
        let headers = payload["invite"]["headers"]
            .as_array_mut()
            .expect("headers");
        headers.retain(|header| header[0] != "Route");
        for entry in route {
            headers.push(json!(["Route", entry]));
        }
        parse(&payload).expect("parse").isc.expect("isc")
    }

    #[test]
    fn with_this_servers_entry_on_top_the_way_back_is_the_s_cscfs_entry_below_it() {
        // TS 24.229 §5.4.3.2 step 5: the AS URI on top, the S-CSCF's own below it.
        let request = routed(&[
            "<sip:192.0.2.40;lr>",
            "<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>",
        ]);
        assert_eq!(
            request.return_route(OWN_HOST),
            ["<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>"]
        );
    }

    #[test]
    fn an_s_cscf_that_sends_only_its_own_entry_is_sent_back_through_it() {
        // The S-CSCF reached this server by next hop and put no entry of ours on top. Skipping the top
        // entry regardless threw the S-CSCF's away, and every such call was refused for having no way
        // back.
        let request = routed(&["<sip:term@scscf-0.ims.example.test:6060;odi=4f1c2b;lr>"]);
        assert_eq!(
            request.return_route(OWN_HOST),
            ["<sip:term@scscf-0.ims.example.test:6060;odi=4f1c2b;lr>"]
        );
        // Nor is a whole list cut when the top entry is somebody else's.
        let request = routed(&[
            "<sip:term@scscf-0.ims.example.test;lr;odi=4f1c2b>",
            "<sip:192.0.2.40;lr>",
        ]);
        assert_eq!(
            request.return_route(OWN_HOST),
            [
                "<sip:term@scscf-0.ims.example.test;lr;odi=4f1c2b>",
                "<sip:192.0.2.40;lr>"
            ]
        );
    }

    #[test]
    fn this_servers_entry_is_recognised_whatever_its_port_parameters_case_or_form() {
        for own in [
            "<sip:192.0.2.40:5060;lr>",
            "<sip:192.0.2.40:5061;transport=tcp;lr>",
            "<sips:as@192.0.2.40;lr>",
            "sip:192.0.2.40;lr",
        ] {
            let request = routed(&[own, "<sip:term@192.0.2.30;lr;odi=1>"]);
            assert_eq!(
                request.return_route(OWN_HOST),
                ["<sip:term@192.0.2.30;lr;odi=1>"],
                "{own}"
            );
        }
        // By name too, compared without case, and every leading entry of ours is skipped.
        let request = routed(&[
            "<sip:PBX.ims.example.test:5060;lr>",
            "<sip:pbx.ims.example.test;lr>",
            "<sip:term@scscf-0.ims.example.test;lr;odi=1>",
        ]);
        assert_eq!(
            request.return_route("pbx.IMS.example.test"),
            ["<sip:term@scscf-0.ims.example.test;lr;odi=1>"]
        );
        // And an IPv6 reference, whose colons are not a port's.
        let request = routed(&[
            "<sip:[2001:db8::40]:5060;lr>",
            "<sip:term@[2001:db8::30];lr;odi=1>",
        ]);
        assert_eq!(
            request.return_route("[2001:DB8::40]"),
            ["<sip:term@[2001:db8::30];lr;odi=1>"]
        );
        assert_eq!(
            request.return_route("2001:db8::40"),
            ["<sip:term@[2001:db8::30];lr;odi=1>"]
        );
    }

    #[test]
    fn a_host_that_only_starts_like_this_servers_is_not_this_servers() {
        let request = routed(&["<sip:192.0.2.401;lr>", "<sip:term@192.0.2.30;lr;odi=1>"]);
        assert_eq!(request.return_route(OWN_HOST).len(), 2);
        let request = routed(&["<sip:192.0.2.4;lr>", "<sip:term@192.0.2.30;lr;odi=1>"]);
        assert_eq!(request.return_route(OWN_HOST).len(), 2);
    }

    #[test]
    fn nothing_below_this_servers_own_entries_is_no_way_back() {
        assert!(
            routed(&["<sip:192.0.2.40;lr>"])
                .return_route(OWN_HOST)
                .is_empty()
        );
        assert!(routed(&[]).return_route(OWN_HOST).is_empty());
    }

    #[test]
    fn without_a_session_case_there_is_no_isc_request() {
        // The positive control is the test above: the same INVITE with `sescase` is one.
        for extra in [
            vec![],
            vec![json!(["P-Served-User", "<sip:+15550101@ims.example.test>"])],
            vec![json!([
                "P-Served-User",
                "<sip:+15550101@ims.example.test>;sescase=orig-cdiv"
            ])],
            vec![json!(["P-Served-User", "<>;sescase=orig"])],
        ] {
            let call = parse(&isc_payload(extra.clone())).expect("parse");
            assert_eq!(call.isc, None, "{extra:?}");
        }
    }

    #[test]
    fn a_handover_without_an_invite_or_a_from_header_is_refused() {
        assert_eq!(parse(&json!({ "vars": {} })), Err(IncomingError::NoInvite));
        assert_eq!(
            parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                vec![json!(["To", "<sip:+15550100@pbx.example.com>"])],
            )),
            Err(IncomingError::NoFrom)
        );
    }
}
