//! A trunk's call limits, as a call meets them: refused on arrival over a trunk at its limit, a trunk at its
//! limit skipped on the way out, and the slots a call holds given back when it no longer uses them.
//!
//! The counting itself is `siphon_pbx_core::trunk_slots`, across every node; this is where a call takes and
//! gives back its slots.

use super::*;

/// How long a call keeps the slot it took on a trunk it goes out through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeldUntil {
    /// Until the dial ends: kept on the trunk that answers it, given back by every other.
    TheDialEnds,
    /// Until the call ends: a leg that goes on through the trunk once placed (a transfer out, a consult).
    TheCallEnds,
}

/// Which trunk a call came in over, as far as it was asked when the call arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InboundTrunk {
    /// Not asked yet: the call's record asks, once it is over (a call this PBX placed).
    Unasked,
    /// Asked as the call arrived: the trunk, or `None` for a call that came over none, or from a source no
    /// single trunk of the organisation owns.
    Asked(Option<siphon_pbx_core::TrunkId>),
}

/// The leg a call arrived on, for the flow's dial outs to read: the trunk it came in over and the number it was
/// placed to there, the lookup's E.164 where it matched one. `None` for a call that came in over no trunk of the
/// organisation, or whose trunk was not asked (a call this PBX placed).
pub(crate) fn inbound_leg(
    trunk: &InboundTrunk,
    routed_number: Option<&str>,
    dialled_number: Option<&str>,
) -> Option<siphon_pbx_flow::executor::InboundLeg> {
    let InboundTrunk::Asked(Some(trunk)) = trunk else {
        return None;
    };
    Some(siphon_pbx_flow::executor::InboundLeg {
        trunk: siphon_pbx_flow::ids::TrunkId::from(trunk.to_string()),
        // With neither known no number is owned, so a called-number caller ID falls back, as it should.
        called_number: routed_number
            .or(dialled_number)
            .unwrap_or_default()
            .to_owned(),
    })
}

/// What a call arriving over a trunk was answered by that trunk's limits.
pub(super) enum Arrival {
    /// It goes on into its flow, holding the trunk's slot when the trunk is limited.
    Through {
        trunk: InboundTrunk,
        slot: Option<crate::trunk_slots::HeldTrunk>,
    },
    /// Refused `503` before any flow runs, ending as this says: [`Ending::TrunkAtLimit`] for a trunk at a
    /// limit now, [`Ending::LookupFailed`] when which trunk it came in on, or that trunk's limits, could not
    /// be read, since whether a limit allows it cannot then be told.
    Refused(Ending),
}

/// Find the trunk a call from outside came in over and let it through that trunk's limits.
///
/// **Asked as the call arrives, once**, so a call over a full trunk is refused before its flow runs, and the
/// call's record names the trunk from this same answer rather than asking again. The trunk is the
/// organisation's own one at the source (`FlowResolver::inbound_trunk`), never any trunk at that address: two
/// organisations on one carrier are two pools of channels, and a call to one never counts against the other.
///
/// **A failure refuses the call** (logged at error level here): a limit is never exceeded on a guess. The
/// price, chosen deliberately, is that calls from outside are refused while the database is away, on a
/// trunk with no limit too, since which trunk it is cannot be read either.
pub(super) async fn admit_from_its_trunk(
    services: &Services,
    tenant: &TenantId,
    source: Option<std::net::IpAddr>,
    from_outside: bool,
    sip_call_id: &str,
) -> Arrival {
    let Some(source) = source.filter(|_| from_outside) else {
        return Arrival::Through {
            trunk: InboundTrunk::Asked(None),
            slot: None,
        };
    };
    let trunk = match services
        .resolver
        .inbound_trunk(tenant, source, services.clock.now())
        .await
    {
        Ok(trunk) => trunk.map(|trunk| trunk.id),
        Err(error) => {
            tracing::error!(
                sip_call_id,
                organisation = %tenant,
                %source,
                %error,
                "the trunk this call came in on could not be looked up, so its limits cannot be checked; refusing the call 503"
            );
            return Arrival::Refused(Ending::LookupFailed);
        }
    };
    let Some(trunk) = trunk else {
        return Arrival::Through {
            trunk: InboundTrunk::Asked(None),
            slot: None,
        };
    };
    let owner = siphon_pbx_core::trunk_slots::Owner {
        node: services.live_calls.node(),
        instance: services.live_calls.instance(),
    };
    match crate::trunk_slots::admit(
        &services.trunk_slots,
        owner,
        tenant,
        &trunk,
        siphon_pbx_core::trunk_slots::Direction::In,
        sip_call_id,
    )
    .await
    {
        Ok(crate::trunk_slots::Admission::Through(slot)) => Arrival::Through {
            trunk: InboundTrunk::Asked(Some(trunk)),
            slot,
        },
        Ok(crate::trunk_slots::Admission::Refused(reached)) => {
            tracing::info!(
                sip_call_id,
                organisation = %tenant,
                trunk = trunk.as_str(),
                %reached,
                "the call came in over a trunk at its limit; refusing it 503"
            );
            Arrival::Refused(Ending::TrunkAtLimit)
        }
        Err(error) => {
            tracing::error!(
                sip_call_id,
                trunk = trunk.as_str(),
                %error,
                "the trunk's call limits could not be checked; refusing the call 503"
            );
            Arrival::Refused(Ending::LookupFailed)
        }
    }
}

impl Calling<'_> {
    /// The leg this call arrived on, for a dial out placed on its behalf to read: see [`inbound_leg`].
    pub(super) fn inbound_leg(&self) -> Option<siphon_pbx_flow::executor::InboundLeg> {
        inbound_leg(
            &self.inbound_trunk,
            self.call_facts.routed_number.as_deref(),
            self.call_facts.called_number.as_deref(),
        )
    }

    /// Ask `trunk`'s limits to let a call out of this one through it. `true` when it may go, holding the
    /// trunk's slot when the trunk is limited, for as long as `until` says; `false` when a limit refuses it
    /// now, or when the limits cannot be read, so the trunk is skipped as one that cannot take the call: see
    /// [`admit_from_its_trunk`] for why a limit that cannot be checked refuses.
    pub(super) async fn may_go_out_through(
        &mut self,
        services: &Services,
        tenant: &TenantId,
        trunk: &TrunkId,
        until: HeldUntil,
    ) -> bool {
        let owner = siphon_pbx_core::trunk_slots::Owner {
            node: services.live_calls.node(),
            instance: services.live_calls.instance(),
        };
        match crate::trunk_slots::admit(
            &services.trunk_slots,
            owner,
            tenant,
            &siphon_pbx_core::TrunkId::new(trunk.as_str()),
            siphon_pbx_core::trunk_slots::Direction::Out,
            self.sip_call_id,
        )
        .await
        {
            Ok(crate::trunk_slots::Admission::Through(slot)) => {
                match until {
                    HeldUntil::TheDialEnds => self.dial_out_slots.extend(slot),
                    HeldUntil::TheCallEnds => self.trunk_slots.extend(slot),
                }
                true
            }
            Ok(crate::trunk_slots::Admission::Refused(reached)) => {
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    trunk = trunk.as_str(),
                    %reached,
                    "the trunk is at its limit; skipping it"
                );
                false
            }
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    trunk = trunk.as_str(),
                    %error,
                    "the trunk's call limits could not be checked; skipping it"
                );
                false
            }
        }
    }

    /// The dial out under way ended: answered through one of its trunks, or not at all. The answering trunk's
    /// slot is kept until the call ends and every other is given back; when the answering trunk cannot be
    /// told, every slot is kept, so the count errs high and never lets a carrier past its limit.
    ///
    /// Given back by dropping, which spawns the release: this runs where a flow event is chosen, which does
    /// not wait.
    pub(super) fn settle_the_dial_out_slots(&mut self, answered: bool) {
        if self.dial_out_slots.is_empty() {
            return;
        }
        let slots = std::mem::take(&mut self.dial_out_slots);
        if !answered {
            drop(slots);
            return;
        }
        let Some(carrying) = self
            .legs
            .answered_target()
            .and_then(|target| self.trunk_by_uri.get(target))
        else {
            self.trunk_slots.extend(slots);
            return;
        };
        let (kept, released): (Vec<_>, Vec<_>) = slots
            .into_iter()
            .partition(|held| held.trunk().as_str() == carrying);
        self.trunk_slots.extend(kept);
        drop(released);
    }

    /// Give back every trunk slot the call holds, awaited: the call is over.
    pub(super) async fn release_the_trunks(&mut self) {
        for held in std::mem::take(&mut self.dial_out_slots)
            .into_iter()
            .chain(std::mem::take(&mut self.trunk_slots))
        {
            held.release().await;
        }
    }
}
