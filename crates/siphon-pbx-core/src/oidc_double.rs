//! A stand-in identity provider for tests: the metadata document, the key set and the token endpoint, over
//! HTTPS on loopback ([`crate::file_server::FileServer`]), and the keys that sign its ID tokens.
//!
//! The keys are real: an RSA key from the test fixtures and a P-256 key generated per test, so both
//! `RS256` and `ES256` run through the code under test, and nothing here shares code with it beyond
//! `ring`, which is the one thing a signature check cannot do without. The token endpoint checks what a
//! real one does (the code is known and used once, the redirect URI is the one the authorization used, the
//! PKCE verifier hashes to the challenge, the client authenticates) and refuses with `invalid_grant` or
//! `invalid_client` when it does not, so a client that sends the wrong thing fails here the way it would
//! there.
//!
//! Compiled only for tests and the `postgres-tests` feature, like [`crate::file_server`].

// Test support, compiled only into test builds: a failure to set up the double is the test failing.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair,
    RsaPublicKeyComponents,
};
use serde_json::{Value, json};
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;

use crate::base64url;
use crate::file_server::{FileServer, Reply, Responder, Route, SeenRequest};
use crate::https::Destinations;
use crate::jose::JwkSet;
use crate::oidc::code_challenge;

static NEXT_KEY: AtomicU32 = AtomicU32::new(1);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/database-tls")
        .join(name)
}

enum Key {
    Rsa(RsaKeyPair),
    EllipticCurve(EcdsaKeyPair),
}

/// A key that signs ID tokens, with the `kid` its public half is published under.
pub struct Signer {
    key_id: String,
    key: Key,
}

impl Signer {
    fn named(key: Key, key_id: Option<&str>) -> Self {
        let key_id = key_id.map_or_else(
            || format!("key-{}", NEXT_KEY.fetch_add(1, Ordering::Relaxed)),
            str::to_owned,
        );
        Self { key_id, key }
    }

    fn rsa_from(fixture_name: &str) -> Self {
        let key = PrivateKeyDer::from_pem_file(fixture(fixture_name)).expect("a fixture key");
        let PrivateKeyDer::Pkcs8(der) = key else {
            panic!("the fixture key is PKCS#8");
        };
        let pair = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).expect("an RSA key pair");
        Self::named(Key::Rsa(pair), None)
    }

    /// The 2048-bit RSA key of the TLS fixtures, signing `RS256`.
    pub fn rsa() -> Self {
        Self::rsa_from("rsa-sha256.key")
    }

    /// A second RSA key, which the first never signs for.
    pub fn rsa_other() -> Self {
        Self::rsa_from("rsa-sha512.key")
    }

    /// A new P-256 key, signing `ES256`.
    pub fn elliptic_curve() -> Self {
        Self::elliptic_curve_with_id(None)
    }

    /// A new P-256 key published under `key_id`.
    pub fn elliptic_curve_named(key_id: &str) -> Self {
        Self::elliptic_curve_with_id(Some(key_id))
    }

    fn elliptic_curve_with_id(key_id: Option<&str>) -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("a P-256 key");
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .expect("a P-256 key pair");
        Self::named(Key::EllipticCurve(pair), key_id)
    }

    /// The `kid` this key is published under.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The algorithm this key signs with, as the token's header names it.
    pub fn algorithm(&self) -> &'static str {
        match self.key {
            Key::Rsa(_) => "RS256",
            Key::EllipticCurve(_) => "ES256",
        }
    }

    /// The public key as a JWK.
    pub fn jwk(&self) -> Value {
        match &self.key {
            Key::Rsa(pair) => {
                let components = RsaPublicKeyComponents::<Vec<u8>>::from(pair.public());
                json!({
                    "kty": "RSA", "use": "sig", "alg": "RS256", "kid": self.key_id,
                    "n": base64url::encode(&components.n),
                    "e": base64url::encode(&components.e),
                })
            }
            Key::EllipticCurve(pair) => {
                let point = pair.public_key().as_ref();
                json!({
                    "kty": "EC", "crv": "P-256", "use": "sig", "kid": self.key_id,
                    "x": base64url::encode(&point[1..33]),
                    "y": base64url::encode(&point[33..65]),
                })
            }
        }
    }

    /// A key set holding this key alone.
    pub fn key_set(&self) -> JwkSet {
        JwkSet::parse(json!({ "keys": [self.jwk()] }).to_string().as_bytes()).expect("a key set")
    }

    /// `claims` as a compact JWS signed by this key, its header naming this key's `kid`.
    pub fn sign(&self, claims: &Value) -> String {
        self.sign_naming(claims, Some(&self.key_id))
    }

    /// `claims` signed by this key, its header naming `key_id`, or no `kid` at all.
    pub fn sign_naming(&self, claims: &Value, key_id: Option<&str>) -> String {
        let mut header = json!({ "alg": self.algorithm(), "typ": "JWT" });
        if let Some(key_id) = key_id {
            header["kid"] = json!(key_id);
        }
        let signing_input = format!(
            "{}.{}",
            base64url::encode(header.to_string().as_bytes()),
            base64url::encode(claims.to_string().as_bytes())
        );
        let signature = match &self.key {
            Key::Rsa(pair) => {
                let mut signature = vec![0; pair.public().modulus_len()];
                pair.sign(
                    &RSA_PKCS1_SHA256,
                    &SystemRandom::new(),
                    signing_input.as_bytes(),
                    &mut signature,
                )
                .expect("an RSA signature");
                signature
            }
            Key::EllipticCurve(pair) => pair
                .sign(&SystemRandom::new(), signing_input.as_bytes())
                .expect("an ECDSA signature")
                .as_ref()
                .to_vec(),
        };
        format!("{signing_input}.{}", base64url::encode(&signature))
    }

    /// `claims` under `alg: none` with an empty signature, which no client may accept.
    pub fn unsigned(claims: &Value) -> String {
        format!(
            "{}.{}.",
            base64url::encode(br#"{"alg":"none"}"#),
            base64url::encode(claims.to_string().as_bytes())
        )
    }

    /// `token` with one bit of its signature flipped.
    pub fn with_flipped_signature_bit(token: &str) -> String {
        let (signed, signature) = token.rsplit_once('.').expect("a compact JWS");
        let mut bytes = base64url::decode(signature).expect("a signature");
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        format!("{signed}.{}", base64url::encode(&bytes))
    }
}

/// What an authorization request said, read from the redirect a client sent a browser to.
#[derive(Debug, Clone)]
pub struct Authorization {
    pub client_id: String,
    pub redirect_uri: String,
    pub scope: String,
    pub state: String,
    pub nonce: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub response_type: String,
}

/// A percent-decoded query value.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let pair = std::str::from_utf8(&bytes[index + 1..index + 3]).expect("hex");
            decoded.push(u8::from_str_radix(pair, 16).expect("a hex byte"));
            index += 3;
        } else if bytes[index] == b'+' {
            decoded.push(b' ');
            index += 1;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).expect("UTF-8")
}

/// The parameters of a URL's query, or of a form body, decoded.
pub fn query_parameters(text: &str) -> HashMap<String, String> {
    text.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decoded(name), percent_decoded(value))
        })
        .collect()
}

impl Authorization {
    /// The authorization request in `location`, the URL a client redirected the browser to.
    pub fn from_location(location: &str) -> Self {
        let query = location.split_once('?').expect("a query").1;
        let parameters = query_parameters(query);
        let get = |name: &str| parameters.get(name).cloned().unwrap_or_default();
        Self {
            client_id: get("client_id"),
            redirect_uri: get("redirect_uri"),
            scope: get("scope"),
            state: get("state"),
            nonce: get("nonce"),
            code_challenge: get("code_challenge"),
            code_challenge_method: get("code_challenge_method"),
            response_type: get("response_type"),
        }
    }
}

/// One code the double has handed out and what exchanging it returns.
struct Grant {
    authorization: Authorization,
    token: String,
}

struct Shared {
    published: Vec<Arc<Signer>>,
    grants: HashMap<String, Grant>,
    issuer: String,
    /// The client the token endpoint expects, and its secret by Basic when the test sets one.
    client_id: String,
    client_secret: Option<String>,
    /// What the metadata names as its issuer, when a test wants it wrong.
    metadata_issuer: Option<String>,
}

/// The double. It runs until the test's runtime ends.
pub struct IdentityProviderDouble {
    server: FileServer,
    shared: Arc<Mutex<Shared>>,
}

fn json_reply(status: u16, body: &Value) -> Reply {
    Reply {
        status,
        content_type: "application/json",
        body: body.to_string().into_bytes(),
    }
}

fn now_seconds() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs(),
    )
    .expect("a time")
}

impl IdentityProviderDouble {
    /// Start a provider publishing `signer`'s key. The client it expects is `client_id`, with `client_secret`
    /// when given, and none for a public client.
    pub async fn start(signer: Arc<Signer>, client_id: &str, client_secret: Option<&str>) -> Self {
        let server = FileServer::start().await;
        let issuer = server.url("");
        let shared = Arc::new(Mutex::new(Shared {
            published: vec![signer],
            grants: HashMap::new(),
            issuer: issuer.clone(),
            client_id: client_id.to_owned(),
            client_secret: client_secret.map(str::to_owned),
            metadata_issuer: None,
        }));
        let state = Arc::clone(&shared);
        server.set(
            "/.well-known/openid-configuration",
            Route::Respond(Responder::new(move |_| {
                let state = state.lock().expect("state");
                json_reply(
                    200,
                    &json!({
                        "issuer": state.metadata_issuer.as_deref().unwrap_or(&state.issuer),
                        "authorization_endpoint": format!("{}/authorize", state.issuer),
                        "token_endpoint": format!("{}/token", state.issuer),
                        "jwks_uri": format!("{}/jwks", state.issuer),
                        "response_types_supported": ["code"],
                        "code_challenge_methods_supported": ["S256"],
                        "id_token_signing_alg_values_supported": ["RS256", "ES256"],
                        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
                    }),
                )
            })),
        );
        let state = Arc::clone(&shared);
        server.set(
            "/jwks",
            Route::Respond(Responder::new(move |_| {
                let state = state.lock().expect("state");
                let keys: Vec<Value> = state.published.iter().map(|signer| signer.jwk()).collect();
                json_reply(200, &json!({ "keys": keys }))
            })),
        );
        let state = Arc::clone(&shared);
        server.set(
            "/token",
            Route::Respond(Responder::new(move |request| {
                token_endpoint(&state, request)
            })),
        );
        Self { server, shared }
    }

    /// The provider's issuer: its base URL.
    pub fn issuer(&self) -> String {
        self.shared.lock().expect("state").issuer.clone()
    }

    /// The server underneath, for the requests it has seen.
    pub fn server(&self) -> &FileServer {
        &self.server
    }

    /// The policy that reaches this provider: loopback admitted, its certificate authority trusted.
    pub fn destinations() -> Destinations {
        FileServer::destinations()
    }

    /// Publish another key in the key set, as a provider does when it rotates.
    pub fn publish(&self, signer: Arc<Signer>) {
        self.shared.lock().expect("state").published.push(signer);
    }

    /// Have the metadata name `issuer` as its own, wherever it is fetched.
    pub fn claim_to_be(&self, issuer: &str) {
        self.shared.lock().expect("state").metadata_issuer = Some(issuer.to_owned());
    }

    /// How many times the key set has been fetched.
    pub fn key_set_fetches(&self) -> usize {
        self.server
            .requests()
            .iter()
            .filter(|request| request.path.split('?').next() == Some("/jwks"))
            .count()
    }

    /// How many times the metadata has been fetched.
    pub fn metadata_fetches(&self) -> usize {
        self.server
            .requests()
            .iter()
            .filter(|request| {
                request.path.split('?').next() == Some("/.well-known/openid-configuration")
            })
            .count()
    }

    /// The requests the token endpoint has read.
    pub fn token_requests(&self) -> Vec<SeenRequest> {
        self.server
            .requests()
            .into_iter()
            .filter(|request| request.path == "/token")
            .collect()
    }

    /// The claims of a normal ID token for `authorization`: this provider as the issuer, the client as the
    /// audience, the nonce it sent, and a short lifetime from now.
    pub fn claims(&self, authorization: &Authorization, subject: &str, email: &str) -> Value {
        json!({
            "iss": self.issuer(),
            "aud": authorization.client_id,
            "sub": subject,
            "nonce": authorization.nonce,
            "iat": now_seconds(),
            "exp": now_seconds() + 300,
            "email": email,
            "email_verified": true,
            "name": "Test Person",
        })
    }

    /// The code the browser comes back with for `authorization`, whose exchange returns `token`.
    pub fn grant(&self, authorization: &Authorization, token: String) -> String {
        let code = format!("code-{}", crate::oidc::random_value().expect("random"));
        self.shared.lock().expect("state").grants.insert(
            code.clone(),
            Grant {
                authorization: authorization.clone(),
                token,
            },
        );
        code
    }

    /// Sign `claims` with `signer` and grant a code for it in one step.
    pub fn grant_signed(
        &self,
        authorization: &Authorization,
        signer: &Signer,
        claims: &Value,
    ) -> String {
        self.grant(authorization, signer.sign(claims))
    }
}

/// The token endpoint: RFC 6749 section 4.1.3 as a server checks it.
fn token_endpoint(state: &Mutex<Shared>, request: &SeenRequest) -> Reply {
    let refuse = |status, error: &str| json_reply(status, &json!({ "error": error }));
    if request.method != "POST" {
        return refuse(405, "invalid_request");
    }
    let form = query_parameters(&String::from_utf8_lossy(&request.body));
    let mut state = state.lock().expect("state");
    match &state.client_secret {
        Some(secret) => {
            let expected = standard_base64(
                format!(
                    "{}:{}",
                    crate::totp::percent_encoded(&state.client_id),
                    crate::totp::percent_encoded(secret)
                )
                .as_bytes(),
            );
            let sent = request
                .header("authorization")
                .and_then(|value| value.strip_prefix("Basic "));
            if sent != Some(expected.as_str()) {
                return refuse(401, "invalid_client");
            }
        }
        None => {
            if form.get("client_id") != Some(&state.client_id) {
                return refuse(401, "invalid_client");
            }
        }
    }
    if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return refuse(400, "unsupported_grant_type");
    }
    let Some(code) = form.get("code") else {
        return refuse(400, "invalid_request");
    };
    // Single use: a code is gone once it has been presented, whatever else is wrong with the request.
    let Some(grant) = state.grants.remove(code) else {
        return refuse(400, "invalid_grant");
    };
    if form.get("redirect_uri") != Some(&grant.authorization.redirect_uri) {
        return refuse(400, "invalid_grant");
    }
    let verifier = form.get("code_verifier").map(String::as_str).unwrap_or("");
    if code_challenge(verifier) != grant.authorization.code_challenge {
        return refuse(400, "invalid_grant");
    }
    json_reply(
        200,
        &json!({
            "access_token": "not-used", "token_type": "Bearer", "expires_in": 60,
            "id_token": grant.token,
        }),
    )
}

/// Standard padded base64 of `bytes`, written out here so the double does not share the client's.
fn standard_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let mut value = 0u32;
        for (index, byte) in group.iter().enumerate() {
            value |= u32::from(*byte) << (16 - 8 * index);
        }
        for index in 0..4 {
            if index <= group.len() {
                text.push(char::from(
                    ALPHABET[((value >> (18 - 6 * index)) & 0x3f) as usize],
                ));
            } else {
                text.push('=');
            }
        }
    }
    text
}
