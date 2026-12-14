//! What a call presenting a web-call token resolves to: the flow its token names, or a refusal.
//!
//! Beside the number resolution rather than inside it, because a token call never reaches number routing: the
//! token names the flow, and nothing the INVITE says about who is calling is read. What it shares with every
//! other call is the one gate on the organisation reached ([`DatabaseResolver::gate`]), run **before** the token
//! is spent for the organisation the token was issued to. See [`crate::web_call`] for what is answered.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use jiff::Timestamp;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::live_calls::WebCallRefusal;
use siphon_pbx_core::web_calls::{self, Consumption};
use siphon_pbx_core::{FlowId, TenantId, tenants};
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::model::Flow;

use super::{DatabaseResolver, Resolution};
use crate::incoming::CallSource;

/// What presenting a web-call token to the resolver came to.
#[derive(Debug, Clone)]
pub enum WebCallVerdict {
    /// The token was spent: the call enters this flow, as a browser that never registered.
    Admitted(Box<AdmittedWebCall>),
    /// The token was refused, and not spent. Which refusal decides the SIP answer.
    Refused(WebCallRefusal),
    /// The organisation is disabled, or the browser's address is refused by the deployment's or the
    /// organisation's own rules. The token is not spent. Always `OrganisationDisabled`, `AccessRefused` or
    /// `GeoRefused`, the same three a number's call is refused with.
    Gated(Box<Resolution>),
}

/// A web call whose token was spent: what its call runs.
#[derive(Debug, Clone)]
pub struct AdmittedWebCall {
    pub id: String,
    pub tenant: TenantId,
    pub flow_id: FlowId,
    pub version: i32,
    pub flow: Arc<Flow>,
    pub directory: Arc<StaticDirectory>,
    /// What the call enters the flow as dialled: the number a number-token names, or the Request-URI's user.
    pub number: String,
    pub marker: Option<String>,
    pub caller_name: Option<String>,
}

/// A web-call verdict, once it has been reached.
pub type WebCallFuture<'a> =
    Pin<Box<dyn Future<Output = Result<WebCallVerdict, siphon_pbx_core::Error>> + Send + 'a>>;

/// A web call's release, once it has been written.
pub type ReleaseFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), siphon_pbx_core::Error>> + Send + 'a>>;

/// How many tokens a refused reattached call's release freed.
pub type ReleasedCountFuture<'a> =
    Pin<Box<dyn Future<Output = Result<u64, siphon_pbx_core::Error>> + Send + 'a>>;

impl DatabaseResolver {
    /// The verdict on `token`: see [`crate::resolve::FlowResolver::web_call`].
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn web_call_verdict(
        &self,
        token: &str,
        domain: Option<&str>,
        dialled: &str,
        source: CallSource<'_>,
        node: &siphon_pbx_core::instances::NodeId,
        instance: Option<&str>,
        sip_call_id: &str,
        now: Timestamp,
    ) -> Result<WebCallVerdict, siphon_pbx_core::Error> {
        // Whose token it is, before anything is spent: the gates below are that organisation's.
        let Some(tenant) = web_calls::tenant_of(&self.database, token).await? else {
            return Ok(WebCallVerdict::Refused(WebCallRefusal::Unknown));
        };
        if let Some(refusal) = self.gate(&tenant, source).await? {
            return Ok(WebCallVerdict::Gated(Box::new(refusal)));
        }
        let directory = self.load_directory(&tenant, now).await?;
        // Which organisation the browser says it is calling: the SIP domain of the Request-URI. A token is
        // the organisation's own, so a domain that is another's, or nobody's, spends nothing.
        let domain_tenant = match domain.and_then(|host| Hostname::parse(host).ok()) {
            Some(host) => tenants::with_sip_domain(&self.database, &host).await?,
            None => None,
        };
        let consumed = web_calls::consume(
            &self.database,
            token,
            domain_tenant.as_ref(),
            dialled,
            node,
            instance,
            sip_call_id,
            now,
        )
        .await?;
        Ok(match consumed {
            Consumption::Admitted(admitted) => {
                let admitted = *admitted;
                WebCallVerdict::Admitted(Box::new(AdmittedWebCall {
                    id: admitted.id,
                    tenant: admitted.tenant,
                    flow_id: admitted.flow.flow_id,
                    version: admitted.flow.version,
                    flow: Arc::new(admitted.flow.document),
                    directory: Arc::new(directory),
                    number: admitted.number,
                    marker: admitted.marker,
                    caller_name: admitted.caller_name,
                }))
            }
            Consumption::Unknown => WebCallVerdict::Refused(WebCallRefusal::Unknown),
            Consumption::Used => WebCallVerdict::Refused(WebCallRefusal::Used),
            Consumption::Expired => WebCallVerdict::Refused(WebCallRefusal::Expired),
            Consumption::WrongOrganisation => {
                WebCallVerdict::Refused(WebCallRefusal::WrongOrganisation)
            }
            Consumption::OverLimit { .. } => WebCallVerdict::Refused(WebCallRefusal::OverLimit),
            Consumption::Unpublished => WebCallVerdict::Refused(WebCallRefusal::Unpublished),
            Consumption::FlowDeleted => WebCallVerdict::Refused(WebCallRefusal::FlowDeleted),
        })
    }

    /// Release the token spent for the reattached call `sip_call_id`, as lost.
    pub(super) async fn release_refused_reattach_row(
        &self,
        node: &siphon_pbx_core::instances::NodeId,
        sip_call_id: &str,
        now: Timestamp,
    ) -> Result<u64, siphon_pbx_core::Error> {
        web_calls::release_refused_reattach(&self.database, node, sip_call_id, now).await
    }

    /// Release the web call `id`, ended.
    pub(super) async fn release_web_call_row(
        &self,
        id: &str,
        now: Timestamp,
    ) -> Result<(), siphon_pbx_core::Error> {
        web_calls::release(&self.database, id, web_calls::Release::Ended, now)
            .await
            .map(|_| ())
    }
}
