//! IMS lines: an extension reached through an IMS core rather than through a phone registered here.
//!
//! When siphon-pbx is an application server on ISC, the S-CSCF hands it a call with a `P-Served-User`
//! naming whose call it is (RFC 5502). The served user is an IMS public identity (an IMPU), and an IMS line
//! is the binding from that identity to one extension of one organisation. It is all the PBX keeps: the
//! subscriber itself, its private identities and its credentials are the home subscriber server's, and the
//! PBX only references the IMPU. See migration 0053 for why the identity is unique across the deployment.
//!
//! A public identity arrives in more than one spelling — `sip:+15550100@ims.example.test;user=phone`,
//! `<sip:+15550100@IMS.example.test>`, `tel:+1-555-0100` — so every comparison goes through
//! [`ServedIdentity::parse`], which reduces it to the SIP URI stored here or to the telephone number beside
//! it, and nothing compares the raw text.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ExtensionId;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::hostnames::Hostname;
use crate::operators::SessionOperator;
use crate::{TenantId, is_uuid};

/// One extension's IMS line, as an operator binds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImsLine {
    pub extension: ExtensionId,
    /// The public identity, in the canonical SIP URI form [`canonical_impu`] produces.
    pub impu: String,
    /// The subscriber's E.164 number, `+` and digits, when it has one.
    pub msisdn: Option<String>,
    /// The desk phone's own private identity (IMPI), when the user has a desk phone that registers
    /// through the organisation's internet P-CSCF. Only the identity: its credential is the home
    /// subscriber server's.
    pub desk_impi: Option<String>,
    /// Whether the desk identity is the one the S-CSCF derives from the public identity, which is
    /// what a desk phone that sends no Authorization in its first REGISTER (Linphone) is served as.
    /// Read off the two identities, never stored, so it cannot disagree with them.
    pub desk_impi_derived: bool,
}

impl ImsLine {
    pub fn new(
        extension: ExtensionId,
        impu: String,
        msisdn: Option<String>,
        desk_impi: Option<String>,
    ) -> Self {
        let desk_impi_derived = desk_impi.is_some() && desk_impi == derived_impi(&impu);
        Self {
            extension,
            impu,
            msisdn,
            desk_impi,
            desk_impi_derived,
        }
    }
}

/// The private identity an S-CSCF derives from `impu` for a REGISTER that carries no Authorization
/// header (TS 24.229 §5.4.1.2.1): the public identity with its scheme, port and parameters taken off,
/// `+15550101@ims.example.com`. `None` for anything that is not a SIP identity.
pub fn derived_impi(impu: &str) -> Option<String> {
    canonical_impu(impu)
        .ok()
        .and_then(|canonical| canonical.strip_prefix("sip:").map(str::to_owned))
}

/// What an operator sends to bind an extension to an IMS public identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewImsLine {
    pub impu: String,
    /// Left out, it is read off the IMPU when that is a telephone-number SIP URI.
    #[serde(default)]
    pub msisdn: Option<String>,
    /// The desk phone's private identity, `user@realm`. Left out, it is the one the S-CSCF derives
    /// from the public identity ([`derived_impi`]), which is what a Linphone desk phone is served as.
    #[serde(default)]
    pub desk_impi: Option<String>,
}

/// A private identity as a desk phone answers a digest challenge with it: a network access identifier,
/// `user@realm` (TS 23.003 §13.3), with nothing in it a SIP header or a provisioning document would
/// have to escape.
pub fn check_impi(text: &str) -> Result<String> {
    let trimmed = text.trim();
    let valid = trimmed.split_once('@').is_some_and(|(user, realm)| {
        !user.is_empty()
            && !realm.is_empty()
            && !realm.contains('@')
            && trimmed.chars().all(|character| {
                !character.is_whitespace()
                    && !character.is_control()
                    && !"<>\"\\".contains(character)
            })
    });
    if valid {
        Ok(trimmed.to_owned())
    } else {
        Err(Error::Invalid(format!(
            "{trimmed:?} is not a private identity: give one such as 15550101-desk@ims.example.com"
        )))
    }
}

/// The extension a served user is, once it has been looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedLine {
    pub tenant: TenantId,
    pub extension: ExtensionId,
    pub impu: String,
    pub msisdn: Option<String>,
}

/// A public identity as it arrives on ISC, reduced to the two forms a line is stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedIdentity {
    /// The canonical SIP URI, for a `sip:` or `sips:` identity.
    pub impu: Option<String>,
    /// The telephone number it names, for a `tel:` URI or a SIP URI whose user part is one.
    pub msisdn: Option<String>,
}

impl ServedIdentity {
    /// Read an identity URI, bare or in angle brackets with header parameters after it. `None` for
    /// anything that is neither a SIP nor a tel URI, which no line can be.
    pub fn parse(text: &str) -> Option<Self> {
        let uri = addr_spec(text);
        let (scheme, rest) = uri.split_once(':')?;
        if scheme.eq_ignore_ascii_case("tel") {
            let number = rest.split(';').next().unwrap_or_default();
            return e164(number).map(|msisdn| Self {
                impu: None,
                msisdn: Some(msisdn),
            });
        }
        let impu = canonical_impu(uri).ok()?;
        let user = impu
            .split_once(':')
            .and_then(|(_, rest)| rest.split_once('@'))
            .map(|(user, _)| user)?;
        Some(Self {
            msisdn: e164(user),
            impu: Some(impu),
        })
    }
}

/// The URI inside a name-addr, or the addr-spec itself, without header parameters.
fn addr_spec(text: &str) -> &str {
    let text = text.trim();
    match text.find('<') {
        Some(open) => {
            let inner = &text[open + 1..];
            inner.split('>').next().unwrap_or(inner)
        }
        // An addr-spec in a header runs to the first header parameter; in a URI the `;` would be a URI
        // parameter, which the canonical form drops either way.
        None => text,
    }
}

/// `number` as an E.164 number, `+` and 2 to 15 digits, with the visual separators RFC 3966 allows
/// removed. `None` for anything else, a local number included: only a global number is the same
/// subscriber wherever it is written.
pub fn e164(number: &str) -> Option<String> {
    let digits = number.strip_prefix('+')?;
    let digits: String = digits
        .chars()
        .filter(|character| !matches!(character, '-' | '.' | '(' | ')'))
        .collect();
    let valid = (2..=15).contains(&digits.len())
        && digits.chars().all(|character| character.is_ascii_digit())
        && !digits.starts_with('0');
    valid.then(|| format!("+{digits}"))
}

/// A SIP or SIPS URI read down to the three parts two spellings of one address agree on: the scheme and the
/// host lower-cased, the user as given (RFC 3261 §19.1.4 makes it case-sensitive), and nothing else. The port,
/// URI parameters and headers are dropped, and so are the parameters of a telephone-subscriber user part.
/// `None` for anything that is not a SIP URI with a user and a host.
fn sip_uri_parts(text: &str) -> Option<(String, String, String)> {
    let uri = addr_spec(text);
    let (scheme, rest) = uri.split_once(':')?;
    if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
        return None;
    }
    let rest = rest.split('?').next().unwrap_or(rest);
    let (user, hostport) = rest.split_once('@')?;
    // A user part carries its own parameters only for a telephone-subscriber, and the identity is the
    // number before them.
    let user = user.split(';').next().unwrap_or_default();
    let host = hostport.split(';').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(_) => host.split(']').next().map(|literal| format!("{literal}]")),
        None => host.split(':').next().map(str::to_owned),
    }
    .unwrap_or_default();
    if user.is_empty()
        || host.is_empty()
        || user.chars().any(|character| {
            character.is_whitespace() || character.is_control() || "<>\"@".contains(character)
        })
        || Hostname::parse(&host).is_err() && !host.starts_with('[')
    {
        return None;
    }
    Some((
        scheme.to_ascii_lowercase(),
        user.to_owned(),
        host.to_ascii_lowercase(),
    ))
}

/// The canonical form of a SIP URI public identity: `sip:` (a `sips:` identity names the same user), the
/// user part as given, the host lower-cased, and no port or parameters. Two spellings of one IMPU compare
/// equal in this form, and it is what an IMS line is stored under.
pub fn canonical_impu(text: &str) -> Result<String> {
    let (_scheme, user, host) = sip_uri_parts(text).ok_or_else(|| {
        Error::Invalid(format!(
            "{:?} is not an IMS public identity: give a SIP URI such as sip:+15550100@ims.example.com",
            text.trim()
        ))
    })?;
    Ok(format!("sip:{user}@{host}"))
}

/// The canonical form of an organisation's conference factory URI: `scheme:user@host`, with the scheme and
/// host lower-cased and the user as given. **Unlike an IMPU, `sips:` stays `sips:`**: the factory is matched on
/// scheme, user and host, and a Request-URI that differs in scheme is a different address. The port and the
/// URI parameters and headers are dropped, so [`is_conference_factory`] ignores them.
pub fn canonical_conference_factory(text: &str) -> Result<String> {
    let (scheme, user, host) = sip_uri_parts(text).ok_or_else(|| {
        Error::Invalid(format!(
            "{:?} is not a conference factory URI: give a SIP URI such as sip:conf-factory@ims.example.com",
            text.trim()
        ))
    })?;
    Ok(format!("{scheme}:{user}@{host}"))
}

/// Whether `request_uri` is the conference factory `factory`, which is [`canonical_conference_factory`]'s
/// output. **Scheme, user and host decide, and nothing else does:** URI parameters (`user=phone`, `lr`,
/// `transport`), headers and the port are ignored, the scheme and host without case, the user with it. A
/// Request-URI that is not a SIP URI is not the factory.
pub fn is_conference_factory(factory: &str, request_uri: &str) -> bool {
    sip_uri_parts(request_uri)
        .is_some_and(|(scheme, user, host)| format!("{scheme}:{user}@{host}") == factory)
}

/// Every IMS line of an organisation, by extension number.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<ImsLine>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT extension_number, impu, msisdn, desk_impi FROM ims_lines
             WHERE tenant_id = $1::text::uuid
             ORDER BY length(extension_number), extension_number",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            ImsLine::new(
                ExtensionId::from(row.get::<_, String>(0)),
                row.get(1),
                row.get(2),
                row.get(3),
            )
        })
        .collect())
}

/// The IMS line of one extension, if it has one: what ringing that extension on an ISC call reaches.
pub async fn for_extension(
    database: &Database,
    tenant: &TenantId,
    extension: &str,
) -> Result<Option<ImsLine>> {
    if !is_uuid(tenant.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT extension_number, impu, msisdn, desk_impi FROM ims_lines
             WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension],
        )
        .await?;
    Ok(row.map(|row| {
        ImsLine::new(
            ExtensionId::from(row.get::<_, String>(0)),
            row.get(1),
            row.get(2),
            row.get(3),
        )
    }))
}

/// The line a served user is, looked up by its SIP URI or by the number it names. `None` when no
/// organisation has bound that identity, which is a served user this PBX does not serve.
pub async fn served(database: &Database, identity: &ServedIdentity) -> Result<Option<ServedLine>> {
    if identity.impu.is_none() && identity.msisdn.is_none() {
        return Ok(None);
    }
    let connection = database.get().await?;
    // The SIP URI first: it is the exact identity, and the number is the other spelling of it. Both
    // columns are unique across the deployment, so either finds at most one line.
    let row = connection
        .query_opt(
            "SELECT tenant_id::text, extension_number, impu, msisdn FROM ims_lines
             WHERE impu = $1 OR msisdn = $2
             ORDER BY (impu = $1) DESC NULLS LAST
             LIMIT 1",
            &[&identity.impu, &identity.msisdn],
        )
        .await?;
    Ok(row.map(|row| ServedLine {
        tenant: TenantId::new(row.get::<_, String>(0)),
        extension: ExtensionId::from(row.get::<_, String>(1)),
        impu: row.get(2),
        msisdn: row.get(3),
    }))
}

/// Bind an extension to an IMS public identity, replacing the binding it had. Operator-only, because
/// the binding decides whose flow a stranger's call to that identity runs: an organisation that could
/// claim any IMPU could take another organisation's calls.
pub async fn bind(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    extension: &str,
    line: &NewImsLine,
) -> Result<ImsLine> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let impu = canonical_impu(&line.impu)?;
    let msisdn = match line
        .msisdn
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(number) => Some(e164(number).ok_or_else(|| {
            Error::Invalid(format!(
                "{number:?} is not an E.164 number: give + and the full international number"
            ))
        })?),
        None => ServedIdentity::parse(&impu).and_then(|identity| identity.msisdn),
    };
    let desk_impi = match line
        .desk_impi
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        Some(named) => Some(check_impi(named)?),
        None => derived_impi(&impu),
    };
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
    transaction
        .execute(
            "INSERT INTO ims_lines (tenant_id, extension_number, impu, msisdn, desk_impi)
             VALUES ($1::text::uuid, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, extension_number)
               DO UPDATE SET impu = excluded.impu, msisdn = excluded.msisdn,
                             desk_impi = excluded.desk_impi",
            &[&tenant.as_str(), &extension, &impu, &msisdn, &desk_impi],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!(
                "{impu}, its number or its desk identity is already another extension's IMS line"
            )
        }))?;
    audit::record(
        &transaction,
        Some(tenant),
        Actor::Operator(by),
        "ims_line.bound",
        &format!("{extension} {impu}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(ImsLine::new(
        ExtensionId::from(extension.to_owned()),
        impu,
        msisdn,
        desk_impi,
    ))
}

/// Take an extension's IMS line away. The subscriber is untouched; calls for its identity are no longer
/// this organisation's.
pub async fn unbind(
    database: &Database,
    by: &SessionOperator,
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
            "DELETE FROM ims_lines WHERE tenant_id = $1::text::uuid AND extension_number = $2
             RETURNING impu",
            &[&tenant.as_str(), &extension],
        )
        .await?
        .ok_or(Error::NotFound("IMS line"))?;
    let impu: String = removed.get(0);
    audit::record(
        &transaction,
        Some(tenant),
        Actor::Operator(by),
        "ims_line.unbound",
        &format!("{extension} {impu}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_of_one_identity_reduce_to_one_canonical_uri() {
        for spelling in [
            "sip:+15550100@ims.example.test",
            "<sip:+15550100@IMS.Example.Test>;sescase=term;regstate=reg",
            "sips:+15550100@ims.example.test:5061;transport=tls",
            "sip:+15550100;npdi@ims.example.test;user=phone",
        ] {
            assert_eq!(
                canonical_impu(spelling).expect(spelling),
                "sip:+15550100@ims.example.test",
                "{spelling}"
            );
        }
    }

    #[test]
    fn what_is_not_a_sip_identity_is_refused() {
        for text in [
            "",
            "tel:+15550100",
            "sip:ims.example.test",
            "sip:@ims.example.test",
            "+15550100",
            "mailto:someone@example.test",
            "sip:a b@ims.example.test",
        ] {
            assert!(canonical_impu(text).is_err(), "{text:?} was accepted");
        }
        // The positive control: the same shape with a user part is an identity.
        assert!(canonical_impu("sip:alice@ims.example.test").is_ok());
    }

    #[test]
    fn a_tel_uri_and_a_telephone_number_sip_uri_name_the_same_number() {
        assert_eq!(
            ServedIdentity::parse("<tel:+1-555-0100;phone-context=ims.example.test>"),
            Some(ServedIdentity {
                impu: None,
                msisdn: Some("+15550100".to_owned()),
            })
        );
        assert_eq!(
            ServedIdentity::parse("sip:+15550100@ims.example.test;user=phone"),
            Some(ServedIdentity {
                impu: Some("sip:+15550100@ims.example.test".to_owned()),
                msisdn: Some("+15550100".to_owned()),
            })
        );
    }

    #[test]
    fn a_name_identity_has_no_number_and_a_local_number_is_not_one() {
        assert_eq!(
            ServedIdentity::parse("sip:alice@ims.example.test")
                .expect("an identity")
                .msisdn,
            None
        );
        // A number without its country code is somebody different in every country, so it never
        // matches a stored E.164 number.
        assert_eq!(ServedIdentity::parse("tel:5550100"), None);
        assert_eq!(e164("+0123"), None);
        assert_eq!(e164("+1"), None);
        assert_eq!(e164("+15550100"), Some("+15550100".to_owned()));
    }

    #[test]
    fn the_derived_private_identity_is_the_public_identity_without_its_scheme() {
        // TS 24.229 §5.4.1.2.1: a REGISTER with no Authorization is served as the IMPI the S-CSCF
        // derives from the IMPU, which is the IMPU with its scheme, port and parameters taken off.
        for impu in [
            "sip:+15550101@ims.example.test",
            "<sip:+15550101@IMS.example.test:5060;user=phone>",
        ] {
            assert_eq!(
                derived_impi(impu).as_deref(),
                Some("+15550101@ims.example.test"),
                "{impu}"
            );
        }
        assert_eq!(derived_impi("tel:+15550101"), None);
    }

    #[test]
    fn a_line_says_whether_its_desk_identity_is_the_derived_one() {
        let line = |desk: Option<&str>| {
            ImsLine::new(
                ExtensionId::from("201"),
                "sip:+15550101@ims.example.test".to_owned(),
                Some("+15550101".to_owned()),
                desk.map(str::to_owned),
            )
        };
        assert!(line(Some("+15550101@ims.example.test")).desk_impi_derived);
        assert!(!line(Some("15550101-desk@ims.example.test")).desk_impi_derived);
        assert!(!line(None).desk_impi_derived);
    }

    #[test]
    fn a_private_identity_is_a_user_at_a_realm_and_nothing_a_document_would_escape() {
        assert_eq!(
            check_impi(" 15550101-desk@ims.example.test ").expect("an IMPI"),
            "15550101-desk@ims.example.test"
        );
        for text in [
            "",
            "desk",
            "@ims.example.test",
            "desk@",
            "a@b@c",
            "de sk@x.test",
            "<x>@y.test",
        ] {
            assert!(check_impi(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn neither_a_sip_nor_a_tel_uri_is_any_identity() {
        assert_eq!(ServedIdentity::parse("urn:service:sos"), None);
        assert_eq!(ServedIdentity::parse("garbage"), None);
    }

    #[test]
    fn a_conference_factory_is_stored_on_scheme_user_and_host_alone() {
        for spelling in [
            "sip:conf-factory@ims.example.test",
            "<sip:conf-factory@IMS.Example.Test>",
            "SIP:conf-factory@ims.example.test:5060;transport=tcp;user=phone",
            "sip:conf-factory@ims.example.test?subject=merge",
        ] {
            assert_eq!(
                canonical_conference_factory(spelling).expect(spelling),
                "sip:conf-factory@ims.example.test",
                "{spelling}"
            );
        }
        assert_eq!(
            canonical_conference_factory("sips:Conf-Factory@ims.example.test").expect("sips"),
            "sips:Conf-Factory@ims.example.test",
            "the scheme is kept and the user is not folded"
        );
        for text in [
            "",
            "conf-factory@ims.example.test",
            "sip:ims.example.test",
            "tel:+15550100",
            "sip:@ims.example.test",
            "sip:conf factory@ims.example.test",
        ] {
            assert!(
                canonical_conference_factory(text).is_err(),
                "{text:?} was accepted"
            );
        }
    }

    #[test]
    fn a_request_uri_is_the_factory_on_scheme_user_and_host_whatever_its_parameters() {
        let factory =
            canonical_conference_factory("sip:conf-factory@ims.example.test").expect("canonical");
        // Positive control first: the exact URI matches, so the refusals below are the match's own.
        assert!(is_conference_factory(
            &factory,
            "sip:conf-factory@ims.example.test"
        ));
        for same in [
            "sip:conf-factory@IMS.EXAMPLE.TEST",
            "sip:conf-factory@ims.example.test;user=phone",
            "sip:conf-factory@ims.example.test:5060;lr;transport=udp",
            "sip:conf-factory@ims.example.test;gr=urn:uuid:00000000-0000-0000-0000-000000000001",
            "<sip:conf-factory@ims.example.test;user=phone>",
        ] {
            assert!(is_conference_factory(&factory, same), "{same}");
        }
        for different in [
            "sip:conf-factory@other.example.test",
            "sip:conf-factory@sub.ims.example.test",
            "sip:Conf-Factory@ims.example.test",
            "sip:conf-factory2@ims.example.test",
            "sips:conf-factory@ims.example.test",
            "sip:+15550100@ims.example.test;user=phone",
            "tel:+15550100",
            "",
        ] {
            assert!(!is_conference_factory(&factory, different), "{different}");
        }
    }
}
