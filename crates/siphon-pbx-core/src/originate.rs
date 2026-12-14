//! Calls an organisation's own backend asks this PBX to place: what is asked for, and how many it may ask
//! for.
//!
//! **Brokered, never delegated.** A program holding an API token with the `calls:originate` scope asks the
//! PBX, and the PBX places the call itself on the one control-plane connection it owns. The bot or the
//! extension the call is handed to gets no control-plane access of its own: siphon-sip puts no limit on
//! `originate` per application, so a second application connection given to a bot would be unlimited
//! calling on the organisation's trunks. Placing it here is what lets the limits below exist at all.
//!
//! The request and the limits live in this crate, which the API and the live adapter both depend on; the
//! placing is the live adapter's, behind [`Originate`], because only it holds the control plane.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::api_tokens::TokenGrant;
use crate::error::Result;
use crate::{TenantId, VoiceBotId, password};

/// How many calls placed through the API one organisation may have up at once, unless the deployment says
/// otherwise.
///
/// Small on purpose. A call placed this way is a call the organisation pays for, made by a program and not
/// a person, so a loop in that program places calls as fast as it can ask; the cap is what turns that from
/// a bill into a refusal. Five is a handful of outbound conversations a small office's backend might
/// sensibly run side by side, and a deployment whose customers run a dialler raises it.
pub const DEFAULT_CONCURRENT_CALLS: u32 = 5;

/// How many calls one organisation may ask for in a minute, unless the deployment says otherwise. Counts
/// every call asked for, answered or not, so a program retrying a number that never answers is held to it
/// too.
pub const DEFAULT_CALLS_PER_MINUTE: u32 = 20;

/// The window [`DEFAULT_CALLS_PER_MINUTE`] is counted over.
pub const RATE_WINDOW: Duration = Duration::from_secs(60);

/// How long a bot may hold a call placed through the API when the program did not say: the same default a
/// voice block has.
pub use siphon_pbx_flow::validate::DEFAULT_VOICE_SECS as DEFAULT_CONVERSATION_SECS;

/// The longest a program may ask a bot to hold a call placed through the API: the voice block's own ceiling,
/// four hours, one constant for both.
pub use siphon_pbx_flow::validate::MAX_VOICE_SECS as MAX_CONVERSATION_SECS;

/// `asked` as a conversation length in seconds, or why it is not one: the one rule a voice block in a flow
/// is held to as well.
pub fn check_conversation_secs(asked: i64) -> std::result::Result<u16, &'static str> {
    siphon_pbx_flow::validate::check_voice_secs(asked)
}

/// Who a call placed through the API is handed to once the number answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// One of the organisation's voice bots, which the media engine dials on the answer and which speaks
    /// first.
    VoiceBot {
        bot: VoiceBotId,
        /// What the bot is for on this call, in the program's own words: the brief's `instructions`, as a
        /// flow's voice block would give them.
        instructions: String,
        /// The longest the conversation may last, in seconds from the answer: at that point the PBX ends it
        /// whatever the bot is saying. [`DEFAULT_CONVERSATION_SECS`] unless the program asked for another,
        /// which [`check_conversation_secs`] bounds.
        max_secs: u16,
    },
    /// One of the organisation's own flows, run once the number answers: whatever it says to do, in the same
    /// executor a call that rang in runs on (an announcement, a recording, a voice bot). It is a published
    /// flow that starts with the outbound block, and the call runs the version that is live when the call is
    /// placed. The bot, its instructions and its maximum conversation are the flow's voice block's own, which
    /// is why none of them is asked for beside it.
    Flow { flow: crate::FlowId },
    /// One of the organisation's extensions: its phones ring first, and the number is called once one of
    /// them answers, the way click-to-dial works.
    Extension { number: String },
}

/// One call an API token or an operator asked for, checked and ready to place.
#[derive(Debug, Clone)]
pub struct Request {
    /// The id the call's record will be written under, and what the request is answered with.
    pub call_id: String,
    pub tenant: TenantId,
    /// The number to call, as the program wrote it. The organisation's outbound flow decides what is sent
    /// to the carrier, exactly as it does for a number a phone dials.
    pub to: String,
    pub destination: Destination,
    /// The caller's own label for the call, which it recognises the call by: stored with the call, read back,
    /// told to the voice bot in its brief and carried in the call detail record. Checked by
    /// [`check_external_ref`] before it gets here; `None` for a call nobody labelled.
    pub external_ref: Option<String>,
    /// Who asked, which the call is recorded and audited against.
    pub requested_by: Requester,
}

/// The most characters an `external_ref` may have.
pub const MAX_EXTERNAL_REF: usize = 128;

/// Why `external_ref` is not one, or `Ok`: 1 to [`MAX_EXTERNAL_REF`] characters, each printable ASCII (a space
/// to `~`), and no space at either end, so what the caller sends is what it is told back.
pub fn check_external_ref(external_ref: &str) -> std::result::Result<(), &'static str> {
    let characters = external_ref.chars().count();
    if characters == 0 || characters > MAX_EXTERNAL_REF {
        return Err("external_ref is 1 to 128 characters");
    }
    if !external_ref
        .chars()
        .all(|character| matches!(character, ' '..='~'))
    {
        return Err("external_ref is printable ASCII: no control characters and no other scripts");
    }
    if external_ref.starts_with(' ') || external_ref.ends_with(' ') {
        return Err("external_ref has no space at either end");
    }
    Ok(())
}

/// Who asked for a call to be placed.
#[derive(Debug, Clone)]
pub enum Requester {
    /// An organisation's API token, through `POST /api/v1/calls`.
    Token(TokenGrant),
    /// An operator, through `POST /operator/organisations/{id}/calls`: from the console or with an operator
    /// token holding `calls:originate`. The call's record keeps no API token; it is marked as placed by an
    /// operator and names who asked.
    Operator {
        /// Who asked, as the record names it: the operator token's name when one was used, else the
        /// operator's own.
        name: String,
    },
    /// A voice bot on a call of the organisation's, which asked for a callback while it was talking.
    VoiceBot {
        bot: VoiceBotId,
        /// The Call-ID of the call the bot asked from, which the new call's record names so the two can be
        /// read together.
        sip_call_id: String,
        /// The root of the call the bot asked from: the id that call is linked to when it is itself a call
        /// placed on another's behalf, else its own id. What the new call's record links to, so a chain of
        /// callbacks all name the first call. `None` when the asking call has no id to name.
        linked_call_id: Option<String>,
    },
}

impl Requester {
    /// The root call the new call is placed on behalf of, when it is placed on behalf of one: a voice bot's
    /// callback names the call the bot asked from. An API token asks on behalf of no call.
    pub fn linked_call_id(&self) -> Option<&str> {
        match self {
            Self::Token(_) | Self::Operator { .. } => None,
            Self::VoiceBot { linked_call_id, .. } => linked_call_id.as_deref(),
        }
    }

    /// The API token that asked, when one did.
    pub fn token(&self) -> Option<&TokenGrant> {
        match self {
            Self::Token(grant) => Some(grant),
            Self::Operator { .. } | Self::VoiceBot { .. } => None,
        }
    }

    /// Whether an operator asked: what the record is marked with, so the operator route reads back the
    /// calls operators placed and no others.
    pub fn is_operator(&self) -> bool {
        matches!(self, Self::Operator { .. })
    }

    /// Who asked, as the call's record names it: the token's own name, or the bot's call.
    pub fn name(&self) -> String {
        match self {
            Self::Token(grant) => grant.name.clone(),
            Self::Operator { name } => name.clone(),
            Self::VoiceBot { sip_call_id, .. } => format!("voice bot on call {sip_call_id}"),
        }
    }
}

/// Why a call was not placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// This process is not connected to siphon-sip's control plane, so nothing can be placed now.
    #[error("the PBX cannot place calls at the moment")]
    NotConnected,
    /// The organisation already has as many calls up as it may.
    #[error("the organisation already has {limit} calls placed through the API in progress")]
    AtCapacity { limit: u32 },
    /// The organisation has asked for as many calls as it may in this window.
    #[error("the organisation has asked for {limit} calls in the last minute")]
    TooManyRequests { limit: u32, retry_after: Duration },
}

/// What places a call: the live adapter, which owns the control-plane connection.
///
/// Answers as soon as the call is accepted — admitted against the limits and handed to a task of its own —
/// and long before anything rings. Everything after that, the routing included, ends in the call's record.
pub trait Originate: Send + Sync + 'static {
    fn place(&self, request: Request) -> std::result::Result<(), Refusal>;
    /// Whether the call `call_id` of `tenant` was accepted and is not over yet: what a program polling for
    /// its call is told before the call has a record.
    fn in_progress(&self, tenant: &TenantId, call_id: &str) -> bool;
    /// Whether the call `call_id` of `tenant` is in progress **and an operator asked for it**: what the
    /// operator's read-back is told while the call has no record, so it never answers for a call a token placed.
    fn in_progress_for_operator(&self, tenant: &TenantId, call_id: &str) -> bool;
    /// How many calls of `tenant` this process is placing or holding now. **This process's only**: a call
    /// another instance placed is not counted, which is what deleting an organisation has to say about it.
    fn calls_in_progress(&self, tenant: &TenantId) -> usize;
}

/// A fresh call id: a random UUID in its canonical form, version 4.
pub fn new_call_id() -> Result<String> {
    let hex = password::random_hex(16)?;
    let mut digits: Vec<char> = hex.chars().collect();
    // RFC 9562 §5.4: the version nibble is 4 and the variant's two high bits are 10.
    digits[12] = '4';
    digits[16] = match digits[16] {
        '0' | '4' | '8' | 'c' => '8',
        '1' | '5' | '9' | 'd' => '9',
        '2' | '6' | 'a' | 'e' => 'a',
        _ => 'b',
    };
    let text: String = digits.into_iter().collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &text[0..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..32]
    ))
}

/// What one organisation is using now.
#[derive(Debug, Clone, Copy)]
struct Use {
    /// Calls admitted and not yet over.
    up: u32,
    /// When the current rate window began, and how many calls it has counted.
    window_started: Instant,
    asked: u32,
}

/// The per-organisation caps on calls placed through the API, counted in this process.
///
/// In memory, like the MCP request limit: each instance keeps its own count, so behind a proxy spreading
/// requests over several instances an organisation can reach the limit on each. A deployment runs one.
#[derive(Debug)]
pub struct Limits {
    concurrent: u32,
    per_window: u32,
    window: Duration,
    usage: Mutex<HashMap<TenantId, Use>>,
}

impl Limits {
    /// At most `concurrent` calls up and `per_window` asked for in every `window`, per organisation.
    pub fn new(concurrent: u32, per_window: u32, window: Duration) -> Arc<Self> {
        Arc::new(Self {
            concurrent,
            per_window,
            window,
            usage: Mutex::new(HashMap::new()),
        })
    }

    /// Admit one call for `tenant` at `now`, or say why not. The permit holds the call's place until it is
    /// dropped, which is when the call is over, whichever way it ended.
    ///
    /// The concurrency cap is checked first: an organisation at capacity is told so, and the refusal does
    /// not count against its rate, so waiting for a call to end is enough to be let in again.
    pub fn admit(
        self: &Arc<Self>,
        tenant: &TenantId,
        now: Instant,
    ) -> std::result::Result<Permit, Refusal> {
        let mut usage = self.usage.lock().unwrap_or_else(PoisonError::into_inner);
        let window = self.window;
        usage.retain(|_, entry| {
            entry.up > 0 || now.saturating_duration_since(entry.window_started) < window
        });
        let entry = usage.entry(tenant.clone()).or_insert(Use {
            up: 0,
            window_started: now,
            asked: 0,
        });
        if now.saturating_duration_since(entry.window_started) >= window {
            entry.window_started = now;
            entry.asked = 0;
        }
        if entry.up >= self.concurrent {
            return Err(Refusal::AtCapacity {
                limit: self.concurrent,
            });
        }
        if entry.asked >= self.per_window {
            let elapsed = now.saturating_duration_since(entry.window_started);
            return Err(Refusal::TooManyRequests {
                limit: self.per_window,
                retry_after: window.saturating_sub(elapsed),
            });
        }
        entry.up = entry.up.saturating_add(1);
        entry.asked = entry.asked.saturating_add(1);
        Ok(Permit {
            limits: Arc::clone(self),
            tenant: tenant.clone(),
        })
    }

    /// How many calls `tenant` has up. The leak test's measure.
    pub fn up(&self, tenant: &TenantId) -> u32 {
        self.usage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(tenant)
            .map_or(0, |entry| entry.up)
    }

    /// How many organisations are being tracked, which drains to zero once every call is over and every
    /// window has ended.
    pub fn tracked(&self) -> usize {
        self.usage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn release(&self, tenant: &TenantId) {
        let mut usage = self.usage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = usage.get_mut(tenant) {
            entry.up = entry.up.saturating_sub(1);
        }
    }
}

/// One admitted call's place under its organisation's cap. Dropped when the call is over.
#[derive(Debug)]
pub struct Permit {
    limits: Arc<Limits>,
    tenant: TenantId,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.limits.release(&self.tenant);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(id: &str) -> TenantId {
        TenantId::new(id)
    }

    #[test]
    fn a_conversation_length_is_one_second_to_four_hours() {
        assert_eq!(DEFAULT_CONVERSATION_SECS, 600);
        // The accepted: both bounds and a value between.
        for accepted in [1, 600, 601, 14_400] {
            assert_eq!(
                check_conversation_secs(accepted),
                Ok(u16::try_from(accepted).unwrap_or(0))
            );
        }
        // The refused, one step outside each bound and well outside, each naming the rule.
        for refused in [0, 14_401, -1, 65_536, i64::MAX] {
            assert!(
                check_conversation_secs(refused)
                    .unwrap_err()
                    .contains("1 to 14400"),
                "{refused}"
            );
        }
    }

    #[test]
    fn an_external_ref_is_one_to_128_printable_characters_with_no_space_at_either_end() {
        // The accepted: the bounds, a space inside, and the punctuation an id carries.
        for accepted in [
            "a",
            "order-1234",
            "CRM 7 / lead:9f3c_2.1#x",
            &"x".repeat(MAX_EXTERNAL_REF),
        ] {
            assert_eq!(check_external_ref(accepted), Ok(()), "{accepted}");
        }
        // Each refusal names its rule, and the same text one step inside the rule is accepted above.
        assert!(check_external_ref("").unwrap_err().contains("1 to 128"));
        assert!(
            check_external_ref(&"x".repeat(MAX_EXTERNAL_REF + 1))
                .unwrap_err()
                .contains("1 to 128")
        );
        for control in ["a\nb", "a\tb", "a\u{7f}b", "a\u{0}b"] {
            assert!(
                check_external_ref(control)
                    .unwrap_err()
                    .contains("printable ASCII"),
                "{control:?}"
            );
        }
        assert!(
            check_external_ref("réf")
                .unwrap_err()
                .contains("printable ASCII")
        );
        for spaced in [" a", "a ", " "] {
            assert!(
                check_external_ref(spaced).unwrap_err().contains("no space"),
                "{spaced:?}"
            );
        }
    }

    #[test]
    fn a_call_id_is_a_canonical_version_four_uuid_and_never_the_same_twice() {
        let first = new_call_id().expect("id");
        let second = new_call_id().expect("id");
        assert!(crate::is_uuid(&first), "{first}");
        assert_ne!(first, second);
        assert_eq!(&first[14..15], "4");
        assert!(matches!(&first[19..20], "8" | "9" | "a" | "b"), "{first}");
    }

    #[test]
    fn an_organisation_at_its_cap_is_refused_until_one_of_its_calls_is_over() {
        let limits = Limits::new(2, 100, RATE_WINDOW);
        let now = Instant::now();
        let office = tenant("office");
        let first = limits.admit(&office, now).expect("first");
        let _second = limits.admit(&office, now).expect("second");
        assert_eq!(
            limits.admit(&office, now).map(|_| ()),
            Err(Refusal::AtCapacity { limit: 2 })
        );
        drop(first);
        // The positive control: the same organisation, the same instant, one call fewer.
        assert!(limits.admit(&office, now).is_ok());
    }

    #[test]
    fn one_organisation_at_its_cap_does_not_hold_another_back() {
        let limits = Limits::new(1, 100, RATE_WINDOW);
        let now = Instant::now();
        let _busy = limits.admit(&tenant("busy"), now).expect("busy");
        assert!(limits.admit(&tenant("busy"), now).is_err());
        assert!(limits.admit(&tenant("quiet"), now).is_ok());
    }

    #[test]
    fn calls_asked_for_past_the_rate_are_refused_with_the_rest_of_the_window() {
        let limits = Limits::new(100, 2, RATE_WINDOW);
        let start = Instant::now();
        let office = tenant("office");
        drop(limits.admit(&office, start).expect("first"));
        drop(limits.admit(&office, start).expect("second"));
        assert_eq!(
            limits
                .admit(&office, start + Duration::from_secs(15))
                .map(|_| ()),
            Err(Refusal::TooManyRequests {
                limit: 2,
                retry_after: Duration::from_secs(45)
            }),
            "every call counts, the ones already over included"
        );
        assert!(limits.admit(&office, start + RATE_WINDOW).is_ok());
    }

    #[test]
    fn a_refusal_at_capacity_does_not_spend_the_rate() {
        let limits = Limits::new(1, 2, RATE_WINDOW);
        let now = Instant::now();
        let office = tenant("office");
        let up = limits.admit(&office, now).expect("first");
        for _ in 0..5 {
            assert!(matches!(
                limits.admit(&office, now),
                Err(Refusal::AtCapacity { .. })
            ));
        }
        drop(up);
        assert!(limits.admit(&office, now).is_ok(), "only one was counted");
    }

    #[test]
    fn the_table_drains_to_nothing_once_every_call_is_over_and_its_window_has_ended() {
        let limits = Limits::new(10, 100, RATE_WINDOW);
        let start = Instant::now();
        let permits: Vec<Permit> = (0..20)
            .map(|index| {
                limits
                    .admit(&tenant(&format!("organisation-{index}")), start)
                    .expect("admitted")
            })
            .collect();
        assert_eq!(limits.tracked(), 20);
        // While a call is up its organisation is kept, however old its window.
        let later = start + RATE_WINDOW * 2;
        let probe = limits.admit(&tenant("probe"), later).expect("probe");
        assert_eq!(limits.tracked(), 21);
        drop(permits);
        drop(probe);
        assert_eq!(limits.up(&tenant("organisation-3")), 0);
        let last = limits
            .admit(&tenant("last"), later + RATE_WINDOW)
            .expect("last");
        assert_eq!(limits.tracked(), 1, "only the one asking now is left");
        drop(last);
    }
}
