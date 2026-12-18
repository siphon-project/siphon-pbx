//! The outbound flow an organisation is given at the operator's request: every number dialled out goes
//! out over every trunk of the organisation that carries calls out.
//!
//! **What it is for.** A voice bot's transfer to a number and a bot's callback are placed through the
//! organisation's default outbound flow (`tenants.outbound_flow_id`), and an organisation without one
//! refuses both. A provisioning system that sets an organisation up from its own records needs to give it
//! one without signing in as the organisation, which is what this is.
//!
//! **It names no trunk.** Its one dial out takes every outbound trunk as the call's directory holds them
//! (`DialOut::every_outbound_trunk`), so a provisioning system that replaces a trunk does not have to touch
//! the flow, and the flow never names a trunk that has gone.
//!
//! **It never replaces the organisation's own choice.** An organisation that already has a default
//! outbound flow keeps it: the request answers [`Error::FlowExists`] with that flow's id, the same answer a
//! retry gets, so a provisioning system can call it on every run.

use serde::Deserialize;
use siphon_pbx_flow::ids::NodeId;
use siphon_pbx_flow::model::{Block, CallerId, DialOut, Edge, Flow, Node, Position, port};
use siphon_pbx_flow::numbers::NumberForm;
use tokio_postgres::GenericClient;

use crate::audit::Actor;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::flows::{self, PublishOutcome};
use crate::operators::SessionOperator;
use crate::{FlowId, TenantId, directory, organisation, tenants};

/// The name the flow is made with.
pub const FLOW_NAME: &str = "Calls going out";

/// How long the far end rings before the dial out gives up.
const RING_SECS: u16 = 30;

/// What the request may choose about the flow: the form the carrier is sent the number in, and the caller
/// id it is sent. Both default to what most carriers take, E.164 and the trunk's own identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultOutboundFlow {
    #[serde(default = "e164")]
    pub number: NumberForm,
    #[serde(default = "trunk_identity")]
    pub caller_id: CallerId,
}

impl Default for DefaultOutboundFlow {
    fn default() -> Self {
        Self {
            number: e164(),
            caller_id: trunk_identity(),
        }
    }
}

fn e164() -> NumberForm {
    NumberForm::E164
}

fn trunk_identity() -> CallerId {
    CallerId::Trunk
}

/// The flow: an outbound entry cabled to one dial out over every outbound trunk. Its failure ports are
/// left open, so the caller is told what the far end said.
pub fn build(choice: &DefaultOutboundFlow) -> Flow {
    Flow {
        name: FLOW_NAME.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("outbound"),
                position: Position { x: 40.0, y: 160.0 },
                label: None,
                block: Block::Outbound,
            },
            Node {
                id: NodeId::from("dial-out"),
                position: Position { x: 360.0, y: 160.0 },
                label: None,
                block: Block::DialOut(DialOut {
                    trunks: Vec::new(),
                    every_outbound_trunk: true,
                    whatsapp: None,
                    number: choice.number.clone(),
                    caller_id: choice.caller_id.clone(),
                    ring_secs: RING_SECS,
                }),
            },
        ],
        edges: vec![Edge {
            from: NodeId::from("outbound"),
            port: port::NEXT.into(),
            to: NodeId::from("dial-out"),
        }],
    }
}

/// Give the organisation the default outbound flow, publish it and make it the organisation's default
/// outbound flow, in one transaction, recorded in its audit log as the operator (`flow.created`,
/// `flow.published`, `organisation.outbound_flow_set`).
///
/// Refused, with nothing written:
/// - [`Error::FlowExists`] when the organisation already has a default outbound flow, carrying that
///   flow's id, or has a flow named [`FLOW_NAME`] that is not its default (one an administrator unset on
///   purpose, which this does not undo). Checked under a lock of the organisation's own, so two requests at
///   once leave one flow and answer the other the same way;
/// - [`Error::Invalid`] when the flow does not validate against the organisation's directory, in the
///   validator's words: a number form that needs a dialling plan the organisation lacks is only a warning,
///   as is having no outbound trunk yet, so neither refuses it.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    choice: &DefaultOutboundFlow,
) -> Result<FlowId> {
    tenants::get(database, tenant).await?;
    let directory = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    if let Some((id, name)) = current(&transaction, tenant).await? {
        return Err(Error::FlowExists { id, name });
    }
    if let Some(id) = flows::id_by_name(&transaction, tenant, FLOW_NAME).await? {
        return Err(Error::FlowExists {
            id,
            name: FLOW_NAME.to_owned(),
        });
    }
    let record = flows::insert(&transaction, Actor::Operator(by), tenant, &build(choice)).await?;
    let id = record.summary.id;
    match flows::publish_in(
        &transaction,
        Actor::Operator(by),
        tenant,
        &id,
        record.summary.revision,
        &directory,
    )
    .await?
    {
        PublishOutcome::Published { .. } => {}
        PublishOutcome::Refused { validation } => {
            tracing::error!(
                organisation = %tenant,
                issues = ?validation.issues,
                "the default outbound flow was refused by the validator, so it was not applied"
            );
            return Err(Error::Invalid(flows::refusal_message(&validation)));
        }
    }
    organisation::set_outbound_flow_in(&transaction, Actor::Operator(by), tenant, Some(&id))
        .await?;
    transaction.commit().await?;
    Ok(id)
}

/// The organisation's default outbound flow and its name, if it has one.
async fn current(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Option<(FlowId, String)>> {
    let row = client
        .query_opt(
            "SELECT flows.id::text, flows.name
             FROM tenants JOIN flows ON flows.id = tenants.outbound_flow_id
             WHERE tenants.id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(row.map(|row| (FlowId::new(row.get::<_, String>(0)), row.get(1))))
}

/// One request at a time per organisation, so the checks above and the insert are one step.
async fn lock_organisation(client: &impl GenericClient, tenant: &TenantId) -> Result<()> {
    client
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext($1))",
            &[&format!("default-outbound-flow:{tenant}")],
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::directory::StaticDirectory;
    use siphon_pbx_flow::validate::{IssueCode, validate};

    #[test]
    fn the_flow_dials_out_over_every_outbound_trunk_and_names_none() {
        let flow = build(&DefaultOutboundFlow::default());
        let Block::DialOut(dial_out) = &flow.nodes[1].block else {
            panic!("expected a dial out, got {:?}", flow.nodes[1].block);
        };
        assert!(dial_out.every_outbound_trunk);
        assert!(dial_out.trunks.is_empty());
        assert_eq!(dial_out.number, NumberForm::E164);
        assert_eq!(dial_out.caller_id, CallerId::Trunk);
        assert!(
            flow.nodes
                .iter()
                .all(|node| node.block.references().is_empty())
        );
    }

    #[test]
    fn the_flow_is_publishable_with_and_without_an_outbound_trunk() {
        let flow = build(&DefaultOutboundFlow::default());
        let with_plan =
            StaticDirectory::new().with_number_plan(siphon_pbx_flow::numbers::NumberPlan {
                country_code: "1".to_owned(),
                national_prefix: "1".to_owned(),
                international_prefix: "011".to_owned(),
                emergency_numbers: vec!["911".to_owned()],
                premium_prefixes: Vec::new(),
                extension_digits: 3,
            });
        let validation = validate(&flow, &with_plan);
        assert!(validation.is_publishable(), "{:#?}", validation.issues);
        assert!(
            validation
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::NoOutboundTrunk),
            "{:#?}",
            validation.issues
        );
        // The control: once the organisation has a trunk that carries calls out, there is nothing to say.
        let validation = validate(&flow, &with_plan.with_forwarding_trunk("carrier"));
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
    }

    #[test]
    fn a_request_reads_its_defaults_and_refuses_what_it_does_not_know() {
        let read: DefaultOutboundFlow = serde_json::from_str("{}").expect("empty body");
        assert_eq!(read, DefaultOutboundFlow::default());
        let read: DefaultOutboundFlow =
            serde_json::from_str(r#"{"number":{"form":"national_dialling"}}"#).expect("national");
        assert_eq!(read.number, NumberForm::NationalDialling);
        assert_eq!(read.caller_id, CallerId::Trunk);
        assert!(serde_json::from_str::<DefaultOutboundFlow>(r#"{"trunks":["x"]}"#).is_err());
    }
}
