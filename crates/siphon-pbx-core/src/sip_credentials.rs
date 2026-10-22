//! SIP credentials: what a phone registers with. The username is the extension's number and the realm
//! is the organisation's SIP domain; the password is generated here, handed out once and never kept.
//! What is kept is the HA1 of each digest algorithm a phone may use, MD5 (which most phones still
//! offer) and SHA-256 (RFC 7616): all siphon-sip needs to check a registration, and not enough to
//! register as the phone.

use std::time::SystemTime;

use md5::{Digest, Md5};
use ring::digest;
use serde::Serialize;
use siphon_pbx_flow::ids::ExtensionId;

use crate::audit::{self, Actor};
use crate::credential_changes::{self, Change};
use crate::db::Database;
use crate::error::{Error, Result, is_foreign_key_violation};
use crate::password::{fill_random, to_hex};
use crate::{TenantId, time};

/// How long a generated password is.
pub const PASSWORD_CHARS: usize = 24;

/// The login role siphon-sip's credential backend connects as: a member of `siphon_sip_auth`
/// (migration 0008), which can read only the `sip_credentials` view.
const BACKEND_ROLE: &str = "siphon_sip";

/// Ensure the login role siphon-sip's credential backend connects as exists with `password`, a member
/// of `siphon_sip_auth`, so it can read the `sip_credentials` view and nothing else. Idempotent, and
/// run at every start: the role is created if missing and its password set each time, so a rotated
/// secret takes effect on the next start. `password` must be hexadecimal (the caller reads it through
/// `Config::sip_auth_password`), so it goes into the role's password with no quoting question.
pub async fn ensure_backend_login(database: &Database, password: &str) -> Result<()> {
    if !password.bytes().all(|byte| byte.is_ascii_hexdigit()) || password.is_empty() {
        return Err(Error::Invalid(
            "the SIP auth password must be hexadecimal".to_owned(),
        ));
    }
    let connection = database.get().await?;
    // The role belongs to the whole server, so two databases migrating at once can both find it
    // missing; the second CREATE is a no-op inside the guard. The password is hexadecimal, so it
    // cannot break out of the literal.
    connection
        .batch_execute(&format!(
            "DO $$ BEGIN
                 IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{BACKEND_ROLE}') THEN
                     CREATE ROLE {BACKEND_ROLE} LOGIN;
                 END IF;
             END $$;
             ALTER ROLE {BACKEND_ROLE} WITH LOGIN PASSWORD '{password}';
             GRANT siphon_sip_auth TO {BACKEND_ROLE};"
        ))
        .await?;
    Ok(())
}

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

/// Issue a new password for an extension's phone, replacing the one it had. Refused while the
/// organisation has no SIP domain, since the digests are made for it.
pub async fn issue(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<IssuedCredential> {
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

/// Take an extension's credential away: its phone can no longer register.
pub async fn revoke(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<()> {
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
}
