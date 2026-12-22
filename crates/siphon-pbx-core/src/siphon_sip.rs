//! siphon-sip's configuration, as siphon-pbx writes it.
//!
//! An operator never edits siphon-sip's YAML: siphon-pbx renders it. This is the pure part, a typed
//! rendering of exactly the settings siphon-pbx controls, under the keys siphon-sip 1.9.0 reads.
//! Everything else is left to siphon-sip's defaults, with one floor above 1.9.0:
//! `listen.tls[].proxy_protocol` is read from **1.10.0** on, and an older siphon-sip parses the same
//! listener with the option silently off — which drops every connection the TLS proxy opens, because
//! each one now begins with a PROXY header.
//!
//! On siphon-sip 1.10.0 calls reach siphon-pbx with no script: `control.inbound` hands every INVITE to
//! the control application. REGISTER still needs a script, so a minimal one challenges each REGISTER
//! against the database credential backend (the `sip_credentials` view) with the request's own SIP
//! domain as the realm, and stores the binding; it registers no `on_invite`, so INVITEs fall through
//! to `control.inbound`. Phones authenticate against the same HA1 view siphon-pbx fills.
//!
//! siphon-sip expands `${NAME}` anywhere in its configuration from its environment, with no way to
//! escape it, so a value containing that sequence is refused here rather than silently changed there.

use serde::Serialize;
use std::collections::BTreeMap;

use crate::voice_bot_media::BotMedia;

mod app_clients;
pub use app_clients::ArnaconListener;

/// The SQL the database credential backend runs: the `sip_credentials` view, by username and realm.
/// `$1` is the digest username (the extension number, or a device credential's `<number>-<suffix>`), `$2`
/// the realm (the organisation's SIP domain).
///
/// Besides the two hashes it selects `identity` (the extension number the credential belongs to, which
/// [`CREDENTIAL_IDENTITY_COLUMN`] makes siphon-sip's `request.auth_user`, so `enforce_auth_aor_match` compares
/// the address of record to the number whichever device registered) and `expires_at`
/// ([`CREDENTIAL_EXPIRES_COLUMN`]: siphon-sip refuses the credential at and after it).
///
/// The view is named with its schema, not found through a search path: siphon-sip connects as its own
/// login role, whose search path is whatever the server gives it, and a role setting on it is something
/// a managed Postgres may not allow. The role has `USAGE` on the schema and `SELECT` on the view, which
/// migration 0100 grants.
pub const CREDENTIAL_QUERY: &str = "SELECT ha1_md5, ha1_sha256, identity, expires_at FROM siphon_pbx.sip_credentials WHERE username = $1 AND realm = $2";

/// The column of [`CREDENTIAL_QUERY`] siphon-sip reads as the identity a verified credential belongs to
/// (`auth.database.identity_column`, siphon-sip 1.25.0).
pub const CREDENTIAL_IDENTITY_COLUMN: &str = "identity";

/// The `timestamptz` column of [`CREDENTIAL_QUERY`] siphon-sip refuses a credential from
/// (`auth.database.expires_column`, siphon-sip 1.25.0). NULL never expires.
pub const CREDENTIAL_EXPIRES_COLUMN: &str = "expires_at";

/// The digest algorithms a 401 can offer, one `WWW-Authenticate` each: exactly the ones
/// [`CREDENTIAL_QUERY`] returns a hash for, and also what a deployment that says nothing offers, in this
/// order.
///
/// siphon-sip's own default adds `SHA-512-256`, which the view holds no hash for, so a phone that took
/// the strongest challenge it was offered would be refused with the right password. And a client that
/// does not implement that algorithm may give up on the whole 401 instead of skipping the one header:
/// it then sits unregistered until its own retry timer fires, most of a minute later, and a call placed
/// to it in between finds nobody. Weakest first, so a client that only reads the first challenge finds
/// one it can answer.
///
/// Offering both is valid (RFC 8760), but some softphones give up on a 401 that carries more than one
/// challenge, so [`DIGEST_ALGORITHMS_VARIABLE`] narrows it.
pub const DIGEST_ALGORITHMS: [&str; 2] = ["MD5", "SHA-256"];

/// The deployment setting that narrows or reorders [`DIGEST_ALGORITHMS`]: a comma-separated list, most
/// preferred first, which is the order siphon-sip reads `auth.algorithms` in.
pub const DIGEST_ALGORITHMS_VARIABLE: &str = "SIPHON_PBX_SIP_DIGEST_ALGORITHMS";

/// The algorithms `value` (the variable's content, `None` when unset) names, in the order it names them,
/// each in its canonical spelling; [`DIGEST_ALGORITHMS`] when it is unset.
///
/// Names match without regard to case and may have whitespace around them. A name the view holds no hash
/// for, a repeated one, or an empty list is refused rather than corrected: a list quietly different from
/// the one the operator wrote is a challenge no phone can answer, or the one they were trying to remove.
pub fn parse_digest_algorithms(value: Option<&str>) -> Result<Vec<&'static str>, RenderError> {
    let Some(value) = value else {
        return Ok(DIGEST_ALGORITHMS.to_vec());
    };
    let refuse = |reason: String| RenderError::DigestAlgorithms { reason };
    let mut chosen: Vec<&'static str> = Vec::new();
    for name in value.split(',').map(str::trim) {
        if name.is_empty() {
            return Err(refuse(format!(
                "{value:?} has an empty entry; write a comma-separated list such as \"MD5,SHA-256\""
            )));
        }
        let Some(canonical) = DIGEST_ALGORITHMS
            .iter()
            .find(|supported| supported.eq_ignore_ascii_case(name))
        else {
            return Err(refuse(format!(
                "{name:?} is not an algorithm the credential view holds a hash for; use {}",
                DIGEST_ALGORITHMS.join(" or ")
            )));
        };
        if chosen.contains(canonical) {
            return Err(refuse(format!("{canonical} is listed twice")));
        }
        chosen.push(canonical);
    }
    Ok(chosen)
}

/// The media profile the control application answers a plain prompt leg with — an announcement, an IVR
/// menu or a voicemail greeting. `answer_anchored(profile = ANCHOR_PROFILE, ws_uri = None)` anchors the
/// single leg's audio at siphon-rtp so the app can play prompts, collect DTMF and record; it is the
/// plain (no WebSocket, no AI DSP) counterpart of the built-in `voice_ai` bridge. Without this rendered
/// entry the app would fall back to `voice_ai`, whose bridge and DSP flags do not belong on a prompt leg.
///
/// For a caller that **is** one of the organisation's own phones, see [`PHONE_ANCHOR_PROFILE`]: this one
/// keeps the gate a signalled address earns, which is right for a carrier and wrong for a phone behind
/// NAT.
pub const ANCHOR_PROFILE: &str = "ivr_anchor";

/// The same anchor as [`ANCHOR_PROFILE`], for a prompt leg whose caller is one of the organisation's own
/// phones: an internal call that reached a mailbox, an IVR menu dialled from a desk phone.
///
/// It exists for the reason [`PHONE_TO_TRUNK_PROFILE`] does, one leg further in. A phone behind NAT puts
/// its LAN address in `c=` and then sends its media from its NAT's public binding, so a gate built on the
/// signalled address matches nothing it will ever send: the greeting goes to an address nobody is at, the
/// caller's audio is refused, and the recording is a WAV header with no samples in it. Every counter, the
/// SDP and the SIP ladder read healthy throughout, which is the whole difficulty of the fault.
///
/// **Why a carrier is left on [`ANCHOR_PROFILE`]:** a carrier delivering or diverting a call signals an
/// address its media really leaves, so gating it on the address its signalling came from would be a guess
/// where the signalled address is a fact. The gate is narrowed for the party that needs it, never widened
/// for everybody.
///
/// The one field is on the **`answer`** half here, not the `offer` half a dial uses — an anchored answer
/// has one party and siphon-sip reads that half for it. The private items in this module carry the whole
/// mapping and why it differs: see the `MediaProfile` type and the `PHONE_RECEIVED_FROM` constant.
pub const PHONE_ANCHOR_PROFILE: &str = "phone_anchor";

/// The profile a call out is dialled with when the caller is **not** one of the organisation's own
/// phones — a carrier delivering a call that a flow forwards on. A trunk takes plain RTP, while a desk
/// phone may insist on SRTP, so the call is anchored at siphon-rtp and the two are bridged: without it
/// the phone's own SDP goes to the carrier untouched, crypto lines, private `c=` address and all.
///
/// Both parties here signal an address their media really comes from, so both keep the strict gate. A
/// call out placed by one of our own phones does not: see [`PHONE_TO_TRUNK_PROFILE`].
pub const TRUNK_PROFILE: &str = "trunk";

/// The profile a call out placed by one of the organisation's own phones is dialled with: the caller is
/// a phone behind NAT, the dialled party a carrier.
///
/// It exists because a dial's profile describes **both** legs of the call, and those two legs are not
/// alike here. [`TRUNK_PROFILE`] describes the carrier correctly and the caller not at all: a phone
/// signals its LAN address in `c=` and then sends its media from its NAT's public binding, so the strict
/// gate refuses every packet it sends. That is not a quality problem, it is the whole of the caller's
/// audio — the called party hears silence for the entire call while every other counter reads healthy,
/// which is what made it take a week to find.
///
/// The fix is one field, on the half of the profile that faces the caller: its `received_from` gates and
/// aims the caller's leg at the address siphon-sip saw its signalling arrive from. The `answer` half stays
/// as [`TRUNK_PROFILE`]'s, so the carrier keeps the gate its signalled address earns. Neither leg is
/// widened to `symmetric`: that flag is read from the `answer` half only and applies to both directions at
/// once, so it cannot open the caller's gate without opening the carrier's too. The private items in this
/// module carry the detail — see the `MediaProfile` type and the `PHONE_RECEIVED_FROM` constant.
pub const PHONE_TO_TRUNK_PROFILE: &str = "phone_to_trunk";

/// The profile a leg toward one of the organisation's own phones is dialled with. Anchored for the
/// same reason, and left on SRTP because that is what a phone that asked for it expects back.
pub const PHONE_PROFILE: &str = "phone";

/// [`TRUNK_PROFILE`] for a carrier that takes SDES-SRTP rather than plain RTP.
///
/// **Which of the two a call out uses is the trunk's own setting**, resolved from
/// `trunks::TrunkMedia` and its signalling transport — not from who is calling. Before this pair existed
/// there was one carrier transport for everybody and the profile was picked by caller origin alone, so a
/// carrier's media treatment was a side effect of whether the caller happened to be behind NAT. The two
/// questions are now on their own axes: the caller's half of the profile still follows the caller, and
/// this is the half that follows the carrier.
pub const TRUNK_SRTP_PROFILE: &str = "trunk_srtp";

/// [`PHONE_TO_TRUNK_PROFILE`] for a carrier that takes SDES-SRTP rather than plain RTP: the caller is one
/// of the organisation's own phones behind NAT, the carrier wants SRTP.
pub const PHONE_TO_TRUNK_SRTP_PROFILE: &str = "phone_to_trunk_srtp";

/// The profile a call is answered with when a voice block hands the caller to a bot:
/// `answer_anchored(profile = VOICE_BOT_PROFILE, ws_uri = <the bot>)`.
///
/// Not [`ANCHOR_PROFILE`] and not siphon-sip's built-in `voice_ai`, for reasons that each decide whether
/// a bot works at all rather than how well:
///
///   * **`received_from`.** A desk phone behind NAT signals its LAN address in `c=` and then sends from
///     its NAT's public binding. The default gate is an exact match on the signalled address, so every
///     packet the phone sends is refused: the bot hears silence on a call whose signalling is clean end
///     to end, and nothing anywhere reports an error. `voice_ai` does not set it, and `ivr_anchor` does
///     not either.
///   * **A neural detector, and echo cancellation beside it.** With barge-in on, the bot's own voice
///     coming back up the caller's handset reads as the caller interrupting, and cuts the bot off
///     mid-sentence. Echo of speech is speech to any detector, so the canceller and the classifier are
///     one feature rather than two: neither is useful here without the other.
///   * **A 16 kHz wire on an 8 kHz leg.** The engine resamples at the RTP boundary, frame by frame, with
///     nothing held back; a bot's own resampler works in bursts. Same audio, steadier timing, and one
///     less stage between the caller and the model. 16 kHz and not more: the canceller and the noise
///     suppressor exist at 8 and 16 kHz only, and a rate outside that pair would silently leave the
///     uplink uncancelled with barge-in then holding nothing back.
///
/// `transport_protocol` is deliberately left unset, as [`ANCHOR_PROFILE`] leaves it: the leg mirrors
/// what the caller offered, so an SRTP phone keeps SRTP. A takeover terminates it at the engine, which
/// mints its own keying and decrypts the caller's ingress before it becomes the audio the bot hears — so
/// nothing reaches the bot encrypted and nothing leaves in the clear toward a peer that asked for SRTP.
///
/// This one takes **no** caller source hint, for a caller that is not one of the organisation's own
/// phones. For one that is, see [`PHONE_VOICE_BOT_PROFILE`]: the split is the same one
/// [`ANCHOR_PROFILE`] and [`PHONE_ANCHOR_PROFILE`] make, and made for the same reason.
///
/// **The gate on a bot leg is the profile's, which is not true of an anchored prompt leg.** A takeover is
/// wired by `answer_local`'s takeover arm and gated by `bridge_source_filter`, so the `symmetric` these
/// profiles carry really does open the gate; the locally answered leg goes through a different path that
/// is gated `Exact` regardless. The hint therefore decides where the relay *aims* before the caller's
/// first packet latches it, and the gate decides what it *accepts* — two different questions, and only
/// one of them is a security boundary.
pub const VOICE_BOT_PROFILE: &str = "voice_bot";

/// The same bot leg as [`VOICE_BOT_PROFILE`], for a caller that **is** one of the organisation's own
/// phones.
///
/// A desk phone behind NAT signals its LAN address in `c=` and sends from its NAT's public binding, so the
/// hint is what aims the bot's own voice at somewhere the phone can receive it before the phone's first
/// packet latches the path. A carrier is deliberately left on the unhinted profile: it signals an address
/// its media really leaves, so hinting it would be a guess — the same judgement
/// [`PHONE_ANCHOR_PROFILE`] and [`PHONE_TO_TRUNK_PROFILE`] already make.
pub const PHONE_VOICE_BOT_PROFILE: &str = "phone_voice_bot";

/// [`VOICE_BOT_PROFILE`] for a bot set to `bot_turns` ([`BotMedia::BotTurns`]): a caller that is not one of
/// the organisation's own phones, handed to a bot that runs its own turn taking.
pub const VOICE_BOT_BOT_TURNS_PROFILE: &str = "voice_bot_bot_turns";

/// [`PHONE_VOICE_BOT_PROFILE`] for a bot set to `bot_turns`.
pub const PHONE_VOICE_BOT_BOT_TURNS_PROFILE: &str = "phone_voice_bot_bot_turns";

/// [`VOICE_BOT_PROFILE`] for a bot set to `raw` ([`BotMedia::Raw`]).
pub const VOICE_BOT_RAW_PROFILE: &str = "voice_bot_raw";

/// [`PHONE_VOICE_BOT_PROFILE`] for a bot set to `raw`.
pub const PHONE_VOICE_BOT_RAW_PROFILE: &str = "phone_voice_bot_raw";

/// The rendered profile a leg handed to a bot is answered (or attached) with: one per pair of the bot's own
/// media setting and whether the caller is one of the organisation's own phones.
///
/// **The one rule**, asked by the live adapter for both ways a bot is given a leg and by a call this PBX
/// places to a bot, and walked by the renderer so every name this can answer is a profile siphon-sip has:
/// siphon-sip refuses a `profile` it was not started with, so a name this answered that the renderer did not
/// write would fail every such call on the wire.
///
/// The `engine_turns` pair keeps the two names every bot had before the setting existed, so a bot nobody
/// touched is answered exactly as it was.
pub fn voice_bot_profile_name(media: BotMedia, registered_phone: bool) -> &'static str {
    match (media, registered_phone) {
        (BotMedia::EngineTurns, false) => VOICE_BOT_PROFILE,
        (BotMedia::EngineTurns, true) => PHONE_VOICE_BOT_PROFILE,
        (BotMedia::BotTurns, false) => VOICE_BOT_BOT_TURNS_PROFILE,
        (BotMedia::BotTurns, true) => PHONE_VOICE_BOT_BOT_TURNS_PROFILE,
        (BotMedia::Raw, false) => VOICE_BOT_RAW_PROFILE,
        (BotMedia::Raw, true) => PHONE_VOICE_BOT_RAW_PROFILE,
    }
}

/// The profile a ring toward a Microsoft Teams user is dialled with when the caller is **not** one of the
/// organisation's own phones, and a call from a Teams user out through a trunk that takes SDES-SRTP: used
/// by the Teams ring and dial in the calls change, rendered only when the deployment is a Teams SBC
/// ([`Telephony::teams`]).
///
/// Teams is offered SDES-SRTP (`RTP/SAVP`), which Direct Routing requires, with no ICE and no DTLS: media
/// bypass is not used, so Microsoft's media processors terminate the media and take plain SDES. The caller
/// is answered in **whatever transport it offered** rather than in a fixed one, which is the difference from
/// [`TRUNK_SRTP_PROFILE`]: a call out answers its caller plain RTP, and a ring toward an extension has never
/// downgraded a phone that asked for SRTP, so a ring that happens to reach Teams must not either.
///
/// Teams' half takes no source hint: Microsoft's media processors send from the address their SDP names,
/// and their SIP arrives from different hosts (the proxies), so the address the signalling came from would
/// be a wrong guess where the SDP is a fact. The same judgement a carrier gets.
pub const TEAMS_PROFILE: &str = "teams";

/// [`TEAMS_PROFILE`] for a caller that is one of the organisation's own phones, behind NAT: the caller's
/// half carries the source hint, as [`PHONE_TO_TRUNK_PROFILE`]'s does and for the same reason. Used by the
/// Teams ring and dial in the calls change, rendered only when the deployment is a Teams SBC.
pub const PHONE_TO_TEAMS_PROFILE: &str = "phone_to_teams";

/// The profile a call **from** a Teams user out through a plain-RTP trunk is dialled with: the carrier is
/// offered `RTP/AVP` exactly as [`TRUNK_PROFILE`] offers it, and Teams is answered in the transport it
/// offered, which is SDES-SRTP. Used by the Teams dial out in the calls change, rendered only when the
/// deployment is a Teams SBC.
///
/// It exists because [`TRUNK_PROFILE`] answers its caller plain RTP, which Teams refuses. Neither half takes
/// a source hint: both parties signal an address their media really leaves.
///
/// There is no SRTP twin, deliberately: a call from Teams out through a trunk that takes SDES-SRTP is
/// [`TEAMS_PROFILE`] field for field (SRTP offered, the caller answered in its own transport, no hint on
/// either half), and a second name for the same profile would be two things to keep in step.
pub const TEAMS_TO_TRUNK_PROFILE: &str = "teams_to_trunk";

/// The single leg a call placed through the API rings a Teams-bound extension on: [`ANCHOR_PROFILE`] with
/// SDES-SRTP on both halves. The leg is an `originate` with `offer: "early"`, because Direct Routing refuses an
/// INVITE without SDP, and siphon-sip has the engine make that offer from the `answer` half, as it makes an
/// offerless originate's answer (siphon-sip 1.24.0); a bridge that later joins the leg re-offers it from the
/// `offer` half. Rendered only when the deployment is a Teams SBC.
pub const TEAMS_ANCHOR_PROFILE: &str = "teams_anchor";

/// [`VOICE_BOT_PROFILE`] for a voice bot's warm-transfer consult to a Teams user, the engine's early offer
/// made SDES-SRTP. See [`teams_voice_bot_profile_name`].
pub const TEAMS_VOICE_BOT_PROFILE: &str = "teams_voice_bot";
/// [`VOICE_BOT_BOT_TURNS_PROFILE`] toward a Teams user.
pub const TEAMS_VOICE_BOT_BOT_TURNS_PROFILE: &str = "teams_voice_bot_bot_turns";
/// [`VOICE_BOT_RAW_PROFILE`] toward a Teams user.
pub const TEAMS_VOICE_BOT_RAW_PROFILE: &str = "teams_voice_bot_raw";

/// The rendered profile a voice bot's consult to a Teams user is placed with, one per media setting of the
/// bot: the bot profile a consult to anyone else takes, with both halves SDES-SRTP, because the consult is an
/// `originate` with an early offer made by the engine from the `answer` half, and joining the caller re-offers
/// it from the `offer` half. Rendered by the same Teams-only
/// arm of the renderer that writes [`TEAMS_PROFILE`], so a name this answers is a profile siphon-sip has on
/// every deployment that can reach Teams at all.
pub fn teams_voice_bot_profile_name(media: BotMedia) -> &'static str {
    match media {
        BotMedia::EngineTurns => TEAMS_VOICE_BOT_PROFILE,
        BotMedia::BotTurns => TEAMS_VOICE_BOT_BOT_TURNS_PROFILE,
        BotMedia::Raw => TEAMS_VOICE_BOT_RAW_PROFILE,
    }
}

/// The anchored prompt leg of a caller that is a **browser** (a WebRTC client registered over WebSocket):
/// [`ANCHOR_PROFILE`] with the caller's half answered as a browser takes it, ICE-lite and DTLS-SRTP over
/// `UDP/TLS/RTP/SAVPF` with RTP/RTCP multiplexed, and Opus.
///
/// **A browser leg is a property of the leg, not of the call.** Every profile named `browser_*` or
/// `*_to_browser` faces a browser on exactly one half and keeps the other half as its plain counterpart,
/// so a call between a browser and a desk phone is WebRTC on the one side and ordinary RTP (or SDES-SRTP,
/// for a phone) on the other, with the media engine terminating DTLS and transcoding in between. Which
/// half faces the browser follows the verb: the `answer` half for an anchored answer, the `answer` half of
/// a dial for the caller and its `offer` half for the dialled party (see the private `MediaProfile`).
///
/// The caller's half carries no source hint: ICE connectivity checks (RFC 8445) are what establish the
/// address a browser's media really leaves, which is stronger than a guess from its signalling address.
pub const BROWSER_ANCHOR_PROFILE: &str = "browser_anchor";
/// A call placed by a browser, ringing one of the organisation's own phones: the browser answered as
/// [`BROWSER_ANCHOR_PROFILE`] does, the phone offered what [`PHONE_PROFILE`] offers it (SDES-SRTP and the
/// phone's own source gate) and G.722 or G.711 only, so the engine transcodes the Opus.
pub const BROWSER_TO_PHONE_PROFILE: &str = "browser_to_phone";
/// A call placed by a browser out through a carrier that takes plain RTP. See [`TRUNK_PROFILE`].
pub const BROWSER_TO_TRUNK_PROFILE: &str = "browser_to_trunk";
/// A call placed by a browser out through a carrier that takes SDES-SRTP. See [`TRUNK_SRTP_PROFILE`].
pub const BROWSER_TO_TRUNK_SRTP_PROFILE: &str = "browser_to_trunk_srtp";
/// A call placed by a browser to a Microsoft Teams user, rendered only when the deployment is a Teams SBC.
/// See [`TEAMS_PROFILE`].
pub const BROWSER_TO_TEAMS_PROFILE: &str = "browser_to_teams";
/// A call between two browsers: WebRTC on both legs, Opus on both, the engine keeping the two DTLS-SRTP
/// associations apart.
pub const BROWSER_TO_BROWSER_PROFILE: &str = "browser_to_browser";
/// A ring toward an extension whose only registered contacts are browsers, from a caller that is not one
/// of the organisation's own phones (a carrier, a Teams user). The browser is offered what
/// [`BROWSER_ANCHOR_PROFILE`] answers, Opus included whatever codec the caller offered, and the caller is
/// answered in the transport it offered.
pub const TO_BROWSER_PROFILE: &str = "to_browser";
/// [`TO_BROWSER_PROFILE`] for a caller that is one of the organisation's own phones, which takes the source
/// hint on its own leg as [`PHONE_TO_TRUNK_PROFILE`] does.
pub const PHONE_TO_BROWSER_PROFILE: &str = "phone_to_browser";
/// [`VOICE_BOT_PROFILE`] for a browser caller. See [`browser_voice_bot_profile_name`].
pub const BROWSER_VOICE_BOT_PROFILE: &str = "browser_voice_bot";
/// [`VOICE_BOT_BOT_TURNS_PROFILE`] for a browser caller.
pub const BROWSER_VOICE_BOT_BOT_TURNS_PROFILE: &str = "browser_voice_bot_bot_turns";
/// [`VOICE_BOT_RAW_PROFILE`] for a browser caller.
pub const BROWSER_VOICE_BOT_RAW_PROFILE: &str = "browser_voice_bot_raw";

/// The rendered profile a browser caller's leg is handed to a bot with, one per media setting of the bot.
/// The browser twin of [`voice_bot_profile_name`], and rendered by the same loop, so a name this answers is
/// always a profile siphon-sip was started with.
pub fn browser_voice_bot_profile_name(media: BotMedia) -> &'static str {
    match media {
        BotMedia::EngineTurns => BROWSER_VOICE_BOT_PROFILE,
        BotMedia::BotTurns => BROWSER_VOICE_BOT_BOT_TURNS_PROFILE,
        BotMedia::Raw => BROWSER_VOICE_BOT_RAW_PROFILE,
    }
}

/// The single leg of a call **this PBX places to a browser**: a call placed through the API to an extension
/// registered only from browsers, anchored at the engine ([`PHONE_ANCHOR_PROFILE`]'s twin for a callee that
/// is a browser).
///
/// Every `browser_*` profile above faces a browser that is the **caller**. A leg this node originates is the
/// other way round: the engine makes the INVITE's offer itself (`offer: "early"`, from the `answer` half,
/// siphon-sip 1.25.3 `make_engine_offer`) and the browser answers it, so the browser must be offered what it
/// takes (ICE, DTLS-SRTP over `UDP/TLS/RTP/SAVPF`, RTCP multiplexed, Opus) and the desk-phone anchor offers
/// none of it. **Both halves face the browser**, because a bridge that later joins the leg to another party
/// re-offers it from the `offer` half; that half also adds Opus to what it offers, as a ring to a browser
/// does, since the party it is joined to has no Opus in its own codecs. No source hint on either: ICE is what
/// verifies a browser's address.
pub const BROWSER_CALLEE_ANCHOR_PROFILE: &str = "browser_callee_anchor";
/// [`VOICE_BOT_PROFILE`] for a voice bot's warm-transfer consult to a browser. See
/// [`browser_callee_voice_bot_profile_name`].
pub const BROWSER_CALLEE_VOICE_BOT_PROFILE: &str = "browser_callee_voice_bot";
/// [`VOICE_BOT_BOT_TURNS_PROFILE`] toward a browser callee.
pub const BROWSER_CALLEE_VOICE_BOT_BOT_TURNS_PROFILE: &str = "browser_callee_voice_bot_bot_turns";
/// [`VOICE_BOT_RAW_PROFILE`] toward a browser callee.
pub const BROWSER_CALLEE_VOICE_BOT_RAW_PROFILE: &str = "browser_callee_voice_bot_raw";

/// The rendered profile a voice bot's consult to a browser is placed with, one per media setting of the bot:
/// the bot profile a consult to anyone else takes, with both halves faced at the browser
/// ([`BROWSER_CALLEE_ANCHOR_PROFILE`]). Rendered by the same walk as the others, so a name this answers is
/// always a profile siphon-sip was started with.
pub fn browser_callee_voice_bot_profile_name(media: BotMedia) -> &'static str {
    match media {
        BotMedia::EngineTurns => BROWSER_CALLEE_VOICE_BOT_PROFILE,
        BotMedia::BotTurns => BROWSER_CALLEE_VOICE_BOT_BOT_TURNS_PROFILE,
        BotMedia::Raw => BROWSER_CALLEE_VOICE_BOT_RAW_PROFILE,
    }
}

/// The anchored answer of a caller that came through WhatsApp Business Calling, rendered only when the
/// deployment takes WhatsApp calls ([`Telephony::whatsapp`]).
///
/// Meta's half is SDES-SRTP (`RTP/SAVP`) with Opus and telephone-event and nothing else, no ICE and no DTLS,
/// which is the keying WhatsApp calling is set to (SDES) on Meta's side. No source hint: Meta's media
/// servers send from the address their SDP names, and their SIP arrives from other hosts, so the signalling
/// address would be a wrong guess where the SDP is a fact. The same judgement a carrier gets.
///
/// **Opus on the Meta half is a property of the leg**, as it is for a browser: toward anything that is not
/// Opus (a desk phone's G.722 or G.711, a carrier's) the engine transcodes, and the profiles below that
/// face such a party say so.
pub const WHATSAPP_PROFILE: &str = "whatsapp";
/// A call from WhatsApp ringing one of the organisation's own phones: Meta answered as [`WHATSAPP_PROFILE`]
/// does, the phone offered exactly what [`PHONE_PROFILE`] offers it (SDES-SRTP and the phone's own source
/// gate) and G.722 or G.711 only, so the engine transcodes the Opus.
pub const WHATSAPP_TO_PHONE_PROFILE: &str = "whatsapp_to_phone";
/// A call from WhatsApp ringing a browser: Opus and WebRTC toward the browser, SDES-SRTP toward Meta.
pub const WHATSAPP_TO_BROWSER_PROFILE: &str = "whatsapp_to_browser";
/// A call from WhatsApp on a leg that faces plain RTP and signals the address its media really leaves: the
/// hop to a phone registered on another node, whose engine faces the phone. See [`TRUNK_PROFILE`].
///
/// **Never a carrier**: a call from WhatsApp is not bridged to an outside line (`outbound_leg` refuses it),
/// so there is no WhatsApp profile for a carrier, plain or SRTP.
pub const WHATSAPP_TO_TRUNK_PROFILE: &str = "whatsapp_to_trunk";

/// The profiles of a leg that **faces another siphon-pbx node's engine**, which is a leg whose peer is
/// known: a node of the cluster that signals the address its media really leaves, with no NAT between the
/// two engines. siphon-rtp 1.7.0's `asymmetric` flag (rtpengine's) is what such a leg takes: it never learns
/// a source from media, sends to the signalled address only, and a re-offer moves that address at once.
/// Without it the hop leg latched onto the endpoint it first heard from and refused the audio of the one a
/// re-offer replaced it with ("latch refused", siphon-sip #1026).
///
/// **Two families, one per side of the hop**, because the same profile cannot flag both and a flag is
/// per leg (the private `MediaProfile` has the mapping of halves to legs):
///
/// - `*_to_node`: the call is dialled **to** another node (a phone held there, or the trunk it owns). The
///   dialled leg is the hop, so the flag is on the `answer` half. One per profile [`TO_NODE_TWINS`] names.
/// - `*_from_node`: another node's call is **received** and dialled on from here. The caller's leg is the
///   hop, so the flag is on the `offer` half, with `symmetric` and the source hint taken off that half
///   (they are for a phone behind NAT, and the two flags contradict). One per profile
///   [`FROM_NODE_TWINS`] names.
///
/// Every twin is its original with those edits and nothing else, so the media a call gets is unchanged.
/// **Rendered only for a node of a cluster** ([`Telephony::cluster_hop_profiles`], which follows the node
/// having a cluster address): a single node renders the profiles it always had, so an upgrade changes
/// nothing in its file and does not restart siphon-sip, which would drop the registrations it holds. A
/// node joining a cluster gets a cluster address, and so a re-rendered file, in the same step.
/// **Never XDP on these legs**: the kernel program has no deny-all source kind for a leg with no address
/// yet, so XDP stays off (it is not enabled).
pub const TRUNK_TO_NODE_PROFILE: &str = "trunk_to_node";
/// [`PHONE_TO_TRUNK_PROFILE`] dialled to another node. See [`TRUNK_TO_NODE_PROFILE`].
pub const PHONE_TO_TRUNK_TO_NODE_PROFILE: &str = "phone_to_trunk_to_node";
/// [`BROWSER_TO_TRUNK_PROFILE`] dialled to another node. See [`TRUNK_TO_NODE_PROFILE`].
pub const BROWSER_TO_TRUNK_TO_NODE_PROFILE: &str = "browser_to_trunk_to_node";
/// [`WHATSAPP_TO_TRUNK_PROFILE`] dialled to another node. Rendered only with WhatsApp.
pub const WHATSAPP_TO_TRUNK_TO_NODE_PROFILE: &str = "whatsapp_to_trunk_to_node";
/// [`TEAMS_TO_TRUNK_PROFILE`] dialled to another node. Rendered only with Teams.
pub const TEAMS_TO_TRUNK_TO_NODE_PROFILE: &str = "teams_to_trunk_to_node";
/// [`PHONE_PROFILE`] for a call another node placed, ringing a phone registered here.
pub const PHONE_FROM_NODE_PROFILE: &str = "phone_from_node";
/// [`TO_BROWSER_PROFILE`] for a call another node placed, ringing a browser registered here.
pub const TO_BROWSER_FROM_NODE_PROFILE: &str = "to_browser_from_node";
/// [`TRUNK_PROFILE`] for a call another node placed out through a trunk this node owns.
pub const TRUNK_FROM_NODE_PROFILE: &str = "trunk_from_node";
/// [`TRUNK_SRTP_PROFILE`] for a call another node placed out through a trunk this node owns.
pub const TRUNK_SRTP_FROM_NODE_PROFILE: &str = "trunk_srtp_from_node";

/// Each profile a call is dialled to another node with, and the twin that flags the hop leg. The renderer
/// builds the twins from this table and the control plane's choice of profile is checked against it.
pub const TO_NODE_TWINS: [(&str, &str); 5] = [
    (TRUNK_PROFILE, TRUNK_TO_NODE_PROFILE),
    (PHONE_TO_TRUNK_PROFILE, PHONE_TO_TRUNK_TO_NODE_PROFILE),
    (BROWSER_TO_TRUNK_PROFILE, BROWSER_TO_TRUNK_TO_NODE_PROFILE),
    (WHATSAPP_TO_TRUNK_PROFILE, WHATSAPP_TO_TRUNK_TO_NODE_PROFILE),
    (TEAMS_TO_TRUNK_PROFILE, TEAMS_TO_TRUNK_TO_NODE_PROFILE),
];

/// Each profile another node's call is dialled on with from here, and the twin that flags the hop leg.
pub const FROM_NODE_TWINS: [(&str, &str); 4] = [
    (PHONE_PROFILE, PHONE_FROM_NODE_PROFILE),
    (TO_BROWSER_PROFILE, TO_BROWSER_FROM_NODE_PROFILE),
    (TRUNK_PROFILE, TRUNK_FROM_NODE_PROFILE),
    (TRUNK_SRTP_PROFILE, TRUNK_SRTP_FROM_NODE_PROFILE),
];

/// siphon-rtp 1.7.0's flag for a leg that never learns a source from media.
const HOP_GATE: &str = "asymmetric";
/// A call from WhatsApp to a Microsoft Teams user, rendered only when the deployment is both a Teams SBC and
/// takes WhatsApp calls. See [`TEAMS_PROFILE`].
pub const WHATSAPP_TO_TEAMS_PROFILE: &str = "whatsapp_to_teams";
/// A call one of the organisation's own phones places to a WhatsApp user: Meta is offered SDES-SRTP with Opus
/// and telephone-event (the engine transcoding the phone's G.711 or G.722 into Opus), the phone is answered
/// plain RTP with its source hint, as it is toward a carrier. Rendered only when the deployment takes
/// WhatsApp calls.
pub const PHONE_TO_WHATSAPP_PROFILE: &str = "phone_to_whatsapp";
/// A call a browser places to a WhatsApp user: Meta is offered as [`PHONE_TO_WHATSAPP_PROFILE`] offers it,
/// the browser keeps its DTLS-SRTP and Opus. The engine relays between the two keyings with no transcoding.
pub const BROWSER_TO_WHATSAPP_PROFILE: &str = "browser_to_whatsapp";
/// [`VOICE_BOT_PROFILE`] for a WhatsApp caller. See [`whatsapp_voice_bot_profile_name`].
pub const WHATSAPP_VOICE_BOT_PROFILE: &str = "whatsapp_voice_bot";
/// [`VOICE_BOT_BOT_TURNS_PROFILE`] for a WhatsApp caller.
pub const WHATSAPP_VOICE_BOT_BOT_TURNS_PROFILE: &str = "whatsapp_voice_bot_bot_turns";
/// [`VOICE_BOT_RAW_PROFILE`] for a WhatsApp caller.
pub const WHATSAPP_VOICE_BOT_RAW_PROFILE: &str = "whatsapp_voice_bot_raw";

/// The rendered profile a WhatsApp caller's leg is handed to a bot with, one per media setting of the bot.
/// The WhatsApp twin of [`browser_voice_bot_profile_name`], rendered by the same walk, so a name this
/// answers is always a profile siphon-sip was started with.
pub fn whatsapp_voice_bot_profile_name(media: BotMedia) -> &'static str {
    match media {
        BotMedia::EngineTurns => WHATSAPP_VOICE_BOT_PROFILE,
        BotMedia::BotTurns => WHATSAPP_VOICE_BOT_BOT_TURNS_PROFILE,
        BotMedia::Raw => WHATSAPP_VOICE_BOT_RAW_PROFILE,
    }
}

/// Where siphon-sip finds the Teams SBC certificate inside the directory the operator names
/// (`config::TeamsConfig::certificate_dir`): the names certbot writes into a `live/<name>` directory.
pub const TEAMS_CERTIFICATE_FILE: &str = "fullchain.pem";
/// The private key beside [`TEAMS_CERTIFICATE_FILE`].
pub const TEAMS_PRIVATE_KEY_FILE: &str = "privkey.pem";

/// The deployment as a Microsoft Teams Direct Routing SBC, as siphon-sip has to be told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsSbc {
    /// Where the Teams listener binds, an address and a port: published directly, not through the TLS
    /// proxy, whose certificates are the wrong ones and whose PROXY hop would put the proxy's address where
    /// Microsoft's has to be.
    pub listen: String,
    /// The SBC's base FQDN, the carrier trunk: what every Via, Record-Route and Contact on this listener
    /// names, and the name the certificate covers with every subdomain of it.
    pub fqdn: String,
    /// The port Microsoft reaches the listener on, advertised with the FQDN. The same as the one `listen`
    /// binds in the compose stack, written out so a published port that differs can still be advertised.
    pub port: u16,
    /// The SBC certificate chain and its key, as file paths siphon-sip reads.
    pub certificate: String,
    pub private_key: String,
    /// The networks Microsoft's SIP proxies send from, as CIDRs: exempt from the abuse controls.
    pub signalling_networks: Vec<String>,
    /// The authorities Microsoft's proxies' certificates chain to, as a file path siphon-sip reads, when the
    /// deployment verifies them: rendered as `tls.server_ca`, which replaces siphon-sip's bundled roots for
    /// every connection it verifies. Only the Teams legs and probes are verified (they say so themselves,
    /// per target and per gateway destination), so nothing else is checked against it. See
    /// [`crate::config::TeamsConfig::server_ca`] for why the bundled roots will not do.
    pub server_ca: Option<String>,
}

/// The gateway group Meta's SIP host is rendered as, statically: siphon-sip's http gateway rows cannot carry
/// `session_modification`, and the http reconcile never touches a static group. A trunk's group is its id, a
/// UUID, and [`TEAMS_GATEWAY_GROUP`](crate::config::TEAMS_GATEWAY_GROUP) is `teams`, so this name cannot
/// collide with either.
pub const WHATSAPP_GATEWAY_GROUP: &str = crate::config::WHATSAPP_GATEWAY_GROUP;

/// The deployment as a WhatsApp Business Calling endpoint, as siphon-sip has to be told it. Meta connects to
/// the listener the phones' TLS goes through, so there is no listener or certificate here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsAppGateway {
    /// Meta's SIP host as `host:port`, reached over TLS: the group's one destination.
    pub proxy: String,
    /// The networks Meta's SIP edge sends from, as CIDRs: the group's `source_networks`, so a call from
    /// them is a call from WhatsApp, and exempt from the abuse controls.
    pub signalling_networks: Vec<String>,
}

/// What siphon-pbx sets in siphon-sip's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Telephony {
    /// The address siphon-sip advertises to phones and trunks. On a NAT'd host (AWS) this is the
    /// public address; media is advertised at the matching address by siphon-rtp.
    pub advertised_address: String,
    /// The domains siphon-sip treats as its own: every organisation's SIP domain, so it accepts their
    /// phones' REGISTERs, plus the advertised address.
    pub local_domains: Vec<String>,
    /// Where siphon-sip listens for SIP, over UDP and TCP.
    pub sip_listen: String,
    /// The minimal REGISTER script siphon-sip runs. It handles REGISTER only; INVITEs fall through to
    /// the control plane.
    pub script_path: String,
    /// The libpq URL siphon-sip's credential backend reads the `sip_credentials` view through, as a
    /// login role that is a member of `siphon_sip_auth` and can read nothing else.
    pub credentials_url: String,
    /// Where siphon-sip's control plane listens.
    pub control_listen: String,
    /// The control application siphon-pbx connects as.
    pub control_app: String,
    /// That application's bearer token.
    pub control_token: String,
    /// The media engine's control address.
    pub engine_address: String,
    /// The secret siphon-sip presents to the media engine.
    pub engine_secret: String,
    /// Where siphon-sip sends the SIP it captures over HEP: siphon-pbx's collector.
    pub hep_endpoint: String,
    /// Where siphon-sip serves Prometheus metrics.
    pub metrics_listen: String,
    /// Where siphon-sip serves its admin HTTP API, which is what the operator console's System view reads
    /// siphon-sip through. A listener of its own, separate from
    /// [`Telephony::metrics_listen`]: the private `Admin` type in this module carries the whole reasoning.
    ///
    /// Must be an address and a port siphon-sip can parse as a `SocketAddr`, or nothing is rendered — an
    /// unparseable value makes siphon-sip start no listener at all while reporting itself healthy, so it
    /// is refused here rather than there. Loopback, like [`Telephony::control_listen`]: siphon-pbx is its
    /// one client and they share a network namespace.
    pub admin_listen: String,
    /// The bearer token siphon-pbx presents on that API. It both protects the reads and **enables** the
    /// log tail, which siphon-sip refuses to serve without one. The private `AdminAuth` type in this module says why it is written in as a literal rather than as an environment variable.
    pub admin_token: String,
    /// Where siphon-sip takes the proxy's re-encrypted SIP/TLS. The proxy re-encrypts onto this
    /// listener rather than forwarding plain TCP because only an inbound TLS connection is registered
    /// for reuse, which is what lets siphon-sip ring a phone that registered through the proxy; an
    /// inbound plain-TCP connection is not, leaving no route back to it.
    ///
    /// On the compose network the proxy reaches it across the bridge, so it binds every interface, **on
    /// the same port a phone dials** — siphon-sip writes the port it bound into the Contact and
    /// Record-Route it hands the phone unless the listener's `advertise` names another (it takes a port
    /// since 1.15.0). Being in separate namespaces, the number is free on both sides. On the host's own
    /// namespace the proxy is the same machine and holds that port, so this binds loopback on a port of its
    /// own, the proxy's upstream is overridden to match, and the listener advertises the advertised address
    /// with the port the proxy serves, so a new connection to the Contact still reaches the proxy.
    pub tls_listen: String,
    /// Where siphon-sip serves SIP over WebSocket (RFC 7118) to a browser, for the TLS-terminating proxy
    /// to reach: the proxy takes the browser's `wss://` on 443 and sends the upgrade here in the clear,
    /// ahead of which it writes a PROXY header naming the browser. Plain `ws`, on a port of its own, because
    /// it is only ever a hop inside the stack and is never published: the compose network's bridge on one
    /// side, and loopback on the host's own namespace, where the proxy is the same machine. It takes the
    /// PROXY header from the same networks as [`Self::tls_listen`] and from no one else.
    ///
    /// siphon-sip closes an inbound WebSocket after 300 s in which the browser sent nothing, so a web
    /// phone will have to keep the connection alive (a keepalive, or a registration that refreshes inside
    /// that time) once there is one. Nothing here does that.
    pub ws_listen: String,
    /// The longest registration interval siphon-sip grants a phone, in seconds
    /// ([`DEFAULT_MAX_EXPIRES_SECS`] unless the deployment sets another). Below the 60 s floor every REGISTER
    /// would be refused with 423, so the render refuses it instead.
    pub registration_max_expires: u32,
    /// Where siphon-sip polls for the carriers a call may go out through, served by siphon-pbx's
    /// internal gateway route. `None` renders no `gateway` block, and no call can be placed out.
    pub gateway_url: Option<String>,
    /// Where siphon-sip polls for the trunks it registers to, served by siphon-pbx's internal
    /// registrant route. `None` renders no `registrant` block, and no trunk is registered to.
    ///
    /// An http source rather than a list in this file, because that list is read once at start: a
    /// trunk added, edited or deleted there needs the file re-rendered and siphon-sip restarted,
    /// which drops every phone's registration. Polled, the same change is followed in place.
    pub registrant_url: Option<String>,
    /// Where siphon-sip reads one trunk by its address-of-record, for the challenge to the de-REGISTER it
    /// sends after a restart that followed a kill (`registrant.http.lookup_url`, a template holding
    /// `{aor}`), served by the same internal route family. It names no node: the lookup answers for every
    /// trunk, listed on this node or not, enabled or not, because the trunk being cleared has usually
    /// moved. `None` renders none.
    ///
    /// Rendered only beside `registrar.redis`: without a persistent registrar siphon-sip records no
    /// binding to clear, so the lookup would be a route nothing calls.
    pub registrant_lookup_url: Option<String>,
    /// What siphon-sip presents on either poll: the shared registration token as a bearer. One header
    /// for both, because it is one token — two fields holding the same secret is one edit away from
    /// disagreeing.
    pub internal_auth_header: String,
    /// The networks the TLS proxy opens the re-encrypted SIP hop from, as CIDRs.
    ///
    /// They are rendered twice, for two different powers granted to the same front, and the rendered
    /// types say what each one is: `listen.tls[].proxy_protocol.from` (may speak for a phone) and
    /// `security.trusted_cidrs` (exempt from the abuse controls). siphon-sip refuses to let one stand in
    /// for the other — its `from` has no fallback to that list, deliberately — so they are written from
    /// one fact here rather than one inheriting the other.
    ///
    /// Must not be empty, and each entry must be a CIDR (`198.51.100.7/32`, not `198.51.100.7`), or
    /// nothing is rendered: a PROXY header lets its sender claim to be any address, so an empty or
    /// unparseable allowlist is the one failure that must not be silent.
    pub sip_tls_proxy_cidrs: Vec<String>,
    /// Every network a trunk is configured at, as CIDRs, from `trunks::peer_networks`.
    ///
    /// Exempt from the abuse controls, and from those alone: they join `security.trusted_cidrs` and
    /// **not** `listen.tls[].proxy_protocol.from`, because a carrier is a peer we chose to answer, not a
    /// front entitled to say which phone a request came from. That is the one place the two lists, which
    /// [`Telephony::sip_tls_proxy_cidrs`] writes together, deliberately differ.
    ///
    /// Empty is normal and not an error, unlike the proxy's list: it means no trunk is configured at an
    /// address yet, and the consequence is a carrier that can be banned rather than a listener that
    /// drops every connection. An entry that is not a usable CIDR is dropped rather than refused, since
    /// one malformed row must not stop siphon-sip from starting; the producer validates, so a dropped
    /// entry is a bug here and not an operator's typo.
    pub trunk_networks: Vec<String>,
    /// The APIBAN key, when the deployment has one. `None`, or blank, renders no `security.apiban` block
    /// and leaves the abuse controls exactly as they are without it.
    ///
    /// It is optional because it has to be: siphon-sip's `api_key` has no default, so a block written
    /// without a key is a file siphon-sip refuses to load, and most deployments have no key. An unset
    /// compose variable arrives here as an empty string, which is why blank means absent rather than
    /// rendering an empty key.
    ///
    /// **Read from the environment, not stored.** It is one key for the whole machine, an operator gets
    /// it from APIBAN themselves, and it is emphatically not an organisation's to set — a
    /// per-organisation setting reaching this single `security:` block is the hazard
    /// [`Telephony::trunk_networks`] already pays for once, and this one would let a tenant aim a
    /// box-wide blocklist. It lands in the rendered file in the clear, which is why that file is written
    /// to its owner alone on a volume only siphon-sip mounts, like the control token beside it.
    pub apiban_api_key: Option<String>,
    /// Whether siphon-sip also drops the sources it bans in the kernel, through nf_tables. False renders no
    /// `security.firewall` block, which is what every release before this wrote, and the bans stay
    /// userspace ones.
    ///
    /// **Opt-in, because of what it costs.** siphon-sip needs `CAP_NET_ADMIN` to program the sets, which
    /// the stock container does not hold (the `docker-compose.kernel-firewall.yml` layer grants it), and
    /// the drop it installs is port-agnostic: in the host network namespace a banned source loses every
    /// port of the machine and not only SIP. Like [`Telephony::apiban_api_key`] it is one switch for the
    /// whole machine, read from the environment and not an organisation's to set.
    pub kernel_firewall: bool,
    /// What siphon-sip calls itself in its `Server` and `User-Agent` headers: the deployment's brand, as
    /// `branding::Brand::sip_product`. Every phone and every carrier reads it, and nothing reads it from
    /// anywhere else, so it is what a deployment sold under another name is called on the wire.
    ///
    /// Checked again here with `branding::check_sip_product`, the check the brand was saved through, and
    /// nothing is rendered if it fails. The one failure that matters is a scanner signature: siphon-sip
    /// drops, in silence, every request whose `User-Agent` carries one, so a product string carrying one
    /// would have this box's own registrations and calls dropped by every peer running the same list.
    /// The caller decides what to render instead; `init-telephony` falls back to the stock product.
    pub sip_product: String,
    /// Whether this deployment is an application server in an IMS core: true when an S-CSCF is
    /// configured to hand calls over on ISC (`isc.trusted_sources`). It moves every B-leg from
    /// `HEADER_POLICY` to `ISC_HEADER_POLICY`, which keeps the IMS headers on the responses relayed
    /// back to the S-CSCF. False renders exactly the file a PBX with no S-CSCF always had.
    pub isc_application_server: bool,
    /// The siphon-pbx node this siphon-sip belongs to, rendered as `server.instance_id`: the identity
    /// siphon-sip claims to the media engine and stamps on each accepted registration.
    ///
    /// Unset there, siphon-sip falls back to `$HOSTNAME`, which in a container is the container id and so
    /// changes every time the stack is recreated. siphon-rtp scopes a controller to this identity: the
    /// calls a connection owns, and the calls a reconnecting siphon-sip may enumerate and reclaim (or reap
    /// at startup), are the ones claimed under it. So it has to be stable across restarts of one node and
    /// distinct between nodes, which is what a node id is; its default keeps the value every release before
    /// node ids rendered (see [`crate::instances::NodeId`]). Already checked, so it is written as it is.
    pub node_id: crate::instances::NodeId,
    /// The deployment as a Microsoft Teams Direct Routing SBC, when it is one. `None` renders exactly the
    /// file a PBX without Teams always had. See [`TeamsSbc`].
    pub teams: Option<TeamsSbc>,
    /// The deployment as a WhatsApp Business Calling endpoint, when it is one. `None` renders exactly the
    /// file a PBX without WhatsApp always had. See [`WhatsAppGateway`].
    pub whatsapp: Option<WhatsAppGateway>,
    /// An extra SIP-over-TCP listener on the address the other siphon-pbx nodes reach this one at, when
    /// SIP binds a single address that is not that one: where another node's signed hop arrives (see
    /// `cluster_hop`). An address and a port. `None` renders exactly the file a single node always had,
    /// which is also what a node whose SIP binds every interface renders, since 5060 already covers it.
    pub cluster_listen: Option<String>,
    /// Whether this node is one of several: it has a cluster address the other nodes reach it at. When it is,
    /// the profiles a hop between nodes is dialled with are rendered ([`TRUNK_TO_NODE_PROFILE`]); when it is
    /// not, no such profile is, and the file is exactly the one a single node always had. Separate from
    /// `cluster_listen`, which is `None` for a node whose SIP binds every interface and is still in a cluster.
    pub cluster_hop_profiles: bool,
    /// Where siphon-sip keeps its registrar when not in its own memory: a Redis or Valkey the deployment
    /// runs outside the node, so a restarted or replaced node comes back with the bindings it held. `None`
    /// renders exactly the file a node with an in-memory registrar always had. See [`RegistrarStore`].
    pub registrar_store: Option<RegistrarStore>,
    /// Where call recordings are written: the volume siphon-pbx imports them from, mounted at the same path
    /// in siphon-sip, siphon-rtp and siphon-pbx. siphon-sip's recording server is told it as its
    /// `recording_dir`; each accepted SIPREC session is recorded into a directory of its own beneath it,
    /// which siphon-pbx names in its `accept`.
    pub recordings_dir: String,
    /// How siphon-sip writes its log lines, from `SIPHON_PBX_LOG_FORMAT` (see [`crate::logging`]). `Json`
    /// renders `log.format: json`; `Pretty` renders no `log` block at all, which is the file every release
    /// before this one wrote, so a deployment that never set the knob is not restarted by upgrading.
    pub log_format: crate::logging::LogFormat,
    /// Where siphon-sip writes call detail records, when the deployment keeps them. `None` renders no
    /// `cdr` block, and siphon-sip writes none. See [`CdrSettings`].
    pub cdr: Option<CdrSettings>,
    /// The digest algorithms a 401 offers, most preferred first, from `SIPHON_PBX_SIP_DIGEST_ALGORITHMS`
    /// (see [`parse_digest_algorithms`]). Rendered as `auth.algorithms`, which siphon-sip applies only on
    /// a restart. An empty list is refused by [`render`].
    pub digest_algorithms: Vec<&'static str>,
    /// The Arnacon app listener, when the deployment is an Arnacon endpoint. `None` renders exactly the file a
    /// PBX without it always had. See [`ArnaconListener`].
    pub arnacon: Option<ArnaconListener>,
}

/// siphon-sip's call detail records: a JSON-lines file under a directory the deployment mounts into
/// siphon-sip, and optionally the same records POSTed to a collector.
///
/// Rendered as `cdr.auto_emit: true` with both sinks in `cdr.backends`, so each record goes to the file
/// and to the collector, and a collector that is down or slow costs the file copy nothing (each sink has
/// its own channel in siphon-sip). The auto-emit path covers calls handed to siphon-pbx over the control
/// plane, so no script has to write one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdrSettings {
    /// The absolute path of the directory siphon-sip writes [`CDR_FILE_NAME`] in, as siphon-sip sees it.
    pub directory: String,
    /// Rename the file out of the way once it reaches this size, in MB. siphon-sip never deletes a rotated
    /// file (`<path>.<UTC timestamp>`): retention belongs to whatever ships them. `0` turns rotation off.
    pub rotate_size_mb: u64,
    /// A collector the records are also POSTed to, when the deployment has one.
    pub http: Option<CdrCollector>,
}

/// An HTTP collector for call detail records.
#[derive(Clone, PartialEq, Eq)]
pub struct CdrCollector {
    /// `http://` or `https://`, the endpoint a record is POSTed to.
    pub url: String,
    /// The `Authorization` header value siphon-sip presents (`Bearer <token>`), when the collector wants
    /// one. It reaches the rendered file in the clear, because siphon-sip's `auth_header` takes a literal
    /// or an environment expansion and nothing that reads a file; that file is written readable by its
    /// owner alone, on a volume only siphon-sip mounts, like the control token beside it.
    pub auth_header: Option<String>,
}

impl std::fmt::Debug for CdrCollector {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CdrCollector")
            .field("url", &self.url)
            .field(
                "auth_header",
                &self.auth_header.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// The file siphon-sip writes call detail records to, inside [`CdrSettings::directory`].
pub const CDR_FILE_NAME: &str = "cdr.jsonl";

/// A Redis or Valkey siphon-sip keeps its registrar (and its presence subscriptions, which follow the
/// registrar's target) in.
///
/// **Each node keeps its own keys** (`siphon:reg:<node id>:`), and reads only its own memory at runtime
/// (`read_through_ttl_ms: 0`). That is what keeps several nodes on one server from being several views of
/// one registrar: a phone is held by the node whose siphon-sip it registered with, over that node's
/// connection, and only that node can ring it. siphon-pbx records each node's bindings under the node
/// (`registrations`) and sends a call for a phone held elsewhere to the node holding it (`cluster_hop`).
/// A shared keyspace would have every node restore, report and try to ring every other node's phones,
/// counting each one once per node and ringing it over a connection the node does not have. So what the
/// store buys is durability: a node that restarts, or a replacement that keeps its node id, loads the
/// bindings it held instead of waiting for every phone to register again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrarStore {
    /// The server, as [`check_redis_url`] accepts it: one of the four schemes, with no credentials, no
    /// `ca_file` and no `sentinel_password` in it. Those come from the fields below, so a secret is never
    /// part of a value an operator writes into a configuration file.
    pub url: String,
    /// The password the data node takes (`AUTH`), when it takes one.
    pub password: Option<String>,
    /// The password the Sentinels take, for a `+sentinel` URL whose Sentinels take one.
    pub sentinel_password: Option<String>,
    /// The CA bundle the server's certificate is verified against, as a path siphon-sip can read, for a
    /// `rediss` URL. Without one, a `rediss` server is verified against the public roots.
    pub ca_file: Option<String>,
}

/// Which of the URL forms siphon-sip takes a [`RegistrarStore`] in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedisScheme {
    /// `redis://`: one server, in the clear.
    Plain,
    /// `rediss://`: one server, over TLS. A managed Valkey without Sentinel is this.
    Tls,
    /// `redis+sentinel://hosts/master[/db]`: the primary a set of Sentinels names.
    Sentinel,
    /// `rediss+sentinel://`: the same, over TLS to the Sentinels and to the data nodes.
    SentinelTls,
}

impl RedisScheme {
    const ALL: [(&'static str, Self); 4] = [
        ("redis://", Self::Plain),
        ("rediss://", Self::Tls),
        ("redis+sentinel://", Self::Sentinel),
        ("rediss+sentinel://", Self::SentinelTls),
    ];

    /// Whether the connection is TLS, which is what a CA file is for.
    pub fn is_tls(self) -> bool {
        matches!(self, Self::Tls | Self::SentinelTls)
    }

    /// Whether the URL names Sentinels, which is what a Sentinel password is for.
    pub fn is_sentinel(self) -> bool {
        matches!(self, Self::Sentinel | Self::SentinelTls)
    }
}

/// Check a Redis or Valkey URL for a [`RegistrarStore`], and say which form it is.
///
/// Refused: anything but the four schemes siphon-sip reads; credentials (`user:password@`), a `ca_file` or
/// a `sentinel_password` in the URL itself, which the settings beside it carry instead, so a secret is
/// never written into a configuration file; `${`, which siphon-sip would replace from its environment; a
/// fragment; whitespace; no host; and a Sentinel URL without the master it is to resolve.
pub fn check_redis_url(url: &str) -> Result<RedisScheme, &'static str> {
    if url.is_empty() {
        return Err("it is empty");
    }
    if url
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("it holds whitespace or a control character");
    }
    if url.contains("${") {
        return Err("it contains \"${\", which siphon-sip would replace from its environment");
    }
    let Some((rest, scheme)) = RedisScheme::ALL
        .iter()
        .find_map(|(prefix, scheme)| url.strip_prefix(prefix).map(|rest| (rest, *scheme)))
    else {
        return Err("it is not a redis://, rediss://, redis+sentinel:// or rediss+sentinel:// URL");
    };
    if rest.contains('#') {
        return Err("it has a fragment, which siphon-sip does not read");
    }
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.contains('@') {
        return Err(
            "it carries credentials; give the password in a file (password_file) instead, so it is never written into a configuration",
        );
    }
    if authority.is_empty() || authority.split(',').any(str::is_empty) {
        return Err("it names no host");
    }
    for parameter in query.split('&').filter(|pair| !pair.is_empty()) {
        match parameter
            .split_once('=')
            .map_or(parameter, |(name, _)| name)
        {
            "ca_file" => return Err("it names a ca_file; give the CA in ca_file instead"),
            "sentinel_password" => {
                return Err(
                    "it carries a sentinel_password; give it in a file (sentinel_password_file) instead",
                );
            }
            // siphon-sip refuses any other parameter on a Sentinel URL, at load; refused here so the
            // render fails, rather than a siphon-sip that does not start.
            _ if scheme.is_sentinel() => {
                return Err(
                    "it carries a parameter a Sentinel URL does not take; the passwords and the CA have settings of their own",
                );
            }
            _ => {}
        }
    }
    if scheme.is_sentinel() && path.split('/').next().unwrap_or_default().is_empty() {
        return Err("a Sentinel URL names its master after the hosts, as /master or /master/db");
    }
    Ok(scheme)
}

/// Why siphon-sip's configuration could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    /// The URL itself is not repeated: one refused for carrying a password would print it.
    #[error("the registrar's Redis URL is not one siphon-sip can be given: {reason}")]
    RedisUrl { reason: &'static str },
    #[error("the registrar's Redis: {reason}")]
    RedisSetting { reason: &'static str },
    #[error(
        "the {field} contains \"${{\", which siphon-sip would replace from its environment; choose a value without it"
    )]
    Expansion { field: &'static str },
    #[error(
        "the registration interval ceiling of {value} s is below the {floor} s floor, so siphon-sip would refuse every REGISTER with 423; give at least {floor}"
    )]
    RegistrationMaxExpires { value: u32, floor: u32 },
    #[error("cannot write siphon-sip's configuration: {0}")]
    Yaml(String),
    #[error(
        "name the networks the TLS proxy reaches siphon-sip's TLS listener from: without them siphon-sip refuses every connection the proxy opens, and no phone can register"
    )]
    NoProxyNetworks,
    #[error(
        "the TLS proxy network \"{value}\" is not a single host: write the proxy's own address as \"198.51.100.7/32\" (or /128), never a subnet, which contains the bridge's gateway and every other container and would let any of them claim to be any phone and skip the rate limit"
    )]
    ProxyNetwork { value: String },
    #[error(
        "the advertised address \"{value}\" is not one siphon-sip will start with: {reason}. Give it the host alone — the port a phone or a carrier reaches is the one the listener binds, and siphon-sip fills it in itself"
    )]
    AdvertisedAddress { value: String, reason: &'static str },
    #[error(
        "the admin API address \"{value}\" is not one siphon-sip will bind: {reason}. siphon-sip would log it and start no admin listener while reporting itself healthy, so the operator console would show nothing about siphon-sip and nothing would say why"
    )]
    AdminListen { value: String, reason: &'static str },
    #[error(
        "the admin API needs a token: siphon-sip treats an empty one as no authentication at all, which would leave every registration, live call and ban readable by anything that can reach the port, and would make it refuse to serve the log tail"
    )]
    NoAdminToken,
    #[error("the SIP product {value:?} is not one siphon-sip may call itself: {reason}")]
    SipProduct { value: String, reason: String },
    #[error(
        "the Teams SBC FQDN {value:?} cannot be advertised on the Teams listener: {reason}. Give the name alone, as Microsoft reaches it and its certificate covers it"
    )]
    TeamsFqdn { value: String, reason: &'static str },
    #[error(
        "the cluster listener \"{value}\" is not an address and a port siphon-sip can bind; give the node's cluster address with the SIP port, such as 198.51.100.7:5060"
    )]
    ClusterListen { value: String },
    #[error(
        "the Arnacon app listener \"{value}\" is not an address and a port siphon-sip can bind; give one such as 0.0.0.0:9443"
    )]
    ArnaconListen { value: String },
    #[error(
        "the Arnacon webhook {value:?} is not plain HTTP to a loopback address, which is where siphon-pbx's internal routes are and the only place siphon-sip sends their token over http"
    )]
    ArnaconWebhook { value: String },
    #[error(
        "the CDR directory {value:?} is not one siphon-sip can write call detail records in: {reason}. Name an absolute path, the directory the deployment mounts into siphon-sip"
    )]
    CdrDirectory { value: String, reason: &'static str },
    #[error(
        "the CDR collector URL {value:?} is not one siphon-sip can POST to: {reason}. Give an http:// or https:// URL"
    )]
    CdrCollectorUrl { value: String, reason: &'static str },
    #[error(
        "the CDR collector's token has a control character in it, so it cannot be a header value; the token is not repeated here"
    )]
    CdrCollectorToken,
    #[error(
        "the Teams signalling network \"{value}\" is not a usable CIDR: siphon-sip would drop it from its exemptions without a word, so Microsoft's proxies would be scored like strangers"
    )]
    TeamsNetwork { value: String },
    #[error(
        "the WhatsApp signalling network \"{value}\" is not a usable CIDR: siphon-sip would drop it from its exemptions without a word, so Meta would be scored like a stranger"
    )]
    WhatsAppNetwork { value: String },
    #[error(
        "the WhatsApp proxy {value:?} is not a host and port siphon-sip can dial over TLS: {reason}"
    )]
    WhatsAppProxy { value: String, reason: String },
    #[error("{variable}: {reason}", variable = DIGEST_ALGORITHMS_VARIABLE)]
    DigestAlgorithms { reason: String },
}

/// The port the TLS proxy serves SIP over TLS on, to phones and to recording clients alike: [`crate::caddy`]
/// renders its `layer4` listener on it and `docker-compose.tls.yml` publishes it. siphon-sip's own TLS listener
/// may sit on another (the host's namespace binds it to a port of its own), so anything shown to an operator
/// as the PBX's side of a TLS leg names this one.
pub const PUBLIC_SIP_TLS_PORT: u16 = 5061;

/// What the proxy's re-encrypted hop advertises in the Contact and Record-Route siphon-sip writes on it.
///
/// siphon-sip writes the port a listener bound unless the listener's `advertise` names another. Where the hop
/// binds the public port (the compose network, the proxy in a namespace of its own) that is already right, and
/// nothing is rendered. Where it binds a port of its own (the host's namespace, where the proxy holds 5061 on
/// the same machine) the bound port is one only loopback reaches: a phone, or a recording client answered by
/// the SIPREC server, that opens a new connection to the Contact for an ACK or a BYE reached nothing. There the
/// hop advertises the advertised address with the port the proxy serves.
fn tls_hop_advertise(tls_listen: &str, advertised_address: &str) -> Option<String> {
    let bound = tls_listen.parse::<std::net::SocketAddr>().ok()?;
    if bound.port() == PUBLIC_SIP_TLS_PORT {
        return None;
    }
    let host = if advertised_address.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{advertised_address}]")
    } else {
        advertised_address.to_owned()
    };
    Some(format!("{host}:{PUBLIC_SIP_TLS_PORT}"))
}

/// Why siphon-sip would refuse `value` as its `advertised_address`, or `None` if it would take it.
///
/// **This is a startup gate, not a nicety.** siphon-sip parses the value when it loads its config and
/// stops with an error on anything it cannot put in a header, so a value this would let through is not a
/// degraded deployment but one that never comes up — and the whole point of rendering the file here is
/// that the operator never sees it to debug. A port is the mistake worth catching: the variable is
/// described as the address phones and trunks reach this machine at, which invites `<host>:5060`, and up
/// to siphon-sip 1.10.0 that parsed and was emitted as part of the host (`host:port:port`) — wrong on
/// every Via, Contact and Record-Route, silently. From 1.11.0 it is refused, because one port cannot be
/// right for UDP on 5060 and TLS on 5061 at once; a translated port belongs on the listener.
///
/// The grammar mirrors siphon-sip's own (`config::listen::AdvertisedAddress::parse`): a bracketed IPv6
/// literal, a bare IP literal of either family, or an RFC 3261 section 25.1 hostname (alphanumerics, `-`
/// and `.`, with `_` tolerated for the internal names operators really use).
fn advertised_address_fault(value: &str) -> Option<&'static str> {
    if let Some(rest) = value.strip_prefix('[') {
        let Some((inside, after)) = rest.split_once(']') else {
            return Some("its IPv6 literal opens a bracket it never closes");
        };
        if inside.parse::<std::net::Ipv6Addr>().is_err() {
            return Some("what stands inside the brackets is not an IPv6 address");
        }
        if after.starts_with(':') {
            return Some("it carries a port");
        }
        if !after.is_empty() {
            return Some("its IPv6 literal is followed by something that is not a port");
        }
        return None;
    }
    // A bare IP literal, either family: `2001:db8::1` is an address and never an address plus a port,
    // so its colons are not a port and it has to be tested before they are read as one.
    if value.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    if let Some((host, _)) = value.rsplit_once(':') {
        if host.contains(':') {
            return Some("an IPv6 literal carrying a port has to be written in brackets");
        }
        if host.is_empty() {
            return Some("it carries a port and names no host");
        }
        return Some("it carries a port");
    }
    if value.chars().any(|character| {
        !(character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '_'))
    }) {
        return Some("it is neither an IP address nor a hostname a peer could put in a SIP URI");
    }
    None
}

/// The stock brand's SIP product string (`branding::DEFAULT_SIP_PRODUCT`): what siphon-sip calls itself
/// in its `Server` and `User-Agent` headers until a deployment is branded, and whenever a stored brand
/// cannot be read. What is rendered is [`Telephony::sip_product`].
pub const PRODUCT: &str = "SIPhon PBX";

/// How often siphon-sip re-reads what siphon-pbx provisions it with: the carriers a call may go out
/// through, and the trunks it registers to.
///
/// **A backstop, not the mechanism.** siphon-pbx asks siphon-sip to re-read both the moment a trunk
/// changes (`system::refresh`), so what this interval bounds is a refresh that did not arrive: the admin
/// API unconfigured, a token siphon-sip refused, or siphon-sip restarting in the second somebody pressed
/// save. It was 15 seconds while the poll *was* the mechanism and an administrator waited it out. A
/// minute is long enough to stop asking for an answer nothing has changed, and short enough that a
/// deployment whose refresh is broken still applies a trunk change while its administrator is watching.
const PROVISIONING_REFRESH_SECS: u64 = 60;
/// How long siphon-sip waits for either answer.
const PROVISIONING_TIMEOUT_MS: u64 = 2_000;

/// How long siphon-sip keeps a call for siphon-pbx after the control connection drops.
const REATTACH_GRACE_SECS: u64 = 10;
/// How long siphon-sip waits for siphon-pbx to act on a handed-over call before answering it itself.
const HANDOFF_DEADLINE_MS: u64 = 3_000;
/// How long siphon-sip waits for the media engine to answer a command.
const ENGINE_TIMEOUT_MS: u64 = 2_000;
/// How long the credential backend caches a successful lookup: five minutes, as a backstop.
///
/// It was zero, because up to siphon-sip 1.15.0 nothing could drop a cached entry and the entry was keyed
/// without the realm, so an administrator's reset password was refused until the entry ran out, and two
/// organisations' `201` shared one entry. siphon-sip 1.15.1 keys the cache by realm, re-reads the view once
/// when a digest fails against a cached hash, and drops entries on `POST /admin/auth/cache/invalidate`.
///
/// What keeps a changed credential from being honoured is not this number. A reset password is covered by
/// the re-read: the new digest fails against the old hash, siphon-sip reads the view again and accepts it,
/// and only the final verdict is scored toward a ban. The case the re-read cannot see, a digest that still
/// *matches* the cached hash (the old password of a deleted or reset extension), is covered by every node
/// flushing its own siphon-sip of each credential that changes ([`crate::credential_changes`],
/// [`crate::system::credential_cache`]): at once on the node that took the write, within a few seconds on
/// the others.
///
/// So this length only bounds a flush that never arrives: a node whose admin API is not configured, a write
/// made by an older release during a rolling upgrade (which records no change), or a row changed by hand.
/// Five minutes is short enough that such a password stops working while someone is still looking at it,
/// and long enough to take nearly every lookup off the database: a phone re-registers and re-subscribes at
/// intervals of a minute up to an hour, each digest a lookup, and within five minutes all but the first is
/// answered from the cache.
const CREDENTIAL_CACHE_TTL_SECS: u64 = 300;

/// Where siphon-sip finds the http extension's config, which it must to inject the `http` namespace the
/// script asks siphon-pbx about subscriptions and third-party REGISTERs through (`siphon-bin` gates the namespace on
/// `extensions.http` resolving to a loadable file). The compose stack mounts a minimal file there.
const HTTP_EXTENSION_CONFIG: &str = "/etc/siphon/http.yaml";

/// The self-signed certificate chain and private key securing the internal Caddy->siphon-sip TLS hop,
/// generated into a volume by the compose stack and mounted read-only here. It never faces a phone
/// (Caddy terminates the phone's own TLS with its issued certificate); Caddy skips verification of this
/// one, so a self-signed pair is enough. Read by siphon-sip as file paths (`tls.certificate` /
/// `tls.private_key`).
const TLS_CERTIFICATE: &str = "/etc/siphon/tls/tls.crt";
const TLS_PRIVATE_KEY: &str = "/etc/siphon/tls/tls.key";

/// How many live log-tail streams siphon-sip serves at once, and what a fifth one is refused with.
///
/// siphon-sip's own default, restated in the rendered file because it is the bound that matters rather
/// than a preference: each stream pins a queue of [`ADMIN_LOG_STREAM_QUEUE`] records, so this is the
/// memory one reader can hold on a listener that has no connection limiting of its own. Beyond it
/// siphon-sip answers 429.
pub const ADMIN_LOG_MAX_STREAMS: usize = 4;

/// How many records siphon-sip queues per log-tail stream before dropping the oldest, which it then
/// reports to the reader as a `dropped` event carrying the count lost.
///
/// Not configurable upstream; recorded here because it is what makes a follow bounded, and because a
/// reader that ignores those events silently loses lines.
pub const ADMIN_LOG_STREAM_QUEUE: usize = 2_048;

/// How many WARN-and-above records siphon-sip retains for `GET /admin/logs`.
///
/// siphon-sip's own default, rendered explicitly so this constant states what the node is configured with
/// rather than mirroring a default that could change under us. It is a ring of its own, which is the point:
/// a busy `info` stream fills [`ADMIN_LOG_RETAIN_RING`] and cannot evict a single warning.
pub const ADMIN_LOG_WARN_RING: usize = 512;

/// The lowest level siphon-sip retains below WARN, so `GET /admin/logs` can answer what happened on a call
/// after it ended rather than only what went wrong.
///
/// **`info` and no lower, deliberately.** Setting this moves log formatting onto every admitted event, and
/// `debug` would both cost far more and need the node itself running at debug to produce anything. `info` is
/// the level the interesting lines of a call are logged at — the handover, the dial, the registrations.
pub const ADMIN_LOG_RETAIN_LEVEL: &str = "info";

/// How many below-WARN records siphon-sip retains, in a ring of its own.
///
/// siphon-sip's own default, rendered explicitly for the same reason as [`ADMIN_LOG_WARN_RING`]. **It is
/// not what any one read returns:** the client asks for a bounded page
/// (`crate::system::sip_admin`'s own record ceiling), so a larger ring here does not become a larger answer
/// for every operator poll.
pub const ADMIN_LOG_RETAIN_RING: usize = 4_096;

/// Why siphon-sip would not start an admin listener for `value`, or `None` if it would bind it.
///
/// **This guard is load-bearing for calls, not merely for the console, and must not be relaxed.** At
/// v1.12.0 siphon-sip refuses an `admin.listen` that is not a `SocketAddr` at configuration load, and a
/// listener that cannot bind ends the process (`server/admin_start.rs:118-146`: `std::process::exit(1)` on
/// both the invalid value and a `serve` that stops). So a value this function would have let through is not
/// a blank System view any more — it is a siphon-sip container that exits on start, which means no
/// registrations, no trunks and no calls at all. Refusing it here is the only place the reason reaches
/// whoever set the value, because nobody reads the rendered file.
///
/// It was written when the upstream gate failed open: v1.11.1 logged `invalid admin.listen address` and
/// spawned nothing while the rest of the process came up healthy. Both releases make this check worth
/// having; the release that ends the process is the one that makes it worth having *more*.
///
/// A `SocketAddr` is an address **and** a port, of either family, with an IPv6 literal bracketed. A bare
/// port (`:9093`), a bare address (`127.0.0.1`) and a hostname (`localhost:9093`) are each refused by
/// siphon-sip, and each is the mistake somebody makes.
fn admin_listen_fault(value: &str) -> Option<&'static str> {
    if value.parse::<std::net::SocketAddr>().is_ok() {
        return None;
    }
    if value.rsplit_once(':').is_none() {
        return Some("it names no port, and siphon-sip binds an address and a port together");
    }
    if value.starts_with(':') {
        return Some(
            "it names a port with no address; write the address out, as \"127.0.0.1:9093\"",
        );
    }
    if value.contains(':')
        && value
            .rsplit_once(':')
            .is_some_and(|(host, _)| !host.is_empty())
    {
        return Some(
            "the part before the port is not an IP address; siphon-sip resolves no name here, so write \
             the address out (and bracket an IPv6 literal)",
        );
    }
    Some("it is not an address and a port")
}

/// Whether `value` is a CIDR siphon-sip will accept, and narrow enough to mean something. It parses the
/// same shapes `ipnet::IpNet` does, which is what siphon-sip reads a CIDR with: an address, a `/`, and a
/// prefix length the family allows. A bare address (`198.51.100.7` where `198.51.100.7/32` was meant) is
/// the documented mistake, and each consumer of `security.trusted_cidrs` drops an entry it cannot parse
/// *silently*, so a typo would read as a working exemption and behave as none.
///
/// A prefix of zero is refused on top of that: siphon-sip would take it, and it would exempt every
/// caller on the internet from the abuse controls.
/// Whether `value` names exactly one host: `address/32` or `address/128`.
///
/// What the TLS proxy's allowlist may hold, and nothing wider. The allowlist says whose PROXY header
/// siphon-sip believes about a phone's source, and the same list is exempt from its rate limit, scanner
/// block and auto-ban. A subnet there contains the bridge's gateway (every connection docker-proxy relays,
/// and every host-local one, arrives from it) and every other container on the bridge, so any of them could
/// claim to be a registered phone and none of them would ever be rate limited. Only the proxy itself is the
/// proxy.
fn is_host_cidr(value: &str) -> bool {
    let Some((address, prefix)) = value.split_once('/') else {
        return false;
    };
    matches!(
        (address.parse::<std::net::IpAddr>(), prefix.parse::<u8>()),
        (Ok(std::net::IpAddr::V4(_)), Ok(32)) | (Ok(std::net::IpAddr::V6(_)), Ok(128))
    )
}

fn is_usable_cidr(value: &str) -> bool {
    let Some((address, prefix)) = value.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match address.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => (1..=32).contains(&prefix),
        Ok(std::net::IpAddr::V6(_)) => (1..=128).contains(&prefix),
        Err(_) => false,
    }
}

/// The scanner `User-Agent` substrings siphon-sip drops a request on, matched case-insensitively.
///
/// These are the published signatures of SIP enumeration tools, and none of them is a substring of any
/// desk phone's, softphone's or carrier's product string — which is the whole test a signature has to
/// pass, because the match is a substring and the request is dropped in silence.
///
/// The verdict is reached on the `User-Agent` alone, so it holds whatever address the request arrives
/// from, and the matching request is dropped without a response — a scanner is never told the box is
/// here.
///
/// Now that `FailedAuthBan` is configured there is a ban store for this verdict to escalate into, and
/// siphon-sip does: a scanner signature scores a strong signal, **but only over a connection-oriented
/// transport**, where the handshake proves the source address. It deliberately does not ban on UDP, since
/// a source there is forgeable and banning on it would let one datagram get somebody else's address
/// blocked. So a scanner on the TLS hop is banned in a few probes, and the same scanner on 5060/UDP has
/// each probe dropped but earns no ban.
///
/// Public because a brand's SIP product string is checked against the same list: these are published
/// signatures, so a deployment calling itself by one would have its own requests dropped as a scanner's by
/// any carrier or peer that blocks on the same list.
pub const SCANNER_USER_AGENTS: [&str; 7] = [
    "friendly-scanner",
    "sipvicious",
    "sipcli",
    "VaxSIPUserAgent",
    "sundayddr",
    "pplsip",
    "sip-scan",
];

/// The per-source request ceiling: at most [`RATE_LIMIT_MAX_REQUESTS`] in this many seconds.
///
/// A capacity guard, not a verdict on intent — which is why the two numbers sit an order of magnitude
/// above real traffic. A call is about six requests end to end and a registration is one, so a few dozen
/// phones and a couple of trunks never approach ten a second from any single address, while an
/// enumeration run does hundreds a second from one. The phones are judged individually now that the
/// PROXY header carries their own addresses; before it they shared the proxy's and this was unsettable.
const RATE_LIMIT_WINDOW_SECS: u32 = 10;
const RATE_LIMIT_MAX_REQUESTS: u32 = 100;
/// How long a rate-limited source is dropped for.
///
/// Ten minutes, against siphon-sip's own suggested hour, because of who can be wrong here. This ban does
/// not slide, and the one legitimate source that could ever reach the ceiling is a carrier delivering
/// inbound calls from a single address — so a mistaken verdict costs inbound calling, and ten minutes
/// bounds that. It is also the window in which a mis-sized limit is noticeable rather than mysterious.
const RATE_LIMIT_BAN_SECS: u32 = 600;

/// Weighted authentication failures from one source, within [`FAILED_AUTH_BAN_WINDOW_SECS`], before it
/// is banned.
///
/// Ten, with siphon-sip's default weight of 3 on a present-but-wrong credential, is four wrong passwords
/// over TCP or TLS (over UDP siphon-sip counts each as 1, since the source can be forged, so it takes ten)
/// — enough that an administrator mistyping one while provisioning a handset has room to get it right
/// (a success resets the count to zero), few enough that credential stuffing stops almost immediately.
/// The blast radius is now one handset rather than the estate, which is what made this settable at all;
/// the handset an administrator does lock out is unregistered for [`FAILED_AUTH_BAN_DURATION_SECS`].
const FAILED_AUTH_BAN_THRESHOLD: u32 = 10;
const FAILED_AUTH_BAN_WINDOW_SECS: u32 = 600;
/// How long a ban lasts, and the ceiling on how far continued abuse may slide its expiry.
///
/// Half an hour, sliding to at most six hours. siphon-sip's suggestion is an hour sliding to a day; both
/// are shortened here because a wrong verdict on this deployment lands on a handset somebody is holding,
/// or on a trunk, and neither should wait out a working day. Six hours still pins a scanner across the
/// span of one run, and the cap is what stops a handset with a stale password from being banned forever.
const FAILED_AUTH_BAN_DURATION_SECS: u32 = 1_800;
const FAILED_AUTH_BAN_MAX_DURATION_SECS: u32 = 21_600;

/// The RFC 4028 session interval siphon-sip negotiates on each dialog of a call, in seconds.
///
/// This is what ends a call whose BYE never arrived. A carrier leg that goes silent — the far end
/// crashed, a NAT dropped the binding mid-call, someone pulled a cable — leaves the dialog up with a
/// call actor, a media anchor and an RTP port pair behind it, and before this nothing took them back:
/// siphon-sip negotiates no session timer at all unless the `session_timer:` block is present, whatever
/// the values inside it.
///
/// 30 minutes is RFC 4028 §4's own default and what carriers and desk phones are provisioned for. It is
/// a backstop, not a liveness check: a refresh every half hour costs one in-dialog request per call and
/// bounds a stuck call at 30 minutes instead of forever.
const SESSION_EXPIRES_SECS: u32 = 1800;
/// The floor siphon-sip refuses a shorter session interval with (422 and this value in `Min-SE`).
///
/// RFC 4028 §4's own minimum. Without a floor a peer can negotiate a few seconds and turn every call
/// into a refresh loop, which on a two-core box is a cheap way to spend all of it.
const SESSION_MIN_SE_SECS: u32 = 90;
/// Who siphon-sip asks to refresh each dialog where RFC 4028 §9 leaves it the choice.
///
/// `uac`: siphon-sip refreshes the leg it dialled, and the caller refreshes its own. The alternative,
/// `b2bua`, has siphon-sip refresh both, which puts a re-INVITE or UPDATE on every phone's dialog every
/// half hour for no gain — a party that stops answering its own refresh is detected either way, and a
/// caller that cannot refresh at all is already handed the timer by §9 Table 2.
const SESSION_REFRESHER: &str = "uac";

/// The ceiling on an answered call, in seconds, for every call that does not set its own.
///
/// The backstop under the session timer, and the one that does not depend on the far end honouring an
/// extension: siphon-sip's dispatcher sweeps answered calls on its own timer and tears both legs down
/// through the ordinary path (BYE with `Reason: Q.850;cause=102`, CDR, media released). That matters for
/// two cases the session timer does not cover — a peer that negotiated a timer and then simply keeps
/// answering the refresh while nobody is on the call, and a hijacked extension left off-hook to a
/// premium destination, which is how toll fraud is actually billed.
///
/// Four hours: an all-day conference bridge is not what this PBX is, the longest real office call is
/// well under it, and a fraud run cut at four hours is bounded rather than open-ended.
pub(crate) const MAX_CALL_DURATION_SECS: u32 = 14_400;

/// The header policy every B-leg is built under.
///
/// `sip-trunk-edge@2026` is siphon-sip's own preset for a plain SIP trunk with no trust domain behind
/// it: it strips `P-*`, `X-*`, `History-Info`, `Diversion`, `Allow-Events` and the caller's
/// `Authorization` off the outbound INVITE, and rewrites `User-Agent` to ours. Unset, siphon-sip falls
/// back to `transparent-b2bua@2026`, under which a desk phone's own headers cross to the carrier
/// verbatim — the phone's make and firmware, whatever `P-*` it asserted about itself, any `X-*` its
/// provisioning left on.
///
/// Set as the default rather than per dial because the control plane's `dial` takes no policy argument:
/// `resolve_header_policy` gives a call the per-call policy a Python script attached, and there is no
/// script here, so the configured default is the only lever this PBX has.
///
/// It applies to a leg toward one of our own phones too, which is wanted: the same strip list is what
/// keeps an inbound carrier's `P-*` assertions and the caller's credentials from reaching the phone, and
/// the number to display still arrives in `From`, which no policy may touch. The identity a call out
/// presents survives it — siphon-pbx sends `p_asserted_identity` per dial target and siphon-sip injects
/// that after the policy has run — and `b2bua.assert_identity` stays at its default `true`, which is
/// what rebuilds `P-Asserted-Identity` from the `From` for a leg that carries none.
///
/// An IMS application server runs [`ISC_HEADER_POLICY`] instead, which is this one with the IMS headers
/// kept on responses.
const HEADER_POLICY: &str = "sip-trunk-edge@2026";

/// The header policy every B-leg is built under when this PBX is an IMS application server: the
/// operator-defined policy rendered under `header_policies:`, [`HEADER_POLICY`] with the IMS headers kept
/// on responses.
///
/// On ISC this PBX is a routing B2BUA (TS 24.229 section 5.7.5): the S-CSCF hands it a call and every leg
/// goes back through the S-CSCF, so the responses it relays travel back up an IMS session. The trunk edge
/// strips every `P-*` in that direction, which takes off what the core needs from the answering side:
/// `P-Asserted-Identity` (the answering party, for TIP/COLP), `P-Charging-Vector` (the terminating IOI),
/// `P-Charging-Function-Addresses`, `P-Early-Media` (what lets the P-CSCF pass early media, so a VoLTE
/// caller hears PSTN ringback per IR.92) and `P-Access-Network-Info`. [`ISC_RESPONSE_COPIED_HEADERS`] are
/// those five, by exact name, and nothing else: any other `P-*`, every `X-*`, `User-Agent` and the rest
/// of the preset's response rules still apply.
///
/// **The request direction is not declared**, so siphon-sip inherits the preset's verbatim. A desk
/// phone's own `P-*` assertions and credentials are as stripped as they ever were, toward a carrier and
/// toward the S-CSCF alike; the identity a leg into the IMS asserts and the charging vector it keeps are
/// sent with each dial target, which siphon-sip adds after the policy has run.
///
/// **The accepted cost.** The policy is the deployment's default, because the control plane's `dial`
/// takes no policy of its own, so it applies to every B-leg on an IMS deployment and not only to legs
/// into the IMS. A phone registered directly at this PBX would therefore also be handed those five
/// headers from a carrier's responses. Each is information about the call (who answered, how it is
/// charged, whether early media is authorised, the far side's access network), none is a credential,
/// and a deployment with an S-CSCF is one whose phones normally sit behind it. Losing them on every
/// IMS session is the worse trade.
///
/// Versioned `@1` because siphon-sip requires a version and refuses a name that collides with a
/// built-in. The rendered entry pins this behaviour: changing the list means a new version.
const ISC_HEADER_POLICY: &str = "ims-application-server@1";
/// What [`ISC_HEADER_POLICY`] extends.
const ISC_HEADER_POLICY_BASE: &str = HEADER_POLICY;
/// The headers [`ISC_HEADER_POLICY`] lets cross on a response, which the base would strip.
const ISC_RESPONSE_COPIED_HEADERS: &[&str] = &[
    "P-Asserted-Identity",
    "P-Charging-Vector",
    "P-Charging-Function-Addresses",
    "P-Early-Media",
    "P-Access-Network-Info",
];

/// How many contacts one extension may bind at once.
///
/// siphon-sip's default is unlimited. On a registrar reachable from the internet that is a slow leak
/// with a fan-out at the end of it: every source an extension's credential registers from adds a
/// binding, and a call to that extension then rings all of them. Three leaves room for the devices an
/// office extension really has — a desk phone, a softphone, a mobile client — and answers the fourth
/// `503` with `Retry-After` rather than growing.
const MAX_CONTACTS_PER_EXTENSION: u32 = 3;

/// The shortest registration interval siphon-sip grants, in seconds; shorter is answered `423`.
///
/// Without a floor a phone (or a script pointed at one) can ask for a one-second registration and have
/// the registrar agree, which turns one phone into a REGISTER flood that authenticates every time. One
/// minute is far below any phone's provisioned interval, so no real client ever meets it.
const MIN_EXPIRES_SECS: u32 = 60;

/// The longest registration interval siphon-sip grants unless [`Telephony::registration_max_expires`] says
/// otherwise, in seconds; a phone asking for longer is told this in the `200 OK` and refreshes by it.
///
/// It bounds how long a phone stays unreachable after siphon-sip loses its bindings. An in-memory registrar
/// loses all of them whenever siphon-sip restarts (an upgrade, a setting that needs a restart), and the phone
/// is not told: it keeps calling itself registered and is invisible until its next refresh. siphon-sip's
/// default of 7200 s, with phones commonly asking for 3600 s, made that up to an hour.
pub const DEFAULT_MAX_EXPIRES_SECS: u32 = 300;

/// What siphon-sip does with a binding once liveness declares it dead.
///
/// `local_only`: drop the binding and report it, which siphon-pbx reads as a `RegistrationChanged` on the
/// control plane. The default, `network_dereg`, additionally synthesises
/// a de-REGISTER toward a registrar of record, which this box is, and whose routing siphon-sip's own
/// readiness matrix records as needing a split P-CSCF/S-CSCF lab to validate. There is nothing upstream
/// of us to tell, so there is nothing to gain from the path we cannot test.
const LIVENESS_DEREG_MODE: &str = "local_only";

#[derive(Serialize)]
struct Document<'a> {
    listen: Listen<'a>,
    tls: TlsServer<'a>,
    domain: Domain<'a>,
    advertised_address: &'a str,
    script: Script<'a>,
    auth: Auth<'a>,
    registrar: Registrar,
    server: ServerIdentity<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registrant: Option<Registrant<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway: Option<Gateway<'a>>,
    control: Control<'a>,
    srs: Srs<'a>,
    media: Media<'a>,
    /// Absent unless this PBX is an IMS application server. See [`ISC_HEADER_POLICY`].
    #[serde(skip_serializing_if = "Option::is_none")]
    header_policies: Option<BTreeMap<&'static str, HeaderPolicy>>,
    b2bua: B2bua,
    session_timer: SessionTimer,
    tracing: Tracing<'a>,
    metrics: Metrics<'a>,
    /// Absent unless the deployment asked for JSON lines. See [`Log`].
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<Log>,
    /// Absent unless the deployment keeps call detail records. See [`CdrSettings`].
    #[serde(skip_serializing_if = "Option::is_none")]
    cdr: Option<Cdr<'a>>,
    /// Absent unless the deployment is an Arnacon endpoint. See [`ArnaconListener`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    app_clients: Vec<app_clients::AppClient<'a>>,
    admin: Admin<'a>,
    security: Security<'a>,
    extensions: Extensions,
}

/// The addon extensions siphon-sip loads. Only `http`, whose namespace the script uses to ask siphon-pbx
/// about subscriptions and third-party REGISTERs; siphon-sip injects it only when this points at a
/// loadable config file (`siphon-bin` `ext/http.rs`), so it is always rendered for the telephony stack.
#[derive(Serialize)]
struct Extensions {
    http: &'static str,
}

/// Outbound registrations: where siphon-sip reads the trunks it registers to.
///
/// An http source rather than this file's own `entries` list, so a trunk added, edited or deleted in
/// the UI is followed by a reconcile instead of needing a restart. Deliberately **no `entries`**
/// beside it: siphon-sip's reconcile owns only what it created, so an AoR a static entry already
/// holds is refused with a warning and left alone, which would leave the polled source inert and the
/// trunk stuck on the credentials the file was rendered with.
#[derive(Serialize)]
struct Registrant<'a> {
    backend: &'static str,
    http: RegistrantSource<'a>,
}

#[derive(Serialize)]
struct RegistrantSource<'a> {
    url: String,
    refresh_secs: u64,
    timeout_ms: u64,
    /// One trunk by `{aor}`, for the challenge to a restart's de-REGISTER; see
    /// [`Telephony::registrant_lookup_url`]. Absent without the registrar store.
    #[serde(skip_serializing_if = "Option::is_none")]
    lookup_url: Option<String>,
    /// The same shared token the registration ingest takes, so one secret serves every direction.
    auth_header: &'a str,
}

/// The networks siphon-sip exempts from its abuse controls: the TLS proxy's own, and every network a
/// trunk is configured at.
///
/// **Kept, narrowly, and for one reason that survives the PROXY protocol.** With the header carrying the
/// phone's address, a flood of bad digests through the proxy now scores against the phone that sent it,
/// and `failed_auth_ban` would ban that phone rather than the proxy — so the original reason for this
/// list is gone. What remains is `security.connection_limits`, which is **always on** (every field
/// defaults, `ConnectionLimiter` is installed unconditionally) and is checked twice: once in the accept
/// loop against the *connecting* address, which is still the proxy's, and again in the spawned task
/// against the client the header named, which releases the first. So the proxy holds a connection and a
/// handshake slot for as long as each PROXY header takes to read, on every phone's connection, and
/// `max_handshakes_per_source` is 32. Exempting it costs nothing — it is our own front, on a network
/// nothing else can join — and not exempting it puts a registration storm one burst away from refusals
/// nobody would think to look for.
///
/// What it deliberately does **not** cover any more is the private address space at large. It used to be
/// `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`, on the grounds that the proxy's own address was
/// somewhere in there — which also exempted every other host on any of those networks, for a decision
/// that was only ever about one container.
///
/// Not a substitute for the allowlist next to it: [`ProxyProtocol::from`] does not inherit this list,
/// because "exempt from abuse controls" must never imply "may claim to be any phone". That distinction
/// is now load-bearing rather than theoretical — the trunk networks are in this list and **not** in that
/// one, so a carrier is never scored and also never entitled to say which phone a request came from.
///
/// **Why a trunk is here at all.** It is the one peer that cannot clear its own score. A successful
/// digest resets a source's count, and a carrier never presents one: a trunk authenticated by address
/// has no credentials, and a registering trunk authenticates to *us*, not the other way round. So any
/// signal that ever scores a trunk accumulates with nothing to reset it, and the ban that follows costs
/// every inbound call for its duration — arriving, from the operator's side, as "the carrier stopped
/// sending us calls". A carrier is a peer the operator configured, so it is exempted the way the front
/// is, and for a stronger reason: a phone can clear itself, and a trunk cannot. Derived from
/// [`Telephony::trunk_networks`], which reads the trunks already stored rather than adding a list to
/// keep in step.
///
/// **What that costs, said plainly: a per-organisation setting now reaches a box-wide security control.**
/// A trunk is created through the authenticated API by a user of one organisation, and siphon-sip has a
/// single `security:` block, so whoever may add a trunk may put an address of their choosing in this
/// list. It grants no access on its own — a REGISTER still needs a digest and still has to match its own
/// AoR — but it does take the ban backstop off that one address, so credentials could be guessed at from
/// it without the source ever being banned. It is rendered anyway because the alternative was a carrier
/// that gets banned and takes every inbound call with it, and because the list is only as wide as the
/// trunks an operator can already see. Narrowing it is a question about who may configure a trunk, not
/// about this file.
///
/// This exempts a trunk from the whole filter, not the ban store alone, because siphon-sip has no
/// narrower control: `AutoBanStore::new` takes `trusted_cidrs` and nothing else, and the transport ACL's
/// own allow list cannot serve — it is whitelist-only (a non-empty one drops every source not in it) and
/// it is consulted *after* the ban check, so an entry there would not exempt anything. What a trunk
/// therefore also escapes is `rate_limit` and `scanner_block`, and both are acceptable on this peer: a
/// carrier is the one legitimate source that could ever approach the request ceiling, and it will never
/// send a scanner's `User-Agent`.
///
/// **What the exemption means for each guard below, now that there are guards.** The list is consulted
/// with whatever address the caller is being judged by, and on the TLS hop that is the phone's, because
/// the PROXY header has already replaced the proxy's at accept. So neither [`RateLimit`] nor
/// [`FailedAuthBan`] is disarmed by it: every phone is scored on its own address, and a banned phone's
/// next connection is refused in `admit_proxied_client`, which re-runs the ACL and the ban against the
/// client the header named while the proxy itself stays admitted. The exemption reaches exactly one
/// thing — the connection and handshake slots the proxy holds in the accept loop, where the address is
/// still its own — which is the whole reason it survives. It shields the front, never a phone behind it.
///
/// [`ApiBan`] is rendered when, and only when, the deployment carries a key, and its own documentation is
/// where the ordering between it and this list matters: `trusted_cidrs` is applied *inside* the poller, at
/// insert, so every address above is unbannable by the feed as well as unscored by the guards below.
///
/// [`Firewall`] is rendered when, and only when, the operator opted in ([`Telephony::kernel_firewall`]).
/// It needs `CAP_NET_ADMIN`, which the siphon-sip container holds only under the kernel-firewall compose
/// layer, and siphon-sip falls back to the userspace ACL when it cannot get it (it logs a warning and
/// carries on), which is the path every setting above already uses, [`ApiBan`] included. So the block is
/// an addition to the userspace bans and never a replacement: a source in the kernel set is also banned
/// in userspace, and the exemptions above apply to both because they are applied before a ban is raised.
#[derive(Serialize)]
struct Security<'a> {
    trusted_cidrs: Vec<&'a str>,
    rate_limit: RateLimit,
    scanner_block: ScannerBlock,
    failed_auth_ban: FailedAuthBan,
    /// Absent without a key, which is the whole of the difference: see [`Telephony::apiban_api_key`].
    #[serde(skip_serializing_if = "Option::is_none")]
    apiban: Option<ApiBan<'a>>,
    /// Absent unless the operator opted in: see [`Telephony::kernel_firewall`].
    #[serde(skip_serializing_if = "Option::is_none")]
    firewall: Option<Firewall>,
}

/// `security.firewall` — mirrors every ban into an nf_tables set the kernel drops from, before the packet
/// reaches siphon-sip's socket.
///
/// **Rendered empty, on purpose.** Every field has a default upstream (table `siphon`, sets `banned4` and
/// `banned6`, chain `input`, and siphon-sip owning the drop rules), and restating one pins this file to
/// today's name for no gain. An empty block is the whole of the opt-in.
///
/// **A reload cannot take it.** siphon-sip's `/admin/config/reload` applies `security.trusted_cidrs`,
/// `rate_limit`, `scanner_block`, `failed_auth_ban` and the parameters of an `apiban` block (read against
/// v1.22.2, `src/server/config_reload.rs`); `security.firewall` is in none of those groups, so turning it
/// on or off is reported as `restart_required` and `apply-telephony` restarts siphon-sip onto the file.
/// siphon-sip never deletes a table it finds, so turning it off leaves the `inet siphon` table in the
/// kernel until the namespace is recreated or an operator removes it.
#[derive(Serialize)]
struct Firewall {}

/// Per-source request ceiling. See [`RATE_LIMIT_WINDOW_SECS`].
///
/// **Interacts with teardown, and that is why the call bounds in this file are not optional.** A source
/// over the limit has its requests dropped in silence, and that includes its `BYE` and its `ACK` — so a
/// party that trips the limit mid-call leaves a dialog nothing is driving. [`SessionTimer`] and
/// `b2bua.max_call_duration_secs` are what recover it. The limit is set high enough that a phone or a
/// carrier never reaches it, so this is the scanner's case, not a subscriber's.
#[derive(Serialize)]
struct RateLimit {
    window_secs: u32,
    max_requests: u32,
    ban_duration_secs: u32,
}

#[derive(Serialize)]
struct ScannerBlock {
    user_agents: Vec<&'static str>,
}

/// Ban a source that keeps failing authentication. See [`FAILED_AUTH_BAN_THRESHOLD`].
///
/// `strong_signal_weight` (3) and `missing_credentials_weight` (0) are left at siphon-sip's defaults
/// rather than restated: 3 is what makes present-but-wrong credentials bite in four attempts, and 0 is
/// load-bearing — a REGISTER carrying no credentials is the RFC 3261 §22.2 opening leg of
/// challenge-response, so counting it would ban phones for behaving correctly.
///
/// **A carrier is never scored at all, and that is not a nicety.** It is the one peer that cannot clear
/// its own count: a successful digest is what resets a source, and a trunk never presents us with one —
/// authenticated by address it has no credentials, and registering it authenticates to *us*. So any
/// signal that ever reached a trunk would accumulate with nothing to reset it, every inbound call shares
/// that one address, and the ban would read from the outside as "the carrier stopped sending us calls".
/// Every configured trunk network is therefore in [`Security::trusted_cidrs`], derived from
/// [`Telephony::trunk_networks`].
///
/// One signal does reach this store from the transaction layer: a non-ACK INVITE server-transaction
/// timeout (Timer H) scores 1 against the originator. Timer H is armed only after a **non-2xx** final has
/// been sent, and since siphon-sip 1.11.0 an abandoned call gets one — a CANCEL for a call driven over the
/// control plane cancels it (upstream P24), so the caller is answered `487` instead of the call running on
/// to be answered `200 OK` at its voicemail step. So the abandoned-ring path does reach this store, and
/// what it takes is a caller that CANCELs and then never ACKs the `487`: [`FAILED_AUTH_BAN_THRESHOLD`] of
/// those from one address inside the window. A caller that CANCELs is by definition still there, and a
/// carrier is exempt through [`Security::trusted_cidrs`] anyway, so the reachable case is a phone whose
/// network drops on it ten times in the window — narrow, and no longer impossible, which is why it is
/// written down rather than argued away.
#[derive(Serialize)]
struct FailedAuthBan {
    threshold: u32,
    window_secs: u32,
    ban_duration_secs: u32,
    max_ban_duration_secs: u32,
}

/// `security.apiban` — the community blocklist poller, which answers the sources the guards above only
/// meet once. [`RateLimit`] and [`FailedAuthBan`] score a source on what it does here; this one refuses
/// addresses already known for doing it elsewhere, before the first request is parsed.
///
/// **Only the key is rendered.** `interval_secs` (300) and `ban_ttl_secs` (604800 — the interval after
/// which the feed itself releases an address) both carry a `serde` default upstream and are left at it,
/// because restating a default pins this file to today's number and buys nothing; `api_key` is the one
/// field with none, and so the one thing that has to come from the deployment.
///
/// **It works without `CAP_NET_ADMIN`, which the stock siphon-sip container does not have, and that is why
/// this is worth rendering at all.** The kernel set is an optimisation: siphon-sip's `build_transport_acl`
/// hands the poller an `Option` firewall handle and takes its `banned()` store into
/// `TransportAcl::with_apiban`, and the ACL's `is_allowed` consults that store for every source. Without
/// the capability a listed address is still refused — in userspace, on accept — rather than not refused.
/// The capability only moves the drop into the kernel (see [`Firewall`]) so the packets stop arriving, and it is not free:
/// the kernel drop is port-agnostic, so a listed address that also runs something we need would lose that
/// too, while the userspace refusal costs it only its SIP.
///
/// **A configured carrier can never be blocked by it.** `security.trusted_cidrs` is applied inside the
/// poller at insert, so a trusted address enters neither the userspace store nor the kernel set, and
/// every network a trunk is configured at is already in that list ([`Telephony::trunk_networks`]). That
/// ordering is what makes a third party's list safe to act on: the feed names scanners, not addresses
/// nobody legitimate could ever sit behind, and a carrier wrongly on it would otherwise take every
/// inbound call with it.
#[derive(Serialize)]
struct ApiBan<'a> {
    api_key: &'a str,
}

/// One operator-defined header policy (siphon-sip's `HeaderPolicyConfig`): a built-in preset to extend,
/// and a response direction with the headers it lets cross. No `request` key, so the base's request
/// direction is inherited verbatim. See [`ISC_HEADER_POLICY`].
#[derive(Serialize)]
struct HeaderPolicy {
    extends: &'static str,
    response: HeaderPolicyDirection,
}

/// One direction of a [`HeaderPolicy`] (siphon-sip's `DirectionConfig`). No `default`, which the base
/// supplies and siphon-sip refuses beside `extends`.
#[derive(Serialize)]
struct HeaderPolicyDirection {
    copy: &'static [&'static str],
}

/// B2BUA-wide settings. See [`HEADER_POLICY`] and [`MAX_CALL_DURATION_SECS`].
///
/// `accept_replaces` is deliberately left at its default (off), so an INVITE carrying `Replaces` is
/// declined `603` rather than taking over the dialog it names. It is the transferee half of attended
/// transfer, and it stays off because **enabling it without the accept built is worse than the
/// refusal**: with no Python `@b2bua.on_invite` handler the in-process takeover is skipped by design
/// (`invite.rs`'s gate excludes `CallAction::None`, which is exactly what a script-free deployment
/// yields), so the INVITE is handed to the control plane as an **ordinary new call** — the `603` stops
/// and nothing takes its place, which is a stranger's INVITE arriving as a call to route rather than a
/// transfer being refused.
///
/// **This is no longer the whole reason, and the rest of it is the one that decides.** siphon-sip
/// 1.13.0 does give a controller what it needs to perform the takeover itself: `StasisStart` carries a
/// `replaces` member naming the hosted dialog, and `TransferRequested` carries the same as
/// `replaces.local`. What it does not give is a way to reach the party that has to **stay** —
/// `replaces.local.bridged_with` is built from `call.bridge`, a control-plane bridge between two calls,
/// so it is `null` for an ordinary two-leg consultation call, which is the shape an attended transfer
/// always has. So the flag is turned on in the same release that can act on it and not before. See
/// `siphon_pbx_control::transfer::Unserved::AttendedTransfer`, and siphon-sip P19 for the gate itself.
///
/// **An IMS application server turns it on.** There the INVITE with `Replaces` is a conference focus
/// pulling in a party whose leg this PBX carries, sent by the S-CSCF, the only peer its listener has;
/// and from siphon-sip #693 the takeover runs on the script-free path (`accept_replaces` being the
/// admission), so the leg is taken over in siphon-sip with no controller verb and the call goes on.
#[derive(Serialize)]
struct B2bua {
    default_header_policy: &'static str,
    max_call_duration_secs: u32,
    /// On for an IMS application server alone: see the note above and
    /// `an_isc_application_server_lets_an_ims_party_take_over_a_leg_it_carries`.
    #[serde(skip_serializing_if = "Option::is_none")]
    accept_replaces: Option<bool>,
}

/// RFC 4028 session timers. Present at all because absent means off: siphon-sip holds this block as an
/// `Option` and negotiates no timer on any dialog when it is missing. See [`SESSION_EXPIRES_SECS`].
#[derive(Serialize)]
struct SessionTimer {
    enabled: bool,
    session_expires: u32,
    min_se: u32,
    refresher: &'static str,
}

#[derive(Serialize)]
struct Listen<'a> {
    udp: Vec<&'a str>,
    tcp: Vec<&'a str>,
    /// SIP over TLS, for the re-encrypted hop from the TLS-terminating proxy. Its address is
    /// [`Telephony::tls_listen`]; see [`TlsListener`] for what else it carries.
    tls: Vec<TlsListener<'a>>,
    /// SIP over WebSocket from a browser, through the proxy; see [`WebSocketListener`].
    ws: Vec<WebSocketListener<'a>>,
}

/// siphon-sip's WebSocket listener, in the extended form for the same reason [`TlsListener`] is: it takes
/// the PROXY protocol, from the same networks and for the same reasons, so a browser's SIP carries the
/// browser's own address and not the proxy's. A connection from outside `proxy_protocol.from`, and one
/// from inside it that does not begin with a header, is dropped at accept, so nothing reaches this
/// listener except through the proxy that vouches for it.
#[derive(Serialize)]
struct WebSocketListener<'a> {
    address: &'a str,
    proxy_protocol: ProxyProtocol<'a>,
}

/// siphon-sip's TLS listener, in the extended form, because it takes the PROXY protocol.
///
/// The proxy terminates the phone's TLS and opens its own connection here, so without this the source of
/// every phone's SIP is the proxy: `failed_auth_ban` scores the proxy rather than the phone flooding it,
/// NAT return-routing writes the proxy into `received=`/`rport=`, a media source hint names the proxy
/// (see [`PHONE_GATE`]), and the capture and the CDR record one address for every subscriber. The header
/// carries the phone's own endpoints ahead of this hop's ClientHello, in cleartext, so siphon-sip reads
/// them before the handshake and no hop carries cleartext SIP.
///
/// It also closes the listener to everything else, which is all it was ever for. A connection from
/// outside `proxy_protocol.from`, and one from inside it that does not begin with a header, are both
/// dropped at accept, and neither scores a ban — siphon-sip's deliberate choice, since a second front
/// nobody listed is likelier than an attack and banning your own ingress is the worse outage.
///
/// **The Teams listener is the other shape of this entry** ([`TeamsSbc`]): no `proxy_protocol`, because
/// Microsoft connects to it directly and its own address is the one that has to be judged, and an
/// `advertise` of the SBC FQDN with its port, because that FQDN is what Microsoft expects in every header
/// this listener writes. siphon-sip takes the port in `advertise` from 1.15.0 on
/// (`config::listen::AdvertisedAddress`); before that it set the host only.
#[derive(Serialize)]
struct TlsListener<'a> {
    address: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    advertise: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxy_protocol: Option<ProxyProtocol<'a>>,
}

/// Who may assert a phone's address on the hop: mandatory, no default, and no inheritance from
/// `security.trusted_cidrs`. A PROXY header lets its sender claim to be **any** address, including one
/// the abuse controls exempt, so this list is the security control and it names the front alone.
#[derive(Serialize)]
struct ProxyProtocol<'a> {
    from: Vec<&'a str>,
}

/// The certificate `listen.tls` presents. siphon-sip reads both as file paths. See [`TLS_CERTIFICATE`].
///
/// Without Teams the default is the internal certificate, and it is the only one.
///
/// **A Teams SBC makes its own certificate the default**, served to every client whose server name matches
/// no entry in `certificates` and to every client that sends none. A Microsoft proxy that connected without
/// SNI would otherwise be shown the internal self-signed certificate and fail the handshake, and nothing on
/// a loopback test can say whether Microsoft always sends one. The only other client of the default is the
/// proxy's re-encrypted hop to the internal listener, and that hop skips verifying what it is shown
/// (`tls_insecure_skip_verify` in `deploy/caddy/Caddyfile`), so which certificate it gets changes nothing.
/// The internal certificate is therefore not rendered at all on an SBC; no entry is kept for whatever name
/// the hop sends, because nothing would read it.
///
/// The SNI entry for the FQDN and every subdomain of it stays beside the default, so the names Microsoft
/// does send select the SBC certificate explicitly rather than by falling through. The same pair is the
/// client certificate siphon-sip presents when Microsoft's proxy asks for one on an outbound connection.
/// **That client certificate is global** in siphon-sip: a TLS trunk that asks for one is shown the SBC
/// certificate too. No such trunk is configured through this PBX, and a trunk that did ask would otherwise
/// be shown nothing.
#[derive(Serialize)]
struct TlsServer<'a> {
    certificate: &'a str,
    private_key: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    certificates: Vec<SniCertificate<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_certificate: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_private_key: Option<&'a str>,
    /// The authorities an outbound connection siphon-sip verifies has to chain to. `verify_server` itself is
    /// not rendered here: siphon-sip's default (off) stays for every connection, and the Teams legs and probes
    /// turn it on for themselves.
    #[serde(skip_serializing_if = "Option::is_none")]
    server_ca: Option<&'a str>,
}

/// A certificate selected by the server name a client sends (siphon-sip's `SniCertificate`). A name of
/// the form `*.<base>` matches exactly one label, as RFC 6125 section 6.4.3 says, so the base itself is
/// named beside it: Microsoft's OPTIONS and the carrier trunk use the base, and every customer's derived
/// trunk uses a subdomain of it.
#[derive(Serialize)]
struct SniCertificate<'a> {
    server_names: Vec<String>,
    certificate: &'a str,
    private_key: &'a str,
}

#[derive(Serialize)]
struct Domain<'a> {
    local: Vec<&'a str>,
}

#[derive(Serialize)]
struct Script<'a> {
    path: &'a str,
}

#[derive(Serialize)]
struct Auth<'a> {
    backend: &'static str,
    algorithms: &'a [&'static str],
    database: Database<'a>,
}

#[derive(Serialize)]
struct Database<'a> {
    url: &'a str,
    query: &'static str,
    ha1: bool,
    cache_ttl_secs: u64,
    identity_column: &'static str,
    expires_column: &'static str,
}

/// The registrar. The store is in memory unless the deployment names a Redis or Valkey for it
/// ([`RegistrarStore`]): siphon-pbx keeps the registration state it cares about itself, read over the
/// control plane, so the store is only ever what lets a node come back with its bindings. Everything else
/// here is the hardening siphon-sip's own defaults leave off for the benefit of IMS and single-device
/// deployments, neither of which this is.
///
/// See [`MAX_CONTACTS_PER_EXTENSION`], [`MIN_EXPIRES_SECS`], [`DEFAULT_MAX_EXPIRES_SECS`] and [`RegistrarLiveness`].
#[derive(Serialize)]
struct Registrar {
    backend: &'static str,
    /// Absent for the in-memory store, so a node without one renders the file it always did.
    #[serde(skip_serializing_if = "Option::is_none")]
    redis: Option<RegistrarRedis>,
    max_contacts: u32,
    min_expires: u32,
    max_expires: u32,
    /// Refuse (403) a REGISTER whose AoR is not the extension that authenticated.
    ///
    /// siphon-sip defaults this off, which on a multi-tenant registrar means any phone holding one
    /// valid credential can bind a contact under another extension's AoR and be rung in its place, or
    /// clear that extension's bindings outright. The default exists for IMS, where the public identity
    /// deliberately differs from the private one; here the two are the same by construction — the
    /// `sip_credentials` view is keyed on the extension number and the SIP domain, and that is exactly
    /// the AoR a phone registers under.
    enforce_auth_aor_match: bool,
    liveness: RegistrarLiveness,
}

/// `registrar.redis`: where the bindings are written through to and restored from. See [`RegistrarStore`]
/// for why every key is under the node's own prefix and why the runtime never reads the server.
#[derive(Serialize)]
struct RegistrarRedis {
    /// The URL with the password and the Sentinel password spliced in, percent-encoded. A literal and not
    /// a `${VAR}`, for the reason [`AdminAuth`] gives: an unset variable expands to nothing, and siphon-sip
    /// would then connect without authenticating and fail every write in a log nobody reads.
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tls: Option<RegistrarRedisTls>,
    key_prefix: String,
    presence_key_prefix: String,
    // `registrant_key_prefix` (siphon-sip 1.18.0) is deliberately NOT rendered. Its records are keyed
    // `{prefix}{instance_id}:{aor}` and the restart clean-up scans `{prefix}*:{aor}` to see whether another
    // node's record already holds a contact before it sends an `Expires: 0`. A per-node prefix would blind
    // that check and let one node clear a binding a second node has since made. The instance id is the
    // node id, so nodes on one store are already told apart, and the default `siphon:registrant:` sits
    // apart from the per-node `siphon:reg:` prefix above, which siphon-sip requires.
    /// Zero: lookups read this node's memory only. See [`RegistrarStore`].
    read_through_ttl_ms: u64,
}

#[derive(Serialize)]
struct RegistrarRedisTls {
    ca_file: String,
}

/// The `registrar.redis` block `store` renders as, for the node `node`: checked, with its secrets spliced
/// into the URL.
fn registrar_redis(
    store: &RegistrarStore,
    node: &crate::instances::NodeId,
) -> Result<RegistrarRedis, RenderError> {
    let scheme = check_redis_url(&store.url).map_err(|reason| RenderError::RedisUrl { reason })?;
    if store.sentinel_password.is_some() && !scheme.is_sentinel() {
        return Err(RenderError::RedisSetting {
            reason: "a Sentinel password needs a redis+sentinel:// or rediss+sentinel:// URL",
        });
    }
    if store.ca_file.is_some() && !scheme.is_tls() {
        return Err(RenderError::RedisSetting {
            reason: "a CA file needs a rediss:// or rediss+sentinel:// URL",
        });
    }
    let empty = |secret: &Option<String>| secret.as_deref().is_some_and(str::is_empty);
    if empty(&store.password) || empty(&store.sentinel_password) {
        return Err(RenderError::RedisSetting {
            reason: "a password file is empty",
        });
    }
    if store
        .ca_file
        .as_deref()
        .is_some_and(|path| path.is_empty() || path.contains("${"))
    {
        return Err(RenderError::RedisSetting {
            reason: "the CA file's path is empty or contains \"${\"",
        });
    }
    // The scheme is checked above, so the separator is there. The password goes in as userinfo with no
    // user, which is how both a single server and a Sentinel set take it.
    let mut url = store.url.clone();
    if let (Some(password), Some(at)) = (&store.password, url.find("://")) {
        url.insert_str(
            at + "://".len(),
            &format!(":{}@", crate::totp::percent_encoded(password)),
        );
    }
    if let Some(password) = &store.sentinel_password {
        let separator = if url.contains('?') { '&' } else { '?' };
        url.push_str(&format!(
            "{separator}sentinel_password={}",
            crate::totp::percent_encoded(password)
        ));
    }
    Ok(RegistrarRedis {
        url,
        tls: store
            .ca_file
            .clone()
            .map(|ca_file| RegistrarRedisTls { ca_file }),
        key_prefix: format!("{REGISTRAR_KEY_PREFIX}{node}:"),
        presence_key_prefix: format!("{PRESENCE_KEY_PREFIX}{node}:"),
        read_through_ttl_ms: 0,
    })
}

/// The name the registrar store's CA bundle is copied into siphon-sip's configuration directory under:
/// [`REDIS_CA_FILE_PREFIX`] and the first 16 hex digits of the bundle's SHA-256.
///
/// Named after its content because siphon-sip reads the CA when it loads its configuration and never
/// again, and siphon-pbx restarts siphon-sip only when the rendered file changes. A fixed name would let
/// a rotated CA sit on disk while siphon-sip kept verifying against the old one, until the server's
/// certificate changed and every write failed. A new bundle is a new path in the file, so it is applied.
pub fn redis_ca_file_name(pem: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, pem);
    let hex = crate::password::to_hex(digest.as_ref());
    format!("{REDIS_CA_FILE_PREFIX}{}.pem", &hex[..16])
}

/// What every copy of the registrar store's CA bundle is named from; see [`redis_ca_file_name`].
pub const REDIS_CA_FILE_PREFIX: &str = "redis-ca-";

/// siphon-sip's own default prefixes, with the node id appended to each, so a key of one node is never one
/// another node restores.
const REGISTRAR_KEY_PREFIX: &str = "siphon:reg:";
const PRESENCE_KEY_PREFIX: &str = "siphon:presence:";

/// Deregister a binding when the connection it arrived on closes (RFC 5626 §4.2.2 flow failure).
///
/// Off in siphon-sip. On here because a binding whose connection is gone is a binding that cannot
/// receive a call: a phone reaches this box through a TLS proxy and is rung back down the very
/// connection it registered on, so once that connection dies there is no second route to it. Left
/// registered, the extension is advertised as reachable for up to its full `Expires` and every call to
/// it is sent into nothing; deregistered, siphon-pbx reports it offline and a flow takes its unavailable
/// port.
///
/// The same switch also arms siphon-sip's IPsec idle sweep, whose eligibility is by kernel XFRM SA
/// match. There are no SAs here, so it finds nothing to probe. See [`LIVENESS_DEREG_MODE`].
#[derive(Serialize)]
struct RegistrarLiveness {
    enabled: bool,
    dereg_mode: &'static str,
}

/// What this product calls itself on the wire. A carrier and a phone both read it, and it is the PBX
/// they are talking to, not the SIP stack inside it. The third field, which nothing on the wire reads
/// and the media engine does, is the node id ([`Telephony::node_id`]).
#[derive(Serialize)]
struct ServerIdentity<'a> {
    server_header: &'a str,
    user_agent_header: &'a str,
    instance_id: &'a str,
}

/// Where siphon-sip reads the carriers a call may be placed out through. An http source rather than
/// this file, so adding or changing a trunk applies on the next poll instead of needing a restart.
#[derive(Serialize)]
struct Gateway<'a> {
    backend: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<GatewaySource<'a>>,
    /// Static groups, which the http source's reconcile never touches: the ones a gateway row cannot
    /// describe. Empty renders no key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    groups: Vec<GatewayGroup<'a>>,
}

/// Meta's SIP host as a static gateway group: `session_modification: barred` because Meta fails a call on
/// any re-INVITE or UPDATE, and no probe because its edge does not answer OPTIONS, so probing would only
/// flap the destination down.
#[derive(Serialize)]
struct GatewayGroup<'a> {
    name: &'static str,
    algorithm: &'static str,
    session_modification: &'static str,
    probe: GatewayProbe,
    source_networks: &'a [String],
    destinations: Vec<GatewayDestination>,
}

#[derive(Serialize)]
struct GatewayProbe {
    enabled: bool,
}

#[derive(Serialize)]
struct GatewayDestination {
    uri: String,
}

#[derive(Serialize)]
struct GatewaySource<'a> {
    url: String,
    refresh_secs: u64,
    timeout_ms: u64,
    /// The same shared token the registration ingest takes, so one secret serves both directions.
    auth_header: &'a str,
}

#[derive(Serialize)]
struct Control<'a> {
    listen: &'a str,
    apps: Vec<ControlApp<'a>>,
    inbound: Inbound<'a>,
    limits: ControlLimits,
}

/// The control-plane event class that carries registered extensions' dialog state.
///
/// siphon-sip's own name for it. It reads the same as the SIP event package a phone subscribes to
/// (`dialog_info::EVENT_PACKAGE`) and is deliberately a separate constant: one is a class on the control
/// rail and the other is an `Event` header on the wire, and a release could rename either without the
/// other. Nothing may be rendered here that siphon-sip does not publish — it refuses an unknown class at
/// config load, so a typo is a stack that never takes a call.
const DIALOG_EVENT_CLASS: &str = "dialog";

/// The control-plane event class that carries the bindings siphon-sip's registrar holds
/// (`RegistrationChanged`), and that entitles the app to read them all with the `registrations` verb.
/// This is where siphon-pbx learns which phones are registered on this node, and from where: each
/// binding's `received` source is what ties an outbound call to the phone that placed it.
const REGISTRATION_EVENT_CLASS: &str = "registration";

/// The control-plane event class that carries the state of the REGISTERs siphon-sip sends upstream
/// (`RegistrantChanged`): whether each registering trunk is registered with its carrier. It entitles the
/// app to the `outbound_registrations` verb.
const OUTBOUND_REGISTRATION_EVENT_CLASS: &str = "outbound_registration";

#[derive(Serialize)]
struct ControlApp<'a> {
    name: &'a str,
    token: &'a str,
    per_call_connect: bool,
    on_lost: &'static str,
    /// The application-level event classes this app is pushed — events about the deployment rather than
    /// about a call it owns. Opt-in and empty by default upstream, and siphon-sip refuses a class it does
    /// not publish at config load, so an unknown name here is a stack that does not start.
    ///
    /// **`dialog` has a side effect on the wire, which is why it is not set speculatively.** With it,
    /// siphon-sip adds its own Record-Route to a relayed or forked INVITE that involves a registered
    /// address-of-record, whether or not a script asked for one — that is how the BYE comes back to it,
    /// and it is what lets it report a dialog ending. RFC 3261 section 16.6 step 4 allows exactly this,
    /// and the entry it adds carries a parameter siphon-sip routes on itself, so nothing else has to
    /// handle the in-dialog requests. It is still a change to what leaves the box, so it is rendered only
    /// because this release serves the busy lamp that needs it.
    events: Vec<&'static str>,
}

/// siphon-sip's recording server (SIPREC, RFC 7866), always on and always owned by this app.
///
/// **On for every deployment, because the decision is per organisation and is ours.** Every recording
/// session is offered to the control app (`app`) before it is answered, and siphon-pbx refuses one unless
/// an organisation its domain or a participant's number names has SIPREC on and lists the source (`siprec::attribute`).
/// A deployment where nobody has switched it on answers every session 404 or 403, as it should.
///
/// **`backend: none`** because siphon-pbx stores each recording itself, from the session's events. The
/// built-in backends run after the session's channel has ended, so `file` would put a `metadata.json` with
/// the participants' addresses back into a session directory siphon-pbx has already imported and removed.
#[derive(Serialize)]
struct Srs<'a> {
    enabled: bool,
    app: &'a str,
    recording_dir: &'a str,
    backend: &'static str,
}

#[derive(Serialize)]
struct Inbound<'a> {
    app: &'a str,
    mode: &'static str,
}

#[derive(Serialize)]
struct ControlLimits {
    reattach_grace_secs: u64,
    handoff_deadline_ms: u64,
}

#[derive(Serialize)]
struct Media<'a> {
    backend: &'static str,
    siphon_rtp: Engine<'a>,
    /// Delete the media sessions the engine still holds for calls this siphon-sip no longer has, once,
    /// at startup.
    ///
    /// siphon-sip is restarted whenever a setting that needs it changes — a listener, the internal TLS
    /// certificate, a trunk that has to be re-rendered — while siphon-rtp keeps running and keeps
    /// relaying. Those calls are dead the moment siphon-sip loses its dialogs, but their RTP port pairs
    /// and recordings are held until something removes them, and nothing else does: the engine's own
    /// media timeout only fires for a stream that went quiet, and a bridged relay that is still being
    /// fed by one side never does.
    ///
    /// Off in siphon-sip because of rtpengine, whose enumeration is unscoped and would hand back another
    /// node's live calls. The native engine scopes it to the controller identity instead, so the reap
    /// can only ever reach calls this node created — which is what makes a stable, per-node
    /// [`Telephony::node_id`] a prerequisite rather than a nicety.
    reap_orphans_at_startup: bool,
    profiles: BTreeMap<&'static str, MediaProfile>,
}

#[derive(Serialize)]
struct Engine<'a> {
    address: &'a str,
    control_secret: &'a str,
    timeout_ms: u64,
}

/// A user-defined media profile: siphon-sip applies the `offer` flags to an incoming offer and the
/// `answer` flags to the SDP it returns.
///
/// **One profile describes both legs of an anchored call, and its two halves do not describe the same
/// party.** For a dial siphon-sip builds the engine's `offer` from the `offer` half and its `answer`
/// from the `answer` half, and the engine reads each half against a different leg:
///
/// - the `offer` half's SDP settings (`transport_protocol`, `ice`, `dtls`, `replace`) shape what the
///   **dialled** party is offered, while its [`NgFlags::received_from`] gates and aims the **caller's**
///   leg — the offer is the caller's, so the address it was received from is the caller's;
/// - the `answer` half's SDP settings shape what the **caller** is answered with, and its
///   `received_from` gates and aims the **dialled** party's leg.
///
/// The gate *policy* (`flags`, so `symmetric`) is the exception: the engine takes it from the `answer`
/// half alone and applies it to both legs, so it cannot be set for one party only. Writing the two
/// halves as copies of each other therefore describes one party twice and the other never, which is
/// exactly how a call out from a NAT'd phone came to carry no audio at all.
///
/// **An anchored answer maps the other way round, and there is no second party to describe.** A dial is
/// two legs and an anchored answer is one — the caller, with the engine itself as the far side — and
/// siphon-sip reads the **`answer`** half for it: `answer_first_prepare` (siphon-sip v1.11.0,
/// `src/dispatcher/b2bua/handover.rs`) takes `entry.answer.clone()` and fills its `received_from` from
/// the A-leg's own source address, which the verb read off that leg's transport. The `offer` half is not
/// read at all on that path. So the same field means "the caller" on the `offer` half of a dial and on
/// the `answer` half of an anchor, and writing it into the half whose *name* matches the verb would put
/// it on the party that is not there.
///
/// `flags` needs no such care on an anchored leg, and could not help it anyway: siphon-rtp builds a
/// single-leg call's ingress gate as `SourceFilter::Exact` unconditionally (0.9.x,
/// `crates/siphon-rtp-engine/src/engine/promote.rs`), so `symmetric` is not consulted there. The source
/// hint is the only thing that moves that gate, which is why it is the only thing set.
#[derive(Serialize, Clone)]
struct MediaProfile {
    offer: NgFlags,
    answer: NgFlags,
}

/// The subset of siphon-sip's NG flags the anchor profile sets. Every other flag keeps siphon-sip's
/// default, so `transport_protocol` is deliberately left unset: the leg mirrors whatever the phone
/// offered, and an SDES-SRTP phone keeps SRTP instead of being downgraded to plaintext RTP.
#[derive(Serialize, Clone)]
struct NgFlags {
    /// `auto` makes the half WebRTC toward a contact that registered over WebSocket and leaves it as
    /// written toward every other, which is how one ring reaches a browser and a desk phone of the same
    /// address-of-record with one profile (siphon-sip's `webrtc: auto`). `None` is a half that is always
    /// as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    webrtc: Option<&'static str>,
    ice: &'static str,
    /// `None` leaves the role to the media engine, which is what a browser leg wants: the engine takes
    /// `active` when it answers a browser's `actpass` (RFC 5763 §5) and offers `actpass` itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    dtls: Option<&'static str>,
    replace: Vec<&'static str>,
    /// The transport the rewritten SDP offers. `None` leaves whatever the other side asked for, which
    /// is what a single anchored leg wants; a bridged pair names it, so each side gets what it takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    transport_protocol: Option<&'static str>,
    /// siphon-sip's `rtcp_mux` directives for the leg. A browser requires RTP/RTCP multiplexing
    /// (RFC 9429 §4.1.1), so its half says `require`; every other leg leaves it unset.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rtcp_mux: Vec<&'static str>,
    /// Codec selection and transcoding for the leg. Unset except on a browser's, which is always Opus.
    #[serde(skip_serializing_if = "CodecFlags::is_empty")]
    codec: CodecFlags,
    /// Source-gate flags for the call. Empty keeps siphon-rtp's default gate, which accepts media only
    /// from the address the SDP signalled. See [`PHONE_GATE`].
    ///
    /// Read from the `answer` half only, and applied to **both** legs — see [`MediaProfile`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    flags: Vec<&'static str>,
    /// Carry the address siphon-sip saw a party's signalling arrive from to the media engine, as
    /// rtpengine's `received-from`, to gate and aim that party's leg.
    ///
    /// **Which party depends on the half this sits in**, and it is not the half's own party: on the
    /// `offer` half it is the caller's address, on the `answer` half the dialled party's — on a dial. On
    /// an anchored answer there is only the caller, and the `answer` half is the half that carries it.
    /// See [`MediaProfile`] and [`PHONE_RECEIVED_FROM`].
    #[serde(skip_serializing_if = "is_false")]
    received_from: bool,
    /// Suppress steady background noise on the leg's uplink before anything else reads it.
    #[serde(skip_serializing_if = "is_false")]
    noise_suppression: bool,
    /// Cancel this side's own audio coming back through the caller's handset. Not optional under
    /// `ws_barge_in`: echo of speech is speech to any detector, so without it a loudspeaker endpoint
    /// interrupts the bot with the bot.
    #[serde(skip_serializing_if = "is_false")]
    echo_cancellation: bool,
    /// Report the caller's speech edges to the WebSocket peer, so the bot's turn taking is the engine's
    /// and the bot needs no detector of its own.
    #[serde(skip_serializing_if = "is_false")]
    ws_vad: bool,
    /// Flush what is queued for playout the instant the caller talks over it, with no round trip to the
    /// bot. Implies `ws_vad`.
    #[serde(skip_serializing_if = "is_false")]
    ws_barge_in: bool,
    /// Which detector decides: `energy` answers "is something loud here", `neural` answers "is what is
    /// here speech". On a telephone leg the first fires on hum, breathing and a door.
    #[serde(skip_serializing_if = "Option::is_none")]
    ws_vad_engine: Option<&'static str>,
    /// How long the uplink must read as speech before the start edge fires, so one transient does not
    /// cut the bot off.
    #[serde(skip_serializing_if = "Option::is_none")]
    ws_vad_min_speech_ms: Option<u32>,
    /// The rate the WebSocket wire runs at, in both directions, whatever the leg's codec is.
    #[serde(skip_serializing_if = "Option::is_none")]
    ws_sample_rate: Option<u32>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// siphon-sip's per-half `codec` block, the subset a browser leg uses. Both lists are read by siphon-rtp as
/// rtpengine's `codec-offer-X` (a whitelist that also sets the order, telephone-event kept) and
/// `codec-transcode-X` (add X to the offer, transcoding when the far side selects it).
#[derive(Serialize, PartialEq, Eq, Clone)]
struct CodecFlags {
    /// The only codecs the SDP this half shapes carries, in preference order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    offer: Vec<&'static str>,
    /// Codecs added to the offer even when the offerer did not list them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    transcode: Vec<&'static str>,
}

impl CodecFlags {
    const NONE: Self = Self {
        offer: Vec::new(),
        transcode: Vec::new(),
    };

    fn is_empty(&self) -> bool {
        *self == Self::NONE
    }
}

/// What the WebSocket wire runs at when a bot has the leg. See [`VOICE_BOT_PROFILE`].
pub(crate) const BOT_WIRE_RATE: u32 = 16_000;

/// The leading run of speech that fires the start edge, in milliseconds. Long enough to swallow a
/// cough, a door or one burst of echo; short enough that a caller interrupting is still heard at once.
pub(crate) const BOT_MIN_SPEECH_MS: u32 = 100;

/// The source gate a leg toward one of the organisation's own phones is dialled with.
///
/// A desk phone behind NAT answers with its LAN address in `c=`, then sends its media from its NAT's
/// public binding. Under the default gate those two never match: the relay drops the phone's audio
/// instead of forwarding it, and keeps sending the other party's audio to the private address, where
/// it goes nowhere. Both directions are silent while the call itself looks healthy. `symmetric` lets
/// the relay latch onto wherever the phone's media actually comes from.
///
/// It is the weakest of siphon-rtp's gates, so it is set on this profile only: a trunk signals a
/// routable address and keeps the strict gate.
///
/// **It cannot be set for one party alone.** siphon-rtp reads the gate policy from the `answer` half of
/// the profile and installs it on both legs of the call ([`MediaProfile`]), so putting it on a profile
/// whose dialled party is a carrier would open the carrier's gate as well. That is why a call out from a
/// phone reaches for the source hint instead — see [`PHONE_TO_TRUNK_PROFILE`].
///
/// It is kept **beside** [`PHONE_RECEIVED_FROM`] rather than replaced by it, deliberately: see there.
const PHONE_GATE: &str = "symmetric";

/// Whether a phone's own leg carries `received-from`: the address siphon-sip saw that phone's
/// signalling arrive from. Set on the half of the profile that faces the phone, whichever that is —
/// the `answer` half when the phone is the party being dialled, the `offer` half when the phone is the
/// caller and a carrier is being dialled ([`PHONE_TO_TRUNK_PROFILE`]), and the `answer` half again when
/// the phone is the caller and nobody is being dialled at all ([`PHONE_ANCHOR_PROFILE`]).
///
/// Worth carrying now that the hop prepends the phone's real address (see [`TlsListener`]); before that
/// the hint was the proxy's own, which is no phone's media source and a worse guess than the private one.
/// siphon-rtp uses it for two things, and only the first is taken here:
///
/// - **Where the relay aims before that phone's first packet.** A phone's `c=` is its LAN address, so the
///   opening destination used to be unroutable and the other party's audio went nowhere for the whole
///   pre-latch window (~400 ms at 20 ms ptime). With the hint it aims at `(the phone's public address,
///   the signalled port)` and the latch corrects the port on the first accepted packet.
/// - **The ingress gate.** Without [`PHONE_GATE`] the hint would gate the leg to `Exact(that address)` —
///   the port is never gated, so a NAT rebinding one is still fine — which is the gate siphon-rtp's own
///   security notes recommend over `symmetric`, and it closes off-path media injection on the one leg
///   that has it open.
///
/// **`symmetric` stays for now.** Dropping it takes the gate from "any source" to "exactly the address
/// this phone's SIP came from", and a phone whose media leaves a different public address than its
/// signalling — a dual-uplink site, a carrier NAT pool that picks per flow — would go silent with every
/// counter reading healthy. Nothing on a loopback stack can prove that does not happen; one live call
/// from a NATed phone can, and that is the order to do it in. The hint costs nothing while the gate is
/// open: it can only change where the relay aims before the latch takes over, never what it accepts.
///
/// **On [`PHONE_TO_TRUNK_PROFILE`] there is no `symmetric`, so there the hint *is* the gate** — and that
/// is the point rather than a compromise. The alternative on that profile is not a looser gate but no
/// audio at all: the caller's leg is gated on the private address the phone signalled, which matches
/// nothing it will ever send. A phone whose media leaves a different public address than its signalling
/// is no worse off than it already is, and every other phone starts being heard.
///
/// **On [`PHONE_ANCHOR_PROFILE`] the hint is the gate too, and there it is not even a choice:** siphon-rtp
/// builds a single-leg call's gate as `Exact` whatever `flags` says, so the hint is the only thing that can
/// move it off the address the phone signalled.
const PHONE_RECEIVED_FROM: bool = true;

impl NgFlags {
    /// ICE and DTLS stripped, and every WebSocket-bridge and DSP knob off.
    ///
    /// A profile that wants one of those knobs writes it out and the rest take this, so a knob added to
    /// the type cannot arrive switched on where nobody asked for it — which for a canceller or a
    /// detector would change what every existing leg sounds like.
    const QUIET: Self = Self {
        webrtc: None,
        ice: "remove",
        dtls: Some("off"),
        replace: Vec::new(),
        transport_protocol: None,
        rtcp_mux: Vec::new(),
        codec: CodecFlags::NONE,
        flags: Vec::new(),
        received_from: false,
        noise_suppression: false,
        echo_cancellation: false,
        ws_vad: false,
        ws_barge_in: false,
        ws_vad_engine: None,
        ws_vad_min_speech_ms: None,
        ws_sample_rate: None,
    };
}

/// The plain single-leg anchor: strip ICE and DTLS (a SIP desk phone offers neither) and let siphon-rtp
/// own the o= line, on both directions.
///
/// `caller_source_hint` names the party it governs rather than the half it is written into, as
/// [`bridged_profile`]'s two do — but here there is only one party, and for an anchored answer the half
/// siphon-sip reads for it is the `answer` half ([`MediaProfile`]). The `offer` half is deliberately left
/// without it: nothing on the anchored path reads that half, and a call that grows a second party later
/// (a bridge onto the anchor) would have it face that party instead of this one, so writing it there would
/// be a hint aimed at whoever turns up. See [`ANCHOR_PROFILE`], [`PHONE_ANCHOR_PROFILE`],
/// [`PHONE_RECEIVED_FROM`].
fn anchor_profile(caller_source_hint: bool) -> MediaProfile {
    let flags = move |received_from: bool| NgFlags {
        replace: vec!["origin"],
        received_from,
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: flags(false),
        answer: flags(caller_source_hint),
    }
}

/// The single leg a voice bot has taken over. See [`VOICE_BOT_PROFILE`] for why each knob is here.
///
/// Built like [`anchor_profile`] and for the same reasons, because it *is* an anchored single leg — the
/// difference is only that the engine's far side is a WebSocket rather than the engine itself. So the
/// caller source hint goes on the `answer` half alone, and whether it is taken is decided per call by who
/// the caller is: see [`VOICE_BOT_PROFILE`] and [`PHONE_VOICE_BOT_PROFILE`].
fn voice_bot_profile(caller_source_hint: bool) -> MediaProfile {
    let flags = move |received_from: bool| NgFlags {
        replace: vec!["origin"],
        received_from,
        // **Unlike an anchored prompt leg, a takeover's gate really is the profile's.** The note on
        // [`PHONE_RECEIVED_FROM`] — that a single-leg call is gated `Exact` whatever `flags` says — is
        // about the *locally* answered leg, which is gated by a different path. A `ws_uri` takeover is
        // wired by `answer_local`'s takeover arm, which computes its gate as
        // `bridge_source_filter(profile, ..)`, and that returns `SourceFilter::Any` for `symmetric`
        // (siphon-rtp 0.9.x, `engine/negotiate.rs`). So this flag is load-bearing here, and taking it out
        // narrows the gate to the hint's address — which is silence for any phone whose media leaves a
        // different public address than its signalling. The live proof is the NAT step in the telephony
        // e2e: the caller's media arrives from an address its own SDP never names, and the bot has to
        // receive it.
        flags: vec![PHONE_GATE],
        noise_suppression: true,
        echo_cancellation: true,
        ws_vad: true,
        ws_barge_in: true,
        ws_vad_engine: Some("neural"),
        ws_vad_min_speech_ms: Some(BOT_MIN_SPEECH_MS),
        ws_sample_rate: Some(BOT_WIRE_RATE),
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: flags(false),
        answer: flags(caller_source_hint),
    }
}

/// The single leg a voice bot has taken over, for a bot whose own media setting is not `engine_turns`.
///
/// `engine_turns` stays [`voice_bot_profile`], untouched, so the profiles every existing bot is answered
/// with render byte for byte as they did. The other two keep everything that decides whether the bot is
/// **heard at all** — the source hint on the `answer` half, the `symmetric` gate a takeover reads off the
/// profile, `replace: origin` and the 16 kHz wire — and differ only in the processing on the uplink:
///
///   * `bot_turns`: echo cancellation stays (it is the line's job: a handset or a carrier hybrid sends the
///     bot's own voice back, and only the engine holds the reference to take it out). The noise suppressor, the
///     engine's speech detector and its barge-in go: the bot detects speech and interruptions itself, and a second detector and a second
///     suppressor on the same audio disagree with it and damage what it hears.
///   * `raw`: nothing but the wire rate. The bot gets the caller's audio as it arrived.
///
/// See [`VOICE_BOT_PROFILE`] for why the hint, the gate and the wire rate are load-bearing on a bot leg.
fn voice_bot_media_profile(media: BotMedia, caller_source_hint: bool) -> MediaProfile {
    let echo_cancellation = media == BotMedia::BotTurns;
    let flags = move |received_from: bool| NgFlags {
        replace: vec!["origin"],
        received_from,
        // As on [`voice_bot_profile`], and for the same reason: a takeover's gate is the profile's.
        flags: vec![PHONE_GATE],
        echo_cancellation,
        ws_sample_rate: Some(BOT_WIRE_RATE),
        ..NgFlags::QUIET
    };
    match media {
        BotMedia::EngineTurns => voice_bot_profile(caller_source_hint),
        BotMedia::BotTurns | BotMedia::Raw => MediaProfile {
            offer: flags(false),
            answer: flags(caller_source_hint),
        },
    }
}

/// `profile` for a dial **to** another node: its `answer` half, whose flags the engine reads against the
/// dialled party's leg, carries `asymmetric`, so the hop leg never latches. Nothing else changes. See
/// [`TRUNK_TO_NODE_PROFILE`].
fn toward_node(mut profile: MediaProfile) -> MediaProfile {
    profile.answer.flags.push(HOP_GATE);
    profile
}

/// `profile` for a call **received from** another node: its `offer` half, whose flags the engine reads
/// against the caller's leg, carries `asymmetric`. `symmetric` and the source hint come off that half: they
/// describe a phone behind NAT, the hop is not one, and `symmetric` with `asymmetric` is refused by the
/// engine. The `answer` half is untouched, so the party dialled on keeps the gate it had. See
/// [`TRUNK_TO_NODE_PROFILE`].
fn from_node(mut profile: MediaProfile) -> MediaProfile {
    profile.offer.flags.retain(|flag| *flag != PHONE_GATE);
    profile.offer.flags.push(HOP_GATE);
    profile.offer.received_from = false;
    profile
}

/// `profile` with its `offer` half, the one that faces each contact an address-of-record is rung at,
/// marked `webrtc: auto`: a contact that registered over WebSocket is offered the WebRTC form of the half,
/// every other contact the half as written.
///
/// A ring dials an address-of-record under one profile, and the registrar may hold a browser and a desk
/// phone under it. Without this a browser beside a phone, or a browser rung by another node's hop (which
/// cannot say what it is), was offered the desk phone's SDES-SRTP and refused it.
fn contacts_resolved_per_transport(mut profile: MediaProfile) -> MediaProfile {
    profile.offer.webrtc = Some("auto");
    profile
}

/// A call dialled toward `transport`, anchored at siphon-rtp so the relay owns the addresses and the
/// crypto rather than passing the other leg's SDP through, gated by `gate` on ingress.
///
/// The two source hints are named for the party each one governs rather than for the half it is written
/// into, because those are not the same thing: `caller_source_hint` lands on the `offer` half and
/// `dialled_source_hint` on the `answer` half. [`MediaProfile`] has the whole mapping. See
/// [`TRUNK_PROFILE`], [`PHONE_TO_TRUNK_PROFILE`], [`PHONE_PROFILE`], [`PHONE_GATE`],
/// [`PHONE_RECEIVED_FROM`].
fn bridged_profile(
    transport: &'static str,
    gate: Option<&'static str>,
    caller_source_hint: bool,
    dialled_source_hint: bool,
) -> MediaProfile {
    let flags = move |received_from: bool| NgFlags {
        replace: vec!["origin", "session-connection"],
        transport_protocol: Some(transport),
        flags: gate.into_iter().collect(),
        received_from,
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: flags(caller_source_hint),
        answer: flags(dialled_source_hint),
    }
}

/// What the **caller** of a call out is answered with, on every carrier profile.
///
/// Plain RTP, which is what every call out has answered its caller with since calls out existed, and it
/// is deliberately **not** derived from the trunk: the two halves of a dial's profile face different
/// parties, and the carrier's transport has nothing to say about what the caller asked for. Deriving both
/// from one input is the fault these profiles exist to undo, in the other direction.
const CALLER_ANSWER_TRANSPORT: &str = "RTP/AVP";

/// A call out: the carrier is offered `carrier_transport`, and the caller is answered plain RTP.
///
/// **The transport goes on the `offer` half alone, and that is the whole point of this function rather
/// than [`bridged_profile`].** A dial's `offer` half shapes what the **dialled** party is offered and its
/// `answer` half shapes what the **caller** is answered with ([`MediaProfile`] has the mapping), so a
/// single transport argument applied to both halves — which is what the carrier profiles used to be built
/// with — cannot name SRTP toward a carrier without also naming it back at the caller. One carrier's
/// setting would then decide the media of a party it has nothing to do with.
///
/// The source hints are unchanged from [`bridged_profile`]: `caller_source_hint` lands on the `offer`
/// half, which gates the caller's leg, and the carrier's half takes none — it signals an address its
/// media really leaves, so hinting it would substitute a guess for a fact. No gate flag either, on
/// either half: [`PHONE_GATE`] is read from the `answer` half and applied to **both** legs, so there is
/// no way to loosen the caller's gate here without loosening a public carrier's, which is the RTPBleed
/// hole. See [`TRUNK_PROFILE`], [`TRUNK_SRTP_PROFILE`], [`PHONE_TO_TRUNK_PROFILE`],
/// [`PHONE_TO_TRUNK_SRTP_PROFILE`].
fn carrier_profile(carrier_transport: &'static str, caller_source_hint: bool) -> MediaProfile {
    dial_profile(
        carrier_transport,
        Some(CALLER_ANSWER_TRANSPORT),
        caller_source_hint,
    )
}

/// A dial whose dialled party is offered `dialled_transport` and whose caller is answered in
/// `caller_transport`, or in the transport it offered when that is `None`.
///
/// [`carrier_profile`] is this with the caller answered plain RTP. The Teams profiles are this with the
/// caller answered in its own transport: toward Teams so a phone that asked for SRTP keeps it, and from
/// Teams so Teams, which requires SRTP, is answered in it. The source hints and the absence of a gate flag
/// are [`carrier_profile`]'s, for its reasons. See [`TEAMS_PROFILE`] and [`TEAMS_TO_TRUNK_PROFILE`].
fn dial_profile(
    dialled_transport: &'static str,
    caller_transport: Option<&'static str>,
    caller_source_hint: bool,
) -> MediaProfile {
    let flags = |transport: Option<&'static str>, received_from: bool| NgFlags {
        replace: vec!["origin", "session-connection"],
        transport_protocol: transport,
        received_from,
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: flags(Some(dialled_transport), caller_source_hint),
        answer: flags(caller_transport, false),
    }
}

/// The transport a browser takes: DTLS-SRTP over UDP (RFC 5764), which is not what `RTP/SAVPF` alone means
/// (SDES keying).
const WEBRTC_TRANSPORT: &str = "UDP/TLS/RTP/SAVPF";

/// The one codec every browser leg runs, whatever the other leg runs: RFC 7874 makes Opus mandatory to
/// implement for WebRTC, and the engine transcodes between it and the other side's G.711 or G.722.
const BROWSER_CODEC: &str = "opus";

/// What a leg that faces a **non-browser** party on a call a browser is on may carry, in preference order.
/// A browser offers Opus first, which a desk phone or a carrier does not take; leaving only these means the
/// far side is never offered it, and that the engine holds the browser leg on Opus and transcodes
/// (siphon-rtp holds a leg whose primary codec the `codec-offer` whitelist omits).
const BROWSER_FAR_SIDE_CODECS: [&str; 3] = ["G722", "PCMA", "PCMU"];

/// `flags` re-faced at a browser: ICE-lite (`force`), DTLS-SRTP, RTP/RTCP multiplexing required (RFC 9429
/// §4.1.1) and Opus. `transcode` adds Opus to what is offered even when the other leg did not list it, which
/// is what an **offer** toward a browser needs (a desk phone's codecs have no Opus in them) and an answer
/// does not (the browser listed it).
///
/// Every field a plain leg strips (`ice`, `dtls`) is the one a browser needs, so this overlays the half
/// rather than building one: whatever else the half carries (a bot's wire rate, a source hint for the
/// other party) is kept.
fn faced_at_browser(flags: NgFlags, transcode: bool) -> NgFlags {
    NgFlags {
        ice: "force",
        dtls: None,
        transport_protocol: Some(WEBRTC_TRANSPORT),
        rtcp_mux: vec!["require"],
        codec: CodecFlags {
            offer: vec![BROWSER_CODEC],
            transcode: if transcode {
                vec![BROWSER_CODEC]
            } else {
                Vec::new()
            },
        },
        ..flags
    }
}

/// The single anchored leg of a browser caller: [`anchor_profile`] with its caller faced at a browser. The
/// source hint is dropped rather than carried, because ICE is what verifies a browser's address.
fn browser_anchor_profile() -> MediaProfile {
    let plain = anchor_profile(false);
    MediaProfile {
        offer: plain.offer,
        answer: faced_at_browser(plain.answer, false),
    }
}

/// A leg a voice bot has taken over, for a browser caller. See [`voice_bot_media_profile`].
fn browser_voice_bot_profile(media: BotMedia) -> MediaProfile {
    let plain = voice_bot_media_profile(media, false);
    MediaProfile {
        offer: plain.offer,
        answer: faced_at_browser(plain.answer, false),
    }
}

/// `plain` with **both** halves faced at a browser, for a leg this node originates toward one: the `answer`
/// half shapes the engine's early offer, the `offer` half the re-offer of a bridge that joins the leg. See
/// [`BROWSER_CALLEE_ANCHOR_PROFILE`].
fn browser_callee_profile(plain: MediaProfile) -> MediaProfile {
    MediaProfile {
        offer: faced_at_browser(plain.offer, true),
        answer: faced_at_browser(plain.answer, false),
    }
}

/// A call placed by a caller whose own leg is faced by `face_caller`, toward a party that is not a browser:
/// the dialled party is offered `dialled_transport` and [`BROWSER_FAR_SIDE_CODECS`], the caller is answered
/// as `face_caller` shapes it.
///
/// `gate` and `dialled_source_hint` are the dialled party's, and sit on the `answer` half, which is where the
/// engine reads them for it (see the private `MediaProfile`). The caller's own half takes no hint.
fn far_side_dial_profile(
    dialled_transport: &'static str,
    gate: Option<&'static str>,
    dialled_source_hint: bool,
    face_caller: impl FnOnce(NgFlags) -> NgFlags,
) -> MediaProfile {
    let replace = vec!["origin", "session-connection"];
    MediaProfile {
        offer: NgFlags {
            replace: replace.clone(),
            transport_protocol: Some(dialled_transport),
            codec: CodecFlags {
                offer: BROWSER_FAR_SIDE_CODECS.to_vec(),
                transcode: Vec::new(),
            },
            ..NgFlags::QUIET
        },
        answer: face_caller(NgFlags {
            replace,
            flags: gate.into_iter().collect(),
            received_from: dialled_source_hint,
            ..NgFlags::QUIET
        }),
    }
}

/// A call a browser placed, toward a party that is not a browser. See [`far_side_dial_profile`].
fn browser_dial_profile(
    dialled_transport: &'static str,
    gate: Option<&'static str>,
    dialled_source_hint: bool,
) -> MediaProfile {
    far_side_dial_profile(dialled_transport, gate, dialled_source_hint, |flags| {
        faced_at_browser(flags, false)
    })
}

/// The transport Meta takes: SDES-SRTP over UDP, which is what WhatsApp calling is keyed with when SDES is
/// chosen on Meta's side. DTLS-SRTP is the other choice there and is not offered.
const WHATSAPP_TRANSPORT: &str = "RTP/SAVP";

/// The codecs Meta's leg carries, in preference order: Opus, which is what WhatsApp calls run, and the
/// telephone-event that carries a caller's keypad tones. Read by siphon-rtp as rtpengine's `codec-offer`, a
/// whitelist, so nothing else is ever offered toward Meta and the engine transcodes whatever the other leg
/// runs.
const WHATSAPP_CODECS: [&str; 2] = ["opus", "telephone-event"];

/// `flags` re-faced at Meta: SDES-SRTP, no ICE and no DTLS (what `flags` already strips), Opus and
/// telephone-event. Overlays the half rather than building one, as [`faced_at_browser`] does, so whatever
/// else the half carries (a bot's wire rate, the other party's gate and hint) is kept.
fn faced_at_whatsapp(flags: NgFlags) -> NgFlags {
    NgFlags {
        transport_protocol: Some(WHATSAPP_TRANSPORT),
        codec: CodecFlags {
            offer: WHATSAPP_CODECS.to_vec(),
            transcode: Vec::new(),
        },
        ..flags
    }
}

/// The single anchored leg of a WhatsApp caller: [`anchor_profile`] with its caller faced at Meta, and no
/// source hint, for the reason [`WHATSAPP_PROFILE`] gives.
fn whatsapp_anchor_profile() -> MediaProfile {
    let plain = anchor_profile(false);
    MediaProfile {
        offer: plain.offer,
        answer: faced_at_whatsapp(plain.answer),
    }
}

/// A leg a voice bot has taken over, for a WhatsApp caller. See [`voice_bot_media_profile`].
fn whatsapp_voice_bot_profile(media: BotMedia) -> MediaProfile {
    let plain = voice_bot_media_profile(media, false);
    MediaProfile {
        offer: plain.offer,
        answer: faced_at_whatsapp(plain.answer),
    }
}

/// A call from WhatsApp toward a party that is not a browser: the dialled party is offered
/// `dialled_transport` and [`BROWSER_FAR_SIDE_CODECS`], Meta is answered as Meta takes it.
///
/// The far-side codecs are named as `transcode` targets as well as the whitelist. Meta offers Opus alone,
/// so a whitelist by itself would remove every codec, and the engine never empties the list: it would keep
/// Opus and offer it to a party that cannot take it. Named as targets, the engine adds them in their
/// place and transcodes the Opus. A browser's own call does not need this, since a browser offers G.711
/// beside Opus.
fn whatsapp_dial_profile(
    dialled_transport: &'static str,
    gate: Option<&'static str>,
    dialled_source_hint: bool,
) -> MediaProfile {
    let mut profile = far_side_dial_profile(
        dialled_transport,
        gate,
        dialled_source_hint,
        faced_at_whatsapp,
    );
    profile.offer.codec.transcode = BROWSER_FAR_SIDE_CODECS.to_vec();
    profile
}

/// `profile` with its `offer` half, the one that faces the dialled party, faced at Meta: SDES-SRTP, Opus and
/// telephone-event, and Opus named as a `transcode` target as well as on the whitelist.
///
/// The target matters here as it does on [`whatsapp_dial_profile`], from the other side: a phone offers
/// G.711 or G.722 and no Opus, so a whitelist alone would strip every codec it offered and leave Meta an
/// offer with none. Named as a target, the engine adds Opus and transcodes into it. A browser already offers
/// Opus, so for it the target changes nothing.
fn toward_whatsapp(mut profile: MediaProfile) -> MediaProfile {
    profile.offer = NgFlags {
        codec: CodecFlags {
            offer: WHATSAPP_CODECS.to_vec(),
            transcode: vec![BROWSER_CODEC],
        },
        transport_protocol: Some(WHATSAPP_TRANSPORT),
        ..profile.offer
    };
    profile
}

/// A ring toward a browser from a WhatsApp caller: the browser is offered what a browser takes (Opus added
/// even when Meta's offer is all there is) and Meta is answered as it takes it. Neither takes a hint.
fn whatsapp_to_browser_profile() -> MediaProfile {
    let flags = || NgFlags {
        replace: vec!["origin", "session-connection"],
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: faced_at_browser(flags(), true),
        answer: faced_at_whatsapp(flags()),
    }
}

/// A ring toward a browser: it is offered what a browser takes, and the caller is answered in the transport
/// it offered. `caller_source_hint` is the caller's, on the `offer` half where the engine reads it for the
/// caller ([`MediaProfile`]).
fn to_browser_profile(caller_source_hint: bool) -> MediaProfile {
    let flags = |received_from: bool| NgFlags {
        replace: vec!["origin", "session-connection"],
        received_from,
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: faced_at_browser(flags(caller_source_hint), true),
        answer: flags(false),
    }
}

/// Two browsers: each is offered or answered as a browser takes it, and neither takes a hint.
fn browser_to_browser_profile() -> MediaProfile {
    let flags = NgFlags {
        replace: vec!["origin", "session-connection"],
        ..NgFlags::QUIET
    };
    let other = NgFlags {
        replace: flags.replace.clone(),
        ..NgFlags::QUIET
    };
    MediaProfile {
        offer: faced_at_browser(flags, true),
        answer: faced_at_browser(other, false),
    }
}

#[derive(Serialize)]
struct Tracing<'a> {
    hep: Hep<'a>,
}

#[derive(Serialize)]
struct Hep<'a> {
    endpoint: &'a str,
    version: u8,
    transport: &'static str,
}

/// siphon-sip's `log:` block. Rendered only for `json`: `pretty` is siphon-sip's own default, and writing
/// it out would change the file of every deployment that never set the knob.
#[derive(Serialize)]
struct Log {
    format: &'static str,
}

/// siphon-sip's `cdr:` block: enabled, with the auto-emit path on so every call it takes through the
/// control plane writes a record, and one entry in `backends` per sink.
#[derive(Serialize)]
struct Cdr<'a> {
    enabled: bool,
    auto_emit: bool,
    backends: Vec<CdrSink<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum CdrSink<'a> {
    File {
        path: String,
        rotate_size_mb: u64,
    },
    Http {
        url: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        auth_header: Option<&'a str>,
    },
}

#[derive(Serialize)]
struct Metrics<'a> {
    prometheus: Prometheus<'a>,
}

#[derive(Serialize)]
struct Prometheus<'a> {
    listen: &'a str,
    path: &'static str,
}

/// siphon-sip's admin HTTP API, which is what the operator console's System view reads it through.
///
/// It is a block of its own with a listener of its own: the `metrics.prometheus.listen` already rendered
/// above serves the scrape and nothing else, so before this block nothing siphon-sip knows about itself
/// — its dialogs, its connections, its bans, its registrations, its live calls, its recent warnings —
/// was reachable at all.
///
/// Every field below is set for a reason that changes behaviour rather than for completeness:
///
///   * **`listen` has no default and a bad value ends siphon-sip.** At v1.12.0 anything that is not a
///     `SocketAddr` literal is refused at configuration load, and a listener that cannot bind exits the
///     process (`server/admin_start.rs`). So a typo here is a siphon-sip that does not come up — no
///     registrations and no calls, not merely a blank System view. [`admin_listen_fault`] refuses such a
///     value while it is still a rendering error an operator can be shown.
///   * **`auth.protect_reads` is not optional.** It defaults to **false**, and a token alone gates only
///     the mutating routes — every `GET` under `/admin`, and the `/metrics` this listener also serves,
///     would stay open to anything that can reach the port. That includes the registration list, which
///     is every extension's number, contact address and expiry.
///   * **The token turns capabilities on rather than merely protecting them.** `log_tail` and `capture`
///     are refused at startup when no token is configured, and `/admin/logs`, `/admin/capture` and
///     `/admin/search` answer 403 without one whatever `protect_reads` says. So this is not a case of
///     locking a door that was open.
///   * **`ui.enabled` is rendered `false` explicitly.** The release image is built with the `ui` cargo
///     feature, so the stock image this stack runs *can* serve siphon-sip's own dashboard from this
///     listener. That would be a second console on the same machine, authenticated by this bearer token
///     rather than by an operator's session, and an absent key reads as undecided rather than as off.
///   * **`capture.enabled` is rendered `false` explicitly, for the same reason.** siphon-pbx already
///     captures every SIP message over HEP into Postgres with a retention window; a second in-memory
///     copy of the same signalling, readable over this port, adds exposure and no information.
///
/// Two fields are deliberately absent. `cors` stays unset so the listener emits no CORS headers: the
/// console reads this through siphon-pbx's own API on its own origin, never from the browser. `tls` stays
/// unset because the hop is loopback inside one network namespace, which is where the control token
/// already travels in the clear for the same reason; a token on a listener reachable from anywhere else
/// would need it.
#[derive(Serialize)]
struct Admin<'a> {
    listen: &'a str,
    auth: AdminAuth<'a>,
    ui: AdminUi,
    log_tail: AdminLogTail,
    capture: AdminCapture,
}

/// The bearer token siphon-pbx presents, and the one setting that makes it cover reads.
///
/// The token is written in as a literal. siphon-sip does expand `${VAR}` in its configuration
/// (`config/mod.rs:417` at v1.11.1), and using it here would be actively worse than a literal: an unset
/// or misspelled variable expands to the **empty string**, the server treats an empty token as no token
/// at all (`auth.token.filter(|token| !token.is_empty())`), and the admin API silently reverts to fully
/// open. There is no `token_file` option. The rendered file is written `0o600` on a volume only
/// siphon-sip mounts, which is already what the control token and the engine secret beside it rely on,
/// and this renderer refuses any value containing `${` outright.
#[derive(Serialize)]
struct AdminAuth<'a> {
    token: &'a str,
    protect_reads: bool,
}

/// siphon-sip's own embedded dashboard. Off: see [`Admin`].
#[derive(Serialize)]
struct AdminUi {
    enabled: bool,
}

/// The live log tail. On, because it is the only log surface siphon-sip has — there is no file and no
/// syslog sink — and because siphon-pbx runs as a uid that cannot read the daemon's container logs.
///
/// Every bound is written out rather than left to a default, because each is memory siphon-sip pins and
/// none of them is a preference:
///
///   * `max_streams` — each stream holds a queue of [`ADMIN_LOG_STREAM_QUEUE`] records and a fifth
///     concurrent reader is refused 429. siphon-pbx allows fewer of its own followers than this, so a
///     stream is always left for an operator asking siphon-sip directly.
///   * `warn_capacity` — [`ADMIN_LOG_WARN_RING`], the warnings and errors, in a ring of their own.
///   * `retain_level` — [`ADMIN_LOG_RETAIN_LEVEL`]. **Without it the tail is warnings-only**, and a call
///     that went perfectly leaves nothing behind at all, so an empty answer cannot be told from a node that
///     logged nothing. siphon-sip reports the level it retained beside the records, which is what lets the
///     console say which of the two it is showing.
///   * `retain_capacity` — [`ADMIN_LOG_RETAIN_RING`], sized apart from the warning ring so that turning
///     `info` on cannot cost a single warning.
#[derive(Serialize)]
struct AdminLogTail {
    enabled: bool,
    max_streams: usize,
    warn_capacity: usize,
    retain_level: &'static str,
    retain_capacity: usize,
}

/// siphon-sip's in-memory SIP capture. Off: see [`Admin`].
#[derive(Serialize)]
struct AdminCapture {
    enabled: bool,
}

/// The `cdr:` block for `settings`, or why siphon-sip could not be given it.
fn cdr_block(settings: &CdrSettings) -> Result<Cdr<'_>, RenderError> {
    let directory = settings.directory.trim_end_matches('/');
    let directory_fault = if !directory.starts_with('/') {
        Some("it is not an absolute path")
    } else if directory
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        Some("it has whitespace or a control character in it")
    } else if directory.split('/').any(|part| part == "..") {
        Some("it climbs out of its directory with \"..\"")
    } else {
        None
    };
    // "/" alone trims to nothing, which would write the file at the root of the container.
    let directory_fault = directory_fault.or(directory.is_empty().then_some("it is the root"));
    if let Some(reason) = directory_fault {
        return Err(RenderError::CdrDirectory {
            value: settings.directory.clone(),
            reason,
        });
    }
    let mut backends = vec![CdrSink::File {
        path: format!("{directory}/{CDR_FILE_NAME}"),
        rotate_size_mb: settings.rotate_size_mb,
    }];
    if let Some(collector) = &settings.http {
        let url = collector.url.as_str();
        let url_fault = if !(url.starts_with("http://") || url.starts_with("https://")) {
            Some("it is not an http:// or https:// URL")
        } else if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            Some("it has whitespace or a control character in it")
        } else if url
            .split_once("://")
            .is_some_and(|(_, rest)| rest.is_empty())
        {
            Some("it names no host")
        } else {
            None
        };
        if let Some(reason) = url_fault {
            return Err(RenderError::CdrCollectorUrl {
                value: collector.url.clone(),
                reason,
            });
        }
        if collector
            .auth_header
            .as_deref()
            .is_some_and(|header| header.chars().any(char::is_control))
        {
            return Err(RenderError::CdrCollectorToken);
        }
        backends.push(CdrSink::Http {
            url,
            auth_header: collector.auth_header.as_deref(),
        });
    }
    Ok(Cdr {
        enabled: true,
        auto_emit: true,
        backends,
    })
}

/// Every media profile this release renders, by name. `teams` adds the ones a Teams SBC deployment dials
/// with, `whatsapp` the ones a WhatsApp caller is answered and rung with, and both together the one that
/// rings a Teams user from a WhatsApp caller. A function of its own so the names the control plane answers with can be checked against the
/// names rendered by walking this, not a second list.
fn media_profiles(
    teams: bool,
    whatsapp: bool,
    cluster: bool,
) -> BTreeMap<&'static str, MediaProfile> {
    let mut profiles = BTreeMap::from([
        (ANCHOR_PROFILE, anchor_profile(false)),
        // The same anchor for a caller that is one of our own phones: it takes the hint, because
        // its `c=` is a LAN address and the single-leg gate is built on that address unless a
        // hint replaces it.
        (PHONE_ANCHOR_PROFILE, anchor_profile(PHONE_RECEIVED_FROM)),
        // The same pair again for a leg a voice bot has taken over, and split for the same reason:
        // one of our phones needs the hint, and a carrier signals an address its media really
        // leaves, so hinting that one would be a guess.
        // The bot profiles are added below, one per media setting and caller origin, by the rule that
        // picks them at hand-over.
        // A call out, in the four shapes its two independent questions make: what the carrier
        // takes for its media (the trunk's own setting, resolved from `trunks::TrunkMedia` and
        // its signalling transport) and whether the caller needs a source hint (its origin).
        // One profile per combination, because a dial names one profile for the pair.
        //
        // Neither carrier profile hints the carrier's own half: a carrier's media often leaves a
        // different address than its signalling, so the hint would aim the relay at the wrong
        // host for the whole pre-latch window — and gate it there, which is worse.
        (TRUNK_PROFILE, carrier_profile("RTP/AVP", false)),
        (TRUNK_SRTP_PROFILE, carrier_profile("RTP/SAVP", false)),
        // The same two, placed by one of our own phones: the caller takes the hint (it is behind
        // NAT and its `c=` is unusable), the carrier still takes none.
        (
            PHONE_TO_TRUNK_PROFILE,
            carrier_profile("RTP/AVP", PHONE_RECEIVED_FROM),
        ),
        (
            PHONE_TO_TRUNK_SRTP_PROFILE,
            carrier_profile("RTP/SAVP", PHONE_RECEIVED_FROM),
        ),
        (
            PHONE_PROFILE,
            contacts_resolved_per_transport(bridged_profile(
                "RTP/SAVP",
                Some(PHONE_GATE),
                PHONE_RECEIVED_FROM,
                PHONE_RECEIVED_FROM,
            )),
        ),
        // A browser on one leg: the other leg keeps the plain profile its own party needs. All of them are
        // rendered always, for the reason the bot profiles are (below): siphon-sip does not reload a
        // media profile, so a name this release can answer has to be in the file it started with.
        (BROWSER_ANCHOR_PROFILE, browser_anchor_profile()),
        (
            BROWSER_TO_PHONE_PROFILE,
            contacts_resolved_per_transport(browser_dial_profile(
                "RTP/SAVP",
                Some(PHONE_GATE),
                PHONE_RECEIVED_FROM,
            )),
        ),
        (
            BROWSER_TO_TRUNK_PROFILE,
            browser_dial_profile("RTP/AVP", None, false),
        ),
        (
            BROWSER_TO_TRUNK_SRTP_PROFILE,
            browser_dial_profile("RTP/SAVP", None, false),
        ),
        (BROWSER_TO_BROWSER_PROFILE, browser_to_browser_profile()),
        (TO_BROWSER_PROFILE, to_browser_profile(false)),
        (
            PHONE_TO_BROWSER_PROFILE,
            to_browser_profile(PHONE_RECEIVED_FROM),
        ),
    ]);
    // A leg a voice bot has taken over, split by caller origin as the anchors are (one of our phones needs
    // the hint, a carrier signals an address its media really leaves) and by the bot's own media setting.
    //
    // **Every setting is rendered always, not only while some bot uses it.** siphon-sip does not reload a
    // media profile: its config reload applies the server headers and the security block and reports
    // everything else, profiles included, as needing a restart. Rendering a profile only once a bot named it
    // would therefore make changing one bot's setting either a siphon-sip restart, which drops every
    // registration it holds in memory, or a call that fails because the profile is not there until the next
    // deploy. Rendering all six costs one changed file, once, on the upgrade that adds them.
    for media in BotMedia::ALL {
        for registered_phone in [false, true] {
            profiles.insert(
                voice_bot_profile_name(media, registered_phone),
                voice_bot_media_profile(media, registered_phone && PHONE_RECEIVED_FROM),
            );
        }
    }
    for media in BotMedia::ALL {
        profiles.insert(
            browser_voice_bot_profile_name(media),
            browser_voice_bot_profile(media),
        );
        profiles.insert(
            browser_callee_voice_bot_profile_name(media),
            browser_callee_profile(voice_bot_media_profile(media, false)),
        );
    }
    profiles.insert(
        BROWSER_CALLEE_ANCHOR_PROFILE,
        browser_callee_profile(anchor_profile(false)),
    );
    if teams {
        profiles.insert(
            BROWSER_TO_TEAMS_PROFILE,
            browser_dial_profile("RTP/SAVP", None, false),
        );
        // Toward Teams, SDES-SRTP and the caller answered in its own transport; from Teams out through a
        // trunk, the carrier offered what it takes and Teams answered in its own (SRTP). Only a phone of
        // ours takes the source hint. See `TEAMS_PROFILE` and `TEAMS_TO_TRUNK_PROFILE`.
        profiles.extend([
            (TEAMS_PROFILE, dial_profile("RTP/SAVP", None, false)),
            (
                PHONE_TO_TEAMS_PROFILE,
                dial_profile("RTP/SAVP", None, PHONE_RECEIVED_FROM),
            ),
            (TEAMS_TO_TRUNK_PROFILE, dial_profile("RTP/AVP", None, false)),
            (TEAMS_ANCHOR_PROFILE, offering_srtp(anchor_profile(false))),
        ]);
        for media in BotMedia::ALL {
            profiles.insert(
                teams_voice_bot_profile_name(media),
                offering_srtp(voice_bot_media_profile(media, false)),
            );
        }
    }
    if whatsapp {
        profiles.extend([
            // A call out to a WhatsApp user, one per caller that may place one. The phone's caller half is a
            // carrier call's (plain RTP, the source hint), the browser's is a browser's own. A bot placed
            // through the API is answered as `whatsapp_voice_bot*` below: a single anchored leg, so the
            // half that faces Meta is its answer half, as it is for a bot's WhatsApp caller.
            (
                PHONE_TO_WHATSAPP_PROFILE,
                toward_whatsapp(carrier_profile("RTP/SAVP", PHONE_RECEIVED_FROM)),
            ),
            (
                BROWSER_TO_WHATSAPP_PROFILE,
                toward_whatsapp(browser_dial_profile("RTP/SAVP", None, false)),
            ),
            (WHATSAPP_PROFILE, whatsapp_anchor_profile()),
            // Toward one of our phones the dialled half is exactly `PHONE_PROFILE`'s: SDES-SRTP, the
            // phone's gate and its source hint. The Meta half is the only thing that differs.
            (
                WHATSAPP_TO_PHONE_PROFILE,
                whatsapp_dial_profile("RTP/SAVP", Some(PHONE_GATE), PHONE_RECEIVED_FROM),
            ),
            (WHATSAPP_TO_BROWSER_PROFILE, whatsapp_to_browser_profile()),
            (
                WHATSAPP_TO_TRUNK_PROFILE,
                whatsapp_dial_profile("RTP/AVP", None, false),
            ),
        ]);
        for media in BotMedia::ALL {
            profiles.insert(
                whatsapp_voice_bot_profile_name(media),
                whatsapp_voice_bot_profile(media),
            );
        }
        if teams {
            profiles.insert(
                WHATSAPP_TO_TEAMS_PROFILE,
                whatsapp_dial_profile("RTP/SAVP", None, false),
            );
        }
    }
    // The twins of the profiles a hop between nodes is dialled with, last, so each is its original as that
    // was just built, Teams and WhatsApp ones included (see `TRUNK_TO_NODE_PROFILE`). Only for a node of a
    // cluster: a single node renders the file it always had, so an upgrade does not restart it for them.
    if cluster {
        for (original, twin) in TO_NODE_TWINS {
            if let Some(profile) = profiles.get(original).cloned() {
                profiles.insert(twin, toward_node(profile));
            }
        }
        for (original, twin) in FROM_NODE_TWINS {
            if let Some(profile) = profiles.get(original).cloned() {
                profiles.insert(twin, from_node(profile));
            }
        }
    }
    profiles
}

/// `profile` with SDES-SRTP on both halves, for a leg to a Teams user, where every SDP this side sends has to be
/// SRTP. siphon-sip has the engine make an `originate`'s early offer (`offer: "early"`) from the `answer` half, as
/// it makes an offerless originate's answer from it (`make_engine_offer` in `dispatcher/b2bua/originate_engine_offer.rs`),
/// and re-offers the leg from the `offer` half when a bridge joins it to a caller (the warm transfer's join).
/// Read in siphon-sip 1.24.0. Everything else about the leg is left as it is. See [`TEAMS_ANCHOR_PROFILE`] and
/// [`teams_voice_bot_profile_name`].
fn offering_srtp(profile: MediaProfile) -> MediaProfile {
    MediaProfile {
        offer: NgFlags {
            transport_protocol: Some("RTP/SAVP"),
            ..profile.offer
        },
        answer: NgFlags {
            transport_protocol: Some("RTP/SAVP"),
            ..profile.answer
        },
    }
}

/// The names of the profiles the private `media_profiles` renders: what siphon-sip is started with, and so the only
/// names a `profile` argument may carry.
pub fn rendered_profile_names(teams: bool, whatsapp: bool, cluster: bool) -> Vec<&'static str> {
    media_profiles(teams, whatsapp, cluster)
        .into_keys()
        .collect()
}

/// The `gateway:` block: the http source for the carriers a call may be placed out through, when there is a
/// token to serve them with, and Meta's SIP host as a static group when the deployment takes WhatsApp calls.
/// With neither there is no block, and no call can be placed out. WhatsApp without the source renders the
/// static group alone, under the backend that reads nothing else.
fn gateway(telephony: &Telephony) -> Option<Gateway<'_>> {
    let http = telephony.gateway_url.as_ref().map(|url| GatewaySource {
        url: url.clone(),
        refresh_secs: PROVISIONING_REFRESH_SECS,
        timeout_ms: PROVISIONING_TIMEOUT_MS,
        auth_header: &telephony.internal_auth_header,
    });
    let groups: Vec<GatewayGroup<'_>> = telephony
        .whatsapp
        .iter()
        .map(|whatsapp| GatewayGroup {
            name: WHATSAPP_GATEWAY_GROUP,
            algorithm: "weighted",
            session_modification: "barred",
            probe: GatewayProbe { enabled: false },
            source_networks: &whatsapp.signalling_networks,
            destinations: vec![GatewayDestination {
                uri: format!("sip:{};transport=tls", whatsapp.proxy),
            }],
        })
        .collect();
    if http.is_none() && groups.is_empty() {
        return None;
    }
    Some(Gateway {
        backend: if http.is_some() { "http" } else { "static" },
        http,
        groups,
    })
}

/// Render siphon-sip's configuration.
#[allow(clippy::too_many_lines)] // renders one document: a section per listener and feature, in file order
pub fn render(telephony: &Telephony) -> Result<String, RenderError> {
    if telephony.digest_algorithms.is_empty() {
        return Err(RenderError::DigestAlgorithms {
            reason:
                "no algorithm to offer: a 401 would carry no challenge and no phone could register"
                    .to_owned(),
        });
    }
    if telephony.registration_max_expires < MIN_EXPIRES_SECS {
        return Err(RenderError::RegistrationMaxExpires {
            value: telephony.registration_max_expires,
            floor: MIN_EXPIRES_SECS,
        });
    }
    let mut fields: Vec<(&'static str, &str)> = vec![
        ("advertised address", &telephony.advertised_address),
        ("SIP listen address", &telephony.sip_listen),
        ("script path", &telephony.script_path),
        ("credentials database URL", &telephony.credentials_url),
        ("control listen address", &telephony.control_listen),
        ("control application name", &telephony.control_app),
        ("control token", &telephony.control_token),
        ("media engine address", &telephony.engine_address),
        ("media engine secret", &telephony.engine_secret),
        ("HEP endpoint", &telephony.hep_endpoint),
        ("metrics listen address", &telephony.metrics_listen),
        ("admin API listen address", &telephony.admin_listen),
        ("admin API token", &telephony.admin_token),
        ("TLS listen address", &telephony.tls_listen),
        ("WebSocket listen address", &telephony.ws_listen),
        ("SIP product", &telephony.sip_product),
    ];
    if let Some(listen) = &telephony.cluster_listen {
        fields.push(("cluster listener", listen));
    }
    for domain in &telephony.local_domains {
        fields.push(("local domain", domain));
    }
    for cidr in &telephony.sip_tls_proxy_cidrs {
        fields.push(("TLS proxy network", cidr));
    }
    for cidr in &telephony.trunk_networks {
        fields.push(("trunk network", cidr));
    }
    // Trimmed, and blank is no key at all: the compose variable is passed through unset, which arrives
    // as an empty string, and an empty `api_key` would render a block siphon-sip loads and the poller
    // then fails every fetch with.
    let apiban_api_key = telephony
        .apiban_api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if let Some(key) = apiban_api_key {
        fields.push(("APIBAN key", key));
    }
    if let Some(cdr) = &telephony.cdr {
        fields.push(("CDR directory", &cdr.directory));
        if let Some(collector) = &cdr.http {
            fields.push(("CDR collector URL", &collector.url));
            if let Some(header) = &collector.auth_header {
                fields.push(("CDR collector token", header));
            }
        }
    }
    if let Some(teams) = &telephony.teams {
        fields.push(("Teams listen address", &teams.listen));
        fields.push(("Teams SBC FQDN", &teams.fqdn));
        fields.push(("Teams certificate", &teams.certificate));
        fields.push(("Teams private key", &teams.private_key));
        if let Some(bundle) = &teams.server_ca {
            fields.push(("Teams server authority", bundle));
        }
        for cidr in &teams.signalling_networks {
            fields.push(("Teams signalling network", cidr));
        }
    }
    if let Some(arnacon) = &telephony.arnacon {
        fields.push(("Arnacon listen address", &arnacon.listen));
        fields.push(("Arnacon domain", &arnacon.domain));
        fields.push(("Arnacon token file", &arnacon.bearer_token_file));
        fields.push(("Arnacon auth URL", &arnacon.auth_url));
        fields.push(("Arnacon wake URL", &arnacon.wake_url));
    }
    // A trunk's own values are not checked here any more: none of them enters this file. They travel
    // to siphon-sip as JSON over the registrant route, where `${` is an ordinary two characters. The
    // trunks table still refuses it in a username or a realm, which are the two that also reach a SIP
    // header.
    for (field, value) in fields {
        if value.contains("${") {
            return Err(RenderError::Expansion { field });
        }
    }
    if let Some(reason) = advertised_address_fault(&telephony.advertised_address) {
        return Err(RenderError::AdvertisedAddress {
            value: telephony.advertised_address.clone(),
            reason,
        });
    }
    if let Some(reason) = admin_listen_fault(&telephony.admin_listen) {
        return Err(RenderError::AdminListen {
            value: telephony.admin_listen.clone(),
            reason,
        });
    }
    // Empty is not "no authentication" here the way it is in siphon-sip: it is a configuration this
    // refuses to write, because the file it would write reads as deliberate and is not.
    if telephony.admin_token.trim().is_empty() {
        return Err(RenderError::NoAdminToken);
    }
    let cdr = telephony.cdr.as_ref().map(cdr_block).transpose()?;
    let app_clients = app_clients::app_clients(telephony.arnacon.as_ref())?;
    let redis = telephony
        .registrar_store
        .as_ref()
        .map(|store| registrar_redis(store, &telephony.node_id))
        .transpose()?;
    // Trimmed by the check, so what reaches the header is exactly what was checked.
    let sip_product =
        crate::branding::check_sip_product(&telephony.sip_product).map_err(|error| {
            RenderError::SipProduct {
                value: telephony.sip_product.clone(),
                reason: error.to_string(),
            }
        })?;
    if telephony.sip_tls_proxy_cidrs.is_empty() {
        return Err(RenderError::NoProxyNetworks);
    }
    if let Some(value) = telephony
        .sip_tls_proxy_cidrs
        .iter()
        .find(|cidr| !is_host_cidr(cidr))
    {
        return Err(RenderError::ProxyNetwork {
            value: value.clone(),
        });
    }
    let proxy_networks: Vec<&str> = telephony
        .sip_tls_proxy_cidrs
        .iter()
        .map(String::as_str)
        .collect();
    // Who the abuse controls never score: the front, and every network a trunk is configured at. The
    // front is here because it holds a connection slot per phone in the accept loop; a trunk is here
    // because it is the one peer that cannot clear its own score — a successful digest is what resets
    // one, and a carrier never presents us with one — so any signal against it accumulates until it is
    // banned and every inbound call stops. The order is the proxy first, then the trunks as read, so the
    // same settings always render the same file.
    let mut exempt_networks: Vec<&str> = proxy_networks.clone();
    for cidr in &telephony.trunk_networks {
        if is_usable_cidr(cidr) && !exempt_networks.contains(&cidr.as_str()) {
            exempt_networks.push(cidr);
        }
    }
    // Microsoft's proxies after the trunks, exempt for a carrier's reason: they never present a digest, so
    // they could never clear a score. Unlike a trunk network a bad one is refused rather than dropped,
    // because these come from the deployment's own configuration and a dropped one would read as working.
    if let Some(teams) = &telephony.teams {
        if let Some(reason) = advertised_address_fault(&teams.fqdn) {
            return Err(RenderError::TeamsFqdn {
                value: teams.fqdn.clone(),
                reason,
            });
        }
        if teams.fqdn.parse::<std::net::IpAddr>().is_ok() || teams.fqdn.starts_with('[') {
            return Err(RenderError::TeamsFqdn {
                value: teams.fqdn.clone(),
                reason: "it is an address, and a certificate and a derived trunk name a name",
            });
        }
        for cidr in &teams.signalling_networks {
            if !is_usable_cidr(cidr) {
                return Err(RenderError::TeamsNetwork {
                    value: cidr.clone(),
                });
            }
            if !exempt_networks.contains(&cidr.as_str()) {
                exempt_networks.push(cidr);
            }
        }
    }
    // Meta's ranges after Microsoft's, for the same reason, and refused rather than dropped for the same one.
    if let Some(whatsapp) = &telephony.whatsapp {
        if let Err(reason) = crate::config::TeamsProxy::parse(&whatsapp.proxy) {
            return Err(RenderError::WhatsAppProxy {
                value: whatsapp.proxy.clone(),
                reason,
            });
        }
        for cidr in &whatsapp.signalling_networks {
            if !is_usable_cidr(cidr) {
                return Err(RenderError::WhatsAppNetwork {
                    value: cidr.clone(),
                });
            }
            if !exempt_networks.contains(&cidr.as_str()) {
                exempt_networks.push(cidr);
            }
        }
    }
    // Another node's hop arrives over TCP, at the node's cluster address. A listener siphon-sip cannot bind
    // ends the process, so a value that is not a socket address is refused here; one equal to the SIP
    // listener is not rendered twice, which siphon-sip would refuse as a second bind of one address.
    let mut tcp_listeners = vec![telephony.sip_listen.as_str()];
    if let Some(listen) = &telephony.cluster_listen {
        if listen.parse::<std::net::SocketAddr>().is_err() {
            return Err(RenderError::ClusterListen {
                value: listen.clone(),
            });
        }
        if !tcp_listeners.contains(&listen.as_str()) {
            tcp_listeners.push(listen);
        }
    }
    let mut tls_listeners = vec![TlsListener {
        address: &telephony.tls_listen,
        advertise: tls_hop_advertise(&telephony.tls_listen, &telephony.advertised_address),
        proxy_protocol: Some(ProxyProtocol {
            from: proxy_networks.clone(),
        }),
    }];
    let mut tls = TlsServer {
        certificate: TLS_CERTIFICATE,
        private_key: TLS_PRIVATE_KEY,
        certificates: Vec::new(),
        client_certificate: None,
        client_private_key: None,
        server_ca: None,
    };
    if let Some(teams) = &telephony.teams {
        tls_listeners.push(TlsListener {
            address: &teams.listen,
            advertise: Some(format!("{}:{}", teams.fqdn, teams.port)),
            proxy_protocol: None,
        });
        // The default too, so a client that sends no server name gets it. See `TlsServer`.
        tls.certificate = &teams.certificate;
        tls.private_key = &teams.private_key;
        tls.certificates.push(SniCertificate {
            server_names: vec![teams.fqdn.clone(), format!("*.{}", teams.fqdn)],
            certificate: &teams.certificate,
            private_key: &teams.private_key,
        });
        tls.client_certificate = Some(&teams.certificate);
        tls.client_private_key = Some(&teams.private_key);
        tls.server_ca = teams.server_ca.as_deref();
    }
    let profiles = media_profiles(
        telephony.teams.is_some(),
        telephony.whatsapp.is_some(),
        telephony.cluster_hop_profiles,
    );
    let registrant = telephony.registrant_url.as_ref().map(|url| Registrant {
        backend: "http",
        http: RegistrantSource {
            url: url.clone(),
            refresh_secs: PROVISIONING_REFRESH_SECS,
            timeout_ms: PROVISIONING_TIMEOUT_MS,
            lookup_url: redis
                .is_some()
                .then(|| telephony.registrant_lookup_url.clone())
                .flatten(),
            auth_header: &telephony.internal_auth_header,
        },
    });
    let document = Document {
        listen: Listen {
            udp: vec![&telephony.sip_listen],
            tcp: tcp_listeners,
            tls: tls_listeners,
            ws: vec![WebSocketListener {
                address: &telephony.ws_listen,
                proxy_protocol: ProxyProtocol {
                    from: proxy_networks.clone(),
                },
            }],
        },
        tls,
        domain: Domain {
            local: telephony.local_domains.iter().map(String::as_str).collect(),
        },
        advertised_address: &telephony.advertised_address,
        script: Script {
            path: &telephony.script_path,
        },
        auth: Auth {
            backend: "database",
            algorithms: &telephony.digest_algorithms,
            database: Database {
                url: &telephony.credentials_url,
                query: CREDENTIAL_QUERY,
                ha1: true,
                cache_ttl_secs: CREDENTIAL_CACHE_TTL_SECS,
                identity_column: CREDENTIAL_IDENTITY_COLUMN,
                expires_column: CREDENTIAL_EXPIRES_COLUMN,
            },
        },
        registrar: Registrar {
            backend: if redis.is_some() { "redis" } else { "memory" },
            redis,
            max_contacts: MAX_CONTACTS_PER_EXTENSION,
            min_expires: MIN_EXPIRES_SECS,
            max_expires: telephony.registration_max_expires,
            enforce_auth_aor_match: true,
            liveness: RegistrarLiveness {
                enabled: true,
                dereg_mode: LIVENESS_DEREG_MODE,
            },
        },
        server: ServerIdentity {
            server_header: &sip_product,
            user_agent_header: &sip_product,
            instance_id: telephony.node_id.as_str(),
        },
        registrant,
        gateway: gateway(telephony),
        control: Control {
            listen: &telephony.control_listen,
            apps: vec![ControlApp {
                name: &telephony.control_app,
                token: &telephony.control_token,
                per_call_connect: false,
                on_lost: "hangup",
                // Dialog state for the busy lamp, and registration state both ways. From 1.15.1 a
                // binding carries its `received` source, which is what decides who pays for an outbound
                // call, so the rail is where registration state comes from.
                events: vec![
                    DIALOG_EVENT_CLASS,
                    REGISTRATION_EVENT_CLASS,
                    OUTBOUND_REGISTRATION_EVENT_CLASS,
                ],
            }],
            inbound: Inbound {
                app: &telephony.control_app,
                mode: "deferred",
            },
            limits: ControlLimits {
                reattach_grace_secs: REATTACH_GRACE_SECS,
                handoff_deadline_ms: HANDOFF_DEADLINE_MS,
            },
        },
        srs: Srs {
            enabled: true,
            app: &telephony.control_app,
            recording_dir: &telephony.recordings_dir,
            backend: "none",
        },
        media: Media {
            backend: "siphon-rtp",
            siphon_rtp: Engine {
                address: &telephony.engine_address,
                control_secret: &telephony.engine_secret,
                timeout_ms: ENGINE_TIMEOUT_MS,
            },
            reap_orphans_at_startup: true,
            profiles,
        },
        header_policies: telephony.isc_application_server.then(|| {
            BTreeMap::from([(
                ISC_HEADER_POLICY,
                HeaderPolicy {
                    extends: ISC_HEADER_POLICY_BASE,
                    response: HeaderPolicyDirection {
                        copy: ISC_RESPONSE_COPIED_HEADERS,
                    },
                },
            )])
        }),
        b2bua: B2bua {
            default_header_policy: if telephony.isc_application_server {
                ISC_HEADER_POLICY
            } else {
                HEADER_POLICY
            },
            max_call_duration_secs: MAX_CALL_DURATION_SECS,
            accept_replaces: telephony.isc_application_server.then_some(true),
        },
        session_timer: SessionTimer {
            enabled: true,
            session_expires: SESSION_EXPIRES_SECS,
            min_se: SESSION_MIN_SE_SECS,
            refresher: SESSION_REFRESHER,
        },
        tracing: Tracing {
            hep: Hep {
                endpoint: &telephony.hep_endpoint,
                version: 3,
                transport: "udp",
            },
        },
        metrics: Metrics {
            prometheus: Prometheus {
                listen: &telephony.metrics_listen,
                path: "/metrics",
            },
        },
        log: (telephony.log_format == crate::logging::LogFormat::Json)
            .then_some(Log { format: "json" }),
        cdr,
        app_clients,
        admin: Admin {
            listen: &telephony.admin_listen,
            auth: AdminAuth {
                token: telephony.admin_token.trim(),
                // Without this a token gates the DELETEs alone and every read stays open. See `Admin`.
                protect_reads: true,
            },
            // siphon-sip's own dashboard, which the release image can serve. Off, said outright.
            ui: AdminUi { enabled: false },
            // The only log surface siphon-sip has, and the token above is what lets it start.
            log_tail: AdminLogTail {
                enabled: true,
                max_streams: ADMIN_LOG_MAX_STREAMS,
                warn_capacity: ADMIN_LOG_WARN_RING,
                retain_level: ADMIN_LOG_RETAIN_LEVEL,
                retain_capacity: ADMIN_LOG_RETAIN_RING,
            },
            // siphon-pbx already captures this signalling over HEP, with retention. Off, said outright.
            capture: AdminCapture { enabled: false },
        },
        security: Security {
            trusted_cidrs: exempt_networks,
            rate_limit: RateLimit {
                window_secs: RATE_LIMIT_WINDOW_SECS,
                max_requests: RATE_LIMIT_MAX_REQUESTS,
                ban_duration_secs: RATE_LIMIT_BAN_SECS,
            },
            scanner_block: ScannerBlock {
                user_agents: SCANNER_USER_AGENTS.to_vec(),
            },
            failed_auth_ban: FailedAuthBan {
                threshold: FAILED_AUTH_BAN_THRESHOLD,
                window_secs: FAILED_AUTH_BAN_WINDOW_SECS,
                ban_duration_secs: FAILED_AUTH_BAN_DURATION_SECS,
                max_ban_duration_secs: FAILED_AUTH_BAN_MAX_DURATION_SECS,
            },
            apiban: apiban_api_key.map(|api_key| ApiBan { api_key }),
            firewall: telephony.kernel_firewall.then_some(Firewall {}),
        },
        extensions: Extensions {
            http: HTTP_EXTENSION_CONFIG,
        },
    };
    let yaml =
        serde_saphyr::to_string(&document).map_err(|error| RenderError::Yaml(error.to_string()))?;
    Ok(format!(
        "# Written by siphon-pbx. Changes made here are lost the next time it writes this file.\n{yaml}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn telephony() -> Telephony {
        Telephony {
            advertised_address: "192.0.2.10".to_owned(),
            local_domains: vec!["office.example.com".to_owned(), "192.0.2.10".to_owned()],
            sip_listen: "0.0.0.0:5060".to_owned(),
            script_path: "/etc/siphon/scripts/pbx_register.py".to_owned(),
            credentials_url: "postgresql://siphon_sip@postgres:5432/siphon_pbx".to_owned(),
            control_listen: "127.0.0.1:9092".to_owned(),
            control_app: "pbx".to_owned(),
            control_token: "3f9a0c5e7b1d".to_owned(),
            engine_address: "127.0.0.1:8081".to_owned(),
            engine_secret: "a1b2c3d4e5f6".to_owned(),
            hep_endpoint: "127.0.0.1:9060".to_owned(),
            metrics_listen: "0.0.0.0:8888".to_owned(),
            admin_listen: "127.0.0.1:9093".to_owned(),
            admin_token: "9f8e7d6c5b4a".to_owned(),
            tls_listen: "0.0.0.0:5061".to_owned(),
            ws_listen: "0.0.0.0:5080".to_owned(),
            registration_max_expires: DEFAULT_MAX_EXPIRES_SECS,
            gateway_url: Some("http://127.0.0.1:9109/internal/gateways".to_owned()),
            registrant_url: Some("http://127.0.0.1:9109/internal/registrants".to_owned()),
            registrant_lookup_url: Some(
                "http://127.0.0.1:9109/internal/registrants/lookup?aor={aor}".to_owned(),
            ),
            internal_auth_header: "Bearer test-token".to_owned(),
            sip_tls_proxy_cidrs: vec!["192.0.2.7/32".to_owned()],
            trunk_networks: Vec::new(),
            apiban_api_key: None,
            kernel_firewall: false,
            sip_product: crate::branding::DEFAULT_SIP_PRODUCT.to_owned(),
            isc_application_server: false,
            node_id: crate::instances::NodeId::default(),
            teams: None,
            whatsapp: None,
            cluster_listen: None,
            cluster_hop_profiles: false,
            registrar_store: None,
            recordings_dir: "/recordings".to_owned(),
            log_format: crate::logging::LogFormat::Pretty,
            cdr: None,
            digest_algorithms: DIGEST_ALGORITHMS.to_vec(),
            arnacon: None,
        }
    }

    #[test]
    fn every_siprec_session_is_offered_to_this_app_and_siphon_sip_stores_nothing_itself() {
        let config = parse(&telephony());
        let srs = &config["srs"];
        assert_eq!(srs["enabled"].as_bool(), Some(true));
        // The same app the calls reach, so the offer arrives on the connection siphon-pbx holds.
        assert_eq!(
            text(&srs["app"]),
            text(&config["control"]["apps"][0]["name"])
        );
        assert_eq!(text(&srs["recording_dir"]), "/recordings");
        assert_eq!(text(&srs["backend"]), "none");
        // Nothing else is set: a profile, a session limit or a file/http block would each be a setting
        // nothing here decided.
        let mut keys: Vec<&str> = srs
            .as_object()
            .expect("srs is a mapping")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["app", "backend", "enabled", "recording_dir"]);
    }

    /// The same settings for a deployment that is a Teams Direct Routing SBC.
    fn telephony_as_teams_sbc() -> Telephony {
        Telephony {
            teams: Some(TeamsSbc {
                listen: "0.0.0.0:5068".to_owned(),
                fqdn: "sbc.example.com".to_owned(),
                port: 5068,
                certificate: "/etc/siphon/teams/fullchain.pem".to_owned(),
                private_key: "/etc/siphon/teams/privkey.pem".to_owned(),
                signalling_networks: vec![
                    "52.112.0.0/14".to_owned(),
                    "52.120.0.0/14".to_owned(),
                    "2603:1063:400::/40".to_owned(),
                ],
                server_ca: None,
            }),
            ..telephony()
        }
    }

    fn rendered_as_teams_sbc() -> Value {
        let text =
            render(&telephony_as_teams_sbc()).unwrap_or_else(|error| panic!("render: {error}"));
        serde_saphyr::from_str(&text).unwrap_or_else(|error| panic!("not YAML: {error}\n{text}"))
    }

    /// The same settings with one carrier configured at `198.51.100.0/24` and another at one address.
    fn telephony_with_trunk_networks() -> Telephony {
        Telephony {
            trunk_networks: vec!["198.51.100.0/24".to_owned(), "203.0.113.9/32".to_owned()],
            ..telephony()
        }
    }

    /// The strings under `security.trusted_cidrs`.
    fn trusted_cidrs(config: &Value) -> Vec<&str> {
        config["security"]["trusted_cidrs"]
            .as_array()
            .unwrap_or_else(|| panic!("trusted_cidrs is not a sequence"))
            .iter()
            .map(text)
            .collect()
    }

    /// The strings under `listen.tls[0].proxy_protocol.from`.
    fn proxy_protocol_from(config: &Value) -> Vec<&str> {
        config["listen"]["tls"][0]["proxy_protocol"]["from"]
            .as_array()
            .unwrap_or_else(|| panic!("listen.tls[0].proxy_protocol.from is not a sequence"))
            .iter()
            .map(text)
            .collect()
    }

    fn rendered() -> Value {
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        yaml_value(&text)
    }

    fn yaml_value(text: &str) -> Value {
        serde_saphyr::from_str(text).unwrap_or_else(|error| panic!("not YAML: {error}\n{text}"))
    }

    #[test]
    fn apply_telephony_reads_the_admin_api_this_renders() {
        // apply-telephony asks siphon-sip to reload through the address and token in the very file it
        // applies, so it has to read what this writes, not a second idea of the shape.
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        let access = crate::siphon_sip_reload::admin_access(&text)
            .unwrap_or_else(|error| panic!("the admin API: {error}"));
        assert_eq!(access.base_url, "http://127.0.0.1:9093");
        let other = render(&Telephony {
            admin_listen: "127.0.42.1:9093".to_owned(),
            ..telephony()
        })
        .unwrap_or_else(|error| panic!("render: {error}"));
        assert_eq!(
            crate::siphon_sip_reload::admin_access(&other)
                .unwrap_or_else(|error| panic!("the admin API: {error}"))
                .base_url,
            "http://127.0.42.1:9093"
        );
    }

    #[test]
    fn without_the_internal_route_no_registrant_block_is_rendered() {
        let mut telephony = telephony();
        telephony.registrant_url = None;
        let text = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&text).unwrap_or_else(|error| panic!("not YAML: {error}"));
        assert!(
            config.get("registrant").is_none(),
            "with nowhere to read the trunks from, no registrant block may be rendered"
        );
    }

    #[test]
    fn the_http_extension_is_configured_so_the_script_can_reach_siphon_pbx() {
        let config = rendered();
        assert_eq!(text(&config["extensions"]["http"]), "/etc/siphon/http.yaml");
    }

    #[test]
    fn the_admin_api_listens_on_loopback_with_a_token_that_also_covers_the_reads() {
        let config = rendered();
        let admin = &config["admin"];
        assert_eq!(text(&admin["listen"]), "127.0.0.1:9093");
        // Not the metrics listener: that one is every interface, for the stack's Prometheus, and it
        // serves the scrape alone. Rendering one where the other was meant would either publish the
        // admin API or take the scrape behind a bearer token.
        assert_ne!(
            text(&admin["listen"]),
            text(&config["metrics"]["prometheus"]["listen"])
        );
        assert_eq!(text(&admin["auth"]["token"]), "9f8e7d6c5b4a");
        // The whole point: `protect_reads` defaults to false upstream, so a token without it gates the
        // DELETEs and leaves every registration, live call and ban readable.
        assert_eq!(
            admin["auth"]["protect_reads"].as_bool(),
            Some(true),
            "without protect_reads every GET under /admin stays open"
        );
    }

    #[test]
    fn the_admin_token_is_a_literal_and_never_an_environment_variable() {
        // siphon-sip expands `${VAR}` before parsing the YAML, an unset variable expands to the empty
        // string, and an empty token is treated as no authentication at all — so the one shape that
        // silently disables the admin API's auth is a variable reference.
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        let admin = text
            .split("\nadmin:\n")
            .nth(1)
            .unwrap_or_else(|| panic!("no admin block in\n{text}"));
        assert!(
            !admin.contains("${"),
            "the admin block expands a variable:\n{admin}"
        );
        assert_eq!(
            render(&Telephony {
                admin_token: "${ADMIN_TOKEN}".to_owned(),
                ..telephony()
            }),
            Err(RenderError::Expansion {
                field: "admin API token"
            })
        );
    }

    #[test]
    fn the_log_tail_is_on_and_siphon_sips_own_dashboard_and_capture_are_off() {
        let config = rendered();
        let admin = &config["admin"];
        // On, and only servable because a token is configured: siphon-sip refuses the log stream
        // outright when `admin.auth.token` is unset.
        assert_eq!(admin["log_tail"]["enabled"].as_bool(), Some(true));
        assert_eq!(
            admin["log_tail"]["max_streams"].as_u64(),
            Some(ADMIN_LOG_MAX_STREAMS as u64)
        );
        // The retain ring is what makes this a log rather than a list of complaints. Without
        // `retain_level` siphon-sip formats nothing below WARN at all while nobody is tailing, so an empty
        // answer could not be told from a node that had logged nothing.
        assert_eq!(
            admin["log_tail"]["retain_level"].as_str(),
            Some(ADMIN_LOG_RETAIN_LEVEL)
        );
        // Both capacities written out, because each is memory siphon-sip pins, and in separate rings so
        // that turning `info` on cannot evict a warning.
        assert_eq!(
            admin["log_tail"]["warn_capacity"].as_u64(),
            Some(ADMIN_LOG_WARN_RING as u64)
        );
        assert_eq!(
            admin["log_tail"]["retain_capacity"].as_u64(),
            Some(ADMIN_LOG_RETAIN_RING as u64)
        );
        // Off, and said outright rather than left absent: the release image is built with the `ui`
        // feature, so an undecided key would let the stock image serve a second console.
        assert_eq!(admin["ui"]["enabled"].as_bool(), Some(false));
        assert_eq!(admin["capture"]["enabled"].as_bool(), Some(false));
        // Neither of the two blocks that would change how the listener is reached.
        assert!(
            admin.get("cors").is_none(),
            "CORS would let a browser read it cross-origin"
        );
        assert!(admin.get("tls").is_none());
    }

    #[test]
    fn an_admin_address_siphon_sip_would_not_bind_is_refused_here_instead() {
        // Each of these makes siphon-sip refuse its own configuration and exit, so the failure would be a
        // stack that never takes a call, with the reason only in a container log nobody is reading.
        for refused in [
            "localhost:9093",
            "siphon-sip:9093",
            ":9093",
            "127.0.0.1",
            "9093",
            "",
            "::1:9093",
        ] {
            let error = render(&Telephony {
                admin_listen: refused.to_owned(),
                ..telephony()
            })
            .expect_err(&format!("{refused:?} was accepted"));
            assert!(
                matches!(error, RenderError::AdminListen { ref value, .. } if value == refused),
                "{refused:?} gave {error}"
            );
        }
        // The positive control: the shapes a `SocketAddr` does accept are rendered, so the refusals
        // above are about the value and not about the check being unreachable.
        for accepted in [
            "127.0.0.1:9093",
            "0.0.0.0:1",
            "[::1]:9093",
            "192.0.2.10:65535",
        ] {
            let rendered = render(&Telephony {
                admin_listen: accepted.to_owned(),
                ..telephony()
            })
            .unwrap_or_else(|error| panic!("{accepted:?} was refused: {error}"));
            let config: Value = serde_saphyr::from_str(&rendered)
                .unwrap_or_else(|error| panic!("not YAML: {error}"));
            assert_eq!(text(&config["admin"]["listen"]), accepted);
        }
    }

    #[test]
    fn an_admin_api_with_no_token_is_refused_rather_than_written_unauthenticated() {
        for blank in ["", "   ", "\n"] {
            assert_eq!(
                render(&Telephony {
                    admin_token: blank.to_owned(),
                    ..telephony()
                }),
                Err(RenderError::NoAdminToken),
                "{blank:?} was accepted as a token"
            );
        }
        // The positive control, on the same path: a token renders, so the refusals are the blank value
        // and not the admin block being unreachable.
        let config = rendered();
        assert_eq!(text(&config["admin"]["auth"]["token"]), "9f8e7d6c5b4a");
    }

    #[test]
    fn the_trunks_to_register_to_are_polled_from_siphon_pbx() {
        let config = rendered();
        assert_eq!(text(&config["registrant"]["backend"]), "http");
        let source = &config["registrant"]["http"];
        assert_eq!(
            text(&source["url"]),
            "http://127.0.0.1:9109/internal/registrants"
        );
        assert_eq!(text(&source["auth_header"]), "Bearer test-token");
        // A backstop rather than the mechanism: siphon-pbx asks for a re-read on every trunk write.
        assert_eq!(source["refresh_secs"].as_u64(), Some(60));
        assert_eq!(source["timeout_ms"].as_u64(), Some(2_000));
    }

    /// The half of the change that makes the other half work. siphon-sip's reconcile owns only the
    /// entries it created: an AoR a static `entries` row already holds is refused with a warning and
    /// left alone, so one entry left in this file would pin that trunk to the credentials the file
    /// was rendered with and quietly undo the polling for it.
    #[test]
    fn no_trunk_is_written_into_the_file_beside_the_polled_source() {
        let config = rendered();
        // First that there is a block at all: `[...].get(...)` on an absent key answers `None` too, so
        // without this the assertion below would hold just as well for no `registrant` block.
        assert_eq!(text(&config["registrant"]["backend"]), "http");
        assert!(
            config["registrant"].get("entries").is_none(),
            "a static entry would make the polled source inert for that trunk"
        );
    }

    /// Both polls carry the one shared token, so a deployment cannot end up with a carrier list it
    /// can read and a trunk list it cannot.
    #[test]
    fn the_carrier_and_trunk_polls_present_the_same_token() {
        let config = rendered();
        assert_eq!(
            text(&config["gateway"]["http"]["auth_header"]),
            text(&config["registrant"]["http"]["auth_header"])
        );
    }

    fn text(value: &Value) -> &str {
        value
            .as_str()
            .unwrap_or_else(|| panic!("{value:?} is not a string"))
    }

    /// Written against a literal, and the key must be there: siphon-sip's own default is no cache, so an
    /// absent key would leave the choice to whoever changes that default. The cache is on because every
    /// credential write flushes it ([`crate::system::credential_cache`]); five minutes bounds a flush that
    /// never arrives.
    #[test]
    fn a_credential_lookup_is_cached_for_five_minutes_as_the_backstop_to_flushing_it() {
        let config = rendered();
        let database = &config["auth"]["database"];
        assert!(
            database.get("cache_ttl_secs").is_some(),
            "the cache length is left to siphon-sip's default: {database:?}"
        );
        assert_eq!(database["cache_ttl_secs"].as_u64(), Some(300));
    }

    /// Written against literals, and both keys must be there: without `identity_column` siphon-sip reads every
    /// column besides the hashes as a credential and refuses the query, and without `expires_column` a device
    /// credential given a lifetime would never lapse. The column names are the ones the query selects.
    #[test]
    fn a_device_credential_maps_to_its_extension_and_lapses_through_the_two_columns_siphon_sip_reads()
     {
        let config = rendered();
        let database = &config["auth"]["database"];
        assert_eq!(text(&database["identity_column"]), "identity");
        assert_eq!(text(&database["expires_column"]), "expires_at");
        let query = text(&database["query"]);
        for column in ["ha1_md5", "ha1_sha256", "identity", "expires_at"] {
            assert!(query.contains(column), "{column} is not selected: {query}");
        }
        // The two never name the same column (siphon-sip refuses that), and neither is a hash.
        assert_ne!(
            database["identity_column"], database["expires_column"],
            "one column cannot be the identity and the expiry"
        );
    }

    #[test]
    fn every_setting_siphon_pbx_controls_is_under_the_key_siphon_sip_reads() {
        let config = rendered();
        assert_eq!(text(&config["listen"]["udp"][0]), "0.0.0.0:5060");
        assert_eq!(text(&config["listen"]["tcp"][0]), "0.0.0.0:5060");
        // The re-encrypted hop from the TLS proxy lands on the TLS listener, whose certificate is the
        // internal self-signed pair the compose stack generates.
        assert_eq!(text(&config["listen"]["tls"][0]["address"]), "0.0.0.0:5061");
        assert_eq!(
            text(&config["tls"]["certificate"]),
            "/etc/siphon/tls/tls.crt"
        );
        assert_eq!(
            text(&config["tls"]["private_key"]),
            "/etc/siphon/tls/tls.key"
        );
        assert_eq!(text(&config["domain"]["local"][0]), "office.example.com");
        assert_eq!(text(&config["domain"]["local"][1]), "192.0.2.10");
        assert_eq!(text(&config["advertised_address"]), "192.0.2.10");
        assert_eq!(
            text(&config["script"]["path"]),
            "/etc/siphon/scripts/pbx_register.py"
        );
        // REGISTER authenticates against the sip_credentials view as pre-hashed HA1s.
        assert_eq!(text(&config["auth"]["backend"]), "database");
        assert_eq!(
            text(&config["auth"]["database"]["url"]),
            "postgresql://siphon_sip@postgres:5432/siphon_pbx"
        );
        assert_eq!(text(&config["auth"]["database"]["query"]), CREDENTIAL_QUERY);
        assert_eq!(config["auth"]["database"]["ha1"].as_bool(), Some(true));
        // The challenge offers the algorithms the view holds a hash for and no other, weakest first.
        // Written against literals: the query and the list have to agree, and a constant compared
        // with itself would agree with anything.
        let offered: Vec<&str> = config["auth"]["algorithms"]
            .as_array()
            .expect("auth.algorithms is a list")
            .iter()
            .map(text)
            .collect();
        assert_eq!(offered, ["MD5", "SHA-256"]);
        for column in ["ha1_md5", "ha1_sha256"] {
            assert!(
                CREDENTIAL_QUERY.contains(column),
                "{column} is not selected"
            );
        }
        assert!(!CREDENTIAL_QUERY.contains("ha1_sha512_256"));
        assert_eq!(text(&config["registrar"]["backend"]), "memory");
        assert_eq!(text(&config["control"]["listen"]), "127.0.0.1:9092");
        let app = &config["control"]["apps"][0];
        assert_eq!(text(&app["name"]), "pbx");
        assert_eq!(text(&app["token"]), "3f9a0c5e7b1d");
        assert_eq!(app["per_call_connect"].as_bool(), Some(false));
        assert_eq!(text(&app["on_lost"]), "hangup");
        // Calls reach the control app with no script: the inbound handoff, un-answered.
        // The application-level events this app is pushed: `dialog`, which the busy lamp is served from
        // (and which makes siphon-sip Record-Route a tracked INVITE), and the two registration classes,
        // which are where this node's registration state comes from — subscribing to them is also what
        // lets the app read the whole state with the `registrations` and `outbound_registrations` verbs,
        // which siphon-sip refuses `forbidden` otherwise. Nothing else: a class nothing reads is a change
        // to what siphon-sip does for no reason.
        let events = config["control"]["apps"][0]["events"]
            .as_array()
            .expect("the app's event classes are a list");
        assert_eq!(
            events.iter().map(text).collect::<Vec<_>>(),
            vec!["dialog", "registration", "outbound_registration"],
            "exactly the classes this release consumes are subscribed to"
        );
        assert_eq!(text(&config["control"]["inbound"]["app"]), "pbx");
        assert_eq!(text(&config["control"]["inbound"]["mode"]), "deferred");
        assert_eq!(
            config["control"]["limits"]["handoff_deadline_ms"].as_u64(),
            Some(3_000)
        );
        assert_eq!(text(&config["media"]["backend"]), "siphon-rtp");
        assert_eq!(
            text(&config["media"]["siphon_rtp"]["address"]),
            "127.0.0.1:8081"
        );
        assert_eq!(
            text(&config["media"]["siphon_rtp"]["control_secret"]),
            "a1b2c3d4e5f6"
        );
        assert_eq!(
            text(&config["tracing"]["hep"]["endpoint"]),
            "127.0.0.1:9060"
        );
        assert_eq!(text(&config["tracing"]["hep"]["transport"]), "udp");
        assert_eq!(
            text(&config["metrics"]["prometheus"]["listen"]),
            "0.0.0.0:8888"
        );
    }

    #[test]
    fn nothing_else_is_set() {
        let config = rendered();
        let mut keys: Vec<&str> = config
            .as_object()
            .unwrap_or_else(|| panic!("the document is not a mapping"))
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "admin",
                "advertised_address",
                "auth",
                "b2bua",
                "control",
                "domain",
                "extensions",
                "gateway",
                "listen",
                "media",
                "metrics",
                "registrant",
                "registrar",
                "script",
                "security",
                "server",
                "session_timer",
                "srs",
                "tls",
                "tracing"
            ]
        );
    }

    #[test]
    fn the_carriers_are_read_from_siphon_pbx_rather_than_this_file() {
        let config = rendered();
        let gateway = &config["gateway"];
        assert_eq!(text(&gateway["backend"]), "http");
        assert_eq!(
            text(&gateway["http"]["url"]),
            "http://127.0.0.1:9109/internal/gateways"
        );
        assert_eq!(text(&gateway["http"]["auth_header"]), "Bearer test-token");
        // What makes a trunk added in the UI work promptly is no longer this interval: siphon-pbx asks
        // siphon-sip to re-read both sources on every trunk write (`system::refresh`), and this is the
        // backstop for a refresh that did not arrive. So the assertion is that the backstop is still a
        // backstop — a trunk change lands inside a few minutes even with the refresh broken — rather
        // than that it is quick, which is now somebody else's job.
        assert!(
            gateway["http"]["refresh_secs"]
                .as_u64()
                .is_some_and(|seconds| (15..=300).contains(&seconds)),
            "the carriers are re-read on a sane backstop: {:?}",
            gateway["http"]["refresh_secs"]
        );
    }

    #[test]
    fn a_carrier_leg_is_offered_plain_rtp_and_a_phone_leg_the_secure_one() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for direction in ["offer", "answer"] {
            for carrier in [TRUNK_PROFILE, PHONE_TO_TRUNK_PROFILE] {
                assert_eq!(
                    text(&profiles[carrier][direction]["transport_protocol"]),
                    "RTP/AVP",
                    "a carrier takes plain RTP ({carrier}, {direction})"
                );
            }
            assert_eq!(
                text(&profiles[PHONE_PROFILE][direction]["transport_protocol"]),
                "RTP/SAVP",
                "a phone that asked for SRTP gets it back ({direction})"
            );
            // Both replace the connection address, so a phone's private one never leaves the building.
            let replaced: Vec<&str> = profiles[TRUNK_PROFILE][direction]["replace"]
                .as_array()
                .unwrap_or_else(|| panic!("replace is not a sequence"))
                .iter()
                .map(text)
                .collect();
            assert!(
                replaced.contains(&"session-connection"),
                "the relay owns the connection address ({direction})"
            );
        }
        // The single anchored leg names no transport: it keeps whatever the one side asked for.
        for anchor in [ANCHOR_PROFILE, PHONE_ANCHOR_PROFILE] {
            for direction in ["offer", "answer"] {
                assert!(
                    profiles[anchor][direction]["transport_protocol"].is_null(),
                    "the prompt anchor does not force a transport ({anchor}, {direction})"
                );
            }
        }
    }

    #[test]
    fn a_carrier_that_takes_srtp_gets_it_without_the_caller_being_answered_with_it() {
        // The two halves of a dial's profile face different parties: the `offer` half shapes what the
        // **dialled** party is offered and the `answer` half what the **caller** is answered with. So a
        // carrier's own setting must reach its half and stop there. Building both halves from one
        // transport argument — which is what the carrier profiles used to be built with — would answer
        // the caller with SRTP because the carrier wanted it, which is the fault this change undoes in
        // the other direction: one input deciding two parties.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for carrier in [TRUNK_SRTP_PROFILE, PHONE_TO_TRUNK_SRTP_PROFILE] {
            assert_eq!(
                text(&profiles[carrier]["offer"]["transport_protocol"]),
                "RTP/SAVP",
                "the carrier asked for SRTP, and the offer half is the carrier's ({carrier})"
            );
            assert_eq!(
                text(&profiles[carrier]["answer"]["transport_protocol"]),
                "RTP/AVP",
                "the answer half is the CALLER's, and the carrier's setting has no say over it \
                 ({carrier})"
            );
        }
        // The plain pair is unchanged by this existing, which is what says no working carrier moves:
        // both halves are byte-identical to the profile of the same name before the SRTP pair existed.
        for carrier in [TRUNK_PROFILE, PHONE_TO_TRUNK_PROFILE] {
            for half in ["offer", "answer"] {
                assert_eq!(
                    text(&profiles[carrier][half]["transport_protocol"]),
                    "RTP/AVP",
                    "a plain carrier trunk is offered exactly what it always was ({carrier}, {half})"
                );
            }
        }
        // And the pairs differ only in the carrier's half: the source hint, the gate and the rewrites
        // are the same, so choosing between them cannot change anything about the caller's leg.
        for (plain, secure) in [
            (TRUNK_PROFILE, TRUNK_SRTP_PROFILE),
            (PHONE_TO_TRUNK_PROFILE, PHONE_TO_TRUNK_SRTP_PROFILE),
        ] {
            assert_eq!(
                profiles[plain]["answer"], profiles[secure]["answer"],
                "the caller's half must not move with the carrier's setting ({plain} vs {secure})"
            );
            for field in ["received_from", "flags", "replace", "ice", "dtls"] {
                assert_eq!(
                    profiles[plain]["offer"][field], profiles[secure]["offer"][field],
                    "only the transport differs between {plain} and {secure} ({field})"
                );
            }
            assert_ne!(
                profiles[plain]["offer"]["transport_protocol"],
                profiles[secure]["offer"]["transport_protocol"],
                "…and the transport really does differ, or there is one profile wearing two names"
            );
        }
    }

    #[test]
    fn no_carrier_profile_opens_its_gate_or_hints_the_carriers_own_leg() {
        // `symmetric` is read from the `answer` half and applied to BOTH legs, so there is no way to
        // set it here that does not open a public carrier's gate — which is the RTPBleed hole, where
        // whoever sends first both injects audio and locks the real carrier out. And the carrier's own
        // half takes no source hint: it signals an address its media really leaves, so a hint would
        // substitute a guess for a fact.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for carrier in [
            TRUNK_PROFILE,
            TRUNK_SRTP_PROFILE,
            PHONE_TO_TRUNK_PROFILE,
            PHONE_TO_TRUNK_SRTP_PROFILE,
        ] {
            for half in ["offer", "answer"] {
                assert!(
                    profiles[carrier][half]["flags"].is_null(),
                    "a carrier profile sets no gate flag at all ({carrier}, {half})"
                );
            }
            assert!(
                profiles[carrier]["answer"]["received_from"].is_null(),
                "the answer half gates the CARRIER, which keeps the gate its own SDP earns ({carrier})"
            );
        }
        // The caller's half is hinted for a phone of ours and not otherwise, on both transports.
        for hinted in [PHONE_TO_TRUNK_PROFILE, PHONE_TO_TRUNK_SRTP_PROFILE] {
            assert_eq!(
                profiles[hinted]["offer"]["received_from"].as_bool(),
                Some(true),
                "a phone of ours is behind NAT and its own leg needs the hint ({hinted})"
            );
        }
        for unhinted in [TRUNK_PROFILE, TRUNK_SRTP_PROFILE] {
            assert!(
                profiles[unhinted]["offer"]["received_from"].is_null(),
                "a caller that is not one of our phones signals an address it really sends from \
                 ({unhinted})"
            );
        }
    }

    #[test]
    fn each_presets_audio_values_are_what_its_rendered_profiles_write() {
        // The console shows a preset's values and the brief tells a bot what it was given, both from
        // `voice_bot_audio::preset`. Held here to what this renderer writes into siphon-sip's file, read back
        // from the rendered YAML the way the engine reads it (a switch it leaves out is off, a number it leaves
        // out is the engine's default), so the two cannot come to disagree.
        use crate::voice_bot_audio::{self, AudioSettings, ENGINE_DEFAULTS, Setting};
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for media in BotMedia::ALL {
            let expected = voice_bot_audio::effective(media, &AudioSettings::default());
            for registered_phone in [false, true] {
                let name = voice_bot_profile_name(media, registered_phone);
                for half in ["offer", "answer"] {
                    let flags = &profiles[name][half];
                    for setting in Setting::ALL {
                        let written = &flags[setting.name()];
                        let read = if written.is_null() {
                            ENGINE_DEFAULTS.value_of(setting)
                        } else {
                            written.clone()
                        };
                        assert_eq!(
                            read,
                            expected.value_of(setting),
                            "{name} {half} {}",
                            setting.name()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_voice_bot_profiles_carry_the_knobs_a_bot_cannot_work_without() {
        // Each of these decides whether a bot works at all rather than how well, and none is on by
        // default: siphon-sip's own built-in profile sets neither the source hint nor the wire rate, and a
        // leg missing the hint hands the bot silence from every phone behind NAT while every counter on
        // the call reads healthy.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for name in [VOICE_BOT_PROFILE, PHONE_VOICE_BOT_PROFILE] {
            for half in ["offer", "answer"] {
                let flags = &profiles[name][half];
                assert_eq!(
                    flags["ws_vad"].as_bool(),
                    Some(true),
                    "{name}'s {half}: the engine's detector is what drives the bot's turn taking"
                );
                assert_eq!(flags["ws_barge_in"].as_bool(), Some(true), "{name} {half}");
                assert_eq!(
                    flags["echo_cancellation"].as_bool(),
                    Some(true),
                    "{name}'s {half}: under barge-in the bot's own echo reads as the caller interrupting"
                );
                assert_eq!(
                    flags["noise_suppression"].as_bool(),
                    Some(true),
                    "{name} {half}"
                );
                assert_eq!(
                    flags["ws_vad_engine"].as_str(),
                    Some("neural"),
                    "{name}'s {half}: the energy detector cannot tell the bot's echo from speech"
                );
                assert_eq!(
                    flags["ws_vad_min_speech_ms"].as_u64(),
                    Some(100),
                    "{name} {half}"
                );
                // 8 or 16 kHz and nothing else: the canceller and the suppressor exist at those two rates
                // only, so a third would silently leave the uplink uncancelled.
                assert_eq!(
                    flags["ws_sample_rate"].as_u64(),
                    Some(16_000),
                    "{name}'s {half}: the wire rate the bot's pipeline runs at"
                );
                // The leg keeps whatever the caller asked for, so an SRTP desk phone stays on SRTP: the
                // engine terminates it and decrypts before the bot hears anything.
                assert!(
                    flags["transport_protocol"].is_null(),
                    "{name}'s {half}: a bot leg does not force a transport"
                );
                // The gate flag, which on a takeover is load-bearing: its wiring reads the gate from
                // the profile (`bridge_source_filter`), unlike the locally answered leg that is gated
                // `Exact` regardless. Without it the bot hears nothing from a phone whose media leaves a
                // different address than its signalling.
                let gates: Vec<&str> = flags["flags"]
                    .as_array()
                    .unwrap_or_else(|| panic!("a bot leg names no gate ({name} {half})"))
                    .iter()
                    .map(text)
                    .collect();
                assert_eq!(gates, vec![PHONE_GATE], "{name} {half}");
            }
        }

        // The source hint is the one thing the two differ on, and it sits on the `answer` half alone:
        // that is the half siphon-sip reads for an anchored answer, and the `offer` half would face a
        // second party if the call ever grew one. The same rule the prompt anchors follow.
        assert_eq!(
            profiles[PHONE_VOICE_BOT_PROFILE]["answer"]["received_from"].as_bool(),
            Some(true),
            "one of our own phones signals a LAN address, so its leg needs the hint"
        );
        assert!(
            profiles[PHONE_VOICE_BOT_PROFILE]["offer"]["received_from"].is_null(),
            "the offer half would aim the hint at whoever turns up later"
        );
        // A carrier is deliberately left without it: it signals an address its media really leaves, so
        // hinting that would be a guess rather than a fix.
        for half in ["offer", "answer"] {
            assert!(
                profiles[VOICE_BOT_PROFILE][half]["received_from"].is_null(),
                "a caller that is not one of our phones takes no hint ({half})"
            );
        }

        // And the knobs stay off everywhere else: turning a canceller or a detector on for a prompt leg or
        // a carrier bridge would change what every existing call sounds like.
        for other in [
            ANCHOR_PROFILE,
            PHONE_ANCHOR_PROFILE,
            TRUNK_PROFILE,
            PHONE_PROFILE,
            PHONE_TO_TRUNK_PROFILE,
        ] {
            for half in ["offer", "answer"] {
                for knob in [
                    "ws_vad",
                    "ws_barge_in",
                    "echo_cancellation",
                    "noise_suppression",
                    "ws_vad_engine",
                    "ws_vad_min_speech_ms",
                    "ws_sample_rate",
                ] {
                    assert!(
                        profiles[other][half][knob].is_null(),
                        "{other}'s {half} half should not set {knob}"
                    );
                }
            }
        }
    }
    /// The two `engine_turns` profiles as every release before the media setting rendered them, written out
    /// rather than built from the code under test: changing a knob on them changes what every existing bot
    /// hears, and restarts siphon-sip on deploy for a change nobody asked for.
    fn engine_turns_profile(phone: bool) -> Value {
        let half = |received_from: bool| {
            let mut flags = serde_json::json!({
                "ice": "remove",
                "dtls": "off",
                "replace": ["origin"],
                "flags": ["symmetric"],
                "noise_suppression": true,
                "echo_cancellation": true,
                "ws_vad": true,
                "ws_barge_in": true,
                "ws_vad_engine": "neural",
                "ws_vad_min_speech_ms": 100,
                "ws_sample_rate": 16000,
            });
            if received_from {
                flags["received_from"] = serde_json::json!(true);
            }
            flags
        };
        serde_json::json!({ "offer": half(false), "answer": half(phone) })
    }

    #[test]
    fn the_engine_turns_profiles_are_exactly_what_every_bot_had() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        assert_eq!(profiles[VOICE_BOT_PROFILE], engine_turns_profile(false));
        assert_eq!(
            profiles[PHONE_VOICE_BOT_PROFILE],
            engine_turns_profile(true)
        );
    }

    #[test]
    fn the_engine_turns_profiles_render_byte_for_byte_as_before() {
        // As text, copied from the file the release before the media setting rendered: the profiles every
        // existing bot is answered with must not move by a byte, or a deploy restarts siphon-sip for a change
        // nobody asked for. The four new profiles are the only lines the upgrade adds.
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        let phone_voice_bot = concat!(
            "    phone_voice_bot:\n",
            "      offer:\n",
            "        ice: remove\n",
            "        dtls: \"off\"\n",
            "        replace:\n",
            "        - origin\n",
            "        flags:\n",
            "        - symmetric\n",
            "        noise_suppression: true\n",
            "        echo_cancellation: true\n",
            "        ws_vad: true\n",
            "        ws_barge_in: true\n",
            "        ws_vad_engine: neural\n",
            "        ws_vad_min_speech_ms: 100\n",
            "        ws_sample_rate: 16000\n",
            "      answer:\n",
            "        ice: remove\n",
            "        dtls: \"off\"\n",
            "        replace:\n",
            "        - origin\n",
            "        flags:\n",
            "        - symmetric\n",
            "        received_from: true\n",
            "        noise_suppression: true\n",
            "        echo_cancellation: true\n",
            "        ws_vad: true\n",
            "        ws_barge_in: true\n",
            "        ws_vad_engine: neural\n",
            "        ws_vad_min_speech_ms: 100\n",
            "        ws_sample_rate: 16000\n",
        );
        let voice_bot = concat!(
            "    voice_bot:\n",
            "      offer:\n",
            "        ice: remove\n",
            "        dtls: \"off\"\n",
            "        replace:\n",
            "        - origin\n",
            "        flags:\n",
            "        - symmetric\n",
            "        noise_suppression: true\n",
            "        echo_cancellation: true\n",
            "        ws_vad: true\n",
            "        ws_barge_in: true\n",
            "        ws_vad_engine: neural\n",
            "        ws_vad_min_speech_ms: 100\n",
            "        ws_sample_rate: 16000\n",
            "      answer:\n",
            "        ice: remove\n",
            "        dtls: \"off\"\n",
            "        replace:\n",
            "        - origin\n",
            "        flags:\n",
            "        - symmetric\n",
            "        noise_suppression: true\n",
            "        echo_cancellation: true\n",
            "        ws_vad: true\n",
            "        ws_barge_in: true\n",
            "        ws_vad_engine: neural\n",
            "        ws_vad_min_speech_ms: 100\n",
            "        ws_sample_rate: 16000\n",
        );
        assert!(
            text.contains(phone_voice_bot),
            "phone_voice_bot moved:\n{text}"
        );
        assert!(text.contains(voice_bot), "voice_bot moved:\n{text}");
    }

    #[test]
    fn the_bot_turns_profiles_keep_the_line_and_hand_the_turns_to_the_bot() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for (name, phone) in [
            (VOICE_BOT_BOT_TURNS_PROFILE, false),
            (PHONE_VOICE_BOT_BOT_TURNS_PROFILE, true),
        ] {
            for half in ["offer", "answer"] {
                let flags = &profiles[name][half];
                // The line's: echo of the bot's own voice is only the engine's to take out, and the wire rate
                // is the timing the bot's pipeline was built for.
                assert_eq!(
                    flags["echo_cancellation"].as_bool(),
                    Some(true),
                    "{name} {half}"
                );
                assert_eq!(
                    flags["ws_sample_rate"].as_u64(),
                    Some(16_000),
                    "{name} {half}"
                );
                // The bot's: a second detector, a second barge-in and a second suppressor are what the setting
                // exists to remove.
                for knob in [
                    "noise_suppression",
                    "ws_vad",
                    "ws_barge_in",
                    "ws_vad_engine",
                    "ws_vad_min_speech_ms",
                ] {
                    assert!(flags[knob].is_null(), "{name}'s {half} sets {knob}");
                }
                // Whether the bot hears the caller at all is not part of the choice: the gate and the
                // origin rewrite are the engine_turns pair's.
                assert_eq!(
                    flags["flags"],
                    serde_json::json!([PHONE_GATE]),
                    "{name} {half}"
                );
                assert_eq!(
                    flags["replace"],
                    serde_json::json!(["origin"]),
                    "{name} {half}"
                );
            }
            assert_eq!(
                profiles[name]["answer"]["received_from"].as_bool(),
                phone.then_some(true),
                "{name}: the hint follows the caller, as on the engine_turns pair"
            );
            assert!(profiles[name]["offer"]["received_from"].is_null(), "{name}");
        }
    }

    #[test]
    fn the_raw_profiles_carry_nothing_but_the_wire_rate() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for (name, phone) in [
            (VOICE_BOT_RAW_PROFILE, false),
            (PHONE_VOICE_BOT_RAW_PROFILE, true),
        ] {
            for half in ["offer", "answer"] {
                let mut expected = serde_json::json!({
                    "ice": "remove",
                    "dtls": "off",
                    "replace": ["origin"],
                    "flags": ["symmetric"],
                    "ws_sample_rate": 16000,
                });
                if phone && half == "answer" {
                    expected["received_from"] = serde_json::json!(true);
                }
                assert_eq!(profiles[name][half], expected, "{name} {half}");
            }
        }
    }

    #[test]
    fn every_profile_the_hand_over_can_name_is_rendered() {
        // siphon-sip refuses a profile it was not started with, so a name the rule answers that the renderer
        // did not write is every such call failing on the wire.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        let mut named = std::collections::BTreeSet::new();
        for media in BotMedia::ALL {
            for phone in [false, true] {
                let name = voice_bot_profile_name(media, phone);
                assert!(profiles[name].is_object(), "{name} is not rendered");
                named.insert(name);
            }
        }
        // Six distinct names: no two settings share a profile by accident.
        assert_eq!(named.len(), 6, "{named:?}");
        assert_eq!(
            voice_bot_profile_name(BotMedia::EngineTurns, false),
            "voice_bot"
        );
        assert_eq!(
            voice_bot_profile_name(BotMedia::EngineTurns, true),
            "phone_voice_bot"
        );
        assert_eq!(
            voice_bot_profile_name(BotMedia::BotTurns, false),
            "voice_bot_bot_turns"
        );
        assert_eq!(
            voice_bot_profile_name(BotMedia::BotTurns, true),
            "phone_voice_bot_bot_turns"
        );
        assert_eq!(
            voice_bot_profile_name(BotMedia::Raw, false),
            "voice_bot_raw"
        );
        assert_eq!(
            voice_bot_profile_name(BotMedia::Raw, true),
            "phone_voice_bot_raw"
        );
    }

    #[test]
    fn a_phone_leg_latches_onto_where_its_media_really_comes_from() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for direction in ["offer", "answer"] {
            let gates: Vec<&str> = profiles[PHONE_PROFILE][direction]["flags"]
                .as_array()
                .unwrap_or_else(|| panic!("the phone leg names no flags ({direction})"))
                .iter()
                .map(text)
                .collect();
            assert!(
                gates.contains(&PHONE_GATE),
                "a phone behind NAT answers with its LAN address, so its leg latches ({direction})"
            );
            // The weakest gate is set on the one profile that cannot do without it, and nowhere else.
            // It cannot be narrowed to one leg, so a profile whose dialled party is a carrier never
            // carries it: that would take the carrier's gate off too.
            for carrier in [TRUNK_PROFILE, PHONE_TO_TRUNK_PROFILE] {
                assert!(
                    profiles[carrier][direction]["flags"].is_null(),
                    "a carrier signals a routable address and keeps the strict gate \
                     ({carrier}, {direction})"
                );
            }
            // Both anchors keep the strict gate. On a single-leg call siphon-rtp does not consult the
            // gate policy at all, so `symmetric` here would read as a loosening that never happens.
            for anchor in [ANCHOR_PROFILE, PHONE_ANCHOR_PROFILE] {
                assert!(
                    profiles[anchor][direction]["flags"].is_null(),
                    "the prompt anchor keeps the strict gate ({anchor}, {direction})"
                );
            }
        }
    }

    #[test]
    fn a_phone_leg_is_aimed_at_the_address_its_signalling_came_from() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for direction in ["offer", "answer"] {
            assert_eq!(
                profiles[PHONE_PROFILE][direction]["received_from"].as_bool(),
                Some(true),
                "the relay aims at the phone's real address, not the LAN address it signalled \
                 ({direction})"
            );
            // A carrier's media often leaves a different address than its signalling, so it takes no
            // hint — on a bridged leg here, and on the prompt anchor it is answered with (the anchor a
            // phone's own call takes is [`PHONE_ANCHOR_PROFILE`], asserted on its own below).
            assert!(
                profiles[TRUNK_PROFILE][direction]["received_from"].is_null(),
                "a carrier leg carries no source hint ({direction})"
            );
            assert!(
                profiles[ANCHOR_PROFILE][direction]["received_from"].is_null(),
                "the anchor a caller that is not one of our phones is answered with carries no source \
                 hint ({direction})"
            );
        }
        // The hint tightens where the relay aims; it does not tighten the gate, which stays open until a
        // live NATed call proves a phone's media leaves the address its signalling did.
        for direction in ["offer", "answer"] {
            let gates: Vec<&str> = profiles[PHONE_PROFILE][direction]["flags"]
                .as_array()
                .unwrap_or_else(|| panic!("the phone leg names no flags ({direction})"))
                .iter()
                .map(text)
                .collect();
            assert!(gates.contains(&PHONE_GATE), "{direction}");
        }
    }

    #[test]
    fn a_call_out_from_a_phone_gates_the_callers_own_leg_on_where_its_signalling_came_from() {
        // The one-way-audio fault. A call out was dialled with a profile whose two halves were written
        // as copies of each other, so it described the carrier twice and the caller never: the caller's
        // leg — a phone behind NAT — was gated on the private address it put in `c=`, which matches
        // nothing it ever sends. Every packet it sent was refused at the relay's source gate and the
        // called party heard silence for the whole call, with the SDP correct on both legs, the call
        // answered, and only one per-leg counter to show it.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        let out_from_phone = &profiles[PHONE_TO_TRUNK_PROFILE];
        assert_eq!(
            out_from_phone["offer"]["received_from"].as_bool(),
            Some(true),
            "the offer half's hint is the caller's address, so it gates the phone's own leg"
        );
        assert!(
            out_from_phone["answer"]["received_from"].is_null(),
            "the answer half's hint is the carrier's, whose media need not leave its signalling address"
        );
        // And the profile that keeps both gates on the signalled address is still there, for a call out
        // whose caller is not a phone of ours: a carrier's call that a flow forwards on.
        for direction in ["offer", "answer"] {
            assert!(
                profiles[TRUNK_PROFILE][direction]["received_from"].is_null(),
                "a call out from anywhere but our own phones takes no hint ({direction})"
            );
        }
    }

    #[test]
    fn a_prompt_leg_answered_for_one_of_our_phones_is_gated_on_where_its_signalling_came_from() {
        // The silent-mailbox fault, and the same shape as the call-out one above with one leg instead of
        // two: an anchored leg was answered under a profile that gated it on the private address the
        // phone put in `c=`, so the greeting went to an address nobody was at, every packet the caller
        // sent was refused, and the stored message was a WAV header with no samples in it. The call
        // answered, the SDP was right and the SIP ladder was right the whole way through.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        let phone_anchor = &profiles[PHONE_ANCHOR_PROFILE];
        assert_eq!(
            phone_anchor["answer"]["received_from"].as_bool(),
            Some(true),
            "an anchored answer has one party and siphon-sip reads the answer half for it, so that is \
             the half that gates and aims the caller's own leg"
        );
        assert!(
            phone_anchor["offer"]["received_from"].is_null(),
            "nothing reads the offer half of an anchor, and a second party bridged onto it later would \
             be the one it faced"
        );
        // Otherwise it is the plain anchor, field for field: one party's leg, kept on whatever transport
        // it asked for, with the relay owning the o= line.
        for direction in ["offer", "answer"] {
            for field in ["ice", "dtls", "replace", "transport_protocol", "flags"] {
                assert_eq!(
                    phone_anchor[direction][field], profiles[ANCHOR_PROFILE][direction][field],
                    "the two anchors differ only in the source hint ({direction}, {field})"
                );
            }
        }
    }

    #[test]
    fn the_product_names_itself_on_the_wire() {
        let config = rendered();
        assert_eq!(text(&config["server"]["server_header"]), "SIPhon PBX");
        assert_eq!(text(&config["server"]["user_agent_header"]), "SIPhon PBX");
    }

    /// The `server:` block exactly as the renderer writes it, from the line naming the block to the line
    /// before the next top-level key.
    fn server_block(text: &str) -> String {
        top_level_block(text, "server")
    }

    /// The top-level `key:` block exactly as the renderer writes it, from the line naming the block to the
    /// line before the next top-level key.
    fn top_level_block(text: &str, key: &str) -> String {
        let start = text
            .find(&format!("\n{key}:\n"))
            .unwrap_or_else(|| panic!("no {key} block in:\n{text}"))
            + 1;
        let block = &text[start..];
        let end = block
            .match_indices('\n')
            .map(|(index, _)| index + 1)
            .find(|&index| {
                block[index..]
                    .chars()
                    .next()
                    .is_some_and(|character| !character.is_whitespace())
            })
            .unwrap_or(block.len());
        block[..end].to_owned()
    }

    #[test]
    fn the_stock_brand_renders_the_server_block_it_always_rendered() {
        // An unbranded deployment must not notice branding exists: the bytes below are what every
        // release before it wrote, as literals, so moving the default cannot move this expectation.
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        assert_eq!(
            server_block(&text),
            "server:\n  server_header: SIPhon PBX\n  user_agent_header: SIPhon PBX\n  instance_id: siphon-pbx\n"
        );
    }

    #[test]
    fn a_branded_deployment_names_itself_on_the_wire_by_its_brand() {
        let document = render(&Telephony {
            sip_product: "Example-Voice/7.3 (office)".to_owned(),
            ..telephony()
        })
        .unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&document).unwrap_or_else(|error| panic!("not YAML: {error}"));
        assert_eq!(
            text(&config["server"]["server_header"]),
            "Example-Voice/7.3 (office)"
        );
        assert_eq!(
            text(&config["server"]["user_agent_header"]),
            "Example-Voice/7.3 (office)"
        );
        // And the stock name is nowhere left in the identity a peer reads.
        assert!(!server_block(&document).contains("SIPhon"), "{document}");
    }

    #[test]
    fn a_sip_product_that_is_a_scanner_signature_is_never_rendered() {
        // A peer running siphon-sip's own list would drop this box's every request in silence, which is a
        // deployment taken off the air by its own name. The save refuses it; this is the second gate,
        // for a value that reached the renderer some other way.
        for product in [
            "Office/1 (friendly-scanner)",
            "SIPVicious-Office/2",
            "",
            "Example:PBX",
        ] {
            let error = render(&Telephony {
                sip_product: product.to_owned(),
                ..telephony()
            })
            .expect_err(product);
            assert!(
                matches!(&error, RenderError::SipProduct { value, .. } if value == product),
                "{product:?}: {error}"
            );
        }
        // The positive control: the same field, a product siphon-sip may call itself, renders.
        assert!(
            render(&Telephony {
                sip_product: "Office/1 (scanner-free)".to_owned(),
                ..telephony()
            })
            .is_ok()
        );
    }

    #[test]
    fn a_call_whose_bye_never_arrives_is_ended_by_a_session_timer() {
        // The block's presence is the setting: siphon-sip holds `session_timer` as an Option and
        // negotiates no timer at all when it is absent, so a silent carrier leg would hold its call
        // actor, media anchor and port pair until the process restarted.
        let config = rendered();
        let timer = &config["session_timer"];
        assert_eq!(timer["enabled"].as_bool(), Some(true));
        assert_eq!(timer["session_expires"].as_u64(), Some(1_800));
        assert_eq!(text(&timer["refresher"]), "uac");
    }

    #[test]
    fn a_peer_cannot_negotiate_a_session_so_short_that_refreshing_it_is_the_load() {
        let config = rendered();
        assert_eq!(config["session_timer"]["min_se"].as_u64(), Some(90));
    }

    #[test]
    fn an_answered_call_is_bounded_even_when_both_peers_keep_answering_the_refresh() {
        // The backstop the session timer cannot be: a dispatcher sweep, independent of any extension the
        // far end has to honour, which is what caps a call left off-hook to a premium destination.
        let config = rendered();
        assert_eq!(
            config["b2bua"]["max_call_duration_secs"].as_u64(),
            Some(14_400)
        );
    }

    #[test]
    fn a_phones_own_headers_do_not_cross_to_the_carrier() {
        // Unset, every B-leg runs `transparent-b2bua@2026` and the phone's make, firmware and whatever
        // `P-*` / `X-*` its provisioning left on go out with the call. The control plane's `dial` takes
        // no policy of its own, so the configured default is the only lever there is.
        let config = rendered();
        assert_eq!(
            text(&config["b2bua"]["default_header_policy"]),
            "sip-trunk-edge@2026"
        );
    }

    /// A web call's token rides an `X-*` header, and every B-leg is built under the policy that strips `X-*`:
    /// the token a browser presented to this PBX never crosses to a carrier or a phone. Both halves are
    /// checked: the policy the rendered configuration sets, and what that policy is (siphon-sip's preset,
    /// whose strip list is `P-*` and `X-*`, extended unchanged on the request side by the IMS policy).
    #[test]
    fn a_web_calls_token_header_is_stripped_off_every_b_leg_by_the_policy_they_are_built_under() {
        let header = crate::web_calls::HEADER;
        assert!(
            header.to_ascii_lowercase().starts_with("x-"),
            "{header} must be an X-* header to fall under the trunk edge's strip list"
        );
        for config in [rendered(), rendered_as_isc_application_server()] {
            let policy = text(&config["b2bua"]["default_header_policy"]);
            assert!(
                policy == HEADER_POLICY
                    || config["header_policies"][policy]["extends"] == HEADER_POLICY,
                "{policy} is not the trunk edge policy or an extension of it"
            );
            // The extension declares nothing on the request side, so the preset's strip list is what
            // applies there; a declaration of its own could re-admit the header.
            assert!(
                config["header_policies"][policy].get("request").is_none(),
                "{policy} declares its own request rules"
            );
        }
        assert_eq!(HEADER_POLICY, "sip-trunk-edge@2026");
    }

    /// The same settings on a deployment that is an application server in an IMS core.
    fn telephony_as_isc_application_server() -> Telephony {
        Telephony {
            isc_application_server: true,
            ..telephony()
        }
    }

    fn rendered_as_isc_application_server() -> Value {
        let text = render(&telephony_as_isc_application_server())
            .unwrap_or_else(|error| panic!("render: {error}"));
        serde_saphyr::from_str(&text).unwrap_or_else(|error| panic!("not YAML: {error}\n{text}"))
    }

    #[test]
    fn without_an_s_cscf_the_b2bua_block_is_the_one_this_stack_always_rendered() {
        // A PBX that is no IMS application server must not notice the IMS exists: no policy of its own,
        // and the b2bua block byte for byte what every release before it wrote, as literals.
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        assert!(!text.contains("header_policies"), "{text}");
        assert_eq!(
            top_level_block(&text, "b2bua"),
            "b2bua:\n  default_header_policy: sip-trunk-edge@2026\n  max_call_duration_secs: 14400\n"
        );
    }

    #[test]
    fn an_isc_application_server_relays_the_ims_headers_on_responses_back_to_the_s_cscf() {
        // Under the trunk edge alone the response direction strips every `P-*`, so the S-CSCF would lose
        // the answering party (TIP/COLP), the terminating IOI and the charging addresses, and the P-CSCF
        // the early-media authorisation and the callee's access network. Exactly those five cross.
        let text = render(&telephony_as_isc_application_server())
            .unwrap_or_else(|error| panic!("render: {error}"));
        assert_eq!(
            top_level_block(&text, "header_policies"),
            concat!(
                "header_policies:\n",
                "  ims-application-server@1:\n",
                "    extends: sip-trunk-edge@2026\n",
                "    response:\n",
                "      copy:\n",
                "      - P-Asserted-Identity\n",
                "      - P-Charging-Vector\n",
                "      - P-Charging-Function-Addresses\n",
                "      - P-Early-Media\n",
                "      - P-Access-Network-Info\n",
            )
        );
        assert_eq!(
            top_level_block(&text, "b2bua"),
            "b2bua:\n  default_header_policy: ims-application-server@1\n  max_call_duration_secs: 14400\n  accept_replaces: true\n"
        );
    }

    #[test]
    fn an_isc_application_server_strips_on_requests_exactly_what_the_trunk_edge_strips() {
        // The request direction is not declared at all, so siphon-sip inherits the preset's verbatim: a
        // phone's own `P-*`, `X-*` and credentials still never reach a carrier or the S-CSCF this way.
        let config = rendered_as_isc_application_server();
        let policy = &config["header_policies"]["ims-application-server@1"];
        assert!(policy.get("request").is_none(), "{policy:?}");
        let response = policy["response"]
            .as_object()
            .unwrap_or_else(|| panic!("the response direction is not a mapping"));
        assert_eq!(response.keys().collect::<Vec<_>>(), ["copy"]);
    }

    #[test]
    fn the_isc_policy_is_one_siphon_sip_accepts_at_load() {
        // siphon-sip 1.14.0's `build_registry` and `validate_header_policies`, as literals: a policy that
        // fails any of these stops siphon-sip at boot, so every call stops rather than one header.
        let builtins = [
            "transparent-b2bua@2026",
            "ims-intra-trust-domain@2026",
            "ims-trust-domain-boundary@2026",
            "sip-trunk-edge@2026",
        ];
        let framework_managed = [
            "Via",
            "Call-ID",
            "CSeq",
            "Max-Forwards",
            "Content-Length",
            "From",
            "To",
            "Contact",
            "Record-Route",
            "Route",
        ];
        let config = rendered_as_isc_application_server();
        let policies = config["header_policies"]
            .as_object()
            .unwrap_or_else(|| panic!("header_policies is not a mapping"));
        assert_eq!(policies.len(), 1);
        for (name, policy) in policies {
            // `<name>@<version>`, both halves non-empty, split at the last `@`.
            let (bare, version) = name
                .rsplit_once('@')
                .unwrap_or_else(|| panic!("{name} carries no version"));
            assert!(!bare.is_empty() && !version.is_empty(), "{name}");
            assert!(!builtins.contains(&name.as_str()), "{name} is a built-in");
            let object = policy
                .as_object()
                .unwrap_or_else(|| panic!("{name} is not a mapping"));
            for key in object.keys() {
                assert!(
                    ["extends", "request", "response"].contains(&key.as_str()),
                    "{name} has {key}, which siphon-sip refuses"
                );
            }
            assert!(builtins.contains(&text(&policy["extends"])), "{name}");
            let direction = policy["response"]
                .as_object()
                .unwrap_or_else(|| panic!("{name} has no response direction"));
            // The base supplies the default, and naming one beside `extends` is refused.
            assert!(direction.get("default").is_none(), "{name}");
            let copied: Vec<&str> = policy["response"]["copy"]
                .as_array()
                .unwrap_or_else(|| panic!("{name} copies nothing"))
                .iter()
                .map(text)
                .collect();
            for header in &copied {
                assert!(
                    !framework_managed
                        .iter()
                        .any(|managed| managed.eq_ignore_ascii_case(header)),
                    "{header} is managed by siphon-sip itself"
                );
                assert!(!header.contains('*'), "{header} is not an exact name");
                assert_eq!(
                    copied
                        .iter()
                        .filter(|other| other.eq_ignore_ascii_case(header))
                        .count(),
                    1,
                    "{header} is named twice"
                );
            }
        }
        // And the default names a policy the registry holds, or siphon-sip stops at boot.
        assert!(policies.contains_key(text(&config["b2bua"]["default_header_policy"])));
    }

    #[test]
    fn an_isc_application_server_sets_one_more_top_level_key_and_no_other() {
        let config = rendered_as_isc_application_server();
        let mut keys: Vec<&str> = config
            .as_object()
            .unwrap_or_else(|| panic!("the document is not a mapping"))
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let without = rendered();
        let mut expected: Vec<&str> = without
            .as_object()
            .unwrap_or_else(|| panic!("the document is not a mapping"))
            .keys()
            .map(String::as_str)
            .chain(["header_policies"])
            .collect();
        expected.sort_unstable();
        assert_eq!(keys, expected);
    }

    #[test]
    fn a_phone_cannot_bind_a_contact_under_another_extensions_address() {
        // siphon-sip defaults this off for IMS, where the public identity differs from the private one.
        // Here they are the same by construction, and off means one valid credential is enough to be
        // rung in another extension's place, or to clear its bindings.
        let config = rendered();
        assert_eq!(
            config["registrar"]["enforce_auth_aor_match"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn one_extension_cannot_accumulate_unbounded_bindings() {
        let config = rendered();
        let contacts = config["registrar"]["max_contacts"].as_u64();
        assert_eq!(contacts, Some(3), "an office extension has a few devices");
    }

    #[test]
    fn a_phone_cannot_ask_for_a_registration_so_short_that_it_becomes_a_flood() {
        let config = rendered();
        assert_eq!(config["registrar"]["min_expires"].as_u64(), Some(60));
    }

    #[test]
    fn a_phone_lost_by_a_siphon_sip_restart_registers_again_within_five_minutes() {
        // An in-memory registrar forgets every binding when siphon-sip restarts, and the phone is not told.
        // It comes back only at its next refresh, which the granted interval bounds.
        let config = rendered();
        let registrar = &config["registrar"];
        assert_eq!(registrar["max_expires"].as_u64(), Some(300));
        // The ceiling stays above the floor, or every REGISTER would be refused with 423.
        assert!(registrar["max_expires"].as_u64() > registrar["min_expires"].as_u64());
    }

    #[test]
    fn a_deployment_sets_its_own_registration_ceiling_but_never_below_the_floor() {
        let longer = parse(&Telephony {
            registration_max_expires: 3600,
            ..telephony()
        });
        assert_eq!(longer["registrar"]["max_expires"].as_u64(), Some(3600));
        // The floor itself is allowed: a phone is then granted exactly 60 s.
        let at_floor = parse(&Telephony {
            registration_max_expires: MIN_EXPIRES_SECS,
            ..telephony()
        });
        assert_eq!(at_floor["registrar"]["max_expires"].as_u64(), Some(60));
        let error = render(&Telephony {
            registration_max_expires: MIN_EXPIRES_SECS - 1,
            ..telephony()
        })
        .expect_err("a ceiling below the floor refuses every REGISTER");
        assert!(
            matches!(
                error,
                RenderError::RegistrationMaxExpires {
                    value: 59,
                    floor: 60
                }
            ),
            "{error}"
        );
    }

    #[test]
    fn a_phone_whose_connection_died_stops_being_advertised_as_reachable() {
        // A phone here is rung back down the very connection it registered on, so a binding whose
        // connection is gone has no second route to the phone. Left registered it swallows every call to
        // that extension until its Expires runs out.
        let config = rendered();
        let liveness = &config["registrar"]["liveness"];
        assert_eq!(liveness["enabled"].as_bool(), Some(true));
        // Nothing upstream of this box holds the registration, and the network-dereg path's routing is
        // the one siphon-sip records as unproven outside a split-node lab.
        assert_eq!(text(&liveness["dereg_mode"]), "local_only");
    }

    #[test]
    fn siphon_sip_keeps_the_same_identity_to_the_media_engine_across_a_recreate() {
        // Unset, the identity falls back to $HOSTNAME, which is the container id: the engine scopes the
        // calls a controller owns to this value, so a name that changes on every recreate makes a
        // restarted siphon-sip a stranger to its own calls.
        let config = rendered();
        assert_eq!(text(&config["server"]["instance_id"]), "siphon-pbx");
        assert!(
            !text(&config["server"]["instance_id"]).contains('$'),
            "the identity must not be resolved from the environment"
        );
    }

    #[test]
    fn siphon_sip_claims_the_node_it_belongs_to_as_its_identity() {
        // A second node's siphon-sip must not claim the first's calls, so a configured node id reaches the
        // file as it is. The default above is the positive control: same field, the constant every release
        // before node ids rendered.
        let node = crate::instances::NodeId::parse("pbx-node-2").expect("valid");
        let text_rendered = render(&Telephony {
            node_id: node.clone(),
            ..telephony()
        })
        .expect("render");
        let config: Value = serde_saphyr::from_str(&text_rendered).expect("yaml");
        assert_eq!(text(&config["server"]["instance_id"]), node.as_str());
        assert_eq!(text(&rendered()["server"]["instance_id"]), "siphon-pbx");
    }

    #[test]
    fn the_media_a_restart_abandoned_is_released_instead_of_holding_its_ports() {
        // siphon-sip is restarted for a listener or certificate change while the engine keeps relaying,
        // and nothing else takes those sessions back: the engine's media timeout only fires for a stream
        // that went quiet, and a relay still fed by one side never does.
        let config = rendered();
        assert_eq!(
            config["media"]["reap_orphans_at_startup"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn a_known_scanner_is_dropped_without_being_told_the_box_is_here() {
        let config = rendered();
        let agents: Vec<&str> = config["security"]["scanner_block"]["user_agents"]
            .as_array()
            .unwrap_or_else(|| panic!("scanner_block names no user agents"))
            .iter()
            .map(text)
            .collect();
        assert!(agents.contains(&"friendly-scanner"));
        assert!(agents.contains(&"sipvicious"));
        // The match is a case-insensitive substring and the request is dropped in silence, so a
        // signature that appears inside a product string takes that product off the air. The shapes a
        // real `User-Agent` comes in: our own, the harness's, a desk phone naming a model and a
        // firmware, a softphone with a version, a switch on the far end of a trunk.
        // The product is read back from the rendered file rather than from the constant, so what is
        // checked is what a peer is sent, for the stock brand and for a branded one.
        let branded = render(&Telephony {
            sip_product: "Example-Voice/7.3 (office)".to_owned(),
            ..telephony()
        })
        .unwrap_or_else(|error| panic!("render: {error}"));
        let branded: Value =
            serde_saphyr::from_str(&branded).unwrap_or_else(|error| panic!("not YAML: {error}"));
        for product in [
            text(&config["server"]["server_header"]),
            text(&config["server"]["user_agent_header"]),
            text(&branded["server"]["server_header"]),
            text(&branded["server"]["user_agent_header"]),
            "siphon-pbx-e2e",
            "siphon-pbx-e2e-phone",
            "Deskphone T40 fw 96.2.1",
            "Softphone/5.2.5 (linux)",
            "Carrier Switch 20.5.0",
        ] {
            let lowered = product.to_lowercase();
            for agent in &agents {
                assert!(
                    !lowered.contains(&agent.to_lowercase()),
                    "{agent:?} matches {product:?}, which is not a scanner"
                );
            }
        }
    }

    #[test]
    fn a_source_that_keeps_failing_authentication_is_banned_rather_than_left_guessing() {
        // The guard that answers credential stuffing against a registrar. It could only be set once the
        // PROXY header made the score a phone's own: judged on the proxy's address it was the estate's
        // shared total, and a handful of bad digests from anywhere would have banned every phone at once.
        let config = rendered();
        let ban = &config["security"]["failed_auth_ban"];
        assert_eq!(ban["threshold"].as_u64(), Some(10));
        assert_eq!(ban["window_secs"].as_u64(), Some(600));
        assert_eq!(ban["ban_duration_secs"].as_u64(), Some(1_800));
        // The slide is capped, or one source stuck in a retry loop is banned for good.
        assert_eq!(ban["max_ban_duration_secs"].as_u64(), Some(21_600));
        assert!(
            ban["max_ban_duration_secs"].as_u64() > ban["ban_duration_secs"].as_u64(),
            "the cap on the slide cannot sit below one ban"
        );
        // Left at siphon-sip's defaults on purpose: 3 makes wrong credentials bite in four attempts, and
        // counting a credential-less REGISTER (weight 0) would ban phones for opening the RFC 3261
        // §22.2 exchange correctly.
        for defaulted in ["strong_signal_weight", "missing_credentials_weight"] {
            assert!(
                ban.get(defaulted).is_none(),
                "{defaulted} is siphon-sip's default, not ours to pin"
            );
        }
    }

    #[test]
    fn one_source_cannot_spend_the_whole_box_on_requests() {
        let config = rendered();
        let limit = &config["security"]["rate_limit"];
        assert_eq!(limit["window_secs"].as_u64(), Some(10));
        assert_eq!(limit["max_requests"].as_u64(), Some(100));
        // A rate-limited source has every request dropped, its BYE included, so the ban is short: the
        // cost of a wrong verdict here is a carrier's inbound calls, and 10 minutes bounds it.
        assert_eq!(limit["ban_duration_secs"].as_u64(), Some(600));
        let (window, max) = (
            limit["window_secs"].as_u64().unwrap_or_default(),
            limit["max_requests"].as_u64().unwrap_or_default(),
        );
        // Ten a second. A call is about six requests and a registration one, so neither a few dozen
        // phones nor a couple of trunks comes near it; an enumeration run does hundreds a second.
        assert!(
            max / window >= 10,
            "the limit must sit far above a busy office, not at it"
        );
    }

    #[test]
    fn a_dialog_takeover_is_not_accepted_from_anything_that_reaches_the_listener() {
        // `b2bua.accept_replaces` stays absent (off), so an INVITE carrying Replaces is declined 603
        // rather than ending someone else's call. The takeover is gated on a script admitting the
        // INVITE and there is no script here, so enabling it on a control-plane deployment would
        // silence the 603 and let the INVITE arrive as an ordinary unrelated call — worse than the
        // refusal (siphon-sip P19).
        //
        // **This is the pin on the attended half of desk-phone transfer, so it is not a loose end.**
        // The release that can carry an attended transfer out is the release that turns this on; what
        // it is waiting for is in `siphon_pbx_control::transfer::Unserved::AttendedTransfer`. A blind
        // transfer needs none of it: no INVITE with a `Replaces` arrives for one.
        let config = rendered();
        assert!(config["b2bua"].get("accept_replaces").is_none());
    }

    #[test]
    fn an_isc_application_server_lets_an_ims_party_take_over_a_leg_it_carries() {
        // A handset merging its calls into a conference REFERs the focus to the other party with the
        // Replaces of its own call, and the focus INVITEs that party with it (TS 24.147 §5.3.1.5.3, RFC
        // 4579 §5.5). With this PBX in the path that dialog is one of its legs, and the INVITE reaches it
        // through the S-CSCF: it has to take that leg over (RFC 3891 §3), which siphon-sip does on the
        // script-free path from siphon-sip #693 when `accept_replaces` is on. Only for an application
        // server, whose listener the S-CSCF alone reaches; a PBX facing phones keeps the refusal above.
        let config = rendered_as_isc_application_server();
        assert_eq!(config["b2bua"]["accept_replaces"].as_bool(), Some(true));
    }

    /// The rendered document for `telephony`, parsed.
    fn parse(telephony: &Telephony) -> Value {
        let yaml = render(telephony).unwrap_or_else(|error| panic!("render: {error}"));
        serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}\n{yaml}"))
    }

    /// An obvious fake. The real key is placed by hand into the deployment's environment and is in no
    /// file this repository holds.
    const FAKE_APIBAN_KEY: &str = "not-a-real-apiban-key";

    /// What the other abuse controls say, so a test about one of them can assert the rest did not move.
    fn abuse_controls(config: &Value) -> (Vec<&str>, &Value, &Value, &Value) {
        (
            trusted_cidrs(config),
            &config["security"]["rate_limit"],
            &config["security"]["scanner_block"],
            &config["security"]["failed_auth_ban"],
        )
    }

    #[test]
    fn without_a_key_no_apiban_block_is_rendered_and_nothing_else_changes() {
        // The key is optional because siphon-sip's `api_key` has no default: a block without one is a
        // file it refuses to load, so no key must mean no block rather than an empty field.
        let config = rendered();
        assert!(
            config["security"].get("apiban").is_none(),
            "a deployment with no key must render no apiban block"
        );
        let (exempt, limit, scanner, ban) = abuse_controls(&config);
        assert_eq!(exempt, vec!["192.0.2.7/32"]);
        assert_eq!(limit["max_requests"].as_u64(), Some(100));
        assert!(scanner["user_agents"].as_array().is_some());
        assert_eq!(ban["threshold"].as_u64(), Some(10));
    }

    #[test]
    fn a_blank_key_is_no_key_at_all() {
        // The compose variable is passed through unset, which reaches this as an empty string. Rendering
        // that as a key would give siphon-sip a poller that fails every fetch instead of one that is off.
        for blank in ["", "   ", "\n", "\t "] {
            let telephony = Telephony {
                apiban_api_key: Some(blank.to_owned()),
                ..telephony()
            };
            let config = parse(&telephony);
            assert!(
                config["security"].get("apiban").is_none(),
                "{blank:?} rendered an apiban block"
            );
        }
    }

    #[test]
    fn a_key_renders_the_block_and_comes_back_off_the_file_unchanged() {
        // Surrounding whitespace is a pasted value, not part of the key.
        let telephony = Telephony {
            apiban_api_key: Some(format!("  {FAKE_APIBAN_KEY}\n")),
            ..telephony()
        };
        let config = parse(&telephony);
        let apiban = &config["security"]["apiban"];
        assert_eq!(text(&apiban["api_key"]), FAKE_APIBAN_KEY);
        // The two tunables are siphon-sip's defaults (300 s between polls, and the 604800 s after which
        // the feed releases an address itself), so naming them here would pin this file to today's
        // numbers and change nothing.
        for defaulted in ["interval_secs", "ban_ttl_secs"] {
            assert!(
                apiban.get(defaulted).is_none(),
                "{defaulted} is siphon-sip's default, not ours to pin"
            );
        }
        // Nothing else appears in the block: the key is all siphon-sip needs and all we know.
        let keys: Vec<&str> = apiban
            .as_object()
            .unwrap_or_else(|| panic!("apiban is not a mapping"))
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["api_key"]);
    }

    #[test]
    fn the_blocklist_never_reaches_an_address_the_other_guards_exempt() {
        // The ordering this rests on is siphon-sip's: `security.trusted_cidrs` is applied *inside* the
        // poller, at insert, so a trusted address enters neither the userspace store nor the kernel set.
        // What has to hold here is that turning the feed on does not narrow that list — every network a
        // carrier is configured at stays in it, and a carrier wrongly on a third party's list would
        // otherwise take every inbound call with it.
        let telephony = Telephony {
            apiban_api_key: Some(FAKE_APIBAN_KEY.to_owned()),
            ..telephony_with_trunk_networks()
        };
        let config = parse(&telephony);
        assert_eq!(
            text(&config["security"]["apiban"]["api_key"]),
            FAKE_APIBAN_KEY
        );
        let (exempt, limit, scanner, ban) = abuse_controls(&config);
        // The front and then the carriers, in that one order, exactly as they render without a key.
        assert_eq!(
            exempt,
            trusted_cidrs(&parse(&telephony_with_trunk_networks()))
        );
        assert!(exempt.contains(&"198.51.100.0/24"), "{exempt:?}");
        assert!(exempt.contains(&"203.0.113.9/32"), "{exempt:?}");
        assert!(exempt.contains(&"192.0.2.7/32"), "{exempt:?}");
        // A feed with nothing exempt from it could ban the front and take every phone off the air, so
        // the block is only ever written beside a populated list. The proxy networks are required, which
        // is what makes that true rather than hoped for.
        assert!(
            !exempt.is_empty(),
            "the feed must never run with nothing exempt from it"
        );
        // And the guards it sits beside are untouched.
        assert_eq!(limit["window_secs"].as_u64(), Some(10));
        assert_eq!(limit["max_requests"].as_u64(), Some(100));
        assert_eq!(limit["ban_duration_secs"].as_u64(), Some(600));
        let agents: Vec<&str> = scanner["user_agents"]
            .as_array()
            .unwrap_or_else(|| panic!("scanner_block names no user agents"))
            .iter()
            .map(text)
            .collect();
        assert!(agents.contains(&"friendly-scanner"), "{agents:?}");
        assert_eq!(ban["threshold"].as_u64(), Some(10));
        assert_eq!(ban["window_secs"].as_u64(), Some(600));
        assert_eq!(ban["ban_duration_secs"].as_u64(), Some(1_800));
        assert_eq!(ban["max_ban_duration_secs"].as_u64(), Some(21_600));
    }

    #[test]
    fn without_the_opt_in_no_firewall_block_is_rendered_and_nothing_else_changes() {
        // The default is today's file: the bans stay userspace ones and no capability is asked of the
        // container, so a deployment that never heard of the setting is unchanged.
        let config = rendered();
        assert!(
            config["security"].get("firewall").is_none(),
            "a deployment that did not opt in must render no firewall block"
        );
        let (exempt, limit, scanner, ban) = abuse_controls(&config);
        assert_eq!(exempt, vec!["192.0.2.7/32"]);
        assert_eq!(limit["max_requests"].as_u64(), Some(100));
        assert!(scanner["user_agents"].as_array().is_some());
        assert_eq!(ban["threshold"].as_u64(), Some(10));
    }

    #[test]
    fn the_opt_in_renders_an_empty_firewall_block_and_leaves_every_other_guard_alone() {
        let telephony = Telephony {
            kernel_firewall: true,
            ..telephony_with_trunk_networks()
        };
        let config = parse(&telephony);
        let firewall = &config["security"]["firewall"];
        // Present, and a mapping with nothing in it: every field is siphon-sip's own default, so naming
        // one here would pin this file to today's table and set names.
        assert_eq!(
            firewall.as_object().map(|fields| fields.len()),
            Some(0),
            "the firewall block must be a present, empty mapping: {firewall:?}"
        );
        // The exemptions and the guards are exactly what they are without it: a ban is raised after
        // `trusted_cidrs` is consulted, so the kernel set can never hold a carrier.
        let without = parse(&telephony_with_trunk_networks());
        assert_eq!(trusted_cidrs(&config), trusted_cidrs(&without));
        assert!(trusted_cidrs(&config).contains(&"203.0.113.9/32"));
        assert_eq!(
            config["security"]["rate_limit"],
            without["security"]["rate_limit"]
        );
        assert_eq!(
            config["security"]["failed_auth_ban"],
            without["security"]["failed_auth_ban"]
        );
        assert_eq!(
            config["security"]["scanner_block"],
            without["security"]["scanner_block"]
        );
    }

    #[test]
    fn the_firewall_block_and_the_blocklist_are_independent() {
        // The kernel set mirrors whatever the bans produce, so it must render with or without a key, and
        // a key must render with or without it.
        for (key, firewall) in [
            (None, true),
            (Some(FAKE_APIBAN_KEY), false),
            (Some(FAKE_APIBAN_KEY), true),
        ] {
            let telephony = Telephony {
                apiban_api_key: key.map(str::to_owned),
                kernel_firewall: firewall,
                ..telephony()
            };
            let config = parse(&telephony);
            assert_eq!(config["security"].get("apiban").is_some(), key.is_some());
            assert_eq!(config["security"].get("firewall").is_some(), firewall);
        }
    }

    #[test]
    fn an_apiban_key_siphon_sip_would_expand_is_refused() {
        // siphon-sip replaces `${...}` from its own environment, so a key holding one would be sent to
        // the feed as something else entirely — or as nothing.
        let telephony = Telephony {
            apiban_api_key: Some("key-${SECRET}".to_owned()),
            ..telephony()
        };
        assert!(matches!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "APIBAN key"
            })
        ));
    }

    #[test]
    fn a_configured_carrier_is_never_banned_by_the_abuse_controls() {
        // A carrier cannot clear its own score — a successful digest is what resets one and it never
        // presents us with one — so a ban would hold until it expired and cost every inbound call.
        let yaml = render(&telephony_with_trunk_networks())
            .unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        let exempt = trusted_cidrs(&config);
        assert!(exempt.contains(&"198.51.100.0/24"), "{exempt:?}");
        assert!(exempt.contains(&"203.0.113.9/32"), "{exempt:?}");
        // The front keeps its own exemption alongside them.
        assert!(exempt.contains(&"192.0.2.7/32"), "{exempt:?}");
    }

    #[test]
    fn an_address_no_trunk_is_configured_at_is_not_exempt() {
        let yaml = render(&telephony_with_trunk_networks())
            .unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        let exempt = trusted_cidrs(&config);
        for stranger in [
            "198.51.100.0/16",
            "203.0.113.10/32",
            "192.0.2.8/32",
            "0.0.0.0/0",
        ] {
            assert!(
                !exempt.contains(&stranger),
                "{stranger} is exempt and nothing configured it"
            );
        }
        // And the exemption is only as wide as what was configured: three entries, not a range around
        // them.
        assert_eq!(exempt.len(), 3, "{exempt:?}");
    }

    #[test]
    fn a_carrier_is_exempt_from_the_controls_but_may_not_speak_for_a_phone() {
        // The two lists answer different questions and this is where they part: a PROXY header lets its
        // sender claim to be any address, so only the front we terminate TLS at is in `from`. A carrier
        // in there could assert a phone's address and inherit that phone's identity.
        let yaml = render(&telephony_with_trunk_networks())
            .unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        assert_eq!(proxy_protocol_from(&config), vec!["192.0.2.7/32"]);
        for carrier in ["198.51.100.0/24", "203.0.113.9/32"] {
            assert!(
                !proxy_protocol_from(&config).contains(&carrier),
                "{carrier} may assert a phone's address"
            );
        }
    }

    #[test]
    fn a_trunk_network_that_is_not_a_usable_cidr_is_left_out_rather_than_stopping_the_stack() {
        // The opposite choice from the proxy's list, which refuses to render at all: one malformed trunk
        // row must not keep siphon-sip from starting, and the cost of dropping it is one carrier that
        // can be banned rather than a listener that drops every connection.
        let mut telephony = telephony();
        telephony.trunk_networks = vec![
            "198.51.100.7".to_owned(), // an address with no prefix
            "not-a-network".to_owned(),
            "0.0.0.0/0".to_owned(),      // would exempt the whole internet
            "203.0.113.9/32".to_owned(), // the one usable entry
        ];
        let yaml = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        assert_eq!(
            trusted_cidrs(&config),
            vec!["192.0.2.7/32", "203.0.113.9/32"]
        );
    }

    #[test]
    fn the_same_trunks_always_render_the_same_exemptions() {
        // `trusted_cidrs` is built by appending to the proxy's list, so its order has to come from the
        // input and not from a set.
        assert_eq!(
            render(&telephony_with_trunk_networks()),
            render(&telephony_with_trunk_networks())
        );
        let mut duplicated = telephony_with_trunk_networks();
        duplicated.trunk_networks.push("192.0.2.7/32".to_owned());
        let yaml = render(&duplicated).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        // A trunk configured at the front's own address does not double the entry.
        assert_eq!(trusted_cidrs(&config).len(), 3);
    }

    #[test]
    fn a_recording_clients_network_is_exempt_and_a_wide_or_unrelated_one_is_not() {
        // What init-telephony feeds the renderer: the trunk networks, then the recording sources that
        // the carrier rule keeps (here with no operator approval). The wide one never reaches the
        // file, and an address nobody configured is no more exempt than before.
        let kept: Vec<String> = [
            "192.0.2.64/28",
            "2001:db8:5::/48",
            "203.0.0.0/16",
            "2001:db8::/32",
        ]
        .into_iter()
        .filter(|text| {
            crate::trunks::SourceNetwork::parse(text)
                .is_ok_and(|network| crate::carrier_networks::exempt(&network, &[]))
        })
        .map(str::to_owned)
        .collect();
        let mut telephony = telephony_with_trunk_networks();
        telephony.trunk_networks.extend(kept);
        let config = parse(&telephony);
        let exempt = trusted_cidrs(&config);
        for kept in ["192.0.2.64/28", "2001:db8:5::/48"] {
            assert!(
                exempt.contains(&kept),
                "{kept} is a recording source: {exempt:?}"
            );
        }
        for refused in [
            "203.0.0.0/16",
            "2001:db8::/32",
            "192.0.2.65/32",
            "203.0.113.50/32",
        ] {
            assert!(
                !exempt.contains(&refused),
                "{refused} must not be exempt: {exempt:?}"
            );
        }
    }

    #[test]
    fn only_the_fronting_proxy_is_exempt_from_the_abuse_controls() {
        // Not the private address space it happens to sit in. The proxy still holds a connection slot
        // per inbound connection while its PROXY header is read, so it keeps the exemption; nothing
        // else on 10/8 or 192.168/16 ever needed one.
        let config = rendered();
        assert_eq!(trusted_cidrs(&config), vec!["192.0.2.7/32"]);
        for wider in ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"] {
            assert!(
                !trusted_cidrs(&config).contains(&wider),
                "{wider} is no longer exempt wholesale"
            );
        }
    }

    #[test]
    fn the_tls_listener_takes_the_proxys_word_for_a_phones_address_and_nobody_elses() {
        let config = rendered();
        assert_eq!(proxy_protocol_from(&config), vec!["192.0.2.7/32"]);
        // The plaintext listeners face phones and carriers directly, and on UDP siphon-sip refuses the
        // option outright (a reply goes to the peer address), so they stay plain strings.
        for transport in ["udp", "tcp"] {
            assert!(
                config["listen"][transport][0].as_str().is_some(),
                "{transport} carries no PROXY protocol option"
            );
        }
    }

    #[test]
    fn the_websocket_listener_takes_the_proxys_word_for_a_browsers_address_and_nobody_elses() {
        let mut telephony = telephony_with_trunk_networks();
        telephony.ws_listen = "127.0.0.1:5080".to_owned();
        let yaml = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        let ws = config["listen"]["ws"]
            .as_array()
            .unwrap_or_else(|| panic!("listen.ws is not a sequence: {yaml}"));
        assert_eq!(ws.len(), 1, "{yaml}");
        assert_eq!(ws[0]["address"].as_str(), Some("127.0.0.1:5080"));
        let from: Vec<&str> = ws[0]["proxy_protocol"]["from"]
            .as_array()
            .unwrap_or_else(|| panic!("listen.ws[0].proxy_protocol.from is not a sequence: {yaml}"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        // The positive control: the front, exactly as the TLS listener names it.
        assert_eq!(from, proxy_protocol_from(&config));
        assert_eq!(from, vec!["192.0.2.7/32"]);
        // The negative: a carrier's network is exempt from the abuse controls but never speaks for a
        // browser, and there is no secure WebSocket listener, which would terminate TLS here.
        for carrier in ["198.51.100.0/24", "203.0.113.9/32"] {
            assert!(!from.contains(&carrier), "{carrier}");
        }
        assert!(config["listen"].get("wss").is_none(), "{yaml}");
    }

    #[test]
    fn the_websocket_listen_address_is_checked_like_the_other_listeners() {
        let mut telephony = telephony();
        telephony.ws_listen = "${WS}:5080".to_owned();
        assert!(render(&telephony).is_err());
        // The positive control: the same settings with a clean address render.
        telephony.ws_listen = "0.0.0.0:5080".to_owned();
        assert!(render(&telephony).is_ok());
    }

    #[test]
    fn every_front_is_written_into_both_the_allowlist_and_the_exemption() {
        // Two different powers granted to the same front. siphon-sip will not let one stand in for the
        // other — its `from` has no fallback to trusted_cidrs — so both are rendered explicitly. The
        // exemption also holds the trunk networks, which the allowlist must never (see
        // `a_carrier_is_exempt_from_the_controls_but_may_not_speak_for_a_phone`); with none configured
        // the two lists coincide, and this is the case that pins the front into both.
        let mut telephony = telephony();
        telephony.sip_tls_proxy_cidrs =
            vec!["192.0.2.7/32".to_owned(), "2001:db8::7/128".to_owned()];
        let yaml = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        assert_eq!(
            proxy_protocol_from(&config),
            vec!["192.0.2.7/32", "2001:db8::7/128"]
        );
        assert_eq!(trusted_cidrs(&config), proxy_protocol_from(&config));
        // And a front stays in both once a carrier is configured, rather than being displaced by it.
        let mut with_carrier = telephony;
        with_carrier.trunk_networks = vec!["198.51.100.0/24".to_owned()];
        let yaml = render(&with_carrier).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_saphyr::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        for front in ["192.0.2.7/32", "2001:db8::7/128"] {
            assert!(proxy_protocol_from(&config).contains(&front), "{front}");
            assert!(trusted_cidrs(&config).contains(&front), "{front}");
        }
    }

    #[test]
    fn a_proxy_allowlist_that_would_let_anyone_speak_for_a_phone_is_refused() {
        // Each of these renders a listener that either refuses the proxy itself or takes a forged source
        // from anywhere, and both are silent in the running stack, so they stop here.
        for value in [
            "198.51.100.7",
            "0.0.0.0/0",
            "::/0",
            "192.0.2.0/24",
            "192.0.2.7/31",
            "10.0.0.0/8",
            "2001:db8::/64",
            "2001:db8::7/127",
            "192.0.2.0/33",
            "not a cidr",
            "192.0.2.0/",
            "/24",
        ] {
            let mut telephony = telephony();
            telephony.sip_tls_proxy_cidrs = vec![value.to_owned()];
            assert_eq!(
                render(&telephony),
                Err(RenderError::ProxyNetwork {
                    value: value.to_owned()
                }),
                "{value} must not reach siphon-sip"
            );
        }
        let mut telephony = telephony();
        telephony.sip_tls_proxy_cidrs = Vec::new();
        assert_eq!(render(&telephony), Err(RenderError::NoProxyNetworks));
    }

    #[test]
    fn an_advertised_address_siphon_sip_would_not_start_with_stops_the_render() {
        // siphon-sip refuses a port here when it loads its config, so rendering one is not a wrong
        // header but a stack that never comes up. Up to 1.10.0 the same value parsed and went out as
        // `host:port:port`, which is why the mistake is worth catching rather than assuming nobody
        // makes it: the variable is described as the address phones and trunks reach this machine at.
        //
        // These are the values siphon-sip's own parser refuses, so the two cannot drift apart. A bare
        // `2001:db8::1:5061` is deliberately absent: that is a valid IPv6 address, not an address and
        // port 5061, and siphon-sip takes it as a host.
        for value in [
            "192.0.2.10:5060",
            "pbx.example.com:5061",
            "[2001:db8::1]:5061",
            "2001:db8::zz:5061",
            "[2001:db8::1",
            "[2001:db8::1]5061",
            "[not-an-address]",
            "pbx.example.com/admin",
            "pbx.example.com:",
            ":5061",
        ] {
            let mut telephony = telephony();
            telephony.advertised_address = value.to_owned();
            let error = render(&telephony).expect_err(value);
            let refused = matches!(
                &error,
                RenderError::AdvertisedAddress { value: refused, .. } if refused == value
            );
            assert!(
                refused,
                "{value} must be refused as an advertised address, got {error}"
            );
        }
        // And every shape siphon-sip does take still renders: both families as literals, bracketed
        // IPv6, and a hostname with the characters an internal name really uses.
        for value in [
            "192.0.2.10",
            "2001:db8::1",
            "[2001:db8::1]",
            "pbx.example.com",
            "sip_edge-2.example.test",
        ] {
            let mut telephony = telephony();
            telephony.advertised_address = value.to_owned();
            telephony.local_domains = vec![value.to_owned()];
            render(&telephony).unwrap_or_else(|error| panic!("{value} must render: {error}"));
        }
    }

    #[test]
    fn a_plain_anchor_profile_is_offered_for_prompt_legs() {
        let config = rendered();
        let profile = &config["media"]["profiles"][ANCHOR_PROFILE];
        for direction in ["offer", "answer"] {
            let flags = &profile[direction];
            assert_eq!(text(&flags["ice"]), "remove", "{direction} ice");
            assert_eq!(text(&flags["dtls"]), "off", "{direction} dtls");
            assert_eq!(text(&flags["replace"][0]), "origin", "{direction} replace");
            // transport_protocol is unset so an SDES-SRTP leg is not downgraded to plaintext RTP.
            assert!(
                flags["transport_protocol"].is_null(),
                "{direction} must not force a transport protocol"
            );
        }
    }

    #[test]
    fn the_internal_hop_shares_the_port_a_phone_reaches_by_default() {
        // Deliberate, and the reason it is asserted: siphon-sip writes the port it BOUND into the
        // Contact and Record-Route it hands a phone unless `advertise` names a port, which this hop renders
        // only when it binds another port than the proxy serves.
        // On the compose network the proxy is in another namespace, so the same number is free on both
        // and the phone is handed a port that is really served. Only a stack sharing the host's
        // namespace has to diverge, and then both sides move together (the test below).
        let config = rendered();
        let listeners: Vec<&str> = config["listen"]["tls"]
            .as_array()
            .unwrap_or_else(|| panic!("listen.tls is not a sequence"))
            .iter()
            .map(|entry| text(&entry["address"]))
            .collect();
        assert_eq!(listeners, vec!["0.0.0.0:5061"]);
        // The port it bound is the one the proxy serves, so nothing else is advertised.
        assert!(
            config["listen"]["tls"][0].get("advertise").is_none(),
            "{:?}",
            config["listen"]["tls"][0]
        );
    }

    #[test]
    fn a_stack_on_the_host_namespace_keeps_the_internal_hop_to_loopback() {
        // There the proxy holds 5061 on this very machine, so the hop takes a port of its own. It advertises
        // the port the proxy serves, so a peer that opens a new connection to the Contact (an ACK or a BYE
        // from a recording client, an in-dialog request from a phone) reaches the proxy and not loopback.
        let mut telephony = telephony();
        telephony.tls_listen = "127.0.0.1:5062".to_owned();
        let config: Value = serde_saphyr::from_str(&render(&telephony).expect("render"))
            .expect("the rendered configuration parses");
        assert_eq!(
            text(&config["listen"]["tls"][0]["address"]),
            "127.0.0.1:5062"
        );
        assert_eq!(
            text(&config["listen"]["tls"][0]["advertise"]),
            "192.0.2.10:5061"
        );
        // The hop still takes the PROXY header, whichever port it is on.
        assert_eq!(proxy_protocol_from(&config), vec!["192.0.2.7/32"]);
    }

    #[test]
    fn the_hop_advertises_an_ipv6_address_in_brackets_with_the_public_port() {
        assert_eq!(
            tls_hop_advertise("[::1]:5062", "2001:db8::10").as_deref(),
            Some("[2001:db8::10]:5061")
        );
        assert_eq!(
            tls_hop_advertise("127.0.0.1:5062", "pbx.example.com").as_deref(),
            Some("pbx.example.com:5061")
        );
        assert_eq!(tls_hop_advertise("0.0.0.0:5061", "192.0.2.10"), None);
    }

    #[test]
    fn a_tls_listener_backs_the_re_encrypted_hop_from_the_proxy() {
        // The proxy terminates the phone's TLS and re-encrypts to this listener, rather than
        // forwarding plain TCP: only a TLS (or WS) inbound connection is registered for reuse, so this
        // is what lets siphon-sip ring a phone that registered through the proxy. The listener needs a
        // certificate, so the block must always be present alongside it.
        let config = rendered();
        let tls_listeners: Vec<&str> = config["listen"]["tls"]
            .as_array()
            .unwrap_or_else(|| panic!("listen.tls is not a sequence"))
            .iter()
            .map(|entry| text(&entry["address"]))
            .collect();
        assert_eq!(tls_listeners, vec!["0.0.0.0:5061"]);
        assert_eq!(
            text(&config["tls"]["certificate"]),
            "/etc/siphon/tls/tls.crt"
        );
        assert_eq!(
            text(&config["tls"]["private_key"]),
            "/etc/siphon/tls/tls.key"
        );
    }

    #[test]
    fn a_value_siphon_sip_would_expand_from_its_environment_is_refused() {
        let mut telephony = telephony();
        telephony.control_token = "abc${HOME}".to_owned();
        assert_eq!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "control token"
            })
        );
        let mut telephony = self::telephony();
        telephony.local_domains = vec!["${DOMAIN}".to_owned()];
        assert_eq!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "local domain"
            })
        );
    }

    #[test]
    fn the_same_settings_always_render_the_same_file() {
        assert_eq!(render(&telephony()), render(&telephony()));
    }

    /// The names of the rendered media profiles, in the order the file holds them.
    fn profile_names(config: &Value) -> Vec<&str> {
        config["media"]["profiles"]
            .as_object()
            .unwrap_or_else(|| panic!("media.profiles is not a mapping"))
            .keys()
            .map(String::as_str)
            .collect()
    }

    /// A node of a cluster that is also a Teams SBC and takes WhatsApp calls, so every twin is rendered.
    fn telephony_in_a_cluster_with_every_feature() -> Telephony {
        Telephony {
            cluster_hop_profiles: true,
            teams: telephony_as_teams_sbc().teams,
            whatsapp: telephony_with_whatsapp().whatsapp,
            ..telephony()
        }
    }

    fn rendered_in_a_cluster_with_every_feature() -> Value {
        let text = render(&telephony_in_a_cluster_with_every_feature())
            .unwrap_or_else(|error| panic!("render: {error}"));
        yaml_value(&text)
    }

    fn every_twin() -> Vec<&'static str> {
        TO_NODE_TWINS
            .iter()
            .chain(FROM_NODE_TWINS.iter())
            .map(|(_, twin)| *twin)
            .collect()
    }

    fn flags_of<'a>(profiles: &'a Value, name: &str, half: &str) -> Vec<&'a str> {
        profiles[name][half]["flags"]
            .as_array()
            .map(|flags| flags.iter().map(text).collect())
            .unwrap_or_default()
    }

    #[test]
    fn a_single_node_renders_no_hop_twin_and_no_profile_flags_a_leg_asymmetric() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for twin in every_twin() {
            assert!(
                profiles[twin].is_null(),
                "{twin} is rendered on a single node"
            );
        }
        for name in profile_names(&config) {
            for half in ["offer", "answer"] {
                assert!(
                    !flags_of(profiles, name, half).contains(&"asymmetric"),
                    "{name} {half}"
                );
            }
        }
        // The positive control: the same settings in a cluster do render them, so the absence above is the
        // gate and not a twin that was never written.
        let clustered = yaml_value(
            &render(&Telephony {
                cluster_hop_profiles: true,
                ..telephony()
            })
            .expect("renders"),
        );
        assert!(!clustered["media"]["profiles"][TRUNK_TO_NODE_PROFILE].is_null());
        assert!(!clustered["media"]["profiles"][TRUNK_FROM_NODE_PROFILE].is_null());
    }

    #[test]
    fn a_cluster_renders_the_single_nodes_profiles_unchanged_beside_its_twins() {
        let single = rendered_with_everything_but_a_cluster();
        let clustered = rendered_in_a_cluster_with_every_feature();
        let twins = every_twin();
        let mut compared = 0;
        for name in profile_names(&single) {
            assert_eq!(
                single["media"]["profiles"][name], clustered["media"]["profiles"][name],
                "{name} changes in a cluster"
            );
            compared += 1;
        }
        assert!(compared > 30, "{compared} profiles compared");
        let mut names: Vec<&str> = profile_names(&clustered);
        names.retain(|name| !twins.contains(name));
        assert_eq!(
            names,
            profile_names(&single),
            "a cluster adds the twins and nothing else"
        );
        // What those unchanged profiles are, so equality is not two copies of the same mistake: the phone's
        // own legs keep `symmetric`, a phone calling out keeps its source hint, none flags asymmetric.
        let profiles = &clustered["media"]["profiles"];
        for half in ["offer", "answer"] {
            assert_eq!(flags_of(profiles, PHONE_PROFILE, half), vec!["symmetric"]);
        }
        assert_eq!(
            profiles[PHONE_TO_TRUNK_PROFILE]["offer"]["received_from"].as_bool(),
            Some(true)
        );
        for name in profile_names(&clustered) {
            if twins.contains(&name) {
                continue;
            }
            for half in ["offer", "answer"] {
                assert!(
                    !flags_of(profiles, name, half).contains(&"asymmetric"),
                    "{name} {half} faces a phone, a carrier or a browser and must keep latching"
                );
            }
        }
    }

    fn rendered_with_everything_but_a_cluster() -> Value {
        let text = render(&Telephony {
            cluster_hop_profiles: false,
            ..telephony_in_a_cluster_with_every_feature()
        })
        .unwrap_or_else(|error| panic!("render: {error}"));
        yaml_value(&text)
    }

    #[test]
    fn every_profile_dialled_to_another_node_flags_the_dialled_leg_asymmetric_and_is_otherwise_its_original()
     {
        let config = rendered_in_a_cluster_with_every_feature();
        let profiles = &config["media"]["profiles"];
        assert_eq!(TO_NODE_TWINS.len(), 5);
        for (original, twin) in TO_NODE_TWINS {
            assert!(!profiles[original].is_null(), "{original} is not rendered");
            // The `answer` half's flags are read against the dialled party's leg, which is the hop.
            assert_eq!(
                flags_of(profiles, twin, "answer"),
                vec!["asymmetric"],
                "{twin}"
            );
            assert!(
                !flags_of(profiles, twin, "offer").contains(&"asymmetric"),
                "{twin}: the caller's leg faces a phone, a carrier or a browser and keeps latching"
            );
            for half in ["offer", "answer"] {
                assert!(
                    !flags_of(profiles, twin, half).contains(&"symmetric"),
                    "{twin} {half}: symmetric and asymmetric contradict on a flagged leg"
                );
            }
            // Equal to the original but for that one flag.
            let mut expected = profiles[original].clone();
            expected["answer"]["flags"] = serde_json::json!(["asymmetric"]);
            assert_eq!(
                profiles[twin], expected,
                "{twin} differs from {original} beyond the flag"
            );
            // And the original has no such flag.
            assert!(
                flags_of(profiles, original, "answer").is_empty(),
                "{original}"
            );
        }
    }

    #[test]
    fn every_profile_a_node_dials_on_with_flags_the_calling_nodes_leg_asymmetric_and_not_the_party_dialled()
     {
        let config = rendered_in_a_cluster_with_every_feature();
        let profiles = &config["media"]["profiles"];
        assert_eq!(FROM_NODE_TWINS.len(), 4);
        for (original, twin) in FROM_NODE_TWINS {
            assert!(!profiles[original].is_null(), "{original} is not rendered");
            // The `offer` half's flags are read against the caller's leg, which is the hop.
            assert_eq!(
                flags_of(profiles, twin, "offer"),
                vec!["asymmetric"],
                "{twin}"
            );
            assert!(
                profiles[twin]["offer"]["received_from"].is_null(),
                "{twin}: the hop is no phone behind NAT, so it takes no source hint"
            );
            // The party dialled on keeps exactly the gate it had.
            assert_eq!(
                profiles[twin]["answer"], profiles[original]["answer"],
                "{twin}"
            );
            assert!(
                !flags_of(profiles, twin, "answer").contains(&"asymmetric"),
                "{twin}: the dialled party's leg keeps latching"
            );
            // The rest of the offer half, the media the hop is offered, is the original's.
            let mut expected = profiles[original]["offer"].clone();
            expected["flags"] = serde_json::json!(["asymmetric"]);
            expected
                .as_object_mut()
                .expect("a mapping")
                .remove("received_from");
            assert_eq!(profiles[twin]["offer"], expected, "{twin}");
        }
        // The phone's profile is the one that matters most: its `symmetric` stays on the half that gates the
        // phone, and is gone from the half that is the hop.
        assert_eq!(
            flags_of(profiles, PHONE_PROFILE, "offer"),
            vec!["symmetric"]
        );
        assert_eq!(
            flags_of(profiles, PHONE_FROM_NODE_PROFILE, "answer"),
            vec!["symmetric"]
        );
    }

    #[test]
    fn the_names_the_control_plane_may_answer_with_include_the_twins_only_in_a_cluster() {
        let single = rendered_profile_names(true, true, false);
        let clustered = rendered_profile_names(true, true, true);
        for twin in every_twin() {
            assert!(clustered.contains(&twin), "{twin}");
            assert!(!single.contains(&twin), "{twin}");
        }
        assert_eq!(clustered.len(), single.len() + 9);
        // Without Teams and WhatsApp, their twins are not rendered either.
        let plain = rendered_profile_names(false, false, true);
        assert!(!plain.contains(&TEAMS_TO_TRUNK_TO_NODE_PROFILE));
        assert!(!plain.contains(&WHATSAPP_TO_TRUNK_TO_NODE_PROFILE));
        assert!(plain.contains(&TRUNK_TO_NODE_PROFILE));
    }

    #[test]
    fn a_deployment_without_teams_renders_exactly_what_it_always_rendered() {
        // Against literals rather than against the Teams-off branch of the code, so a change that leaked
        // anything Teams into a deployment without it fails here: one TLS listener, the proxy's, with no
        // advertise; the internal certificate alone, with no SNI entry and no client certificate; and the
        // profiles this stack always had.
        let config = rendered();
        assert_eq!(
            config["listen"]["tls"],
            serde_json::json!([{
                "address": "0.0.0.0:5061",
                "proxy_protocol": { "from": ["192.0.2.7/32"] },
            }])
        );
        assert_eq!(
            config["tls"],
            serde_json::json!({
                "certificate": "/etc/siphon/tls/tls.crt",
                "private_key": "/etc/siphon/tls/tls.key",
            })
        );
        assert_eq!(
            profile_names(&config),
            vec![
                "browser_anchor",
                "browser_callee_anchor",
                "browser_callee_voice_bot",
                "browser_callee_voice_bot_bot_turns",
                "browser_callee_voice_bot_raw",
                "browser_to_browser",
                "browser_to_phone",
                "browser_to_trunk",
                "browser_to_trunk_srtp",
                "browser_voice_bot",
                "browser_voice_bot_bot_turns",
                "browser_voice_bot_raw",
                "ivr_anchor",
                "phone",
                "phone_anchor",
                "phone_to_browser",
                "phone_to_trunk",
                "phone_to_trunk_srtp",
                "phone_voice_bot",
                "phone_voice_bot_bot_turns",
                "phone_voice_bot_raw",
                "to_browser",
                "trunk",
                "trunk_srtp",
                "voice_bot",
                "voice_bot_bot_turns",
                "voice_bot_raw",
            ]
        );
        assert_eq!(trusted_cidrs(&config), vec!["192.0.2.7/32"]);
    }

    /// The same settings for a deployment that takes WhatsApp calls.
    fn telephony_with_whatsapp() -> Telephony {
        Telephony {
            whatsapp: Some(WhatsAppGateway {
                proxy: "wa.meta.vc:5061".to_owned(),
                signalling_networks: vec!["192.0.2.0/24".to_owned(), "2001:db8::/32".to_owned()],
            }),
            ..telephony()
        }
    }

    fn rendered_with_whatsapp() -> Value {
        let text =
            render(&telephony_with_whatsapp()).unwrap_or_else(|error| panic!("render: {error}"));
        serde_saphyr::from_str(&text).unwrap_or_else(|error| panic!("not YAML: {error}\n{text}"))
    }

    #[test]
    fn a_deployment_without_whatsapp_renders_no_static_gateway_group_and_the_same_exemptions() {
        let config = rendered();
        assert!(config["gateway"].get("groups").is_none());
        assert_eq!(text(&config["gateway"]["backend"]), "http");
        assert_eq!(trusted_cidrs(&config), vec!["192.0.2.7/32"]);
    }

    #[test]
    fn whatsapp_renders_a_static_barred_group_with_no_probe_beside_the_http_source() {
        let config = rendered_with_whatsapp();
        let gateway = &config["gateway"];
        // The http source is untouched: the trunks and Teams are still read from it.
        assert_eq!(text(&gateway["backend"]), "http");
        assert_eq!(
            text(&gateway["http"]["url"]),
            "http://127.0.0.1:9109/internal/gateways"
        );
        assert_eq!(
            gateway["groups"],
            serde_json::json!([{
                "name": "whatsapp",
                "algorithm": "weighted",
                "session_modification": "barred",
                "probe": { "enabled": false },
                "source_networks": ["192.0.2.0/24", "2001:db8::/32"],
                "destinations": [{ "uri": "sip:wa.meta.vc:5061;transport=tls" }],
            }])
        );
    }

    #[test]
    fn the_whatsapp_destination_follows_the_configured_proxy() {
        let mut telephony = telephony_with_whatsapp();
        if let Some(whatsapp) = telephony.whatsapp.as_mut() {
            whatsapp.proxy = "[::1]:15061".to_owned();
        }
        let text = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value = serde_saphyr::from_str(&text).expect("yaml");
        assert_eq!(
            config["gateway"]["groups"][0]["destinations"][0]["uri"],
            "sip:[::1]:15061;transport=tls"
        );
    }

    #[test]
    fn whatsapp_without_the_http_source_renders_the_static_group_alone() {
        let telephony = Telephony {
            gateway_url: None,
            ..telephony_with_whatsapp()
        };
        let text = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value = serde_saphyr::from_str(&text).expect("yaml");
        assert_eq!(config["gateway"]["backend"], "static");
        assert!(config["gateway"].get("http").is_none());
        assert_eq!(config["gateway"]["groups"][0]["name"], "whatsapp");
    }

    #[test]
    fn metas_networks_are_exempt_from_the_abuse_controls_after_the_proxy_and_the_trunks() {
        let telephony = Telephony {
            trunk_networks: vec!["198.51.100.0/24".to_owned()],
            ..telephony_with_whatsapp()
        };
        let text = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value = serde_saphyr::from_str(&text).expect("yaml");
        assert_eq!(
            trusted_cidrs(&config),
            vec![
                "192.0.2.7/32",
                "198.51.100.0/24",
                "192.0.2.0/24",
                "2001:db8::/32"
            ]
        );
    }

    #[test]
    fn a_whatsapp_network_or_proxy_siphon_sip_could_not_use_is_refused_not_dropped() {
        for network in ["192.0.2.0", "192.0.2.0/0", "192.0.2.0/33", "garbage/8"] {
            let mut telephony = telephony_with_whatsapp();
            if let Some(whatsapp) = telephony.whatsapp.as_mut() {
                whatsapp.signalling_networks.push(network.to_owned());
            }
            assert!(
                matches!(
                    render(&telephony),
                    Err(RenderError::WhatsAppNetwork { ref value }) if value == network
                ),
                "{network}"
            );
        }
        for proxy in ["wa.meta.vc", "wa.meta.vc:0", "a b:5061"] {
            let mut telephony = telephony_with_whatsapp();
            if let Some(whatsapp) = telephony.whatsapp.as_mut() {
                whatsapp.proxy = proxy.to_owned();
            }
            assert!(
                matches!(render(&telephony), Err(RenderError::WhatsAppProxy { .. })),
                "{proxy}"
            );
        }
    }

    fn whatsapp_and_teams() -> Value {
        let telephony = Telephony {
            teams: telephony_as_teams_sbc().teams,
            ..telephony_with_whatsapp()
        };
        let text = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        yaml_value(&text)
    }

    /// Every profile that faces Meta, with the half that does.
    const WHATSAPP_FACING: [(&str, &str); 8] = [
        (WHATSAPP_PROFILE, "answer"),
        (WHATSAPP_TO_PHONE_PROFILE, "answer"),
        (WHATSAPP_TO_BROWSER_PROFILE, "answer"),
        (WHATSAPP_TO_TRUNK_PROFILE, "answer"),
        (WHATSAPP_TO_TEAMS_PROFILE, "answer"),
        (WHATSAPP_VOICE_BOT_PROFILE, "answer"),
        (WHATSAPP_VOICE_BOT_BOT_TURNS_PROFILE, "answer"),
        (WHATSAPP_VOICE_BOT_RAW_PROFILE, "answer"),
    ];

    #[test]
    fn only_a_deployment_that_takes_whatsapp_renders_the_profiles_a_whatsapp_caller_has() {
        let without = rendered();
        let with = rendered_with_whatsapp();
        for (name, _) in WHATSAPP_FACING {
            assert!(without["media"]["profiles"][name].is_null(), "{name}");
            // The Teams one needs a Teams SBC as well: nothing rings a Teams user without one.
            assert_eq!(
                with["media"]["profiles"][name].is_null(),
                name == WHATSAPP_TO_TEAMS_PROFILE,
                "{name}"
            );
        }
        // Everything a deployment without WhatsApp has is still there, and the same.
        for name in profile_names(&without) {
            assert_eq!(
                with["media"]["profiles"][name], without["media"]["profiles"][name],
                "{name}"
            );
        }
        let both = whatsapp_and_teams();
        assert!(!both["media"]["profiles"][WHATSAPP_TO_TEAMS_PROFILE].is_null());
        // Nine without Teams: the anchor, three dials and three bots a WhatsApp caller has, and the two a
        // phone and a browser place a call out to a WhatsApp user with.
        assert_eq!(
            profile_names(&with).len(),
            profile_names(&without).len() + 9
        );
        // Nine with Teams: the five it always added, and the anchor and the three bots a placed call or a
        // consult rings a Teams user on.
        assert_eq!(profile_names(&both).len(), profile_names(&with).len() + 9);
    }

    #[test]
    fn meta_is_answered_sdes_srtp_with_opus_and_telephone_event_and_no_hint_on_every_profile_that_faces_it()
     {
        let config = whatsapp_and_teams();
        let profiles = &config["media"]["profiles"];
        for (name, half) in WHATSAPP_FACING {
            let facing = &profiles[name][half];
            assert_eq!(text(&facing["transport_protocol"]), "RTP/SAVP", "{name}");
            assert_eq!(text(&facing["ice"]), "remove", "{name}");
            assert_eq!(text(&facing["dtls"]), "off", "{name}");
            assert_eq!(
                facing["codec"]["offer"],
                serde_json::json!(["opus", "telephone-event"]),
                "{name}: nothing but Opus and telephone-event is ever offered toward Meta"
            );
            assert!(facing["codec"]["transcode"].is_null(), "{name}");
            assert!(facing["rtcp_mux"].is_null(), "{name}");
        }
        // A WhatsApp caller is anchored without any source hint: Meta signals the address its media leaves.
        assert!(profiles[WHATSAPP_PROFILE]["answer"]["received_from"].is_null());
    }

    #[test]
    fn a_whatsapp_caller_ringing_a_phone_offers_the_phone_exactly_what_the_phone_profile_does() {
        let config = rendered_with_whatsapp();
        let profiles = &config["media"]["profiles"];
        let to_phone = &profiles[WHATSAPP_TO_PHONE_PROFILE];
        let phone = &profiles[PHONE_PROFILE];
        // The phone's own source gate and hint travel on the `answer` half for the dialled party, and its
        // SDES-SRTP is the transport it is offered; its codecs are G.722 and G.711 and the engine transcodes.
        assert_eq!(text(&to_phone["offer"]["transport_protocol"]), "RTP/SAVP");
        assert_eq!(
            text(&to_phone["offer"]["transport_protocol"]),
            text(&phone["offer"]["transport_protocol"])
        );
        assert_eq!(to_phone["answer"]["flags"], phone["answer"]["flags"]);
        assert_eq!(
            to_phone["answer"]["received_from"],
            phone["answer"]["received_from"]
        );
        assert_eq!(
            to_phone["offer"]["codec"]["offer"],
            serde_json::json!(["G722", "PCMA", "PCMU"])
        );
        // Meta offers Opus alone, so the phone's codecs must be added as transcode targets: a whitelist by
        // itself leaves the engine keeping the Opus it may not remove, which no desk phone answers.
        assert_eq!(
            to_phone["offer"]["codec"]["transcode"],
            serde_json::json!(["G722", "PCMA", "PCMU"])
        );
        // The control: a browser's own call toward a phone needs no targets, since a browser offers G.711
        // beside Opus, and otherwise the two differ in the caller half alone.
        let browser = &profiles[BROWSER_TO_PHONE_PROFILE];
        assert!(browser["offer"]["codec"]["transcode"].is_null());
        assert_eq!(
            to_phone["offer"]["transport_protocol"],
            browser["offer"]["transport_protocol"]
        );
        assert_eq!(
            to_phone["offer"]["codec"]["offer"],
            browser["offer"]["codec"]["offer"]
        );
        assert_ne!(to_phone["answer"], browser["answer"]);
    }

    #[test]
    fn every_whatsapp_call_toward_a_party_that_cannot_take_opus_names_its_codecs_as_transcode_targets()
     {
        let config = whatsapp_and_teams();
        let profiles = &config["media"]["profiles"];
        for name in [
            WHATSAPP_TO_PHONE_PROFILE,
            WHATSAPP_TO_TRUNK_PROFILE,
            WHATSAPP_TO_TEAMS_PROFILE,
        ] {
            assert_eq!(
                profiles[name]["offer"]["codec"]["transcode"],
                serde_json::json!(["G722", "PCMA", "PCMU"]),
                "{name}"
            );
        }
    }

    #[test]
    fn a_whatsapp_caller_toward_another_nodes_engine_offers_plain_rtp_and_no_hint_on_either_half_and_no_carrier_profile_exists()
     {
        let config = rendered_with_whatsapp();
        let profiles = &config["media"]["profiles"];
        // A WhatsApp call is never bridged to a carrier, so no carrier profile (SRTP or otherwise) is rendered.
        assert!(profiles["whatsapp_to_trunk_srtp"].is_null());
        let (name, transport) = (WHATSAPP_TO_TRUNK_PROFILE, "RTP/AVP");
        let profile = &profiles[name];
        assert_eq!(text(&profile["offer"]["transport_protocol"]), transport);
        assert!(profile["offer"]["received_from"].is_null(), "{name}");
        assert!(profile["answer"]["received_from"].is_null(), "{name}");
        assert!(profile["answer"]["flags"].is_null(), "{name}: no gate flag");
    }

    /// The calls a phone and a browser place to a WhatsApp user are faced at Meta on the half that faces the
    /// dialled party, `offer`, and keep their own caller half. The controls are the carrier call out and the
    /// browser's call to a carrier, whose caller halves they must equal.
    #[test]
    fn a_call_out_to_a_whatsapp_user_offers_meta_sdes_opus_and_keeps_the_callers_own_half() {
        let without = rendered();
        for name in [PHONE_TO_WHATSAPP_PROFILE, BROWSER_TO_WHATSAPP_PROFILE] {
            assert!(without["media"]["profiles"][name].is_null(), "{name}");
        }
        let config = rendered_with_whatsapp();
        let profiles = &config["media"]["profiles"];
        for name in [PHONE_TO_WHATSAPP_PROFILE, BROWSER_TO_WHATSAPP_PROFILE] {
            let offer = &profiles[name]["offer"];
            assert_eq!(text(&offer["transport_protocol"]), "RTP/SAVP", "{name}");
            assert_eq!(text(&offer["ice"]), "remove", "{name}");
            assert_eq!(text(&offer["dtls"]), "off", "{name}");
            assert_eq!(
                offer["codec"]["offer"],
                serde_json::json!(["opus", "telephone-event"]),
                "{name}: nothing but Opus and telephone-event is offered toward Meta"
            );
            // A phone offers no Opus, so Opus is a target and not only a whitelist entry.
            assert_eq!(
                offer["codec"]["transcode"],
                serde_json::json!(["opus"]),
                "{name}"
            );
            assert!(offer["rtcp_mux"].is_null(), "{name}");
        }
        // The phone is answered as it is toward a carrier (plain RTP) and takes its source hint.
        let phone = &profiles[PHONE_TO_WHATSAPP_PROFILE];
        let carrier = &profiles[PHONE_TO_TRUNK_PROFILE];
        assert_eq!(phone["answer"], carrier["answer"]);
        assert_eq!(
            phone["offer"]["received_from"],
            carrier["offer"]["received_from"]
        );
        assert_eq!(phone["offer"]["received_from"], serde_json::json!(true));
        // The browser keeps WebRTC on its own half, exactly as it does toward a carrier.
        let browser = &profiles[BROWSER_TO_WHATSAPP_PROFILE];
        assert_eq!(
            browser["answer"],
            profiles[BROWSER_TO_TRUNK_PROFILE]["answer"]
        );
        assert_eq!(
            text(&browser["answer"]["transport_protocol"]),
            "UDP/TLS/RTP/SAVPF"
        );
        assert_ne!(
            browser["offer"]["received_from"],
            serde_json::json!(true),
            "a browser's ICE verifies its address, so no hint"
        );
        // And nothing here is Meta's inbound shape: those faced Meta on the `answer` half.
        assert_ne!(
            profiles[WHATSAPP_PROFILE]["answer"], phone["answer"],
            "a call out is not an inbound answer"
        );
    }

    #[test]
    fn a_whatsapp_voice_bot_keeps_everything_that_makes_the_bot_work_and_changes_only_the_meta_leg()
    {
        let config = rendered_with_whatsapp();
        let profiles = &config["media"]["profiles"];
        for media in BotMedia::ALL {
            let plain = &profiles[voice_bot_profile_name(media, false)];
            let whatsapp = &profiles[whatsapp_voice_bot_profile_name(media)];
            assert_eq!(whatsapp["offer"], plain["offer"], "{media:?}");
            for field in [
                "flags",
                "replace",
                "noise_suppression",
                "echo_cancellation",
                "ws_vad",
                "ws_barge_in",
                "ws_vad_engine",
                "ws_sample_rate",
            ] {
                assert_eq!(
                    whatsapp["answer"][field], plain["answer"][field],
                    "{media:?} {field}"
                );
            }
        }
    }

    #[test]
    fn a_whatsapp_caller_ringing_a_browser_is_sdes_toward_meta_and_webrtc_toward_the_browser() {
        let config = rendered_with_whatsapp();
        let profile = &config["media"]["profiles"][WHATSAPP_TO_BROWSER_PROFILE];
        assert_eq!(
            text(&profile["offer"]["transport_protocol"]),
            "UDP/TLS/RTP/SAVPF"
        );
        assert_eq!(text(&profile["offer"]["ice"]), "force");
        assert_eq!(text(&profile["answer"]["transport_protocol"]), "RTP/SAVP");
        assert_eq!(text(&profile["answer"]["ice"]), "remove");
    }

    #[test]
    fn a_teams_sbc_gets_a_listener_of_its_own_advertising_its_fqdn_and_taking_no_proxy_header() {
        let config = rendered_as_teams_sbc();
        assert_eq!(
            config["listen"]["tls"][1],
            serde_json::json!({
                "address": "0.0.0.0:5068",
                "advertise": "sbc.example.com:5068",
            }),
            "Microsoft connects to this listener directly, so a PROXY header would let it name any address"
        );
        assert_eq!(config["listen"]["tls"].as_array().map(Vec::len), Some(2));
    }

    /// The gateway source's `probe_listener` for Microsoft's proxies names `listen.tls[1]`, because
    /// `listen.tls[0]` is the one every probe and call leaves from by default: the phones' listener, a bare
    /// address Microsoft's certificate check refuses. Pinned so a reorder cannot make the default one the
    /// Teams one by accident, or the other way, unnoticed.
    #[test]
    fn the_teams_listener_is_the_second_tls_listener_and_the_default_one_is_the_phones() {
        let config = rendered_as_teams_sbc();
        let default = &config["listen"]["tls"][0];
        assert_eq!(default["address"], "0.0.0.0:5061");
        assert!(
            default["proxy_protocol"].is_object(),
            "the first TLS listener is the phones', behind the proxy: {default}"
        );
        assert_ne!(default["advertise"], "sbc.example.com:5068");
        assert_eq!(config["listen"]["tls"][1]["address"], "0.0.0.0:5068");
        // A deployment that is not a Teams SBC has the phones' listener alone.
        assert_eq!(
            rendered()["listen"]["tls"].as_array().map(Vec::len),
            Some(1)
        );
    }

    /// A node whose SIP binds one address gets a second TCP listener on its cluster address, which is where
    /// another node's hop arrives; the UDP listeners and everything else are what they were.
    #[test]
    fn a_node_bound_to_one_address_listens_for_other_nodes_on_its_cluster_address() {
        let bound = Telephony {
            sip_listen: "198.51.100.7:5060".to_owned(),
            ..telephony()
        };
        let without = yaml_value(&render(&bound).expect("renders"));
        let with = yaml_value(
            &render(&Telephony {
                cluster_listen: Some("203.0.113.7:5060".to_owned()),
                ..bound.clone()
            })
            .expect("renders"),
        );
        assert_eq!(
            with["listen"]["tcp"],
            serde_json::json!(["198.51.100.7:5060", "203.0.113.7:5060"])
        );
        // The positive control for "only the TCP list changed": without a cluster listener it is the one
        // address, and nothing else in the file moves.
        assert_eq!(
            without["listen"]["tcp"],
            serde_json::json!(["198.51.100.7:5060"])
        );
        assert_eq!(with["listen"]["udp"], without["listen"]["udp"]);
        assert_eq!(with["listen"]["tls"], without["listen"]["tls"]);
        assert_eq!(with["security"], without["security"]);
    }

    /// A cluster listener on the address SIP already binds is not rendered a second time: siphon-sip would
    /// refuse the second bind of one address and end.
    #[test]
    fn a_cluster_listener_on_the_sip_address_is_not_bound_twice() {
        let rendered = yaml_value(
            &render(&Telephony {
                sip_listen: "198.51.100.7:5060".to_owned(),
                cluster_listen: Some("198.51.100.7:5060".to_owned()),
                ..telephony()
            })
            .expect("renders"),
        );
        assert_eq!(
            rendered["listen"]["tcp"],
            serde_json::json!(["198.51.100.7:5060"])
        );
    }

    /// A node with no cluster address renders exactly the file it always did: compared as text, so a
    /// reordered key or a new empty one is caught too.
    #[test]
    fn a_node_without_a_cluster_listener_renders_the_file_it_always_did() {
        let rendered = render(&telephony()).expect("renders");
        assert!(
            rendered.contains("tcp:\n  - 0.0.0.0:5060\n  tls:"),
            "{rendered}"
        );
        assert_eq!(
            render(&Telephony {
                cluster_listen: None,
                ..telephony()
            })
            .expect("renders"),
            rendered
        );
    }

    #[test]
    fn a_cluster_listener_that_is_not_a_socket_address_is_refused() {
        for bad in ["203.0.113.7", "node-b:5060", "203.0.113.7:99999"] {
            assert_eq!(
                render(&Telephony {
                    cluster_listen: Some(bad.to_owned()),
                    ..telephony()
                }),
                Err(RenderError::ClusterListen {
                    value: bad.to_owned()
                }),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_proxied_listener_a_tls_phone_reaches_is_unchanged_by_teams() {
        // The regression the Teams listener must not cause: a phone through the TLS proxy is handed
        // whatever Contact and Via the proxied hop writes, and that comes from this one entry and the
        // global `advertised_address`. Both must be exactly what a deployment without Teams renders.
        let without = rendered();
        let with = rendered_as_teams_sbc();
        assert_eq!(with["listen"]["tls"][0], without["listen"]["tls"][0]);
        assert_eq!(
            with["listen"]["tls"][0],
            serde_json::json!({
                "address": "0.0.0.0:5061",
                "proxy_protocol": { "from": ["192.0.2.7/32"] },
            })
        );
        assert_eq!(with["advertised_address"], without["advertised_address"]);
        assert_eq!(with["listen"]["udp"], without["listen"]["udp"]);
        assert_eq!(with["listen"]["tcp"], without["listen"]["tcp"]);
        // The certificate the proxy's hop is shown is the default, which on an SBC is the SBC's own. That is
        // deliberate and harmless: the hop skips verifying it (`TlsServer`), and it is asserted in
        // `a_teams_sbc_presents_its_certificate_to_a_client_that_names_no_server`.
        assert_eq!(proxy_protocol_from(&with), vec!["192.0.2.7/32"]);
    }

    #[test]
    fn a_teams_sbc_presents_its_certificate_to_a_client_that_names_no_server() {
        // A Microsoft proxy that sends no SNI gets the default, so on an SBC the default is the SBC pair and
        // not the internal self-signed one, which no Microsoft proxy would accept.
        let config = rendered_as_teams_sbc();
        assert_eq!(
            text(&config["tls"]["certificate"]),
            "/etc/siphon/teams/fullchain.pem"
        );
        assert_eq!(
            text(&config["tls"]["private_key"]),
            "/etc/siphon/teams/privkey.pem"
        );
        // The positive control: without Teams the default is the internal pair, as it always was.
        let without = rendered();
        assert_eq!(
            text(&without["tls"]["certificate"]),
            "/etc/siphon/tls/tls.crt"
        );
        assert_eq!(
            text(&without["tls"]["private_key"]),
            "/etc/siphon/tls/tls.key"
        );
    }

    #[test]
    fn a_teams_sbc_presents_its_certificate_for_its_fqdn_and_every_subdomain_and_as_a_client() {
        let config = rendered_as_teams_sbc();
        // The base by name, because a wildcard covers exactly one label and so never the base itself, which
        // is the carrier trunk Microsoft probes with OPTIONS.
        assert_eq!(
            config["tls"]["certificates"],
            serde_json::json!([{
                "server_names": ["sbc.example.com", "*.sbc.example.com"],
                "certificate": "/etc/siphon/teams/fullchain.pem",
                "private_key": "/etc/siphon/teams/privkey.pem",
            }])
        );
        assert_eq!(
            text(&config["tls"]["client_certificate"]),
            "/etc/siphon/teams/fullchain.pem"
        );
        assert_eq!(
            text(&config["tls"]["client_private_key"]),
            "/etc/siphon/teams/privkey.pem"
        );
    }

    /// **The authority Microsoft's certificates chain to is rendered only when the deployment names one**, as
    /// `tls.server_ca`, and `tls.verify_server` is never rendered: verification is switched on by the Teams
    /// legs and probes themselves, so every other outbound TLS connection keeps siphon-sip's default. The
    /// control is the same SBC without the bundle, which renders neither, exactly as before.
    #[test]
    fn a_verifying_teams_sbc_names_microsofts_authority_and_turns_verification_on_for_nothing_else()
    {
        let plain = rendered_as_teams_sbc();
        assert!(plain["tls"].get("server_ca").is_none(), "{}", plain["tls"]);
        assert!(plain["tls"].get("verify_server").is_none());
        let mut telephony = telephony_as_teams_sbc();
        if let Some(teams) = &mut telephony.teams {
            teams.server_ca = Some("/etc/siphon/teams/microsoft-roots.pem".to_owned());
        }
        let text_rendered = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let verifying: Value = serde_saphyr::from_str(&text_rendered)
            .unwrap_or_else(|error| panic!("not YAML: {error}\n{text_rendered}"));
        assert_eq!(
            text(&verifying["tls"]["server_ca"]),
            "/etc/siphon/teams/microsoft-roots.pem"
        );
        assert!(verifying["tls"].get("verify_server").is_none());
        // Nothing else about the TLS block moves.
        let mut without = verifying["tls"].clone();
        if let Some(block) = without.as_object_mut() {
            block.remove("server_ca");
        }
        assert_eq!(without, plain["tls"]);
    }

    #[test]
    fn microsofts_signalling_networks_are_exempt_from_the_abuse_controls_and_may_assert_no_phone() {
        let config = rendered_as_teams_sbc();
        assert_eq!(
            trusted_cidrs(&config),
            vec![
                "192.0.2.7/32",
                "52.112.0.0/14",
                "52.120.0.0/14",
                "2603:1063:400::/40"
            ]
        );
        // A peer we answer, never a front: the proxy's PROXY allowlist does not grow.
        assert_eq!(proxy_protocol_from(&config), vec!["192.0.2.7/32"]);
    }

    #[test]
    fn a_teams_sbc_renders_the_profiles_its_calls_are_dialled_with() {
        let config = rendered_as_teams_sbc();
        let profiles = &config["media"]["profiles"];
        // Every profile a deployment without Teams has is still there and the same.
        let without = rendered();
        for name in profile_names(&without) {
            assert_eq!(profiles[name], without["media"]["profiles"][name], "{name}");
        }
        // Toward Teams: SDES-SRTP offered, the caller answered in its own transport, no ICE or DTLS.
        for (name, caller_hint) in [(TEAMS_PROFILE, false), (PHONE_TO_TEAMS_PROFILE, true)] {
            let profile = &profiles[name];
            assert_eq!(
                text(&profile["offer"]["transport_protocol"]),
                "RTP/SAVP",
                "{name}"
            );
            assert!(profile["answer"]["transport_protocol"].is_null(), "{name}");
            for half in ["offer", "answer"] {
                assert_eq!(text(&profile[half]["ice"]), "remove", "{name} {half}");
                assert_eq!(text(&profile[half]["dtls"]), "off", "{name} {half}");
                assert!(
                    profile[half]["flags"].is_null(),
                    "{name} {half}: no gate flag"
                );
            }
            // The caller's hint on the offer half for one of our phones only; never on Teams' half.
            assert_eq!(
                profile["offer"]["received_from"].as_bool().unwrap_or(false),
                caller_hint,
                "{name}"
            );
            assert!(profile["answer"]["received_from"].is_null(), "{name}");
        }
        // From Teams out through a plain trunk: the carrier offered plain RTP, Teams answered in its own.
        let out = &profiles[TEAMS_TO_TRUNK_PROFILE];
        assert_eq!(text(&out["offer"]["transport_protocol"]), "RTP/AVP");
        assert!(out["answer"]["transport_protocol"].is_null());
        assert!(out["offer"]["received_from"].is_null());
        assert!(out["answer"]["received_from"].is_null());
        // A trunk's own profile answers its caller plain RTP, which is why Teams needs this one.
        assert_eq!(
            text(&profiles[TRUNK_PROFILE]["answer"]["transport_protocol"]),
            "RTP/AVP"
        );
        assert_eq!(
            profile_names(&config).len(),
            profile_names(&without).len() + 8
        );
    }

    #[test]
    fn a_teams_sbc_renders_an_srtp_early_offer_for_a_placed_call_and_a_bots_consult() {
        let config = rendered_as_teams_sbc();
        let profiles = &config["media"]["profiles"];
        // `half` of `profile` without its transport, to compare with the plain profile it is made from.
        let without_transport = |profile: &serde_json::Value, half: &str| {
            let mut half = profile[half].clone();
            if let Some(fields) = half.as_object_mut() {
                fields.remove("transport_protocol");
            }
            half
        };
        // The single leg a placed call rings a Teams user on: the anchor, with SDES-SRTP on the answer half the
        // engine makes the early offer from and on the offer half a later bridge re-offers from, and nothing
        // else changed from the plain anchor.
        let plain = &profiles[ANCHOR_PROFILE];
        let teams = &profiles[TEAMS_ANCHOR_PROFILE];
        for half in ["offer", "answer"] {
            assert_eq!(
                text(&teams[half]["transport_protocol"]),
                "RTP/SAVP",
                "{half}"
            );
            assert!(plain[half]["transport_protocol"].is_null(), "{half}");
            assert_eq!(without_transport(teams, half), plain[half], "{half}");
        }
        // A bot's consult to a Teams user, one per media setting of the bot: the plain bot profile with both
        // halves SDES-SRTP, every bot knob kept.
        for media in BotMedia::ALL {
            let bot = &profiles[voice_bot_profile_name(media, false)];
            let name = teams_voice_bot_profile_name(media);
            let teams = &profiles[name];
            for half in ["offer", "answer"] {
                assert_eq!(
                    text(&teams[half]["transport_protocol"]),
                    "RTP/SAVP",
                    "{name} {half}"
                );
                assert!(
                    bot[half]["transport_protocol"].is_null(),
                    "{name} {half}: the plain bot profile stays plain RTP"
                );
                assert_eq!(without_transport(teams, half), bot[half], "{name} {half}");
            }
        }
        // None of them is rendered without Teams: siphon-sip would refuse nothing, but a profile nobody can
        // name is a profile nobody reviews.
        let without = rendered();
        for name in std::iter::once(TEAMS_ANCHOR_PROFILE)
            .chain(BotMedia::ALL.into_iter().map(teams_voice_bot_profile_name))
        {
            assert!(without["media"]["profiles"].get(name).is_none(), "{name}");
            assert!(
                rendered_profile_names(true, false, false).contains(&name),
                "{name}"
            );
        }
    }

    #[test]
    fn a_teams_sbc_whose_fqdn_or_networks_siphon_sip_cannot_take_is_not_rendered() {
        // The positive control: the fixture renders.
        assert!(render(&telephony_as_teams_sbc()).is_ok());
        for fqdn in [
            "sbc.example.com:5068",
            "192.0.2.10",
            "[2001:db8::1]",
            "sbc example",
        ] {
            let mut telephony = telephony_as_teams_sbc();
            if let Some(teams) = telephony.teams.as_mut() {
                teams.fqdn = fqdn.to_owned();
            }
            assert!(
                matches!(render(&telephony), Err(RenderError::TeamsFqdn { .. })),
                "{fqdn} was rendered"
            );
        }
        for network in ["52.112.0.0", "0.0.0.0/0"] {
            let mut telephony = telephony_as_teams_sbc();
            if let Some(teams) = telephony.teams.as_mut() {
                teams.signalling_networks = vec![network.to_owned()];
            }
            assert!(
                matches!(render(&telephony), Err(RenderError::TeamsNetwork { .. })),
                "{network} was rendered"
            );
        }
        let mut telephony = telephony_as_teams_sbc();
        if let Some(teams) = telephony.teams.as_mut() {
            teams.certificate = "/etc/${CERTIFICATES}/fullchain.pem".to_owned();
        }
        assert_eq!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "Teams certificate"
            })
        );
    }

    fn store(url: &str) -> RegistrarStore {
        RegistrarStore {
            url: url.to_owned(),
            password: None,
            sentinel_password: None,
            ca_file: None,
        }
    }

    /// The node the store tests render as: not the default id, so a prefix that ignored it would show.
    fn on_node(node: &str, store: RegistrarStore) -> Telephony {
        Telephony {
            node_id: crate::instances::NodeId::parse(node).expect("node id"),
            registrar_store: Some(store),
            ..telephony()
        }
    }

    fn registrar_of(telephony: &Telephony) -> Value {
        let text = render(telephony).unwrap_or_else(|error| panic!("render: {error}"));
        yaml_value(&text)["registrar"].clone()
    }

    #[test]
    fn a_node_without_a_registrar_store_keeps_its_registrar_in_memory() {
        let registrar = rendered()["registrar"].clone();
        assert_eq!(text(&registrar["backend"]), "memory");
        assert_eq!(registrar.get("redis"), None);
        let text = render(&telephony()).expect("renders");
        assert!(!text.contains("redis"), "{text}");
    }

    fn registrant_http_of(telephony: &Telephony) -> (String, Value) {
        let text = render(telephony).unwrap_or_else(|error| panic!("render: {error}"));
        (
            text.clone(),
            yaml_value(&text)["registrant"]["http"].clone(),
        )
    }

    #[test]
    fn with_the_registrar_store_the_trunk_source_also_names_its_lookup_by_aor() {
        let (text_of_file, http) =
            registrant_http_of(&on_node("node-a", store("redis://198.51.100.20:6379")));
        assert_eq!(
            text(&http["lookup_url"]),
            "http://127.0.0.1:9109/internal/registrants/lookup?aor={aor}"
        );
        // siphon-sip replaces the braces itself, so they must reach the file as written.
        assert!(
            text_of_file.contains("lookup?aor={aor}"),
            "the placeholder was altered: {text_of_file}"
        );
        // The same token as the list, and the list is untouched.
        assert_eq!(text(&http["auth_header"]), "Bearer test-token");
        assert_eq!(
            text(&http["url"]),
            "http://127.0.0.1:9109/internal/registrants"
        );
    }

    #[test]
    fn without_the_registrar_store_there_is_no_lookup_to_render() {
        // The positive control above renders it for the same telephony with a store.
        let mut telephony = telephony();
        assert!(telephony.registrant_lookup_url.is_some());
        telephony.registrar_store = None;
        let (_, http) = registrant_http_of(&telephony);
        assert_eq!(http.get("lookup_url"), None);
        assert!(http.get("url").is_some());
    }

    #[test]
    fn a_store_without_a_lookup_route_renders_no_lookup() {
        let mut telephony = on_node("node-a", store("redis://198.51.100.20:6379"));
        telephony.registrant_lookup_url = None;
        let (_, http) = registrant_http_of(&telephony);
        assert_eq!(http.get("lookup_url"), None);
    }

    #[test]
    fn the_registrant_record_prefix_is_left_to_siphon_sips_default_so_nodes_can_see_each_other() {
        let registrar = registrar_of(&on_node("node-a", store("redis://198.51.100.20:6379")));
        assert_eq!(registrar["redis"].get("registrant_key_prefix"), None);
    }

    #[test]
    fn a_redis_url_moves_the_registrar_to_redis_under_the_nodes_own_prefixes_with_read_through_off()
    {
        let registrar = registrar_of(&on_node("node-a", store("redis://198.51.100.20:6379/0")));
        assert_eq!(text(&registrar["backend"]), "redis");
        assert_eq!(
            registrar["redis"],
            serde_json::json!({
                "url": "redis://198.51.100.20:6379/0",
                "key_prefix": "siphon:reg:node-a:",
                "presence_key_prefix": "siphon:presence:node-a:",
                "read_through_ttl_ms": 0,
            })
        );
        // Everything else in the block is what an in-memory registrar renders: only the store moved.
        let memory = rendered()["registrar"].clone();
        for key in [
            "max_contacts",
            "min_expires",
            "max_expires",
            "enforce_auth_aor_match",
            "liveness",
        ] {
            assert_eq!(registrar[key], memory[key], "{key}");
            assert!(!registrar[key].is_null(), "{key}");
        }
    }

    /// Two nodes on one server keep apart: neither node's prefix starts with the other's, even where one
    /// id starts with the other, because each ends in a `:` no node id can hold. siphon-sip's restore and
    /// its index rebuild both walk one prefix, so this is what keeps a node from loading another's phones.
    #[test]
    fn two_nodes_on_one_server_never_share_a_key_prefix() {
        let first = registrar_of(&on_node("node-a", store("redis://198.51.100.20:6379")));
        let second = registrar_of(&on_node("node-a2", store("redis://198.51.100.20:6379")));
        for key in ["key_prefix", "presence_key_prefix"] {
            let (first, second) = (text(&first["redis"][key]), text(&second["redis"][key]));
            assert_ne!(first, second, "{key}");
            assert!(
                !first.starts_with(second) && !second.starts_with(first),
                "{key}: {first} {second}"
            );
        }
        // And the two stores siphon-sip keeps never walk each other's keys.
        assert!(
            !text(&first["redis"]["presence_key_prefix"])
                .starts_with(text(&first["redis"]["key_prefix"]))
        );
    }

    #[test]
    fn a_tls_server_takes_its_password_percent_encoded_in_the_url_and_its_ca_beside_it() {
        let registrar = registrar_of(&on_node(
            "node-a",
            RegistrarStore {
                password: Some("p@ss:w/rd%${x} ".to_owned()),
                ca_file: Some("/etc/siphon/pbx/redis-ca.pem".to_owned()),
                ..store("rediss://198.51.100.20:6380/0")
            },
        ));
        assert_eq!(
            text(&registrar["redis"]["url"]),
            "rediss://:p%40ss%3Aw%2Frd%25%24%7Bx%7D%20@198.51.100.20:6380/0"
        );
        assert_eq!(
            registrar["redis"]["tls"],
            serde_json::json!({ "ca_file": "/etc/siphon/pbx/redis-ca.pem" })
        );
        // A password holding "${" cannot reach siphon-sip's expansion: it is encoded first.
        let text = render(&on_node(
            "node-a",
            RegistrarStore {
                password: Some("${HOME}".to_owned()),
                ..store("rediss://198.51.100.20:6380/0")
            },
        ))
        .expect("renders");
        assert!(!text.contains("${"), "{text}");
        assert!(text.contains("%24%7BHOME%7D"), "{text}");
    }

    #[test]
    fn a_tls_server_without_a_ca_renders_no_tls_block_and_is_verified_against_the_public_roots() {
        let registrar = registrar_of(&on_node("node-a", store("rediss://198.51.100.20:6380")));
        assert_eq!(
            text(&registrar["redis"]["url"]),
            "rediss://198.51.100.20:6380"
        );
        assert_eq!(registrar["redis"].get("tls"), None);
    }

    #[test]
    fn a_sentinel_set_takes_both_passwords_in_its_url() {
        let registrar = registrar_of(&on_node(
            "node-a",
            RegistrarStore {
                password: Some("a b".to_owned()),
                sentinel_password: Some("s&t=".to_owned()),
                ..store("redis+sentinel://198.51.100.21,198.51.100.22:26380/primary/1")
            },
        ));
        assert_eq!(
            text(&registrar["redis"]["url"]),
            "redis+sentinel://:a%20b@198.51.100.21,198.51.100.22:26380/primary/1?sentinel_password=s%26t%3D"
        );
        assert_eq!(registrar["redis"].get("tls"), None);
    }

    #[test]
    fn a_sentinel_set_over_tls_takes_its_ca_beside_the_url() {
        let registrar = registrar_of(&on_node(
            "node-a",
            RegistrarStore {
                ca_file: Some("/etc/siphon/pbx/redis-ca.pem".to_owned()),
                ..store("rediss+sentinel://198.51.100.21/primary")
            },
        ));
        assert_eq!(
            text(&registrar["redis"]["url"]),
            "rediss+sentinel://198.51.100.21/primary"
        );
        assert_eq!(
            text(&registrar["redis"]["tls"]["ca_file"]),
            "/etc/siphon/pbx/redis-ca.pem"
        );
    }

    /// Each refused URL beside the one that differs from it only in what is refused, which renders: so the
    /// refusal is the URL's fault and not a store the renderer cannot take at all.
    #[test]
    fn a_redis_url_siphon_sip_could_not_be_given_is_refused_beside_one_it_can() {
        for (refused, accepted) in [
            ("http://198.51.100.20:6379", "redis://198.51.100.20:6379"),
            (
                "valkeys://198.51.100.20:6379",
                "rediss://198.51.100.20:6379",
            ),
            (
                "redis://:secret@198.51.100.20:6379",
                "redis://198.51.100.20:6379",
            ),
            (
                "redis://user@198.51.100.20:6379",
                "redis://198.51.100.20:6379",
            ),
            (
                "rediss://198.51.100.20:6379?ca_file=/ca.pem",
                "rediss://198.51.100.20:6379",
            ),
            (
                "redis+sentinel://198.51.100.21/primary?sentinel_password=x",
                "redis+sentinel://198.51.100.21/primary",
            ),
            (
                "redis+sentinel://198.51.100.21/primary?protocol=resp3",
                "redis+sentinel://198.51.100.21/primary",
            ),
            (
                "redis+sentinel://198.51.100.21",
                "redis+sentinel://198.51.100.21/primary",
            ),
            (
                "redis+sentinel://198.51.100.21,/primary",
                "redis+sentinel://198.51.100.21/primary",
            ),
            ("redis://${REDIS_HOST}:6379", "redis://198.51.100.20:6379"),
            ("redis:// 198.51.100.20:6379", "redis://198.51.100.20:6379"),
            ("redis://198.51.100.20:6379#0", "redis://198.51.100.20:6379"),
            ("redis://", "redis://198.51.100.20"),
            ("redis:///0", "redis://198.51.100.20/0"),
        ] {
            assert!(
                matches!(
                    render(&on_node("node-a", store(refused))),
                    Err(RenderError::RedisUrl { .. })
                ),
                "{refused} was rendered"
            );
            assert!(check_redis_url(refused).is_err(), "{refused}");
            assert!(
                render(&on_node("node-a", store(accepted))).is_ok(),
                "{accepted} was refused"
            );
        }
    }

    #[test]
    fn a_refused_url_is_not_repeated_in_the_error() {
        let error = render(&on_node(
            "node-a",
            store("redis://:hunter2@198.51.100.20:6379"),
        ))
        .expect_err("refused");
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }

    #[test]
    fn a_secret_for_a_form_the_url_is_not_is_refused_beside_the_form_that_takes_it() {
        let sentinel_password = |url: &str| RegistrarStore {
            sentinel_password: Some("s".to_owned()),
            ..store(url)
        };
        let ca = |url: &str| RegistrarStore {
            ca_file: Some("/etc/siphon/pbx/redis-ca.pem".to_owned()),
            ..store(url)
        };
        for (refused, accepted) in [
            (
                sentinel_password("redis://198.51.100.20"),
                sentinel_password("redis+sentinel://198.51.100.20/primary"),
            ),
            (ca("redis://198.51.100.20"), ca("rediss://198.51.100.20")),
            (
                ca("redis+sentinel://198.51.100.20/primary"),
                ca("rediss+sentinel://198.51.100.20/primary"),
            ),
            (
                RegistrarStore {
                    password: Some(String::new()),
                    ..store("redis://198.51.100.20")
                },
                RegistrarStore {
                    password: Some("p".to_owned()),
                    ..store("redis://198.51.100.20")
                },
            ),
        ] {
            assert!(
                matches!(
                    render(&on_node("node-a", refused.clone())),
                    Err(RenderError::RedisSetting { .. })
                ),
                "{refused:?} was rendered"
            );
            assert!(
                render(&on_node("node-a", accepted.clone())).is_ok(),
                "{accepted:?} was refused"
            );
        }
    }

    #[test]
    fn a_ca_copy_is_named_after_its_content() {
        let first = redis_ca_file_name(b"first");
        assert_eq!(first, redis_ca_file_name(b"first"));
        assert_ne!(first, redis_ca_file_name(b"second"));
        // SHA-256("first"), its first 16 hex digits.
        assert_eq!(first, "redis-ca-a7937b64b8caa58f.pem");
    }

    #[test]
    fn each_url_form_names_its_scheme() {
        assert_eq!(
            check_redis_url("redis://198.51.100.20"),
            Ok(RedisScheme::Plain)
        );
        assert_eq!(
            check_redis_url("rediss://198.51.100.20"),
            Ok(RedisScheme::Tls)
        );
        assert_eq!(
            check_redis_url("redis+sentinel://198.51.100.20/primary"),
            Ok(RedisScheme::Sentinel)
        );
        assert_eq!(
            check_redis_url("rediss+sentinel://198.51.100.20/primary/2"),
            Ok(RedisScheme::SentinelTls)
        );
    }
    fn keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("a mapping")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    fn with_cdr(http: Option<CdrCollector>) -> Telephony {
        Telephony {
            cdr: Some(CdrSettings {
                directory: "/var/log/siphon-cdr".to_owned(),
                rotate_size_mb: 250,
                http,
            }),
            ..telephony()
        }
    }

    #[test]
    fn digest_algorithms_default_to_both_when_unset() {
        assert_eq!(parse_digest_algorithms(None), Ok(vec!["MD5", "SHA-256"]));
    }

    #[test]
    fn digest_algorithms_can_be_md5_alone_or_sha_256_alone() {
        assert_eq!(parse_digest_algorithms(Some("MD5")), Ok(vec!["MD5"]));
        assert_eq!(
            parse_digest_algorithms(Some("SHA-256")),
            Ok(vec!["SHA-256"])
        );
    }

    #[test]
    fn digest_algorithms_keep_the_order_written() {
        assert_eq!(
            parse_digest_algorithms(Some("SHA-256,MD5")),
            Ok(vec!["SHA-256", "MD5"])
        );
        assert_eq!(
            parse_digest_algorithms(Some("MD5,SHA-256")),
            Ok(vec!["MD5", "SHA-256"])
        );
    }

    #[test]
    fn digest_algorithms_match_in_any_case_and_render_canonically() {
        assert_eq!(
            parse_digest_algorithms(Some("md5,sha-256")),
            Ok(vec!["MD5", "SHA-256"])
        );
        assert_eq!(
            parse_digest_algorithms(Some("Sha-256")),
            Ok(vec!["SHA-256"])
        );
    }

    #[test]
    fn digest_algorithms_tolerate_whitespace_around_names() {
        assert_eq!(
            parse_digest_algorithms(Some("  SHA-256 ,\tMD5\n")),
            Ok(vec!["SHA-256", "MD5"])
        );
    }

    #[test]
    fn digest_algorithms_refuse_an_empty_list_naming_the_variable() {
        for empty in ["", "   ", ",", "MD5,", ",MD5", "MD5,,SHA-256"] {
            let error = parse_digest_algorithms(Some(empty)).expect_err(empty);
            assert!(
                error.to_string().contains(DIGEST_ALGORITHMS_VARIABLE),
                "{empty:?}: {error}"
            );
        }
    }

    #[test]
    fn digest_algorithms_refuse_a_name_the_view_holds_no_hash_for() {
        for unknown in [
            "SHA-512-256",
            "SHA-512",
            "MD5-sess",
            "SHA256",
            "plain",
            "MD5,SHA-1",
        ] {
            let error = parse_digest_algorithms(Some(unknown)).expect_err(unknown);
            let message = error.to_string();
            assert!(message.contains(DIGEST_ALGORITHMS_VARIABLE), "{message}");
            assert!(message.contains("not an algorithm"), "{message}");
        }
    }

    #[test]
    fn digest_algorithms_refuse_a_duplicate_even_in_another_case() {
        for duplicate in ["MD5,MD5", "MD5,SHA-256,md5", "sha-256, SHA-256"] {
            let error = parse_digest_algorithms(Some(duplicate)).expect_err(duplicate);
            let message = error.to_string();
            assert!(message.contains(DIGEST_ALGORITHMS_VARIABLE), "{message}");
            assert!(message.contains("twice"), "{message}");
        }
    }

    #[test]
    fn auth_algorithms_render_the_configured_list_in_order() {
        // Positive control beside the narrowed cases: the default still offers both.
        let offered = |algorithms: Vec<&'static str>| -> Vec<String> {
            let rendered = render(&Telephony {
                digest_algorithms: algorithms,
                ..telephony()
            })
            .expect("render");
            let config = yaml_value(&rendered);
            config["auth"]["algorithms"]
                .as_array()
                .expect("auth.algorithms is a list")
                .iter()
                .map(|name| name.as_str().expect("a string").to_owned())
                .collect()
        };
        assert_eq!(offered(vec!["MD5"]), ["MD5"]);
        assert_eq!(offered(vec!["SHA-256", "MD5"]), ["SHA-256", "MD5"]);
        assert_eq!(offered(DIGEST_ALGORITHMS.to_vec()), ["MD5", "SHA-256"]);
    }

    fn arnacon_listener() -> ArnaconListener {
        ArnaconListener {
            listen: "0.0.0.0:9443".to_owned(),
            domain: "apps.example.com".to_owned(),
            auth_url: "http://127.0.0.1:8080/internal/arnacon/auth".to_owned(),
            wake_url: "http://127.0.0.1:8080/internal/arnacon/wake".to_owned(),
            bearer_token_file: "/secrets/registration_token".to_owned(),
        }
    }

    /// A siphon-sip without P34 refuses a file carrying `app_clients`, so a PBX that is no Arnacon endpoint
    /// must not write the key at all, and one that is writes the listener and nothing else changes.
    #[test]
    fn the_arnacon_listener_is_rendered_only_for_an_arnacon_endpoint_and_changes_nothing_else() {
        let without = render(&telephony()).expect("render");
        assert!(!without.contains("app_clients"), "{without}");
        let with = parse(&Telephony {
            arnacon: Some(arnacon_listener()),
            ..telephony()
        });
        let clients = with["app_clients"].as_array().expect("app_clients");
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0]["name"].as_str(), Some("arnacon"));
        assert_eq!(clients[0]["domain"].as_str(), Some("apps.example.com"));
        assert_eq!(
            clients[0]["auth"]["url"].as_str(),
            Some("http://127.0.0.1:8080/internal/arnacon/auth")
        );
        // Taking the key back out leaves exactly the file without it.
        let mut stripped = with.clone();
        stripped
            .as_object_mut()
            .expect("a mapping")
            .remove("app_clients");
        assert_eq!(stripped, parse(&telephony()));
    }

    #[test]
    fn an_arnacon_listener_siphon_sip_would_expand_or_refuse_is_not_rendered() {
        let expanding = render(&Telephony {
            arnacon: Some(ArnaconListener {
                domain: "${DOMAIN}".to_owned(),
                ..arnacon_listener()
            }),
            ..telephony()
        });
        assert!(matches!(expanding, Err(RenderError::Expansion { .. })));
        let remote = render(&Telephony {
            arnacon: Some(ArnaconListener {
                wake_url: "http://192.0.2.10:8080/internal/arnacon/wake".to_owned(),
                ..arnacon_listener()
            }),
            ..telephony()
        });
        assert!(matches!(remote, Err(RenderError::ArnaconWebhook { .. })));
        // The control: the same listener with its own values renders.
        assert!(
            render(&Telephony {
                arnacon: Some(arnacon_listener()),
                ..telephony()
            })
            .is_ok()
        );
    }

    #[test]
    fn an_empty_algorithm_list_is_not_rendered() {
        let error = render(&Telephony {
            digest_algorithms: Vec::new(),
            ..telephony()
        })
        .expect_err("no algorithm to offer");
        assert!(error.to_string().contains(DIGEST_ALGORITHMS_VARIABLE));
    }

    #[test]
    fn json_logs_render_exactly_log_format_json_and_nothing_else_in_that_block() {
        let config = parse(&Telephony {
            log_format: crate::logging::LogFormat::Json,
            ..telephony()
        });
        assert_eq!(keys(&config["log"]), vec!["format"]);
        assert_eq!(text(&config["log"]["format"]), "json");
    }

    #[test]
    fn pretty_logs_render_no_log_block_so_an_upgrade_leaves_the_file_as_it_was() {
        // Pretty is siphon-sip's own default. Rendering it would change the file of every deployment that
        // never set the knob, and siphon-sip would be restarted onto it for nothing.
        let pretty = render(&telephony()).expect("render");
        assert!(!pretty.contains("\nlog:"), "{pretty}");
        assert!(!pretty.contains("\ncdr:"), "{pretty}");
        let json = render(&Telephony {
            log_format: crate::logging::LogFormat::Json,
            ..telephony()
        })
        .expect("render");
        // The positive control: the block really is what the json setting adds.
        assert!(json.contains("\nlog:"), "{json}");
        let without_log = json.replacen("log:\n  format: json\n", "", 1);
        assert_eq!(without_log, pretty);
    }

    #[test]
    fn a_cdr_directory_renders_an_enabled_auto_emitting_file_sink_and_nothing_else() {
        let config = parse(&with_cdr(None));
        let cdr = &config["cdr"];
        assert_eq!(keys(cdr), vec!["auto_emit", "backends", "enabled"]);
        assert_eq!(cdr["enabled"].as_bool(), Some(true));
        assert_eq!(cdr["auto_emit"].as_bool(), Some(true));
        let sinks = cdr["backends"].as_array().expect("backends");
        assert_eq!(sinks.len(), 1);
        assert_eq!(keys(&sinks[0]), vec!["path", "rotate_size_mb", "type"]);
        assert_eq!(text(&sinks[0]["type"]), "file");
        assert_eq!(text(&sinks[0]["path"]), "/var/log/siphon-cdr/cdr.jsonl");
        assert_eq!(sinks[0]["rotate_size_mb"].as_u64(), Some(250));
    }

    #[test]
    fn a_collector_is_a_second_sink_and_a_trailing_slash_on_the_directory_is_harmless() {
        let mut telephony = with_cdr(Some(CdrCollector {
            url: "https://collector.example.com/v1/cdr".to_owned(),
            auth_header: Some("Bearer fake-collector-token".to_owned()),
        }));
        if let Some(cdr) = telephony.cdr.as_mut() {
            cdr.directory = "/var/log/siphon-cdr/".to_owned();
        }
        let config = parse(&telephony);
        let sinks = config["cdr"]["backends"].as_array().expect("backends");
        assert_eq!(sinks.len(), 2);
        assert_eq!(text(&sinks[0]["path"]), "/var/log/siphon-cdr/cdr.jsonl");
        assert_eq!(keys(&sinks[1]), vec!["auth_header", "type", "url"]);
        assert_eq!(text(&sinks[1]["type"]), "http");
        assert_eq!(
            text(&sinks[1]["url"]),
            "https://collector.example.com/v1/cdr"
        );
        assert_eq!(
            text(&sinks[1]["auth_header"]),
            "Bearer fake-collector-token"
        );
    }

    #[test]
    fn a_collector_with_no_token_renders_no_auth_header() {
        let config = parse(&with_cdr(Some(CdrCollector {
            url: "http://collector.example.com/cdr".to_owned(),
            auth_header: None,
        })));
        let sink = &config["cdr"]["backends"][1];
        assert_eq!(keys(sink), vec!["type", "url"]);
    }

    #[test]
    fn a_cdr_setting_siphon_sip_could_not_use_stops_the_render() {
        for directory in ["relative/dir", "", "/", "/var/../etc", "/a b", "/a\nb"] {
            let result = render(&Telephony {
                cdr: Some(CdrSettings {
                    directory: directory.to_owned(),
                    rotate_size_mb: 100,
                    http: None,
                }),
                ..telephony()
            });
            assert!(
                matches!(result, Err(RenderError::CdrDirectory { .. })),
                "{directory:?}: {result:?}"
            );
        }
        for url in [
            "ftp://collector.example.com",
            "collector.example.com",
            "http://",
            "https://a b/",
        ] {
            let result = render(&with_cdr(Some(CdrCollector {
                url: url.to_owned(),
                auth_header: None,
            })));
            assert!(
                matches!(result, Err(RenderError::CdrCollectorUrl { .. })),
                "{url:?}: {result:?}"
            );
        }
        let result = render(&with_cdr(Some(CdrCollector {
            url: "https://collector.example.com/cdr".to_owned(),
            auth_header: Some("Bearer a\nb".to_owned()),
        })));
        assert_eq!(result, Err(RenderError::CdrCollectorToken));
        // The positive control: the same settings, valid, render.
        assert!(render(&with_cdr(None)).is_ok());
    }

    #[test]
    fn a_cdr_value_that_siphon_sip_would_expand_from_its_environment_is_refused() {
        let result = render(&with_cdr(Some(CdrCollector {
            url: "https://collector.example.com/cdr".to_owned(),
            auth_header: Some("Bearer ${HOME}".to_owned()),
        })));
        assert_eq!(
            result,
            Err(RenderError::Expansion {
                field: "CDR collector token"
            })
        );
    }

    #[test]
    fn the_collector_token_is_never_printed_by_debug() {
        let collector = CdrCollector {
            url: "https://collector.example.com/cdr".to_owned(),
            auth_header: Some("Bearer fake-collector-token".to_owned()),
        };
        assert!(!format!("{collector:?}").contains("fake-collector-token"));
    }

    // ── A browser on one leg ────────────────────────────────────────────────────────────────────────

    /// Every profile that faces a browser on at least one half, with the halves that do.
    const BROWSER_FACING: [(&str, &[&str]); 14] = [
        (BROWSER_ANCHOR_PROFILE, &["answer"]),
        (BROWSER_TO_PHONE_PROFILE, &["answer"]),
        (BROWSER_TO_TRUNK_PROFILE, &["answer"]),
        (BROWSER_TO_TRUNK_SRTP_PROFILE, &["answer"]),
        (BROWSER_TO_BROWSER_PROFILE, &["offer", "answer"]),
        (TO_BROWSER_PROFILE, &["offer"]),
        (PHONE_TO_BROWSER_PROFILE, &["offer"]),
        (BROWSER_VOICE_BOT_PROFILE, &["answer"]),
        (BROWSER_VOICE_BOT_BOT_TURNS_PROFILE, &["answer"]),
        (BROWSER_VOICE_BOT_RAW_PROFILE, &["answer"]),
        (BROWSER_CALLEE_ANCHOR_PROFILE, &["offer", "answer"]),
        (BROWSER_CALLEE_VOICE_BOT_PROFILE, &["offer", "answer"]),
        (
            BROWSER_CALLEE_VOICE_BOT_BOT_TURNS_PROFILE,
            &["offer", "answer"],
        ),
        (BROWSER_CALLEE_VOICE_BOT_RAW_PROFILE, &["offer", "answer"]),
    ];

    fn strings(value: &Value) -> Vec<&str> {
        value
            .as_array()
            .unwrap_or_else(|| panic!("{value:?} is not a sequence"))
            .iter()
            .map(text)
            .collect()
    }

    #[test]
    fn a_half_that_faces_a_browser_takes_ice_lite_dtls_srtp_multiplexed_rtcp_and_opus() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for (name, halves) in BROWSER_FACING {
            for half in halves {
                let flags = &profiles[name][*half];
                assert_eq!(
                    text(&flags["transport_protocol"]),
                    "UDP/TLS/RTP/SAVPF",
                    "{name} {half}: DTLS-SRTP, which `RTP/SAVPF` alone does not mean"
                );
                assert_eq!(text(&flags["ice"]), "force", "{name} {half}: ICE-lite");
                assert!(
                    flags["dtls"].is_null(),
                    "{name} {half}: no DTLS role is imposed, so the engine takes active when it answers and actpass when it offers"
                );
                assert_eq!(
                    strings(&flags["rtcp_mux"]),
                    vec!["require"],
                    "{name} {half}"
                );
                assert_eq!(
                    strings(&flags["codec"]["offer"]),
                    vec!["opus"],
                    "{name} {half}"
                );
            }
        }
    }

    #[test]
    fn a_browser_is_offered_opus_even_when_the_other_leg_never_listed_it_and_answered_it_only_when_it_did()
     {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        // Offered: the desk phone or carrier has no Opus to pass on, so the engine adds it.
        for name in [
            TO_BROWSER_PROFILE,
            PHONE_TO_BROWSER_PROFILE,
            BROWSER_TO_BROWSER_PROFILE,
            BROWSER_CALLEE_ANCHOR_PROFILE,
            BROWSER_CALLEE_VOICE_BOT_PROFILE,
            BROWSER_CALLEE_VOICE_BOT_BOT_TURNS_PROFILE,
            BROWSER_CALLEE_VOICE_BOT_RAW_PROFILE,
        ] {
            assert_eq!(
                strings(&profiles[name]["offer"]["codec"]["transcode"]),
                vec!["opus"],
                "{name}"
            );
        }
        // Answered: the browser listed Opus itself, so nothing is added to what it offered.
        for (name, halves) in BROWSER_FACING {
            if halves.contains(&"answer") {
                assert!(
                    profiles[name]["answer"]["codec"]["transcode"].is_null(),
                    "{name}"
                );
            }
        }
    }

    /// What a leg this node places to a browser changes from the plain profile it is the twin of is exactly
    /// what faces a browser (ICE, DTLS-SRTP, multiplexed RTCP, Opus), on both halves, and nothing else: the
    /// bot's wire rate, detector and gate are kept, and no source hint is added. The positive control is the
    /// desk-phone anchor, whose answer half does carry the hint, so the check can tell one from none.
    #[test]
    fn a_leg_placed_to_a_browser_differs_from_its_plain_twin_only_in_what_faces_a_browser() {
        const FACING: [&str; 5] = ["ice", "dtls", "transport_protocol", "rtcp_mux", "codec"];
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        let without_facing = |value: &Value| {
            let mut kept = value.clone();
            if let Some(object) = kept.as_object_mut() {
                for key in FACING {
                    object.remove(key);
                }
            }
            kept
        };
        let mut pairs = vec![(BROWSER_CALLEE_ANCHOR_PROFILE, ANCHOR_PROFILE)];
        for media in BotMedia::ALL {
            pairs.push((
                browser_callee_voice_bot_profile_name(media),
                voice_bot_profile_name(media, false),
            ));
        }
        for (name, plain) in pairs {
            for half in ["offer", "answer"] {
                assert_eq!(
                    without_facing(&profiles[name][half]),
                    without_facing(&profiles[plain][half]),
                    "{name} {half}: only the browser's own fields differ from {plain}"
                );
                assert!(
                    profiles[name][half]["received_from"].is_null(),
                    "{name} {half}: ICE verifies a browser's address, so it takes no source hint"
                );
            }
        }
        assert_eq!(
            profiles[PHONE_ANCHOR_PROFILE]["answer"]["received_from"],
            Value::Bool(true),
            "the control: the desk-phone anchor is hinted, so an absent hint above means something"
        );
    }

    /// The renderer walks the same names the control plane answers with: a browser callee's profile that the
    /// adapter could name but siphon-sip was not started with would fail every such call on the wire.
    #[test]
    fn every_browser_callee_profile_the_control_plane_can_name_is_rendered() {
        let names = rendered_profile_names(false, false, false);
        for name in std::iter::once(BROWSER_CALLEE_ANCHOR_PROFILE).chain(
            BotMedia::ALL
                .into_iter()
                .map(browser_callee_voice_bot_profile_name),
        ) {
            assert!(names.contains(&name), "{name}");
        }
        // The control: a name nothing renders is not in the list.
        assert!(!names.contains(&"browser_callee_nothing"));
    }

    /// A ring of one address-of-record reaches a browser and a desk phone under one profile, so the half
    /// that faces the contacts is resolved per contact by siphon-sip. Only the two profiles a phone-or-
    /// browser ring is dialled with carry it, and only on that half: the half that faces the caller stays
    /// as written, and every other profile (a trunk's, which has no contact to resolve) carries none.
    #[test]
    fn only_the_phone_rings_resolve_their_contacts_per_transport_and_only_toward_the_contacts() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        let resolved = [PHONE_PROFILE, BROWSER_TO_PHONE_PROFILE];
        for name in resolved {
            assert_eq!(
                text(&profiles[name]["offer"]["webrtc"]),
                "auto",
                "{name}: the half toward each contact"
            );
            assert!(
                profiles[name]["answer"]["webrtc"].is_null(),
                "{name}: the half toward the caller is as written"
            );
        }
        // The plain halves are untouched, which is what a desk phone is offered.
        assert_eq!(
            text(&profiles[PHONE_PROFILE]["offer"]["transport_protocol"]),
            "RTP/SAVP"
        );
        // The control: nothing else is resolved, or the assertion above would hold for every profile.
        let profile_names = profiles.as_object().expect("profiles").keys();
        for name in profile_names {
            if resolved.contains(&name.as_str()) {
                continue;
            }
            for half in ["offer", "answer"] {
                assert!(
                    profiles[name.as_str()][half]["webrtc"].is_null(),
                    "{name} {half}"
                );
            }
        }
    }

    #[test]
    fn the_party_across_from_a_browser_stays_plain_and_never_sees_opus() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        // A call a browser placed: the dialled party is offered what its own profile offers it, and only
        // the codecs it can take, so the engine holds the browser on Opus and transcodes.
        for (name, transport) in [
            (BROWSER_TO_PHONE_PROFILE, "RTP/SAVP"),
            (BROWSER_TO_TRUNK_PROFILE, "RTP/AVP"),
            (BROWSER_TO_TRUNK_SRTP_PROFILE, "RTP/SAVP"),
        ] {
            let far = &profiles[name]["offer"];
            assert_eq!(text(&far["transport_protocol"]), transport, "{name}");
            assert_eq!(
                text(&far["ice"]),
                "remove",
                "{name}: no ICE toward the far side"
            );
            assert_eq!(
                text(&far["dtls"]),
                "off",
                "{name}: no DTLS toward the far side"
            );
            assert!(far["rtcp_mux"].is_null(), "{name}");
            assert_eq!(
                strings(&far["codec"]["offer"]),
                vec!["G722", "PCMA", "PCMU"],
                "{name}: no Opus"
            );
        }
        // A call toward a browser: the caller is answered in the transport it offered, with ICE and DTLS
        // stripped, exactly as every plain leg is.
        for name in [TO_BROWSER_PROFILE, PHONE_TO_BROWSER_PROFILE] {
            let caller = &profiles[name]["answer"];
            assert!(caller["transport_protocol"].is_null(), "{name}");
            assert_eq!(text(&caller["ice"]), "remove", "{name}");
            assert_eq!(text(&caller["dtls"]), "off", "{name}");
            assert!(caller["codec"].is_null(), "{name}");
        }
        // And the anchored halves nothing reads: the offer half of an anchored answer is the plain one.
        assert_eq!(
            profiles[BROWSER_ANCHOR_PROFILE]["offer"],
            profiles[ANCHOR_PROFILE]["offer"]
        );
    }

    #[test]
    fn the_phone_behind_nat_keeps_its_source_hint_and_the_browser_never_takes_one() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        // A phone calling a browser: the hint is the caller's, on the offer half.
        assert_eq!(
            profiles[PHONE_TO_BROWSER_PROFILE]["offer"]["received_from"].as_bool(),
            Some(true)
        );
        assert!(profiles[TO_BROWSER_PROFILE]["offer"]["received_from"].is_null());
        // A browser calling a phone: the hint is the dialled phone's, on the answer half, with the phone's
        // gate; a carrier takes neither, as ever.
        let to_phone = &profiles[BROWSER_TO_PHONE_PROFILE];
        assert_eq!(to_phone["answer"]["received_from"].as_bool(), Some(true));
        assert_eq!(strings(&to_phone["answer"]["flags"]), vec![PHONE_GATE]);
        for name in [BROWSER_TO_TRUNK_PROFILE, BROWSER_TO_TRUNK_SRTP_PROFILE] {
            assert!(
                profiles[name]["answer"]["received_from"].is_null(),
                "{name}"
            );
            assert!(profiles[name]["answer"]["flags"].is_null(), "{name}");
        }
        // The positive control for "never": a hint on a browser-facing half is always some phone's, never
        // the browser's own. Those two halves share a half with the phone only because a dial's half
        // carries the party across from it too ([`MediaProfile`]).
        for (name, halves) in BROWSER_FACING {
            for half in halves {
                let hinted = profiles[name][*half]["received_from"]
                    .as_bool()
                    .unwrap_or(false);
                let a_phones = (name, *half) == (BROWSER_TO_PHONE_PROFILE, "answer")
                    || (name, *half) == (PHONE_TO_BROWSER_PROFILE, "offer");
                assert_eq!(hinted, a_phones, "{name} {half}");
            }
        }
    }

    #[test]
    fn a_browser_on_a_bot_call_keeps_everything_that_makes_the_bot_work_and_changes_only_the_browser_leg()
     {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for media in BotMedia::ALL {
            let plain = &profiles[voice_bot_profile_name(media, false)];
            let browser = &profiles[browser_voice_bot_profile_name(media)];
            assert_eq!(browser["offer"], plain["offer"], "{media:?}");
            for field in [
                "flags",
                "replace",
                "noise_suppression",
                "echo_cancellation",
                "ws_vad",
                "ws_barge_in",
                "ws_vad_engine",
                "ws_sample_rate",
            ] {
                assert_eq!(
                    browser["answer"][field], plain["answer"][field],
                    "{media:?} {field}"
                );
            }
        }
    }

    #[test]
    fn only_a_profile_made_for_a_browser_faces_one() {
        // The negative the tests above need a control beside: every other rendered half is still stripped.
        let config = rendered();
        let profiles = config["media"]["profiles"]
            .as_object()
            .unwrap_or_else(|| panic!("media.profiles is not a mapping"));
        let mut checked = 0;
        for (name, profile) in profiles {
            let name = name.as_str();
            for half in ["offer", "answer"] {
                let facing = BROWSER_FACING
                    .iter()
                    .any(|(browser, halves)| *browser == name && halves.contains(&half));
                if facing {
                    continue;
                }
                assert_eq!(text(&profile[half]["ice"]), "remove", "{name} {half}");
                assert_eq!(text(&profile[half]["dtls"]), "off", "{name} {half}");
                assert!(profile[half]["rtcp_mux"].is_null(), "{name} {half}");
                checked += 1;
            }
        }
        assert!(checked >= 30, "{checked} halves checked");
    }

    #[test]
    fn a_teams_sbc_renders_the_browser_to_teams_profile_and_no_other_deployment_does() {
        let config = rendered_as_teams_sbc();
        let profile = &config["media"]["profiles"][BROWSER_TO_TEAMS_PROFILE];
        assert_eq!(text(&profile["offer"]["transport_protocol"]), "RTP/SAVP");
        assert_eq!(
            text(&profile["answer"]["transport_protocol"]),
            "UDP/TLS/RTP/SAVPF"
        );
        assert!(rendered()["media"]["profiles"][BROWSER_TO_TEAMS_PROFILE].is_null());
    }
}
