//! What a phone asked for when it pressed transfer, and what this release does about it.
//!
//! A desk phone transfers a call by sending an in-dialog `REFER` (RFC 3515). siphon-sip holds it
//! un-answered, raises it on the control plane, and waits for `accept_refer` or `reject_refer`; a
//! controller that answers neither has the REFER declined `603` for it when the decision deadline
//! expires (`control.limits.handoff_deadline_ms`, which `siphon_pbx_core::siphon_sip` renders as three
//! seconds). Until this module existed siphon-pbx answered neither, so **every transfer from every
//! phone sat silent for three seconds and then failed**, with nothing in our log to say a phone had
//! asked for anything at all.
//!
//! **This release answers the REFER and does not carry out any transfer.** That was forced until
//! siphon-sip 1.13.0, which lifts every upstream reason listed in [`Unserved`]: a REFER on a B-leg now
//! reaches a controller, `accept_refer` and `replace_peer` take an `{aor}` target and the identity
//! arguments a dial takes, and `accept_refer {mode: "controller"}` lets the application move the
//! parties itself and report the outcome with `complete_refer`. **So the refusal that remains is ours,
//! not upstream's** — the accept is unbuilt, and a refusal is the honest answer until it is. What is
//! here is still the decision and the refusal, which is what turns a three-second silence into an
//! immediate answer and a log line naming the cause. A verb this crate cannot carry through is not
//! added to [`crate::control::CallControl`] at all.
//!
//! The seam is shaped for the accept it will become. [`verdict`] is where the policy lives and it
//! already resolves what was asked for in full, because the authorisation half is **ours** and was
//! never blocked by anything: the rail can reach a registered phone as of 1.13.0, so the [`Unserved`]
//! arm becomes an `accept_refer` and nothing above it moves. The outside-number case takes
//! `mode: "controller"` rather than letting siphon dial, so the organisation's own outbound flow still
//! decides the trunk, the presented number and whether the call is allowed at all.
//!
//! # Who is allowed to ask
//!
//! A transfer target may be a number outside the organisation, and that is an outbound call somebody
//! else pays for. So a transfer is authorised exactly as an outbound call already is — by the
//! connection the signalling arrived on, settled by the registrar — and never by anything the asking
//! party wrote. See [`Referrer`].
//!
//! Nothing here touches the database. The whole decision reads state the call's actor is already
//! holding plus the directory snapshot it loaded when the call started, which is what makes it fit
//! inside a three-second deadline with room to spare, and what keeps a REFER from being a way to make
//! this process do a query.

use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::ids::ExtensionId;

use crate::control::CallerOrigin;

/// What siphon-sip says a phone asked for, read off a `TransferRequested` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requested {
    /// The `Refer-To` URI: who the other party is to be transferred to.
    pub refer_to: String,
    /// Whether the `Refer-To` carried a `Replaces` triple (RFC 3891), which is what makes the request
    /// an *attended* transfer rather than a blind one. The triple itself is not kept: no arm here can
    /// act on it, and carrying identifiers we cannot use would read as though something did.
    pub attended: bool,
    /// The From-tag of the referring dialog, when siphon-sip knew it.
    ///
    /// **Carried for the log and never for the decision.** There is nothing here to check it against:
    /// the control plane surfaces a REFER only on the leg its channel is bound to, so the one that
    /// reaches us is always the caller's own, and the caller is who [`Referrer`] already describes. A
    /// tag compared against nothing is not a check, so it is not made to look like one.
    pub from_tag: Option<String>,
}

/// Who asked, as the call already knows them — never as the REFER claims.
///
/// Both fields come from one lookup the call has already done: the registrar was asked which live
/// binding the INVITE's source belongs to, which is the only thing in a SIP call that says who is
/// calling. A `From` header and a Request-URI host are the sender's to write, so neither appears here;
/// the same rule is what keeps a stranger from ringing an extension by addressing it at an
/// organisation's SIP domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrer<'a> {
    /// Whether the INVITE came from the source address of a live registration — one of the system's
    /// own phones, rather than a carrier or a stranger.
    pub origin: CallerOrigin,
    /// The extension of **this call's own organisation** whose phone placed the call.
    ///
    /// `None` is two different things and both refuse: a call from anywhere else, and a registered
    /// phone belonging to a *different* organisation. The second is why [`CallerOrigin`] alone is not
    /// the gate — that phone is a registered phone to the media relay and a stranger to this
    /// organisation's extensions, and letting it transfer would be a transfer across tenants.
    pub extension: Option<&'a ExtensionId>,
}

/// Where the other party would be sent, once the `Refer-To` has been resolved against the
/// organisation the referring phone belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// An extension of the referrer's own organisation. Nobody pays for this one.
    ToExtension(ExtensionId),
    /// Anything else: a number outside the organisation, which is a call out and so a call somebody
    /// pays for. The number is kept as it was asked for, unnormalised, because it is only logged.
    Outside(String),
}

/// Why a `Refer-To` names nobody that could be transferred to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// The URI has no user part (`sip:example.test`), or a scheme that carries no subscriber. A
    /// malformed `Refer-To` never reaches here — siphon-sip answers that `400` itself.
    NamesNobody,
}

/// Why the asking party may not ask for a transfer at all.
///
/// Distinct from [`Unserved`] on purpose, and answered with a different SIP status, because the two
/// are different facts about a call: one says the request was refused, the other says it was accepted
/// as a request and cannot be carried out. A single code for both would make the entitlement gate
/// untestable — every transfer is refused in this release, so a test that only watched for a refusal
/// would pass just as well with the gate deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotEntitled {
    /// The call did not come from any live registration: a carrier, or a stranger. A carrier that
    /// REFERs us is asking this PBX to place a call, and a call out on the say-so of whoever is at the
    /// other end of a trunk is exactly what the outbound gate exists to refuse.
    NotARegisteredPhone,
    /// A registered phone, but of another organisation. It may well be entitled to transfer a call of
    /// its own; it is not entitled to transfer one of this organisation's.
    PhoneOfAnotherOrganisation,
}

/// What a transfer this release understands is waiting on.
///
/// Every variant is a refusal today, and **none of them is an upstream gap any more**: siphon-sip
/// 1.13.0 closed all three, and each doc below records what closed it. They are kept apart because the
/// log line an operator reads should name which shape of transfer they asked for rather than saying
/// only that a transfer failed, and because the three become three different accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unserved {
    /// The REFER carried a `Replaces`: an attended transfer, where the phone has already spoken to the
    /// target and is handing the call over.
    ///
    /// Refused because the accept is unbuilt, not because it cannot be done. Until siphon-sip 1.13.0 it
    /// could not: the REFER path rewrote the triple for the far end and sent an `INVITE` to the
    /// `Refer-To` URI, which on a back-to-back user agent is siphon-sip's own contact, so the attempt
    /// was a self-dial whose rewritten triple matched nothing, and the internal re-pair was reachable
    /// only from a Python handler this deployment does not have.
    ///
    /// **1.13.0 hands the decision to us instead.** An INVITE whose `Replaces` names a dialog this node
    /// hosts arrives on `StasisStart` carrying `replaces` — the call, the channel controlling it, its
    /// leg and the channel it is bridged with — and `TransferRequested` carries the same as
    /// `replaces.local`. The controller moves the parties with `replace_peer` and reports with
    /// `complete_refer`. It needs `b2bua.accept_replaces` rendered true, which is not rendered today:
    /// without the accept built, enabling it would stop the `603` and let the INVITE arrive as an
    /// ordinary unrelated call, which is worse than the refusal.
    AttendedTransfer,
    /// An extension of the referrer's own organisation — the ordinary thing a phone asks for, and the
    /// one this would otherwise serve today.
    ///
    /// Until siphon-sip 1.13.0 the rail's transfer target was a URI with no address-of-record form, so
    /// siphon-sip routed it by Request-URI instead of resolving it against the registrar — and a phone
    /// registered over a stream transport is reachable only on the connection it holds open, which an
    /// address cannot name, while every phone in this deployment registers over TLS.
    ///
    /// **1.13.0 takes an `{aor}` target** on `accept_refer` and `replace_peer`, dialled over the flow
    /// the phone registered on and through its binding's Path, and rings **every** registered contact,
    /// keeping the first to answer and cancelling the rest. So this is the shape that is closest to
    /// working: what is missing is ours.
    ExtensionNeedsAnAddressOfRecord,
    /// A number outside the organisation: a call out, which this PBX pays for.
    ///
    /// Two things blocked it and the identity was the smaller one. The INVITE a terminated REFER
    /// triggers is built from the referring phone's own INVITE as a template, so it presented that
    /// phone's extension in `From` where the carrier expects the trunk's account or a number of ours —
    /// the same fault that made calls out fail until the trunk identity was settled per branch — and
    /// the verb took no identity arguments where a dial takes three, so there was nowhere to correct
    /// it. **siphon-sip 1.13.0 gives `accept_refer` and `replace_peer` `from`, `from_display`,
    /// `p_asserted_identity`, `privacy` and `headers`**, which closes that half.
    ///
    /// The architectural half stands and is **ours**: a terminated transfer dials the target itself,
    /// going round the organisation's outbound flow — the one place that decides which trunk a call
    /// leaves by, what number it shows and what a call out is allowed to be. A transfer must not be a
    /// second dial plan. 1.13.0's answer to exactly this is `accept_refer {mode: "controller"}`:
    /// siphon answers the REFER `202`, dials nothing, and waits for us to place the call through our
    /// own outbound flow and report the result with `complete_refer`.
    OutsideNumber,
}

/// What this release does about a transfer a phone asked for.
///
/// Three outcomes rather than two, and each answered with its own SIP status, so each is
/// distinguishable from the others on the wire by whoever is proving that the gate above it works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The `Refer-To` names nobody to transfer to.
    Unusable(Unusable),
    /// The asking party may not transfer this call.
    NotEntitled(NotEntitled),
    /// The asking party is entitled and what they asked for is understood — and this release cannot
    /// carry it out. `asked` is kept so the log says what was wanted rather than only that something
    /// was.
    Unserved { asked: Asked, gap: Unserved },
}

/// The final response a verdict is answered with, and the reason phrase that goes beside it.
///
/// The phrase is deliberately coarse — one per status, not one per cause. It travels to whoever asked,
/// and which of our policies refused them is not theirs to read; the precise cause goes to our own log
/// instead. It is also what distinguishes our answer from the deadline's: siphon-sip's own default is
/// `603 Decline`, so a `603` carrying this phrase is proof on the wire that siphon-pbx decided rather
/// than that three seconds elapsed.
impl Verdict {
    /// The SIP status this verdict is answered with.
    pub fn code(&self) -> u16 {
        match self {
            // RFC 3261 §21.4.1: the request could not be understood. The REFER parsed — siphon-sip
            // would have answered 400 itself otherwise — but it asks for a transfer to nobody.
            Self::Unusable(_) => 400,
            // RFC 3261 §21.4.4: understood, and refused. The one status here that is about the asking
            // party rather than about the request.
            Self::NotEntitled(_) => 403,
            // RFC 3261 §21.6.2: nobody anywhere will accept this. Not 501: siphon-sip implements REFER
            // and answers it, and a phone told "not implemented" by the thing that just sent it a 202
            // on other calls is being misinformed. Not a 4xx either — a retry cannot help.
            Self::Unserved { .. } => 603,
        }
    }

    /// The reason phrase sent with [`Self::code`].
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Unusable(_) => "Transfer Target Missing",
            Self::NotEntitled(_) => "Transfer Forbidden",
            // Not the bare "Decline" siphon-sip sends when the decision deadline expires, so the wire
            // says which of the two answered. A scenario that cannot tell them apart would pass just
            // as well against a release that answers nothing at all.
            Self::Unserved { .. } => "Transfer Not Available",
        }
    }

    /// Why, for the log. Static, and carrying no part of what the asking party sent.
    pub fn why(&self) -> &'static str {
        match self {
            Self::Unusable(Unusable::NamesNobody) => {
                "the Refer-To names nobody to transfer the call to"
            }
            Self::NotEntitled(NotEntitled::NotARegisteredPhone) => {
                "the call did not come from one of the system's registered phones, and a transfer is \
                 authorised the way a call out is: by the connection the signalling arrived on"
            }
            Self::NotEntitled(NotEntitled::PhoneOfAnotherOrganisation) => {
                "the call came from a registered phone of another organisation, which may not transfer \
                 this organisation's calls"
            }
            Self::Unserved {
                gap: Unserved::AttendedTransfer,
                ..
            } => {
                "an attended transfer carries a Replaces, and siphon-sip never resolves one against a \
                 dialog it hosts itself: it rewrites the triple for the far end and dials the Refer-To, \
                 which on a back-to-back user agent is siphon-sip itself"
            }
            Self::Unserved {
                gap: Unserved::ExtensionNeedsAnAddressOfRecord,
                ..
            } => {
                "the control plane's transfer target is a URI with no address-of-record form, so it \
                 cannot reach a phone registered over a stream transport, which is every phone here"
            }
            Self::Unserved {
                gap: Unserved::OutsideNumber,
                ..
            } => {
                "a transfer out would present the referring extension to the carrier instead of the \
                 trunk's own identity, and would place the call without the organisation's outbound \
                 flow deciding anything about it"
            }
        }
    }
}

/// What to do about a transfer a phone asked for.
///
/// Pure, synchronous and total: every input reaches exactly one verdict, because a REFER that reached
/// a decision and got no answer is answered `603 Decline` by siphon-sip three seconds later with
/// nothing said about why — the failure this is here to stop.
///
/// Order matters and is not arbitrary. Entitlement is settled **before** the target is looked at, so a
/// party that may not transfer learns nothing about which extensions exist from the status it gets
/// back. `Unusable` comes first only because a `Refer-To` naming nobody is not a question about
/// anybody's entitlement.
pub fn verdict(
    requested: &Requested,
    referrer: &Referrer<'_>,
    directory: &dyn Directory,
) -> Verdict {
    let Some(target) = crate::incoming::uri_user(&requested.refer_to).flatten() else {
        return Verdict::Unusable(Unusable::NamesNobody);
    };

    // Who is asking, decided first and from the registrar alone. Which extension it is does not change
    // the verdict — the organisation whose extensions the target is looked up in is already this call's
    // — so the entitled arm only has to establish that there is one. The number itself reaches the log
    // from the caller's own record, beside the call it belongs to.
    match (referrer.origin, referrer.extension) {
        (CallerOrigin::RegisteredPhone, Some(_)) => {}
        // A registered phone whose extension is not one of this organisation's: in this organisation
        // it is a stranger holding a credential somewhere else.
        (CallerOrigin::RegisteredPhone, None) => {
            return Verdict::NotEntitled(NotEntitled::PhoneOfAnotherOrganisation);
        }
        (CallerOrigin::Elsewhere, _) => {
            return Verdict::NotEntitled(NotEntitled::NotARegisteredPhone);
        }
    }

    // What was asked for, which is resolved for every request even where it cannot change the answer:
    // it is what the log line says, and "a transfer was refused" without it is the entry that sends
    // somebody to a capture to find out what the phone wanted.
    let asked = match directory.has_extension(&ExtensionId::from(target.clone())) {
        true => Asked::ToExtension(ExtensionId::from(target)),
        false => Asked::Outside(target),
    };
    // An attended transfer is refused on what it carries rather than on where it points: the `Replaces`
    // is the whole of what cannot be served, so the target above is reported and not acted on.
    if requested.attended {
        return Verdict::Unserved {
            asked,
            gap: Unserved::AttendedTransfer,
        };
    }
    let gap = match &asked {
        Asked::ToExtension(_) => Unserved::ExtensionNeedsAnAddressOfRecord,
        Asked::Outside(_) => Unserved::OutsideNumber,
    };
    Verdict::Unserved { asked, gap }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::directory::StaticDirectory;

    /// An organisation with 202 and 203 on it, and nothing else.
    fn directory() -> StaticDirectory {
        StaticDirectory::new()
            .with_extension("202", true)
            .with_extension("203", true)
    }

    fn blind(refer_to: &str) -> Requested {
        Requested {
            refer_to: refer_to.to_owned(),
            attended: false,
            from_tag: Some("a-leg-tag".to_owned()),
        }
    }

    fn attended(refer_to: &str) -> Requested {
        Requested {
            attended: true,
            ..blind(refer_to)
        }
    }

    /// 201, a phone of this organisation: the one party entitled to transfer.
    fn our_phone(extension: &ExtensionId) -> Referrer<'_> {
        Referrer {
            origin: CallerOrigin::RegisteredPhone,
            extension: Some(extension),
        }
    }

    #[test]
    fn a_phone_of_the_organisation_transferring_to_an_extension_is_entitled_and_unserved() {
        let own = ExtensionId::from("201");
        assert_eq!(
            verdict(
                &blind("sip:203@office.test"),
                &our_phone(&own),
                &directory()
            ),
            Verdict::Unserved {
                asked: Asked::ToExtension(ExtensionId::from("203")),
                gap: Unserved::ExtensionNeedsAnAddressOfRecord,
            }
        );
    }

    #[test]
    fn a_number_that_is_not_an_extension_of_the_organisation_is_a_call_out() {
        let own = ExtensionId::from("201");
        assert_eq!(
            verdict(
                &blind("sip:+15550199@office.test"),
                &our_phone(&own),
                &directory()
            ),
            Verdict::Unserved {
                asked: Asked::Outside("+15550199".to_owned()),
                gap: Unserved::OutsideNumber,
            }
        );
    }

    /// The positive control the entitlement gate needs, and the whole reason the two refusals carry
    /// different statuses.
    ///
    /// Every transfer is refused in this release, so "a party that may not transfer is refused" is true
    /// of every input and proves nothing on its own. This asserts the pair: the identical Refer-To from
    /// a phone of the organisation reaches `Unserved` (403 never, 603 always) and from a carrier
    /// reaches `NotEntitled` (403). Delete the entitlement arm and both collapse onto one verdict, and
    /// both halves of this fail together.
    #[test]
    fn a_transfer_is_refused_for_a_carrier_where_the_same_one_is_entitled_for_our_own_phone() {
        let own = ExtensionId::from("201");
        let request = blind("sip:203@office.test");

        let entitled = verdict(&request, &our_phone(&own), &directory());
        let carrier = verdict(
            &request,
            &Referrer {
                origin: CallerOrigin::Elsewhere,
                extension: None,
            },
            &directory(),
        );

        assert_eq!(
            entitled,
            Verdict::Unserved {
                asked: Asked::ToExtension(ExtensionId::from("203")),
                gap: Unserved::ExtensionNeedsAnAddressOfRecord,
            },
            "a phone of the organisation must get past the entitlement gate"
        );
        assert_eq!(
            carrier,
            Verdict::NotEntitled(NotEntitled::NotARegisteredPhone),
            "a carrier must be stopped by it"
        );
        assert_ne!(
            entitled.code(),
            carrier.code(),
            "the two must be distinguishable on the wire, or no scenario can tell a refused transfer \
             from an unserved one"
        );
        assert_eq!(carrier.code(), 403);
        assert_eq!(entitled.code(), 603);
    }

    /// The same pair for the cross-tenant case, which `CallerOrigin` alone cannot see.
    ///
    /// A phone of another organisation is `RegisteredPhone` exactly as ours is — that is what the media
    /// relay needs to know — and differs only in having no extension *here*. So this is the arm that
    /// would survive a gate written as `origin == RegisteredPhone`, and it is asserted beside the
    /// entitled case for the same reason as above.
    #[test]
    fn a_registered_phone_of_another_organisation_may_not_transfer_this_organisations_call() {
        let own = ExtensionId::from("201");
        let request = blind("sip:203@office.test");

        let stranger = verdict(
            &request,
            &Referrer {
                origin: CallerOrigin::RegisteredPhone,
                extension: None,
            },
            &directory(),
        );
        assert_eq!(
            stranger,
            Verdict::NotEntitled(NotEntitled::PhoneOfAnotherOrganisation)
        );
        assert_eq!(stranger.code(), 403);
        assert_ne!(
            stranger.code(),
            verdict(&request, &our_phone(&own), &directory()).code(),
            "a phone of this organisation must not be refused the way one of another's is"
        );
    }

    #[test]
    fn an_attended_transfer_is_refused_on_its_replaces_whatever_it_names() {
        let own = ExtensionId::from("201");
        // Both an internal extension and an outside number: the Replaces is the whole of what cannot
        // be served, so the target must not change the gap that is named.
        for refer_to in ["sip:203@office.test", "sip:+15550199@office.test"] {
            let Verdict::Unserved { gap, .. } =
                verdict(&attended(refer_to), &our_phone(&own), &directory())
            else {
                panic!("{refer_to} should be entitled and unserved");
            };
            assert_eq!(gap, Unserved::AttendedTransfer, "{refer_to}");
        }
    }

    /// An attended transfer from a party that may not transfer is refused for *that* reason, not for
    /// carrying a Replaces: entitlement is settled first, so the status it gets back says nothing about
    /// which extensions exist.
    #[test]
    fn entitlement_is_settled_before_anything_about_the_target_is_read() {
        let carrier = Referrer {
            origin: CallerOrigin::Elsewhere,
            extension: None,
        };
        // An extension that exists, one that does not, and an attended transfer: one answer for all
        // three, so nothing about the directory leaks into what an unentitled party is told.
        let codes: Vec<u16> = [
            blind("sip:203@office.test"),
            blind("sip:999@office.test"),
            attended("sip:203@office.test"),
        ]
        .iter()
        .map(|request| verdict(request, &carrier, &directory()).code())
        .collect();
        assert_eq!(codes, vec![403, 403, 403]);
    }

    #[test]
    fn a_refer_to_that_names_nobody_is_unusable_rather_than_a_transfer_to_nowhere() {
        let own = ExtensionId::from("201");
        for refer_to in ["sip:office.test", "sip:office.test:5060"] {
            assert_eq!(
                verdict(&blind(refer_to), &our_phone(&own), &directory()),
                Verdict::Unusable(Unusable::NamesNobody),
                "{refer_to}"
            );
            assert_eq!(
                verdict(&blind(refer_to), &our_phone(&own), &directory()).code(),
                400,
                "{refer_to}"
            );
        }
    }

    /// A `tel:` Refer-To and a percent-encoded one both name a subscriber, and neither is an extension
    /// of ours, so both are a call out. Shares the URI reader the dialled number of every inbound call
    /// is taken with, rather than parsing a second way.
    #[test]
    fn a_tel_uri_and_an_encoded_one_name_the_number_they_carry() {
        let own = ExtensionId::from("201");
        for (refer_to, expected) in [
            ("tel:+15550199", "+15550199"),
            ("sip:%2B15550199@office.test", "+15550199"),
            ("sips:+15550199@office.test", "+15550199"),
        ] {
            assert_eq!(
                verdict(&blind(refer_to), &our_phone(&own), &directory()),
                Verdict::Unserved {
                    asked: Asked::Outside(expected.to_owned()),
                    gap: Unserved::OutsideNumber,
                },
                "{refer_to}"
            );
        }
    }

    /// An extension of ours reached by a Refer-To addressed anywhere at all is still that extension.
    ///
    /// The host is the asking party's to write, so it decides nothing — the same rule that stops a
    /// stranger ringing an extension by addressing it at an organisation's SIP domain. What settles
    /// which organisation the target is looked up in is the referrer's own registration, which is the
    /// directory this runs against.
    #[test]
    fn the_host_in_a_refer_to_decides_nothing_about_which_organisation_is_searched() {
        let own = ExtensionId::from("201");
        for refer_to in [
            "sip:203@office.test",
            "sip:203@192.0.2.1",
            "sip:203@somewhere.invalid",
        ] {
            assert_eq!(
                verdict(&blind(refer_to), &our_phone(&own), &directory()),
                Verdict::Unserved {
                    asked: Asked::ToExtension(ExtensionId::from("203")),
                    gap: Unserved::ExtensionNeedsAnAddressOfRecord,
                },
                "{refer_to}"
            );
        }
    }

    /// Every verdict answers with a final response, and each kind with its own: a REFER left without
    /// one is the three-second silence this module exists to end.
    #[test]
    fn every_verdict_carries_a_final_response_a_reason_and_a_cause() {
        let own = ExtensionId::from("201");
        let verdicts = [
            verdict(&blind("sip:office.test"), &our_phone(&own), &directory()),
            verdict(
                &blind("sip:203@office.test"),
                &Referrer {
                    origin: CallerOrigin::Elsewhere,
                    extension: None,
                },
                &directory(),
            ),
            verdict(
                &blind("sip:203@office.test"),
                &our_phone(&own),
                &directory(),
            ),
            verdict(
                &blind("sip:+15550199@office.test"),
                &our_phone(&own),
                &directory(),
            ),
            verdict(
                &attended("sip:203@office.test"),
                &our_phone(&own),
                &directory(),
            ),
        ];
        for verdict in &verdicts {
            assert!(
                (300..700).contains(&verdict.code()),
                "{verdict:?} must be answered with a final non-2xx"
            );
            assert!(!verdict.reason().is_empty(), "{verdict:?}");
            assert!(!verdict.why().is_empty(), "{verdict:?}");
        }
        // The reason phrase is coarse on purpose: one per status, so it says nothing about which
        // policy refused. The cause is what differs, and it goes to our log.
        assert_eq!(verdicts[2].reason(), verdicts[3].reason());
        assert_ne!(verdicts[2].why(), verdicts[3].why());
        // And none of them is siphon-sip's own deadline default, which is what makes an answer
        // provable on the wire.
        for verdict in &verdicts {
            assert_ne!(verdict.reason(), "Decline", "{verdict:?}");
        }
    }
}
