//! Serving another siphon-pbx node's signed hop: ringing a phone registered on this node for a call that
//! node owns.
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
//! - **A transfer the remote phone asks for is refused, out loud.** Its REFER reaches this node's
//!   controller, which holds no flow and no directory for the call, and carrying it out here would
//!   transfer a call this node does not own. It is declined at once rather than left to siphon-sip's
//!   three-second deadline.

use std::time::Duration;

use siphon_pbx_core::calls::{LegEnd, LegRecord};
use tokio::sync::mpsc;

use crate::actor::{CallInput, CallSummary, Ending, Handover, Services};
use crate::control::{
    CallControl, CallerOrigin, PresentedCaller, RingTarget, VerbError, WhenAnswered,
};
use crate::resolve::HopVerdict;

/// How long this node rings the phone for a hop at most. The calling node owns the ring's timeout and
/// CANCELs the leg when it gives up, so this only bounds a hop whose calling node went away mid-ring.
const HOP_RING_TIMEOUT_MS: u64 = 300_000;

/// How long to keep trying to add this node's leg to the calling node's record, which that node writes when
/// its side of the call ends — a moment after this side can.
const APPEND_ATTEMPTS: u32 = 15;
const APPEND_INTERVAL: Duration = Duration::from_secs(2);

/// The answer to a REFER a phone rung for another node's hop sends: the same status and phrase a transfer
/// this release cannot carry out gets (`transfer::Refusal::Unserved`).
pub const TRANSFER_FROM_A_HOP: (u16, &str) = (603, "Transfer Not Available");

/// Serve the call carrying `header`: refuse it if it is not a node's, ring the phone it names if it is.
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
    let (aor, from, contact_host) = match verdict {
        Ok(HopVerdict::Ring {
            aor,
            from,
            contact_host,
        }) => (aor, from, contact_host),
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
    tracing::info!(sip_call_id, %from, aor, "ringing a phone registered here for another node's call");
    if let Some(host) = contact_host {
        control.caller_reaches_us_at(host);
    }
    let presented = (!handover.call.caller_uri.is_empty()).then(|| PresentedCaller {
        uri: handover.call.caller_uri.clone(),
        display: handover.call.caller_name.clone(),
    });
    // The one target the hop's signature covers. Never a binding found any other way: that is what keeps a
    // hop from being forwarded on.
    let targets = vec![RingTarget::Aor(aor.clone())];
    match control
        .dial(
            targets,
            HOP_RING_TIMEOUT_MS,
            Vec::new(),
            presented,
            WhenAnswered::ConnectTheWaitingCaller,
            // The calling node's engine signals the address its media really leaves.
            CallerOrigin::Elsewhere,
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
    let mut legs = crate::legs::Legs::default();
    let mut final_code = None;
    loop {
        let Some(input) = mailbox.recv().await else {
            break;
        };
        match input {
            CallInput::Ended { reason } => {
                tracing::debug!(sip_call_id, reason, "another node's hop ended");
                break;
            }
            CallInput::Branch(branch) => {
                let at = services.clock.now();
                match branch.ended {
                    None => legs.created(LegRecord {
                        leg_id: branch.leg_id,
                        sip_call_id: branch.sip_call_id,
                        target: branch.target,
                        aor: branch.aor,
                        extension_number: extension.clone(),
                        started_at: at,
                        ended: None,
                    }),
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
                let (code, reason) = TRANSFER_FROM_A_HOP;
                tracing::warn!(
                    sip_call_id,
                    refer_to = requested.refer_to,
                    "a phone rung for another node's call asked to transfer it; the call is that node's, \
                     whose flow and directory this node does not hold, so the transfer is refused"
                );
                if let Err(error) = control.reject_refer(code, reason).await {
                    tracing::info!(sip_call_id, %error, "the transfer refusal did not go through");
                }
            }
            other => tracing::debug!(sip_call_id, ?other, "nothing for a hop to do with this"),
        }
    }
    keep_legs(services, sip_call_id, legs.take()).await;
    summary(Ending::ClusterHop, final_code)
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
