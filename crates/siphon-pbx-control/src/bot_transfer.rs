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

use siphon_pbx_core::transfer_destinations::{
    TransferCallerId, TransferDestination, TransferMode, TransferTarget,
};
use siphon_pbx_core::voice_sessions::TransferAsked;
use siphon_pbx_flow::ids::{ExtensionId, TransferDestinationName};

/// What a transfer that passed the check is to: one of the organisation's own targets, or a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authorised {
    /// Ring these of the organisation's extensions (one for an extension, several for a ring).
    Extensions(Vec<ExtensionId>),
    /// A number outside: the destination's own, or the one the bot named under "any number". Still to be
    /// routed through the organisation's outbound flow, which may refuse it. The second is the caller ID the
    /// destination presents to it ([`TransferDestination::caller_id`]); none for a number the bot named.
    Number(String, Option<TransferCallerId>),
    /// Put the caller in this queue, which has its own failover. The second is the destination's breakout key:
    /// the key the caller presses while waiting to leave the queue and go back to the bot.
    Queue(siphon_pbx_flow::ids::QueueId, Option<char>),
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
                TransferTarget::Number(number) => Ok(Authorised::Number(
                    number.clone(),
                    destination.caller_id.clone(),
                )),
                // A queue takes the caller cold and nothing else: the bot is not on the line to consult anybody,
                // and a REFER names one address where a queue has none. A stored row that lists another mode is
                // refused here as the write refuses it, so the check does not trust the row.
                TransferTarget::Queue(queue) if mode == TransferMode::Cold => {
                    Ok(Authorised::Queue(queue.clone(), destination.breakout_key))
                }
                TransferTarget::Queue(_) => Err(Refused::new(
                    "mode_not_allowed",
                    format!(
                        "{name} is a queue, and a queue takes a caller by a cold transfer only"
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
            Ok(Authorised::Number(number.clone(), None))
        }
    }
}

/// A number the bot itself asked for (never a destination's own number) that is one of the organisation's
/// own extensions rings that extension instead of going out through the outbound flow.
///
/// **Why.** A desk phone's dial order looks at the organisation's own extensions before it treats a number
/// as a call out (`resolve.rs`: an extension number that no flow claims is rung directly), so a bot that
/// says "202" means the colleague and must never reach a trunk. The match is the desk phone's own: the
/// extension number exactly as dialled, in the call's directory snapshot. No `+` is stripped and no DID is
/// mapped: a DID the organisation owns is claimed by a flow, which a desk phone runs and a transfer cannot,
/// so it still goes through the outbound flow. An emergency number of the organisation's plan is left
/// alone, as the desk phone's dial order settles emergencies first.
///
/// Do-not-disturb applies as it does to any call placed to the extension: the transfer is refused, and the
/// caller stays with the bot. Only reached once [`authorise`] allowed the number, so "any number" off never
/// gets here.
pub fn prefer_own_extension(
    authorised: Authorised,
    asked: &TransferAsked,
    directory: &dyn siphon_pbx_flow::directory::Directory,
) -> Result<Authorised, Refused> {
    let (Authorised::Number(number, _), TransferAsked::Number(_)) = (&authorised, asked) else {
        return Ok(authorised);
    };
    let extension = ExtensionId::from(number.clone());
    if !directory.has_extension(&extension) {
        return Ok(authorised);
    }
    if directory
        .number_plan()
        .is_some_and(|plan| crate::resolve::dials_an_emergency_number(plan, number))
    {
        return Ok(authorised);
    }
    if directory.extension_do_not_disturb(&extension) {
        return Err(Refused::new(
            "extension_unavailable",
            format!("extension {extension} is on do not disturb"),
        ));
    }
    Ok(Authorised::Extensions(vec![extension]))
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
    inbound: Option<&siphon_pbx_flow::executor::InboundLeg>,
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
        inbound,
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
        crate::transfer_route::Routed::OutToWhatsApp {
            business_number, ..
        } => {
            tracing::error!(
                organisation = %tenant,
                business_number,
                "{}; refusing the bot's transfer",
                crate::transfer_route::WHATSAPP_NOT_HERE
            );
            Err(Refused::new(
                "outbound_flow_refuses",
                crate::transfer_route::WHATSAPP_NOT_HERE,
            ))
        }
    }
}

/// The caller ID a transfer's leg to a number is placed with: the destination's own choice when it has one,
/// else what the organisation's outbound flow decided (`flow`), unchanged.
///
/// The choice is mapped onto the caller-ID policies a call out already has, so the leg is built by the one
/// function every call out uses and carries the same `From`, `P-Asserted-Identity` and `Privacy: id`:
///
///   * `caller` is the original caller's number, as the policy "show the caller" is for any call out: the
///     extension's own outbound caller ID when an extension of the organisation is the caller, and none of
///     ours when it has none. A caller who asked to be withheld stays withheld (RFC 3323, TS 24.607).
///   * `number` is that number, which the organisation was checked to own.
///   * `withheld` asks for anonymity (`Privacy: id`).
pub fn presented_caller_id(
    chosen: Option<&TransferCallerId>,
    flow: siphon_pbx_flow::model::CallerId,
    caller_withheld: bool,
    caller_extension: Option<&ExtensionId>,
    directory: &dyn siphon_pbx_flow::directory::Directory,
) -> siphon_pbx_flow::model::CallerId {
    use siphon_pbx_flow::model::CallerId;
    match chosen {
        None => flow,
        Some(TransferCallerId::Withheld {}) => CallerId::Withheld,
        Some(TransferCallerId::Number { number }) => CallerId::Fixed {
            number: number.clone(),
        },
        Some(TransferCallerId::Caller {}) if caller_withheld => CallerId::Withheld,
        Some(TransferCallerId::Caller {}) => {
            crate::actor::caller_id_for_the_caller(CallerId::Caller, caller_extension, directory)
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
            caller_id: None,
            breakout_key: None,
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

    fn asked_number(number: &str) -> TransferAsked {
        TransferAsked::Number(number.to_owned())
    }

    fn directory() -> siphon_pbx_flow::directory::StaticDirectory {
        siphon_pbx_flow::directory::StaticDirectory::new()
            .with_extension("202", true)
            .with_extension("203", true)
            .with_do_not_disturb("203")
    }

    #[test]
    fn a_number_that_is_one_of_the_organisations_extensions_rings_that_extension() {
        assert_eq!(
            prefer_own_extension(
                Authorised::Number("202".to_owned(), None),
                &asked_number("202"),
                &directory()
            ),
            Ok(Authorised::Extensions(vec![ExtensionId::from("202")]))
        );
    }

    #[test]
    fn an_external_number_stays_a_number_for_the_outbound_flow() {
        // The positive control beside the case above: same path, a number that is nobody's extension.
        for number in ["+15550142", "299", "20"] {
            assert_eq!(
                prefer_own_extension(
                    Authorised::Number(number.to_owned(), None),
                    &asked_number(number),
                    &directory()
                ),
                Ok(Authorised::Number(number.to_owned(), None)),
                "{number}"
            );
        }
    }

    #[test]
    fn an_extension_with_a_plus_is_no_extension() {
        assert_eq!(
            prefer_own_extension(
                Authorised::Number("+202".to_owned(), None),
                &asked_number("+202"),
                &directory()
            ),
            Ok(Authorised::Number("+202".to_owned(), None))
        );
    }

    #[test]
    fn a_destinations_own_number_is_never_read_as_an_extension() {
        // A destination the organisation set to a number is routed as written, even when the digits
        // happen to equal an extension: only a number the bot named is read against the extensions.
        assert_eq!(
            prefer_own_extension(
                Authorised::Number("202".to_owned(), None),
                &named("sales"),
                &directory()
            ),
            Ok(Authorised::Number("202".to_owned(), None))
        );
    }

    #[test]
    fn an_extension_on_do_not_disturb_refuses_the_transfer() {
        let refused = prefer_own_extension(
            Authorised::Number("203".to_owned(), None),
            &asked_number("203"),
            &directory(),
        )
        .expect_err("refused");
        assert_eq!(refused.code, "extension_unavailable");
    }

    #[test]
    fn an_emergency_number_is_never_read_as_an_extension() {
        let plan = siphon_pbx_flow::numbers::NumberPlan {
            country_code: "1".to_owned(),
            national_prefix: "1".to_owned(),
            international_prefix: "011".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 4,
        };
        let directory = directory()
            .with_extension("112", true)
            .with_number_plan(plan);
        assert_eq!(
            prefer_own_extension(
                Authorised::Number("112".to_owned(), None),
                &asked_number("112"),
                &directory
            ),
            Ok(Authorised::Number("112".to_owned(), None))
        );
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
            Ok(Authorised::Number("+15550199".to_owned(), None))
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
            Ok(Authorised::Number("+15550142".to_owned(), None))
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
            Ok(Authorised::Number("+15550142".to_owned(), None))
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
    fn a_refer_to_a_ring_of_several_is_refused_with_its_own_reason() {
        let refused = authorise(&named("desk"), TransferMode::Refer, &listed(), None, false)
            .expect_err("refused");
        assert_eq!(refused.code, "not_referable");
        // The control: the same ring, cold, rings all of them.
        assert!(authorise(&named("desk"), TransferMode::Cold, &listed(), None, false).is_ok());
    }

    #[test]
    fn a_queue_takes_a_cold_transfer_and_refuses_the_other_modes() {
        let queue = QueueId::from("11111111-1111-4111-8111-111111111111");
        assert_eq!(
            authorise(&named("line"), TransferMode::Cold, &listed(), None, false),
            Ok(Authorised::Queue(queue.clone(), None))
        );
        // A stored row that lists every mode is still cold only, so the check does not trust the row. The
        // control beside it: the same row, cold, is taken.
        let mut every_mode = listed();
        for destination in &mut every_mode {
            if destination.name.as_str() == "line" {
                destination.modes =
                    vec![TransferMode::Cold, TransferMode::Warm, TransferMode::Refer];
            }
        }
        for mode in [TransferMode::Warm, TransferMode::Refer] {
            let refused =
                authorise(&named("line"), mode, &every_mode, None, false).expect_err("refused");
            assert_eq!(refused.code, "mode_not_allowed", "{mode:?}");
            // And one that does not list the mode says the same.
            let refused =
                authorise(&named("line"), mode, &listed(), None, false).expect_err("refused");
            assert_eq!(refused.code, "mode_not_allowed", "{mode:?}");
        }
        assert_eq!(
            authorise(&named("line"), TransferMode::Cold, &every_mode, None, false),
            Ok(Authorised::Queue(queue, None))
        );
    }

    #[test]
    fn a_queue_destinations_breakout_key_goes_with_the_queue_and_none_stays_none() {
        let queue = QueueId::from("11111111-1111-4111-8111-111111111111");
        let mut with_a_key = listed();
        for destination in &mut with_a_key {
            if destination.name.as_str() == "line" {
                destination.breakout_key = Some('9');
            }
        }
        assert_eq!(
            authorise(&named("line"), TransferMode::Cold, &with_a_key, None, false),
            Ok(Authorised::Queue(queue.clone(), Some('9')))
        );
        // The control: the same queue with no key sends none.
        assert_eq!(
            authorise(&named("line"), TransferMode::Cold, &listed(), None, false),
            Ok(Authorised::Queue(queue, None))
        );
    }

    #[test]
    fn a_refer_names_an_extension_at_the_organisations_domain_and_a_number_as_tel() {
        assert_eq!(
            extension_uri(&ExtensionId::from("201"), "office.test"),
            "sip:201@office.test"
        );
        assert_eq!(tel_uri("+15550199"), "tel:+15550199");
    }

    #[test]
    fn a_destinations_caller_id_travels_with_its_number_and_a_named_number_has_none() {
        let mut sales = destination(
            "sales",
            TransferTarget::Number("+15550199".to_owned()),
            &[TransferMode::Cold],
        );
        sales.caller_id = Some(TransferCallerId::Withheld {});
        let listed = vec![sales];
        assert_eq!(
            authorise(
                &TransferAsked::Destination(TransferDestinationName::new("sales")),
                TransferMode::Cold,
                &listed,
                None,
                false
            ),
            Ok(Authorised::Number(
                "+15550199".to_owned(),
                Some(TransferCallerId::Withheld {})
            ))
        );
        // The control: a number the bot named itself is a destination of nobody's, so it has none.
        assert_eq!(
            authorise(
                &TransferAsked::Number("+15550199".to_owned()),
                TransferMode::Cold,
                &listed,
                None,
                true
            ),
            Ok(Authorised::Number("+15550199".to_owned(), None))
        );
    }

    #[test]
    fn a_chosen_caller_id_replaces_the_flows_and_a_withheld_caller_stays_withheld() {
        use siphon_pbx_flow::model::CallerId;
        let flow = || CallerId::Fixed {
            number: "+15550123".to_owned(),
        };
        let directory = directory();
        let chosen = |choice: Option<TransferCallerId>, withheld: bool| {
            presented_caller_id(choice.as_ref(), flow(), withheld, None, &directory)
        };
        assert_eq!(chosen(None, false), flow());
        assert_eq!(chosen(None, true), flow());
        assert_eq!(
            chosen(Some(TransferCallerId::Caller {}), false),
            CallerId::Caller
        );
        assert_eq!(
            chosen(Some(TransferCallerId::Caller {}), true),
            CallerId::Withheld
        );
        assert_eq!(
            chosen(
                Some(TransferCallerId::Number {
                    number: "+15550100".to_owned()
                }),
                true
            ),
            CallerId::Fixed {
                number: "+15550100".to_owned()
            }
        );
        assert_eq!(
            chosen(Some(TransferCallerId::Withheld {}), false),
            CallerId::Withheld
        );
    }
}
