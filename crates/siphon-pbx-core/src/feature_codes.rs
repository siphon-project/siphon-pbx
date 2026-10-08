//! Dialled strings that are features rather than destinations.
//!
//! A feature code belongs to its organisation: every organisation wants `*72` to mean the same thing
//! inside its own walls, which a flow number could not express because `flow_numbers` is keyed on the
//! number alone across the whole system. See `migrations/0044_feature_codes.sql` for that argument in
//! full.
//!
//! **A code can never shadow an extension or a number**, and not by being consulted first: it is
//! required to begin with `*` or `#`, which puts it outside every namespace a number claim can reach.
//! [`check_code`] is one half of that and `a_feature_code_can_never_be_a_number` in the crate's
//! Postgres tests is the other, holding this module's rule against `extensions::check_number`, against
//! `siphon_pbx_flow::model::NumericNumber::parse` and against the flow validator's own refusal.

use std::ops::RangeInclusive;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::{PromptId, ToggleId};
use siphon_pbx_flow::model::ToggleSetting;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::{TenantId, clean_name, is_uuid, time};

/// The characters a feature code may begin with.
///
/// This is the whole of the collision defence, so it is a constant rather than a literal in a pattern:
/// the test that holds the namespaces apart reads it, and a change here that was not thought through
/// fails that test by name.
pub const RESERVED_PREFIXES: [char; 2] = ['*', '#'];

/// How long a feature code may be, the prefix included.
///
/// The floor of 2 is the prefix plus one character: `*` alone is a keypress, not a code. The ceiling is
/// generous enough for the longest convention anybody uses and short enough to stay a code.
pub const CODE_LENGTH: RangeInclusive<usize> = 2..=16;

/// Whether `code` is shaped like a feature code: a reserved prefix, then only what a keypad sends.
///
/// Letters are refused because a telephone cannot send them, not because of anything about storage.
pub fn is_feature_code(code: &str) -> bool {
    let mut characters = code.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    CODE_LENGTH.contains(&code.chars().count())
        && RESERVED_PREFIXES.contains(&first)
        && characters
            .all(|character| character.is_ascii_digit() || RESERVED_PREFIXES.contains(&character))
}

/// `code` as it will be stored, or why it is not a feature code.
pub fn check_code(code: &str) -> Result<String> {
    let trimmed = code.trim();
    if is_feature_code(trimmed) {
        return Ok(trimmed.to_owned());
    }
    Err(Error::Invalid(format!(
        "{code:?} is not a feature code: start with {} or {}, then up to {} more of * # or a digit",
        RESERVED_PREFIXES[0],
        RESERVED_PREFIXES[1],
        CODE_LENGTH.end() - 1
    )))
}

/// How a state is stored. Its own function rather than a method, because the enum belongs to the flow
/// crate and its spelling in this database is this crate's business.
fn state_as_str(state: ToggleSetting) -> &'static str {
    match state {
        ToggleSetting::On => "on",
        ToggleSetting::Off => "off",
        ToggleSetting::Flip => "flip",
    }
}

fn parse_state(stored: &str) -> Result<ToggleSetting> {
    match stored {
        "on" => Ok(ToggleSetting::On),
        "off" => Ok(ToggleSetting::Off),
        "flip" => Ok(ToggleSetting::Flip),
        other => Err(Error::Corrupt {
            what: "feature code",
            reason: format!("{other} is not a state to put a toggle in"),
        }),
    }
}

/// What a dialled feature code does.
///
/// An enum rather than a free-form payload because each action is a different shape of thing and the
/// database holds the fields of exactly one of them at a time — see the completeness constraint in
/// migration 0044, which is what lets this parse without a fallback for a row that says `set_toggle`
/// while naming no toggle.
/// Tagged on `kind` and carried as a field rather than flattened into the record: serde refuses
/// to combine `flatten` with `deny_unknown_fields`, and a typo in a code's settings silently
/// becoming a default is worse than a nested object. It is also the shape `DivertTarget` already
/// has, so the API reads consistently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeatureAction {
    /// Put one of the organisation's override toggles in a state. The night-mode switch the flow
    /// crate's `ToggleId` has always promised could be "flipped by a feature code or from the UI".
    SetToggle {
        toggle: ToggleId,
        /// The flow crate's own enum, which is also what the Set override block carries: one name for
        /// the three states rather than a storage copy and a mapping between the two.
        state: ToggleSetting,
    },
    /// Take over a call ringing elsewhere in the organisation — call pickup.
    ///
    /// **No fields, and whose call is taken is not stored here.** The code `*8` takes whatever is
    /// ringing; `*8201` takes the call ringing at 201. So the target comes from the digits dialled after
    /// the code (see [`Dialled::argument`]) rather than from the row, which is what lets one code serve
    /// every extension of the organisation. A per-extension row would be one code to create per desk,
    /// and a busy-lamp key sends exactly the dialled form.
    PickUp,
}

impl FeatureAction {
    fn kind(&self) -> &'static str {
        match self {
            Self::SetToggle { .. } => "set_toggle",
            Self::PickUp => "pick_up",
        }
    }

    /// Whether digits dialled after the code are part of what it means.
    ///
    /// **This is the whole of what makes a prefix match safe**, and it is a property of the action
    /// rather than a setting: a pickup code reaches one of many extensions, so `*8201` has to find
    /// `*8`, while `*721` must NOT find `*72` and flip night mode — a mis-keyed digit would otherwise
    /// put the office into night service. So only an action that says so here may consume a remainder.
    pub fn takes_an_argument(&self) -> bool {
        match self {
            Self::SetToggle { .. } => false,
            Self::PickUp => true,
        }
    }
}

/// A feature code of an organisation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeatureCode {
    pub code: String,
    pub name: String,
    pub action: FeatureAction,
    /// What the caller hears when the code did what it says. `None` hangs up without a word, which is
    /// what a desk phone's user reads as "it took".
    pub confirmation: Option<PromptId>,
    pub created_at: jiff::Timestamp,
}

/// A feature code as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureCodeSettings {
    pub code: String,
    pub name: String,
    pub action: FeatureAction,
    #[serde(default)]
    pub confirmation: Option<PromptId>,
}

const COLUMNS: &str =
    "code, name, action, toggle_id::text, toggle_state, confirmation::text, created_at";

fn from_row(row: &tokio_postgres::Row) -> Result<FeatureCode> {
    let kind: &str = row.get(2);
    let action = match kind {
        "set_toggle" => {
            // Not an `unwrap_or_default`: the database's own completeness constraint makes both fields
            // present whenever the action is this one, so a missing one is stored data that cannot be
            // read rather than a case to paper over with a default.
            let toggle: Option<String> = row.get(3);
            let state: Option<&str> = row.get(4);
            let (Some(toggle), Some(state)) = (toggle, state) else {
                return Err(Error::Corrupt {
                    what: "feature code",
                    reason: "a code that sets a toggle names none".to_owned(),
                });
            };
            FeatureAction::SetToggle {
                toggle: ToggleId::from(toggle),
                state: parse_state(state)?,
            }
        }
        "pick_up" => FeatureAction::PickUp,
        other => {
            return Err(Error::Corrupt {
                what: "feature code",
                reason: format!("{other} is not a thing a feature code does"),
            });
        }
    };
    Ok(FeatureCode {
        code: row.get(0),
        name: row.get(1),
        action,
        confirmation: row.get::<_, Option<String>>(5).map(PromptId::from),
        created_at: time::timestamp(row.get::<_, SystemTime>(6))?,
    })
}

/// The action's own columns, in the order the statements below bind them.
fn action_columns(action: &FeatureAction) -> (Option<&str>, Option<&'static str>) {
    match action {
        FeatureAction::SetToggle { toggle, state } => {
            (Some(toggle.as_str()), Some(state_as_str(*state)))
        }
        FeatureAction::PickUp => (None, None),
    }
}

fn check_action(action: &FeatureAction) -> Result<()> {
    match action {
        FeatureAction::SetToggle { toggle, .. } => {
            if is_uuid(toggle.as_str()) {
                Ok(())
            } else {
                Err(Error::NotFound("toggle"))
            }
        }
        FeatureAction::PickUp => Ok(()),
    }
}

/// A pickup code may not have a confirmation prompt, and refusing it is the honest answer rather than
/// accepting a field nothing reads.
///
/// A code that *does* something and hangs up can announce it. A pickup joins two people who are then
/// talking to each other, so there is no moment at which a prompt could be played to the person who
/// dialled it without playing it into their conversation. The database holds the same rule, so a direct
/// insert cannot store one either.
fn check_confirmation_suits(action: &FeatureAction, confirmation: Option<&PromptId>) -> Result<()> {
    match (action, confirmation) {
        (FeatureAction::PickUp, Some(_)) => Err(Error::Invalid(
            "a pickup code cannot announce anything: taking the call joins the two people, so there \
             is nothing to play it to"
                .to_owned(),
        )),
        _ => Ok(()),
    }
}

/// A named confirmation prompt has to be an id before the statement casts it to one: a cast of
/// arbitrary text to `uuid` is a database error rather than a refusal naming what was wrong.
fn check_confirmation(confirmation: Option<&PromptId>) -> Result<()> {
    match confirmation {
        Some(prompt) if !is_uuid(prompt.as_str()) => Err(Error::NotFound("prompt")),
        _ => Ok(()),
    }
}

/// Every feature code of the organisation, by code.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<FeatureCode>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM feature_codes WHERE tenant_id = $1::text::uuid ORDER BY code"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// The feature code the organisation has claimed for `code`, if it has one.
///
/// **Keyed on the organisation, which is what makes the whole feature safe.** The organisation here is
/// the one whose own registered phone placed the call, never one taken from the Request-URI: a stranger
/// can put any host it likes in there, and a feature code that could be reached that way would let one
/// put the organisation into night mode from the internet.
pub async fn lookup(
    database: &Database,
    tenant: &TenantId,
    code: &str,
) -> Result<Option<FeatureCode>> {
    // A dialled string that is not shaped like a code cannot be one, and asking the database would be a
    // query on the path of every ordinary call. The gate is the point: this is consulted before the
    // number lookup, so it has to be cheap for everything that is not a feature code.
    if !is_feature_code(code) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM feature_codes
                 WHERE tenant_id = $1::text::uuid AND code = $2"
            ),
            &[&tenant.as_str(), &code],
        )
        .await?;
    row.as_ref().map(from_row).transpose()
}

/// A feature code as it was dialled: the code, and the digits the caller added after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialled {
    pub code: FeatureCode,
    /// The digits after the code, for an action that takes them. `None` for a code dialled exactly as
    /// it is stored, which is every code of an action that takes no argument.
    pub argument: Option<String>,
}

/// What the organisation's feature codes make of `dialled`, the string a phone actually sent.
///
/// [`lookup`] answers for the code alone. This answers for what was dialled, which is not the same
/// thing once a code may carry a target: `*8` and `*8201` are the same feature aimed at different
/// people, and only the dialled string says which.
///
/// **Exact first, then the longest code that is a prefix of it.** Exact wins so an organisation that
/// wants `*8201` to mean something of its own can say so, and the longest prefix wins so `*8` and `*81`
/// can both exist without the shorter one swallowing the other's calls.
///
/// **A prefix only ever matches for an action that says it takes an argument**
/// ([`FeatureAction::takes_an_argument`]), and the remainder has to be a number an extension could
/// have. Both halves matter: without the first, `*721` would find `*72` and flip night mode on a
/// mis-keyed digit; without the second, `*8` would answer for `*8999999999`.
pub async fn lookup_dialled(
    database: &Database,
    tenant: &TenantId,
    dialled: &str,
) -> Result<Option<Dialled>> {
    // The same gate as `lookup`, and for the same reason: this is consulted before the number lookup on
    // every call, and nothing not shaped like a code can be one. A prefix match cannot widen that — a
    // code starts with `*` or `#`, so anything that one is a prefix of starts with the same character.
    if !is_feature_code(dialled) {
        return Ok(None);
    }
    let connection = database.get().await?;
    // Every code of the organisation that `dialled` starts with, longest first — at most a handful of
    // rows, since the table holds one row per feature an organisation has. One query rather than one
    // per candidate length, so a dialled code costs the same whatever its length.
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM feature_codes
                 WHERE tenant_id = $1::text::uuid AND left($2, length(code)) = code
                 ORDER BY length(code) DESC"
            ),
            &[&tenant.as_str(), &dialled],
        )
        .await?;
    for row in &rows {
        let code = from_row(row)?;
        if code.code == dialled {
            return Ok(Some(Dialled {
                code,
                argument: None,
            }));
        }
        let remainder = &dialled[code.code.len()..];
        if code.action.takes_an_argument() && crate::extensions::check_number(remainder).is_ok() {
            return Ok(Some(Dialled {
                code,
                argument: Some(remainder.to_owned()),
            }));
        }
    }
    Ok(None)
}

/// Claim a code for the organisation.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &FeatureCodeSettings,
) -> Result<FeatureCode> {
    let code = check_code(&settings.code)?;
    let name = clean_name("feature code", &settings.name)?;
    check_action(&settings.action)?;
    check_confirmation(settings.confirmation.as_ref())?;
    check_confirmation_suits(&settings.action, settings.confirmation.as_ref())?;
    let (toggle, state) = action_columns(&settings.action);
    let confirmation = settings.confirmation.as_ref().map(PromptId::as_str);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO feature_codes
                     (tenant_id, code, name, action, toggle_id, toggle_state, confirmation)
                 VALUES ($1::text::uuid, $2, $3, $4, $5::text::uuid, $6, $7::text::uuid)
                 RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &code,
                &name,
                &settings.action.kind(),
                &toggle,
                &state,
                &confirmation,
            ],
        )
        .await
        .map_err(duplicate_or_missing_toggle(&code, &name))?;
    let created = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "feature-code.created",
        &code,
    )
    .await?;
    transaction.commit().await?;
    Ok(created)
}

/// Change what a code is called or what it does. The code itself is the key, so changing it is claiming
/// another one.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    code: &str,
    settings: &FeatureCodeSettings,
) -> Result<FeatureCode> {
    let existing = check_code(code)?;
    let wanted = check_code(&settings.code)?;
    if existing != wanted {
        return Err(Error::Invalid(
            "a feature code's own code is how it is addressed: delete it and claim the other one"
                .to_owned(),
        ));
    }
    let name = clean_name("feature code", &settings.name)?;
    check_action(&settings.action)?;
    check_confirmation(settings.confirmation.as_ref())?;
    check_confirmation_suits(&settings.action, settings.confirmation.as_ref())?;
    let (toggle, state) = action_columns(&settings.action);
    let confirmation = settings.confirmation.as_ref().map(PromptId::as_str);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE feature_codes SET name = $3, action = $4, toggle_id = $5::text::uuid,
                     toggle_state = $6, confirmation = $7::text::uuid
                 WHERE tenant_id = $1::text::uuid AND code = $2 RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &existing,
                &name,
                &settings.action.kind(),
                &toggle,
                &state,
                &confirmation,
            ],
        )
        .await
        .map_err(duplicate_or_missing_toggle(&existing, &name))?
        .ok_or(Error::NotFound("feature code"))?;
    let updated = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "feature-code.updated",
        &existing,
    )
    .await?;
    transaction.commit().await?;
    Ok(updated)
}

/// Give up a code.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    code: &str,
) -> Result<()> {
    let code = check_code(code)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "DELETE FROM feature_codes WHERE tenant_id = $1::text::uuid AND code = $2
             RETURNING code",
            &[&tenant.as_str(), &code],
        )
        .await?
        .ok_or(Error::NotFound("feature code"))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "feature-code.deleted",
        &code,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// A unique violation on either of the table's two keys, told apart so the message names the right one,
/// and a foreign-key violation on a toggle that is not the organisation's.
fn duplicate_or_missing_toggle(
    code: &str,
    name: &str,
) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let code = code.to_owned();
    let name = name.to_owned();
    move |error| {
        if error
            .as_db_error()
            .and_then(|db| db.constraint())
            .is_some_and(|constraint| constraint.contains("confirmation"))
        {
            return Error::NotFound("prompt");
        }
        if error
            .as_db_error()
            .and_then(|db| db.constraint())
            .is_some_and(|constraint| constraint.contains("toggle_id"))
        {
            // The composite foreign key is on `(tenant_id, toggle_id)`, so this is also what a toggle of
            // *another* organisation gives: from here the two are the same thing, and saying "no such
            // toggle" is both true and the only thing worth telling a caller who named one.
            return Error::NotFound("toggle");
        }
        if error
            .as_db_error()
            .and_then(|db| db.constraint())
            .is_some_and(|constraint| constraint.ends_with("_name_key"))
        {
            return Error::Conflict(format!(
                "a feature code named \u{201c}{name}\u{201d} already exists"
            ));
        }
        conflict_on_duplicate(|| format!("the code {code} is already claimed"))(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_starts_with_a_reserved_character_and_holds_only_what_a_keypad_sends() {
        for code in ["*72", "#72", "*8", "##", "*123456789012345"] {
            assert!(is_feature_code(code), "{code} should be a feature code");
        }
        for code in [
            "",
            "*",
            "#",
            "72",
            "+3155501",
            "*7a",
            "*72#x",
            "*1234567890123456",
            " *72",
        ] {
            assert!(
                !is_feature_code(code),
                "{code} should not be a feature code"
            );
        }
    }

    #[test]
    fn a_code_is_trimmed_and_a_refusal_says_what_to_do() {
        assert_eq!(check_code("  *72  ").expect("a code"), "*72");
        let error = check_code("72").expect_err("a bare number is not a code");
        let message = error.to_string();
        assert!(message.contains('*') && message.contains('#'), "{message}");
    }

    /// The disjointness this module leans on, from its own side: nothing that passes
    /// [`is_feature_code`] can be an extension number. The other three directions are held across the
    /// crate boundary by `a_feature_code_can_never_be_a_number` in `tests/postgres.rs`, which can see
    /// the flow crate's validator.
    #[test]
    fn no_feature_code_is_an_extension_number() {
        for code in ["*72", "#72", "*8", "##", "*123456"] {
            assert!(
                crate::extensions::check_number(code).is_err(),
                "{code} must not also be an extension number"
            );
        }
        // And the other way: the longest and shortest extension numbers are not codes.
        for number in ["20", "999999", "201"] {
            assert!(
                crate::extensions::check_number(number).is_ok(),
                "{number} should be an extension number"
            );
            assert!(
                !is_feature_code(number),
                "{number} must not also be a feature code"
            );
        }
    }

    /// Every state round-trips through the spelling this database uses, so a row written by this
    /// release is read back as the state it was written as.
    #[test]
    fn a_state_is_stored_and_read_back_as_itself() {
        for state in [ToggleSetting::On, ToggleSetting::Off, ToggleSetting::Flip] {
            assert_eq!(
                parse_state(state_as_str(state)).expect("a stored state"),
                state
            );
        }
        assert!(parse_state("sideways").is_err());
    }

    #[test]
    fn an_action_is_read_back_from_the_shape_the_api_sends() {
        let settings: FeatureCodeSettings = serde_json::from_str(
            r#"{"code":"*72","name":"Night mode on","action":{"kind":"set_toggle",
                "toggle":"0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b","state":"on"}}"#,
        )
        .expect("the settings");
        assert_eq!(settings.code, "*72");
        assert_eq!(
            settings.action,
            FeatureAction::SetToggle {
                toggle: ToggleId::from("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
                state: ToggleSetting::On,
            }
        );
    }

    #[test]
    fn a_toggle_that_is_not_an_id_is_refused_before_any_query() {
        let error = check_action(&FeatureAction::SetToggle {
            toggle: ToggleId::from("night"),
            state: ToggleSetting::On,
        })
        .expect_err("not an id");
        assert!(matches!(error, Error::NotFound("toggle")));
    }
}
