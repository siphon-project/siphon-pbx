//! A call an S-CSCF handed over on ISC, and the legs the PBX sends back into the IMS for it.
//!
//! siphon-pbx is a routing B2BUA application server here (TS 24.229 §5.7.5): the S-CSCF hands it an
//! enterprise user's originating or terminating INVITE with a `P-Served-User`, the PBX runs the user's
//! organisation's flow, and every leg the flow places goes back through the S-CSCF carrying the Route the
//! S-CSCF gave it. That Route's original dialog identifier is what tells the S-CSCF which session the leg
//! continues, so the S-CSCF picks up its filter criteria where it left off.
//!
//! Everything here is pure: the resolver settles who the served user is, and these functions only say
//! what each leg looks like, so the shape of every IMS leg is decided in one place and tested without a
//! core.

use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::model::CallerId;

use crate::control::ImsLeg;
use crate::incoming::{IscRequest, SessionCase};

/// The From of a leg whose caller asked to be withheld (RFC 3323 §4.1.1.3).
const ANONYMOUS: &str = "sip:anonymous@anonymous.invalid";

/// The header that carries a session's charging identifier across every leg (RFC 7315 §4.6).
const CHARGING_VECTOR: &str = "P-Charging-Vector";

/// What a call an S-CSCF handed over carries for the rest of its life: whose session it is, and the way
/// back into the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImsSession {
    pub session_case: SessionCase,
    /// The extension the served user is, in the organisation the call runs for.
    pub served_extension: ExtensionId,
    /// The served user's public identity, canonical.
    pub served_impu: String,
    /// The way back into the IMS, [`IscRequest::return_route`]: the S-CSCF's Route entries, which every
    /// leg carries back.
    pub return_route: Vec<String>,
    /// Who the S-CSCF asserted the caller is: the other party on a terminating session, the served user
    /// on an originating one.
    pub asserted_identity: Option<String>,
    /// The session's charging vector as received.
    pub charging_vector: Option<String>,
    /// The organisation's IMS home domain, for an IMS URI the PBX writes itself. When it has none, the
    /// served user's own domain is used: the identity the core already knows the user by.
    pub ims_domain: Option<String>,
    /// Whether the caller asked for their identity to be withheld, [`IscRequest::caller_withheld`].
    pub caller_withheld: bool,
}

impl ImsSession {
    /// The session an ISC request opens for the served user's extension. `return_route` is the
    /// request's [`IscRequest::return_route`], which every leg carries back.
    pub fn new(
        request: &IscRequest,
        return_route: Vec<String>,
        served_extension: ExtensionId,
        served_impu: String,
        ims_domain: Option<String>,
    ) -> Self {
        Self {
            session_case: request.session_case,
            served_extension,
            served_impu,
            return_route,
            asserted_identity: request.asserted_identity.clone(),
            charging_vector: request.charging_vector.clone(),
            ims_domain,
            caller_withheld: request.caller_withheld,
        }
    }

    /// The domain an IMS URI the PBX builds is written in.
    pub fn domain(&self) -> &str {
        self.ims_domain
            .as_deref()
            .or_else(|| self.served_impu.split_once('@').map(|(_, host)| host))
            .unwrap_or_default()
    }

    /// The identity of the user this session is served for, as the core asserted it where it did.
    fn served_identity(&self) -> String {
        match self.session_case {
            SessionCase::Originating => self
                .asserted_identity
                .clone()
                .unwrap_or_else(|| self.served_impu.clone()),
            SessionCase::Terminating => self.served_impu.clone(),
        }
    }

    /// An identity as the From of a leg: a SIP URI as it is, a `tel:` number as that number in the IMS
    /// domain (siphon-sip takes a SIP URI alone there). Whatever it is, it is the party's own identity:
    /// left to siphon-sip, a From keeps the user part and takes this server's host, `pbx.<realm>`, which a
    /// handset then shows and names when it merges the call into a conference — and nobody answers there.
    fn presented_from(&self, identity: &str) -> String {
        let bare = identity
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>');
        match bare.split_once(':') {
            Some((scheme, number)) if scheme.eq_ignore_ascii_case("tel") => {
                phone_uri(number.split(';').next().unwrap_or(number), self.domain())
            }
            _ => bare.to_owned(),
        }
    }

    /// The charging vector every leg carries, so one session is charged once under one identifier.
    fn charging_headers(&self) -> Vec<(String, String)> {
        self.charging_vector
            .iter()
            .map(|vector| (CHARGING_VECTOR.to_owned(), vector.clone()))
            .collect()
    }

    /// The leg that rings an extension's IMS line: the line's public identity as the Request-URI, sent
    /// back through the S-CSCF. The caller it shows is the one the core asserted — the other party on a
    /// terminating session, the served user on an originating one — so the far phone sees the same
    /// identity it would have without the PBX in the path.
    pub fn ring_leg(&self, impu: &str) -> ImsLeg {
        let p_asserted_identity = match self.session_case {
            SessionCase::Terminating => self.asserted_identity.clone(),
            SessionCase::Originating => Some(self.served_identity()),
        };
        let mut headers = self.charging_headers();
        // A caller who asked to be withheld stays withheld to the phone this leg rings: anonymous in
        // From, the identity kept asserted for the trust domain (RFC 3323 §4.1.1.3, TS 24.607).
        let from = if self.caller_withheld {
            headers.push(privacy_header());
            Some(ANONYMOUS.to_owned())
        } else {
            p_asserted_identity
                .as_deref()
                .map(|identity| self.presented_from(identity))
        };
        ImsLeg {
            uri: impu.to_owned(),
            route: self.return_route.clone(),
            from,
            p_asserted_identity,
            headers,
        }
    }

    /// The leg that places an originating call out: `number` as a telephone-number URI in the IMS domain,
    /// sent back through the S-CSCF, which with the BGCF owns the breakout. Only an originating session
    /// places a call out; the caller is the served user.
    ///
    /// **The caller-ID policy is the organisation's, and asserting it is the point.** As a trusted
    /// application server the PBX may assert the identity the call carries (RFC 3325 §9.1), so a call out
    /// can present the company number rather than the user's own. A withheld caller keeps the user's own
    /// identity asserted, for the trust domain, and asks for it to be withheld beyond it (RFC 3323).
    pub fn outbound_leg(&self, number: &str, caller_id: &CallerId) -> ImsLeg {
        let domain = self.domain();
        let presented = match caller_id {
            CallerId::Fixed { number } => phone_uri(number, domain),
            // The number a trunk is known by is, inside the IMS, the user's own identity: there is no
            // trunk, and the core already knows the user by it.
            CallerId::Trunk
            | CallerId::Caller
            | CallerId::Withheld
            | CallerId::CalledNumber { .. } => self.served_identity(),
        };
        let mut headers = self.charging_headers();
        let from = if matches!(caller_id, CallerId::Withheld) || self.caller_withheld {
            headers.push(privacy_header());
            ANONYMOUS.to_owned()
        } else {
            self.presented_from(&presented)
        };
        ImsLeg {
            uri: phone_uri(number, domain),
            route: self.return_route.clone(),
            p_asserted_identity: Some(presented),
            from: Some(from),
            headers,
        }
    }
}

impl ImsSession {
    /// The leg that diverts the session to a number outside (TS 24.604, the PBX acting as the served
    /// user's communication-diversion application server): `number` as a telephone-number URI in the IMS
    /// domain, sent back through the S-CSCF, which with the BGCF owns the breakout.
    ///
    /// Who the far end is shown is the caller, not the diverting user. On a terminating session that is
    /// the party the core asserted, exactly as [`ImsSession::ring_leg`] shows them (the diversion headers
    /// the caller of this adds say whose call it was); on an originating one the caller is the served
    /// user and the leg is a call out by them, [`ImsSession::outbound_leg`].
    pub fn divert_leg(&self, number: &str, caller_id: &CallerId) -> ImsLeg {
        match self.session_case {
            SessionCase::Originating => self.outbound_leg(number, caller_id),
            SessionCase::Terminating => self.ring_leg(&phone_uri(number, self.domain())),
        }
    }
}

/// The request that the next hop withhold the identity beyond the trust domain (RFC 3323, RFC 3325 §9.3).
fn privacy_header() -> (String, String) {
    ("Privacy".to_owned(), "id".to_owned())
}

/// The leg that hands a session the PBX does not serve back to the S-CSCF unchanged: the Request-URI as
/// received, through the S-CSCF's own Route, still asserting who the core said the caller is and still
/// carrying its charging vector, which the B-leg's header policy would otherwise strip. `return_route` is
/// the request's [`IscRequest::return_route`].
pub fn continue_leg(request: &IscRequest, return_route: Vec<String>) -> ImsLeg {
    ImsLeg {
        uri: request.request_uri.clone(),
        route: return_route,
        p_asserted_identity: request.asserted_identity.clone(),
        from: None,
        headers: request
            .charging_vector
            .iter()
            .map(|vector| (CHARGING_VECTOR.to_owned(), vector.clone()))
            .collect(),
    }
}

/// A telephone number as a SIP URI in the IMS domain (RFC 3261 §19.1.6, `user=phone`): what the S-CSCF
/// and the BGCF route a number on. A number the dialling plan left in its local form stays as dialled;
/// the core's own number analysis is what reads it.
fn phone_uri(number: &str, domain: &str) -> String {
    format!("sip:{number}@{domain};user=phone")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE: &str = "<sip:orig@192.0.2.30:5060;lr;odi=77aa>";

    fn request(session_case: SessionCase) -> IscRequest {
        IscRequest {
            served_user: "sip:+15550101@ims.example.test".to_owned(),
            session_case,
            route: vec![ROUTE.to_owned()],
            asserted_identity: Some(match session_case {
                SessionCase::Originating => "sip:+15550101@ims.example.test".to_owned(),
                SessionCase::Terminating => "sip:+15550142@ims.example.test".to_owned(),
            }),
            charging_vector: Some("icid-value=abc123".to_owned()),
            request_uri: "sip:+15550199@ims.example.test;user=phone".to_owned(),
            caller_withheld: false,
        }
    }

    fn session(session_case: SessionCase, ims_domain: Option<&str>) -> ImsSession {
        ImsSession::new(
            &request(session_case),
            vec![ROUTE.to_owned()],
            ExtensionId::from("201"),
            "sip:+15550101@ims.example.test".to_owned(),
            ims_domain.map(str::to_owned),
        )
    }

    fn charging() -> (String, String) {
        (
            "P-Charging-Vector".to_owned(),
            "icid-value=abc123".to_owned(),
        )
    }

    #[test]
    fn a_terminating_ring_goes_back_through_the_s_cscf_showing_the_asserted_caller() {
        let leg =
            session(SessionCase::Terminating, None).ring_leg("sip:+15550101@ims.example.test");
        assert_eq!(
            leg,
            ImsLeg {
                uri: "sip:+15550101@ims.example.test".to_owned(),
                route: vec![ROUTE.to_owned()],
                p_asserted_identity: Some("sip:+15550142@ims.example.test".to_owned()),
                from: Some("sip:+15550142@ims.example.test".to_owned()),
                headers: vec![charging()],
            }
        );
    }

    /// The From of a leg back into the IMS is the party's own identity, never this server's host: a
    /// handset reads it as who it is talking to, and names it in a REFER when it merges its calls into a
    /// conference, which the focus then dials (TS 24.147 §5.3.1.5.3). `pbx.<realm>` reaches nobody.
    #[test]
    fn every_leg_back_into_the_ims_names_the_party_in_its_from_never_this_server() {
        let terminating = session(SessionCase::Terminating, None);
        let originating = session(SessionCase::Originating, Some("ims.example.test"));
        for leg in [
            terminating.ring_leg("sip:+15550101@ims.example.test"),
            originating.ring_leg("sip:+15550102@ims.example.test"),
            originating.outbound_leg("+15550199", &CallerId::Caller),
        ] {
            let from = leg.from.as_deref().expect("a From");
            assert!(from.starts_with("sip:+1555"), "{from}");
            assert!(from.contains("@ims.example.test"), "{from}");
        }
        // A caller the core asserted as a tel URI is written in the IMS domain, since From must be SIP.
        let mut request = request(SessionCase::Terminating);
        request.asserted_identity = Some("tel:+15550142".to_owned());
        let tel = ImsSession::new(
            &request,
            vec![ROUTE.to_owned()],
            ExtensionId::from("201"),
            "sip:+15550101@ims.example.test".to_owned(),
            Some("ims.example.test".to_owned()),
        );
        assert_eq!(
            tel.ring_leg("sip:+15550101@ims.example.test")
                .from
                .as_deref(),
            Some("sip:+15550142@ims.example.test;user=phone")
        );
        // A withheld caller is anonymous in From (RFC 3323 §4.1.1.3), the identity kept for the core.
        let withheld = originating.outbound_leg("+15550199", &CallerId::Withheld);
        assert_eq!(
            withheld.from.as_deref(),
            Some("sip:anonymous@anonymous.invalid")
        );
        assert!(withheld.p_asserted_identity.is_some());
    }

    #[test]
    fn a_terminating_divert_to_a_number_goes_back_through_the_s_cscf_showing_the_original_caller() {
        let leg = session(SessionCase::Terminating, Some("ims.example.test"))
            .divert_leg("+15550199", &CallerId::Caller);
        assert_eq!(
            leg,
            ImsLeg {
                uri: "sip:+15550199@ims.example.test;user=phone".to_owned(),
                route: vec![ROUTE.to_owned()],
                p_asserted_identity: Some("sip:+15550142@ims.example.test".to_owned()),
                from: Some("sip:+15550142@ims.example.test".to_owned()),
                headers: vec![charging()],
            }
        );
    }

    #[test]
    fn an_originating_divert_to_a_number_is_the_served_users_call_out() {
        let session = session(SessionCase::Originating, Some("ims.example.test"));
        assert_eq!(
            session.divert_leg("+15550199", &CallerId::Caller),
            session.outbound_leg("+15550199", &CallerId::Caller)
        );
    }

    #[test]
    fn a_divert_for_a_caller_who_withheld_stays_withheld() {
        let leg = withholding(SessionCase::Terminating).divert_leg("+15550199", &CallerId::Caller);
        assert_eq!(leg.from.as_deref(), Some("sip:anonymous@anonymous.invalid"));
        assert!(leg.headers.contains(&privacy_header()));
        // The control: a caller who did not withhold is named.
        let shown =
            session(SessionCase::Terminating, None).divert_leg("+15550199", &CallerId::Caller);
        assert!(!shown.headers.contains(&privacy_header()));
    }

    fn withholding(session_case: SessionCase) -> ImsSession {
        let mut request = request(session_case);
        request.caller_withheld = true;
        ImsSession::new(
            &request,
            vec![ROUTE.to_owned()],
            ExtensionId::from("201"),
            "sip:+15550101@ims.example.test".to_owned(),
            None,
        )
    }

    #[test]
    fn a_ring_for_a_caller_who_withheld_is_anonymous_with_privacy_and_keeps_the_identity_asserted()
    {
        for session_case in [SessionCase::Terminating, SessionCase::Originating] {
            let leg = withholding(session_case).ring_leg("sip:+15550102@ims.example.test");
            assert_eq!(
                leg.from.as_deref(),
                Some("sip:anonymous@anonymous.invalid"),
                "{session_case:?}"
            );
            assert!(leg.headers.contains(&privacy_header()), "{session_case:?}");
            assert!(leg.headers.contains(&charging()), "{session_case:?}");
            assert!(leg.p_asserted_identity.is_some(), "{session_case:?}");
            // The control: the same session of a caller who did not withhold names them.
            let shown = session(session_case, None).ring_leg("sip:+15550102@ims.example.test");
            assert_ne!(
                shown.from.as_deref(),
                Some("sip:anonymous@anonymous.invalid")
            );
            assert!(
                shown
                    .from
                    .as_deref()
                    .is_some_and(|from| from.contains("+1555"))
            );
            assert!(
                !shown.headers.contains(&privacy_header()),
                "{session_case:?}"
            );
        }
    }

    #[test]
    fn a_call_out_for_a_caller_who_withheld_is_anonymous_whatever_the_flow_presents() {
        for caller_id in [
            CallerId::Caller,
            CallerId::Trunk,
            CallerId::Fixed {
                number: "+15550100".to_owned(),
            },
        ] {
            let leg = withholding(SessionCase::Originating).outbound_leg("+15550199", &caller_id);
            assert_eq!(
                leg.from.as_deref(),
                Some("sip:anonymous@anonymous.invalid"),
                "{caller_id:?}"
            );
            assert!(leg.headers.contains(&privacy_header()), "{caller_id:?}");
            assert!(leg.p_asserted_identity.is_some(), "{caller_id:?}");
        }
    }

    #[test]
    fn a_short_dial_rings_the_colleagues_identity_as_the_served_user() {
        let leg =
            session(SessionCase::Originating, None).ring_leg("sip:+15550102@ims.example.test");
        assert_eq!(leg.uri, "sip:+15550102@ims.example.test");
        assert_eq!(leg.route, [ROUTE]);
        assert_eq!(
            leg.p_asserted_identity.as_deref(),
            Some("sip:+15550101@ims.example.test"),
            "the colleague sees who dialled them"
        );
    }

    #[test]
    fn an_originating_call_out_presents_the_company_number_when_the_flow_says_so() {
        let leg = session(SessionCase::Originating, Some("ims.example.test")).outbound_leg(
            "+15550199",
            &CallerId::Fixed {
                number: "+15550100".to_owned(),
            },
        );
        assert_eq!(
            leg,
            ImsLeg {
                uri: "sip:+15550199@ims.example.test;user=phone".to_owned(),
                route: vec![ROUTE.to_owned()],
                p_asserted_identity: Some("sip:+15550100@ims.example.test;user=phone".to_owned()),
                from: Some("sip:+15550100@ims.example.test;user=phone".to_owned()),
                headers: vec![charging()],
            }
        );
    }

    #[test]
    fn an_originating_call_out_presenting_the_caller_asserts_the_users_own_identity() {
        for caller_id in [CallerId::Caller, CallerId::Trunk] {
            let leg = session(SessionCase::Originating, None).outbound_leg("+15550199", &caller_id);
            assert_eq!(
                leg.p_asserted_identity.as_deref(),
                Some("sip:+15550101@ims.example.test"),
                "{caller_id:?}"
            );
            assert!(
                !leg.headers.iter().any(|(name, _)| name == "Privacy"),
                "{caller_id:?}"
            );
        }
    }

    #[test]
    fn a_withheld_call_out_keeps_the_identity_for_the_trust_domain_and_asks_for_privacy() {
        let leg =
            session(SessionCase::Originating, None).outbound_leg("+15550199", &CallerId::Withheld);
        assert_eq!(
            leg.p_asserted_identity.as_deref(),
            Some("sip:+15550101@ims.example.test")
        );
        assert!(
            leg.headers
                .contains(&("Privacy".to_owned(), "id".to_owned()))
        );
    }

    #[test]
    fn without_an_ims_domain_a_number_is_written_in_the_served_users_own_domain() {
        let leg = session(SessionCase::Originating, None).outbound_leg(
            "+15550199",
            &CallerId::Fixed {
                number: "+15550100".to_owned(),
            },
        );
        assert_eq!(leg.uri, "sip:+15550199@ims.example.test;user=phone");
        assert_eq!(
            leg.p_asserted_identity.as_deref(),
            Some("sip:+15550100@ims.example.test;user=phone")
        );
    }

    #[test]
    fn a_session_handed_back_keeps_its_request_uri_route_identity_and_charging() {
        let leg = continue_leg(&request(SessionCase::Terminating), vec![ROUTE.to_owned()]);
        assert_eq!(
            leg,
            ImsLeg {
                uri: "sip:+15550199@ims.example.test;user=phone".to_owned(),
                route: vec![ROUTE.to_owned()],
                p_asserted_identity: Some("sip:+15550142@ims.example.test".to_owned()),
                // Handed back on `route`, which takes no From: the request's own goes on.
                from: None,
                headers: vec![charging()],
            }
        );
    }
}
