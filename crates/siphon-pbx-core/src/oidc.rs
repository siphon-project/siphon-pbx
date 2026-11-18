//! OpenID Connect's authorization code flow, as a relying party, without the database: discovery, the
//! authorization request, the token request, and the checks of OpenID Connect Core section 3.1.3.7 on the
//! ID token that comes back. [`crate::identity_providers`] puts it behind an organisation.
//!
//! Everything that leaves this process goes through [`crate::https`], **screened**: a provider's address is
//! typed by an organisation's administrator, so every request here (discovery, the key set, the token
//! endpoint, wherever the metadata points them) is refused for an address the operator's policy does not
//! admit. Redirects are not followed, which that module already guarantees.
//!
//! The flow is the authorization code flow with PKCE (RFC 7636, `S256` only) and a nonce. The ID token is
//! the only thing read back: the userinfo endpoint is not called, so whatever the PBX needs of a person
//! (subject, e-mail, name, groups) has to be a claim of the ID token.
//!
//! Time is an argument, never read here, so a token's `exp`, `iat` and `nbf` are testable at any moment.

use std::time::Duration;

use jiff::Timestamp;
use ring::digest;
use serde_json::Value;

use crate::base64url;
use crate::https::{self, Destinations, HttpError, Limits, Request};
use crate::jose::{JwkSet, Jws};
use crate::password::fill_random;
use crate::totp::percent_encoded;

/// How long one request to a provider may take, resolution to last byte.
const DEADLINE: Duration = Duration::from_secs(10);
/// The largest answer read from a provider.
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
/// How far a provider's clock may differ from ours before a token is refused for its time.
pub const CLOCK_SKEW_SECONDS: i64 = 60;
/// How old an ID token's `iat` may be. The token has just been handed over by the token endpoint for a code
/// that lives minutes at most, so one issued much earlier is not the answer to this sign-in.
pub const MAX_TOKEN_AGE_SECONDS: i64 = 15 * 60;
/// The most groups read from a token, and the longest a group name may be.
const MAX_GROUPS: usize = 500;
const MAX_GROUP_CHARS: usize = 255;
/// The longest subject OpenID Connect allows (Core section 2).
const MAX_SUBJECT_CHARS: usize = 255;
/// The random bytes of a state, a nonce and a code verifier.
const RANDOM_BYTES: usize = 32;
/// The path of the metadata document under an issuer (OpenID Connect Discovery section 4).
const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";

/// Why talking to a provider failed. None of these carries a secret.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// The request could not be made or was refused on the way: the destination, TLS, a deadline.
    #[error("{0}")]
    Http(#[from] HttpError),
    /// The metadata is not what this client can use.
    #[error("the identity provider's metadata is not usable: {0}")]
    Discovery(String),
    /// The token endpoint refused the code or answered something unusable.
    #[error("the identity provider's token endpoint failed: {0}")]
    Exchange(String),
    /// The random number generator failed.
    #[error("the system random number generator failed")]
    Random,
}

/// Why an ID token was not accepted. The reason says which check failed and names no secret; it is for the
/// log, never for the person signing in.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdTokenRefusal {
    /// Not a JWS this client reads, or its payload is not a JSON object.
    #[error("the ID token is malformed: {0}")]
    Malformed(String),
    /// No key in the provider's set could have signed it. The caller may fetch the set again once.
    #[error("no key in the provider's key set could have signed the ID token")]
    UnknownKey,
    /// The signature did not verify.
    #[error("the ID token's signature does not verify")]
    Signature,
    /// `iss` is not the provider's issuer.
    #[error("the ID token's issuer is not the provider's")]
    Issuer,
    /// `aud` does not name this client.
    #[error("the ID token is not for this client")]
    Audience,
    /// `azp` names another client, or is missing where `aud` has several.
    #[error("the ID token's authorized party is not this client")]
    AuthorizedParty,
    /// `exp` has passed.
    #[error("the ID token has expired")]
    Expired,
    /// `iat` or `nbf` is in the future.
    #[error("the ID token is not valid yet")]
    NotYet,
    /// `iat` is too long ago for the answer to this sign-in.
    #[error("the ID token was issued too long ago")]
    TooOld,
    /// `nonce` is not this sign-in's.
    #[error("the ID token's nonce is not this sign-in's")]
    Nonce,
    /// A claim a check needs is missing or the wrong type.
    #[error("the ID token has no usable {0} claim")]
    MissingClaim(&'static str),
}

/// A provider's metadata, as far as this client uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    /// How the client authenticates at the token endpoint, chosen from what the provider supports.
    pub client_authentication: ClientAuthentication,
}

/// How a client proves itself at the token endpoint (RFC 6749 section 2.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientAuthentication {
    /// HTTP Basic, the form every provider must support.
    SecretBasic,
    /// The credentials in the request body, for a provider that offers only that.
    SecretPost,
}

/// A required string member of metadata.
fn text_member(document: &Value, name: &str) -> Result<String, ProviderError> {
    document
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ProviderError::Discovery(format!("{name} is missing")))
}

/// The strings of an optional array member, `None` when it is absent.
fn list_member(document: &Value, name: &str) -> Option<Vec<String>> {
    document.get(name).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

/// An https URL with a host and no user name, password or fragment: the only kind a provider's address or
/// endpoint may be. The text is returned unchanged.
pub fn check_https_url(url: &str, what: &str) -> Result<String, String> {
    let uri: hyper::Uri = url.parse().map_err(|_| format!("{what} is not a URL"))?;
    if uri.scheme_str() != Some("https") {
        return Err(format!("{what} must be an https:// address"));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| format!("{what} names no host"))?;
    if authority.host().is_empty() {
        return Err(format!("{what} names no host"));
    }
    if authority.as_str().contains('@') {
        return Err(format!("{what} may not carry a user name or password"));
    }
    if url.contains('#') {
        return Err(format!("{what} may not have a fragment"));
    }
    Ok(url.to_owned())
}

/// The URL an issuer's metadata is at.
pub fn discovery_url(issuer: &str) -> String {
    format!("{}{DISCOVERY_PATH}", issuer.trim_end_matches('/'))
}

/// An issuer as an organisation may configure it: https, no query and no fragment (Discovery section 2).
pub fn check_issuer(issuer: &str) -> Result<String, String> {
    let issuer = issuer.trim();
    if issuer.len() > 2000 {
        return Err("the issuer may be at most 2000 characters".to_owned());
    }
    check_https_url(issuer, "the issuer")?;
    if issuer.contains('?') {
        return Err("the issuer may not have a query".to_owned());
    }
    Ok(issuer.to_owned())
}

/// Read provider metadata, checking it is `issuer`'s (Discovery section 4.3: the `issuer` in it must be
/// exactly the one it was fetched for) and has what this client uses.
pub fn read_discovery(issuer: &str, body: &[u8]) -> Result<Discovery, ProviderError> {
    let document: Value = serde_json::from_slice(body)
        .map_err(|_| ProviderError::Discovery("the metadata is not JSON".to_owned()))?;
    let declared = text_member(&document, "issuer")?;
    if declared != issuer {
        return Err(ProviderError::Discovery(format!(
            "the metadata names the issuer {declared:?}, not {issuer:?}"
        )));
    }
    let endpoint = |name: &str| -> Result<String, ProviderError> {
        check_https_url(&text_member(&document, name)?, name).map_err(ProviderError::Discovery)
    };
    if let Some(types) = list_member(&document, "response_types_supported")
        && !types.iter().any(|supported| supported == "code")
    {
        return Err(ProviderError::Discovery(
            "the provider does not support the authorization code flow".to_owned(),
        ));
    }
    if let Some(methods) = list_member(&document, "code_challenge_methods_supported")
        && !methods.iter().any(|supported| supported == "S256")
    {
        return Err(ProviderError::Discovery(
            "the provider does not support PKCE with S256".to_owned(),
        ));
    }
    if let Some(algorithms) = list_member(&document, "id_token_signing_alg_values_supported")
        && !algorithms
            .iter()
            .any(|supported| supported == "RS256" || supported == "ES256")
    {
        return Err(ProviderError::Discovery(
            "the provider signs ID tokens with neither RS256 nor ES256".to_owned(),
        ));
    }
    // RFC 8414 section 2: absent means client_secret_basic.
    let methods = list_member(&document, "token_endpoint_auth_methods_supported")
        .unwrap_or_else(|| vec!["client_secret_basic".to_owned()]);
    let client_authentication = if methods.iter().any(|name| name == "client_secret_basic") {
        ClientAuthentication::SecretBasic
    } else if methods.iter().any(|name| name == "client_secret_post") {
        ClientAuthentication::SecretPost
    } else if methods.iter().any(|name| name == "none") {
        // A public client sends no secret and either form carries only its id; basic is never used then.
        ClientAuthentication::SecretPost
    } else {
        return Err(ProviderError::Discovery(
            "the token endpoint takes neither client_secret_basic nor client_secret_post"
                .to_owned(),
        ));
    };
    Ok(Discovery {
        issuer: declared,
        authorization_endpoint: endpoint("authorization_endpoint")?,
        token_endpoint: endpoint("token_endpoint")?,
        jwks_uri: endpoint("jwks_uri")?,
        client_authentication,
    })
}

fn limits() -> Limits {
    Limits {
        deadline: DEADLINE,
        max_response_bytes: MAX_RESPONSE_BYTES,
    }
}

/// Fetch and read `issuer`'s metadata, screened by `destinations`.
pub async fn fetch_discovery(
    issuer: &str,
    destinations: &Destinations,
) -> Result<Discovery, ProviderError> {
    let request = Request::get(&discovery_url(issuer))?
        .header("accept", "application/json")?
        .screened(destinations);
    let response = https::send(request, limits()).await?;
    if !response.is_success() {
        return Err(ProviderError::Discovery(format!(
            "the metadata document answered {}",
            response.status
        )));
    }
    read_discovery(issuer, &response.body)
}

/// Fetch the provider's key set from `jwks_uri`, screened by `destinations`.
pub async fn fetch_key_set(
    jwks_uri: &str,
    destinations: &Destinations,
) -> Result<JwkSet, ProviderError> {
    let request = Request::get(jwks_uri)?
        .header("accept", "application/json")?
        .screened(destinations);
    let response = https::send(request, limits()).await?;
    if !response.is_success() {
        return Err(ProviderError::Discovery(format!(
            "the key set answered {}",
            response.status
        )));
    }
    JwkSet::parse(&response.body).map_err(|error| ProviderError::Discovery(error.to_string()))
}

/// `length` random bytes as base64url: a state, a nonce or a code verifier. 32 bytes make 43 characters,
/// the shortest verifier RFC 7636 allows.
pub fn random_value() -> Result<String, ProviderError> {
    let mut bytes = [0u8; RANDOM_BYTES];
    fill_random(&mut bytes).map_err(|_| ProviderError::Random)?;
    Ok(base64url::encode(&bytes))
}

/// SHA-256 of `text`, which is how a state and a nonce are kept.
pub fn sha256(text: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, text.as_bytes())
        .as_ref()
        .to_vec()
}

/// Whether two digests are equal, looking at every byte whatever the first difference is.
fn same_digest(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

/// The PKCE challenge for `verifier` (RFC 7636 section 4.2, method `S256`).
pub fn code_challenge(verifier: &str) -> String {
    base64url::encode(&sha256(verifier))
}

/// What the authorization request carries.
#[derive(Debug, Clone, Copy)]
pub struct AuthorizationRequest<'a> {
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub scope: &'a str,
    pub state: &'a str,
    pub nonce: &'a str,
    pub code_challenge: &'a str,
}

/// The URL to send the browser to.
pub fn authorization_url(discovery: &Discovery, request: &AuthorizationRequest<'_>) -> String {
    let separator = if discovery.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let parameters = [
        ("response_type", "code"),
        ("client_id", request.client_id),
        ("redirect_uri", request.redirect_uri),
        ("scope", request.scope),
        ("state", request.state),
        ("nonce", request.nonce),
        ("code_challenge", request.code_challenge),
        ("code_challenge_method", "S256"),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={}", percent_encoded(value)))
    .collect::<Vec<_>>()
    .join("&");
    format!(
        "{}{separator}{parameters}",
        discovery.authorization_endpoint
    )
}

/// Standard padded base64, for an HTTP Basic credential: the URL-safe form with its two characters swapped
/// back and the padding put on.
fn base64_standard(bytes: &[u8]) -> String {
    let mut text: String = base64url::encode(bytes)
        .chars()
        .map(|character| match character {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    while !text.len().is_multiple_of(4) {
        text.push('=');
    }
    text
}

/// The client the PBX is registered as. No `Debug`, so the secret cannot end up in a log.
pub struct ClientCredentials<'a> {
    pub client_id: &'a str,
    /// `None` for a public client, which proves itself by PKCE alone.
    pub client_secret: Option<&'a str>,
}

/// Exchange an authorization code for the ID token (OpenID Connect Core section 3.1.3.1), screened by
/// `destinations`. The access token and refresh token the provider may also return are not read.
pub async fn exchange_code(
    discovery: &Discovery,
    client: &ClientCredentials<'_>,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
    destinations: &Destinations,
) -> Result<String, ProviderError> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", code_verifier),
    ];
    let mut basic = None;
    match (client.client_secret, discovery.client_authentication) {
        (Some(secret), ClientAuthentication::SecretBasic) => {
            // RFC 6749 section 2.3.1: the id and the secret are form-urlencoded before they are joined.
            basic = Some(format!(
                "Basic {}",
                base64_standard(
                    format!(
                        "{}:{}",
                        percent_encoded(client.client_id),
                        percent_encoded(secret)
                    )
                    .as_bytes()
                )
            ));
        }
        (Some(secret), ClientAuthentication::SecretPost) => {
            form.push(("client_id", client.client_id));
            form.push(("client_secret", secret));
        }
        (None, _) => form.push(("client_id", client.client_id)),
    }
    let body = form
        .iter()
        .map(|(name, value)| format!("{name}={}", percent_encoded(value)))
        .collect::<Vec<_>>()
        .join("&");
    let mut request = Request::post(
        &discovery.token_endpoint,
        "application/x-www-form-urlencoded",
        body.into_bytes(),
    )?
    .header("accept", "application/json")?
    .screened(destinations);
    if let Some(basic) = basic {
        request = request.secret_header("authorization", &basic)?;
    }
    let response = https::send(request, limits()).await?;
    let document: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if !response.is_success() {
        // The error code is a short token from RFC 6749 section 5.2; anything else is not echoed.
        let code = document
            .get("error")
            .and_then(Value::as_str)
            .filter(|code| {
                code.len() <= 40
                    && code
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            })
            .map(|code| format!(": {code}"))
            .unwrap_or_default();
        return Err(ProviderError::Exchange(format!(
            "it answered {}{code}",
            response.status
        )));
    }
    document
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ProviderError::Exchange("the answer has no id_token".to_owned()))
}

/// What the token has to match.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The provider's issuer, as its metadata names it.
    pub issuer: &'a str,
    pub client_id: &'a str,
    /// SHA-256 of the nonce this sign-in sent.
    pub nonce_hash: &'a [u8],
}

/// The claims of a verified ID token that the PBX uses.
#[derive(Debug, Clone, PartialEq)]
pub struct IdClaims {
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    claims: Value,
}

impl IdClaims {
    /// The names in the claim `claim`, which is an array of strings or one string. Anything else, an empty
    /// name and a name over 255 characters are not groups.
    pub fn groups(&self, claim: &str) -> Vec<String> {
        let names: Vec<&str> = match self.claims.get(claim) {
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(one)) => vec![one.as_str()],
            _ => Vec::new(),
        };
        let mut groups: Vec<String> = names
            .into_iter()
            .filter(|name| !name.is_empty() && name.chars().count() <= MAX_GROUP_CHARS)
            .take(MAX_GROUPS)
            .map(str::to_owned)
            .collect();
        groups.sort_unstable();
        groups.dedup();
        groups
    }
}

/// A numeric date claim, in seconds.
fn numeric_date(claims: &Value, name: &'static str) -> Result<Option<f64>, IdTokenRefusal> {
    match claims.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or(IdTokenRefusal::MissingClaim(name)),
    }
}

/// Verify `token` against `keys` and `expected` at `now`: OpenID Connect Core section 3.1.3.7, steps 2 to 12
/// as they apply to the code flow with a signed token and no `max_age` or `acr` asked for.
///
/// The signature is checked first and nothing in the payload is read before it verifies. Then `iss` is the
/// provider's exactly; `aud` holds the client id, and where it holds several the `azp` is the client and
/// wherever `azp` is present it is the client; `exp` is ahead of `now`, `iat` is neither ahead of it nor
/// older than [`MAX_TOKEN_AGE_SECONDS`], `nbf` where present is not ahead of it, each within
/// [`CLOCK_SKEW_SECONDS`]; and `nonce` is this sign-in's.
pub fn verify_id_token(
    token: &str,
    keys: &JwkSet,
    expected: &Expected<'_>,
    now: Timestamp,
) -> Result<IdClaims, IdTokenRefusal> {
    let jws = Jws::parse(token).map_err(|error| IdTokenRefusal::Malformed(error.to_string()))?;
    let known = match jws.key_id() {
        Some(key_id) => keys.has_key_id(key_id),
        None => !keys.is_empty(),
    };
    if !known {
        return Err(IdTokenRefusal::UnknownKey);
    }
    if !jws.verified_by_any(keys) {
        return Err(IdTokenRefusal::Signature);
    }
    let claims: Value = serde_json::from_slice(jws.payload())
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| IdTokenRefusal::Malformed("the payload is not a JSON object".to_owned()))?;

    if claims.get("iss").and_then(Value::as_str) != Some(expected.issuer) {
        return Err(IdTokenRefusal::Issuer);
    }
    let audience: Vec<&str> = match claims.get("aud") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
        _ => return Err(IdTokenRefusal::MissingClaim("aud")),
    };
    if !audience.contains(&expected.client_id) {
        return Err(IdTokenRefusal::Audience);
    }
    match claims.get("azp") {
        None | Some(Value::Null) if audience.len() > 1 => {
            return Err(IdTokenRefusal::AuthorizedParty);
        }
        None | Some(Value::Null) => {}
        Some(Value::String(party)) if party == expected.client_id => {}
        Some(_) => return Err(IdTokenRefusal::AuthorizedParty),
    }

    let now_seconds = now.as_second() as f64;
    let skew = CLOCK_SKEW_SECONDS as f64;
    let expires = numeric_date(&claims, "exp")?.ok_or(IdTokenRefusal::MissingClaim("exp"))?;
    if expires <= now_seconds - skew {
        return Err(IdTokenRefusal::Expired);
    }
    let issued = numeric_date(&claims, "iat")?.ok_or(IdTokenRefusal::MissingClaim("iat"))?;
    if issued > now_seconds + skew {
        return Err(IdTokenRefusal::NotYet);
    }
    if issued < now_seconds - MAX_TOKEN_AGE_SECONDS as f64 - skew {
        return Err(IdTokenRefusal::TooOld);
    }
    if numeric_date(&claims, "nbf")?.is_some_and(|not_before| not_before > now_seconds + skew) {
        return Err(IdTokenRefusal::NotYet);
    }

    let nonce = claims
        .get("nonce")
        .and_then(Value::as_str)
        .ok_or(IdTokenRefusal::MissingClaim("nonce"))?;
    if !same_digest(&sha256(nonce), expected.nonce_hash) {
        return Err(IdTokenRefusal::Nonce);
    }

    let subject = claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|subject| !subject.is_empty() && subject.chars().count() <= MAX_SUBJECT_CHARS)
        .ok_or(IdTokenRefusal::MissingClaim("sub"))?
        .to_owned();
    let text = |name: &str| claims.get(name).and_then(Value::as_str).map(str::to_owned);
    // Some providers send the boolean as the string "true".
    let email_verified = match claims.get("email_verified") {
        Some(Value::Bool(verified)) => *verified,
        Some(Value::String(verified)) => verified == "true",
        _ => false,
    };
    Ok(IdClaims {
        subject,
        email: text("email"),
        email_verified,
        name: text("name"),
        claims,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oidc_double::Signer;
    use serde_json::json;

    const ISSUER: &str = "https://idp.example.com";
    const CLIENT: &str = "client-1";
    const NONCE: &str = "the-nonce";

    fn now() -> Timestamp {
        Timestamp::from_second(1_800_000_000).expect("a time")
    }

    fn claims() -> Value {
        json!({
            "iss": ISSUER, "aud": CLIENT, "sub": "subject-1", "nonce": NONCE,
            "exp": now().as_second() + 300, "iat": now().as_second() - 5,
            "email": "ada@example.com", "email_verified": true, "name": "Ada",
            "groups": ["staff", "staff", "", "admins"],
        })
    }

    fn check(signer: &Signer, claims: &Value, at: Timestamp) -> Result<IdClaims, IdTokenRefusal> {
        let keys = signer.key_set();
        let nonce_hash = sha256(NONCE);
        verify_id_token(
            &signer.sign(claims),
            &keys,
            &Expected {
                issuer: ISSUER,
                client_id: CLIENT,
                nonce_hash: &nonce_hash,
            },
            at,
        )
    }

    fn with(mut base: Value, name: &str, value: Value) -> Value {
        base[name] = value;
        base
    }

    fn without(mut base: Value, name: &str) -> Value {
        base.as_object_mut().expect("an object").remove(name);
        base
    }

    #[test]
    fn a_good_token_is_accepted_under_either_algorithm_and_its_claims_are_read() {
        for signer in [Signer::rsa(), Signer::elliptic_curve()] {
            let accepted = check(&signer, &claims(), now()).expect("a good token");
            assert_eq!(accepted.subject, "subject-1");
            assert_eq!(accepted.email.as_deref(), Some("ada@example.com"));
            assert!(accepted.email_verified);
            assert_eq!(accepted.name.as_deref(), Some("Ada"));
            assert_eq!(accepted.groups("groups"), vec!["admins", "staff"]);
            assert!(accepted.groups("roles").is_empty());
        }
    }

    #[test]
    fn a_token_that_fails_one_check_is_refused_and_the_good_one_beside_it_is_not() {
        let signer = Signer::elliptic_curve();
        assert!(check(&signer, &claims(), now()).is_ok());
        let cases = [
            (
                with(claims(), "iss", json!("https://other.example.com")),
                IdTokenRefusal::Issuer,
            ),
            (
                with(claims(), "aud", json!("another-client")),
                IdTokenRefusal::Audience,
            ),
            (with(claims(), "aud", json!([])), IdTokenRefusal::Audience),
            (
                without(claims(), "aud"),
                IdTokenRefusal::MissingClaim("aud"),
            ),
            (
                with(claims(), "nonce", json!("another-nonce")),
                IdTokenRefusal::Nonce,
            ),
            (
                without(claims(), "nonce"),
                IdTokenRefusal::MissingClaim("nonce"),
            ),
            (
                with(claims(), "exp", json!(now().as_second() - 3600)),
                IdTokenRefusal::Expired,
            ),
            (
                without(claims(), "exp"),
                IdTokenRefusal::MissingClaim("exp"),
            ),
            (
                with(claims(), "iat", json!(now().as_second() + 3600)),
                IdTokenRefusal::NotYet,
            ),
            (
                with(claims(), "iat", json!(now().as_second() - 7200)),
                IdTokenRefusal::TooOld,
            ),
            (
                without(claims(), "iat"),
                IdTokenRefusal::MissingClaim("iat"),
            ),
            (
                with(claims(), "nbf", json!(now().as_second() + 3600)),
                IdTokenRefusal::NotYet,
            ),
            (
                with(claims(), "azp", json!("another-client")),
                IdTokenRefusal::AuthorizedParty,
            ),
            (
                without(claims(), "sub"),
                IdTokenRefusal::MissingClaim("sub"),
            ),
            (
                with(claims(), "sub", json!("")),
                IdTokenRefusal::MissingClaim("sub"),
            ),
            (
                with(claims(), "exp", json!("soon")),
                IdTokenRefusal::MissingClaim("exp"),
            ),
        ];
        for (claims, refusal) in cases {
            assert_eq!(check(&signer, &claims, now()), Err(refusal), "{claims}");
        }
    }

    #[test]
    fn several_audiences_need_the_client_as_the_authorized_party() {
        let signer = Signer::elliptic_curve();
        let several = with(claims(), "aud", json!([CLIENT, "another-client"]));
        assert_eq!(
            check(&signer, &several, now()),
            Err(IdTokenRefusal::AuthorizedParty)
        );
        // The positive control: the same token with the client as the authorized party.
        assert!(check(&signer, &with(several, "azp", json!(CLIENT)), now()).is_ok());
        // One audience with the client as azp is fine too.
        assert!(check(&signer, &with(claims(), "azp", json!(CLIENT)), now()).is_ok());
    }

    #[test]
    fn time_is_judged_with_a_small_skew_and_at_the_moment_it_is_given() {
        let signer = Signer::rsa();
        let token = with(claims(), "exp", json!(now().as_second() + 10));
        // Valid now; 10 seconds later it is only just expired, which the skew forgives; two minutes later it
        // is not.
        assert!(check(&signer, &token, now()).is_ok());
        let later = |seconds| Timestamp::from_second(now().as_second() + seconds).expect("time");
        assert!(check(&signer, &token, later(10 + CLOCK_SKEW_SECONDS - 1)).is_ok());
        assert_eq!(
            check(&signer, &token, later(10 + CLOCK_SKEW_SECONDS + 1)),
            Err(IdTokenRefusal::Expired)
        );
        // A token issued a few seconds ahead of our clock is within the skew.
        let ahead = with(claims(), "iat", json!(now().as_second() + 30));
        assert!(check(&signer, &ahead, now()).is_ok());
    }

    #[test]
    fn a_signature_that_does_not_verify_and_a_key_that_is_not_in_the_set_are_told_apart() {
        let signer = Signer::elliptic_curve();
        let stranger = Signer::elliptic_curve();
        let keys = signer.key_set();
        let nonce_hash = sha256(NONCE);
        let expected = Expected {
            issuer: ISSUER,
            client_id: CLIENT,
            nonce_hash: &nonce_hash,
        };
        let good = signer.sign(&claims());
        assert!(verify_id_token(&good, &keys, &expected, now()).is_ok());
        // Same key id and algorithm, a flipped bit: the signature fails.
        let tampered = Signer::with_flipped_signature_bit(&good);
        assert_eq!(
            verify_id_token(&tampered, &keys, &expected, now()),
            Err(IdTokenRefusal::Signature)
        );
        // A token signed by a key the set has never held: its kid is unknown, which is what makes the
        // caller fetch the set again once.
        assert_eq!(
            verify_id_token(&stranger.sign(&claims()), &keys, &expected, now()),
            Err(IdTokenRefusal::UnknownKey)
        );
        // The same key id under another key is a signature failure, not an unknown key.
        let impostor = Signer::elliptic_curve_named(signer.key_id());
        assert_eq!(
            verify_id_token(&impostor.sign(&claims()), &keys, &expected, now()),
            Err(IdTokenRefusal::Signature)
        );
    }

    #[test]
    fn a_token_in_a_header_the_client_does_not_accept_is_malformed() {
        let signer = Signer::elliptic_curve();
        let keys = signer.key_set();
        let nonce_hash = sha256(NONCE);
        let expected = Expected {
            issuer: ISSUER,
            client_id: CLIENT,
            nonce_hash: &nonce_hash,
        };
        for token in ["", "a.b.c", &Signer::unsigned(&claims())] {
            assert!(
                matches!(
                    verify_id_token(token, &keys, &expected, now()),
                    Err(IdTokenRefusal::Malformed(_))
                ),
                "{token:?}"
            );
        }
    }

    #[test]
    fn email_verified_reads_a_boolean_or_the_string_true_and_nothing_else() {
        let signer = Signer::elliptic_curve();
        for (value, verified) in [
            (json!(true), true),
            (json!("true"), true),
            (json!(false), false),
            (json!("false"), false),
            (json!("yes"), false),
            (json!(1), false),
        ] {
            let accepted = check(
                &signer,
                &with(claims(), "email_verified", value.clone()),
                now(),
            )
            .expect("a token");
            assert_eq!(accepted.email_verified, verified, "{value}");
        }
        let absent = check(&signer, &without(claims(), "email_verified"), now()).expect("a token");
        assert!(!absent.email_verified);
    }

    #[test]
    fn groups_come_from_an_array_or_one_string() {
        let signer = Signer::elliptic_curve();
        let one = check(&signer, &with(claims(), "groups", json!("solo")), now()).expect("token");
        assert_eq!(one.groups("groups"), vec!["solo"]);
        let odd = check(&signer, &with(claims(), "groups", json!({"a": 1})), now()).expect("token");
        assert!(odd.groups("groups").is_empty());
        let mixed = check(
            &signer,
            &with(claims(), "groups", json!(["a", 5, null, "b"])),
            now(),
        )
        .expect("token");
        assert_eq!(mixed.groups("groups"), vec!["a", "b"]);
    }

    fn metadata(issuer: &str) -> Value {
        json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
        })
    }

    fn read(document: &Value) -> Result<Discovery, ProviderError> {
        read_discovery(ISSUER, document.to_string().as_bytes())
    }

    #[test]
    fn metadata_is_read_when_it_is_the_issuers_and_has_https_endpoints() {
        let discovery = read(&metadata(ISSUER)).expect("usable");
        assert_eq!(discovery.token_endpoint, "https://idp.example.com/token");
        assert_eq!(
            discovery.client_authentication,
            ClientAuthentication::SecretBasic
        );
        for refused in [
            // Another issuer than the one asked about.
            metadata("https://evil.example.com"),
            with(
                metadata(ISSUER),
                "token_endpoint",
                json!("http://idp.example.com/token"),
            ),
            with(
                metadata(ISSUER),
                "jwks_uri",
                json!("https://user:pass@idp.example.com/jwks"),
            ),
            without(metadata(ISSUER), "jwks_uri"),
            with(
                metadata(ISSUER),
                "response_types_supported",
                json!(["token"]),
            ),
            with(
                metadata(ISSUER),
                "code_challenge_methods_supported",
                json!(["plain"]),
            ),
            with(
                metadata(ISSUER),
                "id_token_signing_alg_values_supported",
                json!(["HS256", "RS512"]),
            ),
            with(
                metadata(ISSUER),
                "token_endpoint_auth_methods_supported",
                json!(["private_key_jwt"]),
            ),
        ] {
            assert!(
                matches!(read(&refused), Err(ProviderError::Discovery(_))),
                "{refused}"
            );
        }
        assert!(read_discovery(ISSUER, b"not json").is_err());
        // The positive controls for the lists: each is accepted when it names what this client does.
        let supported = with(
            with(
                with(
                    metadata(ISSUER),
                    "response_types_supported",
                    json!(["code", "id_token"]),
                ),
                "code_challenge_methods_supported",
                json!(["plain", "S256"]),
            ),
            "id_token_signing_alg_values_supported",
            json!(["RS256", "ES256"]),
        );
        assert!(read(&supported).is_ok());
    }

    #[test]
    fn the_client_authentication_follows_what_the_provider_supports() {
        let only_post = with(
            metadata(ISSUER),
            "token_endpoint_auth_methods_supported",
            json!(["client_secret_post"]),
        );
        assert_eq!(
            read(&only_post).expect("usable").client_authentication,
            ClientAuthentication::SecretPost
        );
        let both = with(
            metadata(ISSUER),
            "token_endpoint_auth_methods_supported",
            json!(["client_secret_post", "client_secret_basic"]),
        );
        assert_eq!(
            read(&both).expect("usable").client_authentication,
            ClientAuthentication::SecretBasic
        );
    }

    #[test]
    fn an_issuer_is_https_with_no_query_fragment_or_credentials() {
        assert!(check_issuer("https://idp.example.com").is_ok());
        assert!(check_issuer(" https://idp.example.com/realms/office ").is_ok());
        for refused in [
            "http://idp.example.com",
            "idp.example.com",
            "https://idp.example.com?x=1",
            "https://idp.example.com/#frag",
            "https://user@idp.example.com",
            "https://",
            "",
        ] {
            assert!(check_issuer(refused).is_err(), "{refused:?}");
        }
        assert_eq!(
            discovery_url("https://idp.example.com/"),
            "https://idp.example.com/.well-known/openid-configuration"
        );
        assert_eq!(
            discovery_url("https://idp.example.com/realms/office"),
            "https://idp.example.com/realms/office/.well-known/openid-configuration"
        );
    }

    #[test]
    fn pkce_matches_the_rfc_7636_example() {
        // RFC 7636 appendix B.
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let verifier = random_value().expect("random");
        assert_eq!(verifier.len(), 43);
        assert_ne!(verifier, random_value().expect("random"));
    }

    #[test]
    fn the_authorization_url_carries_every_parameter_encoded() {
        let discovery = read(&metadata(ISSUER)).expect("usable");
        let url = authorization_url(
            &discovery,
            &AuthorizationRequest {
                client_id: "client 1",
                redirect_uri: "https://pbx.example.com/api/v1/session/oidc/callback",
                scope: "openid email profile",
                state: "s",
                nonce: "n",
                code_challenge: "c",
            },
        );
        assert!(
            url.starts_with("https://idp.example.com/authorize?response_type=code&"),
            "{url}"
        );
        for part in [
            "client_id=client%201",
            "redirect_uri=https%3A%2F%2Fpbx.example.com%2Fapi%2Fv1%2Fsession%2Foidc%2Fcallback",
            "scope=openid%20email%20profile",
            "state=s",
            "nonce=n",
            "code_challenge=c",
            "code_challenge_method=S256",
        ] {
            assert!(url.contains(part), "{part} in {url}");
        }
    }

    #[test]
    fn a_basic_credential_is_standard_padded_base64_of_the_encoded_pair() {
        // RFC 7617 section 2's own example, "Aladdin:open sesame".
        assert_eq!(
            base64_standard(b"Aladdin:open sesame"),
            "QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
        );
        assert_eq!(base64_standard(b""), "");
        assert_eq!(base64_standard(b"f"), "Zg==");
        assert_eq!(base64_standard(b"fo"), "Zm8=");
        assert_eq!(base64_standard(b"foo"), "Zm9v");
        assert_eq!(base64_standard(&[0xfb, 0xff]), "+/8=");
    }
}
