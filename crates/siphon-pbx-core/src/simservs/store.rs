//! Reading and changing an IMS line's simservs document, in the database.
//!
//! **The document is not stored.** Behaviour lives in the extension's forward columns, which the console and
//! the feature codes change too; the document is rendered from them on every request. What a client wrote
//! that the columns cannot say (rule ids, the targets as written, a rule that is switched off) is kept in
//! `simservs_rules` and `simservs_services` (migration 0118), and is believed only while the column still
//! agrees with it. A column changed elsewhere therefore renders canonically, and a stale row is ignored.
//!
//! Every request is one transaction with the extension's row locked, so the ETag a client checked is the
//! state it then changes, whatever else is changing the extension:
//!
//! 1. render the current document and its ETag (hex SHA-256 of the rendered document, unquoted);
//! 2. check `If-Match` and `If-None-Match` (412, or 304 for a GET);
//! 3. apply the selector operation to the tree and map the result onto the model, refusing what the PBX
//!    cannot do (409 `cannot-insert`, with a phrase);
//! 4. resolve every target and write the columns and the side tables;
//! 5. read the stored state back, render it, and compare it canonically with the tree that was put. **Any
//!    difference is a 409 and a rollback.** RFC 4825: a GET of the same URI must return what was PUT.
//!
//! A forward target is resolved like any other forward: an extension, or a number outside in international
//! form. A target that is a colleague's IMS line of the same organisation (by number, MSISDN or public
//! identity) becomes that extension. Emergency numbers are refused, and so is anything that is not a
//! telephone number (a voicemail URI, a SIP URI with a name).

use ring::digest;
use siphon_pbx_flow::ids::ExtensionId;
use tokio_postgres::GenericClient;

use super::error::XcapError;
use super::model::{
    AnonymousRule, CommunicationDiversion, DiversionCondition, DiversionRule, IdentityRestriction,
    IncomingBarring, PresentationBehaviour, Simservs,
};
use super::render;
use super::selector::{DeleteError, PutOutcome, SelectError, Selected, Selector};
use super::xml::Element;
use super::{ATTRIBUTE_CONTENT_TYPE, Document, ELEMENT_CONTENT_TYPE};
use crate::db::Database;
use crate::error::Error;
use crate::extensions::{self, CallForwarding};
use crate::ims_lines::{ServedLine, canonical_impu};
use crate::{TenantId, is_uuid};

/// What a client asks for.
#[derive(Debug, Clone, Copy)]
pub enum Operation<'a> {
    /// `GET` of the whole document.
    GetDocument,
    /// `GET` of an element or an attribute.
    GetNode(&'a Selector),
    /// `PUT` of the whole document: the body.
    PutDocument(&'a [u8]),
    /// `PUT` of an element: the selector and the body (one element).
    PutElement(&'a Selector, &'a [u8]),
    /// `PUT` of an attribute value: the selector and the body (the value).
    PutAttribute(&'a Selector, &'a [u8]),
    /// `DELETE` of an element or an attribute.
    DeleteNode(&'a Selector),
}

/// The conditional request headers, as received.
#[derive(Debug, Clone, Copy, Default)]
pub struct Preconditions<'a> {
    /// The `If-Match` value.
    pub if_match: Option<&'a str>,
    /// The `If-None-Match` value.
    pub if_none_match: Option<&'a str>,
}

/// The answer to a request that was carried out. Every ETag is the document's, unquoted: the
/// listener quotes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// A GET whose `If-None-Match` matched (304).
    NotModified {
        /// The document's ETag.
        etag: String,
    },
    /// A GET of the document.
    Document {
        /// The document's ETag.
        etag: String,
        /// The document, of [`super::CONTENT_TYPE`].
        body: String,
    },
    /// A GET of an element or an attribute.
    Node {
        /// The document's ETag.
        etag: String,
        /// [`ELEMENT_CONTENT_TYPE`] or [`ATTRIBUTE_CONTENT_TYPE`].
        content_type: &'static str,
        /// The element or the attribute value.
        body: String,
    },
    /// A PUT, now stored.
    Written {
        /// The ETag of the document as it now is.
        etag: String,
        /// Whether the node was new (201) rather than replaced (200).
        created: bool,
        /// The document as it now is.
        document: String,
    },
    /// A DELETE, now stored.
    Deleted {
        /// The ETag of the document as it now is.
        etag: String,
        /// The document as it now is.
        document: String,
    },
}

/// Why a request was not carried out. Nothing was changed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A conflict RFC 4825 describes: always a 409 with this as its body.
    #[error("{0}")]
    Xcap(XcapError),
    /// `If-Match` or `If-None-Match` did not allow it (412). Carries the document's current ETag.
    #[error("the precondition failed")]
    PreconditionFailed {
        /// The document's current ETag, unquoted.
        etag: String,
    },
    /// The element or attribute a GET or DELETE names is not there (404).
    #[error("{0}")]
    NotFound(String),
    /// The IMS line or its extension is gone, or the database failed.
    #[error(transparent)]
    Core(#[from] Error),
}

impl From<XcapError> for StoreError {
    fn from(error: XcapError) -> Self {
        Self::Xcap(error)
    }
}

fn constraint(phrase: impl Into<String>) -> StoreError {
    StoreError::Xcap(XcapError::ConstraintFailure {
        phrase: phrase.into(),
    })
}

/// A core error met while resolving what a client wrote: a refused value is the client's, as a constraint
/// failure with the reason; anything else is the server's.
fn judged(error: Error) -> StoreError {
    match error {
        Error::Invalid(phrase) => constraint(phrase),
        other => StoreError::Core(other),
    }
}

/// Carry out `operation` on the document of `line`, with its conditional headers.
pub async fn handle(
    database: &Database,
    line: &ServedLine,
    operation: Operation<'_>,
    preconditions: Preconditions<'_>,
) -> Result<Reply, StoreError> {
    if !is_uuid(line.tenant.as_str()) {
        return Err(Error::NotFound("organisation").into());
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await.map_err(Error::from)?;
    let reply = carry_out(&transaction, line, operation, preconditions).await?;
    transaction.commit().await.map_err(Error::from)?;
    Ok(reply)
}

/// The ETag of a rendered document: lower-case hex SHA-256.
pub fn etag_of(document: &str) -> String {
    let hash = digest::digest(&digest::SHA256, document.as_bytes());
    hash.as_ref().iter().fold(String::new(), |mut hex, byte| {
        hex.push_str(&format!("{byte:02x}"));
        hex
    })
}

/// Whether an `If-Match` or `If-None-Match` value names `etag`. `*` names any document, and every one that
/// is asked about exists. A weak validator (`W/"..."`) matches only when `weak` is allowed, which is the
/// weak comparison of RFC 9110 §8.8.3.2 that `If-None-Match` uses and `If-Match` does not.
fn names(header: &str, etag: &str, weak: bool) -> bool {
    header.split(',').map(str::trim).any(|candidate| {
        if candidate == "*" {
            return true;
        }
        let (is_weak, candidate) = match candidate.strip_prefix("W/") {
            Some(rest) => (true, rest),
            None => (false, candidate),
        };
        (weak || !is_weak) && candidate.trim_matches('"') == etag
    })
}

async fn carry_out(
    transaction: &impl GenericClient,
    line: &ServedLine,
    operation: Operation<'_>,
    preconditions: Preconditions<'_>,
) -> Result<Reply, StoreError> {
    let tenant = &line.tenant;
    let extension = &line.extension;
    let writing = !matches!(operation, Operation::GetDocument | Operation::GetNode(_));
    lock(transaction, tenant, extension, writing).await?;
    let current = read_model(transaction, tenant, extension).await?;
    let current_document = render::document(&current);
    let current_etag = etag_of(&current_document);

    if let Some(header) = preconditions.if_match
        && !names(header, &current_etag, false)
    {
        return Err(StoreError::PreconditionFailed { etag: current_etag });
    }
    if let Some(header) = preconditions.if_none_match
        && names(header, &current_etag, true)
    {
        return if writing {
            Err(StoreError::PreconditionFailed { etag: current_etag })
        } else {
            Ok(Reply::NotModified { etag: current_etag })
        };
    }

    let current_tree = current.to_tree();
    let (tree, created) = match operation {
        Operation::GetDocument => {
            return Ok(Reply::Document {
                etag: current_etag,
                body: current_document,
            });
        }
        Operation::GetNode(selector) => {
            return match selector.select(&current_tree) {
                Ok(Selected::Element(element)) => Ok(Reply::Node {
                    etag: current_etag,
                    content_type: ELEMENT_CONTENT_TYPE,
                    body: render::fragment(element),
                }),
                Ok(Selected::Attribute(value)) => Ok(Reply::Node {
                    etag: current_etag,
                    content_type: ATTRIBUTE_CONTENT_TYPE,
                    body: value.to_owned(),
                }),
                Err(SelectError::NoMatch) => Err(StoreError::NotFound(
                    "the selector matches nothing in this document".to_owned(),
                )),
                Err(SelectError::Ambiguous) => Err(StoreError::NotFound(
                    "the selector matches more than one element".to_owned(),
                )),
            };
        }
        Operation::PutDocument(body) => (Document::read(body)?.tree, false),
        Operation::PutElement(selector, body) => {
            let element = Element::parse(body).map_err(|error| XcapError::NotXmlFragment {
                phrase: Some(error.to_string()),
            })?;
            let mut tree = current_tree;
            let outcome = selector
                .put_element(&mut tree, element)
                .map_err(XcapError::from)?;
            (tree, outcome == PutOutcome::Created)
        }
        Operation::PutAttribute(selector, body) => {
            let value = std::str::from_utf8(body).map_err(|_| XcapError::NotXmlAttributeValue {
                phrase: Some("the attribute value is not UTF-8".to_owned()),
            })?;
            let mut tree = current_tree;
            let outcome = selector
                .put_attribute(&mut tree, value)
                .map_err(XcapError::from)?;
            (tree, outcome == PutOutcome::Created)
        }
        Operation::DeleteNode(selector) => {
            let mut tree = current_tree;
            match selector.delete(&mut tree) {
                Ok(()) => (tree, false),
                Err(DeleteError::NotFound) => {
                    return Err(StoreError::NotFound(
                        "the selector matches nothing in this document".to_owned(),
                    ));
                }
                Err(DeleteError::CannotDelete(phrase)) => {
                    return Err(XcapError::CannotDelete { phrase }.into());
                }
            }
        }
    };

    let wanted = Simservs::from_tree(&tree).map_err(XcapError::from)?;
    check_supported(&wanted)?;
    apply(transaction, line, &wanted).await?;

    let stored = read_model(transaction, tenant, extension).await?;
    // A GET of the same URI must return what was PUT: anything the stored state does not say is refused,
    // and the transaction is dropped unread.
    if !render::equivalent(&tree, &stored.to_tree()) {
        return Err(XcapError::CannotInsert {
            phrase:
                "the document would not read back as written: some part of it is not something \
                     this server can keep"
                    .to_owned(),
        }
        .into());
    }
    let document = render::document(&stored);
    let etag = etag_of(&document);
    Ok(if matches!(operation, Operation::DeleteNode(_)) {
        Reply::Deleted { etag, document }
    } else {
        Reply::Written {
            etag,
            created,
            document,
        }
    })
}

/// Take the extension's row, `FOR UPDATE` to change it and `FOR SHARE` to read it, after the IMS line it is
/// bound to (which a request about a line that has been unbound meanwhile then finds gone).
async fn lock(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    extension: &ExtensionId,
    writing: bool,
) -> Result<(), Error> {
    transaction
        .query_opt(
            "SELECT 1 FROM ims_lines WHERE tenant_id = $1::text::uuid AND extension_number = $2
             FOR SHARE",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("IMS line"))?;
    let mode = if writing { "UPDATE" } else { "SHARE" };
    transaction
        .query_opt(
            &format!(
                "SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2
                 FOR {mode}"
            ),
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    Ok(())
}

/// What the PBX cannot keep that the model can say. Originating identity presentation restriction is kept as
/// the extension's one default (`withhold_caller_id`), so what a document may say about it is that default and
/// nothing more: a document that switches the service off (`active="false"`) says something the column cannot
/// hold, and the stored default would then read back as on.
fn check_supported(model: &Simservs) -> Result<(), StoreError> {
    if !model.identity_restriction.active {
        return Err(XcapError::CannotInsert {
            phrase: "originating identity presentation restriction cannot be switched off: \
                     set its default-behaviour to presentation-not-restricted instead"
                .to_owned(),
        }
        .into());
    }
    Ok(())
}

/// One stored rule row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuleRow {
    pub kind: String,
    pub rule_id: String,
    pub target_as_written: String,
    pub resolved_target: String,
    pub deactivated: bool,
    pub audio_only: bool,
}

/// The URI a stored forward is rendered as when no row says how it was written.
fn canonical_target(stored: &str) -> String {
    if stored.starts_with('+') {
        format!("tel:{stored}")
    } else {
        stored.to_owned()
    }
}

/// Render what is stored: the forward columns, the rows beside them and whether the service is off.
///
/// A column is the truth. A row is used only while it still agrees (the resolved target it was written with
/// is what the column holds, and it is not deactivated); otherwise the rule is rendered from the column
/// alone, with a default id. A row with an empty column is a rule that is switched off, kept to be switched
/// on again, and shows only when it is deactivated or the service is off. The service is on whenever any
/// column holds a forward, whatever the row says.
pub(crate) fn assemble(
    forwarding: &CallForwarding,
    rows: &[RuleRow],
    service_switched_off: bool,
    withhold_caller_id: bool,
) -> Simservs {
    let any_forward =
        forwarding.always.is_some() || forwarding.busy.is_some() || forwarding.no_answer.is_some();
    let active = !service_switched_off || any_forward;
    let row_of = |kind: &str| rows.iter().find(|row| row.kind == kind);
    let taken = |kind: &str| -> Vec<&str> {
        rows.iter()
            .filter(|row| row.kind != kind)
            .map(|row| row.rule_id.as_str())
            .collect()
    };
    let mut rules: Vec<DiversionRule> = Vec::new();
    for (kind, condition, column, default_id) in [
        (
            "always",
            DiversionCondition::Unconditional,
            &forwarding.always,
            "cfu",
        ),
        ("busy", DiversionCondition::Busy, &forwarding.busy, "cfb"),
        (
            "no_answer",
            DiversionCondition::NoAnswer,
            &forwarding.no_answer,
            "cfnr",
        ),
    ] {
        let row = row_of(kind);
        match (column, row) {
            (Some(stored), Some(row)) if !row.deactivated && &row.resolved_target == stored => {
                rules.push(DiversionRule {
                    identifier: row.rule_id.clone(),
                    condition,
                    deactivated: false,
                    audio_only: row.audio_only,
                    target: row.target_as_written.clone(),
                });
            }
            (Some(stored), _) => {
                let others = taken(kind);
                let mut identifier = default_id.to_owned();
                let mut suffix = 2;
                while others.contains(&identifier.as_str()) {
                    identifier = format!("{default_id}-{suffix}");
                    suffix += 1;
                }
                rules.push(DiversionRule {
                    identifier,
                    condition,
                    deactivated: false,
                    audio_only: false,
                    target: canonical_target(stored),
                });
            }
            (None, Some(row)) if row.deactivated || !active => {
                rules.push(DiversionRule {
                    identifier: row.rule_id.clone(),
                    condition,
                    deactivated: row.deactivated,
                    audio_only: row.audio_only,
                    target: row.target_as_written.clone(),
                });
            }
            (None, _) => {}
        }
    }
    // Not reachable and not registered ride on the no-answer rule: they show only while it is there with
    // the same target and the same switch, which is what the model requires of them.
    let no_answer = rules
        .iter()
        .find(|rule| rule.condition == DiversionCondition::NoAnswer)
        .cloned();
    if let Some(no_answer) = no_answer {
        for (kind, condition) in [
            ("not_reachable", DiversionCondition::NotReachable),
            ("not_registered", DiversionCondition::NotRegistered),
        ] {
            if let Some(row) = row_of(kind)
                && row.target_as_written == no_answer.target
                && row.deactivated == no_answer.deactivated
            {
                rules.push(DiversionRule {
                    identifier: row.rule_id.clone(),
                    condition,
                    deactivated: row.deactivated,
                    audio_only: row.audio_only,
                    target: row.target_as_written.clone(),
                });
            }
        }
    }
    Simservs {
        communication_diversion: CommunicationDiversion {
            active,
            no_reply_timer_seconds: u32::from(forwarding.no_answer_seconds),
            rules,
        },
        identity_restriction: IdentityRestriction {
            active: true,
            default_behaviour: if withhold_caller_id {
                PresentationBehaviour::Restricted
            } else {
                PresentationBehaviour::NotRestricted
            },
        },
        // Set by the caller, which has the barring row: it needs the diversion rule ids this has just chosen.
        incoming_barring: IncomingBarring::default(),
    }
}

/// What an XCAP client wrote for the anonymous communication rejection rule that the extension's
/// `reject_anonymous` column cannot say (`simservs_barring`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BarringRow {
    /// The rule's id, `None` for a service written with no rule.
    pub rule_id: Option<String>,
    /// The rule is switched off.
    pub deactivated: bool,
    /// The service is switched on.
    pub service_active: bool,
}

impl BarringRow {
    /// Whether what this row says is a rule that rejects anonymous callers, which the column then agrees
    /// with only while it is on.
    fn rejects(&self) -> bool {
        self.service_active && self.rule_id.is_some() && !self.deactivated
    }
}

/// The rule id the PBX gives its own rendering of the rejection rule.
const DEFAULT_REJECTION_RULE_ID: &str = "acr";

/// Render the stored rejection: the column is the truth. A row is used only while it agrees with it. A
/// column that is on renders the rule on, with the id the client wrote when the row says the same, and
/// `acr` (made unique among `taken`) otherwise. A column that is off renders nothing, unless the row is a
/// rule or a service that is switched off, which is kept to be switched on again.
pub(crate) fn assemble_barring(
    reject_anonymous: bool,
    row: Option<&BarringRow>,
    taken: &[&str],
) -> IncomingBarring {
    let unique = |preferred: &str| {
        let mut identifier = preferred.to_owned();
        let mut suffix = 2;
        while taken.contains(&identifier.as_str()) {
            identifier = format!("{preferred}-{suffix}");
            suffix += 1;
        }
        identifier
    };
    if reject_anonymous {
        let identifier = match row
            .filter(|row| row.rejects())
            .and_then(|row| row.rule_id.as_deref())
        {
            Some(written) if !taken.contains(&written) => written.to_owned(),
            _ => unique(DEFAULT_REJECTION_RULE_ID),
        };
        return IncomingBarring {
            active: true,
            reject_anonymous: Some(AnonymousRule {
                identifier,
                deactivated: false,
            }),
        };
    }
    match row.filter(|row| !row.rejects()) {
        Some(row) => IncomingBarring {
            active: row.service_active,
            reject_anonymous: row.rule_id.as_deref().map(|written| AnonymousRule {
                identifier: unique(written),
                deactivated: row.deactivated,
            }),
        },
        None => IncomingBarring::default(),
    }
}

async fn read_model(
    client: &impl GenericClient,
    tenant: &TenantId,
    extension: &ExtensionId,
) -> Result<Simservs, Error> {
    let forwarding = extensions::forwarding_of(client, tenant, extension).await?;
    let rows = client
        .query(
            "SELECT kind, rule_id, target_as_written, resolved_target, deactivated, audio_only
             FROM simservs_rules WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await?
        .iter()
        .map(|row| RuleRow {
            kind: row.get(0),
            rule_id: row.get(1),
            target_as_written: row.get(2),
            resolved_target: row.get(3),
            deactivated: row.get(4),
            audio_only: row.get(5),
        })
        .collect::<Vec<_>>();
    let switched_off: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM simservs_services
                            WHERE tenant_id = $1::text::uuid AND extension_number = $2)",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await?
        .get(0);
    let withhold_caller_id = extensions::withhold_caller_id_of(client, tenant, extension).await?;
    let mut model = assemble(&forwarding, &rows, switched_off, withhold_caller_id);
    let reject_anonymous = extensions::reject_anonymous_of(client, tenant, extension).await?;
    let barring = client
        .query_opt(
            "SELECT rule_id, deactivated, service_active FROM simservs_barring
             WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await?
        .map(|row| BarringRow {
            rule_id: row.get(0),
            deactivated: row.get(1),
            service_active: row.get(2),
        });
    let taken: Vec<&str> = model
        .communication_diversion
        .rules
        .iter()
        .map(|rule| rule.identifier.as_str())
        .collect();
    model.incoming_barring = assemble_barring(reject_anonymous, barring.as_ref(), &taken);
    Ok(model)
}

fn kind_of(condition: DiversionCondition) -> &'static str {
    match condition {
        DiversionCondition::Unconditional => "always",
        DiversionCondition::Busy => "busy",
        DiversionCondition::NoAnswer => "no_answer",
        DiversionCondition::NotReachable => "not_reachable",
        DiversionCondition::NotRegistered => "not_registered",
    }
}

/// Resolve every target, then write the forward columns and the rows. The columns hold a rule only while it
/// is switched on and the service is on; a rule that is off is still resolved, so what is parked is a
/// target that could be switched on.
async fn apply(
    transaction: &impl GenericClient,
    line: &ServedLine,
    model: &Simservs,
) -> Result<(), StoreError> {
    let tenant = &line.tenant;
    let extension = &line.extension;
    let diversion = &model.communication_diversion;
    let mut forwarding = CallForwarding {
        always: None,
        busy: None,
        no_answer: None,
        no_answer_seconds: u16::try_from(diversion.no_reply_timer_seconds)
            .map_err(|_| constraint("the no-reply timer is out of range"))?,
    };
    let mut resolved_no_answer: Option<String> = None;
    let mut rows: Vec<RuleRow> = Vec::new();
    for rule in diversion
        .rules
        .iter()
        .filter(|rule| !is_follower(rule.condition))
    {
        let kind = kind_of(rule.condition);
        let resolved = resolve_target(transaction, tenant, extension, kind, &rule.target).await?;
        if !rule.deactivated && diversion.active {
            let slot = match rule.condition {
                DiversionCondition::Unconditional => &mut forwarding.always,
                DiversionCondition::Busy => &mut forwarding.busy,
                _ => &mut forwarding.no_answer,
            };
            *slot = Some(resolved.clone());
        }
        if rule.condition == DiversionCondition::NoAnswer {
            resolved_no_answer = Some(resolved.clone());
        }
        rows.push(row_of_rule(kind, rule, resolved));
    }
    for rule in diversion
        .rules
        .iter()
        .filter(|rule| is_follower(rule.condition))
    {
        // The model has already required a no-answer rule with this target; this is the same fact as the
        // columns see it.
        let resolved = resolved_no_answer.clone().ok_or_else(|| {
            constraint("a not-reachable or not-registered diversion needs a no-answer diversion")
        })?;
        rows.push(row_of_rule(kind_of(rule.condition), rule, resolved));
    }
    extensions::write_forwarding(transaction, tenant, extension, &forwarding)
        .await
        .map_err(judged)?;
    transaction
        .execute(
            "DELETE FROM simservs_rules WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await
        .map_err(Error::from)?;
    for row in &rows {
        transaction
            .execute(
                "INSERT INTO simservs_rules
                   (tenant_id, extension_number, kind, rule_id, target_as_written, resolved_target,
                    deactivated, audio_only)
                 VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &tenant.as_str(),
                    &extension.as_str(),
                    &row.kind,
                    &row.rule_id,
                    &row.target_as_written,
                    &row.resolved_target,
                    &row.deactivated,
                    &row.audio_only,
                ],
            )
            .await
            .map_err(Error::from)?;
    }
    transaction
        .execute(
            "DELETE FROM simservs_services
             WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await
        .map_err(Error::from)?;
    if !diversion.active {
        transaction
            .execute(
                "INSERT INTO simservs_services (tenant_id, extension_number)
                 VALUES ($1::text::uuid, $2)",
                &[&tenant.as_str(), &extension.as_str()],
            )
            .await
            .map_err(Error::from)?;
    }
    let withhold =
        model.identity_restriction.default_behaviour == PresentationBehaviour::Restricted;
    let (before, after) =
        extensions::write_withhold_caller_id(transaction, tenant, extension, withhold)
            .await
            .map_err(judged)?;
    if before != after {
        tracing::info!(
            organisation = %tenant,
            extension = extension.as_str(),
            withhold_caller_id = after,
            "an XCAP client changed the line's default caller ID restriction"
        );
    }
    let barring = &model.incoming_barring;
    let (before, after) = extensions::write_reject_anonymous(
        transaction,
        tenant,
        extension,
        barring.rejects_anonymous(),
    )
    .await
    .map_err(judged)?;
    if before != after {
        tracing::info!(
            organisation = %tenant,
            extension = extension.as_str(),
            reject_anonymous = after,
            "an XCAP client changed whether the line rejects anonymous callers"
        );
    }
    transaction
        .execute(
            "DELETE FROM simservs_barring WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await
        .map_err(Error::from)?;
    if barring.reject_anonymous.is_some() || !barring.active {
        let rule = barring.reject_anonymous.as_ref();
        transaction
            .execute(
                "INSERT INTO simservs_barring
                   (tenant_id, extension_number, rule_id, deactivated, service_active)
                 VALUES ($1::text::uuid, $2, $3, $4, $5)",
                &[
                    &tenant.as_str(),
                    &extension.as_str(),
                    &rule.map(|rule| rule.identifier.as_str()),
                    &rule.is_some_and(|rule| rule.deactivated),
                    &barring.active,
                ],
            )
            .await
            .map_err(Error::from)?;
    }
    Ok(())
}

fn is_follower(condition: DiversionCondition) -> bool {
    matches!(
        condition,
        DiversionCondition::NotReachable | DiversionCondition::NotRegistered
    )
}

fn row_of_rule(kind: &str, rule: &DiversionRule, resolved: String) -> RuleRow {
    RuleRow {
        kind: kind.to_owned(),
        rule_id: rule.identifier.clone(),
        target_as_written: rule.target.clone(),
        resolved_target: resolved,
        deactivated: rule.deactivated,
        audio_only: rule.audio_only,
    }
}

/// What a forward target is, before the database is asked anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetNumber {
    /// A SIP URI to look up as a colleague's public identity first, canonical, if the target is one.
    pub identity: Option<String>,
    /// The number it names, `+` and digits or plain digits, with the visual separators removed. `None` for
    /// a SIP URI whose user is not a number: only an identity can then name a colleague.
    pub number: Option<String>,
}

const NOT_A_NUMBER: &str = "a forward target must be a telephone number or an extension; voicemail, \
                            service and other URIs are not supported";

fn number_text(text: &str) -> Option<String> {
    let cleaned: String = if text.starts_with('+') {
        text.chars()
            .filter(|character| !matches!(character, '-' | '.' | '(' | ')'))
            .collect()
    } else {
        text.to_owned()
    };
    let digits = cleaned.strip_prefix('+').unwrap_or(&cleaned);
    (!digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit()))
        .then_some(cleaned)
}

/// Read a `forward-to` target as written: `tel:`, `sip:` or `sips:` (with or without `;user=phone`), or
/// plain digits.
pub(crate) fn target_number(written: &str) -> Result<TargetNumber, String> {
    let text = written.trim();
    let lowered = text.to_ascii_lowercase();
    if let Some(rest) = lowered.strip_prefix("tel:") {
        let mut parts = rest.split(';');
        let number = parts.next().unwrap_or_default();
        if parts.any(|parameter| parameter.starts_with("phone-context")) {
            return Err(
                "a tel: target with a phone-context is not supported: write the number in \
                 international form"
                    .to_owned(),
            );
        }
        let number = number_text(number).ok_or_else(|| NOT_A_NUMBER.to_owned())?;
        return Ok(TargetNumber {
            identity: None,
            number: Some(number),
        });
    }
    if lowered.starts_with("sip:") || lowered.starts_with("sips:") {
        let identity = canonical_impu(text).ok();
        let rest = text
            .split_once(':')
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        let user = rest
            .split_once('@')
            .map(|(user, _)| user.split(';').next().unwrap_or_default())
            .unwrap_or_default();
        let number = number_text(user);
        if identity.is_none() && number.is_none() {
            return Err(NOT_A_NUMBER.to_owned());
        }
        return Ok(TargetNumber { identity, number });
    }
    match number_text(text) {
        Some(number) => Ok(TargetNumber {
            identity: None,
            number: Some(number),
        }),
        None => Err(NOT_A_NUMBER.to_owned()),
    }
}

/// What a target is stored as in a forward column: judged like any other forward, and a colleague's IMS line
/// of the organisation becomes that extension.
async fn resolve_target(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    own: &ExtensionId,
    kind: &str,
    written: &str,
) -> Result<String, StoreError> {
    let target = target_number(written).map_err(constraint)?;
    // Whose line is it? A public identity names a colleague whatever its user part is.
    if let Some(impu) = &target.identity
        && let Some(colleague) = colleague_by(transaction, tenant, Some(impu), None).await?
    {
        return extensions::validate_forward_target(transaction, tenant, own, kind, &colleague)
            .await
            .map_err(judged);
    }
    let Some(number) = target.number else {
        return Err(constraint(NOT_A_NUMBER));
    };
    let typed = extensions::read_dialled_target(transaction, tenant, &number)
        .await
        .map_err(judged)?;
    let candidate = if typed.starts_with('+') {
        colleague_by(transaction, tenant, None, Some(&typed))
            .await?
            .unwrap_or(typed)
    } else {
        typed
    };
    extensions::validate_forward_target(transaction, tenant, own, kind, &candidate)
        .await
        .map_err(judged)
}

/// The extension of this organisation whose IMS line has this public identity or this number.
async fn colleague_by(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    impu: Option<&str>,
    msisdn: Option<&str>,
) -> Result<Option<String>, Error> {
    Ok(transaction
        .query_opt(
            "SELECT extension_number FROM ims_lines
             WHERE tenant_id = $1::text::uuid AND (impu = $2 OR msisdn = $3)
             ORDER BY (impu = $2) DESC NULLS LAST
             LIMIT 1",
            &[&tenant.as_str(), &impu, &msisdn],
        )
        .await?
        .map(|row| row.get(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forwarding(
        always: Option<&str>,
        busy: Option<&str>,
        no_answer: Option<&str>,
    ) -> CallForwarding {
        CallForwarding {
            always: always.map(str::to_owned),
            busy: busy.map(str::to_owned),
            no_answer: no_answer.map(str::to_owned),
            no_answer_seconds: 20,
        }
    }

    fn row(kind: &str, id: &str, written: &str, resolved: &str, deactivated: bool) -> RuleRow {
        RuleRow {
            kind: kind.to_owned(),
            rule_id: id.to_owned(),
            target_as_written: written.to_owned(),
            resolved_target: resolved.to_owned(),
            deactivated,
            audio_only: false,
        }
    }

    #[test]
    fn the_stored_default_renders_as_the_oir_default_behaviour() {
        let restricted = assemble(&forwarding(None, None, None), &[], false, true);
        assert_eq!(
            restricted.identity_restriction,
            IdentityRestriction {
                active: true,
                default_behaviour: PresentationBehaviour::Restricted
            }
        );
        // The control: the column off renders what it always did.
        let presented = assemble(&forwarding(None, None, None), &[], false, false);
        assert_eq!(
            presented.identity_restriction,
            IdentityRestriction::default()
        );
    }

    #[test]
    fn a_document_that_switches_the_restriction_service_off_is_refused_and_one_that_sets_it_is_not()
    {
        let model = |active, default_behaviour| Simservs {
            identity_restriction: IdentityRestriction {
                active,
                default_behaviour,
            },
            ..Simservs::default()
        };
        assert!(check_supported(&model(false, PresentationBehaviour::Restricted)).is_err());
        assert!(check_supported(&model(false, PresentationBehaviour::NotRestricted)).is_err());
        assert!(check_supported(&model(true, PresentationBehaviour::Restricted)).is_ok());
        assert!(check_supported(&model(true, PresentationBehaviour::NotRestricted)).is_ok());
    }

    #[test]
    fn the_etag_is_the_sha_256_of_the_document() {
        // SHA-256 of "abc", FIPS 180-2 appendix B.1.
        assert_eq!(
            etag_of("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn conditional_headers_name_an_etag_quoted_listed_or_starred() {
        assert!(names("\"abc\"", "abc", false));
        assert!(names("\"x\", \"abc\"", "abc", false));
        assert!(names("*", "abc", false));
        assert!(!names("\"abd\"", "abc", false));
        // A weak validator matches only for the weak comparison.
        assert!(!names("W/\"abc\"", "abc", false));
        assert!(names("W/\"abc\"", "abc", true));
    }

    #[test]
    fn a_column_with_no_row_renders_with_a_default_id_and_a_uri() {
        let model = assemble(
            &forwarding(Some("+15550100"), Some("201"), None),
            &[],
            false,
            false,
        );
        let rules = &model.communication_diversion.rules;
        assert_eq!(rules.len(), 2);
        assert_eq!(
            (rules[0].identifier.as_str(), rules[0].target.as_str()),
            ("cfu", "tel:+15550100")
        );
        assert_eq!(
            (rules[1].identifier.as_str(), rules[1].target.as_str()),
            ("cfb", "201")
        );
    }

    #[test]
    fn a_row_that_agrees_with_its_column_is_rendered_as_written() {
        let rows = [row(
            "always",
            "mine",
            "sip:+15550100@x.test;user=phone",
            "+15550100",
            false,
        )];
        let model = assemble(
            &forwarding(Some("+15550100"), None, None),
            &rows,
            false,
            false,
        );
        let rule = &model.communication_diversion.rules[0];
        assert_eq!(rule.identifier, "mine");
        assert_eq!(rule.target, "sip:+15550100@x.test;user=phone");
    }

    #[test]
    fn a_row_the_column_has_moved_away_from_is_ignored() {
        let rows = [row("always", "mine", "tel:+15550100", "+15550100", false)];
        let model = assemble(
            &forwarding(Some("+15550199"), None, None),
            &rows,
            false,
            false,
        );
        let rule = &model.communication_diversion.rules[0];
        assert_eq!(rule.identifier, "cfu");
        assert_eq!(rule.target, "tel:+15550199");
        // A forward the console cleared leaves a row that does not show.
        let cleared = assemble(&forwarding(None, None, None), &rows, false, false);
        assert!(cleared.communication_diversion.rules.is_empty());
    }

    #[test]
    fn a_deactivated_row_shows_with_an_empty_column_and_a_column_set_since_wins() {
        let rows = [row("busy", "parked", "tel:+15550100", "+15550100", true)];
        let off = assemble(&forwarding(None, None, None), &rows, false, false);
        let rule = &off.communication_diversion.rules[0];
        assert!(rule.deactivated);
        assert_eq!(rule.target, "tel:+15550100");
        let taken = assemble(&forwarding(None, Some("202"), None), &rows, false, false);
        let rule = &taken.communication_diversion.rules[0];
        assert!(!rule.deactivated);
        assert_eq!(rule.target, "202");
    }

    #[test]
    fn a_switched_off_service_shows_its_parked_rules_until_a_column_is_set() {
        let rows = [row("always", "a", "tel:+15550100", "+15550100", false)];
        let off = assemble(&forwarding(None, None, None), &rows, true, false);
        assert!(!off.communication_diversion.active);
        assert_eq!(off.communication_diversion.rules.len(), 1);
        assert!(!off.communication_diversion.rules[0].deactivated);
        // The positive control: a forward set from elsewhere switches it back on, and the stale parked
        // row is not shown beside it.
        let on = assemble(&forwarding(None, Some("202"), None), &rows, true, false);
        assert!(on.communication_diversion.active);
        assert_eq!(on.communication_diversion.rules.len(), 1);
        assert_eq!(on.communication_diversion.rules[0].target, "202");
    }

    #[test]
    fn not_reachable_shows_only_beside_a_no_answer_rule_with_the_same_target_and_switch() {
        let rows = [
            row("no_answer", "n", "tel:+15550100", "+15550100", false),
            row("not_reachable", "r", "tel:+15550100", "+15550100", false),
        ];
        let model = assemble(
            &forwarding(None, None, Some("+15550100")),
            &rows,
            false,
            false,
        );
        assert_eq!(model.communication_diversion.rules.len(), 2);
        model.communication_diversion.validate().expect("valid");
        // The console moved the no-answer forward: the follower is stale and goes with it.
        let moved = assemble(
            &forwarding(None, None, Some("+15550199")),
            &rows,
            false,
            false,
        );
        assert_eq!(moved.communication_diversion.rules.len(), 1);
        moved.communication_diversion.validate().expect("valid");
    }

    #[test]
    fn a_default_id_does_not_collide_with_a_stored_one() {
        let rows = [row("busy", "cfu", "tel:+15550100", "+15550100", false)];
        let model = assemble(
            &forwarding(Some("+15550199"), Some("+15550100"), None),
            &rows,
            false,
            false,
        );
        let ids: Vec<&str> = model
            .communication_diversion
            .rules
            .iter()
            .map(|rule| rule.identifier.as_str())
            .collect();
        assert_eq!(ids, ["cfu-2", "cfu"]);
        model.communication_diversion.validate().expect("valid");
    }

    #[test]
    fn targets_are_read_as_numbers_in_every_spelling() {
        for (written, expected) in [
            ("tel:+1-555-0100", "+15550100"),
            ("tel:+15550100;phone-context=ignored", "ERR"),
            ("sip:+15550100@pbx.example.test;user=phone", "+15550100"),
            ("sips:201@pbx.example.test", "201"),
            ("0201234", "0201234"),
            ("+15550100", "+15550100"),
        ] {
            let read = target_number(written);
            if expected == "ERR" {
                assert!(read.is_err(), "{written}");
            } else {
                assert_eq!(
                    read.expect(written).number.as_deref(),
                    Some(expected),
                    "{written}"
                );
            }
        }
    }

    #[test]
    fn what_is_not_a_number_is_refused_with_a_reason_and_a_number_is_not() {
        for written in ["*72", "#31#", "tel:*72", "hello"] {
            let error = target_number(written).expect_err(written);
            assert!(error.contains("telephone number"), "{written}: {error}");
        }
        // A SIP URI with a name reads as no number: it can only be a colleague's public identity, and the
        // store refuses it with the same reason when it is nobody's.
        for written in [
            "sip:voicemail@pbx.example.test",
            "sip:vm-201@pbx.example.test",
        ] {
            assert_eq!(target_number(written).expect(written).number, None);
        }
        assert!(target_number("sip:201@pbx.example.test").is_ok());
        // A SIP identity with a name is kept to be looked up as a colleague's public identity.
        let named = target_number("sip:alice@ims.example.test").expect("identity");
        assert_eq!(
            named.identity.as_deref(),
            Some("sip:alice@ims.example.test")
        );
        assert_eq!(named.number, None);
    }

    #[test]
    fn a_stored_model_always_reads_back_as_a_valid_one() {
        let model = assemble(
            &forwarding(Some("201"), Some("+15550100"), Some("202")),
            &[],
            false,
            false,
        );
        let tree = model.to_tree();
        assert_eq!(Simservs::from_tree(&tree).expect("maps"), model);
    }

    fn barring_row(rule_id: Option<&str>, deactivated: bool, service_active: bool) -> BarringRow {
        BarringRow {
            rule_id: rule_id.map(str::to_owned),
            deactivated,
            service_active,
        }
    }

    #[test]
    fn the_rejection_column_renders_the_rule_with_the_id_the_client_wrote_while_the_row_agrees() {
        let written = barring_row(Some("rule1"), false, true);
        let on = assemble_barring(true, Some(&written), &[]);
        assert!(on.rejects_anonymous());
        assert_eq!(
            on.reject_anonymous.map(|rule| rule.identifier),
            Some("rule1".to_owned())
        );
        // The column on with no row, or with a row that says the rule is switched off: the default id.
        for row in [None, Some(barring_row(Some("rule1"), true, true))] {
            let on = assemble_barring(true, row.as_ref(), &[]);
            assert_eq!(
                on.reject_anonymous.map(|rule| rule.identifier),
                Some("acr".to_owned())
            );
            assert!(on.active);
        }
        // The control: the column off, with a row of a rule that is on, is a row gone stale: nothing is rendered.
        let off = assemble_barring(false, Some(&written), &[]);
        assert_eq!(off, IncomingBarring::default());
    }

    #[test]
    fn a_switched_off_rule_or_service_is_kept_to_be_switched_on_again() {
        let deactivated = assemble_barring(false, Some(&barring_row(Some("r"), true, true)), &[]);
        assert!(deactivated.active && !deactivated.rejects_anonymous());
        assert!(
            deactivated
                .reject_anonymous
                .is_some_and(|rule| rule.deactivated)
        );
        let service_off = assemble_barring(false, Some(&barring_row(None, false, false)), &[]);
        assert!(!service_off.active && service_off.reject_anonymous.is_none());
        // And the document that renders it reads back as the same model.
        let model = Simservs {
            incoming_barring: assemble_barring(
                false,
                Some(&barring_row(Some("r"), true, false)),
                &[],
            ),
            ..Simservs::default()
        };
        assert_eq!(Simservs::from_tree(&model.to_tree()).expect("maps"), model);
    }

    #[test]
    fn the_rejection_rule_never_takes_the_id_of_a_diversion_rule() {
        let on = assemble_barring(true, None, &["acr", "acr-2"]);
        assert_eq!(
            on.reject_anonymous.map(|rule| rule.identifier),
            Some("acr-3".to_owned())
        );
        let written = barring_row(Some("cfu"), false, true);
        let on = assemble_barring(true, Some(&written), &["cfu"]);
        assert_eq!(
            on.reject_anonymous.map(|rule| rule.identifier),
            Some("acr".to_owned())
        );
    }
}
