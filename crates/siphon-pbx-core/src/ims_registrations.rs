//! The IMS registration state of an IMS line's devices: which of the user's phones (the mobile, the desk
//! phone) are registered to the IMS, over which access, and until when.
//!
//! The phones of an IMS line register to the S-CSCF, never here. The S-CSCF tells this PBX of every
//! registration, re-registration and de-registration of the user with a third-party REGISTER (TS 24.229
//! 5.4.1.7), when the user's service profile has a REGISTER criterion naming the PBX: `To` is the public
//! identity, `Expires` what the S-CSCF granted (zero when the identity's registration is over), and the
//! message/sip body the user's own REGISTER, with its Contact, its Authorization and its
//! P-Access-Network-Info. [`changes`] reads that into what happened to which device, and [`record`] stores
//! it. The trust is the S-CSCF's source address, checked by the caller before any of this, exactly as a
//! call handed over on ISC is.
//!
//! State is live: a device counts as registered while its row says so and its expiry has not passed, so a
//! device whose refresh never came reads as expired on time without anything having to run. [`prune`]
//! removes what has stopped mattering.

use serde::Serialize;
use siphon_pbx_flow::ids::ExtensionId;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, is_uuid, time};

/// The most devices one REGISTER may name. A UE registers one Contact, sometimes two; anything beyond this
/// is not a phone and is refused rather than stored.
const MOST_CONTACTS: usize = 16;
/// The longest device identity or Contact kept.
const LONGEST_DEVICE: usize = 512;
/// The longest private identity kept.
const LONGEST_PRIVATE_IDENTITY: usize = 256;
/// The longest access type kept.
const LONGEST_ACCESS: usize = 64;

/// A third-party REGISTER as it arrived from the S-CSCF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThirdPartyRegister<'a> {
    /// Its `Expires`: what the S-CSCF granted the user, zero when the registration is over (TS 24.229
    /// 5.4.1.7 f).
    pub expires: Option<&'a str>,
    /// Its message/sip body, the user's own REGISTER, when it has one (5.4.1.7 g).
    pub body: Option<&'a str>,
    /// Its own `P-Access-Network-Info`, which the S-CSCF copies from the user's REGISTER; used when the
    /// body has none.
    pub access_network_info: Option<&'a str>,
}

/// What a third-party REGISTER says happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The public identity's registration is over (`Expires: 0`, or a wildcard Contact in the user's
    /// de-REGISTER): every device of the line is deregistered.
    AllDeregistered,
    /// The devices the user's REGISTER names, each registered or deregistered. Empty when the third-party
    /// REGISTER has no body to name one by.
    Devices(Vec<DeviceChange>),
}

/// One device a REGISTER named, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceChange {
    /// Its `+sip.instance` (without the angle brackets) when it gives one, else its Contact URI.
    pub device: String,
    /// Its Contact URI, without parameters.
    pub contact: String,
    /// The private identity it registered with.
    pub private_identity: Option<String>,
    /// The access type of its P-Access-Network-Info.
    pub access: Option<String>,
    /// Seconds until it lapses; zero when it is deregistered.
    pub expires_secs: u32,
}

/// Read a third-party REGISTER into what happened to which device. Refused when it has no usable
/// `Expires` (TS 24.229 5.4.1.7 f makes it mandatory), or when its body is not a REGISTER this PBX can
/// read a device out of.
pub fn changes(register: &ThirdPartyRegister<'_>) -> Result<Change> {
    let granted = register
        .expires
        .map(str::trim)
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| Error::Invalid("a third-party REGISTER carries its Expires".to_owned()))?;
    if granted == 0 {
        return Ok(Change::AllDeregistered);
    }
    let Some(body) = register.body.filter(|body| !body.trim().is_empty()) else {
        return Ok(Change::Devices(Vec::new()));
    };
    let message = Message::parse(body)?;
    let contacts: Vec<&str> = message
        .values(&["contact", "m"])
        .flat_map(|value| split_outside_quotes(value, ','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if contacts.contains(&"*") {
        return Ok(Change::AllDeregistered);
    }
    if contacts.len() > MOST_CONTACTS {
        return Err(Error::Invalid(format!(
            "a REGISTER naming {} contacts is not a phone's",
            contacts.len()
        )));
    }
    let body_expires = message
        .first(&["expires"])
        .and_then(|value| value.trim().parse::<u32>().ok());
    let private_identity = message
        .first(&["authorization"])
        .and_then(username)
        .filter(|identity| identity.len() <= LONGEST_PRIVATE_IDENTITY);
    let access = message
        .first(&["p-access-network-info"])
        .or(register.access_network_info)
        .and_then(access_type);
    let mut devices = Vec::with_capacity(contacts.len());
    for entry in contacts {
        let contact = Contact::parse(entry)?;
        // The device's own ask, then the REGISTER's, never longer than the S-CSCF granted.
        let asked = contact.expires.or(body_expires).unwrap_or(granted);
        devices.push(DeviceChange {
            device: contact.instance.unwrap_or_else(|| contact.uri.clone()),
            contact: contact.uri,
            private_identity: private_identity.clone(),
            access: access.clone(),
            expires_secs: asked.min(granted),
        });
    }
    Ok(Change::Devices(devices))
}

/// The header section of a SIP message, with folded lines joined.
struct Message {
    headers: Vec<(String, String)>,
}

impl Message {
    fn parse(text: &str) -> Result<Self> {
        let refused = || Error::Invalid("the message/sip body is not a REGISTER".to_owned());
        let mut lines = text.lines();
        let start = lines.next().ok_or_else(refused)?;
        if !start.trim_start().starts_with("REGISTER ") {
            return Err(refused());
        }
        let mut headers: Vec<(String, String)> = Vec::new();
        for line in lines {
            if line.trim().is_empty() {
                break;
            }
            if line.starts_with([' ', '\t']) {
                // A folded line continues the header before it (RFC 3261 7.3.1).
                if let Some((_, value)) = headers.last_mut() {
                    value.push(' ');
                    value.push_str(line.trim());
                }
                continue;
            }
            let (name, value) = line.split_once(':').ok_or_else(refused)?;
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
        Ok(Self { headers })
    }

    /// Every value of a header, under any of its names, in order.
    fn values<'a>(&'a self, names: &'a [&'a str]) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(name, _)| names.contains(&name.as_str()))
            .map(|(_, value)| value.as_str())
    }

    fn first<'a>(&'a self, names: &'a [&'a str]) -> Option<&'a str> {
        self.values(names).next()
    }
}

/// One Contact of the REGISTER.
struct Contact {
    uri: String,
    instance: Option<String>,
    expires: Option<u32>,
}

impl Contact {
    fn parse(entry: &str) -> Result<Self> {
        let refused = || Error::Invalid(format!("{entry:?} is not a Contact"));
        let (uri, parameters) = match entry.find('<') {
            Some(open) => {
                let rest = &entry[open + 1..];
                let close = rest.find('>').ok_or_else(refused)?;
                (&rest[..close], &rest[close + 1..])
            }
            // An addr-spec: the URI runs to the first parameter, which is the header's.
            None => entry.split_once(';').unwrap_or((entry, "")),
        };
        // The URI without its own parameters: the device, not how it was reached this time.
        let uri = uri.split(';').next().unwrap_or_default().trim();
        if uri.is_empty()
            || uri.len() > LONGEST_DEVICE
            || !uri.contains(':')
            || uri
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(refused());
        }
        let mut instance = None;
        let mut expires = None;
        for parameter in split_outside_quotes(parameters, ';') {
            let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            let value = unquote(value.trim());
            match name.trim().to_ascii_lowercase().as_str() {
                "+sip.instance" => {
                    let value = value.trim_start_matches('<').trim_end_matches('>');
                    if !value.is_empty()
                        && value.len() <= LONGEST_DEVICE
                        && !value.chars().any(char::is_control)
                    {
                        instance = Some(value.to_owned());
                    }
                }
                "expires" => expires = value.parse().ok(),
                _ => {}
            }
        }
        Ok(Self {
            uri: uri.to_owned(),
            instance,
            expires,
        })
    }
}

/// The username of a Digest Authorization: the private identity it registered with (TS 24.229 5.1.1.2).
fn username(authorization: &str) -> Option<String> {
    let (_, parameters) = authorization.trim().split_once(char::is_whitespace)?;
    split_outside_quotes(parameters, ',').find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("username")
            .then(|| unquote(value.trim()).to_owned())
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
    })
}

/// The access type of a P-Access-Network-Info value (RFC 7315 5.4): what comes before its first
/// parameter. The cell and anything else after it is the user's location, which is not kept.
fn access_type(value: &str) -> Option<String> {
    let access = value.split([';', ',']).next()?.trim();
    let valid = !access.is_empty()
        && access.len() <= LONGEST_ACCESS
        && access
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-._".contains(character));
    valid.then(|| access.to_owned())
}

/// Split at `separator` where it is outside a quoted string and outside angle brackets.
fn split_outside_quotes(text: &str, separator: char) -> impl Iterator<Item = &str> {
    let mut parts = Vec::new();
    let (mut quoted, mut bracketed, mut escaped, mut start) = (false, false, false, 0);
    for (index, character) in text.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => bracketed = true,
            '>' if !quoted => bracketed = false,
            _ if character == separator && !quoted && !bracketed => {
                parts.push(&text[start..index]);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts.into_iter().filter(|part| !part.trim().is_empty())
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(value)
}

/// Which of the line's phones a device is, read off the private identity it registered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    /// The line's desk phone: it registered with the line's desk identity.
    Desk,
    /// Any other device of the user: it registered with another private identity, the mobile's.
    Mobile,
}

/// Whether a device is registered now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceState {
    Registered,
    /// The S-CSCF said it was deregistered.
    Deregistered,
    /// Its registration lapsed without a refresh reaching this PBX.
    Expired,
}

/// One device of an IMS line and its IMS registration state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    /// Its `+sip.instance`, else its Contact URI.
    pub device: String,
    pub contact: String,
    /// Mobile or desk phone, when the REGISTER said which private identity it registered with.
    pub kind: Option<DeviceKind>,
    /// The access type it registered over, when the REGISTER said.
    pub access: Option<String>,
    pub state: DeviceState,
    /// When it lapses unless refreshed; for a deregistered device, when it was deregistered.
    pub expires_at: jiff::Timestamp,
    /// When the S-CSCF last told of it.
    pub updated_at: jiff::Timestamp,
}

/// An IMS line's devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineRegistrations {
    pub extension: ExtensionId,
    /// The line's public identity, which the third-party REGISTERs name.
    pub impu: String,
    /// Registered whenever any of its devices is.
    pub registered: bool,
    pub devices: Vec<Device>,
}

/// Store what a third-party REGISTER for an organisation's IMS line said. Each device's expiry is set on
/// the database clock, the clock reads compare against.
pub async fn record(
    database: &Database,
    tenant: &TenantId,
    extension: &str,
    change: &Change,
) -> Result<()> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    match change {
        Change::AllDeregistered => {
            transaction
                .execute(
                    "UPDATE ims_registrations
                     SET state = 'deregistered', expires_at = least(expires_at, now()), updated_at = now()
                     WHERE tenant_id = $1::text::uuid AND extension_number = $2
                           AND state = 'registered'",
                    &[&tenant.as_str(), &extension],
                )
                .await?;
        }
        Change::Devices(devices) => {
            for device in devices {
                let registered = device.expires_secs > 0;
                transaction
                    .execute(
                        "INSERT INTO ims_registrations
                            (tenant_id, extension_number, device, contact, private_identity, access,
                             state, expires_at, updated_at)
                         VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7,
                                 now() + ($8::bigint * interval '1 second'), now())
                         ON CONFLICT (tenant_id, extension_number, device) DO UPDATE SET
                            contact = excluded.contact,
                            private_identity = coalesce(excluded.private_identity,
                                                        ims_registrations.private_identity),
                            access = coalesce(excluded.access, ims_registrations.access),
                            state = excluded.state, expires_at = excluded.expires_at,
                            updated_at = now()",
                        &[
                            &tenant.as_str(),
                            &extension,
                            &device.device,
                            &device.contact,
                            &device.private_identity,
                            &device.access,
                            &if registered {
                                "registered"
                            } else {
                                "deregistered"
                            },
                            &i64::from(device.expires_secs),
                        ],
                    )
                    .await?;
            }
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// The devices of every IMS line of an organisation, by extension. A line none of whose devices the
/// S-CSCF ever told of is listed with none, so it reads as not registered rather than missing.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<LineRegistrations>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT lines.extension_number, lines.impu, registrations.device, registrations.contact,
                    CASE WHEN registrations.private_identity IS NULL THEN NULL
                         WHEN lower(registrations.private_identity) = lower(lines.desk_impi) THEN 'desk'
                         ELSE 'mobile' END,
                    registrations.access,
                    CASE WHEN registrations.state = 'deregistered' THEN 'deregistered'
                         WHEN registrations.expires_at <= now() THEN 'expired'
                         ELSE 'registered' END,
                    registrations.expires_at, registrations.updated_at
             FROM ims_lines lines
             LEFT JOIN ims_registrations registrations
                    ON registrations.tenant_id = lines.tenant_id
                   AND registrations.extension_number = lines.extension_number
             WHERE lines.tenant_id = $1::text::uuid
             ORDER BY length(lines.extension_number), lines.extension_number,
                      registrations.updated_at DESC, registrations.device",
            &[&tenant.as_str()],
        )
        .await?;
    let mut lines: Vec<LineRegistrations> = Vec::new();
    for row in &rows {
        let extension = ExtensionId::from(row.get::<_, String>(0));
        if lines.last().is_none_or(|line| line.extension != extension) {
            lines.push(LineRegistrations {
                extension,
                impu: row.get(1),
                registered: false,
                devices: Vec::new(),
            });
        }
        let Some(device) = row.get::<_, Option<String>>(2) else {
            continue;
        };
        let state = match row.get::<_, String>(6).as_str() {
            "registered" => DeviceState::Registered,
            "deregistered" => DeviceState::Deregistered,
            _ => DeviceState::Expired,
        };
        let kind = row
            .get::<_, Option<String>>(4)
            .map(|kind| match kind.as_str() {
                "desk" => DeviceKind::Desk,
                _ => DeviceKind::Mobile,
            });
        if let Some(line) = lines.last_mut() {
            line.registered |= state == DeviceState::Registered;
            line.devices.push(Device {
                device,
                contact: row.get(3),
                kind,
                access: row.get(5),
                state,
                expires_at: time::timestamp(row.get::<_, std::time::SystemTime>(7))?,
                updated_at: time::timestamp(row.get::<_, std::time::SystemTime>(8))?,
            });
        }
    }
    Ok(lines)
}

/// Delete the devices that stopped mattering a day ago: deregistered or lapsed, and not told of since.
pub async fn prune(database: &Database) -> Result<u64> {
    let connection = database.get().await?;
    Ok(connection
        .execute(
            "DELETE FROM ims_registrations
             WHERE greatest(expires_at, updated_at) <= now() - interval '1 day'",
            &[],
        )
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The REGISTER of an IMS-AKA handset as an S-CSCF encloses it (TS 24.229 5.4.1.7 g).
    const MOBILE: &str = "REGISTER sip:ims.example.test SIP/2.0\r\n\
        From: <sip:+15550101@ims.example.test>;tag=4fa3\r\n\
        To: <sip:+15550101@ims.example.test>\r\n\
        CSeq: 2 REGISTER\r\n\
        Call-ID: apb03a0s09dkjdfglkj49111\r\n\
        Via: SIP/2.0/UDP [2001:db8::9:1]:7531;branch=z9hG4bKnashds7\r\n\
        Contact: <sip:001010000000001@192.0.2.10:6886;transport=tcp>;expires=600000;\
        +sip.instance=\"<urn:gsma:imei:35-209900-176148-1>\";+g.3gpp.icsi-ref=\"urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel\"\r\n\
        Authorization: Digest username=\"001010000000001@ims.example.test\", realm=\"ims.example.test\", \
        nonce=\"A34Cm+Fva37UYWpGNB34JP\", algorithm=AKAv1-MD5, uri=\"sip:ims.example.test\", \
        response=\"6629fae49393a05397450978507c4ef1\", integrity-protected=\"yes\"\r\n\
        P-Access-Network-Info: 3GPP-E-UTRAN-FDD; utran-cell-id-3gpp=0010100010019B01\r\n\
        Expires: 600000\r\n\
        Content-Length: 0\r\n\r\n";

    fn register<'a>(expires: &'a str, body: Option<&'a str>) -> ThirdPartyRegister<'a> {
        ThirdPartyRegister {
            expires: Some(expires),
            body,
            access_network_info: None,
        }
    }

    #[test]
    fn a_handsets_register_names_its_instance_its_identity_and_its_access_for_what_was_granted() {
        assert_eq!(
            changes(&register("3600", Some(MOBILE))).expect("read"),
            Change::Devices(vec![DeviceChange {
                device: "urn:gsma:imei:35-209900-176148-1".to_owned(),
                contact: "sip:001010000000001@192.0.2.10:6886".to_owned(),
                private_identity: Some("001010000000001@ims.example.test".to_owned()),
                access: Some("3GPP-E-UTRAN-FDD".to_owned()),
                // The handset asked for 600000; the S-CSCF granted 3600, which is what it has.
                expires_secs: 3600,
            }])
        );
    }

    #[test]
    fn a_device_without_an_instance_is_its_contact_and_a_shorter_ask_is_kept() {
        let body = "REGISTER sip:ims.example.test SIP/2.0\r\n\
            m: sip:+15550101@198.51.100.7:5061;transport=tls;expires=300\r\n\
            Authorization: Digest username=\"+15550101@ims.example.test\",realm=\"ims.example.test\"\r\n\r\n";
        assert_eq!(
            changes(&ThirdPartyRegister {
                expires: Some("600"),
                body: Some(body),
                access_network_info: Some("IEEE-802.11;i-wlan-node-id=ffeeddccbbaa"),
            })
            .expect("read"),
            Change::Devices(vec![DeviceChange {
                device: "sip:+15550101@198.51.100.7:5061".to_owned(),
                contact: "sip:+15550101@198.51.100.7:5061".to_owned(),
                private_identity: Some("+15550101@ims.example.test".to_owned()),
                // The body had none; the third-party REGISTER's own is the user's, copied.
                access: Some("IEEE-802.11".to_owned()),
                expires_secs: 300,
            }])
        );
    }

    #[test]
    fn expires_zero_ends_every_device_of_the_line_with_or_without_a_body() {
        assert_eq!(
            changes(&register("0", Some(MOBILE))).expect("read"),
            Change::AllDeregistered
        );
        // A de-registration the network started has no body (5.4.1.7 g).
        assert_eq!(
            changes(&register("0", None)).expect("read"),
            Change::AllDeregistered
        );
    }

    #[test]
    fn a_contact_deregistered_in_the_body_is_that_device_alone() {
        let body = MOBILE.replace(";expires=600000;", ";expires=0;");
        let Change::Devices(devices) = changes(&register("3600", Some(&body))).expect("read")
        else {
            panic!("one device");
        };
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].expires_secs, 0);
        // And a wildcard is every device.
        let wildcard = "REGISTER sip:ims.example.test SIP/2.0\r\nContact: *\r\nExpires: 0\r\n\r\n";
        assert_eq!(
            changes(&register("3600", Some(wildcard))).expect("read"),
            Change::AllDeregistered
        );
    }

    #[test]
    fn two_contacts_in_one_header_or_in_two_are_two_devices_and_a_comma_in_quotes_is_not_a_split() {
        let body = "REGISTER sip:ims.example.test SIP/2.0\r\n\
            Contact: <sip:a@192.0.2.1>;+sip.instance=\"<urn:uuid:a,b>\", <sip:b@192.0.2.2>\r\n\
            Contact: <sip:c@192.0.2.3>\r\n\r\n";
        let Change::Devices(devices) = changes(&register("60", Some(body))).expect("read") else {
            panic!("devices");
        };
        let named: Vec<&str> = devices
            .iter()
            .map(|device| device.device.as_str())
            .collect();
        assert_eq!(
            named,
            ["urn:uuid:a,b", "sip:b@192.0.2.2", "sip:c@192.0.2.3"]
        );
    }

    #[test]
    fn a_folded_header_is_read_whole() {
        let body = "REGISTER sip:ims.example.test SIP/2.0\r\n\
            Contact: <sip:a@192.0.2.1>\r\n\
            \t;+sip.instance=\"<urn:uuid:folded>\"\r\n\r\n";
        let Change::Devices(devices) = changes(&register("60", Some(body))).expect("read") else {
            panic!("devices");
        };
        assert_eq!(devices[0].device, "urn:uuid:folded");
    }

    #[test]
    fn without_a_body_no_device_can_be_named() {
        assert_eq!(
            changes(&register("3600", None)).expect("read"),
            Change::Devices(Vec::new())
        );
        // The positive control: the same with the body names the device.
        assert!(matches!(
            changes(&register("3600", Some(MOBILE))).expect("read"),
            Change::Devices(devices) if devices.len() == 1
        ));
    }

    #[test]
    fn what_is_not_a_third_party_register_is_refused() {
        // No Expires, or one that is not a number.
        for expires in [None, Some(""), Some("soon"), Some("-1")] {
            let register = ThirdPartyRegister {
                expires,
                body: Some(MOBILE),
                access_network_info: None,
            };
            assert!(changes(&register).is_err(), "{expires:?}");
        }
        // A body that is not a REGISTER, a Contact that is not a URI, and more contacts than a phone has.
        let many = format!(
            "REGISTER sip:ims.example.test SIP/2.0\r\nContact: {}\r\n\r\n",
            (0..17)
                .map(|index| format!("<sip:{index}@192.0.2.1>"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for body in [
            "INVITE sip:x@ims.example.test SIP/2.0\r\n\r\n",
            "REGISTER sip:ims.example.test SIP/2.0\r\nContact: <nothing>\r\n\r\n",
            "REGISTER sip:ims.example.test SIP/2.0\r\nContact: <sip:a@192.0.2.1\r\n\r\n",
            many.as_str(),
        ] {
            assert!(changes(&register("60", Some(body))).is_err(), "{body:?}");
        }
    }

    #[test]
    fn the_access_type_is_kept_and_the_location_after_it_never() {
        assert_eq!(
            access_type("3GPP-E-UTRAN-FDD; utran-cell-id-3gpp=0010100010019B01").as_deref(),
            Some("3GPP-E-UTRAN-FDD")
        );
        assert_eq!(access_type("IEEE-802.11").as_deref(), Some("IEEE-802.11"));
        assert_eq!(access_type("").as_deref(), None);
        assert_eq!(access_type("<script>").as_deref(), None);
    }
}
