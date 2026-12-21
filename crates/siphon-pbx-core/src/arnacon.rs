//! Arnacon: the extensions an Arnacon app identity calls as.
//!
//! The sponsor's phone app calls over HTTPS and a WebRTC data channel instead of SIP. siphon-sip will
//! terminate that protocol on one app listener (`arnacon_config::ArnaconConfig`), and an organisation's
//! administrator binds each app identity to one of its extensions, as it binds a Teams user
//! (`teams`). See migration 0158 for why an identity is unique across the deployment where a Teams number
//! is unique only within an organisation.
//!
//! Taking an identity's binding away (here, or by deleting its extension or disabling its organisation) is
//! recorded in `credential_changes`, so every node ends the app sessions of it on its own siphon-sip.
//!
//! **Ringing an extension rings its app beside its phones**: the directory a call runs against names each
//! extension's identity, and the live ring adds `sip:<identity>@<listener domain>` to the dial. **Calls from
//! the app are not routed yet**: the media engine cannot yet face a WebRTC browser on the other leg of a call
//! that rides the app's data call.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ExtensionId;

use crate::audit::{self, Actor};
use crate::credential_changes::{self, Change};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::{TenantId, is_uuid};

/// The longest DNS label, in characters (RFC 1035 section 2.3.4).
const MAX_LABEL: usize = 63;

/// The longest name, in characters (RFC 1035 section 2.3.4, without the root dot).
const MAX_NAME: usize = 253;

/// The most digits a DID has.
const MAX_DID: usize = 21;

/// The last label of an ENS-style name.
const NAME_SUFFIX: &str = "global";

/// One extension's Arnacon line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArnaconLine {
    pub extension: ExtensionId,
    /// The app identity, as stored: lower case.
    pub identity: String,
}

/// What an organisation's administrator sends to bind an extension to an app identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewArnaconLine {
    /// An ENS-style name (`<label>.<domain>.global`) or a DID (digits only, at most 21).
    pub identity: String,
}

/// Who an app identity is bound to: what a call that arrives from it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArnaconBinding {
    pub tenant: TenantId,
    pub line: ArnaconLine,
}

/// An app identity as it is stored, or why it is refused. Either an ENS-style name, `<label>.<domain>.global`
/// (DNS labels of letters, digits and hyphens, 1 to 63 each, neither starting nor ending with a hyphen, at
/// least three of them, the last `global`, at most 253 characters), or a DID (digits only, 1 to 21). Upper
/// case is folded rather than refused, because the name is typed by a person and DNS compares
/// case-insensitively. The table's CHECK says the same.
pub fn check_identity(text: &str) -> Result<String> {
    let identity = text.trim().to_ascii_lowercase();
    if is_did(&identity) || is_name(&identity) {
        Ok(identity)
    } else {
        Err(Error::Invalid(format!(
            "{:?} is not an Arnacon identity: give a name such as \"alice.example.global\", or a DID of digits only, at most {MAX_DID} long",
            text.trim()
        )))
    }
}

fn is_did(identity: &str) -> bool {
    (1..=MAX_DID).contains(&identity.len()) && identity.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_name(identity: &str) -> bool {
    if identity.len() > MAX_NAME {
        return false;
    }
    let labels: Vec<&str> = identity.split('.').collect();
    labels.len() >= 3
        && labels.last() == Some(&NAME_SUFFIX)
        && labels.iter().all(|label| is_label(label))
}

fn is_label(label: &str) -> bool {
    (1..=MAX_LABEL).contains(&label.len())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// Every Arnacon line of an organisation, by extension number.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<ArnaconLine>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT extension_number, identity FROM arnacon_lines
             WHERE tenant_id = $1::text::uuid
             ORDER BY length(extension_number), extension_number",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows.iter().map(line).collect())
}

/// The Arnacon line of one extension, if it has one.
pub async fn for_extension(
    database: &Database,
    tenant: &TenantId,
    extension: &str,
) -> Result<Option<ArnaconLine>> {
    if !is_uuid(tenant.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT extension_number, identity FROM arnacon_lines
             WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension],
        )
        .await?;
    Ok(row.as_ref().map(line))
}

/// Whose an app identity is, across the whole deployment: the organisation and extension a call from that
/// identity is. `None` when nothing is bound to it, or `identity` is not one at all.
pub async fn by_identity(database: &Database, identity: &str) -> Result<Option<ArnaconBinding>> {
    let Ok(identity) = check_identity(identity) else {
        return Ok(None);
    };
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenant_id::text, extension_number, identity FROM arnacon_lines
             WHERE identity = $1",
            &[&identity],
        )
        .await?;
    Ok(row.map(|row| ArnaconBinding {
        tenant: TenantId::new(row.get::<_, String>(0)),
        line: ArnaconLine {
            extension: ExtensionId::from(row.get::<_, String>(1)),
            identity: row.get(2),
        },
    }))
}

/// Where an app identity stands: what siphon-sip is told when it asks whether the identity may call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// No extension is bound to it, or it is not an identity at all.
    Unbound,
    /// It is bound, but its organisation is disabled, which takes no new call.
    OrganisationDisabled(ArnaconBinding),
    /// It is bound in an enabled organisation: it may call, as its extension.
    Bound(ArnaconBinding),
}

/// [`by_identity`], with whether the organisation it is bound in is enabled.
pub async fn standing(database: &Database, identity: &str) -> Result<Standing> {
    let Ok(identity) = check_identity(identity) else {
        return Ok(Standing::Unbound);
    };
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT arnacon_lines.tenant_id::text, arnacon_lines.extension_number, arnacon_lines.identity,
                    tenants.disabled_at IS NOT NULL
             FROM arnacon_lines JOIN tenants ON tenants.id = arnacon_lines.tenant_id
             WHERE arnacon_lines.identity = $1",
            &[&identity],
        )
        .await?;
    Ok(match row {
        None => Standing::Unbound,
        Some(row) => {
            let binding = ArnaconBinding {
                tenant: TenantId::new(row.get::<_, String>(0)),
                line: ArnaconLine {
                    extension: ExtensionId::from(row.get::<_, String>(1)),
                    identity: row.get(2),
                },
            };
            if row.get::<_, bool>(3) {
                Standing::OrganisationDisabled(binding)
            } else {
                Standing::Bound(binding)
            }
        }
    })
}

/// Bind an extension to an app identity, replacing the binding it had.
///
/// An identity another extension holds, in this organisation or any other, is refused with
/// [`Error::Conflict`]: the app listener is one for the deployment, so one identity is one extension.
pub async fn bind(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    extension: &str,
    line: &NewArnaconLine,
) -> Result<ArnaconLine> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let identity = check_identity(&line.identity)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let exists: bool = transaction
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2)",
            &[&tenant.as_str(), &extension],
        )
        .await?
        .get(0);
    if !exists {
        return Err(Error::NotFound("extension"));
    }
    // The identity this replaces, if another: its app sessions end, as if it had been taken away.
    let replaced: Option<String> = transaction
        .query_opt(
            "SELECT identity FROM arnacon_lines
             WHERE tenant_id = $1::text::uuid AND extension_number = $2 AND identity <> $3",
            &[&tenant.as_str(), &extension, &identity],
        )
        .await?
        .map(|row| row.get(0));
    transaction
        .execute(
            "INSERT INTO arnacon_lines (tenant_id, extension_number, identity)
             VALUES ($1::text::uuid, $2, $3)
             ON CONFLICT (tenant_id, extension_number) DO UPDATE SET identity = excluded.identity",
            &[&tenant.as_str(), &extension, &identity],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{identity} is already bound to another extension")
        }))?;
    if let Some(replaced) = &replaced {
        credential_changes::record(&transaction, Change::AppIdentity(replaced)).await?;
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "arnacon_line.bound",
        &format!("{extension} {identity}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(ArnaconLine {
        extension: ExtensionId::from(extension.to_owned()),
        identity,
    })
}

/// Take an extension's Arnacon line away. The app identity is untouched; it is no longer anyone's.
pub async fn unbind(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    extension: &str,
) -> Result<()> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .query_opt(
            "DELETE FROM arnacon_lines WHERE tenant_id = $1::text::uuid AND extension_number = $2
             RETURNING identity",
            &[&tenant.as_str(), &extension],
        )
        .await?
        .ok_or(Error::NotFound("Arnacon line"))?;
    let identity: String = removed.get(0);
    // A session already up rides the channel its signed offer set up, so it is ended on every node.
    credential_changes::record(&transaction, Change::AppIdentity(&identity)).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "arnacon_line.unbound",
        &format!("{extension} {identity}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

fn line(row: &tokio_postgres::Row) -> ArnaconLine {
    ArnaconLine {
        extension: ExtensionId::from(row.get::<_, String>(0)),
        identity: row.get(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ens_style_name_is_stored_lower_case() {
        for (typed, stored) in [
            ("alice.example.global", "alice.example.global"),
            ("  Alice.Example.GLOBAL ", "alice.example.global"),
            ("a.b.global", "a.b.global"),
            ("alice.team-1.example.global", "alice.team-1.example.global"),
            ("7.8.global", "7.8.global"),
        ] {
            assert_eq!(
                check_identity(typed).unwrap_or_else(|error| panic!("{typed:?}: {error}")),
                stored,
                "{typed:?}"
            );
        }
        let longest_label = format!("{}.example.global", "a".repeat(MAX_LABEL));
        assert_eq!(
            check_identity(&longest_label).expect("the longest label"),
            longest_label
        );
    }

    /// **A stored identity is a SIP user part as it stands**: an app is rung at `sip:<identity>@<domain>`
    /// with the identity unescaped, so it may only hold what RFC 3261 §25.1 lets a `user` carry unescaped and
    /// siphon-sip's app listener passes through as is (letters, digits, `-` and `.` among them). A wider
    /// identity form would need escaping here first, and this fails before it ships.
    #[test]
    fn every_stored_identity_is_a_sip_user_part_needing_no_escape() {
        let unreserved = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.';
        for typed in [
            "alice.example.global",
            "Alice.Team-1.Example.GLOBAL",
            "7.8.global",
            "15550100",
            &"9".repeat(MAX_DID),
        ] {
            let stored = check_identity(typed).expect("an identity");
            assert!(stored.bytes().all(unreserved), "{stored:?}");
        }
    }

    #[test]
    fn a_did_is_digits_only_and_at_most_twenty_one() {
        for typed in ["1", "15550100", &"9".repeat(MAX_DID), "007"] {
            assert_eq!(check_identity(typed).expect("a DID"), typed, "{typed:?}");
        }
        assert_eq!(check_identity(" 15550100 ").expect("trimmed"), "15550100");
    }

    #[test]
    fn what_is_neither_a_name_nor_a_did_is_refused() {
        let two_longest_labels = format!("{}.{}.global", "a".repeat(63), "b".repeat(63));
        let way_too_long_name = format!("{0}.{0}.{0}.{0}.global", "a".repeat(MAX_LABEL));
        for refused in [
            String::new(),
            "   ".to_owned(),
            "9".repeat(MAX_DID + 1),
            "alice.example".to_owned(),
            "alice.global".to_owned(),
            "global".to_owned(),
            "alice.example.globalx".to_owned(),
            "alice.example.global.".to_owned(),
            "alice.example.com".to_owned(),
            "+15550100".to_owned(),
            "1555 0100".to_owned(),
            "alice example.global".to_owned(),
            "alice@example.global".to_owned(),
            "-alice.example.global".to_owned(),
            "alice-.example.global".to_owned(),
            "al_ice.example.global".to_owned(),
            "alice..example.global".to_owned(),
            ".alice.example.global".to_owned(),
            "kantoor\u{e9}.example.global".to_owned(),
            format!("{}.example.global", "a".repeat(MAX_LABEL + 1)),
            way_too_long_name,
        ] {
            assert!(
                matches!(check_identity(&refused), Err(Error::Invalid(_))),
                "{refused:?} was accepted"
            );
        }
        // The positive control: the same shape, within the limits, is accepted, so the refusals above are
        // for what they name and not for the shape.
        assert!(check_identity(&two_longest_labels).is_ok());
    }
}
