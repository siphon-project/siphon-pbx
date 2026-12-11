//! Sign-in by a trusted reverse proxy: a deployment embedded in another product's interface, whose proxy owns
//! the session and tells siphon-pbx who each request is in identity headers. Which requests are the proxy's (the
//! connecting address and its secret) is the API's to decide; this is what the headers mean and what they
//! become: a user of the one organisation, created on first sight and kept as the headers say.
//!
//! **Who.** `X-Siphon-Pbx-User` is the proxy's stable id for the person, kept as the user's issuer and subject
//! with the reserved [`ISSUER`], so it can never collide with an identity provider's (an issuer there is an
//! `https` URL). It is the key: a changed e-mail address or name updates the same user.
//!
//! **Encoding.** `X-Siphon-Pbx-User-Name` and each comma-separated entry of `X-Siphon-Pbx-Groups` are
//! percent-encoded UTF-8 (RFC 3986), so a name or a group can hold any character, a comma included (`%2C`).
//! The user id, the e-mail address and the role are plain printable ASCII. A value that does not decode, or
//! decodes to something that is not UTF-8, refuses the request rather than being guessed at.
//!
//! **What the headers decide, on every request.** The role is the proxy's alone: `administrator` or
//! `member`, applied as it comes, with no last-administrator guard, since the proxy and not this PBX decides
//! who administers it. The groups go through the organisation's group mappings, the same rows and the same
//! code the identity-provider sign-in uses ([`crate::identity_providers::group_mappings`]), so there is one way
//! groups become permission groups. A membership an administrator set by hand is never taken back.
//!
//! **The e-mail address is required and unique** in the organisation, as every account's is. One that is
//! missing, or that another user already has, refuses the request with a code saying which, rather than
//! creating an account nobody can tell apart from another.
//!
//! **Cost.** A request whose headers match the stored user is one read; only a change opens a transaction.

use crate::TenantId;
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Result, is_unique_violation};
use crate::identity_providers::{USER_COLUMNS, apply_mapped_groups, session_user};
use crate::sessions::SessionUser;
use crate::users::Role;

/// The issuer a user signed in by the trusted proxy is linked under. Not a URL, so it is no identity
/// provider's.
pub const ISSUER: &str = "urn:siphon-pbx:trusted-proxy";
/// The longest user id the proxy may send, in characters.
pub const MAX_USER_CHARS: usize = 255;
/// The longest a name is kept, in characters, as for an account an identity provider made.
pub const MAX_NAME_CHARS: usize = 80;
/// The longest group name, in characters, as a mapping may name.
pub const MAX_GROUP_CHARS: usize = 255;
/// The most groups one request may name.
pub const MAX_GROUPS: usize = 100;

/// The trusted reverse proxy as the deployment configured it: the networks it connects from and its secret.
pub struct TrustedProxy {
    sources: Vec<crate::trunks::SourceNetwork>,
    secret: Box<[u8]>,
}

impl std::fmt::Debug for TrustedProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrustedProxy")
            .field("sources", &self.sources.len())
            .finish_non_exhaustive()
    }
}

impl TrustedProxy {
    pub fn new(sources: Vec<crate::trunks::SourceNetwork>, secret: &str) -> Self {
        Self {
            sources,
            secret: secret.as_bytes().into(),
        }
    }

    /// Whether a request is the proxy's: it connected from one of the proxy's networks (`peer` is the
    /// address that connected, never one a header names) and presented the secret, compared in constant time.
    /// Anything else is nobody's, and its identity headers mean nothing.
    pub fn admits(&self, peer: std::net::IpAddr, presented: Option<&[u8]>) -> bool {
        let peer = peer.to_canonical();
        let from_a_source = self.sources.iter().any(|network| network.contains(peer));
        let secret = presented
            .is_some_and(|presented| crate::totp::equal_in_constant_time(&self.secret, presented));
        from_a_source && secret
    }
}

/// Who the identity headers say a request is, checked and decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The proxy's stable id for the person.
    pub user: String,
    pub name: String,
    pub email: String,
    pub role: Role,
    /// The groups the proxy puts them in, decoded, in the order sent, without duplicates.
    pub groups: Vec<String>,
}

/// Why identity headers from the trusted proxy name nobody who may be let in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// There is no user id: the proxy authenticated nobody.
    NoUser,
    /// A header is malformed: named, so the proxy's owner can find it.
    Invalid(&'static str),
    /// There is no e-mail address.
    EmailMissing,
    /// Another user of the organisation already has the e-mail address.
    EmailTaken,
}

impl Refusal {
    /// The code the answer carries.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoUser => "unauthorized",
            Self::Invalid(_) => "proxy_identity_invalid",
            Self::EmailMissing => "proxy_email_missing",
            Self::EmailTaken => "proxy_email_taken",
        }
    }

    /// What the answer says.
    pub fn message(self) -> String {
        match self {
            Self::NoUser => "sign in first".to_owned(),
            Self::Invalid(header) => format!(
                "the trusted proxy sent a malformed {header} header: X-Siphon-Pbx-User-Name and each X-Siphon-Pbx-Groups entry are percent-encoded UTF-8, the user, e-mail address and role plain printable ASCII"
            ),
            Self::EmailMissing => {
                "the trusted proxy sent no X-Siphon-Pbx-User-Email: every user needs an e-mail address".to_owned()
            }
            Self::EmailTaken => {
                "another user of this organisation already has the e-mail address the trusted proxy sent".to_owned()
            }
        }
    }
}

/// Decode percent-encoded UTF-8 (RFC 3986): `%XX` is the byte `XX`, anything else stands for itself. `None`
/// for a `%` not followed by two hexadecimal digits, a byte that is not printable ASCII before decoding, or a
/// result that is not UTF-8 or holds a control character.
pub fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if !(0x20..=0x7e).contains(&byte) {
            return None;
        }
        if byte == b'%' {
            let high = (*bytes.get(index + 1)? as char).to_digit(16)?;
            let low = (*bytes.get(index + 2)? as char).to_digit(16)?;
            decoded.push(u8::try_from(high * 16 + low).ok()?);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    if decoded.chars().any(char::is_control) {
        return None;
    }
    Some(decoded)
}

/// Whether `text` is plain printable ASCII.
fn is_printable_ascii(text: &str) -> bool {
    text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

impl Identity {
    /// Check and decode the identity headers, each `None` when the request did not carry it. A header value
    /// that is not visible ASCII cannot be read as text at all, and the caller refuses it before this.
    pub fn parse(
        user: Option<&str>,
        name: Option<&str>,
        email: Option<&str>,
        role: Option<&str>,
        groups: Option<&str>,
    ) -> std::result::Result<Self, Refusal> {
        let user = user.map(str::trim).filter(|user| !user.is_empty());
        let Some(user) = user else {
            return Err(Refusal::NoUser);
        };
        if !is_printable_ascii(user) || user.chars().count() > MAX_USER_CHARS {
            return Err(Refusal::Invalid("X-Siphon-Pbx-User"));
        }
        let email = email.map(str::trim).filter(|email| !email.is_empty());
        let Some(email) = email else {
            return Err(Refusal::EmailMissing);
        };
        if !is_printable_ascii(email) {
            return Err(Refusal::Invalid("X-Siphon-Pbx-User-Email"));
        }
        let email = crate::setup::clean_email(email)
            .map_err(|_| Refusal::Invalid("X-Siphon-Pbx-User-Email"))?;
        let role = match role.map(str::trim) {
            Some("administrator") => Role::Admin,
            Some("member") => Role::Member,
            _ => return Err(Refusal::Invalid("X-Siphon-Pbx-Role")),
        };
        let name = match name {
            None => String::new(),
            Some(name) => {
                percent_decode(name.trim()).ok_or(Refusal::Invalid("X-Siphon-Pbx-User-Name"))?
            }
        };
        let name = name.trim();
        // As for an account an identity provider made: no name is the address's local part.
        let name: String = if name.is_empty() {
            email.split('@').next().unwrap_or(&email)
        } else {
            name
        }
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
        let mut decoded: Vec<String> = Vec::new();
        for entry in groups.unwrap_or("").split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let group = percent_decode(entry).ok_or(Refusal::Invalid("X-Siphon-Pbx-Groups"))?;
            if group.is_empty() || group.chars().count() > MAX_GROUP_CHARS {
                return Err(Refusal::Invalid("X-Siphon-Pbx-Groups"));
            }
            if !decoded.contains(&group) {
                decoded.push(group);
            }
        }
        if decoded.len() > MAX_GROUPS {
            return Err(Refusal::Invalid("X-Siphon-Pbx-Groups"));
        }
        Ok(Self {
            user: user.to_owned(),
            name,
            email,
            role,
            groups: decoded,
        })
    }
}

/// Whether `user` already is what `identity` says: the same name, address and role.
fn matches(user: &SessionUser, identity: &Identity) -> bool {
    user.name == identity.name && user.email == identity.email && user.role == identity.role
}

/// The user of `tenant` the identity headers name: created on first sight, updated when the headers say
/// something else, with their mapped groups and role applied. The inner `Err` is a refusal the proxy is told;
/// the outer one is a failure.
pub async fn resolve(
    database: &Database,
    tenant: &TenantId,
    identity: &Identity,
) -> Result<std::result::Result<SessionUser, Refusal>> {
    // The one read an unchanged request costs: the user, and whether their mapped memberships are already
    // exactly what the groups map to (every mapped group held, by hand or by mapping, and no membership a
    // mapping gave that the groups no longer map to).
    let connection = database.get().await?;
    let current = connection
        .query_opt(
            &format!(
                "SELECT {USER_COLUMNS},
                    NOT EXISTS (
                        SELECT 1 FROM identity_provider_group_mappings mapping
                        WHERE mapping.tenant_id = users.tenant_id AND mapping.idp_group = ANY ($3)
                          AND NOT EXISTS (
                              SELECT 1 FROM permission_group_members member
                              WHERE member.user_id = users.id AND member.group_id = mapping.group_id))
                    AND NOT EXISTS (
                        SELECT 1 FROM permission_group_members member
                        WHERE member.user_id = users.id AND member.from_identity_provider
                          AND NOT EXISTS (
                              SELECT 1 FROM identity_provider_group_mappings mapping
                              WHERE mapping.tenant_id = users.tenant_id AND mapping.idp_group = ANY ($3)
                                AND mapping.group_id = member.group_id))
                 FROM users
                 WHERE tenant_id = $1::text::uuid AND oidc_issuer = $4 AND oidc_subject = $2"
            ),
            &[&tenant.as_str(), &identity.user, &identity.groups, &ISSUER],
        )
        .await?;
    if let Some(row) = &current {
        let user = session_user(row, tenant)?;
        if matches(&user, identity) && row.get::<_, bool>(4) {
            return Ok(Ok(user));
        }
    }
    drop(connection);
    update(database, tenant, identity).await
}

/// Create or bring the user up to date with `identity`, in one transaction.
async fn update(
    database: &Database,
    tenant: &TenantId,
    identity: &Identity,
) -> Result<std::result::Result<SessionUser, Refusal>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let find = format!(
        "SELECT {USER_COLUMNS} FROM users
         WHERE tenant_id = $1::text::uuid AND oidc_issuer = $2 AND oidc_subject = $3
         FOR UPDATE"
    );
    let found = transaction
        .query_opt(&find, &[&tenant.as_str(), &ISSUER, &identity.user])
        .await?;
    let taken_by_another = transaction
        .query_opt(
            "SELECT 1 FROM users
             WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2)
               AND (oidc_issuer IS DISTINCT FROM $3 OR oidc_subject IS DISTINCT FROM $4)",
            &[&tenant.as_str(), &identity.email, &ISSUER, &identity.user],
        )
        .await?
        .is_some();
    if taken_by_another {
        return Ok(Err(Refusal::EmailTaken));
    }
    let administrator = identity.role == Role::Admin;
    let user = match found {
        None => {
            // Two first requests at once both find nobody; the second insert does nothing, and the row the
            // first made is read back under its lock.
            let inserted = transaction
                .query_opt(
                    &format!(
                        "INSERT INTO users (tenant_id, email, name, password_hash, role, oidc_issuer,
                                            oidc_subject, admin_from_identity_provider)
                         VALUES ($1::text::uuid, $2, $3, NULL, $4, $5, $6, $7)
                         ON CONFLICT (tenant_id, oidc_issuer, oidc_subject)
                             WHERE oidc_subject IS NOT NULL DO NOTHING
                         RETURNING {USER_COLUMNS}"
                    ),
                    &[
                        &tenant.as_str(),
                        &identity.email,
                        &identity.name,
                        &identity.role.as_str(),
                        &ISSUER,
                        &identity.user,
                        &administrator,
                    ],
                )
                .await;
            match inserted {
                Ok(Some(row)) => {
                    let user = session_user(&row, tenant)?;
                    audit::record(
                        &transaction,
                        Some(tenant),
                        Actor::User(&user),
                        "user.created_by_trusted_proxy",
                        &format!("{} ({})", user.email, identity.role.as_str()),
                    )
                    .await?;
                    user
                }
                Ok(None) => {
                    let row = transaction
                        .query_one(&find, &[&tenant.as_str(), &ISSUER, &identity.user])
                        .await?;
                    let user = session_user(&row, tenant)?;
                    bring_up_to_date(&transaction, tenant, user, identity).await?
                }
                // The address was taken between the look above and the insert.
                Err(error) if is_unique_violation(&error) => return Ok(Err(Refusal::EmailTaken)),
                Err(error) => return Err(error.into()),
            }
        }
        Some(row) => {
            let user = session_user(&row, tenant)?;
            match bring_up_to_date(&transaction, tenant, user, identity).await {
                Ok(user) => user,
                Err(crate::error::Error::Database(error)) if is_unique_violation(&error) => {
                    return Ok(Err(Refusal::EmailTaken));
                }
                Err(error) => return Err(error),
            }
        }
    };
    apply_mapped_groups(
        &transaction,
        tenant,
        &user,
        &identity.groups,
        "user.groups_from_trusted_proxy",
    )
    .await?;
    transaction.commit().await?;
    Ok(Ok(user))
}

/// Write what `identity` says about an existing user where it differs, with the audit entries, and return
/// the user as they now are.
async fn bring_up_to_date(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    user: SessionUser,
    identity: &Identity,
) -> Result<SessionUser> {
    if user.name != identity.name || user.email != identity.email {
        transaction
            .execute(
                "UPDATE users SET name = $3, email = $4
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[
                    &tenant.as_str(),
                    &user.user_id.as_str(),
                    &identity.name,
                    &identity.email,
                ],
            )
            .await?;
        audit::record(
            transaction,
            Some(tenant),
            Actor::User(&user),
            "user.updated_by_trusted_proxy",
            &identity.email,
        )
        .await?;
    }
    if user.role != identity.role {
        transaction
            .execute(
                "UPDATE users SET role = $3, admin_from_identity_provider = $4
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[
                    &tenant.as_str(),
                    &user.user_id.as_str(),
                    &identity.role.as_str(),
                    &(identity.role == Role::Admin),
                ],
            )
            .await?;
        audit::record(
            transaction,
            Some(tenant),
            Actor::User(&user),
            "user.role_changed",
            &format!(
                "{} to {} (trusted proxy)",
                identity.email,
                identity.role.as_str()
            ),
        )
        .await?;
    }
    Ok(SessionUser {
        name: identity.name.clone(),
        email: identity.email.clone(),
        role: identity.role,
        ..user
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(
        user: Option<&str>,
        name: Option<&str>,
        email: Option<&str>,
        role: Option<&str>,
        groups: Option<&str>,
    ) -> std::result::Result<Identity, Refusal> {
        Identity::parse(user, name, email, role, groups)
    }

    #[test]
    fn percent_encoded_utf8_decodes_and_a_literal_comma_travels_as_2c() {
        assert_eq!(percent_decode("Jos%C3%A9%20M"), Some("José M".to_owned()));
        assert_eq!(
            percent_decode("Sales%2C%20North"),
            Some("Sales, North".to_owned())
        );
        assert_eq!(percent_decode("plain"), Some("plain".to_owned()));
        assert_eq!(percent_decode("%e2%82%ac"), Some("€".to_owned()));
        // Not encoding: a dangling or non-hexadecimal escape, raw bytes past ASCII, invalid UTF-8, a control.
        for refused in [
            "50%",
            "%4",
            "%zz",
            "Jos\u{e9}",
            "%C3%28",
            "%FF",
            "a%0Ab",
            "tab\there",
        ] {
            assert_eq!(percent_decode(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn identity_headers_are_decoded_into_who_the_request_is() {
        let identity = parse(
            Some(" local:admin "),
            Some("Jos%C3%A9%20Admin"),
            Some("admin@pbx.example.invalid"),
            Some("administrator"),
            Some("Sales%2C%20North, support ,,support"),
        )
        .expect("valid");
        assert_eq!(
            identity,
            Identity {
                user: "local:admin".to_owned(),
                name: "José Admin".to_owned(),
                email: "admin@pbx.example.invalid".to_owned(),
                role: Role::Admin,
                groups: vec!["Sales, North".to_owned(), "support".to_owned()],
            }
        );
        let member = parse(
            Some("u-42"),
            None,
            Some("someone@example.com"),
            Some("member"),
            None,
        )
        .expect("valid");
        assert_eq!(member.role, Role::Member);
        // No name is the address's local part, and no groups are none.
        assert_eq!(member.name, "someone");
        assert!(member.groups.is_empty());
    }

    #[test]
    fn identity_headers_that_name_nobody_or_are_malformed_are_refused_saying_which() {
        let email = Some("someone@example.com");
        let role = Some("member");
        assert_eq!(parse(None, None, email, role, None), Err(Refusal::NoUser));
        assert_eq!(
            parse(Some("  "), None, email, role, None),
            Err(Refusal::NoUser)
        );
        assert_eq!(
            parse(Some("u-1"), None, None, role, None),
            Err(Refusal::EmailMissing)
        );
        assert_eq!(
            parse(Some("u-1"), None, Some(" "), role, None),
            Err(Refusal::EmailMissing)
        );
        for (user, name, address, given_role, groups, header) in [
            ("u\u{e9}", None, email, role, None, "X-Siphon-Pbx-User"),
            (
                &"u".repeat(256)[..],
                None,
                email,
                role,
                None,
                "X-Siphon-Pbx-User",
            ),
            (
                "u-1",
                None,
                Some("not-an-address"),
                role,
                None,
                "X-Siphon-Pbx-User-Email",
            ),
            ("u-1", None, email, Some("admin"), None, "X-Siphon-Pbx-Role"),
            ("u-1", None, email, None, None, "X-Siphon-Pbx-Role"),
            (
                "u-1",
                Some("%C3%28"),
                email,
                role,
                None,
                "X-Siphon-Pbx-User-Name",
            ),
            (
                "u-1",
                None,
                email,
                role,
                Some("ok,%zz"),
                "X-Siphon-Pbx-Groups",
            ),
        ] {
            assert_eq!(
                parse(Some(user), name, address, given_role, groups),
                Err(Refusal::Invalid(header)),
                "{header}"
            );
        }
        let too_many = (0..=MAX_GROUPS)
            .map(|index| format!("g{index}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            parse(Some("u-1"), None, email, role, Some(&too_many)),
            Err(Refusal::Invalid("X-Siphon-Pbx-Groups"))
        );
        // The positive control: the same headers at the limit are fine.
        let at_limit = (0..MAX_GROUPS)
            .map(|index| format!("g{index}"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse(Some("u-1"), None, email, role, Some(&at_limit)).is_ok());
    }

    #[test]
    fn only_a_request_from_a_named_network_with_the_secret_is_the_proxys() {
        let proxy = TrustedProxy::new(
            vec![
                crate::trunks::SourceNetwork::parse_deployment_network("198.51.100.0/24")
                    .expect("network"),
            ],
            "a-long-random-secret-of-the-proxy-0001",
        );
        let inside: std::net::IpAddr = "198.51.100.7".parse().expect("address");
        let mapped: std::net::IpAddr = "::ffff:198.51.100.7".parse().expect("address");
        let outside: std::net::IpAddr = "203.0.113.7".parse().expect("address");
        let secret = Some(&b"a-long-random-secret-of-the-proxy-0001"[..]);
        // The positive control: both, and a dual-stack listener's IPv4-mapped form of the same address.
        assert!(proxy.admits(inside, secret));
        assert!(proxy.admits(mapped, secret));
        assert!(!proxy.admits(outside, secret));
        assert!(!proxy.admits(inside, None));
        assert!(!proxy.admits(inside, Some(b"a-long-random-secret-of-the-proxy-0002")));
        assert!(!proxy.admits(inside, Some(b"a-long-random-secret-of-the-proxy-000")));
        assert!(!proxy.admits(inside, Some(b"")));
    }

    #[test]
    fn each_refusal_has_its_own_code() {
        let codes = [
            Refusal::NoUser.code(),
            Refusal::Invalid("X").code(),
            Refusal::EmailMissing.code(),
            Refusal::EmailTaken.code(),
        ];
        let mut distinct = codes.to_vec();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), codes.len());
        assert!(
            Refusal::Invalid("X-Siphon-Pbx-Groups")
                .message()
                .contains("X-Siphon-Pbx-Groups")
        );
    }
}
