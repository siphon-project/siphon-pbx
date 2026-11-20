//! The flow a new organisation can start with: every call handed to the voice bot the operator provides.
//!
//! An operator who provides a bot for every organisation can also say that an organisation created from then
//! on starts with an inbound flow that hands it every call, so an organisation given a trunk answers on its
//! first number without anybody drawing a flow (`deployment_voice_bot`, the setting
//! `default_flow_for_new_organisations`). Off by default; organisations that already exist are never touched.
//!
//! **"Every call" is the organisation's catch-all**, the least specific of the three ways a flow claims
//! numbers (migration 0034). It takes a number none of the organisation's flows names or holds in a block, so
//! anything the administrator draws later wins over it without this flow being changed. Its limits are the
//! catch-all's own, and they all fail towards refusing a call rather than handing it to the wrong
//! organisation: it is reached only by a call from a source no registration owns, arriving from an address
//! where **exactly one** organisation has a trunk (`trunks::owner_at`) — the trunk's host written as an
//! address, or a source network declared on it. Two organisations buying from one carrier address share it,
//! so neither's catch-all is reached from there; a trunk named by DNS counts only once the background sweep has
//! resolved it, so right after a restart such a call is refused `404` until it has; and a carrier sending from
//! an address its trunk does not name is not recognised until that network is declared on the trunk.
//!
//! **It is an ordinary flow**, made through the same insert and publish as one an administrator draws: the
//! same model, the same validator, a published version that is immutable, and a draft the administrator can
//! edit, publish again or delete like any other. Nothing about it is special once it exists.
//!
//! **The block names no bot**, so it reaches the operator's by `choose_voice_bot`'s rule while the
//! organisation has no bot of its own — and the organisation's own bot from the moment it sets one up, which is
//! what an organisation adding its own bot means. With two bots of its own the block is ambiguous and the
//! validator says so, as it does for any block naming none.
//!
//! **Both ways out of the block end the call.** `completed` hangs up once the bot is done; `unavailable`,
//! which is what a removed operator's bot, a bot that will not answer or a conversation that runs out of time
//! all lead to, hangs up too. An organisation starts with nothing else a call could be sent to — no prompt,
//! no extension, no mailbox — so ending it is the one thing it can do, and it is what stops a call waiting on
//! a bot that is not there. Two hang-ups rather than one, so the call log says which way it left and an
//! administrator can rewire one without the other.

use siphon_pbx_flow::directory::{Directory, StaticDirectory};
use siphon_pbx_flow::ids::NodeId;
use siphon_pbx_flow::model::{Block, Edge, Flow, Inbound, Node, Position, VoiceBot, port};
use siphon_pbx_flow::validate::MAX_VOICE_SECS;
use tokio_postgres::GenericClient;

use crate::audit::Actor;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::flows::{self, PublishOutcome};
use crate::operators::SessionOperator;
use crate::{FlowId, TenantId, deployment_voice_bot, directory, tenants};

/// What the flow is called. The administrator can rename it like any flow.
pub const FLOW_NAME: &str = "Every call to the voice bot";

/// The entry block, the voice block and the two hang-ups.
const ENTRY: &str = "inbound";
const BOT: &str = "voice-bot";
const FINISHED: &str = "bot-finished";
const NO_BOT: &str = "no-bot";

/// The flow: every other number of the organisation into a voice block naming no bot, each of its ports to
/// a hang-up of its own.
///
/// The conversation may run as long as the validator allows any: a caller cut off mid-sentence by a limit
/// nobody chose is worse than a long call.
pub fn document(organisation_name: &str) -> Flow {
    let node = |id: &str, x: f64, y: f64, block: Block| Node {
        id: NodeId::from(id),
        position: Position { x, y },
        label: None,
        block,
    };
    let edge = |from: &str, port: &str, to: &str| Edge {
        from: NodeId::from(from),
        port: port.into(),
        to: NodeId::from(to),
    };
    Flow {
        name: FLOW_NAME.to_owned(),
        nodes: vec![
            node(
                ENTRY,
                40.0,
                160.0,
                Block::Inbound(Inbound {
                    numbers: Vec::new(),
                    ranges: Vec::new(),
                    catch_all: true,
                }),
            ),
            node(
                BOT,
                360.0,
                160.0,
                Block::VoiceBot(VoiceBot {
                    bot: None,
                    instructions: instructions(organisation_name),
                    max_secs: MAX_VOICE_SECS,
                    destinations: None,
                }),
            ),
            node(FINISHED, 680.0, 80.0, Block::HangUp),
            node(NO_BOT, 680.0, 240.0, Block::HangUp),
        ],
        edges: vec![
            edge(ENTRY, port::NEXT, BOT),
            edge(BOT, port::COMPLETED, FINISHED),
            edge(BOT, port::UNAVAILABLE, NO_BOT),
        ],
    }
}

/// What the bot is told: whose telephone it is answering, and to help.
fn instructions(organisation_name: &str) -> String {
    format!(
        "You answer the telephone for {organisation_name}. Greet the caller, find out what they need and \
         help them as well as you can. When the conversation is over, say goodbye."
    )
}

/// Give the organisation just created in `client`'s transaction its starting flow, when the operator's bot
/// is set and the setting is on; `None`, writing nothing, otherwise.
///
/// In the organisation's own transaction, so the two are committed together or not at all: an organisation
/// is never left without the flow it was meant to start with, nor a flow without its organisation.
///
/// The directory it is validated against is the organisation's as it stands inside that transaction, which
/// is empty — it was created a statement ago — but for the operator's bot. That is the one snapshot the flow
/// can be checked against here, since `directory::load` reads through connections of its own that cannot
/// see an organisation not yet committed.
pub(crate) async fn provision(
    client: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    organisation_name: &str,
) -> Result<Option<FlowId>> {
    let Some(bot) = deployment_voice_bot::for_new_organisation(client).await? else {
        return Ok(None);
    };
    let directory = StaticDirectory::new().with_deployment_voice_bot(bot.as_str());
    let record = flows::insert(
        client,
        Actor::Operator(by),
        tenant,
        &document(organisation_name),
    )
    .await?;
    let id = record.summary.id;
    match flows::publish_in(
        client,
        Actor::Operator(by),
        tenant,
        &id,
        record.summary.revision,
        &directory,
    )
    .await?
    {
        PublishOutcome::Published { .. } => Ok(Some(id)),
        // Cannot happen with the document above, and a test holds it to that; answered rather than
        // assumed, and the whole organisation goes with it rather than starting without the flow it was
        // promised.
        PublishOutcome::Refused { validation } => {
            tracing::error!(
                organisation = %tenant,
                issues = ?validation.issues,
                "the flow a new organisation starts with was refused by the validator, so the organisation was not created"
            );
            Err(Error::Invalid(
                "the flow a new organisation starts with did not validate, so the organisation was not created"
                    .to_owned(),
            ))
        }
    }
}

/// Give an organisation that exists the same flow a new one starts with, at the operator's explicit request.
///
/// **It needs only that the deployment has a voice bot.** The switch `default_flow_for_new_organisations`
/// says what an organisation created from now on starts with; this is the operator asking for the flow for
/// one organisation, so the switch neither allows nor forbids it.
///
/// Made through the same [`document`], `flows::insert` and `flows::publish_in` as a new organisation's own, in one
/// transaction, so the flow is either there and live or not there at all. It is validated against the
/// organisation's own directory (`directory::load`), the one snapshot its bot, its own bots and everything
/// else it has are read from; so an organisation with two bots of its own, which makes the unnamed voice
/// block ambiguous, is refused (`Error::Invalid`) rather than given a flow that picks one by chance.
///
/// Refused, with nothing written:
/// - [`Error::FlowExists`] when the organisation has a flow of this name, carrying its id so a retry of the
///   same request is recognisable. Checked and written under a lock of the organisation's own, so two
///   requests at once leave one flow and answer the other the same way;
/// - [`Error::NoDeploymentVoiceBot`] when there is no bot;
/// - [`Error::Conflict`] when another of its flows already holds every other number of the organisation,
///   in the publish's own words.
pub async fn apply_to_existing(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
) -> Result<FlowId> {
    let organisation = tenants::get(database, tenant).await?;
    let directory = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // One request at a time per organisation: the name check and the insert below are then one step, so a
    // second request finds the first one's flow instead of failing on the name.
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext($1))",
            &[&format!("default-flow:{tenant}")],
        )
        .await?;
    if let Some(id) = flows::id_by_name(&transaction, tenant, FLOW_NAME).await? {
        return Err(Error::FlowExists {
            id,
            name: FLOW_NAME.to_owned(),
        });
    }
    if directory.deployment_voice_bot().is_none() {
        return Err(Error::NoDeploymentVoiceBot);
    }
    let record = flows::insert(
        &transaction,
        Actor::Operator(by),
        tenant,
        &document(&organisation.organisation.name),
    )
    .await?;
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
        PublishOutcome::Published { .. } => {
            transaction.commit().await?;
            Ok(id)
        }
        PublishOutcome::Refused { validation } => {
            tracing::warn!(
                organisation = %tenant,
                issues = ?validation.issues,
                "the default flow was refused by the validator against the organisation's directory, so it was not applied"
            );
            Err(Error::Invalid(flows::refusal_message(&validation)))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use siphon_pbx_flow::directory::{Directory, StaticDirectory};
    use siphon_pbx_flow::executor::{Command, Outcome};
    use siphon_pbx_flow::ids::VoiceBotId;
    use siphon_pbx_flow::sim::{BotAnswer, Scenario, Simulation, simulate};
    use siphon_pbx_flow::validate::{IssueCode, validate};

    use super::*;

    const OPERATOR_BOT: &str = "operator-bot";

    fn provided() -> StaticDirectory {
        StaticDirectory::new().with_deployment_voice_bot(OPERATOR_BOT)
    }

    fn scenario(bot: Option<BotAnswer>) -> Scenario {
        let mut scenario: Scenario = serde_json::from_value(serde_json::json!({
            "start": "2026-10-21T15:28:00Z",
            "caller_number": "+15550142",
            "dialled_number": "+15550177",
        }))
        .expect("scenario");
        scenario.bot = bot;
        scenario
    }

    fn run(directory: &dyn Directory, bot: Option<BotAnswer>) -> Simulation {
        simulate(
            Arc::new(document("Example Office")),
            directory,
            &scenario(bot),
        )
        .expect("simulation")
    }

    fn hung_up_at(simulation: &Simulation) -> String {
        match &simulation.outcome {
            Outcome::HungUp { node } => node.to_string(),
            other => panic!("expected a hang-up, got {other:?}"),
        }
    }

    fn bot_started(simulation: &Simulation) -> Option<VoiceBotId> {
        simulation
            .commands
            .iter()
            .find_map(|timed| match &timed.command {
                Command::StartVoiceBot { bot, .. } => Some(bot.clone()),
                _ => None,
            })
    }

    #[test]
    fn the_flow_validates_against_a_new_organisation_with_the_operators_bot_without_a_word() {
        let flow = document("Example Office");
        let validation = validate(&flow, &provided());
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        assert!(validation.is_publishable());
        // It claims the catch-all and nothing else, so anything the administrator draws later wins over it.
        let claims = flows::inbound_claims(&flow).expect("claims");
        assert!(claims.catch_all);
        assert!(claims.numbers.is_empty() && claims.ranges.is_empty());
        // The control: against no bot anywhere it is still publishable, with the warning any unnamed block
        // gets, so the silence above is the operator's bot being there.
        let nowhere = validate(&flow, &StaticDirectory::new());
        assert_eq!(nowhere.with_code(IssueCode::NoVoiceBot).count(), 1);
        assert!(nowhere.is_publishable());
    }

    #[test]
    fn a_bot_that_finishes_the_conversation_leaves_by_completed_and_the_call_is_hung_up() {
        let finished = run(&provided(), Some(BotAnswer::Finishes { after_ms: 5_000 }));
        assert_eq!(bot_started(&finished), Some(VoiceBotId::from(OPERATOR_BOT)));
        assert_eq!(hung_up_at(&finished), FINISHED);
    }

    #[test]
    fn a_bot_that_cannot_serve_the_call_leaves_by_unavailable_and_the_call_is_hung_up() {
        for answer in [
            BotAnswer::Unavailable {
                reason: "the bot's socket would not open".to_owned(),
            },
            // Taken and never reported on: the block's own deadline ends it, not a call left waiting.
            BotAnswer::Silent,
        ] {
            let simulation = run(&provided(), Some(answer.clone()));
            assert_eq!(
                bot_started(&simulation),
                Some(VoiceBotId::from(OPERATOR_BOT)),
                "{answer:?}"
            );
            assert_eq!(hung_up_at(&simulation), NO_BOT, "{answer:?}");
        }
    }

    #[test]
    fn once_the_operators_bot_is_removed_the_call_is_hung_up_at_once_rather_than_left_waiting() {
        // What an organisation created with this flow gets after the operator removes the bot: no bot is
        // started, and the call ends straight away by the unavailable port.
        let scenario = scenario(Some(BotAnswer::Finishes { after_ms: 5_000 }));
        let removed = simulate(
            Arc::new(document("Example Office")),
            &StaticDirectory::new(),
            &scenario,
        )
        .expect("simulation");
        assert_eq!(bot_started(&removed), None);
        assert_eq!(hung_up_at(&removed), NO_BOT);
        assert_eq!(removed.ended_at, scenario.start);
        // The control: the same scenario with the bot there reaches it and finishes.
        assert_eq!(
            hung_up_at(&run(&provided(), scenario.bot.clone())),
            FINISHED
        );
    }

    #[test]
    fn an_organisation_that_sets_up_a_bot_of_its_own_reaches_that_one_instead() {
        let own = provided().with_voice_bot("assistant");
        let simulation = run(&own, Some(BotAnswer::Finishes { after_ms: 1_000 }));
        assert_eq!(
            bot_started(&simulation),
            Some(VoiceBotId::from("assistant"))
        );
        assert_eq!(hung_up_at(&simulation), FINISHED);
    }

    #[test]
    fn the_bot_is_told_whose_telephone_it_is_answering() {
        let simulation = run(&provided(), Some(BotAnswer::Finishes { after_ms: 1_000 }));
        let told = simulation
            .commands
            .iter()
            .find_map(|timed| match &timed.command {
                Command::StartVoiceBot { instructions, .. } => Some(instructions.clone()),
                _ => None,
            })
            .expect("a bot was started");
        assert!(told.contains("Example Office"), "{told}");
    }
}
