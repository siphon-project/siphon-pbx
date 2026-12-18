//! A dial out to a WhatsApp user, as the call's own actor carries it out.
//!
//! The flow's `Dial out` block names a business number and a call goes to the dialled number on Meta's side.
//! Everything about whether it may is settled here, **before anything is placed**, and every refusal takes the
//! block's `no_route` port with an `error!()` carrying the call's context: a call is never left ringing nothing.
//!
//!   * **who**: only the organisation's own registered clients, a phone or a browser
//!     ([`CallerOrigin::may_place_a_whatsapp_call`]). A call a carrier delivered would be a PSTN call broken
//!     out into WhatsApp, and a WhatsApp caller's call to WhatsApp is no use case;
//!   * **from what**: a business number the organisation has bound, with its SIP password stored, on a
//!     deployment that takes WhatsApp calls ([`crate::resolve::FlowResolver::whatsapp_route`]).
//!
//! The leg that comes of it is [`whatsapp_leg`](crate::whatsapp_dial::whatsapp_leg): addressed to the user at Meta's host, presenting the business
//! number, and carrying the number's credentials, which the live adapter puts on the dial and nowhere else.

use super::*;
use crate::control::WHATSAPP_ONLY_FROM_OWN_CLIENTS;
use crate::resolve::WhatsAppReach;
use crate::whatsapp_dial::whatsapp_leg;

impl Calling<'_> {
    /// Place the call to a WhatsApp user, or take the block's `no_route` port saying why not.
    pub(super) async fn dial_whatsapp(
        &mut self,
        business_number: &str,
        number: &str,
        timeout_ms: u64,
        executor: &mut CallExecutor,
        services: &Services,
        directory: &StaticDirectory,
        tenant: &TenantId,
    ) -> Step {
        // Whether or not Meta can be reached, this call went out to try.
        self.left_the_organisation = true;
        if !self.caller_origin.may_place_a_whatsapp_call() {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                organisation = %tenant,
                origin = ?self.caller_origin,
                business_number,
                number,
                "{WHATSAPP_ONLY_FROM_OWN_CLIENTS}; taking the dial out's no-route port"
            );
            return self.whatsapp_no_route(executor, services, directory);
        }
        let route = match services
            .resolver
            .whatsapp_route(tenant, business_number)
            .await
        {
            Ok(WhatsAppReach::Ready(route)) => route,
            Ok(WhatsAppReach::Refused(reason)) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    organisation = %tenant,
                    business_number,
                    number,
                    reason,
                    "a call cannot be placed to WhatsApp; taking the dial out's no-route port"
                );
                return self.whatsapp_no_route(executor, services, directory);
            }
            Err(error) => {
                // The error names neither the password nor the key (`Error::Corrupt` carries a reason of
                // this side's own wording).
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    organisation = %tenant,
                    business_number,
                    number,
                    %error,
                    "the business number's WhatsApp account could not be read; taking the dial out's no-route port"
                );
                return self.whatsapp_no_route(executor, services, directory);
            }
        };
        let leg = whatsapp_leg(route, business_number, number);
        self.placing_a_dial(Dialling::OutThroughTrunk);
        let when_answered = self.when_answered();
        match self
            .control
            .dial_out(vec![leg], self.caller_origin, timeout_ms, when_answered)
            .await
        {
            Ok(()) => Step::Next,
            // Refused up front: nothing took it, which is the no-route port and not an error.
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    organisation = %tenant,
                    business_number,
                    number,
                    %error,
                    "the call could not be placed to WhatsApp; taking the dial out's no-route port"
                );
                self.whatsapp_no_route(executor, services, directory)
            }
        }
    }

    fn whatsapp_no_route(
        &mut self,
        executor: &mut CallExecutor,
        services: &Services,
        directory: &StaticDirectory,
    ) -> Step {
        Step::Restart(executor.handle(services.clock.now(), Event::DialOutNoRoute, directory))
    }
}
