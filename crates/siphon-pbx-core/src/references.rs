//! Who uses what: deleting an extension, prompt, mailbox, schedule, toggle, queue, voice bot, announcement
//! endpoint or flow is refused while
//! a flow (its draft or its live version), a queue, a mailbox, a transfer destination or the transfer
//! settings' hold prompt still names it, and the refusal says which ones.

use serde::Serialize;
use siphon_pbx_flow::model::{Flow, Reference};
use siphon_pbx_flow::queue::QueueSettings;
use tokio_postgres::GenericClient;

use crate::error::{Error, Result, parse_stored};
use crate::{FlowId, TenantId};

/// A flow that names something, and which of its documents do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlowUse {
    pub flow_id: FlowId,
    /// The flow's name.
    pub flow: String,
    /// Whether its draft names it.
    pub draft: bool,
    /// Whether its live version names it.
    pub live: bool,
}

/// The flows of `tenant` that name each of `references`: one list per reference, in the same order,
/// each by flow name. The flows are read once, however many references are asked about.
pub async fn flows_using(
    client: &impl GenericClient,
    tenant: &TenantId,
    references: &[Reference<'_>],
) -> Result<Vec<Vec<FlowUse>>> {
    let mut uses = vec![Vec::new(); references.len()];
    if references.is_empty() {
        return Ok(uses);
    }
    let flows = client
        .query(
            "SELECT flows.id::text, flows.name, flows.draft::text, flow_versions.document::text
             FROM flows LEFT JOIN flow_versions
               ON flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version
             WHERE flows.tenant_id = $1::text::uuid
             ORDER BY flows.name",
            &[&tenant.as_str()],
        )
        .await?;
    for row in &flows {
        let draft: Flow = parse_stored("flow", row.get(2))?;
        let live: Option<Flow> = row
            .get::<_, Option<&str>>(3)
            .map(|document| parse_stored("flow version", document))
            .transpose()?;
        let in_draft = draft.references();
        let in_live = live.as_ref().map(Flow::references).unwrap_or_default();
        for (reference, users) in references.iter().zip(&mut uses) {
            let draft = in_draft.contains(reference);
            let live = in_live.contains(reference);
            if draft || live {
                users.push(FlowUse {
                    flow_id: FlowId::new(row.get::<_, String>(0)),
                    flow: row.get(1),
                    draft,
                    live,
                });
            }
        }
    }
    Ok(uses)
}

fn describe(flow: &FlowUse) -> String {
    let name = &flow.flow;
    if flow.draft && flow.live {
        format!("flow \u{201c}{name}\u{201d}")
    } else if flow.live {
        format!("the live version of flow \u{201c}{name}\u{201d}")
    } else {
        format!("the draft of flow \u{201c}{name}\u{201d}")
    }
}

/// Refuse with a [`Error::Conflict`] when another flow's draft or live version hands calls to `flow`.
///
/// A flow naming itself is not another flow: the validator refuses that in a draft, but a draft may hold
/// it, and a flow that cannot be deleted because of its own draft could never be deleted at all.
pub async fn ensure_flow_not_handed_calls(
    client: &impl GenericClient,
    tenant: &TenantId,
    flow: &FlowId,
) -> Result<()> {
    let flow_name = siphon_pbx_flow::ids::FlowId::from(flow.as_str());
    let users: Vec<String> = flows_using(client, tenant, &[Reference::Flow(&flow_name)])
        .await?
        .into_iter()
        .flatten()
        .filter(|user| user.flow_id != *flow)
        .map(|user| describe(&user))
        .collect();
    if users.is_empty() {
        Ok(())
    } else {
        Err(Error::Conflict(format!(
            "the flow is still used by {}, which hand calls to it",
            users.join(", ")
        )))
    }
}

/// The names of everything that uses `reference`, for an error message.
pub async fn users_of(
    client: &impl GenericClient,
    tenant: &TenantId,
    reference: Reference<'_>,
) -> Result<Vec<String>> {
    let mut users = Vec::new();
    for flow in flows_using(client, tenant, &[reference])
        .await?
        .into_iter()
        .flatten()
    {
        users.push(describe(&flow));
    }
    if matches!(
        reference,
        Reference::Extension(_) | Reference::Prompt(_) | Reference::VoiceBot(_)
    ) {
        let queues = client
            .query(
                "SELECT settings::text FROM queues WHERE tenant_id = $1::text::uuid ORDER BY name",
                &[&tenant.as_str()],
            )
            .await?;
        for row in &queues {
            let settings: QueueSettings = parse_stored("queue", row.get(0))?;
            if settings.references().contains(&reference) {
                users.push(format!("queue \u{201c}{}\u{201d}", settings.name));
            }
        }
    }
    // A transfer destination leading to an extension or a queue holds it, so a voice bot cannot be handed a
    // destination whose target was deleted behind it.
    if matches!(reference, Reference::Extension(_) | Reference::Queue(_)) {
        for destination in crate::transfer_destinations::destinations(client, tenant).await? {
            if crate::transfer_destinations::target_names(&destination.target, &reference) {
                users.push(format!(
                    "transfer destination \u{201c}{}\u{201d}",
                    destination.name
                ));
            }
        }
    }
    if let Reference::Prompt(prompt) = reference {
        let mailboxes = client
            .query(
                "SELECT name FROM mailboxes
                 WHERE tenant_id = $1::text::uuid AND greeting_prompt_id = $2::text::uuid
                 ORDER BY name",
                &[&tenant.as_str(), &prompt.as_str()],
            )
            .await?;
        for row in &mailboxes {
            users.push(format!(
                "mailbox \u{201c}{}\u{201d}",
                row.get::<_, String>(0)
            ));
        } // The organisation's hold prompt for a warm transfer: deleting it would leave a caller whose bot is
        // consulting somebody waiting in silence, and the key on `tenants` refuses it anyway.
        let holds = client
            .query_opt(
                "SELECT 1 FROM tenants WHERE id = $1::text::uuid AND transfer_hold_prompt = $2::text::uuid",
                &[&tenant.as_str(), &prompt.as_str()],
            )
            .await?;
        if holds.is_some() {
            users.push("the transfer settings' hold prompt".to_owned());
        }
    }
    Ok(users)
}

/// The flows of **every** organisation that name `reference`, each as a sentence naming the flow and its
/// organisation: what [`users_of`] reads for one organisation, across all of them, with the same rule for
/// which documents count (a flow's draft, and its live version).
///
/// For a thing that is the deployment's and so named from any organisation, such as the announcement
/// endpoint the operator provides. Only the operator removes it, so naming other organisations' flows in the
/// refusal tells the operator what stands in the way and nobody else anything.
pub async fn users_of_in_any_organisation(
    client: &impl GenericClient,
    reference: Reference<'_>,
) -> Result<Vec<String>> {
    let flows = client
        .query(
            "SELECT flows.name, flows.draft::text, flow_versions.document::text, tenants.name
             FROM flows JOIN tenants ON tenants.id = flows.tenant_id
             LEFT JOIN flow_versions
               ON flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version
             ORDER BY tenants.name, flows.name",
            &[],
        )
        .await?;
    let mut users = Vec::new();
    for row in &flows {
        let draft: Flow = parse_stored("flow", row.get(1))?;
        let live: Option<Flow> = row
            .get::<_, Option<&str>>(2)
            .map(|document| parse_stored("flow version", document))
            .transpose()?;
        let in_draft = draft.references().contains(&reference);
        let in_live = live
            .as_ref()
            .is_some_and(|live| live.references().contains(&reference));
        let (flow, organisation) = (row.get::<_, String>(0), row.get::<_, String>(3));
        users.push(match (in_draft, in_live) {
            (true, true) => format!("flow \u{201c}{flow}\u{201d} of organisation \u{201c}{organisation}\u{201d}"),
            (false, true) => format!(
                "the live version of flow \u{201c}{flow}\u{201d} of organisation \u{201c}{organisation}\u{201d}"
            ),
            (true, false) => format!(
                "the draft of flow \u{201c}{flow}\u{201d} of organisation \u{201c}{organisation}\u{201d}"
            ),
            (false, false) => continue,
        });
    }
    Ok(users)
}

/// Refuse with a [`Error::Conflict`] naming the users when anything uses `reference`.
pub async fn ensure_unused(
    client: &impl GenericClient,
    tenant: &TenantId,
    reference: Reference<'_>,
    what: &str,
) -> Result<()> {
    let users = users_of(client, tenant, reference).await?;
    if users.is_empty() {
        Ok(())
    } else {
        Err(Error::Conflict(format!(
            "the {what} is still used by {}",
            users.join(", ")
        )))
    }
}
