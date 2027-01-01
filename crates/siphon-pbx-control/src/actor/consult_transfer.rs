//! The REFER the phone of a voice bot's warm transfer sends, once the caller is joined to it: the caller is
//! moved to the target, and the phone is told how it went.
//!
//! **Why this is not siphon-sip's terminated transfer.** The consult is a call of its own, bridged to the
//! caller's call. A REFER from its phone arrives on the consult's call, and siphon-sip's terminated transfer
//! re-pairs the legs of the call the REFER arrived on, which leaves the caller, who is on the other call of the
//! bridge, where they are. The way it documents for a bridged pair is `accept_refer {mode: "controller"}`: it
//! answers the phone `202` and dials nothing, this call moves the parties with its own verbs, and reports with
//! `complete_refer`.
//!
//! **The steps, and who answers the phone at each.**
//! 1. The REFER is judged as one from an extension this call rang ([`crate::transfer::verdict`]): a refusal
//!    it gives is answered at once with its own status, and so is a REFER while the consult's bot is still
//!    talking to the person ([`crate::transfer::Refusal::ConsultInProgress`]).
//! 2. Carried: `accept_refer` (controller) on the consult, `unbridge` of the caller from it, and then the
//!    caller is rung through to the target by **the verb a ring or a call out uses**, bridged onto the caller's
//!    anchor with ringback. Which verb, and how the target is resolved, is the code a blind transfer of the
//!    caller's own call already runs ([`Calling::transfer_to_an_extension`], [`Calling::transfer_out`]): they
//!    place the leg through [`Calling::hand_the_other_party_over`], which dials for the caller here and asks
//!    siphon-sip to carry the REFER everywhere else. One implementation of where a transfer goes.
//! 3. The target answers: `complete_refer(200)`, **then** the consult's leg is hung up (the report travels on
//!    its dialog). The target does not answer, is busy, refuses, or the transfer runs past its deadline: the
//!    phone is told with the matching status and the caller and the consult are bridged again, so nothing is
//!    left half-moved.

use super::*;

/// How long siphon-sip gives this call to report on the transfer before it tells the phone `503` itself. Longer
/// than the ring, so the ring's own outcome settles it.
const REFER_TIMEOUT_SECS: u32 = 90;

/// How long the target rings for the caller.
const RING_MS: u64 = 30_000;

/// Where a transfer's leg goes, in the form the verbs that place it take.
pub(super) enum HandOver {
    /// A phone registered here.
    ToAor {
        aor: String,
        presented: Option<PresentedCaller>,
        browser_only: bool,
    },
    /// A phone registered only on another node.
    ToNode {
        leg: NodeLeg,
        presented: Option<PresentedCaller>,
    },
    /// A Microsoft Teams user.
    ToTeams(TeamsLeg),
    /// A number out through a trunk.
    Out(OutboundLeg),
}

/// A transfer a consult's phone asked for that this call is carrying out.
pub(super) struct ConsultTransfer {
    /// Who the call was last said to be transferred to, put back when the transfer does not land.
    transferred_to_before: Option<String>,
    /// Whether the call had gone out through a trunk, put back likewise.
    left_the_organisation_before: bool,
    /// The deadline siphon-sip gave the report has passed: the phone has been told `503`, and a report of
    /// ours would be refused.
    timed_out: bool,
    /// What was asked for, for the log.
    asked: String,
}

impl Calling<'_> {
    /// Place the transfer's leg: ask siphon-sip to carry the REFER the call holds, or, for a transfer carried
    /// out for a consult's phone, dial the target for the caller. The one difference between the two, and
    /// nothing else about a transfer differs.
    ///
    /// `extension` is the extension the target is, so the branch that rings it is recorded against it.
    pub(super) async fn hand_the_other_party_over(
        &mut self,
        to: HandOver,
        extension: Option<&ExtensionId>,
        via: crate::control::TransferVia,
    ) -> Result<(), VerbError> {
        if self.consult_transfer.is_none() {
            return match to {
                HandOver::ToAor {
                    aor,
                    presented,
                    browser_only,
                } => {
                    self.control
                        .accept_refer_to_aor(aor, presented, self.caller_origin, browser_only, via)
                        .await
                }
                HandOver::ToNode { leg, presented } => {
                    self.control
                        .accept_refer_to_node(leg, presented, self.caller_origin, via)
                        .await
                }
                HandOver::ToTeams(leg) => {
                    self.control
                        .accept_refer_to_teams(leg, self.caller_origin, via)
                        .await
                }
                HandOver::Out(leg) => {
                    self.control
                        .accept_refer_out(leg, self.caller_origin, via)
                        .await
                }
            };
        }
        let (target, presented) = match to {
            HandOver::ToAor {
                aor,
                presented,
                browser_only,
            } => (RingTarget::registered_here(aor, browser_only), presented),
            HandOver::ToNode { leg, presented } => (RingTarget::Node(leg), presented),
            HandOver::ToTeams(leg) => (RingTarget::Teams(leg), None),
            HandOver::Out(leg) => {
                return self
                    .control
                    .dial_out(
                        vec![leg],
                        self.caller_origin,
                        RING_MS,
                        WhenAnswered::BridgeOntoTheCallersAnchor,
                    )
                    .await;
            }
        };
        if let Some(extension) = extension {
            for key in target.keys() {
                self.dialled_at.push((key.to_owned(), extension.clone()));
            }
        }
        self.control
            .dial(
                vec![target],
                RING_MS,
                self.privacy_headers(),
                presented,
                WhenAnswered::BridgeOntoTheCallersAnchor,
                self.caller_origin,
            )
            .await
    }

    /// Answer the REFER the phone of a warm transfer's consult sent. Every path answers it, and logs what was
    /// done, at info and with the call's context.
    pub(super) async fn answer_the_consults_transfer(
        &mut self,
        requested: crate::transfer::Requested,
        directory: &StaticDirectory,
        services: &Services,
        tenant: &TenantId,
    ) {
        let Some(consult) = self.consult.as_ref() else {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                refer_to = requested.refer_to,
                "a phone asked to transfer a warm transfer's consult after the consult was gone; nothing to answer"
            );
            return;
        };
        let (joined, over) = (consult.joined, consult.over);
        let asking = consult.extension.as_deref().map(ExtensionId::from);
        let judged = if joined {
            let referrer = if asking
                .as_ref()
                .is_some_and(|extension| directory.rings_teams(extension))
            {
                crate::transfer::Referrer::ThroughTeams
            } else {
                crate::transfer::Referrer::Dialled {
                    extension: asking.as_ref(),
                }
            };
            crate::transfer::verdict(&requested, &referrer, directory)
        } else {
            crate::transfer::Verdict::Refuse(crate::transfer::Refusal::ConsultInProgress)
        };
        let carry = match judged {
            crate::transfer::Verdict::Refuse(refusal) => {
                self.refuse_the_consults_transfer(&requested, asking.as_ref(), &refusal)
                    .await;
                return;
            }
            crate::transfer::Verdict::Carry(carry) => carry,
        };
        if over {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                refer_to = requested.refer_to,
                "the consult's phone asked to transfer and had already hung up; nothing to carry out"
            );
            return;
        }
        let asked = match &carry {
            crate::transfer::Carry::ToExtension(extension) => extension.as_str().to_owned(),
            crate::transfer::Carry::Outside(_) => "a number outside the organisation".to_owned(),
        };
        // 1. The phone is told `202` and `100 Trying`: from here it is owed a report.
        let accepted = match self.consult.as_ref() {
            Some(consult) => {
                consult
                    .control
                    .accept_refer_to_report_later(REFER_TIMEOUT_SECS)
                    .await
            }
            None => return,
        };
        if let Err(error) = accepted {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                refer_to = requested.refer_to,
                %error,
                "the consult phone's transfer could not be accepted to carry out; declining it"
            );
            let refusal = crate::transfer::Refusal::NotPlaced {
                asked: match &carry {
                    crate::transfer::Carry::ToExtension(extension) => {
                        crate::transfer::Asked::ToExtension(extension.clone())
                    }
                    crate::transfer::Carry::Outside(number) => {
                        crate::transfer::Asked::Outside(number.clone())
                    }
                },
            };
            self.refuse_the_consults_transfer(&requested, asking.as_ref(), &refusal)
                .await;
            return;
        }
        // 2. The caller off the consult, both held, so the target can be rung for them.
        if let Err(error) = self.control.unbridge().await {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                refer_to = requested.refer_to,
                %error,
                "the caller could not be taken off the consult to be transferred; the transfer is reported failed"
            );
            self.report_to_the_consult_phone(500, "Server Internal Error")
                .await;
            return;
        }
        self.consult_transfer = Some(ConsultTransfer {
            transferred_to_before: self.transferred_to.clone(),
            left_the_organisation_before: self.left_the_organisation,
            timed_out: false,
            asked: asked.clone(),
        });
        tracing::info!(
            sip_call_id = self.sip_call_id,
            refer_to = requested.refer_to,
            referring_extension = asking.as_ref().map(ExtensionId::as_str),
            asked,
            "the consult's phone asked to transfer the caller and it is being carried out: the caller is \
             taken off the consult and rung through to the target"
        );
        // 3. The target rung for the caller, by the code a blind transfer places its leg with.
        let survivor = self.surviving_party(crate::transfer::ReferrerLeg::Dialled);
        let refusal = match carry {
            crate::transfer::Carry::ToExtension(extension) => {
                self.transfer_to_an_extension(
                    &extension,
                    &survivor,
                    asking.as_ref(),
                    crate::control::TransferVia::AcceptingTheRefer,
                    services,
                    tenant,
                )
                .await
            }
            crate::transfer::Carry::Outside(number) => {
                self.transfer_out(
                    &number,
                    &survivor.0,
                    asking.as_ref(),
                    crate::control::TransferVia::AcceptingTheRefer,
                    services,
                    tenant,
                )
                .await
            }
        };
        if let Some(refusal) = refusal {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                code = refusal.code(),
                why = refusal.why(),
                "the target of the consult phone's transfer could not be rung; the caller goes back to the consult"
            );
            self.the_consult_transfer_did_not_land(refusal.code(), refusal.reason())
                .await;
        }
    }

    /// Decline the consult phone's REFER with `refusal`, within siphon-sip's decision deadline.
    async fn refuse_the_consults_transfer(
        &self,
        requested: &crate::transfer::Requested,
        asking: Option<&ExtensionId>,
        refusal: &crate::transfer::Refusal,
    ) {
        let Some(consult) = self.consult.as_ref() else {
            return;
        };
        tracing::info!(
            sip_call_id = self.sip_call_id,
            consult_sip_call_id = consult.sip_call_id,
            refer_to = requested.refer_to,
            attended = requested.attended,
            referring_extension = asking.map(ExtensionId::as_str),
            joined = consult.joined,
            code = refusal.code(),
            why = refusal.why(),
            "the phone of a warm transfer's consult asked to transfer and it was declined"
        );
        if let Err(error) = consult
            .control
            .reject_refer(refusal.code(), refusal.reason())
            .await
        {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                consult_sip_call_id = consult.sip_call_id,
                %error,
                code = refusal.code(),
                "declining the consult phone's transfer failed; siphon-sip's own decision deadline will \
                 answer the phone instead"
            );
        }
    }

    /// Tell the consult's phone how its transfer ended, on its own dialog.
    async fn report_to_the_consult_phone(&self, code: u16, reason: &'static str) {
        let Some(consult) = self.consult.as_ref() else {
            return;
        };
        if let Err(error) = consult
            .control
            .complete_refer(code, reason.to_owned())
            .await
        {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                consult_sip_call_id = consult.sip_call_id,
                code,
                %error,
                "the consult phone could not be told how its transfer went (it may have hung up, or the \
                 deadline for the report has passed)"
            );
        }
    }

    /// The target answered and is bridged to the caller: the phone is told the transfer succeeded, and then,
    /// not before, its leg is hung up.
    pub(super) async fn the_consult_transfer_landed(&mut self) {
        let Some(transfer) = self.consult_transfer.take() else {
            return;
        };
        if !transfer.timed_out {
            self.report_to_the_consult_phone(200, "OK").await;
        }
        if let Some(consult) = self.consult.as_mut() {
            if !consult.over {
                match consult.control.hangup().await {
                    Ok(()) | Err(VerbError::Gone) => {}
                    Err(error) => tracing::warn!(
                        sip_call_id = self.sip_call_id,
                        consult_sip_call_id = consult.sip_call_id,
                        %error,
                        "the consult's leg could not be hung up after its phone's transfer landed"
                    ),
                }
            }
            consult.over = true;
        }
        tracing::info!(
            sip_call_id = self.sip_call_id,
            asked = transfer.asked,
            timed_out = transfer.timed_out,
            "the consult phone's transfer landed: the caller is connected to the target and the consult is hung up"
        );
    }

    /// The target was busy, nobody answered or it could not be reached.
    pub(super) async fn the_consult_transfer_failed(&mut self, outcome: &CallInput) {
        let (code, reason) = match outcome {
            CallInput::RingBusy => (486, "Busy Here"),
            CallInput::RingNoAnswer => (480, "Temporarily Unavailable"),
            CallInput::RingUnavailable { code: Some(code) } if (400..700).contains(code) => {
                (*code, "Transfer Target Unavailable")
            }
            _ => (503, "Service Unavailable"),
        };
        self.the_consult_transfer_did_not_land(code, reason).await;
    }

    /// The transfer did not happen: the phone is told with `code`, and the caller and the consult are put back
    /// together, so each is where it was.
    async fn the_consult_transfer_did_not_land(&mut self, code: u16, reason: &'static str) {
        let Some(transfer) = self.consult_transfer.take() else {
            return;
        };
        self.transferred_to = transfer.transferred_to_before;
        self.left_the_organisation = transfer.left_the_organisation_before;
        if !transfer.timed_out {
            self.report_to_the_consult_phone(code, reason).await;
        }
        let Some(consult) = self.consult.as_ref() else {
            return;
        };
        if consult.over {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                asked = transfer.asked,
                code,
                "the consult phone's transfer did not land and the phone has gone, so the caller has nobody \
                 to go back to; hanging the caller up"
            );
            self.hang_the_caller_up_after_a_transfer().await;
            return;
        }
        let channel = consult.channel.clone();
        match self.join_the_two_calls(channel).await {
            Ok(()) => {
                self.rejoining = true;
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    asked = transfer.asked,
                    code,
                    reason,
                    "the consult phone's transfer did not land; the caller is being put back with the phone"
                );
            }
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    asked = transfer.asked,
                    code,
                    %error,
                    "the consult phone's transfer did not land and the caller could not be put back with the \
                     phone; hanging both up"
                );
                self.hang_up_both_after_a_transfer().await;
            }
        }
    }

    /// The deadline siphon-sip gave the report passed: the phone has been told `503`. The ring for the caller
    /// is cancelled, and its outcome then settles the rest as it does for any failure.
    pub(super) async fn the_consult_transfer_timed_out(&mut self) {
        let Some(transfer) = self.consult_transfer.as_mut() else {
            tracing::debug!(
                sip_call_id = self.sip_call_id,
                "a transfer's deadline passed on a call carrying none out"
            );
            return;
        };
        transfer.timed_out = true;
        tracing::info!(
            sip_call_id = self.sip_call_id,
            asked = transfer.asked,
            "the consult phone's transfer ran past its deadline and the phone has been told it failed; \
             cancelling the ring for the caller"
        );
        if let Err(error) = self.control.cancel_dial("transfer timed out").await {
            // Answered in the same instant, or already over: the outcome of the dial arrives either way.
            tracing::info!(
                sip_call_id = self.sip_call_id,
                %error,
                "the ring for a timed out transfer could not be cancelled; its own outcome settles it"
            );
        }
    }

    /// The caller and the consult are bridged again (`ChannelBridged`): the failed transfer is undone.
    pub(super) fn the_rejoin_formed(&mut self) -> bool {
        if !self.rejoining {
            return false;
        }
        self.rejoining = false;
        tracing::info!(
            sip_call_id = self.sip_call_id,
            "the caller is back with the phone whose transfer did not land"
        );
        true
    }

    /// The bridge that was to put the caller back with the phone was refused. Both are held and neither is
    /// driven, so both are hung up.
    pub(super) async fn the_rejoin_failed(&mut self, stage: &str, code: Option<u16>) {
        self.rejoining = false;
        tracing::error!(
            sip_call_id = self.sip_call_id,
            stage,
            code,
            "the caller could not be put back with the phone whose transfer did not land; hanging both up"
        );
        self.hang_up_both_after_a_transfer().await;
    }

    async fn hang_up_both_after_a_transfer(&mut self) {
        if let Some(consult) = self.consult.as_mut()
            && !consult.over
        {
            if let Err(error) = consult.control.hangup().await
                && !matches!(error, VerbError::Gone)
            {
                tracing::warn!(
                    sip_call_id = self.sip_call_id,
                    %error,
                    "the consult's leg could not be hung up"
                );
            }
            consult.over = true;
        }
        self.hang_the_caller_up_after_a_transfer().await;
    }

    async fn hang_the_caller_up_after_a_transfer(&self) {
        if let Err(error) = self.control.hangup().await
            && !matches!(error, VerbError::Gone)
        {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                %error,
                "the caller could not be hung up after a transfer that did not land"
            );
        }
    }
}
