//! Serving another siphon-pbx node's signed hop: ringing a phone registered on this node for a call that
//! node owns, or placing a call out through a trunk this node registers.
//!
//! **There is no flow here, and that is the point.** The calling node resolved the number, ran its flow,
//! chose to ring an extension, found that one of its phones is registered here, and placed a leg to this
//! node's siphon-sip carrying a signed `X-Siphon-Cluster` header ([`siphon_pbx_core::cluster_hop`]). All
//! that is left for this node is the one thing only it can do: ring that phone from its own registrar,
//! over the connection the phone registered on, and report the outcome back on the leg it came in on.
//!
//! - **One connecting dial of `{aor}`**, anchored under the phone profile, with the caller shown exactly
//!   as the calling node presented it. Its outcome is relayed as a final response: a busy phone as `486`,
//!   one that did not answer as `480`, anything else as the code the phone gave. Every hop is answered.
//! - **Never forwarded.** The dial's only target is the address-of-record the hop's signature covers,
//!   resolved against this node's registrar alone: nothing here asks where else the extension might be
//!   registered, so a hop cannot be passed on to a third node, nor back to the one that sent it.
//! - **No call record of this node's own.** The calling node owns the call and writes its record and its
//!   flow's trace. What this node adds is its leg to the phone, appended to that record with this node's id
//!   on it, so the record names the phone that took the call and the Call-ID its traffic is filed under.
//! - **A call out through a trunk this node owns is one leg through this node's own siphon-sip**, for a
//!   carrier that accepts a call only from the address that registered (`trunks.outbound_via_owner`). The
//!   leg is built by the same `outbound_leg` a call out placed here is, from this node's own route to the
//!   trunk and from the number and caller-ID decision the calling node's flow made and signed into the hop,
//!   so the carrier sees what it would have seen had the call been placed here. Its final response is
//!   relayed back the same way, the carrier's own code included, so the calling node's hunt moves on to its
//!   next trunk. A hop for a trunk this node does not own now, or one the organisation it names does not
//!   have, is answered `503` and counted with the refused hops: it is a node's, so answering tells nobody
//!   anything, and leaving it unanswered would hold the calling node's hunt for the whole INVITE timeout.
//! - **A transfer the remote phone asks for is the owning node's to judge and carry out.** Its REFER reaches
//!   this node's controller, which holds no flow and no directory for the call, and carrying it out here would
//!   transfer a call this node does not own. So this node accepts the REFER to report on later (`202` and the
//!   first NOTIFY, which buys the time past siphon-sip's three-second decision deadline), asks the node that
//!   sent the hop ([`siphon_pbx_core::transfer_relay`]) which judges it exactly as it judges a phone of its
//!   own and replaces its leg to this phone with the target, and reports what that node answered on the
//!   REFER's subscription. A node that does not answer in time, or has no such call, is reported with this
//!   node's own phrase ([`TRANSFER_OWNER_SILENT`], [`TRANSFER_OWNER_GONE`]). When the transfer lands the owner
//!   releases this phone's leg, so the subscription ends with the phone's own BYE.
//! - **A REFER from a call-out hop is still refused, out loud** ([`TRANSFER_FROM_A_HOP`]): the far end of a
//!   trunk is a carrier, and a carrier asking this PBX to place a call is what the outbound gate refuses.

use std::time::Duration;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::calls::{LegEnd, LegRecord};
use siphon_pbx_core::instances::NodeId;
use tokio::sync::mpsc;

use crate::actor::{CallInput, CallSummary, Ending, Handover, Services};
use crate::control::{
    CallControl, CallerOrigin, PresentedCaller, RingTarget, VerbError, WhenAnswered,
};
use crate::resolve::{HopCallOut, HopVerdict};

/// How long this node rings the phone for a hop at most. The calling node owns the ring's timeout and
/// CANCELs the leg when it gives up, so this only bounds a hop whose calling node went away mid-ring.
const HOP_RING_TIMEOUT_MS: u64 = 300_000;

/// How long to keep trying to add this node's leg to the calling node's record, which that node writes when
/// its side of the call ends — a moment after this side can.
const APPEND_ATTEMPTS: u32 = 15;
const APPEND_INTERVAL: Duration = Duration::from_secs(2);

/// The answer to a REFER the far end of a call-out hop sends: the same status and phrase a transfer this
/// release cannot carry out gets (`transfer::Refusal::Unserved`).
pub const TRANSFER_FROM_A_HOP: (u16, &str) = (603, "Transfer Not Available");

/// What the phone is told when the node that owns the call could not be asked, or did not answer in time.
pub const TRANSFER_OWNER_SILENT: (u16, &str) = (503, "Call Owner Not Answering");

/// What the phone is told when the node that owns the call holds no call with the leg this node rang the phone
/// on: the call is over, or it moved.
pub const TRANSFER_OWNER_GONE: (u16, &str) = (481, "Call Owner Has No Such Call");

/// How many seconds this node gives itself to report on a transfer it accepted: the owner's own deadline for
/// the target to answer, and room for the answer to come back. siphon-sip allows up to 180.
const TRANSFER_REPORT_SECS: u32 = 70;

/// How long this node waits for the owner's answer before telling the phone it did not come: inside
/// [`TRANSFER_REPORT_SECS`], so the report is always this node's to make and siphon-sip's `503` is never the one
/// the phone reads.
const TRANSFER_ASK_DEADLINE: Duration = Duration::from_secs(60);

/// Serve the call carrying `header`: refuse it if it is not a node's; if it is, ring the phone it names, or
/// place the call out it names through a trunk this node owns.
pub async fn serve(
    header: &str,
    handover: &Handover,
    control: &dyn CallControl,
    mut mailbox: mpsc::Receiver<CallInput>,
    services: &Services,
) -> CallSummary {
    let sip_call_id = handover.sip_call_id.as_str();
    let source = handover.call.source();
    let verdict = tokio::select! {
        biased;
        input = mailbox.recv() => {
            tracing::info!(sip_call_id, ?input, "another node's hop ended before it was checked");
            return summary(Ending::EndedBeforeFlow, None);
        }
        verdict = services.resolver.classify_hop(header, source, services.clock.now()) => verdict,
    };
    let (aor, browser_only, tenant, from, contact_host) = match verdict {
        Ok(HopVerdict::Ring {
            aor,
            browser_only,
            tenant,
            from,
            contact_host,
        }) => (aor, browser_only, tenant, from, contact_host),
        Ok(HopVerdict::CallOut(placing)) => {
            return call_out(*placing, handover, control, mailbox, services).await;
        }
        Ok(HopVerdict::Declined { reason }) => {
            tracing::warn!(
                sip_call_id,
                source = ?handover.call.source_address,
                reason,
                "another node's hop asks for a call out this node cannot place; refusing it 503"
            );
            return reject(control, sip_call_id, 503, Ending::ClusterHopRefused).await;
        }
        Ok(HopVerdict::Refused { reason }) => {
            // Every one is counted; the warning names the source so a forger can be found.
            tracing::warn!(
                sip_call_id,
                source = ?handover.call.source_address,
                reason,
                "a call carrying a hop header is not another node's; dropping it without an answer"
            );
            let mut dropped = crate::actor::abandon(control, sip_call_id).await;
            dropped.ending = Ending::ClusterHopRefused;
            return dropped;
        }
        Err(error) => {
            // Nothing says whether this is a node's, so it is answered rather than left: a node's dial moves
            // on, and a stranger learns nothing a 500 does not already say.
            tracing::error!(sip_call_id, %error, "another node's hop could not be checked; refusing it 500");
            return reject(control, sip_call_id, 500, Ending::ClusterHop).await;
        }
    };
    if tenant.is_none() {
        tracing::warn!(
            sip_call_id,
            aor,
            "no organisation has the domain of the address another node's hop rings; the phone is rung and its \
             leg is not claimed, so the organisation will not see that leg's SIP"
        );
    }
    tracing::info!(sip_call_id, %from, aor, "ringing a phone registered here for another node's call");
    if let Some(host) = contact_host {
        control.caller_reaches_us_at(host);
    }
    let presented = (!handover.call.caller_uri.is_empty()).then(|| PresentedCaller {
        uri: handover.call.caller_uri.clone(),
        display: handover.call.caller_name.clone(),
    });
    // The one target the hop's signature covers. Never a binding found any other way: that is what keeps a
    // hop from being forwarded on. Only how it is offered media is read from what is registered here, as a
    // ring this node starts reads it, so a browser is not offered a desk phone's SDES-SRTP.
    let targets = vec![RingTarget::registered_here(aor.clone(), browser_only)];
    match control
        .dial(
            targets,
            HOP_RING_TIMEOUT_MS,
            Vec::new(),
            presented,
            WhenAnswered::ConnectTheWaitingCaller,
            // The calling node's engine signals the address its media really leaves, and it is a known peer:
            // its leg takes the profile that never latches it.
            CallerOrigin::ClusterNode,
        )
        .await
    {
        Ok(()) => {}
        Err(VerbError::Gone) => return summary(Ending::EndedBeforeFlow, None),
        Err(VerbError::TargetNotFound(message)) => {
            tracing::info!(
                sip_call_id,
                aor,
                message,
                "the phone a hop named is no longer registered here"
            );
            return reject(control, sip_call_id, 480, Ending::ClusterHop).await;
        }
        Err(error) => {
            tracing::error!(sip_call_id, aor, %error, "the phone a hop named could not be rung");
            return reject(control, sip_call_id, 500, Ending::ClusterHop).await;
        }
    }
    let extension = siphon_pbx_core::registrations::parse_aor(&aor).map(|(number, _)| number);
    follow(
        sip_call_id,
        extension,
        tenant.as_ref(),
        Some(&from),
        control,
        mailbox,
        services,
    )
    .await
}

/// Place the one leg a trunk hop asks for, through this node's own siphon-sip, and relay its outcome.
async fn call_out(
    placing: HopCallOut,
    handover: &Handover,
    control: &dyn CallControl,
    mailbox: mpsc::Receiver<CallInput>,
    services: &Services,
) -> CallSummary {
    let sip_call_id = handover.sip_call_id.as_str();
    let HopCallOut {
        tenant,
        route,
        call,
        from,
        contact_host,
    } = placing;
    // Unknown, the leg names the presented number at the carrier, as a call out placed here would.
    let local_domain = match services.resolver.sip_domain(&tenant).await {
        Ok(domain) => domain,
        Err(error) => {
            tracing::warn!(
                sip_call_id,
                %error,
                "the organisation's SIP domain could not be read; a call out for another node will name \
                 its number at the carrier instead"
            );
            None
        }
    };
    let caller_id = crate::actor::caller_id_of(&call);
    // The caller's own number is not needed: the calling node settled the presented number already, and
    // signed it.
    let mut leg = match crate::actor::outbound_leg(
        // Placed for another node's call, which refused a WhatsApp one before it signed this hop.
        CallerOrigin::Elsewhere,
        &call.number,
        route,
        &caller_id,
        "",
        local_domain.as_deref(),
    ) {
        Ok(leg) => leg,
        Err(reason) => {
            // Cannot happen for a route this node reaches itself; answered all the same.
            tracing::error!(
                sip_call_id,
                reason,
                "a call out for another node could not be built"
            );
            return reject(control, sip_call_id, 500, Ending::ClusterHop).await;
        }
    };
    // A diverted call's history rides the hop as the calling node wrote it for this trunk's carrier.
    let diverted = &handover.call.diverted;
    for (name, values) in [
        ("History-Info", &diverted.history_info),
        ("Diversion", &diverted.diversion),
    ] {
        if !values.is_empty() {
            leg.headers.push((name.to_owned(), values.join(", ")));
        }
    }
    tracing::info!(
        sip_call_id,
        %from,
        trunk = call.trunk,
        "placing a call out through a trunk this node registers, for another node's call"
    );
    if let Some(host) = contact_host {
        control.caller_reaches_us_at(host);
    }
    match control
        .dial_out(
            vec![leg],
            // The calling node's engine signals the address its media really leaves, and it is a known peer:
            // its leg takes the profile that never latches it.
            CallerOrigin::ClusterNode,
            HOP_RING_TIMEOUT_MS,
            WhenAnswered::ConnectTheWaitingCaller,
        )
        .await
    {
        Ok(()) => {}
        Err(VerbError::Gone) => return summary(Ending::EndedBeforeFlow, None),
        Err(error) => {
            tracing::warn!(sip_call_id, %error, "a call out for another node could not be placed");
            return reject(control, sip_call_id, 503, Ending::ClusterHop).await;
        }
    }
    follow(
        sip_call_id,
        None,
        Some(&tenant),
        None,
        control,
        mailbox,
        services,
    )
    .await
}

/// Follow the one dial a hop placed to its end, relaying its outcome as the hop's final response and
/// keeping its legs on the calling node's record. `extension` is the phone's, for a ring.
///
/// `owner` is the node that sent a ring's hop, which a transfer the phone asks for is asked of; `None` for a
/// call out, whose far end is a carrier.
///
/// `claim_for` is the organisation the hop's call belongs to (named by a call out, read from the address a
/// ring rings): each leg placed is claimed for it as it is created, so the organisation reads that exchange
/// next to the call that asked for it (a claim only reaches back a minute). `None` claims nothing.
async fn follow(
    sip_call_id: &str,
    extension: Option<String>,
    claim_for: Option<&TenantId>,
    owner: Option<&NodeId>,
    control: &dyn CallControl,
    mut mailbox: mpsc::Receiver<CallInput>,
    services: &Services,
) -> CallSummary {
    let mut legs = crate::legs::Legs::default();
    let mut final_code = None;
    loop {
        let Some(input) = mailbox.recv().await else {
            break;
        };
        match input {
            CallInput::Ended { reason, .. } => {
                tracing::debug!(sip_call_id, reason, "another node's hop ended");
                break;
            }
            CallInput::Branch(branch) => {
                let at = services.clock.now();
                match branch.ended {
                    None => {
                        if let Some(tenant) = claim_for
                            && let Err(error) = services
                                .history
                                .claim(tenant, &branch.sip_call_id, at)
                                .await
                        {
                            tracing::error!(
                                sip_call_id,
                                leg = branch.sip_call_id,
                                %error,
                                "cannot claim a leg's capture; the call detail will not show that leg's traffic"
                            );
                        }
                        legs.created(LegRecord {
                            leg_id: branch.leg_id,
                            sip_call_id: branch.sip_call_id,
                            target: branch.target,
                            aor: branch.aor,
                            extension_number: extension.clone(),
                            started_at: at,
                            ended: None,
                            kind: siphon_pbx_core::calls::LegKind::Branch,
                            presented_caller: None,
                        });
                    }
                    Some(ended) => {
                        legs.ended(
                            &branch.leg_id,
                            LegEnd {
                                outcome: ended.outcome,
                                code: ended.code,
                                reason: ended.reason,
                                at,
                            },
                        );
                    }
                }
            }
            CallInput::RingAnswered => final_code = Some(200),
            CallInput::RingBusy => {
                final_code = Some(486);
                send(control, sip_call_id, 486).await;
                // Answered: the call is over on this node, whatever siphon-sip says about it next.
                break;
            }
            CallInput::RingNoAnswer => {
                final_code = Some(480);
                send(control, sip_call_id, 480).await;
                // Answered: the call is over on this node, whatever siphon-sip says about it next.
                break;
            }
            CallInput::RingUnavailable { code } => {
                let code = code
                    .filter(|code| (400..=699).contains(code))
                    .unwrap_or(480);
                final_code = Some(code);
                send(control, sip_call_id, code).await;
                // Answered: the call is over on this node, whatever siphon-sip says about it next.
                break;
            }
            CallInput::TransferRequested(requested) => {
                match (owner, requested.leg) {
                    // The phone this node rang asked: the node that owns the call judges and carries it out.
                    (Some(owner), crate::transfer::ReferrerLeg::Dialled) => {
                        if let Relayed::CallEnded = relay_a_transfer(
                            sip_call_id,
                            owner,
                            requested,
                            control,
                            &mut mailbox,
                            services,
                        )
                        .await
                        {
                            break;
                        }
                    }
                    _ => {
                        let (code, reason) = TRANSFER_FROM_A_HOP;
                        tracing::warn!(
                            sip_call_id,
                            refer_to = requested.refer_to,
                            "the far end of a call out for another node asked to transfer it, or the node's \
                             own side did; neither is a phone that may, so the transfer is refused"
                        );
                        if let Err(error) = control.reject_refer(code, reason).await {
                            tracing::info!(sip_call_id, %error, "the transfer refusal did not go through");
                        }
                    }
                }
            }
            other => tracing::debug!(sip_call_id, ?other, "nothing for a hop to do with this"),
        }
    }
    keep_legs(services, sip_call_id, legs.take()).await;
    summary(Ending::ClusterHop, final_code)
}

/// Whether the call is still up after a transfer was relayed.
enum Relayed {
    /// The REFER was answered or reported on, and the call goes on.
    Reported,
    /// The call ended while the owner was being asked, which is how a transfer that landed looks from here:
    /// the owner released this phone's leg. There is nothing left to report on.
    CallEnded,
}

/// Ask the node that owns the call to judge and carry out the transfer the phone asked for, and report what
/// it answered to the phone on the REFER's own subscription.
///
/// **Every REFER is answered.** The REFER is accepted to report on later first, because the owner's answer
/// outlasts siphon-sip's decision deadline (a target has to ring); an acceptance that did not go through
/// declines it with this node's own phrase instead. Whatever comes back, including the owner not answering or
/// holding no such call, ends in a report. While waiting, the call's own mailbox is still read, so a call that
/// ends is noticed at once.
async fn relay_a_transfer(
    sip_call_id: &str,
    owner: &NodeId,
    requested: crate::transfer::Requested,
    control: &dyn CallControl,
    mailbox: &mut mpsc::Receiver<CallInput>,
    services: &Services,
) -> Relayed {
    if let Err(error) = control
        .accept_refer_to_report_later(TRANSFER_REPORT_SECS)
        .await
    {
        // Nothing is pending to answer any more, or siphon-sip would not take it: decline what can be.
        tracing::warn!(
            sip_call_id,
            %owner,
            %error,
            "a phone rung for another node's call asked to transfer it, and its REFER could not be accepted \
             to report on later"
        );
        let (code, reason) = TRANSFER_OWNER_SILENT;
        if let Err(error) = control.reject_refer(code, reason).await {
            tracing::info!(sip_call_id, %error, "the transfer refusal did not go through");
        }
        return Relayed::Reported;
    }
    tracing::info!(
        sip_call_id,
        %owner,
        refer_to = requested.refer_to,
        "a phone rung for another node's call asked to transfer it; asking the node that owns the call"
    );
    let ask = siphon_pbx_core::transfer_relay::TransferAsk {
        leg: sip_call_id.to_owned(),
        refer_to: requested.refer_to,
        attended: requested.attended,
        from_tag: requested.from_tag,
    };
    let relaying = services.transfer_relay.relay(owner, ask);
    tokio::pin!(relaying);
    let deadline = tokio::time::sleep(TRANSFER_ASK_DEADLINE);
    tokio::pin!(deadline);
    let answer = loop {
        tokio::select! {
            // The owner's answer first: a call that ended in the same moment the owner answered is told
            // what the owner said, and finds its leg gone when it is reported.
            biased;
            answer = &mut relaying => break answer,
            () = &mut deadline => break Err(siphon_pbx_core::transfer_relay::RelayError::Unreachable(
                "no answer inside the deadline".to_owned(),
            )),
            input = mailbox.recv() => match input {
                None | Some(CallInput::Ended { .. }) => {
                    tracing::info!(
                        sip_call_id,
                        %owner,
                        "the call ended while the node that owns it was being asked about a transfer"
                    );
                    return Relayed::CallEnded;
                }
                Some(other) => tracing::debug!(sip_call_id, ?other, "nothing for a hop to do with this"),
            },
        }
    };
    let (code, reason) = match answer {
        Ok(siphon_pbx_core::transfer_relay::TransferAnswer::Carried) => (200, "OK".to_owned()),
        Ok(siphon_pbx_core::transfer_relay::TransferAnswer::Declined { code, reason }) => (
            if (300..=699).contains(&code) {
                code
            } else {
                603
            },
            reason,
        ),
        Err(siphon_pbx_core::transfer_relay::RelayError::NoSuchCall) => {
            let (code, reason) = TRANSFER_OWNER_GONE;
            (code, reason.to_owned())
        }
        Err(siphon_pbx_core::transfer_relay::RelayError::Unreachable(reason)) => {
            tracing::warn!(
                sip_call_id,
                %owner,
                reason,
                "the node that owns a call did not answer about a transfer; telling the phone so"
            );
            let (code, reason) = TRANSFER_OWNER_SILENT;
            (code, reason.to_owned())
        }
    };
    // Before the phone's leg is released, which the owner does once the target has answered: the report
    // travels on that leg's dialog, so a leg already gone is the transfer having landed.
    if let Err(error) = control.complete_refer(code, reason).await {
        tracing::debug!(sip_call_id, code, %error, "the phone's leg was gone before the transfer was reported");
    }
    Relayed::Reported
}

/// Add this node's legs to the calling node's record: now if it is written, else from a task of its own
/// that keeps trying for a while, so the call's end is not held up by the other node's.
async fn keep_legs(services: &Services, sip_call_id: &str, legs: Vec<LegRecord>) {
    if legs.is_empty() {
        return;
    }
    match services.history.append_hop_legs(sip_call_id, &legs).await {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => {
            tracing::error!(sip_call_id, %error, "this node's leg of another node's call could not be kept");
            return;
        }
    }
    let history = std::sync::Arc::clone(&services.history);
    let sip_call_id = sip_call_id.to_owned();
    tokio::spawn(async move {
        for _ in 0..APPEND_ATTEMPTS {
            tokio::time::sleep(APPEND_INTERVAL).await;
            match history.append_hop_legs(&sip_call_id, &legs).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => {
                    tracing::error!(sip_call_id, %error, "this node's leg of another node's call could not be kept");
                    return;
                }
            }
        }
        tracing::warn!(
            sip_call_id,
            "the calling node never wrote the record this node's leg belongs to; the leg is not kept"
        );
    });
}

async fn reject(
    control: &dyn CallControl,
    sip_call_id: &str,
    code: u16,
    ending: Ending,
) -> CallSummary {
    send(control, sip_call_id, code).await;
    summary(ending, Some(code))
}

async fn send(control: &dyn CallControl, sip_call_id: &str, code: u16) {
    match control.reject(code, phrase(code)).await {
        Ok(()) | Err(VerbError::Gone) => {}
        Err(error) => {
            tracing::warn!(sip_call_id, code, %error, "a hop's final response did not go through")
        }
    }
}

fn summary(ending: Ending, final_code: Option<u16>) -> CallSummary {
    CallSummary {
        ending,
        final_code,
        unsupported: Vec::new(),
    }
}

/// The reason phrase for a final response relayed back on a hop (RFC 3261 §21). The calling node relays
/// the code; the phrase only has to be honest.
fn phrase(code: u16) -> &'static str {
    match code {
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        480 => "Temporarily Unavailable",
        486 => "Busy Here",
        487 => "Request Terminated",
        488 => "Not Acceptable Here",
        500 => "Server Internal Error",
        503 => "Service Unavailable",
        600 => "Busy Everywhere",
        603 => "Decline",
        _ => "Call Failed",
    }
}
