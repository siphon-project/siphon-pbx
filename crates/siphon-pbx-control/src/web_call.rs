//! A browser calling in on a web-call token, over WebSocket, without registering.
//!
//! **The token is the whole of the caller's standing.** A call that presents one (`X-Siphon-Web-Call-Token`,
//! read only off an INVITE that arrived over WebSocket: [`crate::incoming`]) is never routed by the number it
//! dials: the token names the flow, or the number whose flow it is, and what the INVITE says about who is
//! calling is the browser's own word and counts for nothing. The call is the organisation's flow run as
//! [`CallerOrigin::WebCall`]: a browser's media, and none of the entitlements of a registered phone.
//!
//! Spending the token and refusing the call are one decision, and a refusal spends nothing
//! ([`siphon_pbx_core::web_calls`]). The answers:
//!
//! | what | answer |
//! |---|---|
//! | no such token | dropped, no answer |
//! | already used, past its lifetime, another organisation's domain | `403` |
//! | the organisation is disabled, or its or the deployment's address rules refuse the browser | `403` |
//! | the organisation has as many web calls up as it may | `486` |
//! | the flow it names has no published version | `480` |
//! | the flow it names no longer exists | `404` |
//! | the database failed | `503` |
//!
//! Every one is counted on `siphon_pbx_web_calls_refused_total{reason}`. The token is released when the call's
//! actor ends, whatever way it ends, and a release that fails is retried ([`RELEASE_BACKOFF`]).

use std::time::Duration;

use siphon_pbx_core::live_calls::WebCallRefusal;
use tokio::sync::mpsc;

use crate::actor::{CallInput, CallSummary, Ending, Flight, Handover, Services};
use crate::control::{CallControl, CallerOrigin};
use crate::resolve::{Resolution, WebCallVerdict};

/// The SIP answer a refusal is met with: the code and its reason phrase, or `None` for a call that is
/// dropped without one.
pub(crate) fn answer_for(reason: WebCallRefusal) -> Option<(u16, &'static str)> {
    match reason {
        WebCallRefusal::Unknown => None,
        WebCallRefusal::Used
        | WebCallRefusal::Expired
        | WebCallRefusal::WrongOrganisation
        | WebCallRefusal::OrganisationDisabled
        | WebCallRefusal::AccessRefused
        | WebCallRefusal::GeoRefused => Some((403, "Forbidden")),
        WebCallRefusal::OverLimit => Some((486, "Busy Here")),
        WebCallRefusal::Unpublished => Some((480, "Temporarily Unavailable")),
        WebCallRefusal::FlowDeleted => Some((404, "Not Found")),
        WebCallRefusal::Failed => Some((503, "Service Unavailable")),
    }
}

/// Which reason a gate's refusal is counted under. Only the three gates can be `Gated`, and anything else
/// reads as a failure, which answers 503 rather than letting a call through.
fn reason_of_gate(gate: &Resolution) -> WebCallRefusal {
    match gate {
        Resolution::OrganisationDisabled { .. } => WebCallRefusal::OrganisationDisabled,
        Resolution::AccessRefused { .. } => WebCallRefusal::AccessRefused,
        Resolution::GeoRefused { .. } => WebCallRefusal::GeoRefused,
        _ => WebCallRefusal::Failed,
    }
}

/// The waits between the attempts to release a token when its call ends: three attempts over four seconds.
pub const RELEASE_BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

/// Run `attempt` until it succeeds, waiting `backoff[n]` after the `n`th failure: `backoff.len() + 1`
/// attempts in all. `Ok` carries the attempts it took; `Err` carries the last error and the attempts made.
/// A failure that is retried is logged with the call's context at `warn`, so a transient fault leaves a trace
/// without being an error; the caller logs the final one.
pub async fn release_with_retry<F, Fut>(
    mut attempt: F,
    backoff: &[Duration],
    sip_call_id: &str,
    web_call_id: &str,
) -> Result<u32, (siphon_pbx_core::Error, u32)>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), siphon_pbx_core::Error>>,
{
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        match attempt().await {
            Ok(()) => return Ok(attempts),
            Err(error) => {
                let Some(wait) = usize::try_from(attempts - 1)
                    .ok()
                    .and_then(|index| backoff.get(index))
                else {
                    return Err((error, attempts));
                };
                tracing::warn!(
                    sip_call_id,
                    web_call = web_call_id,
                    attempts,
                    %error,
                    "a web call's token could not be released; trying again"
                );
                tokio::time::sleep(*wait).await;
            }
        }
    }
}

/// Serve the call presenting `token`: spend it into the flow it names and run that flow, or refuse the call.
/// Every call is answered, or dropped on purpose, and a token spent is released when this returns.
pub async fn serve(
    token: &str,
    mut handover: Handover,
    control: &dyn CallControl,
    mailbox: mpsc::Receiver<CallInput>,
    inputs: mpsc::Sender<CallInput>,
    services: &Services,
) -> CallSummary {
    let sip_call_id = handover.sip_call_id.clone();
    let started_at = services.clock.now();
    let dialled = handover.call.dialled_number.clone().unwrap_or_default();
    // Not raced against the mailbox: a verdict that spends the token must be seen through to the release
    // below, and a caller's CANCEL waits in the mailbox for the flow, which reads it as it does for any call.
    let verdict = services
        .resolver
        .web_call(
            token,
            handover.call.dialled_domain.as_deref(),
            &dialled,
            handover.call.source(),
            services.live_calls.node(),
            services.live_calls.instance(),
            &sip_call_id,
            started_at,
        )
        .await;
    let admitted = match verdict {
        Ok(WebCallVerdict::Admitted(admitted)) => *admitted,
        Ok(WebCallVerdict::Refused(reason)) => {
            return refused(control, &sip_call_id, reason, &handover).await;
        }
        Ok(WebCallVerdict::Gated(gate)) => {
            return refused(control, &sip_call_id, reason_of_gate(&gate), &handover).await;
        }
        Err(error) => {
            tracing::error!(
                sip_call_id,
                source = ?handover.call.source_address,
                %error,
                "a web-call token could not be checked; refusing the call 503"
            );
            return refused(control, &sip_call_id, WebCallRefusal::Failed, &handover).await;
        }
    };
    let web_call_id = admitted.id.clone();
    tracing::info!(
        sip_call_id,
        organisation = %admitted.tenant,
        web_call = web_call_id,
        marker = admitted.marker.as_deref(),
        flow = admitted.flow_id.as_str(),
        "a browser is calling in on a web-call token"
    );
    handover.call.web_call = Some(siphon_pbx_core::calls::WebCallRef {
        id: admitted.id,
        marker: admitted.marker,
    });
    if let Some(name) = admitted.caller_name {
        handover.call.caller_name = name;
    }
    let summary = crate::actor::run_flow(
        Flight {
            handover,
            number: admitted.number,
            tenant: admitted.tenant,
            flow_id: Some(admitted.flow_id),
            version: admitted.version,
            flow: admitted.flow,
            directory: admitted.directory,
            caller_origin: CallerOrigin::WebCall,
            caller_extension: None,
            ims: None,
            teams: None,
            // Settled by the token, never by a lookup of the number it dials.
            routed: None,
            started_at,
            // A browser's call comes over no trunk, so no trunk's limits count it.
            inbound_trunk: crate::actor::InboundTrunk::Asked(None),
            trunk_slot: None,
        },
        control,
        mailbox,
        inputs,
        services,
        None,
    )
    .await;
    // Still this call's own task, so a slow database holds up nothing else. Without the retry a release that
    // failed once held the organisation's slot until this node restarted: the leader's sweep only releases
    // the calls of a node that stopped beating, and the node's own reconcile catches what this gives up on.
    let released = release_with_retry(
        || {
            services
                .resolver
                .release_web_call(&web_call_id, services.clock.now())
        },
        &RELEASE_BACKOFF,
        &sip_call_id,
        &web_call_id,
    )
    .await;
    if let Err((error, attempts)) = released {
        tracing::error!(
            sip_call_id,
            web_call = web_call_id,
            attempts,
            %error,
            "a web call's token could not be released when its call ended; this node's next reconcile releases it"
        );
    }
    summary
}

/// Refuse the call for `reason`, answering it as the table says, or dropping it when the table says nothing.
async fn refused(
    control: &dyn CallControl,
    sip_call_id: &str,
    reason: WebCallRefusal,
    handover: &Handover,
) -> CallSummary {
    let ending = Ending::WebCallRefused(reason);
    tracing::info!(
        sip_call_id,
        source = ?handover.call.source_address,
        reason = reason.label(),
        "a call presenting a web-call token is refused"
    );
    match answer_for(reason) {
        Some((code, phrase)) => {
            crate::actor::refuse(control, sip_call_id, code, phrase, ending).await
        }
        None => {
            let mut dropped = crate::actor::abandon(control, sip_call_id).await;
            dropped.ending = ending;
            dropped
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn fails_first(times: u32, calls: &AtomicU32) -> Result<(), siphon_pbx_core::Error> {
        if calls.fetch_add(1, Ordering::SeqCst) < times {
            Err(siphon_pbx_core::Error::NotFound("injected"))
        } else {
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_release_that_fails_twice_succeeds_on_the_third_attempt_after_the_planned_waits() {
        let calls = AtomicU32::new(0);
        let started = tokio::time::Instant::now();
        let result = release_with_retry(
            || std::future::ready(fails_first(2, &calls)),
            &RELEASE_BACKOFF,
            "call",
            "token",
        )
        .await;
        assert_eq!(result.ok(), Some(3));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(started.elapsed(), Duration::from_secs(4));
    }

    #[tokio::test(start_paused = true)]
    async fn a_release_that_succeeds_at_once_is_not_repeated_or_waited_for() {
        let calls = AtomicU32::new(0);
        let started = tokio::time::Instant::now();
        let result = release_with_retry(
            || std::future::ready(fails_first(0, &calls)),
            &RELEASE_BACKOFF,
            "call",
            "token",
        )
        .await;
        assert_eq!(result.ok(), Some(1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_release_that_never_succeeds_gives_up_after_three_attempts_with_the_last_error() {
        let calls = AtomicU32::new(0);
        let result = release_with_retry(
            || std::future::ready(fails_first(u32::MAX, &calls)),
            &RELEASE_BACKOFF,
            "call",
            "token",
        )
        .await;
        assert!(matches!(
            result,
            Err((siphon_pbx_core::Error::NotFound("injected"), 3))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn each_refusal_is_answered_as_the_table_says_and_an_unknown_token_is_not_answered_at_all() {
        let expected = [
            (WebCallRefusal::Unknown, None),
            (WebCallRefusal::Used, Some(403)),
            (WebCallRefusal::Expired, Some(403)),
            (WebCallRefusal::WrongOrganisation, Some(403)),
            (WebCallRefusal::OrganisationDisabled, Some(403)),
            (WebCallRefusal::AccessRefused, Some(403)),
            (WebCallRefusal::GeoRefused, Some(403)),
            (WebCallRefusal::OverLimit, Some(486)),
            (WebCallRefusal::Unpublished, Some(480)),
            (WebCallRefusal::FlowDeleted, Some(404)),
            (WebCallRefusal::Failed, Some(503)),
        ];
        // Every reason is in the table, so a reason added to the counter cannot go unanswered.
        assert_eq!(expected.len(), WebCallRefusal::ALL.len());
        for (reason, code) in expected {
            assert_eq!(answer_for(reason).map(|(code, _)| code), code, "{reason:?}");
        }
    }

    #[test]
    fn a_gate_is_counted_under_its_own_reason_and_anything_else_fails_closed() {
        let tenant = siphon_pbx_core::TenantId::new("00000000-0000-4000-8000-000000000001");
        assert_eq!(
            reason_of_gate(&Resolution::OrganisationDisabled {
                tenant: tenant.clone()
            }),
            WebCallRefusal::OrganisationDisabled
        );
        assert_eq!(
            reason_of_gate(&Resolution::AccessRefused {
                tenant,
                address: None
            }),
            WebCallRefusal::AccessRefused
        );
        assert_eq!(
            reason_of_gate(&Resolution::Unknown {
                peer: crate::resolve::Peer::Known
            }),
            WebCallRefusal::Failed
        );
    }
}
