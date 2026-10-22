//! The headers that say a call was diverted: `History-Info` (RFC 7044) and `Diversion` (RFC 5806).
//!
//! Two headers carry the same fact and neither is enough on its own. `History-Info` is the
//! standards-track one and the only one that carries a *chain* — every party the call has been aimed
//! at, in order, each with the reason it moved on — which is what a second divert must not lose.
//! `Diversion` is informational and deprecated on paper, and it is what most carriers actually parse.
//! So both are built, and which of them a trunk sends is that trunk's own setting.
//!
//! Everything here is pure: strings in, strings out, no clock and no I/O. That is what lets the same
//! functions be checked against the RFC's own published examples and against an independent decoder.
//!
//! **Only one header field value per name reaches the wire.** siphon-sip's control plane takes a
//! `dial` target's headers as a string map and writes each with `set`, which replaces rather than
//! appends, so a chain of `History-Info` entries cannot be sent as repeated header fields. Both RFCs
//! allow the comma-separated list form instead (RFC 7044 §4.3: `History-Info = ... hi-entry *(COMMA
//! hi-entry)`; RFC 5806 §4.1: `Diversion = ... 1#(name-addr ...)`), and that is what these build.
//!
//! **`Supported: histinfo` is deliberately not sent.** The option tag asks the far end to return the
//! history in its responses (RFC 7044 §12), which nothing here reads, and the B-leg's `Supported` is
//! the framework's: setting it from the control plane replaces the whole value, which would take
//! `timer` off a leg whose session timer we do render. Not worth a header nobody acts on.
//!
//! **Every entry that arrived goes out naming us, not the network it came through.** siphon-pbx is a
//! back-to-back user agent, and a B2BUA hides topology: the leg it sends is a new request, so RFC 5806's
//! "MUST NOT be removed or changed" (written for a proxy forwarding the same request) does not bind it.
//! A carrier's chain names its own switches, its own upstream peers and their addresses, and a divert can
//! leave through a different carrier, which has no business learning any of them. So each carried entry
//! keeps what the far end acts on (the number, a display name, `user=phone`, the `Reason` and `Privacy`
//! it carries, and the entry's own parameters: index, reason, counter) and its host becomes the one our
//! own entries name. Port, password, URI parameters such as `maddr` and `transport`, and any other header
//! smuggled into the URI are dropped.

use siphon_pbx_core::trunks::DiversionHeaders;
use siphon_pbx_flow::model::DivertReason;

/// The most hops carried forward from the chain that arrived.
///
/// A chain is written by whoever sent us the call, so its length is theirs to choose, and it goes out
/// again in an INVITE we pay to send. Twenty is far past any real forwarding depth — a call that has
/// been diverted twenty times is a loop, not a feature — and it keeps the header inside the datagram a
/// UDP trunk can carry. Past it the *oldest* entries are dropped: the recent hops are what a far end
/// reads to see where the call has just been, and dropping the newest would hide exactly the loop the
/// length is evidence of.
const MAX_CARRIED_ENTRIES: usize = 20;

/// What the INVITE that arrived already said about the call having been diverted.
///
/// Each string is one header field value, exactly as it arrived, in arrival order. A single value may
/// itself hold several comma-separated entries; nothing here re-folds them, so the order the peer wrote
/// is the order that goes out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Received {
    /// Every `History-Info` value, oldest hop first, as RFC 7044 §4.3 orders them.
    pub history_info: Vec<String>,
    /// Every `Diversion` value, most recent diversion first, as RFC 5806 §4.1 orders them.
    pub diversion: Vec<String>,
}

impl Received {
    /// Whether the call arriving had already been diverted, as far as its headers say.
    pub fn is_empty(&self) -> bool {
        self.history_info.is_empty() && self.diversion.is_empty()
    }

    /// Take the two headers out of an INVITE's `[name, value]` pairs, matching the name whatever its
    /// case (RFC 3261 §7.3.1). Neither header has a compact form.
    pub fn from_headers<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut received = Self::default();
        for (name, value) in headers {
            let value = sanitise(value);
            if value.is_empty() {
                continue;
            }
            if name.eq_ignore_ascii_case("History-Info") {
                received.history_info.push(value);
            } else if name.eq_ignore_ascii_case("Diversion") {
                received.diversion.push(value);
            }
        }
        received
    }
}

/// One hop of forwarding: whose call it is, why it is moving, and where it is going now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hop<'a> {
    /// The URI the call was placed to, which begins the chain when nothing arrived with one.
    pub original: &'a str,
    /// The URI of the party forwarding the call now: the extension whose phone did not answer, or the
    /// number the call was placed to where nothing had rung yet.
    pub diverting: &'a str,
    /// The URI this leg is aimed at. Per leg, not per call: a hunt down two trunks aims the same
    /// number at two different hosts, and the history has to name the one it is being sent to.
    pub target: &'a str,
    pub reason: DivertReason,
    /// The host every entry that arrived is rewritten to name: the one our own entries use, so the
    /// chain reads as one network's, ours. See the module's note on topology.
    pub own_host: &'a str,
}

/// The headers a diverted leg carries, ready to hand to `dial` as its target's `headers`.
///
/// `which` is the trunk's own setting; a divert to one of the organisation's own extensions passes
/// [`DiversionHeaders::Both`], since there is no trunk to have an opinion and a desk phone reads
/// whichever it understands.
pub fn headers(
    received: &Received,
    hop: &Hop<'_>,
    which: DiversionHeaders,
) -> Vec<(String, String)> {
    let mut headers = Vec::with_capacity(2);
    if which.sends_history_info() {
        headers.push((
            "History-Info".to_owned(),
            history_info(&received.history_info, hop),
        ));
    }
    if which.sends_diversion() {
        headers.push(("Diversion".to_owned(), diversion(&received.diversion, hop)));
    }
    headers
}

/// The `History-Info` value for a leg: the chain that arrived, the diverting party with the reason it
/// gave up, and the new target, in that order.
///
/// The reason goes on the *diverting* party's entry, not on the new target's, because RFC 7044 §10.2
/// puts it there: "The SIP entity MUST include a Reason header field, containing the SIP Response Code,
/// in the 'headers' component of the hi-targeted-to-uri in the last hi-entry added to the cache" — the
/// last entry added is the one that has just stopped being tried. Putting it on the new target would
/// claim the call had already failed there.
///
/// **The chain is built from the request that arrived, not from an earlier divert of the same call.** A
/// flow that forwards somewhere, finds nobody, and forwards somewhere else sends the second destination a
/// chain naming the party the call was for and the reason it moved on, with no mention of the first
/// destination. That is complete for the party being offered the call — who it was for, and why it is
/// being offered to them — and it keeps the reason attached to one of our own parties rather than to
/// somebody else's number that a later reason would be a statement about.
pub fn history_info(received: &[String], hop: &Hop<'_>) -> String {
    let mut entries: Vec<Entry> = received
        .iter()
        .flat_map(|value| Entry::parse_list(value))
        .map(|entry| entry.hiding_topology(hop.own_host))
        .collect();
    if entries.len() > MAX_CARRIED_ENTRIES {
        entries.drain(..entries.len() - MAX_CARRIED_ENTRIES);
    }
    // A call that arrived with no history starts one, so the far end still learns who the call was
    // originally for — which is the whole reason its mailbox can greet the caller correctly.
    if entries.is_empty() {
        entries.push(Entry::targeted_at(hop.original, "1"));
    }
    // The party diverting now has to be the last entry before the new target, so that the reason lands
    // on it. It usually already is — the previous hop aimed the call at us — but a call that rang an
    // extension first is being forwarded by that extension, which no chain mentions yet.
    if !entries
        .last()
        .is_some_and(|last| last.aims_at_the_same_user_as(hop.diverting))
    {
        let index = next_index(&entries);
        entries.push(Entry::targeted_at(hop.diverting, &index));
    }
    if let Some(last) = entries.last_mut() {
        last.add_reason(hop.reason.cause_code());
    }
    let index = next_index(&entries);
    entries.push(Entry::targeted_at(hop.target, &index));
    entries
        .iter()
        .map(Entry::render)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `Diversion` value for a leg: this diversion first, then every one that arrived, each naming our
/// host rather than the one it arrived with (see the module's note on topology).
///
/// Newest first, which is the opposite of `History-Info`'s order and is RFC 5806 §4.1's: "the topmost
/// header represents the most recent diversion". Nothing is removed and the order and parameters stay as
/// they arrived, so a far end counting hops or reading reasons sees the same chain.
pub fn diversion(received: &[String], hop: &Hop<'_>) -> String {
    let mine = format!(
        "<{}>;reason={};counter=1",
        hop.diverting,
        hop.reason.diversion_token()
    );
    let carried = received
        .iter()
        .flat_map(|value| Entry::parse_list(value))
        .take(MAX_CARRIED_ENTRIES)
        .map(|entry| entry.hiding_topology(hop.own_host).render());
    std::iter::once(mine)
        .chain(carried)
        .collect::<Vec<_>>()
        .join(", ")
}

/// One `hi-entry`: its `name-addr` as written, and the header parameters after it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// The name-addr, angle brackets and any display name included, exactly as it will be written.
    addr: String,
    /// The parameters after the name-addr, each without its leading `;`.
    params: Vec<String>,
}

impl Entry {
    /// An entry aiming the request at `uri`, with this index and nothing else.
    fn targeted_at(uri: &str, index: &str) -> Self {
        Self {
            addr: format!("<{}>", sanitise(uri)),
            params: vec![format!("index={index}")],
        }
    }

    /// Every entry in one header field value, splitting on the commas that separate entries and not on
    /// those inside a URI or a quoted display name.
    fn parse_list(value: &str) -> Vec<Self> {
        split_entries(&sanitise(value))
            .into_iter()
            .filter_map(|entry| Self::parse(&entry))
            .collect()
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        // A bracketed name-addr ends at the `>` that closes its `<`; everything after that is header
        // parameters. Looking for the `>` on its own would split at one inside a display name instead,
        // and the whole entry after it would read as parameters. Without brackets it is an addr-spec,
        // whose own `;` parameters belong to the URI (RFC 3261 §20), so the whole of it is the address
        // and there are no header parameters to read.
        let closing = text
            .find('<')
            .and_then(|open| text[open..].find('>').map(|close| open + close));
        let (addr, rest) = match closing {
            Some(close) => text.split_at(close + 1),
            None => (text, ""),
        };
        let params = rest
            .split(';')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        Some(Self {
            addr: addr.trim().to_owned(),
            params,
        })
    }

    /// The entry with its address rewritten to name `own_host`, keeping only what the far end acts on.
    ///
    /// A `sip:` or `sips:` URI keeps its scheme, its user (without a password), a `user=` parameter and
    /// the `Reason` and `Privacy` in its headers component; everything else in it is the sending network's
    /// topology and is dropped. A URI of any other scheme (`tel:`) names no host, so it is left alone.
    fn hiding_topology(mut self, own_host: &str) -> Self {
        let (display, uri) = match self.addr.find('<') {
            Some(open) => {
                let inside = &self.addr[open + 1..];
                let inside = inside.strip_suffix('>').unwrap_or(inside);
                (self.addr[..open].trim_end(), inside)
            }
            None => ("", self.addr.as_str()),
        };
        let Some((scheme, rest)) = uri.split_once(':') else {
            return self;
        };
        if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
            return self;
        }
        let (before_headers, headers) = match rest.split_once('?') {
            Some((before, headers)) => (before, Some(headers)),
            None => (rest, None),
        };
        let (user, host_and_params) = match before_headers.split_once('@') {
            Some((userinfo, after)) => (userinfo.split(':').next().unwrap_or_default(), after),
            None => ("", before_headers),
        };
        let mut hidden = format!("{scheme}:");
        if !user.is_empty() {
            hidden.push_str(user);
            hidden.push('@');
        }
        hidden.push_str(own_host);
        for param in host_and_params.split(';').skip(1) {
            let name = param.split('=').next().unwrap_or_default().trim();
            if name.eq_ignore_ascii_case("user") {
                hidden.push(';');
                hidden.push_str(param.trim());
            }
        }
        let kept: Vec<&str> = headers
            .into_iter()
            .flat_map(|headers| headers.split('&'))
            .filter(|header| {
                let name = header.split('=').next().unwrap_or_default();
                name.eq_ignore_ascii_case("Reason") || name.eq_ignore_ascii_case("Privacy")
            })
            .collect();
        if !kept.is_empty() {
            hidden.push('?');
            hidden.push_str(&kept.join("&"));
        }
        self.addr = if display.is_empty() {
            format!("<{hidden}>")
        } else {
            format!("{display} <{hidden}>")
        };
        self
    }

    /// This entry's `index`, if it has one.
    fn index(&self) -> Option<&str> {
        self.params.iter().find_map(|param| {
            let (name, value) = param.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("index")
                .then_some(value.trim())
        })
    }

    /// Whether this entry aims at the same user as `uri`.
    ///
    /// The user part only, and deliberately: the entry was written by whoever sent us the call, so the
    /// host in it is their idea of where our number lives — an address, a trunk's own domain, whatever
    /// their routing put there — and none of those has to match the SIP domain we would write. The user
    /// part is the number, which is the thing being compared.
    fn aims_at_the_same_user_as(&self, uri: &str) -> bool {
        match (user_of(&self.addr), user_of(uri)) {
            (Some(mine), Some(theirs)) => mine.eq_ignore_ascii_case(theirs),
            _ => false,
        }
    }

    /// Put `Reason: SIP;cause=<code>` in the URI's headers component, where RFC 7044 §10.2 carries it.
    ///
    /// The `;` and `=` inside it are escaped (`%3B`, `%3D`) because they would otherwise end the URI's
    /// own parameter and header syntax. Only the cause: a `text=` would need a pair of escaped quotes
    /// around a phrase no far end reads, and every escape is another chance to write a URI a peer
    /// refuses. An entry that already carries a reason keeps it — it is the sending party's statement
    /// about their own hop, not ours to correct.
    fn add_reason(&mut self, cause: u16) {
        if self.has_reason() {
            return;
        }
        let reason = format!("Reason=SIP%3Bcause%3D{cause}");
        // An addr-spec has to be bracketed first: unbracketed, the `?` would read as part of the
        // previous parameter's value and the entry would be one string with no structure.
        if !self.addr.ends_with('>') {
            self.addr = format!("<{}>", self.addr);
        }
        let inside_ends = self.addr.len() - 1;
        let inside = &self.addr[..inside_ends];
        // A URI already carrying a headers component gets another header, joined with `&`.
        let separator = if inside.contains('?') { '&' } else { '?' };
        self.addr = format!("{inside}{separator}{reason}>");
    }

    fn has_reason(&self) -> bool {
        let Some(question) = self.addr.find('?') else {
            return false;
        };
        self.addr[question + 1..].split('&').any(|header| {
            header
                .split('=')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("Reason"))
        })
    }

    fn render(&self) -> String {
        let mut rendered = self.addr.clone();
        for param in &self.params {
            rendered.push(';');
            rendered.push_str(param);
        }
        rendered
    }
}

/// The index for the entry after these: the last one's, with its rightmost number raised by one
/// (RFC 7044 §4.3.3.1, "incrementing the rightmost value from the hi-index in the last hi-entry").
///
/// A chain whose last entry has no index, or one this cannot read, is numbered from how many entries
/// there are instead. That is a guess, but a flat chain is what an unindexed one is, and an entry with
/// no index at all is a peer's bug rather than a shape to preserve.
fn next_index(entries: &[Entry]) -> String {
    let flat = || (entries.len() + 1).to_string();
    let Some(index) = entries.last().and_then(Entry::index) else {
        return flat();
    };
    let (before, last) = match index.rsplit_once('.') {
        Some((before, last)) => (Some(before), last),
        None => (None, index),
    };
    let Ok(number) = last.parse::<u64>() else {
        return flat();
    };
    match before {
        Some(before) => format!("{before}.{}", number + 1),
        None => (number + 1).to_string(),
    }
}

/// The user part of a `<sip:user@host>` or bare `sip:user@host`, without its URI parameters or headers.
fn user_of(addr: &str) -> Option<&str> {
    let inside = match addr.find('<') {
        Some(open) => {
            let rest = &addr[open + 1..];
            rest.split('>').next().unwrap_or(rest)
        }
        None => addr,
    };
    let (_scheme, rest) = inside.split_once(':')?;
    let before_headers = rest.split('?').next().unwrap_or(rest);
    let (userinfo, _host) = before_headers.split_once('@')?;
    let user = userinfo.split([';', ':']).next().unwrap_or_default();
    (!user.is_empty()).then_some(user)
}

/// Split a header field value on the commas that separate entries, ignoring those inside a URI's angle
/// brackets or a quoted display name.
fn split_entries(value: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = String::new();
    let mut in_angles = false;
    let mut in_quotes = false;
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => {
                current.push(character);
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                current.push(character);
            }
            '<' if !in_quotes => {
                in_angles = true;
                current.push(character);
            }
            '>' if !in_quotes => {
                in_angles = false;
                current.push(character);
            }
            ',' if !in_angles && !in_quotes => {
                entries.push(std::mem::take(&mut current));
            }
            other => current.push(other),
        }
    }
    entries.push(current);
    entries
        .into_iter()
        .map(|entry| entry.trim().to_owned())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// A value with everything that could end a header line taken out, and its edges trimmed.
///
/// siphon-sip writes a control-supplied header as `name: value\r\n` with no validation of its own, so a
/// carriage return inside a value we pass on is a second header of the peer's choosing on an INVITE we
/// send. These values come from a peer's INVITE, so this is not hypothetical, and stripping is right
/// rather than refusing: a call that has been diverted still has to go somewhere.
fn sanitise(value: &str) -> String {
    value
        .chars()
        .filter(|character| !matches!(character, '\r' | '\n' | '\0'))
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REASON_302: &str = "Reason=SIP%3Bcause%3D302";

    fn hop<'a>(diverting: &'a str, target: &'a str, reason: DivertReason) -> Hop<'a> {
        Hop {
            original: "sip:+15550100@pbx.example.test",
            diverting,
            target,
            reason,
            own_host: "pbx.example.test",
        }
    }

    #[test]
    fn a_first_divert_names_the_party_that_diverted_and_the_new_target() {
        let hop = hop(
            "sip:+15550100@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::Unconditional,
        );
        assert_eq!(
            history_info(&[], &hop),
            format!(
                "<sip:+15550100@pbx.example.test?{REASON_302}>;index=1, \
                 <sip:+15550188@carrier.example.test>;index=2"
            )
        );
    }

    #[test]
    fn a_divert_after_a_ring_names_the_extension_that_did_not_answer_between_the_two() {
        // The shape that matters most: the call came in on a number, rang a phone, and that phone is
        // forwarding it. All three parties belong in the chain, and the reason belongs to the phone.
        let hop = hop(
            "sip:201@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::NoAnswer,
        );
        assert_eq!(
            history_info(&[], &hop),
            "<sip:+15550100@pbx.example.test>;index=1, \
             <sip:201@pbx.example.test?Reason=SIP%3Bcause%3D408>;index=2, \
             <sip:+15550188@carrier.example.test>;index=3"
        );
    }

    #[test]
    fn a_second_divert_appends_and_keeps_every_earlier_hop() {
        // What a chain must never do: lose the first hop. The second divert's entry is index 3, the
        // first two are untouched, and the reason lands on the party that is diverting now.
        let arrived = [
            "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1, \
                        <sip:+15550188@pbx.example.test>;index=2"
                .to_owned(),
        ];
        let hop = hop(
            "sip:+15550188@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::UserBusy,
        );
        assert_eq!(
            history_info(&arrived, &hop),
            "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1, \
             <sip:+15550188@pbx.example.test?Reason=SIP%3Bcause%3D486>;index=2, \
             <sip:+15550199@carrier.example.test>;index=3"
        );
    }

    #[test]
    fn a_chain_that_arrived_as_several_header_fields_keeps_its_order() {
        // One value per header field is how siphon-sip reports them, so a peer that wrote three lines
        // arrives as three strings and has to come out as one comma-separated list in the same order.
        let arrived = [
            "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1".to_owned(),
            "<sip:+15550177@pbx.example.test?Reason=SIP%3Bcause%3D408>;index=2".to_owned(),
            "<sip:+15550188@pbx.example.test>;index=3".to_owned(),
        ];
        let hop = hop(
            "sip:+15550188@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::Unavailable,
        );
        let built = history_info(&arrived, &hop);
        assert!(built.starts_with(&arrived[0]), "{built}");
        assert!(built.contains(&arrived[1]), "{built}");
        assert!(
            built.ends_with(
                "<sip:+15550188@pbx.example.test?Reason=SIP%3Bcause%3D503>;index=3, \
                             <sip:+15550199@carrier.example.test>;index=4"
            ),
            "{built}"
        );
    }

    #[test]
    fn an_index_deeper_than_one_level_has_its_rightmost_number_raised() {
        // RFC 7044 section 4.3.3.1: the rightmost value is incremented, and the levels above it stay.
        // A forked hop upstream is what puts a call on 1.2 in the first place.
        let arrived =
            ["<sip:+15550100@pbx.example.test>;index=1.1, <sip:+15550188@pbx.example.test>;index=1.2"
                .to_owned()];
        let hop = hop(
            "sip:+15550188@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::NoAnswer,
        );
        assert!(
            history_info(&arrived, &hop)
                .ends_with("<sip:+15550199@carrier.example.test>;index=1.3"),
            "{}",
            history_info(&arrived, &hop)
        );
    }

    #[test]
    fn an_entry_that_already_carries_a_reason_keeps_the_one_it_came_with() {
        // The peer's statement about their own hop. Overwriting it would rewrite history rather than
        // add to it, and 486 and 408 are not the same call.
        let arrived =
            ["<sip:+15550188@pbx.example.test?Reason=SIP%3Bcause%3D486>;index=1".to_owned()];
        let hop = hop(
            "sip:+15550188@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::NoAnswer,
        );
        let built = history_info(&arrived, &hop);
        assert!(built.contains("cause%3D486"), "{built}");
        assert!(!built.contains("cause%3D408"), "{built}");
    }

    #[test]
    fn a_reason_joins_a_uri_that_already_has_a_headers_component() {
        // `?` opens the component and `&` adds to it (RFC 3261 section 19.1.1), so a second `?` would
        // be a URI nobody can parse.
        let arrived = ["<sip:+15550188@pbx.example.test?Privacy=history>;index=1".to_owned()];
        let hop = hop(
            "sip:+15550188@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::Unconditional,
        );
        let built = history_info(&arrived, &hop);
        assert!(
            built.contains(
                "<sip:+15550188@pbx.example.test?Privacy=history&Reason=SIP%3Bcause%3D302>"
            ),
            "{built}"
        );
        assert_eq!(built.matches('?').count(), 1, "{built}");
    }

    #[test]
    fn each_reason_carries_its_own_rfc_4458_cause_code() {
        for (reason, cause) in [
            (DivertReason::Unconditional, "302"),
            (DivertReason::UserBusy, "486"),
            (DivertReason::NoAnswer, "408"),
            (DivertReason::Unavailable, "503"),
        ] {
            let hop = hop(
                "sip:201@pbx.example.test",
                "sip:+15550188@carrier.example.test",
                reason,
            );
            assert!(
                history_info(&[], &hop).contains(&format!("cause%3D{cause}")),
                "{reason}"
            );
        }
    }

    #[test]
    fn the_newest_diversion_comes_first_and_the_ones_that_arrived_are_untouched() {
        // RFC 5806 section 4.1, and the opposite order from History-Info. Getting the two the same way
        // round is the easy mistake, so this pins both.
        let arrived =
            ["<sip:+15550100@pbx.example.test>;reason=unconditional;counter=1".to_owned()];
        let hop = hop(
            "sip:201@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::UserBusy,
        );
        assert_eq!(
            diversion(&arrived, &hop),
            "<sip:201@pbx.example.test>;reason=user-busy;counter=1, \
             <sip:+15550100@pbx.example.test>;reason=unconditional;counter=1"
        );
    }

    #[test]
    fn the_diversion_reason_uses_the_rfcs_own_spelling_not_the_blocks() {
        for (reason, token) in [
            (DivertReason::Unconditional, "unconditional"),
            (DivertReason::UserBusy, "user-busy"),
            (DivertReason::NoAnswer, "no-answer"),
            (DivertReason::Unavailable, "unavailable"),
        ] {
            let hop = hop(
                "sip:201@pbx.example.test",
                "sip:+15550188@carrier.example.test",
                reason,
            );
            assert!(
                diversion(&[], &hop).contains(&format!(";reason={token};")),
                "{reason} became {}",
                diversion(&[], &hop)
            );
        }
        // The block's own spelling must not reach the wire.
        let hop = hop(
            "sip:201@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::UserBusy,
        );
        assert!(!diversion(&[], &hop).contains("user_busy"));
    }

    #[test]
    fn a_trunk_sends_only_the_headers_it_is_set_to_send() {
        let received = Received::default();
        let hop = hop(
            "sip:201@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::NoAnswer,
        );
        let names = |which| {
            headers(&received, &hop, which)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(DiversionHeaders::Both), ["History-Info", "Diversion"]);
        assert_eq!(names(DiversionHeaders::HistoryInfo), ["History-Info"]);
        assert_eq!(names(DiversionHeaders::Diversion), ["Diversion"]);
        assert!(names(DiversionHeaders::None).is_empty());
    }

    #[test]
    fn a_header_a_peer_wrote_cannot_smuggle_a_second_header_into_the_leg_we_send() {
        // siphon-sip writes a control-supplied header raw. A carriage return carried through from a
        // peer's INVITE would be a header of their choosing on an INVITE we pay to send.
        let arrived = [
            "<sip:+15550188@pbx.example.test>;index=1\r\nRoute: <sip:evil.invalid;lr>".to_owned(),
        ];
        let hop = hop(
            "sip:+15550188@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::NoAnswer,
        );
        for built in [history_info(&arrived, &hop), diversion(&arrived, &hop)] {
            assert!(!built.contains('\r'), "{built}");
            assert!(!built.contains('\n'), "{built}");
        }
        // And the same through the reader, which is where a real one arrives.
        let received = Received::from_headers([("History-Info", "<sip:a@b>;index=1\r\nRoute: x")]);
        assert_eq!(
            received.history_info,
            vec!["<sip:a@b>;index=1Route: x".to_owned()]
        );
    }

    #[test]
    fn a_chain_longer_than_any_real_one_is_cut_from_its_oldest_end() {
        let arrived: Vec<String> = (1..=30)
            .map(|index| format!("<sip:+155501{index:02}@pbx.example.test>;index={index}"))
            .collect();
        let hop = hop(
            "sip:+15550130@pbx.example.test",
            "sip:+15550199@carrier.example.test",
            DivertReason::NoAnswer,
        );
        let built = history_info(&arrived, &hop);
        // The oldest are gone, the newest are there, and the new entry is on the end. The indexes carry
        // on from where the chain that arrived left off, so the gap is visible rather than papered over.
        assert!(!built.contains("index=1,"), "{built}");
        assert!(
            built.starts_with("<sip:+15550111@pbx.example.test>;index=11"),
            "{built}"
        );
        assert!(
            built.contains("<sip:+15550130@pbx.example.test?Reason=SIP%3Bcause%3D408>;index=30"),
            "{built}"
        );
        assert!(
            built.ends_with("<sip:+15550199@carrier.example.test>;index=31"),
            "{built}"
        );
        assert_eq!(built.matches(";index=").count(), MAX_CARRIED_ENTRIES + 1);
    }

    #[test]
    fn the_two_headers_are_read_off_an_invite_whatever_case_their_names_have() {
        let received = Received::from_headers([
            ("Via", "SIP/2.0/UDP 192.0.2.10:5060;branch=z9hG4bK-1"),
            ("history-info", "<sip:a@b.test>;index=1"),
            ("HISTORY-INFO", "<sip:c@d.test>;index=2"),
            ("DIVERSION", "<sip:e@f.test>;reason=unconditional"),
            ("From", "<sip:+15550142@example.test>;tag=1"),
        ]);
        assert_eq!(
            received.history_info,
            ["<sip:a@b.test>;index=1", "<sip:c@d.test>;index=2"]
        );
        assert_eq!(received.diversion, ["<sip:e@f.test>;reason=unconditional"]);
        assert!(!received.is_empty());
        assert!(Received::from_headers([("Via", "x")]).is_empty());
    }

    #[test]
    fn a_comma_inside_a_display_name_does_not_split_an_entry() {
        let entries =
            split_entries("\"Smith, John\" <sip:a@b.test>;index=1, <sip:c@d.test>;index=2");
        assert_eq!(
            entries,
            [
                "\"Smith, John\" <sip:a@b.test>;index=1",
                "<sip:c@d.test>;index=2"
            ]
        );
    }

    #[test]
    fn the_examples_rfc_7044_publishes_parse_back_entry_by_entry() {
        // The RFC's own section 9 example, folded as it is printed there. Read against RFC 7044 as
        // published: three entries, a Privacy header beside a Reason in the second, and the index of
        // each. Parsing these is what a second divert depends on, so they are checked against the
        // document rather than against anything this file wrote.
        let published = "<sip:UserA@ims.example.com?Reason=SIP%3Bcause%3D302>;index=1.1, \
                         <sip:UserB@example.com?Privacy=history&Reason=SIP%3Bcause%3D486>;index=1.2;mp=1.1, \
                         <sip:45432@192.0.2.3>;index=1.3;rc=1.2";
        let entries = Entry::parse_list(published);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].index(), Some("1.1"));
        assert_eq!(entries[1].index(), Some("1.2"));
        assert_eq!(entries[2].index(), Some("1.3"));
        assert!(entries[0].has_reason());
        assert!(entries[1].has_reason());
        assert!(!entries[2].has_reason());
        assert_eq!(entries[1].params, ["index=1.2", "mp=1.1"]);
        assert_eq!(user_of(&entries[2].addr), Some("45432"));
        // And every one of them comes back out exactly as it went in.
        assert_eq!(
            entries
                .iter()
                .map(Entry::render)
                .collect::<Vec<_>>()
                .join(", "),
            published
        );
        // Carried forward, the whole chain survives with its numbers, reasons, privacy and indexes, each
        // entry naming our host instead of the network it came through, and only the tail is new.
        let hop = hop(
            "sip:45432@192.0.2.3",
            "sip:+15550199@carrier.example.test",
            DivertReason::NoAnswer,
        );
        let built = history_info(&[published.to_owned()], &hop);
        assert!(
            built.starts_with(
                "<sip:UserA@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1.1, \
                 <sip:UserB@pbx.example.test?Privacy=history&Reason=SIP%3Bcause%3D486>;index=1.2;mp=1.1"
            ),
            "{built}"
        );
        assert!(
            built
                .contains("<sip:45432@pbx.example.test?Reason=SIP%3Bcause%3D408>;index=1.3;rc=1.2"),
            "{built}"
        );
        assert!(
            built.ends_with("<sip:+15550199@carrier.example.test>;index=1.4"),
            "{built}"
        );
    }

    #[test]
    fn an_entry_with_no_index_is_numbered_flat_rather_than_dropped() {
        let arrived = ["<sip:+15550100@pbx.example.test>".to_owned()];
        let hop = hop(
            "sip:+15550100@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::Unconditional,
        );
        assert!(
            history_info(&arrived, &hop).ends_with("<sip:+15550188@carrier.example.test>;index=2"),
            "{}",
            history_info(&arrived, &hop)
        );
    }

    #[test]
    fn an_angle_bracket_in_a_display_name_does_not_end_the_address() {
        // The entry is a peer's to write, and the URI ends at the bracket that closes the one it opened,
        // not at the first `>` in the line. Split at the wrong one and the index reads as part of the
        // address, so the chain gains an entry with no index and loses its numbering.
        let entry =
            Entry::parse("\"a > b\" <sip:+15550100@pbx.example.test>;index=2").expect("entry");
        assert_eq!(entry.index(), Some("2"));
        assert_eq!(user_of(&entry.addr), Some("+15550100"));
        assert_eq!(
            entry.render(),
            "\"a > b\" <sip:+15550100@pbx.example.test>;index=2"
        );
    }

    #[test]
    fn an_unbracketed_address_is_bracketed_before_a_reason_is_put_in_its_uri() {
        let mut entry = Entry::parse("sip:+15550100@pbx.example.test").expect("an entry");
        entry.add_reason(486);
        assert_eq!(
            entry.render(),
            "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D486>"
        );
    }

    #[test]
    fn an_entry_that_arrived_names_our_host_not_the_network_it_came_through() {
        // The live shape: a carrier forwards one of its numbers to us and says so from one of its own
        // switches. A divert onward, perhaps through another carrier, must not hand that address on.
        let received = Received {
            history_info: vec![
                "<sip:+15550100@198.51.100.21:5060?Reason=SIP%3Bcause%3D302>;index=1".to_owned(),
            ],
            diversion: vec!["<sip:+15550100@198.51.100.21>;reason=unconditional".to_owned()],
        };
        let hop = hop(
            "sip:201@pbx.example.test",
            "sip:+15550188@carrier.example.test",
            DivertReason::NoAnswer,
        );
        let built = headers(&received, &hop, DiversionHeaders::Both);
        for (name, value) in &built {
            assert!(!value.contains("198.51.100"), "{name}: {value}");
        }
        assert_eq!(
            diversion(&received.diversion, &hop),
            "<sip:201@pbx.example.test>;reason=no-answer;counter=1, \
             <sip:+15550100@pbx.example.test>;reason=unconditional"
        );
        assert!(
            history_info(&received.history_info, &hop)
                .starts_with("<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1, "),
            "{}",
            history_info(&received.history_info, &hop)
        );
    }

    #[test]
    fn hiding_an_entry_keeps_what_the_far_end_acts_on_and_drops_the_rest() {
        let entry = Entry::parse(
            "\"Sales\" <sips:+15550100:secret@[2001:db8::1]:5061;user=phone;transport=tls;maddr=192.0.2.9\
             ?Route=%3Csip%3Ainternal.invalid%3E&Privacy=history&Reason=SIP%3Bcause%3D486>;index=2;counter=3",
        )
        .expect("an entry")
        .hiding_topology("pbx.example.test");
        assert_eq!(
            entry.render(),
            "\"Sales\" <sips:+15550100@pbx.example.test;user=phone?Privacy=history&Reason=SIP%3Bcause%3D486>\
             ;index=2;counter=3"
        );
    }

    #[test]
    fn an_entry_with_no_host_to_hide_is_left_as_it_arrived() {
        // A tel: URI names a number and no network, so there is nothing in it to rewrite.
        let entry = Entry::parse("<tel:+15550100>;index=1")
            .expect("an entry")
            .hiding_topology("pbx.example.test");
        assert_eq!(entry.render(), "<tel:+15550100>;index=1");
    }

    #[test]
    fn an_entry_already_naming_our_host_is_unchanged_by_hiding() {
        // The positive control for the rewrite: an entry that only ever named us comes out byte for byte.
        let written = "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1";
        let entry = Entry::parse(written)
            .expect("an entry")
            .hiding_topology("pbx.example.test");
        assert_eq!(entry.render(), written);
    }
}
