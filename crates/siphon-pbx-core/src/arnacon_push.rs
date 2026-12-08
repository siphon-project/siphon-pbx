//! Arnacon push plans: what an app's devices are woken with, and how a plan is carried out, with no I/O.
//!
//! Arnacon keeps the way to reach an identity's devices on the chain. Its notifier contract answers
//! `getApplicationTokenPlan(from, to, message, notificationType)` with a **plan**: a list of steps, each an
//! HTTP request (the push service's token exchange, the push itself) or a local operation (sign this, encode
//! that, skip the next two). Whoever wakes the app runs the plan. This is the plan's interpreter, a port of
//! the two reference executors Arnacon publishes (`NotificationApi.js`, which reads plans from the chain as
//! this does, and `notify_push.py`), with the I/O left to `arnacon_notifier`: [`Execution::advance`] says
//! what to send next, and the answer is handed back.
//!
//! The steps, as both references run them:
//!
//! * `CLIENT_GENERATE`: a random hex id, or `<uuid>:<unix seconds>` for the body `uuid_timestamp`;
//! * `CLIENT_ETH_SIGN`: a `personal_sign` of the body by this process's own ephemeral key (nobody verifies
//!   it: it only has to be a well-formed signature);
//! * `CLIENT_ABI_ENCODE` (`f(T1,T2):a1:a2`) and `CLIENT_ABI_DECODE` (`T:0x...`);
//! * `CLIENT_JSON_EXTRACT` (`field:{json}`);
//! * `CLIENT_CONDITION` (`eq|ne:left:right:n`): skip the next `n` steps when the comparison fails;
//! * `CLIENT_RETURN`: finish, successfully, with the body;
//! * `CHAIN_READ` (`{"chainId", "to", "data"}`): an `eth_call`, from the Python reference;
//! * anything else is an HTTP method: the request is sent, and on a failure sent once more to its
//!   `fallbackUrl`. A step with a `responseExtractField` takes that field of the answer into its
//!   `placeholderKey`; one without is a delivery, and the last delivery is the plan's result.
//!
//! Every field of a step has the placeholders so far substituted into it (`{{MESSAGE}}`, `{{TARGET_ADDR}}`,
//! then whatever earlier steps put in their `placeholderKey`), in the order they were first set.
//!
//! Where the two references differ, this does what the Python one does and says so beside it.

use serde::Serialize;

use crate::arnacon_abi::{self, AbiError, AbiType, AbiValue};
use crate::arnacon_signature::{Address, hex, unhex};

/// The notification type of a call: the push that rings the app.
pub const NOTIFICATION_CALL: u8 = 0;

/// The notification type of a cancel. The references once used 4 for signalling, which Arnacon's current
/// contracts refuse; the Python reference uses 2.
pub const NOTIFICATION_CANCEL: u8 = 2;

/// The most steps a plan may have. The references set none; a plan is read from the chain, and one of
/// thousands of requests is a plan nobody should run.
pub const MAX_STEPS: usize = 32;

/// The host part both references send over HTTP/2 instead of HTTP/1.1: Apple's push service speaks nothing
/// else.
const HTTP2_ONLY_HOST: &str = "push.apple.com";

/// The placeholder the push message is substituted for.
pub const MESSAGE: &str = "{{MESSAGE}}";

/// The placeholder the woken identity's wallet address is substituted for.
pub const TARGET_ADDRESS: &str = "{{TARGET_ADDR}}";

/// One step of a plan, as the notifier contract answers it: eight strings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanStep {
    pub url: String,
    pub method: String,
    pub content_type: String,
    pub body: String,
    /// A JSON object of header names to values.
    pub headers: String,
    pub fallback_url: String,
    pub response_extract_field: String,
    pub placeholder_key: String,
}

/// Why a plan could not be read from the notifier's answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("the notifier's answer is not a plan: {0}")]
    Abi(#[from] AbiError),
    #[error("the plan has {0} steps, more than the {MAX_STEPS} one is run with")]
    TooLong(usize),
}

/// The notifier's answer type: `tuple(string url, string method, string contentType, string body, string
/// headers, string fallbackUrl, string responseExtractField, string placeholderKey)[]`.
fn plan_type() -> AbiType {
    AbiType::Array(Box::new(AbiType::Tuple(vec![AbiType::String; 8])))
}

/// The `eth_call` data asking the notifier for a plan: `getApplicationTokenPlan(from, to, message, type)`.
pub fn plan_call(from: &str, to: &str, message: &str, notification_type: u8) -> Vec<u8> {
    let kinds = [
        AbiType::String,
        AbiType::String,
        AbiType::String,
        AbiType::Uint(8),
    ];
    let mut kind = [0u8; 32];
    kind[31] = notification_type;
    let values = [
        AbiValue::String(from.to_owned()),
        AbiValue::String(to.to_owned()),
        AbiValue::String(message.to_owned()),
        AbiValue::Uint(kind),
    ];
    // Every value is of its type by construction, so this cannot fail; an empty call would be refused by the
    // contract rather than answered.
    arnacon_abi::call_data("getApplicationTokenPlan", &kinds, &values).unwrap_or_default()
}

/// The steps in the notifier's answer.
pub fn plan_from_answer(data: &[u8]) -> Result<Vec<PlanStep>, PlanError> {
    let decoded = arnacon_abi::decode(&[plan_type()], data)?;
    let Some(AbiValue::Array(entries)) = decoded.into_iter().next() else {
        return Err(AbiError::Data("no array").into());
    };
    if entries.len() > MAX_STEPS {
        return Err(PlanError::TooLong(entries.len()));
    }
    entries
        .into_iter()
        .map(|entry| {
            let AbiValue::Tuple(fields) = entry else {
                return Err(AbiError::Data("a step is not a tuple").into());
            };
            let mut strings = fields.into_iter().map(|field| match field {
                AbiValue::String(text) => text,
                _ => String::new(),
            });
            let mut next = || strings.next().unwrap_or_default();
            Ok(PlanStep {
                url: next(),
                method: next(),
                content_type: next(),
                body: next(),
                headers: next(),
                fallback_url: next(),
                response_extract_field: next(),
                placeholder_key: next(),
            })
        })
        .collect()
}

/// What only this process has: randomness, the clock and its ephemeral key. Injected, so a plan runs the same
/// under test every time.
pub trait Local {
    /// 16 random bytes, or why the system could not give them.
    fn random_bytes(&mut self) -> Result<[u8; 16], String>;
    /// Seconds since the epoch.
    fn unix_seconds(&self) -> u64;
    /// `message` signed as a `personal_sign` by the ephemeral key, in the `0x` hex form.
    fn sign(&self, message: &str) -> String;
}

/// An HTTP request a plan sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCall {
    pub url: String,
    /// Upper case.
    pub method: String,
    /// Sent only with a POST, which is the only method that carries the body, as in both references.
    pub content_type: String,
    pub body: String,
    pub headers: Vec<(String, String)>,
    /// Whether the references send it over HTTP/2 (Apple's push service).
    pub needs_http2: bool,
}

/// What came back from an [`HttpCall`]: a status, or no status when nothing answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResult {
    pub status: Option<u16>,
    pub body: String,
    /// Why there was no answer, or why it was not read.
    pub error: Option<String>,
}

impl HttpResult {
    pub fn answered(status: u16, body: impl Into<String>) -> Self {
        Self {
            status: Some(status),
            body: body.into(),
            error: None,
        }
    }

    pub fn unanswered(error: impl Into<String>) -> Self {
        Self {
            status: None,
            body: String::new(),
            error: Some(error.into()),
        }
    }

    fn succeeded(&self) -> bool {
        matches!(self.status, Some(200..=299))
    }
}

/// An `eth_call` a `CHAIN_READ` step makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainRead {
    pub chain_id: u64,
    pub to: Address,
    pub data: Vec<u8>,
}

/// What a plan wants next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Send this, and hand its result to [`Execution::http_answered`].
    Send(HttpCall),
    /// Make this call, and hand its result to [`Execution::chain_answered`].
    Read(ChainRead),
    /// The plan is done.
    Finished(Outcome),
}

/// How a plan ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Its last delivery succeeded with this answer, or a `CLIENT_RETURN` ended it (status 200).
    Delivered { status: u16, body: String },
    /// A step failed; `status` is the HTTP status when one answered.
    Failed { status: Option<u16>, error: String },
}

/// What a plan is waiting for.
#[derive(Debug, Clone)]
enum Waiting {
    Nothing,
    Http {
        call: HttpCall,
        fallback_url: String,
        extract_field: String,
        placeholder_key: String,
        on_fallback: bool,
    },
    Chain {
        placeholder_key: String,
    },
}

/// One run of a plan.
#[derive(Debug, Clone)]
pub struct Execution {
    steps: Vec<PlanStep>,
    index: usize,
    placeholders: Vec<(String, String)>,
    last_delivery: Option<(u16, String)>,
    waiting: Waiting,
    resend: Option<HttpCall>,
    finished: Option<Outcome>,
}

impl Execution {
    /// A run of `steps` with `placeholders` set to begin with, in that order.
    pub fn new(steps: Vec<PlanStep>, placeholders: Vec<(String, String)>) -> Self {
        Self {
            steps,
            index: 0,
            placeholders,
            last_delivery: None,
            waiting: Waiting::Nothing,
            resend: None,
            finished: None,
        }
    }

    /// The value of a placeholder, as it stands.
    pub fn placeholder(&self, key: &str) -> Option<&str> {
        self.placeholders
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// Run the local steps up to the next one that needs I/O, and say what it is.
    pub fn advance(&mut self, local: &mut impl Local) -> Action {
        if let Some(outcome) = &self.finished {
            return Action::Finished(outcome.clone());
        }
        if let Some(call) = self.resend.take() {
            return Action::Send(call);
        }
        if !matches!(self.waiting, Waiting::Nothing) {
            return self.finish(Outcome::Failed {
                status: None,
                error: "the plan was advanced while an answer was awaited".to_owned(),
            });
        }
        while self.index < self.steps.len() {
            let number = self.index + 1;
            let step = self.steps[self.index].clone();
            let method = self.substituted(&step.method);
            let body = self.substituted(&step.body);
            let key = step.placeholder_key.clone();
            match method.as_str() {
                "CLIENT_GENERATE" => match generated(&body, local) {
                    Ok(value) => self.set(&key, value),
                    Err(error) => {
                        return self
                            .fail(format!("step {number}: CLIENT_GENERATE failed: {error}"));
                    }
                },
                "CLIENT_ETH_SIGN" => {
                    let signature = local.sign(&body);
                    self.set(&key, signature);
                }
                "CLIENT_ABI_ENCODE" => match abi_encode(&body) {
                    Ok(calldata) => self.set(&key, calldata),
                    Err(error) => {
                        return self
                            .fail(format!("step {number}: CLIENT_ABI_ENCODE failed: {error}"));
                    }
                },
                "CLIENT_ABI_DECODE" => match abi_decode(&body) {
                    Ok(value) => self.set(&key, value),
                    Err(error) => {
                        return self
                            .fail(format!("step {number}: CLIENT_ABI_DECODE failed: {error}"));
                    }
                },
                "CLIENT_JSON_EXTRACT" => {
                    if let Some(value) = json_extract(&body) {
                        self.set(&key, value);
                    }
                }
                "CLIENT_CONDITION" => {
                    self.index = self.index.saturating_add(condition_skip(&body));
                }
                "CLIENT_RETURN" => {
                    return self.finish(Outcome::Delivered { status: 200, body });
                }
                "CHAIN_READ" => {
                    return match chain_read(&body) {
                        Ok(read) => {
                            self.waiting = Waiting::Chain {
                                placeholder_key: key,
                            };
                            Action::Read(read)
                        }
                        Err(error) => self.fail(format!("step {number}: CHAIN_READ {error}")),
                    };
                }
                _ => {
                    let call = self.http_call(&step, &method, body);
                    self.waiting = Waiting::Http {
                        call: call.clone(),
                        fallback_url: self.substituted(&step.fallback_url),
                        extract_field: step.response_extract_field.clone(),
                        placeholder_key: key,
                        on_fallback: false,
                    };
                    return Action::Send(call);
                }
            }
            self.index += 1;
        }
        let outcome = match self.last_delivery.take() {
            Some((status, body)) => Outcome::Delivered { status, body },
            None => Outcome::Failed {
                status: None,
                error: "no final HTTP step found in the plan".to_owned(),
            },
        };
        self.finish(outcome)
    }

    /// The answer to the [`Action::Send`] last returned.
    pub fn http_answered(&mut self, result: HttpResult) {
        let Waiting::Http {
            call,
            fallback_url,
            extract_field,
            placeholder_key,
            on_fallback,
        } = std::mem::replace(&mut self.waiting, Waiting::Nothing)
        else {
            self.finished = Some(Outcome::Failed {
                status: None,
                error: "an HTTP answer arrived that nothing asked for".to_owned(),
            });
            return;
        };
        let number = self.index + 1;
        if !result.succeeded() && !on_fallback && !fallback_url.is_empty() {
            let retry = HttpCall {
                url: fallback_url.clone(),
                needs_http2: fallback_url.contains(HTTP2_ONLY_HOST),
                ..call.clone()
            };
            self.waiting = Waiting::Http {
                call: retry.clone(),
                fallback_url,
                extract_field,
                placeholder_key,
                on_fallback: true,
            };
            self.resend = Some(retry);
            return;
        }
        if !result.succeeded() {
            let status = result
                .status
                .map_or_else(|| "no answer".to_owned(), |status| status.to_string());
            let reason = result
                .error
                .map(|error| format!(": {error}"))
                .unwrap_or_default();
            let kind = if extract_field.is_empty() {
                "HTTP"
            } else {
                "intermediate"
            };
            self.finished = Some(Outcome::Failed {
                status: result.status,
                error: format!("{kind} step {number} failed ({status}){reason}"),
            });
            return;
        }
        let status = result.status.unwrap_or(200);
        if extract_field.is_empty() {
            self.last_delivery = Some((status, result.body));
        } else if let Some(value) = extract_field_of(&result.body, &extract_field) {
            self.set(&placeholder_key, value);
        }
        self.index += 1;
    }

    /// The answer to the [`Action::Read`] last returned: the call's result, or why there is none.
    pub fn chain_answered(&mut self, result: Result<Vec<u8>, String>) {
        let Waiting::Chain { placeholder_key } =
            std::mem::replace(&mut self.waiting, Waiting::Nothing)
        else {
            self.finished = Some(Outcome::Failed {
                status: None,
                error: "a chain answer arrived that nothing asked for".to_owned(),
            });
            return;
        };
        match result {
            Ok(data) => {
                self.set(&placeholder_key, format!("0x{}", hex(&data)));
                self.index += 1;
            }
            Err(error) => {
                self.finished = Some(Outcome::Failed {
                    status: None,
                    error: format!("step {}: CHAIN_READ {error}", self.index + 1),
                });
            }
        }
    }

    fn http_call(&self, step: &PlanStep, method: &str, body: String) -> HttpCall {
        let url = self.substituted(&step.url);
        let content_type = self.substituted(&step.content_type);
        let headers = parsed_headers(&self.substituted(&step.headers));
        // The Python reference: a message dropped raw into a JSON string is escaped there, so the body is
        // JSON again. A body that is already JSON is left alone. The JavaScript reference does not do this.
        let body = if content_type
            .to_ascii_lowercase()
            .contains("application/json")
        {
            sanitised_json(&body, self.placeholder(MESSAGE).unwrap_or_default())
        } else {
            body
        };
        HttpCall {
            needs_http2: url.contains(HTTP2_ONLY_HOST),
            url,
            method: if method.is_empty() {
                "GET".to_owned()
            } else {
                method.to_ascii_uppercase()
            },
            content_type,
            body,
            headers,
        }
    }

    /// `template` with every placeholder replaced, in the order they were first set.
    fn substituted(&self, template: &str) -> String {
        let mut text = template.to_owned();
        for (key, value) in &self.placeholders {
            if !key.is_empty() && text.contains(key.as_str()) {
                text = text.replace(key.as_str(), value);
            }
        }
        text
    }

    /// Set a placeholder, keeping its place when it was set before. An empty key sets nothing.
    fn set(&mut self, key: &str, value: String) {
        if key.is_empty() {
            return;
        }
        match self.placeholders.iter_mut().find(|(name, _)| name == key) {
            Some((_, existing)) => *existing = value,
            None => self.placeholders.push((key.to_owned(), value)),
        }
    }

    fn fail(&mut self, error: String) -> Action {
        self.finish(Outcome::Failed {
            status: None,
            error,
        })
    }

    fn finish(&mut self, outcome: Outcome) -> Action {
        self.finished = Some(outcome.clone());
        Action::Finished(outcome)
    }
}

/// `CLIENT_GENERATE`: 32 hex digits, or `<8-4-4-4-12 hex>:<unix seconds>` for `uuid_timestamp`.
fn generated(format: &str, local: &mut impl Local) -> Result<String, String> {
    let digits = hex(&local.random_bytes()?);
    if format == "uuid_timestamp" {
        return Ok(format!(
            "{}-{}-{}-{}-{}:{}",
            &digits[..8],
            &digits[8..12],
            &digits[12..16],
            &digits[16..20],
            &digits[20..],
            local.unix_seconds()
        ));
    }
    Ok(digits)
}

/// `CLIENT_ABI_ENCODE`: `name(T1,...,Tn):a1:...:an` to `0x` calldata. With one parameter the whole rest is
/// its argument, colons and all; with more, the arguments are split at colons.
fn abi_encode(body: &str) -> Result<String, AbiError> {
    let malformed = || AbiError::Value(format!("{body:?} is not name(types):arguments"));
    let (signature, arguments) = body.split_once(':').ok_or_else(malformed)?;
    let open = signature.find('(').ok_or_else(malformed)?;
    let close = signature.rfind(')').ok_or_else(malformed)?;
    if close < open {
        return Err(malformed());
    }
    let name = &signature[..open];
    let kinds = AbiType::parse_list(&signature[open + 1..close])?;
    let arguments: Vec<&str> = match kinds.len() {
        0 => Vec::new(),
        1 => vec![arguments],
        count => arguments.split(':').take(count).collect(),
    };
    if arguments.len() != kinds.len() {
        return Err(AbiError::Value(format!(
            "{} arguments for {} parameters",
            arguments.len(),
            kinds.len()
        )));
    }
    let values = kinds
        .iter()
        .zip(&arguments)
        .map(|(kind, argument)| argument_value(kind, argument))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!(
        "0x{}",
        hex(&arnacon_abi::call_data(name, &kinds, &values)?)
    ))
}

/// A plan's text argument as a value of `kind`, coerced the way the references do. A `bool` is true for
/// `1`, `true` or `yes`, as the Python reference reads it (ethers would take any non-empty text as true).
fn argument_value(kind: &AbiType, argument: &str) -> Result<AbiValue, AbiError> {
    let trimmed = argument.trim();
    match kind {
        AbiType::Uint(_) => Ok(AbiValue::Uint(arnacon_abi::unsigned_word(trimmed)?)),
        AbiType::Int(_) => Ok(AbiValue::Int(arnacon_abi::signed_word(trimmed)?)),
        AbiType::Bool => Ok(AbiValue::Bool(matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        ))),
        AbiType::Address => {
            let address = Address::parse(trimmed)
                .ok_or_else(|| AbiError::Value(format!("{trimmed:?} is not an address")))?;
            // A mixed-case address carries an EIP-55 checksum, and ethers refuses a wrong one.
            let digits = trimmed.trim_start_matches("0x");
            let mixed = digits.chars().any(|c| c.is_ascii_uppercase())
                && digits.chars().any(|c| c.is_ascii_lowercase());
            if mixed && arnacon_abi::checksummed(&address) != format!("0x{digits}") {
                return Err(AbiError::Value(format!(
                    "{trimmed} has a wrong EIP-55 checksum"
                )));
            }
            Ok(AbiValue::Address(address))
        }
        AbiType::FixedBytes(_) => Ok(AbiValue::FixedBytes(hex_bytes(trimmed)?)),
        AbiType::Bytes => Ok(AbiValue::Bytes(hex_bytes(trimmed)?)),
        AbiType::String => Ok(AbiValue::String(argument.to_owned())),
        _ => Err(AbiError::Value(format!(
            "a {} cannot be written as plan text",
            kind.canonical()
        ))),
    }
}

fn hex_bytes(text: &str) -> Result<Vec<u8>, AbiError> {
    unhex(text.strip_prefix("0x").unwrap_or(text))
        .ok_or_else(|| AbiError::Value(format!("{text:?} is not hex bytes")))
}

/// `CLIENT_ABI_DECODE`: `T:0x...` to the value as text, as ethers writes it: integers in decimal, an address
/// in its checksum form, `true`/`false`, bytes in `0x` hex, an array's elements joined by commas.
fn abi_decode(body: &str) -> Result<String, AbiError> {
    let (kind, data) = body
        .split_once(':')
        .ok_or_else(|| AbiError::Value(format!("{body:?} is not type:data")))?;
    let kind = AbiType::parse(kind)?;
    let data = hex_bytes(data.trim())?;
    let value = arnacon_abi::decode(std::slice::from_ref(&kind), &data)?
        .into_iter()
        .next()
        .ok_or(AbiError::Data("no value"))?;
    Ok(text_of(&value))
}

fn text_of(value: &AbiValue) -> String {
    match value {
        AbiValue::Uint(word) => arnacon_abi::decimal(word),
        AbiValue::Int(word) => arnacon_abi::signed_decimal(word),
        AbiValue::Address(address) => arnacon_abi::checksummed(address),
        AbiValue::Bool(flag) => flag.to_string(),
        AbiValue::FixedBytes(bytes) | AbiValue::Bytes(bytes) => format!("0x{}", hex(bytes)),
        AbiValue::String(text) => text.clone(),
        AbiValue::Array(items) | AbiValue::Tuple(items) => {
            items.iter().map(text_of).collect::<Vec<_>>().join(",")
        }
    }
}

/// A JSON value as a placeholder holds it: a string as itself, anything else as its JSON text. `None` for
/// null, and for an empty string, which both references skip.
fn placeholder_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) if text.is_empty() => None,
        serde_json::Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// `CLIENT_JSON_EXTRACT`: `field:{json}`, the field at the top level.
fn json_extract(body: &str) -> Option<String> {
    let (field, json) = body.split_once(':')?;
    let object: serde_json::Value = serde_json::from_str(json).ok()?;
    placeholder_text(object.get(field)?)
}

/// The field a step's `responseExtractField` names in an HTTP answer. A dotted name walks into nested
/// objects, as the Python reference reads it; a plain name is the top-level field, as both read it.
fn extract_field_of(body: &str, field: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    let mut value = &parsed;
    for part in field.split('.') {
        value = value.as_object()?.get(part)?;
    }
    placeholder_text(value)
}

/// `CLIENT_CONDITION`: `op:left:right:n`, split at the first three colons. The number of steps to skip when
/// the comparison fails; 0 when it holds, or when the body is not a condition.
fn condition_skip(body: &str) -> usize {
    let mut parts = body.splitn(4, ':');
    let (Some(operator), Some(left), Some(right), Some(skip)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return 0;
    };
    let Ok(skip) = skip.parse::<usize>() else {
        return 0;
    };
    let holds = match operator {
        "eq" => left == right,
        "ne" => left != right,
        _ => return 0,
    };
    if holds { 0 } else { skip }
}

/// `CHAIN_READ`: `{"chainId": n, "to": "0x...", "data": "0x..."}`.
fn chain_read(body: &str) -> Result<ChainRead, String> {
    let spec: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "body is not JSON".to_owned())?;
    let chain_id = match &spec["chainId"] {
        serde_json::Value::Number(number) => number.as_u64(),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .ok_or_else(|| "missing chainId".to_owned())?;
    let to = spec["to"].as_str().unwrap_or_default().trim();
    let data = spec["data"].as_str().unwrap_or_default().trim();
    if to.is_empty() || data.is_empty() {
        return Err("missing to or data".to_owned());
    }
    let to = Address::parse(to).ok_or_else(|| format!("to {to:?} is not an address"))?;
    let data = hex_bytes(data).map_err(|error| error.to_string())?;
    Ok(ChainRead { chain_id, to, data })
}

/// A step's headers: a JSON object of names to values. Anything else is no headers, as in both references.
fn parsed_headers(headers: &str) -> Vec<(String, String)> {
    let Ok(serde_json::Value::Object(object)) = serde_json::from_str(headers) else {
        return Vec::new();
    };
    object
        .into_iter()
        .map(|(name, value)| {
            let value = match value {
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            };
            (name, value)
        })
        .collect()
}

/// The Python reference's `_sanitize_json_body`: when `body` is not JSON but holds `message` raw, escape
/// `message` where it sits, and keep the result if that made it JSON.
fn sanitised_json(body: &str, message: &str) -> String {
    let is_json = |text: &str| serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok();
    if body.is_empty() || message.is_empty() || is_json(body) || !body.contains(message) {
        return body.to_owned();
    }
    let escaped = message
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    let fixed = body.replace(message, &escaped);
    if is_json(&fixed) {
        fixed
    } else {
        body.to_owned()
    }
}

/// The caller as the app shows it (the Python reference's `callkit_handle`): the user part of a SIP URI up to
/// its first dot; a phone number as its digits alone, without the `+`; a star code or an opaque handle as it
/// is.
pub fn caller_handle(caller: &str) -> String {
    let label = identity_label(caller);
    if label.is_empty() || label.starts_with('*') {
        return label;
    }
    let digits = label.trim_start_matches('+');
    if digits.chars().any(|c| c.is_ascii_alphabetic()) {
        return digits.to_owned();
    }
    let only_digits: String = digits.chars().filter(char::is_ascii_digit).collect();
    if only_digits.is_empty() {
        digits.to_owned()
    } else {
        only_digits
    }
}

/// The Python reference's `identity_label`: the user part of a SIP URI (or the text itself), up to its first
/// dot.
pub fn identity_label(identity: &str) -> String {
    let mut raw = identity.trim();
    if raw.len() >= 4 && raw[..4].eq_ignore_ascii_case("sip:") {
        raw = &raw[4..];
    }
    let raw = raw.split(';').next().unwrap_or_default();
    let raw = raw.split('@').next().unwrap_or_default();
    raw.split('.').next().unwrap_or_default().to_owned()
}

/// The push that rings an app, in the shape of the Python reference's `_push_dc_invite`, field for field and
/// in its order.
#[derive(Debug, Clone, Serialize)]
pub struct OfferPush<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub from: String,
    pub to: &'a str,
    #[serde(rename = "sessionId")]
    pub session_id: &'a str,
    pub sdp: &'a str,
    pub candidates: &'a [serde_json::Value],
    #[serde(rename = "isCall")]
    pub is_call: bool,
    #[serde(rename = "callNonce")]
    pub call_nonce: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(rename = "callerName", skip_serializing_if = "Option::is_none")]
    pub caller_name: Option<String>,
    pub multiring: bool,
}

/// The push that stops an app ringing, in the shape of the Python reference's cancel. `from` and `sessionId`
/// are what the wake carried; a cancel whose wake this process did not see goes without them.
#[derive(Debug, Clone, Serialize)]
pub struct CancelPush<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub to: &'a str,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<&'a str>,
    #[serde(rename = "callNonce")]
    pub call_nonce: &'a str,
    #[serde(rename = "isCall")]
    pub is_call: bool,
    pub reason: &'a str,
}

/// The JSON text of a push.
pub fn message_of(push: &impl Serialize) -> String {
    serde_json::to_string(push).unwrap_or_default()
}

#[cfg(test)]
mod tests;
