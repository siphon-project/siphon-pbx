//! Whether a voice bot may transfer the caller where it asks, decided before anything rings.
//!
//! **A bot names; the organisation decides.** What a bot asks for arrives over its own HTTP connection
//! and, on a call a language model is running, is whatever the model made of a stranger's words. So it is
//! checked here against the organisation's own settings and nothing else: a destination must be one the
//! organisation lists, inside the voice block's own subset of them, in a mode that destination allows; a
//! number must be allowed by the organisation's "any number" setting, which the operator can forbid for
//! every organisation. Only then does the call's actor resolve where it goes — the number through the
//! organisation's own outbound flow, so a transfer is never a second dial plan.
//!
//! A refusal leaves the call exactly as it was: the caller stays with the bot, and the bot is told why
//! (`403 {reason}` on the route), in this module's words and never anything the bot sent.
//!
//! Pure: no storage and no clock. The caller reads the organisation's settings for the call's own
//! organisation and hands them in, so every arm here is tested against settings built in the test.

use siphon_pbx_core::transfer_destinations::{TransferDestination, TransferMode, TransferTarget};
use siphon_pbx_core::voice_sessions::TransferAsked;
use siphon_pbx_flow::ids::{ExtensionId, TransferDestinationName};

/// What a transfer that passed the check is to: one of the organisation's own targets, or a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authorised {
    /// Ring these of the organisation's extensions (one for an extension, several for a ring).
    Extensions(Vec<ExtensionId>),
    /// A number outside: the destination's own, or the one the bot named under "any number". Still to be
    /// routed through the organisation's outbound flow, which may refuse it.
    Number(String),
}

/// Why a transfer was not allowed: a code a bot can act on, and the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: &'static str,
    pub message: String,
}

impl Refused {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Whether `asked` may be transferred to in `mode`, given the organisation's destinations `listed`, the
/// voice block's subset of them (`None` for all of them, as the block says) and whether any number is
/// allowed (the organisation's choice, already off where the operator forbids it).
pub fn authorise(
    asked: &TransferAsked,
    mode: TransferMode,
    listed: &[TransferDestination],
    subset: Option<&[TransferDestinationName]>,
    any_number: bool,
) -> Result<Authorised, Refused> {
    match asked {
        TransferAsked::Destination(name) => {
            // A name outside the block's subset is refused exactly as one the organisation does not list:
            // the bot was told neither, and telling them apart would say what the block left out.
            let destination = listed
                .iter()
                .find(|destination| &destination.name == name)
                .filter(|_| subset.is_none_or(|names| names.contains(name)))
                .ok_or_else(|| {
                    Refused::new(
                        "unknown_destination",
                        format!("{name} is not a destination this call may be transferred to"),
                    )
                })?;
            if !destination.modes.contains(&mode) {
                return Err(Refused::new(
                    "mode_not_allowed",
                    format!("{name} may not be reached by a {} transfer", mode.as_str()),
                ));
            }
            match &destination.target {
                TransferTarget::Extension(extension) => {
                    Ok(Authorised::Extensions(vec![extension.clone()]))
                }
                TransferTarget::RingGroup(_) if mode == TransferMode::Refer => {
                    // A REFER names one address for the caller's side to call; a ring of several has
                    // none. Refused rather than narrowed to one member, which would ring a person the
                    // organisation never chose to send this caller to on their own.
                    Err(Refused::new(
                        "not_referable",
                        format!(
                            "{name} rings several extensions, and a REFER can name only one address"
                        ),
                    ))
                }
                // A consult asks one person whether they take the call, and a ring of several has none:
                // whichever phone answered first would be speaking for all of them. The write refuses this
                // too, so a brief never offers it; this is the check that does not trust the row.
                TransferTarget::RingGroup(_) if mode == TransferMode::Warm => Err(Refused::new(
                    "not_consultable",
                    format!(
                        "{name} rings several extensions, and a warm transfer consults one person"
                    ),
                )),
                TransferTarget::RingGroup(members) => Ok(Authorised::Extensions(members.clone())),
                TransferTarget::Number(number) => Ok(Authorised::Number(number.clone())),
                // A queue is a block in a flow: its failover and breakout are ports the flow draws, and a
                // destination is not drawn anywhere, so a caller sent to one from a bot would have no
                // failover route at all. Refused until a destination can say where its queue fails over to.
                TransferTarget::Queue(_) => Err(Refused::new(
                    "queue_not_yet_supported",
                    format!(
                        "{name} is a queue, and a bot cannot transfer a caller into a queue yet"
                    ),
                )),
            }
        }
        TransferAsked::Number(number) => {
            if !any_number {
                return Err(Refused::new(
                    "any_number_not_allowed",
                    "this organisation does not let its bot transfer a caller to a number it names",
                ));
            }
            if !siphon_pbx_flow::validate::is_dialable(number) {
                return Err(Refused::new(
                    "not_a_number",
                    "a number is digits, with an optional leading +",
                ));
            }
            Ok(Authorised::Number(number.clone()))
        }
    }
}

/// Where the organisation's outbound flow sends a number a bot asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundRoute {
    pub trunks: Vec<siphon_pbx_flow::ids::TrunkId>,
    /// The number as the flow wrote it for the carrier.
    pub number: String,
    pub caller_id: siphon_pbx_flow::model::CallerId,
    pub ring_secs: u16,
}

/// What is done about a number that is one of the emergency services' by the organisation's own number plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emergency {
    /// Refused before the flow is asked, whatever the flow would do: a call placed by a program to the
    /// emergency services, on a line a person may then not be on, is not something any flow may permit. How a
    /// call placed through the API is treated, and a bot's callback with it.
    Refuse,
    /// Left to the flow, as a transfer to a number always has been.
    LeaveToTheFlow,
}

/// What the organisation's outbound flow does with a number a bot asked for, before anything is placed:
/// **the one place a bot's transfer to a number and a bot's callback are both put to the flow**, so a
/// number the flow will not place is refused alike for both. Placed as no extension's call, the
/// organisation's flow.
pub async fn route_a_number_out(
    resolver: &dyn crate::resolve::FlowResolver,
    tenant: &siphon_pbx_core::TenantId,
    number: &str,
    caller_number: &str,
    emergency: Emergency,
    now: jiff::Timestamp,
) -> Result<OutboundRoute, Refused> {
    let flow = match resolver.outbound_flow(tenant, None, now).await {
        Ok(Some(flow)) => flow,
        Ok(None) => {
            return Err(Refused::new(
                "no_outbound_flow",
                "the organisation has no published outbound flow to place the call through",
            ));
        }
        Err(error) => {
            tracing::error!(
                organisation = %tenant,
                %error,
                "the organisation's outbound flow could not be read for a voice bot's call"
            );
            return Err(Refused::new(
                "not_available",
                "the organisation's outbound flow could not be read",
            ));
        }
    };
    if emergency == Emergency::Refuse
        && siphon_pbx_flow::directory::Directory::number_plan(flow.directory.as_ref()).is_some_and(
            |plan| {
                siphon_pbx_flow::numbers::read(plan, number).destination
                    == siphon_pbx_flow::numbers::Destination::Emergency
            },
        )
    {
        return Err(Refused::new(
            "emergency_number",
            "a voice bot may not place a call to the emergency services",
        ));
    }
    match crate::transfer_route::route_a_transfer_out(
        resolver,
        tenant,
        &flow.flow,
        flow.directory.as_ref(),
        number,
        caller_number,
        now,
    )
    .await
    {
        crate::transfer_route::Routed::OutThroughTrunks {
            trunks,
            number,
            caller_id,
            ring_secs,
        } => Ok(OutboundRoute {
            trunks,
            number,
            caller_id,
            ring_secs,
        }),
        crate::transfer_route::Routed::NotPlaced { why } => {
            Err(Refused::new("outbound_flow_refuses", why))
        }
    }
}

/// The address a REFER names for a number: a `tel:` URI (RFC 3966), since the caller's side places the
/// call itself and the number is all it needs.
pub fn tel_uri(number: &str) -> String {
    format!("tel:{number}")
}

/// The address a REFER names for one of the organisation's extensions: the extension at the
/// organisation's own SIP domain, which is where the caller's side reaches it.
pub fn extension_uri(extension: &ExtensionId, domain: &str) -> String {
    format!("sip:{extension}@{domain}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::ids::QueueId;

    fn destination(
        name: &str,
        target: TransferTarget,
        modes: &[TransferMode],
    ) -> TransferDestination {
        TransferDestination {
            name: TransferDestinationName::new(name),
            description: "for the test".to_owned(),
            target,
            modes: modes.to_vec(),
        }
    }

    fn listed() -> Vec<TransferDestination> {
        vec![
            destination(
                "support",
                TransferTarget::Extension(ExtensionId::from("201")),
                &[TransferMode::Cold, TransferMode::Refer],
            ),
            destination(
                "desk",
                TransferTarget::RingGroup(vec![ExtensionId::from("202"), ExtensionId::from("203")]),
                &[TransferMode::Cold, TransferMode::Refer],
            ),
            destination(
                "sales",
                TransferTarget::Number("+15550199".to_owned()),
                &[TransferMode::Cold],
            ),
            destination(
                "line",
                TransferTarget::Queue(QueueId::from("11111111-1111-4111-8111-111111111111")),
                &[TransferMode::Cold],
            ),
            destination(
                "manager",
                TransferTarget::Extension(ExtensionId::from("204")),
                &[TransferMode::Warm],
            ),
        ]
    }

    fn named(name: &str) -> TransferAsked {
        TransferAsked::Destination(TransferDestinationName::new(name))
    }

    #[test]
    fn a_listed_destination_in_a_mode_it_allows_is_authorised_to_its_own_target() {
        assert_eq!(
            authorise(
                &named("support"),
                TransferMode::Cold,
                &listed(),
                None,
                false
            ),
            Ok(Authorised::Extensions(vec![ExtensionId::from("201")]))
        );
        assert_eq!(
            authorise(&named("desk"), TransferMode::Cold, &listed(), None, false),
            Ok(Authorised::Extensions(vec![
                ExtensionId::from("202"),
                ExtensionId::from("203")
            ]))
        );
        assert_eq!(
            authorise(&named("sales"), TransferMode::Cold, &listed(), None, false),
            Ok(Authorised::Number("+15550199".to_owned()))
        );
        assert_eq!(
            authorise(
                &named("support"),
                TransferMode::Refer,
                &listed(),
                None,
                false
            ),
            Ok(Authorised::Extensions(vec![ExtensionId::from("201")]))
        );
    }

    #[test]
    fn a_name_the_organisation_does_not_list_is_refused() {
        let refused = authorise(&named("billing"), TransferMode::Cold, &listed(), None, true)
            .expect_err("refused");
        assert_eq!(refused.code, "unknown_destination");
        // The control is the test above: a listed name is authorised by the same call.
    }

    #[test]
    fn a_name_outside_the_blocks_subset_is_refused_as_an_unlisted_one_is() {
        let subset = [TransferDestinationName::new("sales")];
        let outside = authorise(
            &named("support"),
            TransferMode::Cold,
            &listed(),
            Some(&subset),
            false,
        )
        .expect_err("refused");
        let unlisted = authorise(
            &named("billing"),
            TransferMode::Cold,
            &listed(),
            Some(&subset),
            false,
        )
        .expect_err("refused");
        assert_eq!(outside.code, unlisted.code);
        // The control: the one name inside the subset passes under the same subset.
        assert!(
            authorise(
                &named("sales"),
                TransferMode::Cold,
                &listed(),
                Some(&subset),
                false
            )
            .is_ok()
        );
        // And an empty subset is none at all.
        assert!(
            authorise(
                &named("sales"),
                TransferMode::Cold,
                &listed(),
                Some(&[]),
                false
            )
            .is_err()
        );
    }

    /// A call placed through the API has no voice block, so no subset: its bot is offered every destination the
    /// organisation lists, which is what the brief it was given says. **No subset is every destination, and an
    /// empty one is none**: the two are told apart by `None` against `Some(&[])`, never by an empty slice, so a
    /// block that narrows its bot to nothing cannot be read as one that does not narrow it.
    #[test]
    fn no_subset_offers_every_listed_destination_and_an_empty_one_offers_none() {
        for name in ["support", "desk", "sales", "manager"] {
            assert!(
                authorise(&named(name), TransferMode::Cold, &listed(), None, false).is_ok()
                    || authorise(&named(name), TransferMode::Warm, &listed(), None, false).is_ok(),
                "{name} is offered when the call has no subset"
            );
        }
        // The control, on the same destinations: an empty subset offers none of them.
        for name in ["support", "desk", "sales", "manager"] {
            let refused = authorise(
                &named(name),
                TransferMode::Cold,
                &listed(),
                Some(&[]),
                false,
            )
            .expect_err("refused");
            assert_eq!(refused.code, "unknown_destination", "{name}");
        }
    }

    #[test]
    fn a_mode_the_destination_does_not_allow_is_refused() {
        let refused = authorise(&named("sales"), TransferMode::Refer, &listed(), None, false)
            .expect_err("refused");
        assert_eq!(refused.code, "mode_not_allowed");
        assert!(authorise(&named("sales"), TransferMode::Cold, &listed(), None, false).is_ok());
    }

    #[test]
    fn a_warm_transfer_is_authorised_where_the_destination_lists_warm_and_only_there() {
        assert_eq!(
            authorise(
                &named("manager"),
                TransferMode::Warm,
                &listed(),
                None,
                false
            ),
            Ok(Authorised::Extensions(vec![ExtensionId::from("204")]))
        );
        // A destination that does not list warm refuses it as it refuses any mode it does not list.
        let refused = authorise(&named("support"), TransferMode::Warm, &listed(), None, true)
            .expect_err("refused");
        assert_eq!(refused.code, "mode_not_allowed");
        // A number under "any number" may be consulted too, as it may be called cold.
        assert_eq!(
            authorise(
                &TransferAsked::Number("+15550142".to_owned()),
                TransferMode::Warm,
                &listed(),
                None,
                true
            ),
            Ok(Authorised::Number("+15550142".to_owned()))
        );
    }

    #[test]
    fn a_warm_transfer_to_a_ring_of_several_is_refused_even_if_the_row_says_warm() {
        let mut listed = listed();
        listed[1].modes.push(TransferMode::Warm);
        let refused = authorise(&named("desk"), TransferMode::Warm, &listed, None, false)
            .expect_err("refused");
        assert_eq!(refused.code, "not_consultable");
        // The control: the same ring, cold, is authorised.
        assert!(authorise(&named("desk"), TransferMode::Cold, &listed, None, false).is_ok());
    }

    #[test]
    fn a_number_needs_any_number_allowed_and_to_be_a_number() {
        let number = TransferAsked::Number("+15550142".to_owned());
        let refused =
            authorise(&number, TransferMode::Cold, &listed(), None, false).expect_err("refused");
        assert_eq!(refused.code, "any_number_not_allowed");
        // The positive control: the same number with any number allowed passes.
        assert_eq!(
            authorise(&number, TransferMode::Cold, &listed(), None, true),
            Ok(Authorised::Number("+15550142".to_owned()))
        );
        for not in ["", "sip:+15550142@example.com", "+1 555 0142", "call me"] {
            let refused = authorise(
                &TransferAsked::Number(not.to_owned()),
                TransferMode::Cold,
                &listed(),
                None,
                true,
            )
            .expect_err("refused");
            assert_eq!(refused.code, "not_a_number", "{not:?}");
        }
    }

    #[test]
    fn a_queue_and_a_refer_to_a_ring_of_several_are_refused_with_their_own_reasons() {
        let refused = authorise(&named("line"), TransferMode::Cold, &listed(), None, false)
            .expect_err("refused");
        assert_eq!(refused.code, "queue_not_yet_supported");
        let refused = authorise(&named("desk"), TransferMode::Refer, &listed(), None, false)
            .expect_err("refused");
        assert_eq!(refused.code, "not_referable");
        // The control: the same ring, cold, rings all of them.
        assert!(authorise(&named("desk"), TransferMode::Cold, &listed(), None, false).is_ok());
    }

    #[test]
    fn a_refer_names_an_extension_at_the_organisations_domain_and_a_number_as_tel() {
        assert_eq!(
            extension_uri(&ExtensionId::from("201"), "office.test"),
            "sip:201@office.test"
        );
        assert_eq!(tel_uri("+15550199"), "tel:+15550199");
    }
}
