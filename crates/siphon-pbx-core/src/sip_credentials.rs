//! SIP credentials: what a phone registers with. The username is the extension's number and the realm
//! is the organisation's SIP domain; the password is generated here, handed out once and never kept.
//! What is kept is the HA1 of each digest algorithm a phone may use, MD5 (which most phones still
//! offer) and SHA-256 (RFC 7616): all siphon-sip needs to check a registration, and not enough to
//! register as the phone.
//!
//! An extension has one main credential (the username is its number) and may have any number of device
//! credentials beside it, one per device, each with a username of its own (`<number>-<suffix>`) and an
//! optional expiry. A device is revoked on its own, and leaves the main credential and the other devices
//! working. The `sip_credentials` view serves all of them, and names the extension each belongs to.

use std::time::{Duration, SystemTime};

use md5::{Digest, Md5};
use ring::digest;
use serde::Serialize;
use siphon_pbx_flow::ids::ExtensionId;

use crate::audit::{self, Actor, Attribution, SecretAuthority};
use crate::credential_changes::{self, Change};
use crate::db::Database;
use crate::error::{Error, Result, is_foreign_key_violation};
use crate::password::{fill_random, to_hex};
use crate::{TenantId, time};

/// How long a generated password is.
pub const PASSWORD_CHARS: usize = 24;

/// The login role siphon-sip's credential backend connects as: a member of `siphon_sip_auth`
/// (migration 0008), which can read only the `sip_credentials` view. `crate::database_roles` sets it up.
pub const BACKEND_ROLE: &str = "siphon_sip";

/// The shortest a device credential may live: anything less is gone before its phone has registered.
pub const MIN_DEVICE_TTL: Duration = Duration::from_secs(60);

/// The longest a device credential may be given to live. A credential that should outlast it has no expiry.
pub const MAX_DEVICE_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// The longest a device's label may be, in characters.
pub const MAX_DEVICE_LABEL_CHARS: usize = 64;

/// How many random suffixes to try for a device's username before giving up. A collision needs the same
/// six of 32 characters, one in a billion, so a second try is already unlikely.
const USERNAME_ATTEMPTS: usize = 5;

/// How many characters of random make a device's username unique beside its number.
const SUFFIX_CHARS: usize = 6;

/// What a device's username suffix is drawn from: base 32, lower case, so it reads the same typed into a
/// phone as written on a page. There are 32 characters, which divides 256, so every byte masked to five
/// bits picks one with equal probability.
const SUFFIX_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// How many expired device credentials one sweep removes: more wait for the next one.
const EXPIRED_PER_SWEEP: i64 = 200;

/// The characters a password is drawn from: letters and digits nobody mistakes for one another when
/// typing a password into a phone (no 0, O, 1, I or l). There are 57, so 24 of them carry about
/// 140 bits.
const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";

/// A random byte is used only below this, the largest multiple of the alphabet's size a byte holds, so
/// every character is equally likely.
const ACCEPT_BELOW: usize = 256 / ALPHABET.len() * ALPHABET.len();

/// How many times to draw random bytes before giving up on the random number generator.
const DRAWS: usize = 16;

/// The password characters `bytes` make, leaving out the bytes that would favour some characters over
/// others. `None` if the bytes run out first.
fn password_from(bytes: impl IntoIterator<Item = u8>) -> Option<String> {
    let password: String = bytes
        .into_iter()
        .map(usize::from)
        .filter(|byte| *byte < ACCEPT_BELOW)
        .filter_map(|byte| ALPHABET.get(byte % ALPHABET.len()).copied().map(char::from))
        .take(PASSWORD_CHARS)
        .collect();
    (password.len() == PASSWORD_CHARS).then_some(password)
}

/// A new password.
pub fn new_password() -> Result<String> {
    // 64 bytes nearly always hold 24 that are kept (each is kept with probability 228/256).
    for _ in 0..DRAWS {
        let mut bytes = [0u8; 64];
        fill_random(&mut bytes)?;
        if let Some(password) = password_from(bytes) {
            return Ok(password);
        }
    }
    Err(Error::Random)
}

/// The MD5 HA1 (RFC 2617 section 3.2.2.2, RFC 7616 section 3.4.2): MD5 of `username:realm:password`,
/// in lower-case hex.
pub fn ha1_md5(username: &str, realm: &str, password: &str) -> String {
    to_hex(Md5::digest(format!("{username}:{realm}:{password}").as_bytes()).as_slice())
}

/// The SHA-256 HA1 (RFC 7616 section 3.4.2): SHA-256 of `username:realm:password`, in lower-case hex.
pub fn ha1_sha256(username: &str, realm: &str, password: &str) -> String {
    to_hex(
        digest::digest(
            &digest::SHA256,
            format!("{username}:{realm}:{password}").as_bytes(),
        )
        .as_ref(),
    )
}

/// A credential just issued. The password is shown this once; no `Debug`, so it cannot end up in a
/// log.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct IssuedCredential {
    pub username: String,
    pub realm: String,
    pub password: String,
}

/// A device credential just issued. The password is shown this once; no `Debug`, so it cannot end up in a
/// log.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct IssuedDeviceCredential {
    pub id: String,
    pub username: String,
    pub realm: String,
    pub password: String,
    /// When siphon-sip stops accepting it, or `None` for one that does not expire.
    pub expires_at: Option<jiff::Timestamp>,
}

/// One of an extension's device credentials as the Extensions page shows it: never the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceCredentialState {
    pub id: String,
    pub username: String,
    pub label: Option<String>,
    /// The SIP domain its digests were made for.
    pub realm: String,
    pub issued_at: jiff::Timestamp,
    /// When it stops working. One already past is removed within a minute, and until then siphon-sip refuses it.
    pub expires_at: Option<jiff::Timestamp>,
    /// Whether the realm is still the organisation's SIP domain. If not, siphon-sip no longer reads the
    /// digests and the device needs a new credential.
    pub current: bool,
}

/// An extension's credential as the Extensions page shows it: never the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialState {
    pub number: ExtensionId,
    /// The SIP domain its digests were made for.
    pub realm: String,
    pub rotated_at: jiff::Timestamp,
    /// Whether that is still the organisation's SIP domain. If not, siphon-sip no longer reads the
    /// digests and the phone needs a new password.
    pub current: bool,
}

/// Refuse a credential write unless `secrets` allows it. Issuing, rotating and revoking a credential is all
/// the same thing to the authority: setting or clearing a secret, so a view of the organisation is refused
/// ([`Error::HoldsASecret`]) and a token without the scope for it is ([`Error::NeedsSecretScope`]). Decided
/// here, in the write, and before it touches anything, so no caller can reach a credential by forgetting to
/// ask.
fn may_handle_a_credential(secrets: SecretAuthority) -> Result<()> {
    secrets.may_write("the credential", true, true, true)
}

/// Issue a new password for an extension's phone, replacing the one it had. Refused while the
/// organisation has no SIP domain, since the digests are made for it. `secrets` must allow handling a
/// credential: see [`SecretAuthority`].
pub async fn issue(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<IssuedCredential> {
    may_handle_a_credential(secrets)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Holds off a change of SIP domain until the digests for this one are stored.
    let realm: Option<String> = transaction
        .query_opt(
            "SELECT sip_domain FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let realm = realm.ok_or_else(|| {
        Error::Conflict(
            "this organisation has no SIP domain yet: the operator gives it one, and phones register in it"
                .to_owned(),
        )
    })?;
    let username = number.as_str();
    let password = new_password()?;
    transaction
        .execute(
            "INSERT INTO extension_credentials (tenant_id, number, realm, ha1_md5, ha1_sha256)
             VALUES ($1::text::uuid, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, number) DO UPDATE
             SET realm = EXCLUDED.realm, ha1_md5 = EXCLUDED.ha1_md5,
                 ha1_sha256 = EXCLUDED.ha1_sha256, rotated_at = now()",
            &[
                &tenant.as_str(),
                &username,
                &realm,
                &ha1_md5(username, &realm, &password),
                &ha1_sha256(username, &realm, &password),
            ],
        )
        .await
        .map_err(|error| {
            if is_foreign_key_violation(&error) {
                Error::NotFound("extension")
            } else {
                Error::Database(error)
            }
        })?;
    // The phone's old hash may be cached by siphon-sip on every node; a digest that still matches it is
    // never re-read, so the old password would keep working until the entry ran out.
    credential_changes::record(
        &transaction,
        Change::Extension {
            tenant,
            number: username,
        },
    )
    .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "credential.issued",
        username,
    )
    .await?;
    transaction.commit().await?;
    Ok(IssuedCredential {
        username: username.to_owned(),
        realm,
        password,
    })
}

/// Take an extension's credential away: its phone can no longer register. `secrets` must allow handling a
/// credential: see [`SecretAuthority`].
pub async fn revoke(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<()> {
    may_handle_a_credential(secrets)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let revoked = transaction
        .execute(
            "DELETE FROM extension_credentials WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?;
    if revoked == 0 {
        return Err(Error::NotFound("credential"));
    }
    credential_changes::record(
        &transaction,
        Change::Extension {
            tenant,
            number: number.as_str(),
        },
    )
    .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "credential.revoked",
        number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Every extension of the organisation that has a credential, by number.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<CredentialState>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT extension_credentials.number, extension_credentials.realm,
                    extension_credentials.rotated_at,
                    COALESCE(extension_credentials.realm = tenants.sip_domain, false)
             FROM extension_credentials
             JOIN tenants ON tenants.id = extension_credentials.tenant_id
             WHERE extension_credentials.tenant_id = $1::text::uuid
             ORDER BY length(extension_credentials.number), extension_credentials.number",
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(CredentialState {
                number: ExtensionId::from(row.get::<_, String>(0)),
                realm: row.get(1),
                rotated_at: time::timestamp(row.get::<_, SystemTime>(2))?,
                current: row.get(3),
            })
        })
        .collect()
}

/// A device's username suffix: [`SUFFIX_CHARS`] random characters of [`SUFFIX_ALPHABET`].
fn new_device_suffix() -> Result<String> {
    let mut bytes = [0u8; SUFFIX_CHARS];
    fill_random(&mut bytes)?;
    Ok(suffix_from(bytes))
}

/// The suffix `bytes` make: each byte's low five bits pick a character.
fn suffix_from(bytes: [u8; SUFFIX_CHARS]) -> String {
    bytes
        .iter()
        .map(|byte| {
            SUFFIX_ALPHABET
                .get(usize::from(byte & 0x1f))
                .copied()
                .map_or('?', char::from)
        })
        .collect()
}

/// A label as it is kept: trimmed, with nothing for an empty one. A label that is too long, or has a control
/// character in it (which would reach logs and the audit view as it is), is refused.
fn checked_label(label: Option<String>) -> Result<Option<String>> {
    let Some(label) = label else {
        return Ok(None);
    };
    let label = label.trim();
    if label.is_empty() {
        return Ok(None);
    }
    if label.chars().count() > MAX_DEVICE_LABEL_CHARS {
        return Err(Error::Invalid(format!(
            "a device's label is at most {MAX_DEVICE_LABEL_CHARS} characters"
        )));
    }
    if label.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "a device's label holds no control characters".to_owned(),
        ));
    }
    Ok(Some(label.to_owned()))
}

/// How long a device credential lives, in whole seconds, or `None` for one that does not expire.
fn checked_ttl(ttl: Option<Duration>) -> Result<Option<i64>> {
    let Some(ttl) = ttl else {
        return Ok(None);
    };
    if ttl < MIN_DEVICE_TTL || ttl > MAX_DEVICE_TTL {
        return Err(Error::Invalid(format!(
            "a device credential lives for at least {} seconds and at most {} days",
            MIN_DEVICE_TTL.as_secs(),
            MAX_DEVICE_TTL.as_secs() / 86_400
        )));
    }
    // At most 365 days of seconds, so it always fits.
    Ok(Some(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX)))
}

/// Issue a credential for one more device of an extension, beside the main one and the other devices'. It has
/// a username of its own, `<number>-<suffix>`, so it can be revoked alone and never replaces another. Refused
/// while the organisation has no SIP domain. `secrets` must allow handling a credential: see
/// [`SecretAuthority`].
///
/// `ttl`, when there is one, is how long it works: siphon-sip refuses it from then on and it is removed
/// within a minute ([`expire_devices`]). Between [`MIN_DEVICE_TTL`] and [`MAX_DEVICE_TTL`].
pub async fn issue_device(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    number: &ExtensionId,
    label: Option<String>,
    ttl: Option<Duration>,
) -> Result<IssuedDeviceCredential> {
    may_handle_a_credential(secrets)?;
    let label = checked_label(label)?;
    let ttl_secs = checked_ttl(ttl)?;
    let attribution = Attribution::of(by);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Holds off a change of SIP domain until the digests for this one are stored.
    let realm: Option<String> = transaction
        .query_opt(
            "SELECT sip_domain FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let realm = realm.ok_or_else(|| {
        Error::Conflict(
            "this organisation has no SIP domain yet: the operator gives it one, and phones register in it"
                .to_owned(),
        )
    })?;
    let password = new_password()?;
    for _ in 0..USERNAME_ATTEMPTS {
        let username = format!("{}-{}", number.as_str(), new_device_suffix()?);
        // A username already taken in the realm inserts nothing, which is told from a missing extension
        // (a foreign key violation, below) and tried again with another suffix.
        let inserted = transaction
            .query_opt(
                "INSERT INTO extension_device_credentials
                     (tenant_id, number, username, label, realm, ha1_md5, ha1_sha256, expires_at,
                      issued_by_kind, issued_by_id, issued_by_name)
                 VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7,
                         now() + ($8::bigint * interval '1 second'), $9, $10::text::uuid, $11)
                 ON CONFLICT (realm, username) DO NOTHING
                 RETURNING id::text, expires_at",
                &[
                    &tenant.as_str(),
                    &number.as_str(),
                    &username,
                    &label,
                    &realm,
                    &ha1_md5(&username, &realm, &password),
                    &ha1_sha256(&username, &realm, &password),
                    &ttl_secs,
                    &attribution.kind,
                    &attribution.id,
                    &attribution.name,
                ],
            )
            .await
            .map_err(|error| {
                if is_foreign_key_violation(&error) {
                    Error::NotFound("extension")
                } else {
                    Error::Database(error)
                }
            })?;
        let Some(row) = inserted else {
            continue;
        };
        let expires_at = row
            .get::<_, Option<SystemTime>>(1)
            .map(time::timestamp)
            .transpose()?;
        // A new username was never cached, so this only tells the other nodes there is one more; recorded
        // last, with the audit entry.
        credential_changes::record(
            &transaction,
            Change::DeviceCredential {
                realm: &realm,
                username: &username,
                drops_bindings: false,
            },
        )
        .await?;
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "credential.device_issued",
            &username,
        )
        .await?;
        transaction.commit().await?;
        return Ok(IssuedDeviceCredential {
            id: row.get(0),
            username,
            realm,
            password,
            expires_at,
        });
    }
    Err(Error::Random)
}

/// Take one device's credential away: that device can no longer register and what it registered is removed,
/// and the extension's main credential and its other devices are left as they are. `secrets` must allow
/// handling a credential: see [`SecretAuthority`].
pub async fn revoke_device(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    number: &ExtensionId,
    id: &str,
) -> Result<()> {
    may_handle_a_credential(secrets)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Compared as text, so an id that is not a UUID matches nothing, which is `NotFound` like any other.
    let revoked = transaction
        .query_opt(
            "DELETE FROM extension_device_credentials
             WHERE tenant_id = $1::text::uuid AND number = $2 AND id::text = $3
             RETURNING realm, username",
            &[&tenant.as_str(), &number.as_str(), &id],
        )
        .await?
        .ok_or(Error::NotFound("credential"))?;
    let (realm, username): (String, String) = (revoked.get(0), revoked.get(1));
    credential_changes::record(
        &transaction,
        Change::DeviceCredential {
            realm: &realm,
            username: &username,
            drops_bindings: true,
        },
    )
    .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "credential.device_revoked",
        &username,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Every device credential of one extension, oldest first. Never a password.
pub async fn list_devices(
    database: &Database,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<Vec<DeviceCredentialState>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT extension_device_credentials.id::text, extension_device_credentials.username,
                    extension_device_credentials.label, extension_device_credentials.realm,
                    extension_device_credentials.issued_at, extension_device_credentials.expires_at,
                    COALESCE(extension_device_credentials.realm = tenants.sip_domain, false)
             FROM extension_device_credentials
             JOIN tenants ON tenants.id = extension_device_credentials.tenant_id
             WHERE extension_device_credentials.tenant_id = $1::text::uuid
               AND extension_device_credentials.number = $2
             ORDER BY extension_device_credentials.issued_at, extension_device_credentials.username",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(DeviceCredentialState {
                id: row.get(0),
                username: row.get(1),
                label: row.get(2),
                realm: row.get(3),
                issued_at: time::timestamp(row.get::<_, SystemTime>(4))?,
                expires_at: row
                    .get::<_, Option<SystemTime>>(5)
                    .map(time::timestamp)
                    .transpose()?,
                current: row.get(6),
            })
        })
        .collect()
}

/// Delete the device credentials whose expiry has passed, and say how many went.
///
/// siphon-sip refuses an expired credential on its own (`auth.database.expires_column`), so this is not what
/// keeps one out: it is what makes the device leave at its expiry and not at its next refresh (each is
/// recorded as a change that also removes the bindings it registered), and what stops the table keeping
/// rows nobody can use. Every node may run it, and two at once delete each row once: a row one has locked is
/// skipped by the other, and the one that deleted it records the change, which every node reads.
///
/// Each is audited as `credential.device_expired`, under the account that issued it.
pub async fn expire_devices(database: &Database) -> Result<u64> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let expired = transaction
        .query(
            "DELETE FROM extension_device_credentials
             WHERE id IN (
                 SELECT id FROM extension_device_credentials
                 WHERE expires_at <= now()
                 ORDER BY expires_at, id
                 LIMIT $1
                 FOR UPDATE SKIP LOCKED
             )
             RETURNING tenant_id::text, realm, username, issued_by_kind, issued_by_id::text,
                       issued_by_name",
            &[&EXPIRED_PER_SWEEP],
        )
        .await?;
    for row in &expired {
        let tenant = TenantId::new(row.get::<_, String>(0));
        let (realm, username): (String, String) = (row.get(1), row.get(2));
        credential_changes::record(
            &transaction,
            Change::DeviceCredential {
                realm: &realm,
                username: &username,
                drops_bindings: true,
            },
        )
        .await?;
        audit::record_attributed(
            &transaction,
            &tenant,
            &row.get::<_, String>(3),
            &row.get::<_, String>(4),
            &row.get::<_, String>(5),
            "credential.device_expired",
            &username,
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(u64::try_from(expired.len()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md5_hex(text: &str) -> String {
        to_hex(Md5::digest(text.as_bytes()).as_slice())
    }

    fn sha256_hex(text: &str) -> String {
        to_hex(digest::digest(&digest::SHA256, text.as_bytes()).as_ref())
    }

    /// The response to the challenge in RFC 7616 section 3.9.1 (qop=auth, GET /dir/index.html), from
    /// an HA1.
    fn response(ha1: &str, hash: fn(&str) -> String) -> String {
        let ha2 = hash("GET:/dir/index.html");
        hash(&format!(
            "{ha1}:7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v:00000001:f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ:auth:{ha2}"
        ))
    }

    #[test]
    fn the_digests_answer_the_rfc_7616_example_challenge() {
        let md5 = ha1_md5("Mufasa", "http-auth@example.org", "Circle of Life");
        assert_eq!(response(&md5, md5_hex), "8ca523f5e9506fed4657c9700eebdbec");
        let sha256 = ha1_sha256("Mufasa", "http-auth@example.org", "Circle of Life");
        assert_eq!(
            response(&sha256, sha256_hex),
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
    }

    #[test]
    fn the_md5_digest_matches_the_rfc_2617_example() {
        assert_eq!(
            ha1_md5("Mufasa", "testrealm@host.com", "Circle Of Life"),
            "939e7578ed9e3c518a452acee763bce9"
        );
    }

    #[test]
    fn every_character_of_a_password_is_equally_likely() {
        // 0 is the first character and 56 the last; 57 and 227 wrap round to them again. 228 and above
        // are left out, or the first 28 characters would come up a fifth more often than the others.
        let mut bytes = vec![228, 255, 0, 56, 57, 227];
        bytes.extend(std::iter::repeat_n(1, 30));
        let password = password_from(bytes).expect("enough bytes");
        assert!(password.starts_with("A9A9"), "{password}");
        assert_eq!(password.len(), PASSWORD_CHARS);
        assert!(password.chars().skip(4).all(|character| character == 'B'));
        assert!(password_from([0u8; 10]).is_none(), "too few bytes");
        assert!(password_from([240u8; 64]).is_none(), "only bytes left out");
    }

    #[test]
    fn a_new_password_is_long_random_and_unambiguous() {
        assert_eq!(ALPHABET.len(), 57);
        for ambiguous in b"0O1Il" {
            assert!(!ALPHABET.contains(ambiguous));
        }
        let first = new_password().expect("password");
        let second = new_password().expect("password");
        assert_ne!(first, second);
        assert_eq!(first.len(), PASSWORD_CHARS);
        assert!(first.bytes().all(|byte| ALPHABET.contains(&byte)));
    }

    #[test]
    fn a_device_suffix_is_six_lower_case_base32_characters_each_byte_picking_one() {
        // The low five bits pick the character, so 0 and 32 are both `a` and 31 and 255 are both `7`.
        assert_eq!(suffix_from([0, 1, 25, 26, 31, 32]), "abz27a");
        assert_eq!(suffix_from([255, 31, 0, 32, 64, 224]), "77aaaa");
        let suffix = new_device_suffix().expect("suffix");
        assert_eq!(suffix.len(), SUFFIX_CHARS);
        assert!(suffix.bytes().all(|byte| SUFFIX_ALPHABET.contains(&byte)));
    }

    #[test]
    fn a_label_is_trimmed_and_an_empty_one_is_none() {
        assert_eq!(
            checked_label(Some("  Alice's phone ".to_owned())).expect("label"),
            Some("Alice's phone".to_owned())
        );
        assert_eq!(checked_label(Some("   ".to_owned())).expect("empty"), None);
        assert_eq!(checked_label(None).expect("none"), None);
    }

    #[test]
    fn a_label_of_the_most_characters_is_kept_and_one_more_is_refused() {
        // The boundary is in characters, not bytes: 64 two-byte characters are 128 bytes and are kept.
        let longest = "é".repeat(MAX_DEVICE_LABEL_CHARS);
        assert_eq!(
            checked_label(Some(longest.clone())).expect("longest"),
            Some(longest.clone())
        );
        assert!(matches!(
            checked_label(Some(format!("{longest}x"))),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            checked_label(Some("desk\nphone".to_owned())),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn a_lifetime_is_between_a_minute_and_a_year() {
        assert_eq!(checked_ttl(None).expect("none"), None);
        assert_eq!(
            checked_ttl(Some(MIN_DEVICE_TTL)).expect("shortest"),
            Some(60)
        );
        assert_eq!(
            checked_ttl(Some(MAX_DEVICE_TTL)).expect("longest"),
            Some(31_536_000)
        );
        assert!(matches!(
            checked_ttl(Some(Duration::from_secs(59))),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            checked_ttl(Some(MAX_DEVICE_TTL + Duration::from_secs(1))),
            Err(Error::Invalid(_))
        ));
    }
}
