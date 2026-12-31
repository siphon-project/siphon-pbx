//! What a phone asked for when it pressed transfer, and what is done about it.
//!
//! A desk phone transfers a call by sending an in-dialog `REFER` (RFC 3515). siphon-sip holds it
//! un-answered, raises it on the control plane, and waits for `accept_refer` or `reject_refer`; a
//! controller that answers neither has the REFER declined `603` for it when the decision deadline
//! expires (`control.limits.handoff_deadline_ms`, which `siphon_pbx_core::siphon_sip` renders as three
//! seconds). Until this module existed siphon-pbx answered neither, so **every transfer from every
//! phone sat silent for three seconds and then failed**, with nothing in our log to say a phone had
//! asked for anything at all.
//!
//! **This release carries out a blind transfer.** To an extension of the referrer's own organisation,
//! and to a number outside it. The one shape whose *capability* is still missing is the attended
//! transfer, for a reason recorded on [`Unserved::AttendedTransfer`] that is upstream's and was found
//! by reading siphon-sip 1.13.1 rather than inferred; beside it, a party who may not ask is refused
//! ([`NotEntitled`]) and a transfer that was allowed and could not be placed is answered as such
//! ([`Refusal::NotPlaced`]) — three different facts, three different statuses.
//!
//! [`verdict`] is the whole decision, and it is pure: it reads state the call's actor is already
//! holding plus the directory snapshot it loaded when the call started, so a REFER is not a way to make
//! this process do a query and the decision cannot run out of deadline.
//!
//! # Who is allowed to ask
//!
//! A transfer target may be a number outside the organisation, and that is an outbound call somebody
//! else pays for. So a transfer is authorised exactly as an outbound call already is — never by
//! anything the asking party wrote — and [`Referrer`] has one arm per party that can ask, because the
//! two have different authority behind them:
//!
//!   * the call's own **caller** is authorised by the registrar, which said which live binding the
//!     INVITE's source belongs to. That is the only thing in a SIP call that says who is calling.
//!   * a party the call **dialled** is authorised by what we dialled it at. A ring resolves an
//!     extension of this organisation to the address-of-record the registrar keyed its phone under and
//!     dials that, so a leg standing at one of those is an extension of this organisation by
//!     construction — there is no claim of the asking party's to believe.
//!
//! A `From` header and a Request-URI host are the sender's to write, so neither decides anything here;
//! the same rule is what keeps a stranger from ringing an extension by addressing it at an
//! organisation's SIP domain.
//!
//! # Why the referring leg has to be read at all
//!
//! Until siphon-sip 1.13.0 a REFER reached a controller only on the leg its channel was bound to —
//! the caller's — because the interception was keyed on the REFER's own Call-ID and a dial's B-leg
//! travels on a Call-ID siphon-sip generated. 1.13.0 resolves it through the call instead
//! (`src/dispatcher/b2bua/refer.rs`, `controlling_channel`), so the commonest office transfer of all
//! finally arrives: a phone handing on a call it **answered**. It arrives on the caller's channel with
//! `referrer_leg: "b"`, which is why [`Requested::leg`] exists and why it is not cosmetic — reading a
//! dialled leg's REFER as the caller's would authorise it against the wrong party.

use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::ids::ExtensionId;

use crate::control::CallerOrigin;

/// Which party of the call sent the REFER.
///
/// siphon-sip settles this by dialog identity rather than by which socket the request came from
/// (`call.request_direction`), and says so in `TransferRequested`'s `referrer_leg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferrerLeg {
    /// The party the call came from: the caller, whose channel siphon-pbx holds.
    Caller,
    /// A party the call dialled — a phone a ring reached, or a carrier a call out reached.
    Dialled,
}

/// What siphon-sip says a phone asked for, read off a `TransferRequested` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requested {
    /// The `Refer-To` URI: who the other party is to be transferred to.
    pub refer_to: String,
    /// Whether the `Refer-To` carried a `Replaces` triple (RFC 3891), which is what makes the request
    /// an *attended* transfer rather than a blind one. The triple itself is not kept: no arm here can
    /// act on it, and carrying identifiers we cannot use would read as though something did.
    pub attended: bool,
    /// The From-tag of the referring dialog, when siphon-sip knew it. Carried for the log.
    pub from_tag: Option<String>,
    /// Which party asked. See [`ReferrerLeg`].
    pub leg: ReferrerLeg,
    /// The Call-ID of the dialog the REFER arrived on.
    ///
    /// For [`ReferrerLeg::Dialled`] this is the leg's own Call-ID — the `leg_sip_call_id` its
    /// `DialBranch` named — and it is the only thing that says *which* of the call's legs asked. A
    /// ring group rings several phones and one of them answers; without this there would be no way to
    /// tell the one that pressed transfer from the ones that did not, and so no way to authorise it.
    /// `None` only from a siphon-sip that predates the field.
    pub dialog: Option<String>,
}

/// Who asked, as the call already knows them — never as the REFER claims.
///
/// One arm per party that can ask, because what makes each of them entitled is a different fact. See
/// the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Referrer<'a> {
    /// The call's own caller asked.
    Caller {
        /// Whether the INVITE came from the source address of a live registration — one of the
        /// system's own phones, rather than a carrier or a stranger.
        origin: CallerOrigin,
        /// The extension of **this call's own organisation** whose phone placed the call.
        ///
        /// `None` is two different things and both refuse: a call from anywhere else, and a registered
        /// phone belonging to a *different* organisation. The second is why [`CallerOrigin`] alone is
        /// not the gate — that phone is a registered phone to the media relay and a stranger to this
        /// organisation's extensions, and letting it transfer would be a transfer across tenants.
        extension: Option<&'a ExtensionId>,
    },
    /// A party this call dialled asked.
    Dialled {
        /// The extension of this organisation the leg was dialled at, when it was dialled at one.
        ///
        /// `None` is a leg that is not one of the organisation's phones: a carrier a call out reached,
        /// which asking us to transfer is asking us to place a call on the say-so of whoever is at the
        /// other end of a trunk. It is also a leg this call no longer holds — a ring group's loser,
        /// whose record was dropped past the leg cap — and both refuse, because neither is a party
        /// this call can say is one of its own extensions.
        extension: Option<&'a ExtensionId>,
    },
    /// A party on a Microsoft Teams leg asked: the caller of a call that came in from Teams, or a Teams
    /// user this call rang. Refused as not served yet ([`Unserved::ThroughTeams`]), whatever was asked.
    ThroughTeams,
}

/// Where the other party would be sent, once the `Refer-To` has been resolved against the
/// organisation the referring phone belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// An extension of the referrer's own organisation. Nobody pays for this one.
    ToExtension(ExtensionId),
    /// Anything else: a number outside the organisation, which is a call out and so a call somebody
    /// pays for.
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
/// as a request and cannot be carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotEntitled {
    /// The call did not come from any live registration: a carrier, or a stranger. A carrier that
    /// REFERs us is asking this PBX to place a call, and a call out on the say-so of whoever is at the
    /// other end of a trunk is exactly what the outbound gate exists to refuse.
    NotARegisteredPhone,
    /// A registered phone, but of another organisation. It may well be entitled to transfer a call of
    /// its own; it is not entitled to transfer one of this organisation's.
    PhoneOfAnotherOrganisation,
    /// A leg this call dialled that is not one of the organisation's extensions — a carrier a call out
    /// reached — or one the call no longer holds a record of.
    ///
    /// Its own variant rather than [`Self::NotARegisteredPhone`] because the two are refused on
    /// different evidence: that one reads the registrar, this one reads what this call itself dialled.
    /// Folding them together would make the dialled-leg gate untestable against the caller's.
    NotAnExtensionThisCallRang,
}

/// What a transfer this release understands is still waiting on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unserved {
    /// The REFER carried a `Replaces`: an attended transfer, where the phone has already spoken to the
    /// target and is handing the call over.
    ///
    /// **Upstream, and for a different reason than before 1.13.0.** The releases up to 1.12.0 blocked
    /// it by rewriting the triple for the far end and dialling the `Refer-To`, which on a back-to-back
    /// user agent is siphon-sip's own contact — a self-dial whose rewritten triple matched nothing.
    /// 1.13.0 hands the decision to a controller instead: `TransferRequested` carries `replaces.local`
    /// naming the dialog the triple points at, and `accept_refer {mode: "controller"}` lets the
    /// application move the parties itself and report with `complete_refer`.
    ///
    /// **What it cannot do is reach the party that has to stay.** An attended transfer joins the
    /// survivor of *this* call to the survivor of the *consultation* call, and the only verb that
    /// joins two existing dialogs is `bridge {with: <channel>}`, which addresses a channel.
    /// `replaces.local.bridged_with` is the one field that could name that channel, and it is built
    /// from `call.bridge` (`src/dispatcher/b2bua/refer.rs`, `hosted_dialog`, read at `v1.13.1`) — a
    /// control-plane bridge between two *calls*. A consultation call is an ordinary two-leg call, not
    /// a bridge of two calls, so the field is `null` for exactly the shape an attended transfer always
    /// has. `replace_peer` is no answer either: it *dials* a fresh target rather than adopting a live
    /// dialog, so using it would ring the consultation party a second time while they are already on
    /// the line.
    ///
    /// Refused rather than approximated, and `b2bua.accept_replaces` is deliberately still not
    /// rendered: enabling it stops siphon-sip's own `603` and lets the transferee's INVITE arrive as an
    /// ordinary unrelated call, which is worse than this refusal. Written up for upstream in
    /// `docs/upstream/`.
    AttendedTransfer,
    /// The REFER came from a Microsoft Teams leg. A transfer through Teams is not carried out by this
    /// release: the leg it would place has to present the organisation's derived trunk to Microsoft, which a
    /// transfer's new leg cannot name on siphon-sip 1.15.0 (`contact_host` on `accept_refer` is refused),
    /// and Teams' own media profile has to follow it. Refused at once, so the Teams user gets an answer
    /// rather than the three-second deadline's `603`.
    ThroughTeams,
}

/// Carry the transfer out: who the other party is handed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Carry {
    /// Ring this extension of the referrer's own organisation and hand the other party to whoever
    /// answers. Nobody pays for it, so there is nothing further to decide.
    ToExtension(ExtensionId),
    /// Hand the other party to a number outside the organisation.
    ///
    /// **Routed by the organisation's own outbound flow and by nothing else.** The number is kept
    /// exactly as it was asked for, because that flow is what turns it into a trunk, a request URI and
    /// a presented identity — the same flow a phone dialling the number itself would take. A transfer
    /// must not be a second dial plan: see [`crate::transfer_route`].
    Outside(String),
}

/// What is done about a transfer a phone asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Carry it out.
    Carry(Carry),
    /// Answer the REFER with a final non-2xx, and say why in our own log.
    Refuse(Refusal),
}

/// Why a transfer is refused.
///
/// Three kinds rather than one, and each answered with its own SIP status, so each is distinguishable
/// from the others on the wire by whoever is proving that the gate above it works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The `Refer-To` names nobody to transfer to.
    Unusable(Unusable),
    /// The asking party may not transfer this call.
    NotEntitled(NotEntitled),
    /// The asking party is entitled and what they asked for is understood — and it cannot be carried
    /// out. `asked` is kept so the log says what was wanted rather than only that something was.
    Unserved { asked: Asked, gap: Unserved },
    /// Entitled, understood, carried as far as placing it — and the placement did not happen.
    ///
    /// Never produced by [`verdict`], which is pure: this is what the attempt itself answers with, so
    /// a phone that is switched off, a trunk that has gone, and an outbound flow that refuses the
    /// number all reach the referrer as an answer of their own rather than as a capability gap or as
    /// three seconds of silence. **Its own status, and a retryable one**, because that is what it is:
    /// the extension exists and the organisation does place calls, and in a minute the phone may be on
    /// again. Telling a phone `603` here would say "nobody anywhere will ever accept this".
    NotPlaced { asked: Asked },
    /// The REFER came from the phone of a voice bot's warm transfer consult. See [`OnTheConsult`].
    OnTheConsult(OnTheConsult),
}

/// Why a REFER from the phone of a voice bot's warm transfer consult is not carried out.
///
/// The consult is a call of its own, placed by this PBX on a channel of its own and bridged to the caller's
/// once the destination accepts. A REFER from its phone therefore arrives on the consult's call, and
/// siphon-sip's siphon-terminated transfer re-pairs the legs of that one call, which leaves the caller, who
/// is on the other call of the bridge, where they are (`docs/cookbook/call-transfer.md`, "a call a controller
/// bridged", read at `v1.32.0`). Answered at once with a status of its own rather than left to the decision
/// deadline's bare `603`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnTheConsult {
    /// The caller is not joined yet: the consult's bot is still talking to the person, and there is no call
    /// to transfer. Pressing transfer in the middle of the bot's question is not an answer to it.
    BotStillTalking,
    /// The caller is joined, and the phone is entitled to ask for what it asked: it is what a bridged pair
    /// cannot carry out. `asked` is kept so the log says what was wanted.
    Joined { asked: Asked },
}

/// The final response a refusal is answered with, and the reason phrase that goes beside it.
///
/// The phrase is deliberately coarse — one per status, not one per cause. It travels to whoever asked,
/// and which of our policies refused them is not theirs to read; the precise cause goes to our own log
/// instead. It is also what distinguishes our answer from the deadline's: siphon-sip's own default is
/// `603 Decline`, so a `603` carrying this phrase is proof on the wire that siphon-pbx decided rather
/// than that three seconds elapsed.
impl Refusal {
    /// The SIP status this refusal is answered with.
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
            // RFC 3261 §21.4.19: the target is not available *now*. The one refusal here a retry can
            // get past, so it is the one that is not a 6xx.
            Self::NotPlaced { .. } => 480,
            // Nobody will carry this out on this call, however often it is asked: not a retryable status.
            Self::OnTheConsult(_) => 603,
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
            Self::NotPlaced { .. } => "Transfer Target Unavailable",
            Self::OnTheConsult(OnTheConsult::BotStillTalking) => "Consult In Progress",
            Self::OnTheConsult(OnTheConsult::Joined { .. }) => "Joined Call Cannot Transfer",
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
            Self::NotEntitled(NotEntitled::NotAnExtensionThisCallRang) => {
                "the party that asked is a leg this call dialled that is not one of the \
                 organisation's extensions, so nothing about it says it may place a call we pay for"
            }
            Self::Unserved {
                gap: Unserved::AttendedTransfer,
                ..
            } => {
                "an attended transfer has to join the party that stays on this call to the party that \
                 stays on the consultation call, and the only verb that joins two live dialogs \
                 addresses a channel that an ordinary two-leg consultation call does not have"
            }
            Self::Unserved {
                gap: Unserved::ThroughTeams,
                ..
            } => {
                "the transfer was asked for on a Microsoft Teams leg, and a transfer through Teams is not \
                 carried out by this release"
            }
            Self::OnTheConsult(OnTheConsult::BotStillTalking) => {
                "the phone asked to transfer while the voice bot that placed the consult was still \
                 talking to the person, so the caller is not joined and there is no call to transfer"
            }
            Self::OnTheConsult(OnTheConsult::Joined { .. }) => {
                "the phone asked to transfer a call it was joined to by a warm transfer: the caller is \
                 on the other call of a bridge, and siphon-sip's terminated transfer moves only the \
                 legs of the call the REFER arrived on, so it cannot hand the caller over"
            }
            Self::NotPlaced {
                asked: Asked::ToExtension(_),
            } => {
                "the transfer was allowed and could not be placed: most often an extension with no \
                 phone registered at it, which is one that is switched off"
            }
            Self::NotPlaced {
                asked: Asked::Outside(_),
            } => {
                "the transfer was allowed and could not be placed: the organisation's own outbound \
                 flow does not place a call to that number, or no trunk of it could be reached"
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
        return Verdict::Refuse(Refusal::Unusable(Unusable::NamesNobody));
    };

    // Who is asking, decided first and from what the call already knows. Which extension it is does
    // not change the verdict — the organisation whose extensions the target is looked up in is already
    // this call's — so each arm only has to establish that there is one.
    match referrer {
        Referrer::Caller {
            origin: CallerOrigin::RegisteredPhone | CallerOrigin::RegisteredBrowser,
            extension: Some(_),
        } => {}
        // A registered phone whose extension is not one of this organisation's: in this organisation
        // it is a stranger holding a credential somewhere else.
        Referrer::Caller {
            origin: CallerOrigin::RegisteredPhone | CallerOrigin::RegisteredBrowser,
            extension: None,
        } => {
            return Verdict::Refuse(Refusal::NotEntitled(
                NotEntitled::PhoneOfAnotherOrganisation,
            ));
        }
        Referrer::Caller {
            origin:
                CallerOrigin::Elsewhere
                | CallerOrigin::ClusterNode
                | CallerOrigin::WebCall
                | CallerOrigin::WhatsApp,
            ..
        } => {
            return Verdict::Refuse(Refusal::NotEntitled(NotEntitled::NotARegisteredPhone));
        }
        Referrer::Dialled {
            extension: Some(_), ..
        } => {}
        Referrer::Dialled { extension: None } => {
            return Verdict::Refuse(Refusal::NotEntitled(
                NotEntitled::NotAnExtensionThisCallRang,
            ));
        }
        // Read below, once what was asked for is known, so the log says what the Teams user wanted.
        Referrer::ThroughTeams => {}
    }

    // What was asked for, resolved against the organisation the referring phone belongs to, which is
    // the directory this runs against. The host in the `Refer-To` decides nothing: it is the asking
    // party's to write.
    let asked = match directory.has_extension(&ExtensionId::from(target.clone())) {
        true => Asked::ToExtension(ExtensionId::from(target)),
        false => Asked::Outside(target),
    };
    // An attended transfer is refused on what it carries rather than on where it points: the `Replaces`
    // is the whole of what cannot be served, so the target above is reported and not acted on.
    if matches!(referrer, Referrer::ThroughTeams) {
        return Verdict::Refuse(Refusal::Unserved {
            asked,
            gap: Unserved::ThroughTeams,
        });
    }
    if requested.attended {
        return Verdict::Refuse(Refusal::Unserved {
            asked,
            gap: Unserved::AttendedTransfer,
        });
    }
    Verdict::Carry(match asked {
        Asked::ToExtension(extension) => Carry::ToExtension(extension),
        Asked::Outside(number) => Carry::Outside(number),
    })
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
            leg: ReferrerLeg::Caller,
            dialog: None,
        }
    }

    fn attended(refer_to: &str) -> Requested {
        Requested {
            attended: true,
            ..blind(refer_to)
        }
    }

    /// 201, a phone of this organisation that placed the call: one of the two parties entitled to
    /// transfer.
    fn our_phone(extension: &ExtensionId) -> Referrer<'_> {
        Referrer::Caller {
            origin: CallerOrigin::RegisteredPhone,
            extension: Some(extension),
        }
    }

    /// A phone of this organisation that this call rang and that answered: the other one.
    fn phone_we_rang(extension: &ExtensionId) -> Referrer<'_> {
        Referrer::Dialled {
            extension: Some(extension),
        }
    }

    fn carrier() -> Referrer<'static> {
        Referrer::Caller {
            origin: CallerOrigin::Elsewhere,
            extension: None,
        }
    }

    /// A browser is entitled to transfer a call it placed exactly as a desk phone is, beside the carrier
    /// that is not: the pair a gate written against the phone variant alone would fail.
    #[test]
    fn a_browser_of_the_organisation_may_transfer_where_a_carrier_may_not() {
        let own = ExtensionId::from("201");
        let browser = Referrer::Caller {
            origin: CallerOrigin::RegisteredBrowser,
            extension: Some(&own),
        };
        assert_eq!(
            verdict(&blind("sip:203@office.test"), &browser, &directory()),
            Verdict::Carry(Carry::ToExtension(ExtensionId::from("203")))
        );
        assert!(matches!(
            verdict(&blind("sip:203@office.test"), &carrier(), &directory()),
            Verdict::Refuse(Refusal::NotEntitled(_))
        ));
    }

    /// A browser that came in on a web-call token is not one of the organisation's clients: it may transfer
    /// nothing, where the registered browser beside it (the positive control) may.
    #[test]
    fn a_web_call_may_not_transfer_where_a_registered_browser_may() {
        let own = ExtensionId::from("201");
        for (origin, carried) in [
            (CallerOrigin::RegisteredBrowser, true),
            (CallerOrigin::WebCall, false),
        ] {
            let caller = Referrer::Caller {
                origin,
                extension: Some(&own),
            };
            let verdict = verdict(&blind("sip:203@office.test"), &caller, &directory());
            assert_eq!(matches!(verdict, Verdict::Carry(_)), carried, "{origin:?}");
        }
    }

    #[test]
    fn a_phone_of_the_organisation_transferring_to_an_extension_is_carried_out() {
        let own = ExtensionId::from("201");
        assert_eq!(
            verdict(
                &blind("sip:203@office.test"),
                &our_phone(&own),
                &directory()
            ),
            Verdict::Carry(Carry::ToExtension(ExtensionId::from("203")))
        );
    }

    /// The transfer an office actually makes: a phone that **answered** a call hands it on. It reaches
    /// us on the caller's channel with the referring leg named, and it is authorised by what this call
    /// dialled rather than by the registrar.
    #[test]
    fn a_phone_this_call_rang_may_transfer_the_call_it_answered() {
        let answered = ExtensionId::from("202");
        let requested = Requested {
            leg: ReferrerLeg::Dialled,
            dialog: Some("b-leg@siphon".to_owned()),
            ..blind("sip:203@office.test")
        };
        assert_eq!(
            verdict(&requested, &phone_we_rang(&answered), &directory()),
            Verdict::Carry(Carry::ToExtension(ExtensionId::from("203")))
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
            Verdict::Carry(Carry::Outside("+15550199".to_owned()))
        );
    }

    /// The positive control the entitlement gate needs, and the whole reason a refusal and a transfer
    /// carry different statuses.
    ///
    /// "A party that may not transfer is refused" is worth nothing on its own unless the same request
    /// from an entitled party is *carried out*, which is what this asserts beside it. Delete the
    /// entitlement arm and the carrier's verdict becomes the phone's, and this fails on the comparison.
    #[test]
    fn a_transfer_is_refused_for_a_carrier_where_the_same_one_is_carried_out_for_our_own_phone() {
        let own = ExtensionId::from("201");
        let request = blind("sip:203@office.test");

        assert_eq!(
            verdict(&request, &our_phone(&own), &directory()),
            Verdict::Carry(Carry::ToExtension(ExtensionId::from("203"))),
            "a phone of the organisation must get past the entitlement gate"
        );
        let Verdict::Refuse(refusal) = verdict(&request, &carrier(), &directory()) else {
            panic!("a carrier must be stopped by the entitlement gate");
        };
        assert_eq!(
            refusal,
            Refusal::NotEntitled(NotEntitled::NotARegisteredPhone)
        );
        assert_eq!(refusal.code(), 403);
    }

    /// The same pair for the cross-tenant case, which [`CallerOrigin`] alone cannot see.
    ///
    /// A phone of another organisation is `RegisteredPhone` exactly as ours is — that is what the media
    /// relay needs to know — and differs only in having no extension *here*. So this is the arm that
    /// would survive a gate written as `origin == RegisteredPhone`.
    #[test]
    fn a_registered_phone_of_another_organisation_may_not_transfer_this_organisations_call() {
        let own = ExtensionId::from("201");
        let request = blind("sip:203@office.test");

        let Verdict::Refuse(refusal) = verdict(
            &request,
            &Referrer::Caller {
                origin: CallerOrigin::RegisteredPhone,
                extension: None,
            },
            &directory(),
        ) else {
            panic!("a phone of another organisation must be refused");
        };
        assert_eq!(
            refusal,
            Refusal::NotEntitled(NotEntitled::PhoneOfAnotherOrganisation)
        );
        assert_eq!(refusal.code(), 403);
        assert!(
            matches!(
                verdict(&request, &our_phone(&own), &directory()),
                Verdict::Carry(_)
            ),
            "a phone of this organisation must not be refused the way one of another's is"
        );
    }

    /// A carrier leg of a call out may not transfer, where the phone leg of a ring may — and the pair
    /// is the test, for the same reason as above.
    ///
    /// This is the arm a gate written as "the referrer is a dialled leg, so we dialled it, so it is
    /// ours" would let through: we dial carriers too, and a carrier asking us to transfer is asking us
    /// to pay for a call on the say-so of whoever is at the other end of a trunk.
    #[test]
    fn a_carrier_leg_of_a_call_out_may_not_transfer_where_a_rung_phone_may() {
        let rung = ExtensionId::from("202");
        let requested = Requested {
            leg: ReferrerLeg::Dialled,
            dialog: Some("b-leg@siphon".to_owned()),
            ..blind("sip:+15550199@office.test")
        };

        let Verdict::Refuse(refusal) = verdict(
            &requested,
            &Referrer::Dialled { extension: None },
            &directory(),
        ) else {
            panic!("a dialled leg that is not an extension of ours must be refused");
        };
        assert_eq!(
            refusal,
            Refusal::NotEntitled(NotEntitled::NotAnExtensionThisCallRang)
        );
        assert_eq!(refusal.code(), 403);
        assert_eq!(
            verdict(&requested, &phone_we_rang(&rung), &directory()),
            Verdict::Carry(Carry::Outside("+15550199".to_owned())),
            "a phone this call rang must get past the same gate"
        );
    }

    /// The two unentitled parties are refused with the same status and for **different** reasons, so
    /// the log can say which gate stopped them while the wire tells them nothing either way.
    #[test]
    fn the_two_ways_of_not_being_entitled_are_told_apart_in_the_log_and_not_on_the_wire() {
        let request = blind("sip:203@office.test");
        let caller = match verdict(&request, &carrier(), &directory()) {
            Verdict::Refuse(refusal) => refusal,
            other => panic!("{other:?}"),
        };
        let dialled = match verdict(
            &request,
            &Referrer::Dialled { extension: None },
            &directory(),
        ) {
            Verdict::Refuse(refusal) => refusal,
            other => panic!("{other:?}"),
        };
        assert_eq!(caller.code(), dialled.code());
        assert_eq!(caller.reason(), dialled.reason());
        assert_ne!(caller.why(), dialled.why());
    }

    #[test]
    fn a_transfer_from_a_teams_leg_is_not_served_and_says_what_was_asked_for() {
        let own = ExtensionId::from("201");
        for (refer_to, asked) in [
            (
                "sip:203@office.test",
                Asked::ToExtension(ExtensionId::from("203")),
            ),
            (
                "sip:+15550199@office.test",
                Asked::Outside("+15550199".to_owned()),
            ),
        ] {
            let refused = verdict(&blind(refer_to), &Referrer::ThroughTeams, &directory());
            assert_eq!(
                refused,
                Verdict::Refuse(Refusal::Unserved {
                    asked,
                    gap: Unserved::ThroughTeams,
                })
            );
            let Verdict::Refuse(refusal) = refused else {
                unreachable!()
            };
            assert_eq!(
                (refusal.code(), refusal.reason()),
                (603, "Transfer Not Available")
            );
            // The control: the same request from a phone of ours is carried out.
            assert!(matches!(
                verdict(&blind(refer_to), &our_phone(&own), &directory()),
                Verdict::Carry(_)
            ));
        }
    }

    #[test]
    fn an_attended_transfer_is_refused_on_its_replaces_whatever_it_names() {
        let own = ExtensionId::from("201");
        // Both an internal extension and an outside number: the Replaces is the whole of what cannot
        // be served, so the target must not change the gap that is named. And both of these are
        // *carried out* when the same Refer-To arrives without a Replaces, which is the control that
        // makes this about the Replaces rather than about the target.
        for refer_to in ["sip:203@office.test", "sip:+15550199@office.test"] {
            assert!(
                matches!(
                    verdict(&blind(refer_to), &our_phone(&own), &directory()),
                    Verdict::Carry(_)
                ),
                "{refer_to} must be carried out without a Replaces"
            );
            let Verdict::Refuse(Refusal::Unserved { gap, .. }) =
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
        // An extension that exists, one that does not, and an attended transfer: one answer for all
        // three, so nothing about the directory leaks into what an unentitled party is told.
        let codes: Vec<u16> = [
            blind("sip:203@office.test"),
            blind("sip:999@office.test"),
            attended("sip:203@office.test"),
        ]
        .iter()
        .map(|request| match verdict(request, &carrier(), &directory()) {
            Verdict::Refuse(refusal) => refusal.code(),
            other => panic!("{other:?}"),
        })
        .collect();
        assert_eq!(codes, vec![403, 403, 403]);
    }

    #[test]
    fn a_refer_to_that_names_nobody_is_unusable_rather_than_a_transfer_to_nowhere() {
        let own = ExtensionId::from("201");
        for refer_to in ["sip:office.test", "sip:office.test:5060"] {
            let Verdict::Refuse(refusal) =
                verdict(&blind(refer_to), &our_phone(&own), &directory())
            else {
                panic!("{refer_to} names nobody and must be refused");
            };
            assert_eq!(
                refusal,
                Refusal::Unusable(Unusable::NamesNobody),
                "{refer_to}"
            );
            assert_eq!(refusal.code(), 400, "{refer_to}");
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
                Verdict::Carry(Carry::Outside(expected.to_owned())),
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
                Verdict::Carry(Carry::ToExtension(ExtensionId::from("203"))),
                "{refer_to}"
            );
        }
    }

    /// Every refusal answers with a final response, and each kind with its own: a REFER left without
    /// one is the three-second silence this module exists to end.
    #[test]
    fn every_refusal_carries_a_final_response_a_reason_and_a_cause() {
        let own = ExtensionId::from("201");
        let refusals: Vec<Refusal> = [
            verdict(&blind("sip:office.test"), &our_phone(&own), &directory()),
            verdict(&blind("sip:203@office.test"), &carrier(), &directory()),
            verdict(
                &blind("sip:203@office.test"),
                &Referrer::Dialled { extension: None },
                &directory(),
            ),
            verdict(
                &attended("sip:203@office.test"),
                &our_phone(&own),
                &directory(),
            ),
        ]
        .into_iter()
        .map(|verdict| match verdict {
            Verdict::Refuse(refusal) => refusal,
            other => panic!("{other:?}"),
        })
        .collect();
        for refusal in &refusals {
            assert!(
                (300..700).contains(&refusal.code()),
                "{refusal:?} must be answered with a final non-2xx"
            );
            assert!(!refusal.reason().is_empty(), "{refusal:?}");
            assert!(!refusal.why().is_empty(), "{refusal:?}");
            // And none of them is siphon-sip's own deadline default, which is what makes an answer
            // provable on the wire.
            assert_ne!(refusal.reason(), "Decline", "{refusal:?}");
        }
        // The three kinds are three statuses, so a scenario can tell them apart.
        assert_eq!(refusals[0].code(), 400);
        assert_eq!(refusals[1].code(), 403);
        assert_eq!(refusals[3].code(), 603);
    }

    /// A REFER from a warm transfer's consult is answered with a phrase of its own, one per state, and neither is
    /// the bare `Decline` of siphon-sip's deadline, nor the phrase of a refusal a dialled leg gets.
    #[test]
    fn a_consults_refusals_each_have_their_own_phrase() {
        let talking = Refusal::OnTheConsult(OnTheConsult::BotStillTalking);
        let joined = Refusal::OnTheConsult(OnTheConsult::Joined {
            asked: Asked::ToExtension(ExtensionId::from("203")),
        });
        let unserved = Refusal::Unserved {
            asked: Asked::ToExtension(ExtensionId::from("203")),
            gap: Unserved::AttendedTransfer,
        };
        for refusal in [&talking, &joined] {
            assert_eq!(refusal.code(), 603, "{refusal:?}");
            assert!(!refusal.why().is_empty(), "{refusal:?}");
            assert_ne!(refusal.reason(), "Decline", "{refusal:?}");
            assert_ne!(refusal.reason(), unserved.reason(), "{refusal:?}");
        }
        assert_ne!(talking.reason(), joined.reason());
    }
}
