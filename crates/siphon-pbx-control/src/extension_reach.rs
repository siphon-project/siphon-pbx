//! How a call this PBX places itself (a voice bot's warm-transfer consult, a call placed through the API)
//! reaches an extension's phones.
//!
//! **An `originate {aor}` is resolved against the registrar of the node siphon-sip runs on**, which is its own,
//! so an extension registered only on another node cannot be reached that way: the address resolves to nothing
//! and the leg is refused `not_found` for a phone that is on. It is reached as a ring reaches it, through that
//! node's siphon-sip with the signed hop ([`NodeLeg`]), and that node rings its own binding with the media it
//! needs (a phone's or a browser's).
//!
//! **An extension registered only from browsers is placed with a browser's media** ([`ExtensionReach::BrowserOnly`]).
//! A desk-phone offer is one a browser cannot answer, so the leg is offered what a browser takes instead:
//! DTLS-SRTP over ICE and Opus. A leg this PBX originates is shaped by the **`answer` half** of its profile
//! (siphon-sip makes the offer the INVITE carries from it, `originate_engine_offer::make_engine_offer`), so the
//! profile is one whose `answer` half faces a browser, [`BROWSER_ANCHOR_PROFILE`] and its voice-bot twins. The
//! `to_browser` family faces its browser on the `offer` half, which is the dialled party of a ring, and is
//! not what an originated leg reads. Joined to the caller afterwards, the leg is not re-anchored: siphon-sip
//! 1.32.0 joins a browser's leg into the other leg's engine call in place (siphon-rtp `join_leg`), where
//! 1.27.0 to 1.31.0 refused such a bridge (`webrtc_peer_reanchor_unsupported`) and this PBX did not place the
//! leg at all. A desk phone of the same extension on another node is still reached through that node.
//!
//! One decision, read from the one registrar answer a ring and a transfer read, so the ways in cannot disagree
//! about where an extension is.

use siphon_pbx_core::TenantId;
use siphon_pbx_core::siphon_sip::{
    ANCHOR_PROFILE, BROWSER_ANCHOR_PROFILE, PHONE_ANCHOR_PROFILE, browser_voice_bot_profile_name,
    voice_bot_profile_name,
};
use siphon_pbx_core::voice_bot_media::BotMedia;

use crate::control::{CallerOrigin, NodeLeg, RingTarget};
use crate::originate::Target;
use crate::resolve::FlowResolver;

/// Where an extension's phones are, as far as placing a call to them goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionReach {
    /// Registered on this node (or not registered anywhere, in which case the address built from the
    /// organisation's domain, which a call reports unreachable): rung at `aor`.
    Here { aor: String },
    /// Registered only on another node: rung through that node.
    Node(NodeLeg),
    /// Registered on this node from browsers only, and on no other node: rung at `aor` with a browser's media
    /// (see the module).
    BrowserOnly { aor: String },
}

/// Where `extension`'s phones are reached from this node. A phone registered here is reached here, as a ring
/// reaches it first, whether or not it is registered elsewhere as well.
pub async fn reach_extension(
    resolver: &dyn FlowResolver,
    tenant: &TenantId,
    extension: &str,
    domain: &str,
    now: jiff::Timestamp,
) -> Result<ExtensionReach, siphon_pbx_core::Error> {
    let targets = resolver.registered_targets(tenant, extension, now).await?;
    Ok(reach_of(&targets, extension, domain))
}

/// [`reach_extension`] over the targets the registrar answered: a phone here first, then a phone on another node,
/// then a browser here, and an extension registered nowhere at its domain's address.
fn reach_of(targets: &[RingTarget], extension: &str, domain: &str) -> ExtensionReach {
    let phone_here = targets.iter().find_map(|target| match target {
        RingTarget::Aor(aor) => Some(aor.clone()),
        _ => None,
    });
    if let Some(aor) = phone_here {
        return ExtensionReach::Here { aor };
    }
    let node = targets.iter().find_map(|target| match target {
        RingTarget::Node(leg) => Some(leg.clone()),
        _ => None,
    });
    if let Some(leg) = node {
        return ExtensionReach::Node(leg);
    }
    let browser_here = targets.iter().find_map(|target| match target {
        RingTarget::Browser(aor) => Some(aor.clone()),
        _ => None,
    });
    match browser_here {
        Some(aor) => ExtensionReach::BrowserOnly { aor },
        None => ExtensionReach::Here {
            aor: format!("sip:{extension}@{domain}"),
        },
    }
}

/// What a leg to an extension's phones is placed with, from where they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approach {
    /// The address-of-record the phones are rung at, or the Request-URI of the hop.
    pub target: Target,
    /// The address-of-record the leg is recorded under.
    pub aor: String,
    /// Where the INVITE goes, for a leg through another node.
    pub next_hop: Option<String>,
    /// The signed hop header, for a leg through another node.
    pub headers: Vec<(String, String)>,
    /// This node's cluster address as its Contact host, for a leg through another node.
    pub contact_host: Option<String>,
    /// Whether the engine makes the INVITE's offer. Always, for a leg to a registered extension, here or through
    /// another node: an app phone over WebSocket answers an INVITE without SDP `415`, a desk phone offered in
    /// its 2xx is set up twice (see the early-offer note in `docs/architecture.md`), and a hop's far node anchors
    /// an offer it was sent as it does for a ring. One rule, so a transfer does not depend on which node the
    /// phone registered with.
    pub early_offer: bool,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Phone,
    Node,
    Browser,
}

impl Approach {
    /// How to place a leg to an extension found at `reach`.
    pub fn of(reach: ExtensionReach) -> Self {
        match reach {
            ExtensionReach::BrowserOnly { aor } => Self {
                target: Target::Aor(aor.clone()),
                aor,
                next_hop: None,
                headers: Vec::new(),
                contact_host: None,
                early_offer: true,
                kind: Kind::Browser,
            },
            ExtensionReach::Here { aor } => Self {
                target: Target::Aor(aor.clone()),
                aor,
                next_hop: None,
                headers: Vec::new(),
                contact_host: None,
                early_offer: true,
                kind: Kind::Phone,
            },
            ExtensionReach::Node(leg) => Self {
                target: Target::Uri(leg.uri.clone()),
                aor: leg.aor.clone(),
                next_hop: Some(leg.next_hop.clone()),
                headers: vec![(
                    siphon_pbx_core::cluster_hop::HEADER.to_owned(),
                    leg.hop.clone(),
                )],
                contact_host: Some(leg.contact_host.clone()),
                early_offer: true,
                kind: Kind::Node,
            },
        }
    }

    /// The media profile of a bot's consult leg: a desk phone's, the plain one a node's engine is faced with
    /// (a known peer that signals the address its media leaves), or the one that faces a browser on the half
    /// that shapes an originated leg.
    pub fn consult_profile(&self, media: BotMedia) -> &'static str {
        match self.kind {
            Kind::Phone => voice_bot_profile_name(media, true),
            Kind::Node => voice_bot_profile_name(media, false),
            Kind::Browser => browser_voice_bot_profile_name(media),
        }
    }

    /// The media profile of a call placed to the extension with no bot on it.
    pub fn anchor_profile(&self) -> &'static str {
        match self.kind {
            Kind::Phone => PHONE_ANCHOR_PROFILE,
            Kind::Node => ANCHOR_PROFILE,
            Kind::Browser => BROWSER_ANCHOR_PROFILE,
        }
    }

    /// What the extension's leg is to the number dialled onto it afterwards, which picks that dial's media.
    pub fn origin(&self) -> CallerOrigin {
        match self.kind {
            Kind::Phone => CallerOrigin::RegisteredPhone,
            Kind::Node => CallerOrigin::ClusterNode,
            Kind::Browser => CallerOrigin::RegisteredBrowser,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::siphon_sip::{
        BROWSER_VOICE_BOT_BOT_TURNS_PROFILE, BROWSER_VOICE_BOT_PROFILE,
        BROWSER_VOICE_BOT_RAW_PROFILE, PHONE_VOICE_BOT_PROFILE, VOICE_BOT_PROFILE,
    };

    fn node_leg() -> NodeLeg {
        NodeLeg::new(
            "sip:202@office.test:5061",
            "node-b",
            "198.51.100.2".parse().expect("address"),
            "198.51.100.1".parse().expect("address"),
            "v1;signed".to_owned(),
        )
    }

    #[test]
    fn an_extension_registered_only_on_another_node_is_reached_through_it() {
        let reach = reach_of(&[RingTarget::Node(node_leg())], "202", "office.test");
        assert_eq!(reach, ExtensionReach::Node(node_leg()));
        let approach = Approach::of(reach);
        assert_eq!(approach.target, Target::Uri(node_leg().uri));
        assert_eq!(approach.aor, "sip:202@office.test:5061");
        assert_eq!(
            approach.next_hop.as_deref(),
            Some("sip:198.51.100.2:5060;transport=tcp")
        );
        assert_eq!(
            approach.headers,
            vec![("X-Siphon-Cluster".to_owned(), "v1;signed".to_owned())]
        );
        assert_eq!(approach.contact_host.as_deref(), Some("198.51.100.1"));
        assert!(approach.early_offer);
        assert_eq!(approach.origin(), CallerOrigin::ClusterNode);
        assert_eq!(
            approach.consult_profile(BotMedia::EngineTurns),
            VOICE_BOT_PROFILE
        );
        assert_eq!(approach.anchor_profile(), ANCHOR_PROFILE);
    }

    #[test]
    fn an_extension_registered_here_is_reached_here_with_the_desk_phone_media_and_no_hop() {
        let reach = reach_of(
            &[RingTarget::Aor("sip:202@office.test:5061".to_owned())],
            "202",
            "office.test",
        );
        let approach = Approach::of(reach);
        assert_eq!(
            approach.target,
            Target::Aor("sip:202@office.test:5061".to_owned())
        );
        assert!(approach.next_hop.is_none());
        assert!(approach.headers.is_empty());
        assert!(approach.contact_host.is_none());
        assert!(
            approach.early_offer,
            "a phone here is offered early, as one through a node is"
        );
        assert_eq!(approach.origin(), CallerOrigin::RegisteredPhone);
        assert_eq!(
            approach.consult_profile(BotMedia::EngineTurns),
            PHONE_VOICE_BOT_PROFILE
        );
        assert_eq!(approach.anchor_profile(), PHONE_ANCHOR_PROFILE);
    }

    #[test]
    fn an_extension_registered_here_and_elsewhere_is_reached_here() {
        let reach = reach_of(
            &[
                RingTarget::Aor("sip:202@office.test:5061".to_owned()),
                RingTarget::Node(node_leg()),
            ],
            "202",
            "office.test",
        );
        assert!(matches!(reach, ExtensionReach::Here { .. }), "{reach:?}");
        // And in the other order, which the registrar does not promise.
        let reach = reach_of(
            &[
                RingTarget::Node(node_leg()),
                RingTarget::Aor("sip:202@office.test:5061".to_owned()),
            ],
            "202",
            "office.test",
        );
        assert!(matches!(reach, ExtensionReach::Here { .. }), "{reach:?}");
    }

    /// A browser cannot answer the desk-phone offer a placed leg carries, so one registered only from a browser is
    /// placed with the browser's own media, in the profile whose `answer` half (the half that shapes an originated
    /// leg) faces a browser. The same extension reached as a phone keeps the desk phone's profiles, which is what
    /// makes this a choice and not a rename.
    #[test]
    fn an_extension_registered_here_only_from_a_browser_is_placed_with_the_browsers_media() {
        let reach = reach_of(
            &[RingTarget::Browser("sip:203@office.test".to_owned())],
            "203",
            "office.test",
        );
        assert_eq!(
            reach,
            ExtensionReach::BrowserOnly {
                aor: "sip:203@office.test".to_owned(),
            }
        );
        let approach = Approach::of(reach);
        assert_eq!(
            approach.target,
            Target::Aor("sip:203@office.test".to_owned())
        );
        assert_eq!(approach.aor, "sip:203@office.test");
        assert!(approach.next_hop.is_none());
        assert!(approach.headers.is_empty());
        assert!(approach.contact_host.is_none());
        assert!(
            approach.early_offer,
            "a browser is offered early as every registered extension is"
        );
        assert_eq!(approach.origin(), CallerOrigin::RegisteredBrowser);
        assert_eq!(approach.anchor_profile(), BROWSER_ANCHOR_PROFILE);
        for (media, expected) in [
            (BotMedia::EngineTurns, BROWSER_VOICE_BOT_PROFILE),
            (BotMedia::BotTurns, BROWSER_VOICE_BOT_BOT_TURNS_PROFILE),
            (BotMedia::Raw, BROWSER_VOICE_BOT_RAW_PROFILE),
        ] {
            assert_eq!(approach.consult_profile(media), expected);
        }
    }

    /// The positive control beside the one above: a phone is not given the browser's media, so the choice follows
    /// where the extension is registered.
    #[test]
    fn a_phone_is_not_given_the_browsers_media_and_a_browser_is_not_given_the_phones() {
        let phone = Approach::of(reach_of(
            &[RingTarget::Aor("sip:202@office.test:5061".to_owned())],
            "202",
            "office.test",
        ));
        let browser = Approach::of(reach_of(
            &[RingTarget::Browser("sip:203@office.test".to_owned())],
            "203",
            "office.test",
        ));
        assert_ne!(phone.anchor_profile(), browser.anchor_profile());
        assert_ne!(phone.origin(), browser.origin());
        for media in [BotMedia::EngineTurns, BotMedia::BotTurns, BotMedia::Raw] {
            assert_ne!(phone.consult_profile(media), browser.consult_profile(media));
        }
    }

    /// The same extension with a desk phone on another node is
    /// reached through that node, because the phone there can answer.
    #[test]
    fn an_extension_with_a_browser_here_and_a_phone_on_another_node_is_reached_through_that_node() {
        for targets in [
            vec![
                RingTarget::Browser("sip:203@office.test".to_owned()),
                RingTarget::Node(node_leg()),
            ],
            vec![
                RingTarget::Node(node_leg()),
                RingTarget::Browser("sip:203@office.test".to_owned()),
            ],
        ] {
            let reach = reach_of(&targets, "203", "office.test");
            assert_eq!(reach, ExtensionReach::Node(node_leg()));
            let approach = Approach::of(reach);
            assert_eq!(approach.origin(), CallerOrigin::ClusterNode);
        }
    }

    #[test]
    fn an_extension_registered_nowhere_is_rung_at_the_address_built_from_the_domain() {
        let reach = reach_of(&[], "209", "office.test");
        assert_eq!(
            reach,
            ExtensionReach::Here {
                aor: "sip:209@office.test".to_owned(),
            }
        );
    }
}
