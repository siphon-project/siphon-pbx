//! How a call this PBX places itself (a voice bot's warm-transfer consult, a call placed through the API)
//! reaches an extension's phones.
//!
//! **An `originate {aor}` is resolved against the registrar of the node siphon-sip runs on**, which is its own,
//! so an extension registered only on another node cannot be reached that way: the address resolves to nothing
//! and the leg is refused `not_found` for a phone that is on. It is reached as a ring reaches it, through that
//! node's siphon-sip with the signed hop ([`NodeLeg`]), and that node rings its own binding with the media it
//! needs (a phone's or a browser's).
//!
//! An extension registered on this node only from browsers is still placed with the desk-phone profile, which a
//! browser cannot answer. Offering it the browser's media needs the bridge that later joins the leg to keep the
//! browser's DTLS association, which siphon-sip's anchored bridge does not yet do (the re-anchored leg is offered
//! the engine's same certificate on a new engine call, the browser keeps its old keys, and the joined call is
//! silent), so it waits on that rather than ringing a browser into a call that cannot carry audio.
//!
//! One decision, read from the one registrar answer a ring and a transfer read, so the ways in cannot disagree
//! about where an extension is.

use siphon_pbx_core::TenantId;
use siphon_pbx_core::siphon_sip::{ANCHOR_PROFILE, PHONE_ANCHOR_PROFILE, voice_bot_profile_name};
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

/// [`reach_extension`] over the targets the registrar answered.
fn reach_of(targets: &[RingTarget], extension: &str, domain: &str) -> ExtensionReach {
    let here = targets.iter().find_map(|target| match target {
        RingTarget::Aor(aor) | RingTarget::Browser(aor) => Some(aor.clone()),
        _ => None,
    });
    if let Some(aor) = here {
        return ExtensionReach::Here { aor };
    }
    let node = targets.iter().find_map(|target| match target {
        RingTarget::Node(leg) => Some(leg.clone()),
        _ => None,
    });
    match node {
        Some(leg) => ExtensionReach::Node(leg),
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
    /// Whether the engine makes the INVITE's offer: a hop's far node anchors an offer it was sent as it does for
    /// a ring.
    pub early_offer: bool,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Phone,
    Node,
}

impl Approach {
    /// How to place a leg to an extension found at `reach`.
    pub fn of(reach: ExtensionReach) -> Self {
        match reach {
            ExtensionReach::Here { aor } => Self {
                target: Target::Aor(aor.clone()),
                aor,
                next_hop: None,
                headers: Vec::new(),
                contact_host: None,
                early_offer: false,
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

    /// The media profile of a bot's consult leg: a desk phone's, or the plain one a node's engine is faced with
    /// (a known peer that signals the address its media leaves).
    pub fn consult_profile(&self, media: BotMedia) -> &'static str {
        match self.kind {
            Kind::Phone => voice_bot_profile_name(media, true),
            Kind::Node => voice_bot_profile_name(media, false),
        }
    }

    /// The media profile of a call placed to the extension with no bot on it.
    pub fn anchor_profile(&self) -> &'static str {
        match self.kind {
            Kind::Phone => PHONE_ANCHOR_PROFILE,
            Kind::Node => ANCHOR_PROFILE,
        }
    }

    /// What the extension's leg is to the number dialled onto it afterwards, which picks that dial's media.
    pub fn origin(&self) -> CallerOrigin {
        match self.kind {
            Kind::Phone => CallerOrigin::RegisteredPhone,
            Kind::Node => CallerOrigin::ClusterNode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::siphon_sip::{PHONE_VOICE_BOT_PROFILE, VOICE_BOT_PROFILE};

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
        assert!(!approach.early_offer, "a desk phone offers in its 2xx");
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

    /// A browser registered here is reached here, never through another node; it is still offered the desk
    /// phone's media, which waits on the anchored bridge keeping a browser's DTLS association (see the module).
    #[test]
    fn an_extension_registered_here_only_from_a_browser_is_reached_here_without_a_hop() {
        let reach = reach_of(
            &[RingTarget::Browser("sip:203@office.test".to_owned())],
            "203",
            "office.test",
        );
        let approach = Approach::of(reach);
        assert_eq!(
            approach.target,
            Target::Aor("sip:203@office.test".to_owned())
        );
        assert!(approach.next_hop.is_none() && approach.headers.is_empty());
        assert!(!approach.early_offer);
        assert_eq!(approach.anchor_profile(), PHONE_ANCHOR_PROFILE);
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
