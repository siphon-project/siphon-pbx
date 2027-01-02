//! Extensions: the internal numbers people and phones answer on.
//!
//! An extension's number is its identity (flows and queues name extensions by number), so it is
//! fixed once created; renumbering is creating the new number and deleting the old one.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::directory::{
    DEFAULT_FORWARD_NO_ANSWER_SECS, FORWARD_NO_ANSWER_SECS, ForwardTarget, Forwarding,
};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId};
use siphon_pbx_flow::model::{
    CallHandlingChange, FlowDirection, ForwardKind, Reference, ToggleSetting,
};
use siphon_pbx_flow::numbers::{self, NumberPlan};
use tokio_postgres::GenericClient;

use crate::access::Viewer;
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, parse_stored};
use crate::flows;
use crate::mailboxes;
use crate::references::ensure_unused;
use crate::{FlowId, TenantId, UserId, clean_name, is_uuid};

/// The shortest and longest extension numbers.
pub const NUMBER_DIGITS: std::ops::RangeInclusive<usize> = 2..=6;

/// An extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    pub number: ExtensionId,
    pub name: String,
    /// The mailbox of its own, or `None` when an administrator took it away. Every extension is
    /// created with one; a flow sends a caller to it by ringing the extension and falling through to
    /// the ringing extension's mailbox.
    #[serde(default)]
    pub mailbox: Option<MailboxId>,
    /// The user who holds it, if anybody does: a member sees the voicemail of the extensions they hold.
    #[serde(default)]
    pub holder: Option<UserId>,
    /// The number a call placed from this extension shows the called party: one of the organisation's own
    /// numbers, or `None` for the trunk's own. Never the bare extension, which a carrier cannot place.
    #[serde(default)]
    pub outbound_caller_id: Option<String>,
    /// The outbound flow a call placed from this extension runs, or `None` for the organisation's own. A
    /// flow that refuses what the extension may not call (abroad, premium numbers) is how that is said: there
    /// is no second set of rules beside the flows.
    #[serde(default)]
    pub outbound_flow_id: Option<FlowId>,
    /// Whether its phone may register. Off, siphon-sip finds no credential for it, so its REGISTER is
    /// refused; the bindings it held are removed and nothing is rung or accepted for it, though the
    /// extension stays a valid target (it reads as unavailable) and its credential is kept, so switching
    /// it back on restores the phone with the password it has.
    #[serde(default = "registration_allowed_by_default")]
    pub registration_allowed: bool,
    /// Do-not-disturb: its phone is not rung, and a call placed to it takes the flow's `unavailable` port
    /// (a direct dial goes to its mailbox). It reads as unavailable to a status block, a queue and a ring
    /// group.
    #[serde(default)]
    pub do_not_disturb: bool,
    /// Withhold the caller ID by default (TS 24.607 originating identification restriction): a call this
    /// extension places is anonymous to whoever it reaches unless the call itself carries `Privacy: none`.
    /// An emergency call always presents. Settable from the console and the API, and from the handset over
    /// XCAP for an IMS line.
    #[serde(default)]
    pub withhold_caller_id: bool,
    /// Reject calls from anonymous callers (TS 24.611 anonymous communication rejection): a call placed to
    /// this extension itself whose caller withheld their identity is refused `433 Anonymity Disallowed`
    /// before its forwards and do-not-disturb are read. A ring group or queue it is a member of is not the
    /// extension itself: the group skips it for such a caller. Settable from the console and the API, and
    /// from the handset over XCAP for an IMS line.
    #[serde(default)]
    pub reject_anonymous: bool,
    /// Where it sends its calls on.
    #[serde(default)]
    pub forwarding: CallForwarding,
}

/// What an extension forwards, as the console and the API write it: each target is an extension number of
/// the organisation, or a number outside in international form (a `+` and the digits), or `null` for none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallForwarding {
    /// Every call, without ringing the phone.
    #[serde(default)]
    pub always: Option<String>,
    /// A call that finds the phone on another call.
    #[serde(default)]
    pub busy: Option<String>,
    /// A call the phone rings for [`Self::no_answer_seconds`] without being answered, or cannot ring at all.
    #[serde(default)]
    pub no_answer: Option<String>,
    /// How long the phone rings before the no-answer forward is taken: 5 to 180 seconds, 20 if not given.
    #[serde(default = "default_no_answer_seconds")]
    pub no_answer_seconds: u16,
}

fn default_no_answer_seconds() -> u16 {
    DEFAULT_FORWARD_NO_ANSWER_SECS
}

impl Default for CallForwarding {
    fn default() -> Self {
        Self {
            always: None,
            busy: None,
            no_answer: None,
            no_answer_seconds: DEFAULT_FORWARD_NO_ANSWER_SECS,
        }
    }
}

impl CallForwarding {
    /// The three targets with the kind of forward each is, for the checks and the audit record.
    fn targets(&self) -> [(&'static str, Option<&str>); 3] {
        [
            ("always", self.always.as_deref()),
            ("busy", self.busy.as_deref()),
            ("no_answer", self.no_answer.as_deref()),
        ]
    }

    /// The forwarding a flow reads, from what is stored. A stored target that does not read back as one is
    /// [`Error::Corrupt`], never a quietly dropped forward.
    pub fn for_flow(&self) -> Result<Forwarding> {
        let read = |target: &Option<String>| -> Result<Option<ForwardTarget>> {
            target
                .as_deref()
                .map(|text| {
                    parse_forward_target(text).map_err(|error| Error::Corrupt {
                        what: "extension forward",
                        reason: error.to_string(),
                    })
                })
                .transpose()
        };
        Ok(Forwarding {
            always: read(&self.always)?,
            busy: read(&self.busy)?,
            no_answer: read(&self.no_answer)?,
            no_answer_seconds: self.no_answer_seconds,
        })
    }
}

/// Read what is typed or stored as a forward's target: an extension number, or a number outside in
/// international form. The two cannot be mistaken for each other: only the number has a `+`.
pub fn parse_forward_target(text: &str) -> Result<ForwardTarget> {
    let text = text.trim();
    if let Some(digits) = text.strip_prefix('+') {
        let is_number = (6..=15).contains(&digits.len())
            && digits.bytes().all(|byte| byte.is_ascii_digit())
            && !digits.starts_with('0');
        if is_number {
            return Ok(ForwardTarget::Number {
                number: text.to_owned(),
            });
        }
    } else if check_number(text).is_ok() {
        return Ok(ForwardTarget::Extension {
            extension: ExtensionId::from(text),
        });
    }
    Err(Error::Invalid(format!(
        "{text:?} is not somewhere to forward to: give an extension number, or a number outside written \
         with a + and its country code (6 to 15 digits)"
    )))
}

/// The settings that say what an extension does with a call, read for one row.
struct CallHandling {
    do_not_disturb: bool,
    forwarding: CallForwarding,
    withhold_caller_id: bool,
    reject_anonymous: bool,
}

async fn call_handling(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<CallHandling> {
    let row = client
        .query_opt(
            "SELECT do_not_disturb, forward_always, forward_busy, forward_no_answer,
                    forward_no_answer_seconds, withhold_caller_id, reject_anonymous
             FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    call_handling_of(&row, 0)
}

/// The seven call-handling columns of `row`, starting at column `first`.
fn call_handling_of(row: &tokio_postgres::Row, first: usize) -> Result<CallHandling> {
    let seconds: i32 = row.get(first + 4);
    Ok(CallHandling {
        do_not_disturb: row.get(first),
        forwarding: CallForwarding {
            always: row.get(first + 1),
            busy: row.get(first + 2),
            no_answer: row.get(first + 3),
            no_answer_seconds: u16::try_from(seconds).map_err(|_| Error::Corrupt {
                what: "extension forward",
                reason: format!("{seconds} is not a number of seconds"),
            })?,
        },
        withhold_caller_id: row.get(first + 5),
        reject_anonymous: row.get(first + 6),
    })
}

fn registration_allowed_by_default() -> bool {
    true
}

/// An extension as created.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewExtension {
    pub number: ExtensionId,
    pub name: String,
    /// Whether it gets a mailbox of its own. Left out, it does: an extension without one is the
    /// exception (a doorphone, a lift), and an administrator can take it away afterwards.
    #[serde(default = "with_voicemail")]
    pub voicemail: bool,
}

fn with_voicemail() -> bool {
    true
}

/// The changeable part of an extension.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionUpdate {
    pub name: String,
}

/// Whether `number` can be an extension number: 2 to 6 digits, not starting with 0 (0 reaches an
/// outside line on most desks).
pub fn check_number(number: &str) -> Result<()> {
    let digits = number.chars().all(|character| character.is_ascii_digit());
    if !digits || !NUMBER_DIGITS.contains(&number.len()) || number.starts_with('0') {
        return Err(Error::Invalid(format!(
            "{number:?} is not an extension number: use 2 to 6 digits, not starting with 0"
        )));
    }
    Ok(())
}

/// The organisation's dialling plan, read with its row locked `FOR SHARE`, so a plan being changed at the
/// same moment ([`crate::organisation::set_dialling_plan`], which updates that row) is waited for and then
/// read, and neither side can slip past the other's check. `None` for an organisation created before a plan
/// was required.
async fn plan_to_check_against(
    transaction: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Option<NumberPlan>> {
    let stored: Option<String> = transaction
        .query_opt(
            "SELECT dialling_plan::text FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    stored
        .map(|stored| parse_stored("dialling plan", &stored))
        .transpose()
}

/// Refuse any of `numbers` that is one of the organisation's emergency numbers, naming `field`.
///
/// Dialling an emergency number must reach the emergency services. An extension with that number would
/// take the call instead: a phone's dialled number is matched against the organisation's extensions
/// before it reaches the outbound flow, where the `emergency` port is. Reads the plan locked, as
/// [`plan_to_check_against`] does.
pub(crate) async fn refuse_emergency_numbers<'a>(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    field: &str,
    numbers: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    // An organisation with no plan has no emergency numbers to keep clear.
    let Some(plan) = plan_to_check_against(transaction, tenant).await? else {
        return Ok(());
    };
    for number in numbers {
        if plan
            .emergency_numbers
            .iter()
            .any(|emergency| emergency == number)
        {
            return Err(Error::Invalid(format!(
                "{field}: {number} is one of the organisation's emergency numbers, and dialling it has to \
                 reach the emergency services, not an extension; choose another number"
            )));
        }
    }
    Ok(())
}

/// Refuse `number` when it is longer than the organisation's dialling plan allows an extension to be.
///
/// A longer number is read as a number to dial, never as an extension, so an extension with it could not be
/// reached by dialling. An organisation with no plan has no length to hold it to.
async fn refuse_longer_than_the_plan_allows(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<()> {
    let Some(plan) = plan_to_check_against(transaction, tenant).await? else {
        return Ok(());
    };
    if number.as_str().len() > plan.extension_digits {
        return Err(Error::Invalid(format!(
            "number: extension {number} has {} digits, but this organisation's extensions have at most {} \
             (the extension length in its dialling plan); use a shorter number, or allow longer extension \
             numbers in the dialling plan",
            number.as_str().len(),
            plan.extension_digits
        )));
    }
    Ok(())
}

/// Whether an extension with this number exists in the organisation. Used to decide whether a dialled
/// internal number should be rung directly (an internal call needs no flow).
pub async fn exists(database: &Database, tenant: &TenantId, number: &str) -> Result<bool> {
    let connection = database.get().await?;
    Ok(connection
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2)",
            &[&tenant.as_str(), &number],
        )
        .await?
        .get(0))
}

/// All extensions, by number, each with the mailbox of its own.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Extension>> {
    list_for(database, tenant, None).await
}

/// The extensions `viewer` may see: every one for an administrator, for a member the extensions they hold.
pub async fn list_visible(database: &Database, viewer: &Viewer) -> Result<Vec<Extension>> {
    list_for(database, viewer.tenant(), viewer.member()).await
}

async fn list_for(
    database: &Database,
    tenant: &TenantId,
    member: Option<&str>,
) -> Result<Vec<Extension>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT extensions.number, extensions.name, mailboxes.id::text, extensions.user_id::text,
                    extensions.outbound_caller_id, extensions.outbound_flow_id::text,
                    extensions.registration_allowed, extensions.do_not_disturb,
                    extensions.forward_always, extensions.forward_busy, extensions.forward_no_answer,
                    extensions.forward_no_answer_seconds, extensions.withhold_caller_id,
                    extensions.reject_anonymous
             FROM extensions LEFT JOIN mailboxes
               ON mailboxes.tenant_id = extensions.tenant_id
              AND mailboxes.extension_number = extensions.number
             WHERE extensions.tenant_id = $1::text::uuid
               AND ($2::text IS NULL OR extensions.user_id = $2::text::uuid)
             ORDER BY length(extensions.number), extensions.number",
            &[&tenant.as_str(), &member],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let handling = call_handling_of(row, 7)?;
            Ok(Extension {
                number: ExtensionId::from(row.get::<_, String>(0)),
                name: row.get(1),
                mailbox: row.get::<_, Option<String>>(2).map(MailboxId::from),
                holder: row.get::<_, Option<String>>(3).map(UserId::new),
                outbound_caller_id: row.get(4),
                outbound_flow_id: row.get::<_, Option<String>>(5).map(FlowId::new),
                registration_allowed: row.get(6),
                do_not_disturb: handling.do_not_disturb,
                withhold_caller_id: handling.withhold_caller_id,
                reject_anonymous: handling.reject_anonymous,
                forwarding: handling.forwarding,
            })
        })
        .collect()
}

/// One extension of the organisation, as the list shows it. [`Error::NotFound`] when it has none of that
/// number.
pub async fn get(
    database: &Database,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<Extension> {
    let connection = database.get().await?;
    read_one(&*connection, tenant, number).await
}

/// Refuse with [`Error::NotFound`] unless `viewer` may see extension `number`: it exists, and for a member
/// they hold it. Answered as not found for an extension that is somebody else's, as a mailbox is, so a
/// member cannot learn which numbers exist by asking.
pub async fn ensure_visible(
    database: &Database,
    viewer: &Viewer,
    number: &ExtensionId,
) -> Result<()> {
    let connection = database.get().await?;
    let visible: bool = connection
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM extensions
                 WHERE tenant_id = $1::text::uuid AND number = $2
                   AND ($3::text IS NULL OR user_id = $3::text::uuid))",
            &[
                &viewer.tenant().as_str(),
                &number.as_str(),
                &viewer.member(),
            ],
        )
        .await?
        .get(0);
    if visible {
        Ok(())
    } else {
        Err(Error::NotFound("extension"))
    }
}

/// Create an extension, with the mailbox of its own unless it is one of the few that wants none.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    extension: &NewExtension,
) -> Result<Extension> {
    check_number(extension.number.as_str())?;
    let name = clean_name("extension", &extension.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    refuse_emergency_numbers(&transaction, tenant, "number", [extension.number.as_str()]).await?;
    refuse_longer_than_the_plan_allows(&transaction, tenant, &extension.number).await?;
    transaction
        .execute(
            "INSERT INTO extensions (tenant_id, number, name) VALUES ($1::text::uuid, $2, $3)",
            &[&tenant.as_str(), &extension.number.as_str(), &name],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("extension {} already exists", extension.number)
        }))?;
    let mailbox = if extension.voicemail {
        let mailbox =
            mailboxes::insert_personal(&transaction, tenant, &extension.number, &name).await?;
        Some(mailbox.id)
    } else {
        None
    };
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.created",
        extension.number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: extension.number.clone(),
        name,
        mailbox,
        holder: None,
        outbound_caller_id: None,
        outbound_flow_id: None,
        registration_allowed: true,
        do_not_disturb: false,
        withhold_caller_id: false,
        reject_anonymous: false,
        forwarding: CallForwarding::default(),
    })
}

/// What [`put`] did: the same two outcomes as setting a trunk by name.
pub use crate::trunks::Written;

/// Set the extension `number` to the name and mailbox given: create it when the organisation has none of
/// that number, rename it when it has. Idempotent by the number (the primary key with the organisation), so
/// a provisioning system that repeats the request, or two that race, end with one extension.
///
/// This is [`create`] and [`update`] composed, with their number checks (digits, the emergency numbers, the
/// dialling plan's length) and their audit entries, not a second write.
///
/// **`voicemail` takes effect at creation only, as [`NewExtension::voicemail`] does.** Left out (`None`) it
/// is the default for a new extension (a mailbox) and says nothing about one that exists. Given, on an
/// extension that exists, and different from whether it has a mailbox now, it is refused with
/// [`Error::Invalid`] and changes nothing, never ignored: a caller that thinks it turned the mailbox on
/// would be wrong. Giving an extension its mailbox later is [`crate::mailboxes::create_for_extension`].
///
/// The race is the primary key's to decide: a create that finds the number taken (another request made it
/// between the rename and the insert) looks again and renames that extension instead, so the loser is an
/// update and nothing is a 500.
pub async fn put(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    name: &str,
    voicemail: Option<bool>,
) -> Result<(Extension, Written)> {
    check_number(number.as_str())?;
    let update = ExtensionUpdate {
        name: name.to_owned(),
    };
    let new = NewExtension {
        number: number.clone(),
        name: name.to_owned(),
        voicemail: voicemail.unwrap_or_else(with_voicemail),
    };
    // An update that finds no extension creates it; a create that finds the number taken updates what is
    // there. Three rounds is the extension being made and deleted by others at the same moment, twice over.
    for _ in 0..3 {
        match rename(database, by, tenant, number, &update, voicemail).await {
            Ok(extension) => return Ok((extension, Written::Updated)),
            Err(Error::NotFound("extension")) => {}
            Err(error) => return Err(error),
        }
        match create(database, by, tenant, &new).await {
            Ok(extension) => return Ok((extension, Written::Created)),
            Err(Error::Conflict(message)) => {
                if !exists(database, tenant, number.as_str()).await? {
                    return Err(Error::Conflict(message));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::Conflict(format!(
        "extension {number} was being created and deleted at the same time; send the request again"
    )))
}

/// The mailbox `number` owns, if it still has one.
async fn personal_mailbox(
    client: &impl tokio_postgres::GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<Option<MailboxId>> {
    Ok(client
        .query_opt(
            "SELECT id::text FROM mailboxes
             WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .map(|row| MailboxId::from(row.get::<_, String>(0))))
}

/// Rename an extension. The mailbox of its own is named after it, so it is renamed with it.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    update: &ExtensionUpdate,
) -> Result<Extension> {
    rename(database, by, tenant, number, update, None).await
}

/// [`update`], and when `voicemail` is given the extension's mailbox has to be as it says, or nothing is
/// changed. Decided in the transaction that renames it, against the mailbox as it is then.
async fn rename(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    update: &ExtensionUpdate,
    voicemail: Option<bool>,
) -> Result<Extension> {
    let name = clean_name("extension", &update.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let updated = transaction
        .query_opt(
            "UPDATE extensions SET name = $3 WHERE tenant_id = $1::text::uuid AND number = $2
             RETURNING user_id::text, outbound_caller_id, outbound_flow_id::text,
                       registration_allowed",
            &[&tenant.as_str(), &number.as_str(), &name],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    let holder = updated.get::<_, Option<String>>(0).map(UserId::new);
    mailboxes::rename_personal(&transaction, tenant, number, &name).await?;
    let mailbox = personal_mailbox(&transaction, tenant, number).await?;
    // Dropping the transaction on the way out undoes the rename above, so a refused request changes nothing.
    match (voicemail, mailbox.is_some()) {
        (Some(true), false) => {
            return Err(Error::Invalid(format!(
                "voicemail: extension {number} has no mailbox, and `voicemail` takes effect only when the extension is created; \
                 give it a mailbox with a POST to its mailbox route, or leave `voicemail` as it is"
            )));
        }
        (Some(false), true) => {
            return Err(Error::Invalid(format!(
                "voicemail: extension {number} has a mailbox, and `voicemail` takes effect only when the extension is created; \
                 removing a mailbox, and the messages in it, is the organisation's to do, so send `voicemail: true` or leave it as it is"
            )));
        }
        _ => {}
    }
    let handling = call_handling(&transaction, tenant, number).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.updated",
        number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: number.clone(),
        name,
        mailbox,
        holder,
        outbound_caller_id: updated.get(1),
        outbound_flow_id: updated.get::<_, Option<String>>(2).map(FlowId::new),
        registration_allowed: updated.get(3),
        do_not_disturb: handling.do_not_disturb,
        withhold_caller_id: handling.withhold_caller_id,
        reject_anonymous: handling.reject_anonymous,
        forwarding: handling.forwarding,
    })
}

/// Say who holds `number`, or with `None` that nobody does. The holder must be a user of the same
/// organisation; a user may hold several extensions and an extension has at most one holder.
pub async fn set_holder(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    holder: Option<&UserId>,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let holder_email: Option<String> = match holder {
        Some(user) => {
            let found = if is_uuid(user.as_str()) {
                transaction
                    .query_opt(
                        "SELECT email FROM users
                         WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                        &[&tenant.as_str(), &user.as_str()],
                    )
                    .await?
            } else {
                None
            };
            Some(
                found
                    .ok_or_else(|| {
                        Error::Invalid("the holder is not a user of this organisation".to_owned())
                    })?
                    .get(0),
            )
        }
        None => None,
    };
    let row = transaction
        .query_opt(
            "UPDATE extensions SET user_id = $3::text::uuid
             WHERE tenant_id = $1::text::uuid AND number = $2
             RETURNING name, outbound_caller_id, outbound_flow_id::text, registration_allowed",
            &[
                &tenant.as_str(),
                &number.as_str(),
                &holder.map(UserId::as_str),
            ],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    let mailbox = personal_mailbox(&transaction, tenant, number).await?;
    let handling = call_handling(&transaction, tenant, number).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.holder_set",
        &format!(
            "{number} to {}",
            holder_email.as_deref().unwrap_or("nobody")
        ),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: number.clone(),
        name: row.get(0),
        mailbox,
        holder: holder.cloned(),
        outbound_caller_id: row.get(1),
        outbound_flow_id: row.get::<_, Option<String>>(2).map(FlowId::new),
        registration_allowed: row.get(3),
        do_not_disturb: handling.do_not_disturb,
        withhold_caller_id: handling.withhold_caller_id,
        reject_anonymous: handling.reject_anonymous,
        forwarding: handling.forwarding,
    })
}

/// Say which of the organisation's own numbers a call placed from `number` shows the called party, or with
/// `None` that it shows the trunk's own.
///
/// **Refused unless the organisation owns the number** (see [`crate::numbers::owns`]): a call presenting a
/// number is a claim to the carrier that the caller may, and a number another organisation holds, or nobody
/// does, is somebody else's to show. The number is kept as written, digits with an optional leading `+`, and
/// either E.164 spelling of a number the organisation lists is accepted.
///
/// The organisation's row is locked `FOR SHARE` for the check, as the emergency-number check does, so a flow
/// publish racing it is waited for rather than slipped past.
pub async fn set_outbound_caller_id(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    caller_id: Option<&str>,
) -> Result<Extension> {
    let caller_id = caller_id.map(str::trim).filter(|value| !value.is_empty());
    if let Some(caller_id) = caller_id {
        check_caller_id_shape(caller_id)?;
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    if let Some(caller_id) = caller_id
        && !crate::numbers::owns(&transaction, tenant, caller_id).await?
    {
        return Err(Error::Invalid(format!(
            "{caller_id} is not one of the organisation's own numbers: choose one from the numbers listed \
             under Trunks"
        )));
    }
    let row = transaction
        .query_opt(
            "UPDATE extensions SET outbound_caller_id = $3
             WHERE tenant_id = $1::text::uuid AND number = $2
             RETURNING name, user_id::text, outbound_flow_id::text, registration_allowed",
            &[&tenant.as_str(), &number.as_str(), &caller_id],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    let mailbox = personal_mailbox(&transaction, tenant, number).await?;
    let handling = call_handling(&transaction, tenant, number).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.outbound_caller_id_set",
        &format!("{number} to {}", caller_id.unwrap_or("the trunk's own")),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: number.clone(),
        name: row.get(0),
        mailbox,
        holder: row.get::<_, Option<String>>(1).map(UserId::new),
        outbound_caller_id: caller_id.map(str::to_owned),
        outbound_flow_id: row.get::<_, Option<String>>(2).map(FlowId::new),
        registration_allowed: row.get(3),
        do_not_disturb: handling.do_not_disturb,
        withhold_caller_id: handling.withhold_caller_id,
        reject_anonymous: handling.reject_anonymous,
        forwarding: handling.forwarding,
    })
}

/// Say which outbound flow a call placed from `number` runs, or with `None` that it runs the organisation's.
///
/// **Only an outbound flow of the organisation's own.** Another organisation's flow is [`Error::NotFound`],
/// as it is for the organisation's own setting, because it would place these calls through their trunks; an
/// inbound flow (one with no outbound entry block) is [`Error::Invalid`], because a call out cannot enter it.
///
/// **A flow never published is accepted, as the organisation's own setting accepts one**, and until it is
/// published the extension places no call out: the call is refused, not sent through the organisation's flow
/// instead, because falling back would quietly lift the restriction the flow is there to express.
pub async fn set_outbound_flow(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    flow: Option<&FlowId>,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let flow_name = match flow {
        Some(id) => {
            let record = flows::summary(&transaction, tenant, id).await?;
            if record.direction != FlowDirection::Outbound {
                return Err(Error::Invalid(format!(
                    "{:?} is an inbound flow: choose a flow that starts at an Outbound block",
                    record.name
                )));
            }
            Some(record.name)
        }
        None => None,
    };
    let row = transaction
        .query_opt(
            "UPDATE extensions SET outbound_flow_id = $3::text::uuid
             WHERE tenant_id = $1::text::uuid AND number = $2
             RETURNING name, user_id::text, outbound_caller_id, registration_allowed",
            &[
                &tenant.as_str(),
                &number.as_str(),
                &flow.map(FlowId::as_str),
            ],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    let mailbox = personal_mailbox(&transaction, tenant, number).await?;
    let handling = call_handling(&transaction, tenant, number).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.outbound_flow_set",
        &format!(
            "{number} to {}",
            flow_name.as_deref().unwrap_or("the organisation's own")
        ),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: number.clone(),
        name: row.get(0),
        mailbox,
        holder: row.get::<_, Option<String>>(1).map(UserId::new),
        outbound_caller_id: row.get(2),
        outbound_flow_id: flow.cloned(),
        registration_allowed: row.get(3),
        do_not_disturb: handling.do_not_disturb,
        withhold_caller_id: handling.withhold_caller_id,
        reject_anonymous: handling.reject_anonymous,
        forwarding: handling.forwarding,
    })
}

/// Say whether `number`'s phone may register.
///
/// **Off: the credential is not offered to siphon-sip** (the `sip_credentials` view leaves it out), so the
/// phone's REGISTER is refused; every node is told to drop what its siphon-sip cached of it and the bindings
/// it holds ([`crate::credential_changes::Change::RegistrationWithdrawn`]), so a phone registered a moment
/// ago stops receiving calls now rather than when its binding would have lapsed. Nothing is rung for it
/// either way, because the readers of the bindings leave a switched-off extension out, but it stays a valid
/// target of a flow: it reads as unavailable.
///
/// **The credential is kept**: switching registration back on restores the phone with the password it has.
/// Setting what it already is records nothing and is not audited.
pub async fn set_registration_allowed(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    allowed: bool,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let before = transaction
        .query_opt(
            "SELECT registration_allowed FROM extensions
             WHERE tenant_id = $1::text::uuid AND number = $2 FOR UPDATE",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?
        .get::<_, bool>(0);
    let row = transaction
        .query_one(
            "UPDATE extensions SET registration_allowed = $3
             WHERE tenant_id = $1::text::uuid AND number = $2
             RETURNING name, user_id::text, outbound_caller_id, outbound_flow_id::text",
            &[&tenant.as_str(), &number.as_str(), &allowed],
        )
        .await?;
    let mailbox = personal_mailbox(&transaction, tenant, number).await?;
    let handling = call_handling(&transaction, tenant, number).await?;
    if before != allowed {
        // Recorded last, with the audit record, so the generation's lock is held for as little as it can be.
        crate::credential_changes::record(
            &transaction,
            if allowed {
                crate::credential_changes::Change::Extension {
                    tenant,
                    number: number.as_str(),
                }
            } else {
                crate::credential_changes::Change::RegistrationWithdrawn {
                    tenant,
                    number: number.as_str(),
                }
            },
        )
        .await?;
        if !allowed {
            // The devices' credentials leave the view with it, and siphon-sip may hold each cached: the
            // bindings are dropped by address of record, which covers every device.
            crate::credential_changes::record(
                &transaction,
                crate::credential_changes::Change::DeviceCredentialsOfExtension {
                    tenant,
                    number: number.as_str(),
                    drops_bindings: false,
                },
            )
            .await?;
        }
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "extension.registration_set",
            &format!(
                "{number} {}",
                if allowed { "allowed" } else { "not allowed" }
            ),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(Extension {
        number: number.clone(),
        name: row.get(0),
        mailbox,
        holder: row.get::<_, Option<String>>(1).map(UserId::new),
        outbound_caller_id: row.get(2),
        outbound_flow_id: row.get::<_, Option<String>>(3).map(FlowId::new),
        registration_allowed: allowed,
        do_not_disturb: handling.do_not_disturb,
        withhold_caller_id: handling.withhold_caller_id,
        reject_anonymous: handling.reject_anonymous,
        forwarding: handling.forwarding,
    })
}

/// Read one extension in full, inside the transaction that has just changed it.
async fn read_one(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<Extension> {
    let row = client
        .query_opt(
            "SELECT extensions.name, mailboxes.id::text, extensions.user_id::text,
                    extensions.outbound_caller_id, extensions.outbound_flow_id::text,
                    extensions.registration_allowed, extensions.do_not_disturb,
                    extensions.forward_always, extensions.forward_busy, extensions.forward_no_answer,
                    extensions.forward_no_answer_seconds, extensions.withhold_caller_id,
                    extensions.reject_anonymous
             FROM extensions LEFT JOIN mailboxes
               ON mailboxes.tenant_id = extensions.tenant_id
              AND mailboxes.extension_number = extensions.number
             WHERE extensions.tenant_id = $1::text::uuid AND extensions.number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    let handling = call_handling_of(&row, 6)?;
    Ok(Extension {
        number: number.clone(),
        name: row.get(0),
        mailbox: row.get::<_, Option<String>>(1).map(MailboxId::from),
        holder: row.get::<_, Option<String>>(2).map(UserId::new),
        outbound_caller_id: row.get(3),
        outbound_flow_id: row.get::<_, Option<String>>(4).map(FlowId::new),
        registration_allowed: row.get(5),
        do_not_disturb: handling.do_not_disturb,
        withhold_caller_id: handling.withhold_caller_id,
        reject_anonymous: handling.reject_anonymous,
        forwarding: handling.forwarding,
    })
}

/// Put `number` on do-not-disturb, or take it off.
///
/// **One call, so a feature code can do the same from the phone itself.** Its phone is then not rung and a
/// call placed to it leaves by the flow's `unavailable` port (a direct dial goes to its mailbox); it reads
/// as unavailable to every reader of the extension's state. Forwards are kept, and apply again when it is
/// switched off. Setting what it already is records nothing.
pub async fn set_do_not_disturb(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    on: bool,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let state = if on {
        ToggleSetting::On
    } else {
        ToggleSetting::Off
    };
    let (before, after) = write_do_not_disturb(&transaction, tenant, number, state).await?;
    if before != after {
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "extension.do_not_disturb_set",
            &format!("{number} {}", if after { "on" } else { "off" }),
        )
        .await?;
    }
    let extension = read_one(&transaction, tenant, number).await?;
    transaction.commit().await?;
    Ok(extension)
}

/// Withhold `number`'s caller ID by default, or present it by default (TS 24.607 originating identification
/// restriction). A call it places is anonymous unless that call carries `Privacy: none`, and an emergency call
/// is never anonymised. Setting what it already is records nothing.
pub async fn set_withhold_caller_id(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    on: bool,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let (before, after) = write_withhold_caller_id(&transaction, tenant, number, on).await?;
    if before != after {
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "extension.withhold_caller_id_set",
            &format!("{number} {}", if after { "on" } else { "off" }),
        )
        .await?;
    }
    let extension = read_one(&transaction, tenant, number).await?;
    transaction.commit().await?;
    Ok(extension)
}

/// Write the default into `transaction`, answering with what it was and what it is now. Locks the row, so
/// the answer is true of the write. The one writer, whoever sets it: the console, the API and an XCAP client.
pub(crate) async fn write_withhold_caller_id(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    on: bool,
) -> Result<(bool, bool)> {
    let before: bool = transaction
        .query_opt(
            "SELECT withhold_caller_id FROM extensions
             WHERE tenant_id = $1::text::uuid AND number = $2 FOR UPDATE",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?
        .get(0);
    if before != on {
        transaction
            .execute(
                "UPDATE extensions SET withhold_caller_id = $3
                 WHERE tenant_id = $1::text::uuid AND number = $2",
                &[&tenant.as_str(), &number.as_str(), &on],
            )
            .await?;
    }
    Ok((before, on))
}

/// Whether `number` withholds its caller ID by default, as stored, read with `client`'s own view of the row.
pub(crate) async fn withhold_caller_id_of(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<bool> {
    Ok(call_handling(client, tenant, number)
        .await?
        .withhold_caller_id)
}

/// Make `number` reject calls from anonymous callers, or take them (TS 24.611 anonymous communication
/// rejection). With it on, a call placed to the extension itself whose caller withheld their identity is
/// refused `433 Anonymity Disallowed` before the extension's forwards are read. Setting what it already is
/// records nothing.
pub async fn set_reject_anonymous(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    on: bool,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let (before, after) = write_reject_anonymous(&transaction, tenant, number, on).await?;
    if before != after {
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "extension.reject_anonymous_set",
            &format!("{number} {}", if after { "on" } else { "off" }),
        )
        .await?;
    }
    let extension = read_one(&transaction, tenant, number).await?;
    transaction.commit().await?;
    Ok(extension)
}

/// Write the setting into `transaction`, answering with what it was and what it is now. Locks the row, so the
/// answer is true of the write. The one writer, whoever sets it: the console, the API and an XCAP client.
pub(crate) async fn write_reject_anonymous(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    on: bool,
) -> Result<(bool, bool)> {
    let before: bool = transaction
        .query_opt(
            "SELECT reject_anonymous FROM extensions
             WHERE tenant_id = $1::text::uuid AND number = $2 FOR UPDATE",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?
        .get(0);
    if before != on {
        transaction
            .execute(
                "UPDATE extensions SET reject_anonymous = $3
                 WHERE tenant_id = $1::text::uuid AND number = $2",
                &[&tenant.as_str(), &number.as_str(), &on],
            )
            .await?;
    }
    Ok((before, on))
}

/// Whether `number` rejects anonymous callers, as stored, read with `client`'s own view of the row.
pub(crate) async fn reject_anonymous_of(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<bool> {
    Ok(call_handling(client, tenant, number)
        .await?
        .reject_anonymous)
}

/// Put do-not-disturb in `state`, answering with what it was and what it is now. Locks the row, so a flip
/// read-modifies-writes atomically: two phones flipping in the same instant leave it where it started
/// rather than both being told it moved.
async fn write_do_not_disturb(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    state: ToggleSetting,
) -> Result<(bool, bool)> {
    let before: bool = transaction
        .query_opt(
            "SELECT do_not_disturb FROM extensions
             WHERE tenant_id = $1::text::uuid AND number = $2 FOR UPDATE",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?
        .get(0);
    let after = state.applied_to(before);
    if before != after {
        transaction
            .execute(
                "UPDATE extensions SET do_not_disturb = $3
                 WHERE tenant_id = $1::text::uuid AND number = $2",
                &[&tenant.as_str(), &number.as_str(), &after],
            )
            .await?;
    }
    Ok((before, after))
}

/// Change what the phone of `number` does with its calls, on that phone's own say-so: what a feature code
/// dialled from it does. Answers with what is now the case, in words, for the call's own record.
///
/// **No actor and no audit row, and that is deliberate.** [`audit::Actor`] is an account, and a phone
/// dialling a code is neither a user nor an operator; widening the audit log's `actor_kind` would be a
/// contracting migration of the kind 0044 declines. The record is the call itself: it is in the call log
/// with the extension that placed it and the code it dialled, and logged with the same context here. A
/// toggle set by a code (`toggles::set`) is recorded the same way.
///
/// It goes through the checks an administrator's change does and through no looser ones: the target is
/// judged by `validate_forward_target`, which refuses an emergency number, an extension that does not
/// exist and the extension itself. A target dialled without a `+` that is not an extension number is a
/// number outside, read against the organisation's dialling plan and stored in international form.
pub async fn change_handling_from_the_phone(
    database: &Database,
    tenant: &TenantId,
    number: &ExtensionId,
    change: &CallHandlingChange,
) -> Result<String> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let now = match change {
        CallHandlingChange::DoNotDisturb { state } => {
            let (_, after) = write_do_not_disturb(&transaction, tenant, number, *state).await?;
            format!("do not disturb {}", if after { "on" } else { "off" })
        }
        CallHandlingChange::Forward { when, target } => {
            // Lock the row first, so two phones' changes to the same extension take turns.
            locked_extension(&transaction, tenant, number).await?;
            let typed = target.trim();
            let resolved = read_dialled_target(&transaction, tenant, typed).await?;
            let stored =
                validate_forward_target(&transaction, tenant, number, when.as_str(), &resolved)
                    .await?;
            let column = forward_column(*when);
            transaction
                .execute(
                    &format!(
                        "UPDATE extensions SET {column} = $3
                         WHERE tenant_id = $1::text::uuid AND number = $2"
                    ),
                    &[&tenant.as_str(), &number.as_str(), &stored],
                )
                .await?;
            format!("forward {} to {stored}", when.as_str())
        }
        CallHandlingChange::CancelForward { when } => {
            locked_extension(&transaction, tenant, number).await?;
            for kind in [
                ForwardKind::Always,
                ForwardKind::Busy,
                ForwardKind::NoAnswer,
            ] {
                if when.covers(kind) {
                    let column = forward_column(kind);
                    transaction
                        .execute(
                            &format!(
                                "UPDATE extensions SET {column} = NULL
                                 WHERE tenant_id = $1::text::uuid AND number = $2"
                            ),
                            &[&tenant.as_str(), &number.as_str()],
                        )
                        .await?;
                }
            }
            format!("cancel forward {}", when.as_str())
        }
    };
    transaction.commit().await?;
    Ok(now)
}

/// The column that holds a forward. A fixed set of names, never anything typed.
fn forward_column(kind: ForwardKind) -> &'static str {
    match kind {
        ForwardKind::Always => "forward_always",
        ForwardKind::Busy => "forward_busy",
        ForwardKind::NoAnswer => "forward_no_answer",
    }
}

/// Take the extension's row `FOR UPDATE`, or say it does not exist.
pub(crate) async fn locked_extension(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<()> {
    transaction
        .query_opt(
            "SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2 FOR UPDATE",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    Ok(())
}

/// What was dialled as a forward's target, as it is stored: an extension number stays as it is, a number
/// already written with its `+` stays as it is, and any other run of digits is a number outside as a
/// keypad sends it, read against the organisation's dialling plan into international form.
///
/// An emergency number is refused first, on what was dialled, as for any forward: it would otherwise be
/// read as the emergency number it is and found to have no international form, which says the wrong thing.
pub(crate) async fn read_dialled_target(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    typed: &str,
) -> Result<String> {
    refuse_emergency_numbers(transaction, tenant, "forward", [typed]).await?;
    if typed.starts_with('+') || check_number(typed).is_ok() {
        return Ok(typed.to_owned());
    }
    let plan = plan_to_check_against(transaction, tenant).await?;
    let read = match &plan {
        Some(plan) => numbers::read(plan, typed),
        None => numbers::read_without_a_plan(typed),
    };
    read.e164.ok_or_else(|| {
        Error::Invalid(format!(
            "{typed:?} is not somewhere to forward to: give an extension number, or a number outside \
             with its area or country code"
        ))
    })
}

/// Say where `number` forwards its calls: every call, a call that finds it busy, and a call it rings for
/// `no_answer_seconds` without an answer. A `null` target clears that forward.
///
/// **One call, so a feature code can do the same from the phone itself.** Each target is an extension
/// number of the same organisation, which must exist and must not be `number` itself, or a number outside
/// in international form. A number that is one of the organisation's emergency numbers is refused: a call
/// must never be sent on to the emergency services by a forward. A ring of forwards (A to B, B back to A)
/// cannot be refused here, because B changes on its own, so it is cut while the call runs
/// ([`siphon_pbx_flow::executor::MAX_FORWARD_HOPS`]).
///
/// The extension a forward names is locked `FOR SHARE` for the check, so deleting it at the same moment is
/// waited for rather than slipped past.
pub async fn set_forwarding(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    forwarding: &CallForwarding,
) -> Result<Extension> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored = write_forwarding(&transaction, tenant, number, forwarding).await?;
    let (always, busy, no_answer) = (&stored.always, &stored.busy, &stored.no_answer);
    let describe = |target: &Option<String>| target.as_deref().unwrap_or("none").to_owned();
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.forwarding_set",
        &format!(
            "{number}: always {}, busy {}, no answer {} after {} s",
            describe(always),
            describe(busy),
            describe(no_answer),
            stored.no_answer_seconds
        ),
    )
    .await?;
    let extension = read_one(&transaction, tenant, number).await?;
    transaction.commit().await?;
    Ok(extension)
}

/// Judge and store every forward of `forwarding` for the extension `number` inside `transaction`, which the
/// caller owns and commits, answering with what is stored. Takes the extension's row `FOR UPDATE` first, so
/// two changes to one extension take turns. Each target goes through [`validate_forward_target`], the one
/// place every forward is checked, and the no-answer time must be in [`FORWARD_NO_ANSWER_SECS`].
///
/// The targets are what [`parse_forward_target`] reads: an extension number or a number in international form.
/// A caller that is handed anything else (a number as a keypad sends it) reads it first with
/// [`read_dialled_target`].
pub(crate) async fn write_forwarding(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    forwarding: &CallForwarding,
) -> Result<CallForwarding> {
    if !FORWARD_NO_ANSWER_SECS.contains(&forwarding.no_answer_seconds) {
        return Err(Error::Invalid(format!(
            "the no-answer time is {} to {} seconds",
            FORWARD_NO_ANSWER_SECS.start(),
            FORWARD_NO_ANSWER_SECS.end()
        )));
    }
    locked_extension(transaction, tenant, number).await?;
    let mut stored: [Option<String>; 3] = [None, None, None];
    for (slot, (kind, typed)) in stored.iter_mut().zip(forwarding.targets()) {
        let Some(typed) = typed.map(str::trim).filter(|text| !text.is_empty()) else {
            continue;
        };
        *slot = Some(validate_forward_target(transaction, tenant, number, kind, typed).await?);
    }
    let [always, busy, no_answer] = stored;
    let updated = transaction
        .execute(
            "UPDATE extensions
             SET forward_always = $3, forward_busy = $4, forward_no_answer = $5,
                 forward_no_answer_seconds = $6
             WHERE tenant_id = $1::text::uuid AND number = $2",
            &[
                &tenant.as_str(),
                &number.as_str(),
                &always,
                &busy,
                &no_answer,
                &i32::from(forwarding.no_answer_seconds),
            ],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("extension"));
    }
    Ok(CallForwarding {
        always,
        busy,
        no_answer,
        no_answer_seconds: forwarding.no_answer_seconds,
    })
}

/// What `number` forwards, as stored, read with `client`'s own view of the row.
pub(crate) async fn forwarding_of(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<CallForwarding> {
    Ok(call_handling(client, tenant, number).await?.forwarding)
}

/// Judge one forward's target `typed` for the extension `number`, and answer with what is stored.
///
/// The one place every forward is checked, whoever sets it: the console, the API and a feature code. An
/// emergency number is refused first, on what was typed, so `112` is refused as the emergency number it is
/// and not as something that merely is not a forward; then the shape; then, for an extension of the
/// organisation, that it exists (locked `FOR SHARE`, so deleting it at the same moment is waited for) and
/// is not `number` itself.
pub(crate) async fn validate_forward_target(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    kind: &str,
    typed: &str,
) -> Result<String> {
    let digits = typed.strip_prefix('+').unwrap_or(typed);
    refuse_emergency_numbers(transaction, tenant, kind, [typed, digits]).await?;
    let target =
        parse_forward_target(typed).map_err(|error| Error::Invalid(format!("{kind}: {error}")))?;
    if let ForwardTarget::Extension { extension } = &target {
        if extension == number {
            return Err(Error::Invalid(format!(
                "{kind}: an extension cannot forward to itself"
            )));
        }
        let exists = transaction
            .query_opt(
                "SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2
                 FOR SHARE",
                &[&tenant.as_str(), &extension.as_str()],
            )
            .await?;
        if exists.is_none() {
            return Err(Error::Invalid(format!(
                "{kind}: extension {extension} does not exist in this organisation"
            )));
        }
    }
    Ok(target.as_text().to_owned())
}

/// Whether `caller_id` is written as a number: digits with an optional leading `+`, long enough that it
/// cannot be an extension (an extension is never an outside number).
fn check_caller_id_shape(caller_id: &str) -> Result<()> {
    let digits = caller_id.strip_prefix('+').unwrap_or(caller_id);
    let is_number = digits.bytes().all(|byte| byte.is_ascii_digit())
        && digits.len() > *NUMBER_DIGITS.end()
        && digits.len() <= 15;
    if is_number {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{caller_id:?} is not a number: use digits with an optional leading +, 7 to 15 of them"
        )))
    }
}

/// Delete an extension no flow or queue uses. Its own mailbox goes with it, messages and all; a
/// flow that names that mailbox outright holds the extension back, since deleting the extension would
/// take the mailbox the flow records into.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(
        &transaction,
        tenant,
        Reference::Extension(number),
        "extension",
    )
    .await?;
    // Deleting the extension takes its own mailbox with it, so a flow that records into that mailbox
    // holds the extension back as surely as one that rings it: otherwise publishing would have been
    // checked against a mailbox that no longer exists.
    if let Some(mailbox) = personal_mailbox(&transaction, tenant, number).await? {
        ensure_unused(
            &transaction,
            tenant,
            Reference::Mailbox(&mailbox),
            "extension's mailbox",
        )
        .await?;
    }
    // An extension another one forwards to is held back, as one a flow rings is: deleting it would leave that
    // forward pointing at nothing, and its calls would go nowhere the person who set it chose.
    let forwarded_from: Vec<String> = transaction
        .query(
            "SELECT number FROM extensions
             WHERE tenant_id = $1::text::uuid AND number <> $2
               AND $2 IN (forward_always, forward_busy, forward_no_answer)
             ORDER BY number",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    if !forwarded_from.is_empty() {
        return Err(Error::Conflict(format!(
            "the extension is still forwarded to by extension {}",
            forwarded_from.join(", ")
        )));
    }
    // Its Arnacon line goes with it (the cascade), so the identity is read and recorded first.
    crate::credential_changes::record(
        &transaction,
        crate::credential_changes::Change::AppIdentityOfExtension {
            tenant,
            number: number.as_str(),
        },
    )
    .await?;
    // Its devices' credentials go with it as well, and what each registered is removed.
    crate::credential_changes::record(
        &transaction,
        crate::credential_changes::Change::DeviceCredentialsOfExtension {
            tenant,
            number: number.as_str(),
            drops_bindings: true,
        },
    )
    .await?;
    let deleted = transaction
        .execute(
            "DELETE FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?;
    if deleted == 0 {
        return Err(Error::NotFound("extension"));
    }
    // What its phones registered goes with it. The rows are keyed by number, not tied to the extension, so
    // left here they would name an extension created later with the same number as the caller of the old
    // phone's connection, and it could place calls as that extension.
    transaction
        .execute(
            "DELETE FROM extension_registrations WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?;
    // Its credential went with it, and siphon-sip may still hold it cached; and every node removes the
    // bindings its siphon-sip holds for the number, or an extension created later with that number would be
    // rung at the old phone until its binding lapsed.
    crate::credential_changes::record(
        &transaction,
        crate::credential_changes::Change::RegistrationWithdrawn {
            tenant,
            number: number.as_str(),
        },
    )
    .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.deleted",
        number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extension_is_created_with_a_mailbox_unless_it_says_otherwise() {
        let default: NewExtension =
            serde_json::from_str(r#"{ "number": "204", "name": "Reception" }"#).expect("parse");
        assert!(default.voicemail);
        let without: NewExtension =
            serde_json::from_str(r#"{ "number": "700", "name": "Lift", "voicemail": false }"#)
                .expect("parse");
        assert!(!without.voicemail);
    }

    #[test]
    fn a_forward_target_is_an_extension_or_an_international_number_and_nothing_else() {
        assert_eq!(
            parse_forward_target(" 204 ").expect("extension"),
            ForwardTarget::Extension {
                extension: ExtensionId::from("204")
            }
        );
        assert_eq!(
            parse_forward_target("+15550188").expect("number"),
            ForwardTarget::Number {
                number: "+15550188".to_owned()
            }
        );
        for bad in [
            "",
            "2",
            "0204",
            "1234567",
            "+0155501",
            "+1555",
            "+1555018812345678",
            "15550188x",
            "+1555 0188",
            "sip:204@example.com",
            "*30",
        ] {
            assert!(parse_forward_target(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn forwarding_defaults_to_nothing_set_and_twenty_seconds_and_rejects_unknown_fields() {
        let none: CallForwarding = serde_json::from_str("{}").expect("parse");
        assert_eq!(none, CallForwarding::default());
        assert_eq!(none.no_answer_seconds, 20);
        assert!(serde_json::from_str::<CallForwarding>(r#"{"sometimes":"204"}"#).is_err());
    }

    #[test]
    fn extension_numbers_are_short_digit_strings() {
        for good in ["20", "201", "4711", "999999"] {
            assert!(check_number(good).is_ok(), "{good}");
        }
        for bad in ["2", "0201", "1234567", "20a", "+201", "*30", ""] {
            assert!(check_number(bad).is_err(), "{bad}");
        }
    }
}
