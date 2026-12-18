//! How a dial to a WhatsApp user is put on the control plane.
//!
//! A leg built for WhatsApp ([`crate::control::OutboundLeg::whatsapp`]) differs from a carrier leg in four
//! things, all of which end up on its `dial` target and nowhere else:
//!
//!   * it goes through the static `whatsapp` gateway group (named on the target by `extend_target`, which siphon-sip refuses a `next_hop` beside);
//!   * it is **barred per leg** as well as by the group (`session_modification: "barred"`): Meta fails a call
//!     that is re-INVITEd or UPDATEd, and a leg that depends on a group's setting alone is one rendering
//!     mistake from doing it;
//!   * it carries the business number's **digest credentials**, which are the only way siphon-sip can answer
//!     Meta's 407 for this number and not another that shares the host;
//!   * it is offered under a profile of its own, chosen by the caller's media.
//!
//! The password is read here once, into the JSON the control connection sends. Nothing in this module logs
//! it, and the leg's `Debug` redacts it.

use siphon_pbx_core::siphon_sip::{BROWSER_TO_WHATSAPP_PROFILE, PHONE_TO_WHATSAPP_PROFILE};

use siphon_pbx_core::siphon_sip::WHATSAPP_GATEWAY_GROUP;

use crate::control::{CallerOrigin, OutboundLeg, VerbError};
use crate::resolve::WhatsAppRoute;

/// The leg a call to `number` goes out on, from `business_number`, over `route`.
///
/// The Request-URI is the user's number at Meta's host. From and `P-Asserted-Identity` are the business number
/// at the same host: Meta authenticates that identity with the digest account, so presenting any other would
/// be challenged however correct the password is. The leg goes through the static `whatsapp` gateway group
/// (which is barred, and addresses Meta over TLS), so it names no `next_hop`, and no header is added.
pub(crate) fn whatsapp_leg(
    route: WhatsAppRoute,
    business_number: &str,
    number: &str,
) -> OutboundLeg {
    let identity = format!("sip:{business_number}@{}", route.proxy_host);
    OutboundLeg {
        uri: format!("sip:{number}@{}", route.proxy_host),
        next_hop: format!("sip:{}", route.proxy_host),
        from: Some(identity.clone()),
        p_asserted_identity: Some(identity),
        headers: Vec::new(),
        // Meta's half is SDES-SRTP, which the WhatsApp profile says; the field is a carrier's and unread.
        carrier_media: siphon_pbx_core::trunks::CarrierMedia::Srtp,
        relay: None,
        // The business number's account, answered to Meta's challenge like a trunk's is to a carrier's.
        credentials: Some(route.credentials),
        whatsapp: true,
    }
}

/// What a call out to WhatsApp is offered under, by the caller's own media: Meta's half is SDES-SRTP with Opus
/// either way, and the caller's half is the phone's or the browser's. `None` for a caller that may not place
/// the call at all, which [`refuse`] has already turned away.
pub(crate) fn profile(caller: CallerOrigin) -> Option<&'static str> {
    match caller {
        CallerOrigin::RegisteredPhone => Some(PHONE_TO_WHATSAPP_PROFILE),
        CallerOrigin::RegisteredBrowser => Some(BROWSER_TO_WHATSAPP_PROFILE),
        CallerOrigin::WebCall
        | CallerOrigin::WhatsApp
        | CallerOrigin::Elsewhere
        | CallerOrigin::ClusterNode => None,
    }
}

/// Whether any leg of the dial goes to WhatsApp.
pub(crate) fn is_a_dial_to_whatsapp(legs: &[OutboundLeg]) -> bool {
    legs.iter().any(|leg| leg.whatsapp)
}

/// The adapter's own check that a dial to WhatsApp is one a caller may place, made again where the verb is
/// built because the actor's check is not the only way a leg reaches a dial: a leg for WhatsApp is refused for
/// a caller that is not one of the organisation's own clients, and a dial that mixes WhatsApp with carrier
/// legs is refused because it would have to be offered two profiles at once.
pub(crate) fn refuse(caller: CallerOrigin, legs: &[OutboundLeg]) -> Result<(), VerbError> {
    if !is_a_dial_to_whatsapp(legs) {
        return Ok(());
    }
    if !caller.may_place_a_whatsapp_call() {
        tracing::error!(
            legs = legs.len(),
            origin = ?caller,
            "{}; refusing the dial",
            crate::control::WHATSAPP_ONLY_FROM_OWN_CLIENTS
        );
        return Err(VerbError::Refused {
            code: "whatsapp_not_for_this_caller".to_owned(),
            message: crate::control::WHATSAPP_ONLY_FROM_OWN_CLIENTS.to_owned(),
        });
    }
    if legs.iter().any(|leg| !leg.whatsapp) {
        tracing::error!(
            legs = legs.len(),
            "a dial names both a WhatsApp user and a carrier, which one profile cannot offer; refusing it"
        );
        return Err(VerbError::Refused {
            code: "whatsapp_beside_a_carrier".to_owned(),
            message: "a call is placed to WhatsApp or through a carrier, not both".to_owned(),
        });
    }
    Ok(())
}

/// Put what a WhatsApp leg adds on its `dial` target: the group it goes through (in place of a next hop), the
/// barring and the profile. Its credentials are the leg's own, put on every target alike by the caller.
pub(crate) fn extend_target(
    target: &mut serde_json::Value,
    leg: &OutboundLeg,
    caller: CallerOrigin,
) {
    if !leg.whatsapp {
        return;
    }
    if let Some(object) = target.as_object_mut() {
        object.remove("next_hop");
    }
    target["gateway_group"] = serde_json::json!(WHATSAPP_GATEWAY_GROUP);
    target["session_modification"] = serde_json::json!("barred");
    if let Some(profile) = profile(caller) {
        target["profile"] = serde_json::json!(profile);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::trunks::DigestAccount;

    const SECRET: &str = "meta-sip-secret-1";

    fn route() -> WhatsAppRoute {
        WhatsAppRoute {
            proxy_host: "wa.meta.vc".to_owned(),
            credentials: DigestAccount {
                username: "+15550123".to_owned(),
                password: SECRET.to_owned(),
                realm: None,
            },
        }
    }

    fn carrier_leg() -> OutboundLeg {
        OutboundLeg {
            uri: "sip:+15550100@carrier.test".to_owned(),
            next_hop: "sip:carrier.test".to_owned(),
            from: None,
            p_asserted_identity: None,
            headers: Vec::new(),
            carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
            relay: None,
            credentials: None,
            whatsapp: false,
        }
    }

    #[test]
    fn the_leg_addresses_the_user_at_metas_host_and_presents_the_business_number() {
        let leg = whatsapp_leg(route(), "+15550123", "+15550100");
        assert_eq!(leg.uri, "sip:+15550100@wa.meta.vc");
        assert_eq!(leg.from.as_deref(), Some("sip:+15550123@wa.meta.vc"));
        assert_eq!(leg.p_asserted_identity, leg.from);
        assert!(leg.whatsapp);
        assert_eq!(
            leg.credentials
                .as_ref()
                .map(|account| account.username.as_str()),
            Some("+15550123")
        );
        assert!(leg.headers.is_empty());
    }

    #[test]
    fn the_target_is_grouped_barred_and_profiled_and_a_carrier_target_is_left_alone() {
        let leg = whatsapp_leg(route(), "+15550123", "+15550100");
        let mut target = serde_json::json!({"uri": leg.uri, "next_hop": "sip:x"});
        extend_target(&mut target, &leg, CallerOrigin::RegisteredPhone);
        assert_eq!(target["session_modification"], "barred");
        assert_eq!(target["gateway_group"], "whatsapp");
        assert!(
            target.get("next_hop").is_none(),
            "no next hop beside a group"
        );
        assert_eq!(target["profile"], PHONE_TO_WHATSAPP_PROFILE);
        let mut browser = serde_json::json!({});
        extend_target(&mut browser, &leg, CallerOrigin::RegisteredBrowser);
        assert_eq!(browser["profile"], BROWSER_TO_WHATSAPP_PROFILE);
        // The control: a carrier leg gains none of it.
        let mut carrier = serde_json::json!({"uri": "sip:x@carrier.test"});
        extend_target(&mut carrier, &carrier_leg(), CallerOrigin::RegisteredPhone);
        assert_eq!(carrier, serde_json::json!({"uri": "sip:x@carrier.test"}));
    }

    #[test]
    fn only_our_own_registered_clients_are_offered_a_whatsapp_profile() {
        assert!(profile(CallerOrigin::RegisteredPhone).is_some());
        assert!(profile(CallerOrigin::RegisteredBrowser).is_some());
        for origin in [
            CallerOrigin::WebCall,
            CallerOrigin::WhatsApp,
            CallerOrigin::Elsewhere,
        ] {
            assert_eq!(profile(origin), None, "{origin:?}");
        }
    }

    #[test]
    fn a_dial_to_whatsapp_is_refused_for_a_stranger_and_for_a_mix_and_allowed_for_a_phone() {
        let whatsapp = whatsapp_leg(route(), "+15550123", "+15550100");
        // The positive control: the same dial, from a phone.
        assert!(
            refuse(
                CallerOrigin::RegisteredPhone,
                std::slice::from_ref(&whatsapp)
            )
            .is_ok()
        );
        for origin in [
            CallerOrigin::Elsewhere,
            CallerOrigin::WhatsApp,
            CallerOrigin::WebCall,
        ] {
            let error = refuse(origin, std::slice::from_ref(&whatsapp));
            assert!(
                matches!(&error, Err(VerbError::Refused { code, .. }) if code == "whatsapp_not_for_this_caller"),
                "{origin:?}: {error:?}"
            );
        }
        let mixed = refuse(
            CallerOrigin::RegisteredPhone,
            &[whatsapp.clone(), carrier_leg()],
        );
        assert!(
            matches!(&mixed, Err(VerbError::Refused { code, .. }) if code == "whatsapp_beside_a_carrier")
        );
        // A carrier-only dial is none of this module's business, whoever places it.
        assert!(refuse(CallerOrigin::Elsewhere, &[carrier_leg()]).is_ok());
    }

    #[test]
    fn a_leg_holding_the_password_never_prints_it() {
        let leg = whatsapp_leg(route(), "+15550123", "+15550100");
        assert!(!format!("{leg:?}").contains(SECRET));
    }
}
