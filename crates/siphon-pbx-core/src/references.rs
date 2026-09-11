//! Who uses what: deleting an extension, prompt, mailbox, schedule, toggle or queue is refused while
//! a flow (its draft or its live version), a queue or a mailbox still names it, and the refusal says
//! which ones.

use siphon_pbx_flow::model::{Flow, Reference};
use siphon_pbx_flow::queue::QueueSettings;
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::error::{Error, Result, parse_stored};

/// The names of everything that uses `reference`, for an error message.
pub async fn users_of(
    client: &impl GenericClient,
    tenant: &TenantId,
    reference: Reference<'_>,
) -> Result<Vec<String>> {
    let mut users = Vec::new();
    let flows = client
        .query(
            "SELECT flows.name, flows.draft::text, flow_versions.document::text
             FROM flows LEFT JOIN flow_versions
               ON flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version
             WHERE flows.tenant_id = $1::text::uuid
             ORDER BY flows.name",
            &[&tenant.as_str()],
        )
        .await?;
    for row in &flows {
        let name: String = row.get(0);
        let draft: Flow = parse_stored("flow", row.get(1))?;
        let live: Option<Flow> = row
            .get::<_, Option<&str>>(2)
            .map(|document| parse_stored("flow version", document))
            .transpose()?;
        let in_draft = draft.references().contains(&reference);
        let in_live = live
            .as_ref()
            .is_some_and(|live| live.references().contains(&reference));
        match (in_live, in_draft) {
            (true, true) => users.push(format!("flow \u{201c}{name}\u{201d}")),
            (true, false) => users.push(format!("the live version of flow \u{201c}{name}\u{201d}")),
            (false, true) => users.push(format!("the draft of flow \u{201c}{name}\u{201d}")),
            (false, false) => {}
        }
    }
    if matches!(reference, Reference::Extension(_) | Reference::Prompt(_)) {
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
        }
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
