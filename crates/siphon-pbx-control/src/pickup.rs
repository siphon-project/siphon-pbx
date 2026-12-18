//! Who may take somebody else's ringing call, and what they are told when they may not.
//!
//! **One authorisation model, two features.** A pickup asks the same question a transfer does — who is
//! asking, and by what authority — so it asks it with the same type: [`crate::transfer::Referrer`],
//! whose arms carry what makes each party entitled rather than what it claims about itself. A second
//! model would be a second place for the answer to drift.
//!
//! The arm that matters here is the caller's, because a pickup is always asked for by the party that
//! placed the call: somebody's own phone dialled a code. A party the call *dialled* can ask for a
//! transfer (it answered the call, and handing it on is the commonest transfer there is) but it cannot
//! dial anything, so it never reaches this.
//!
//! # What this is protecting
//!
//! A pickup joins the asking phone to a **live call of the organisation that it was never part of** —
//! usually an outside caller, mid-sentence. So the gate is not a formality: an unentitled pickup is a
//! stranger listening to somebody else's call.
//!
//! The feature code resolver already refuses to find a code for anybody but a registered phone of the
//! organisation whose registration the call came from, and it says that is "the whole of the feature's
//! security". That is true of the code, and a Pick up block is **not** only reachable through a code:
//! it is an ordinary block, so an administrator can draw one into an inbound flow, where the caller is
//! a carrier. Hence this, checked where the block runs rather than where the code is looked up.
//!
//! Refusing at publish instead was considered and rejected: whether the caller is one of the
//! organisation's own phones is a property of the *call*, not of the graph, and an outbound flow a phone
//! dials is exactly where the block belongs. A rule that refused the block on any flow reachable from an
//! `Inbound` block would also refuse the legitimate case of a flow that an inbound call diverts back
//! out. So the check is at the moment it runs, where the answer is known.

use siphon_pbx_flow::ids::ExtensionId;

use crate::control::CallerOrigin;
use crate::transfer::Referrer;

/// Why the asking party may not pick up a call of this organisation.
///
/// The same two causes a transfer refuses a caller for, named for what they are here. Separate from
/// each other so the log says which gate stopped the call, while the caller is told the same thing
/// either way — which of our policies refused somebody is not theirs to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotEntitled {
    /// The call did not come from any live registration: a carrier delivering a call, or a stranger.
    /// Letting one pick up would join whoever is on a trunk to an internal call of ours.
    NotARegisteredPhone,
    /// A registered phone, but of another organisation. It may pick up its own organisation's calls; it
    /// may not pick up this one's.
    PhoneOfAnotherOrganisation,
    /// A party the call dialled. It cannot have dialled a feature code — it did not dial at all — so
    /// this is a Pick up block reached on a leg that was rung, which nothing in the tree does and which
    /// is refused rather than reasoned about.
    NotTheCallsOwnCaller,
    /// The call came in from Microsoft Teams. A Teams user bound to an extension may dial the
    /// organisation's feature codes, but a pickup would join a Teams leg to a call of ours, which this
    /// release does not carry out — the same refusal a transfer gives a Teams leg.
    ThroughTeams,
}

impl NotEntitled {
    /// Why, for the log. Static, and carrying no part of what the asking party sent.
    pub fn why(self) -> &'static str {
        match self {
            Self::NotARegisteredPhone => {
                "the call did not come from one of the system's registered phones, and picking up \
                 joins the asking party to a live call it was never part of"
            }
            Self::PhoneOfAnotherOrganisation => {
                "the call came from a registered phone of another organisation, which may not pick up \
                 this organisation's calls"
            }
            Self::NotTheCallsOwnCaller => {
                "a party this call dialled cannot have dialled a pickup code, so there is nothing \
                 about it that says it may join a call of ours"
            }
            Self::ThroughTeams => {
                "the call came in from Microsoft Teams, and picking up a call from a Teams leg is not \
                 served yet"
            }
        }
    }
}

/// What is done about a pickup the flow has reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict<'a> {
    /// Go ahead, on behalf of this extension of the organisation.
    ///
    /// The extension travels because the pickup presents it: the call being taken over records that
    /// extension as the one that answered it, which is what the call log needs and what makes a
    /// picked-up call indistinguishable from a ring that extension answered.
    PickUp(&'a ExtensionId),
    /// Refuse it, and say why in our own log.
    Refuse(NotEntitled),
}

/// Whether `asker` may pick up a call of this call's own organisation.
///
/// Pure and total: every input reaches exactly one verdict. The organisation is not an argument because
/// there is only one in play — the call's own, which is the organisation the executor and the registry
/// lookup both run against, and the extension below is one of its own by construction.
pub fn verdict<'a>(asker: &Referrer<'a>) -> Verdict<'a> {
    match asker {
        Referrer::Caller {
            origin: CallerOrigin::RegisteredPhone | CallerOrigin::RegisteredBrowser,
            extension: Some(extension),
        } => Verdict::PickUp(extension),
        // A registered phone with no extension *here*: in this organisation it is a stranger holding a
        // credential somewhere else. `CallerOrigin` alone cannot see this, which is why it is not the
        // gate — that phone is a registered phone to the media relay and nobody at all to this
        // organisation's extensions.
        Referrer::Caller {
            origin: CallerOrigin::RegisteredPhone | CallerOrigin::RegisteredBrowser,
            extension: None,
        } => Verdict::Refuse(NotEntitled::PhoneOfAnotherOrganisation),
        Referrer::Caller {
            origin:
                CallerOrigin::Elsewhere
                | CallerOrigin::ClusterNode
                | CallerOrigin::WebCall
                | CallerOrigin::WhatsApp,
            ..
        } => Verdict::Refuse(NotEntitled::NotARegisteredPhone),
        Referrer::Dialled { .. } => Verdict::Refuse(NotEntitled::NotTheCallsOwnCaller),
        Referrer::ThroughTeams => Verdict::Refuse(NotEntitled::ThroughTeams),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn our_phone(extension: &ExtensionId) -> Referrer<'_> {
        Referrer::Caller {
            origin: CallerOrigin::RegisteredPhone,
            extension: Some(extension),
        }
    }

    /// The positive control the gate needs, and it is the whole test: "a carrier is refused" is worth
    /// nothing unless one of our own phones asking the same thing is allowed. Delete the entitlement
    /// arms and both sides become `PickUp`, and this fails on the comparison.
    #[test]
    fn a_carrier_may_not_pick_up_where_one_of_our_own_phones_may() {
        let own = ExtensionId::from("202");
        assert_eq!(verdict(&our_phone(&own)), Verdict::PickUp(&own));
        assert_eq!(
            verdict(&Referrer::Caller {
                origin: CallerOrigin::Elsewhere,
                extension: None,
            }),
            Verdict::Refuse(NotEntitled::NotARegisteredPhone)
        );
    }

    /// The cross-tenant case, which is the one a gate written as `origin == RegisteredPhone` would let
    /// through: another organisation's phone is `RegisteredPhone` exactly as ours is, and differs only
    /// in having no extension here.
    #[test]
    fn a_registered_phone_of_another_organisation_may_not_pick_up_this_organisations_call() {
        let own = ExtensionId::from("202");
        assert_eq!(
            verdict(&Referrer::Caller {
                origin: CallerOrigin::RegisteredPhone,
                extension: None,
            }),
            Verdict::Refuse(NotEntitled::PhoneOfAnotherOrganisation)
        );
        assert!(
            matches!(verdict(&our_phone(&own)), Verdict::PickUp(_)),
            "a phone of this organisation must not be refused the way one of another's is"
        );
    }

    /// A browser is a registered client of the organisation like a desk phone, so it is entitled to exactly
    /// what the phone is, and a browser of another organisation is refused as that phone is.
    #[test]
    fn a_browser_of_this_organisation_may_pick_up_and_one_of_another_may_not() {
        let own = ExtensionId::from("202");
        assert_eq!(
            verdict(&Referrer::Caller {
                origin: CallerOrigin::RegisteredBrowser,
                extension: Some(&own),
            }),
            Verdict::PickUp(&own)
        );
        assert_eq!(
            verdict(&Referrer::Caller {
                origin: CallerOrigin::RegisteredBrowser,
                extension: None,
            }),
            Verdict::Refuse(NotEntitled::PhoneOfAnotherOrganisation)
        );
    }

    /// A web call is no registered client, so it picks nothing up, with the registered browser as the control.
    #[test]
    fn a_web_call_may_not_pick_up_where_a_registered_browser_may() {
        let own = ExtensionId::from("202");
        let asker = |origin| Referrer::Caller {
            origin,
            extension: Some(&own),
        };
        assert_eq!(
            verdict(&asker(CallerOrigin::RegisteredBrowser)),
            Verdict::PickUp(&own)
        );
        assert_eq!(
            verdict(&asker(CallerOrigin::WebCall)),
            Verdict::Refuse(NotEntitled::NotARegisteredPhone)
        );
    }

    #[test]
    fn a_leg_the_call_dialled_may_not_pick_anything_up() {
        let rung = ExtensionId::from("203");
        assert_eq!(
            verdict(&Referrer::Dialled {
                extension: Some(&rung),
            }),
            Verdict::Refuse(NotEntitled::NotTheCallsOwnCaller),
            "even an extension of ours: a rung leg did not dial the code"
        );
        assert_eq!(
            verdict(&Referrer::Dialled { extension: None }),
            Verdict::Refuse(NotEntitled::NotTheCallsOwnCaller)
        );
    }

    /// A Teams leg is refused for being one, beside the positive control that the same organisation's
    /// own phone is not.
    #[test]
    fn a_teams_caller_may_not_pick_up_where_one_of_our_own_phones_may() {
        let own = ExtensionId::from("202");
        assert_eq!(
            verdict(&Referrer::ThroughTeams),
            Verdict::Refuse(NotEntitled::ThroughTeams)
        );
        assert_eq!(verdict(&our_phone(&own)), Verdict::PickUp(&own));
    }

    /// Every refusal says something, and each says something different: the log is where which gate
    /// stopped a call is answered, so two causes with one sentence would make the pair untellable.
    #[test]
    fn the_ways_of_not_being_entitled_are_told_apart_in_the_log() {
        let causes = [
            NotEntitled::NotARegisteredPhone,
            NotEntitled::PhoneOfAnotherOrganisation,
            NotEntitled::NotTheCallsOwnCaller,
            NotEntitled::ThroughTeams,
        ];
        for cause in causes {
            assert!(!cause.why().is_empty(), "{cause:?}");
        }
        let reasons: std::collections::BTreeSet<&str> =
            causes.iter().map(|cause| cause.why()).collect();
        assert_eq!(reasons.len(), causes.len(), "two causes share a sentence");
    }
}
