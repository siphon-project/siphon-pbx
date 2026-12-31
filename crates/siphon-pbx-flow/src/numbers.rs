//! Reading a dialled number: the digits as they were dialled, the same number in E.164 where it
//! normalises, and what kind of destination it is.
//!
//! A phone sends the digits its user pressed, in the conventions of the country the organisation
//! works in: a national prefix for a number at home, an international prefix for one abroad, and
//! nothing at all for the extension down the corridor. An outbound flow branches on that, and the
//! leg it places has to carry whichever form the carrier expects, so both questions are answered
//! here, once, from the organisation's own dialling conventions.
//!
//! This module holds no routing policy. Which trunk a call takes, and who is allowed to place it,
//! are decisions the flow makes.

use serde::{Deserialize, Serialize};

/// The shortest and longest number an extension can have, matching the extension numbering rule.
/// Restated here because the flow engine cannot depend on the storage crate that owns extensions.
pub const EXTENSION_DIGITS: std::ops::RangeInclusive<usize> = 2..=6;

/// The longest extension number a plan allows when it does not say: the longest the numbering rule
/// permits, so a plan stored before the setting existed reads numbers exactly as it always did.
pub const DEFAULT_EXTENSION_DIGITS: usize = *EXTENSION_DIGITS.end();

fn default_extension_digits() -> usize {
    DEFAULT_EXTENSION_DIGITS
}

/// The shortest and longest E.164 number. ITU-T E.164 §6 caps a number at fifteen digits; below
/// three there is not enough for a country code and a subscriber.
const E164_DIGITS: std::ops::RangeInclusive<usize> = 3..=15;

/// Characters people write in a number that carry no meaning when it is dialled.
const SEPARATORS: [char; 5] = [' ', '-', '(', ')', '.'];

/// How an organisation's people dial: the country they are in, the prefixes that take a call out of
/// it, and the numbers that mean something special.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NumberPlan {
    /// The organisation's own country calling code, without a `+`.
    pub country_code: String,
    /// What is dialled before a number in the same country, empty in a country that has none.
    #[serde(default)]
    pub national_prefix: String,
    /// What is dialled before a number in another country.
    pub international_prefix: String,
    /// Numbers that reach the emergency services, exactly as they are dialled.
    #[serde(default)]
    pub emergency_numbers: Vec<String>,
    /// Prefixes of the national number that charge the caller a premium.
    #[serde(default)]
    pub premium_prefixes: Vec<String>,
    /// The digits in the organisation's longest extension number. A bare number up to this long is
    /// an extension, so a short number nobody owns is a wrong extension rather than a call out;
    /// anything longer is a number to dial.
    #[serde(default = "default_extension_digits")]
    pub extension_digits: usize,
}

/// What a plan is refused for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NumberPlanError {
    /// The country code is not one to three digits.
    #[error("{0:?} is not a country calling code: use one to three digits, without a +")]
    InvalidCountryCode(String),
    /// The national prefix holds something other than digits.
    #[error("{0:?} is not a national prefix: use digits, or leave it empty")]
    InvalidNationalPrefix(String),
    /// The international prefix is empty or holds something other than digits.
    #[error("{0:?} is not an international prefix: use digits")]
    InvalidInternationalPrefix(String),
    /// Both prefixes are the same string, so nothing could tell a call abroad from one at home.
    #[error(
        "the national and international prefixes are both {0:?}, so a number dialled with one cannot be told from the other"
    )]
    PrefixesAreTheSame(String),
    /// An emergency number holds something other than digits.
    #[error("{0:?} is not an emergency number: use digits")]
    InvalidEmergencyNumber(String),
    /// A premium prefix holds something other than digits.
    #[error("{0:?} is not a premium prefix: use digits")]
    InvalidPremiumPrefix(String),
    /// The longest extension number is outside what an extension can be.
    #[error("{0} is not a length for an extension number: use {min} to {max} digits", min = EXTENSION_DIGITS.start(), max = EXTENSION_DIGITS.end())]
    InvalidExtensionDigits(usize),
}

/// What kind of place a dialled number reaches. An outbound flow branches on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    /// The emergency services.
    Emergency,
    /// An extension of this organisation.
    Internal,
    /// A number in the organisation's own country.
    National,
    /// A number in another country.
    International,
    /// A number in the organisation's own country that charges the caller a premium.
    Premium,
    /// Anything else: a short code, a service number, or digits that are not a number at all.
    Other,
}

impl Destination {
    /// Every destination, in the order an outbound flow's ports list them.
    pub const ALL: [Destination; 6] = [
        Self::Emergency,
        Self::Internal,
        Self::National,
        Self::International,
        Self::Premium,
        Self::Other,
    ];

    /// The name of the destination, matching its JSON value and its port on a block.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Emergency => "emergency",
            Self::Internal => "internal",
            Self::National => "national",
            Self::International => "international",
            Self::Premium => "premium",
            Self::Other => "other",
        }
    }
}

impl std::fmt::Display for Destination {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A dialled number, read against a [`NumberPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialledNumber {
    /// The digits as they were dialled, with separators removed and any `+` kept.
    pub dialled: String,
    /// The same number in E.164, when the plan can normalise it.
    pub e164: Option<String>,
    /// What kind of place it reaches.
    pub destination: Destination,
}

/// The form a number goes out in, which is the carrier's choice rather than the caller's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "form", rename_all = "snake_case")]
pub enum NumberForm {
    /// `+` and the full international number.
    E164,
    /// As someone in the organisation's own country would dial it: the national prefix for a number
    /// at home, the international prefix for one abroad.
    NationalDialling,
    /// Exactly the digits the caller dialled.
    AsDialled,
    /// The dialled digits with a prefix removed, if they start with it, and another put in front.
    Digits {
        strip_prefix: String,
        prepend: String,
    },
}

impl NumberPlan {
    /// Whether the plan can be used. A plan that fails this is refused before it is stored.
    pub fn check(&self) -> Result<(), NumberPlanError> {
        if !(1..=3).contains(&self.country_code.len()) || !is_digits(&self.country_code) {
            return Err(NumberPlanError::InvalidCountryCode(
                self.country_code.clone(),
            ));
        }
        if !is_digits(&self.national_prefix) {
            return Err(NumberPlanError::InvalidNationalPrefix(
                self.national_prefix.clone(),
            ));
        }
        if self.international_prefix.is_empty() || !is_digits(&self.international_prefix) {
            return Err(NumberPlanError::InvalidInternationalPrefix(
                self.international_prefix.clone(),
            ));
        }
        if self.national_prefix == self.international_prefix {
            return Err(NumberPlanError::PrefixesAreTheSame(
                self.national_prefix.clone(),
            ));
        }
        for number in &self.emergency_numbers {
            if number.is_empty() || !is_digits(number) {
                return Err(NumberPlanError::InvalidEmergencyNumber(number.clone()));
            }
        }
        for prefix in &self.premium_prefixes {
            if prefix.is_empty() || !is_digits(prefix) {
                return Err(NumberPlanError::InvalidPremiumPrefix(prefix.clone()));
            }
        }
        if !EXTENSION_DIGITS.contains(&self.extension_digits) {
            return Err(NumberPlanError::InvalidExtensionDigits(
                self.extension_digits,
            ));
        }
        Ok(())
    }

    /// The digit counts a bare number can have and still be an extension of this organisation.
    fn internal_digits(&self) -> std::ops::RangeInclusive<usize> {
        *EXTENSION_DIGITS.start()..=self.extension_digits
    }
}

/// Read what the caller dialled against the organisation's plan.
///
/// The international prefix is read before the national one, because in most of the world the
/// national prefix is the start of the international one.
pub fn read(plan: &NumberPlan, dialled: &str) -> DialledNumber {
    let cleaned: String = dialled
        .chars()
        .filter(|character| !SEPARATORS.contains(character))
        .collect();
    let plus = cleaned.starts_with('+');
    let digits = cleaned.strip_prefix('+').unwrap_or(&cleaned);

    // Anything that is not a run of digits reaches nothing this module can name: a feature code, a
    // wrongly typed number, an empty dial.
    if digits.is_empty() || !is_digits(digits) {
        return DialledNumber {
            dialled: cleaned.clone(),
            e164: None,
            destination: Destination::Other,
        };
    }

    // The emergency services are reached by the number as dialled, never in E.164, and before any
    // prefix is read off: an emergency number is not a short national number.
    if !plus && plan.emergency_numbers.iter().any(|number| number == digits) {
        return DialledNumber {
            dialled: cleaned.clone(),
            e164: None,
            destination: Destination::Emergency,
        };
    }

    let international = if plus {
        Some(digits.to_owned())
    } else {
        international_form(plan, digits)
    };
    let e164 = international
        .filter(|number| E164_DIGITS.contains(&number.len()))
        .map(|number| format!("+{number}"));

    let destination = match e164.as_deref() {
        Some(number) => {
            let significant = number.trim_start_matches('+');
            match significant.strip_prefix(plan.country_code.as_str()) {
                Some(national) if starts_with_any(national, &plan.premium_prefixes) => {
                    Destination::Premium
                }
                Some(_) => Destination::National,
                None => Destination::International,
            }
        }
        // An extension is dialled bare: short, and not starting with the digit that takes a call
        // out of the building.
        None if !plus
            && plan.internal_digits().contains(&digits.len())
            && !digits.starts_with('0') =>
        {
            Destination::Internal
        }
        None => Destination::Other,
    };

    DialledNumber {
        dialled: cleaned,
        e164,
        destination,
    }
}

/// The number as it goes on the wire in `form`, or `None` when this number has no such form.
pub fn send_as(plan: &NumberPlan, number: &DialledNumber, form: &NumberForm) -> Option<String> {
    match form {
        NumberForm::E164 => number.e164.clone(),
        NumberForm::NationalDialling => {
            let e164 = number.e164.as_deref()?;
            national_form(plan, e164).or_else(|| {
                Some(format!(
                    "{}{}",
                    plan.international_prefix,
                    e164.trim_start_matches('+')
                ))
            })
        }
        NumberForm::AsDialled => Some(number.dialled.clone()),
        NumberForm::Digits {
            strip_prefix,
            prepend,
        } => Some(with_digits_replaced(&number.dialled, strip_prefix, prepend)),
    }
}

/// A number in E.164 as someone in the plan's own country says and dials it: the national prefix, then
/// the national significant number. Where the plan has no national prefix that is the national number
/// alone, which is how such a country dials one at home.
///
/// `None` for a number in another country (a person at home dials that one with the international prefix,
/// which is not how anyone *says* their own number), and for anything that is not E.164: `+` and three to
/// fifteen digits.
pub fn national_form(plan: &NumberPlan, e164: &str) -> Option<String> {
    let digits = e164.strip_prefix('+')?;
    if !E164_DIGITS.contains(&digits.len()) || !is_digits(digits) {
        return None;
    }
    // A checked plan always has a country code; one that somehow has none must not read every number in
    // the world as one at home.
    if plan.country_code.is_empty() {
        return None;
    }
    let national = digits.strip_prefix(plan.country_code.as_str())?;
    (!national.is_empty()).then(|| format!("{}{national}", plan.national_prefix))
}

impl NumberPlan {
    /// Whether `number` could reach the emergency services: as a phone of the organisation dials them, or the
    /// short number written nationally or internationally, with or without the country code.
    pub fn is_an_emergency_number(&self, number: &str) -> bool {
        let read = read(self, number);
        if read.destination == Destination::Emergency {
            return true;
        }
        let international = number
            .strip_prefix('+')
            .or_else(|| number.strip_prefix(self.international_prefix.as_str()));
        // Bare digits are only ever compared as dialled, above: an extension may end in the same ones.
        let at_home = international
            .or_else(|| read.e164.as_deref()?.strip_prefix('+'))
            .and_then(|digits| digits.strip_prefix(self.country_code.as_str()));
        self.emergency_numbers.iter().any(|known| {
            let known = Some(known.as_str());
            known == international || known == at_home
        })
    }
}

/// Why a number could not be written in the form a trunk asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unwritable {
    /// The form depends on knowing the organisation's country, and it has no dialling plan.
    NoDiallingPlan,
    /// The number has no such form, even with the plan: a short code has no E.164 form, say.
    NoSuchForm,
}

/// The number `dialled` as it goes on the wire in `form`, read against the organisation's plan when it
/// has one.
///
/// Without a plan, the forms that never needed one still work: the digits as dialled, the digits with a
/// prefix swapped, and E.164 for a number that was written with its `+`. Only a form that has to know the
/// organisation's country is refused, and it says that is why.
pub fn outgoing(
    plan: Option<&NumberPlan>,
    dialled: &str,
    form: &NumberForm,
) -> Result<String, Unwritable> {
    if let Some(plan) = plan {
        return send_as(plan, &read(plan, dialled), form).ok_or(Unwritable::NoSuchForm);
    }
    let number = read_without_a_plan(dialled);
    match form {
        NumberForm::E164 => number.e164.ok_or(Unwritable::NoDiallingPlan),
        NumberForm::NationalDialling => Err(Unwritable::NoDiallingPlan),
        NumberForm::AsDialled => Ok(number.dialled),
        NumberForm::Digits {
            strip_prefix,
            prepend,
        } => Ok(with_digits_replaced(&number.dialled, strip_prefix, prepend)),
    }
}

/// The number a call **delivered** (an inbound call's Request-URI user part) as it goes on the wire in
/// `form`.
///
/// Not [`outgoing`], which reads its number as a person in the organisation dialled it: a carrier that
/// delivers the full international number with its `+` left off has written no prefix a desk phone would,
/// so that reading finds no E.164 form, and a call routed in as one of our numbers could not be sent on.
/// The forms that need E.164 read the number with [`delivered_e164`], the one reading of a delivered
/// number; the forms that take the digits as they came get them as they came.
pub fn outgoing_delivered(
    plan: Option<&NumberPlan>,
    delivered: &str,
    form: &NumberForm,
) -> Result<String, Unwritable> {
    match form {
        NumberForm::AsDialled | NumberForm::Digits { .. } => outgoing(plan, delivered, form),
        NumberForm::E164 | NumberForm::NationalDialling => match delivered_e164(plan, delivered) {
            Some(e164) => outgoing(plan, &e164, form),
            None if plan.is_none() => Err(Unwritable::NoDiallingPlan),
            None => Err(Unwritable::NoSuchForm),
        },
    }
}

/// The number a dial out sends, in `form`, read the way the call's number was written.
///
/// On an inbound call (`delivered`) a carrier wrote it, often in full international form with its `+` left
/// off: the router already took it as one of our numbers under that reading, so the dial out has to read it
/// the same way ([`outgoing_delivered`]), or a call routed in could not be sent on. On an outbound call a
/// person dialled it, and their prefixes are what say which country it is in ([`outgoing`]).
pub fn outgoing_for_call(
    delivered: bool,
    plan: Option<&NumberPlan>,
    dialled: &str,
    form: &NumberForm,
) -> Result<String, Unwritable> {
    if delivered {
        outgoing_delivered(plan, dialled, form)
    } else {
        outgoing(plan, dialled, form)
    }
}

/// What can be said about a dialled number with no plan to read it against: nothing places it in a
/// country, so it reaches [`Destination::Other`], and it has an E.164 form only when it was written with
/// its `+`.
pub fn read_without_a_plan(dialled: &str) -> DialledNumber {
    let cleaned: String = dialled
        .chars()
        .filter(|character| !SEPARATORS.contains(character))
        .collect();
    let e164 = cleaned
        .strip_prefix('+')
        .filter(|digits| E164_DIGITS.contains(&digits.len()) && is_digits(digits))
        .map(|digits| format!("+{digits}"));
    DialledNumber {
        dialled: cleaned,
        e164,
        destination: Destination::Other,
    }
}

/// `dialled` with `strip_prefix` removed, if it starts with it, and `prepend` put in front.
fn with_digits_replaced(dialled: &str, strip_prefix: &str, prepend: &str) -> String {
    let rest = dialled.strip_prefix(strip_prefix).unwrap_or(dialled);
    format!("{prepend}{rest}")
}

/// A number **as a call delivered it** (a Request-URI's user part), in E.164 where that can be said
/// without guessing, or `None` where it cannot.
///
/// Not [`read`], which is about what a person in the organisation dialled: a plan with no national prefix
/// reads every long run of digits as a number at home, which is right for a desk phone and wrong for a
/// carrier that delivers the full international number with its `+` left off. So a prefix is believed
/// only where one is written:
///
///   * `+` and digits is E.164 already;
///   * the plan's international prefix, then digits, is the number after it;
///   * the plan's national prefix (where it has one), then digits, is a number in its own country;
///   * any other run of digits longer than an extension, not starting with `0`, is a full international
///     number with the `+` left off, which is how carriers commonly deliver one and the form the router
///     already matches a number's flow under;
///   * anything else (an extension, a short code, something that is not digits) has no E.164 form.
///
/// Separators are not stripped: a delivered number is digits or it is not a number.
pub fn delivered_e164(plan: Option<&NumberPlan>, delivered: &str) -> Option<String> {
    let e164 = |digits: &str| {
        (E164_DIGITS.contains(&digits.len()) && is_digits(digits)).then(|| format!("+{digits}"))
    };
    if let Some(digits) = delivered.strip_prefix('+') {
        return e164(digits);
    }
    if delivered.is_empty() || !is_digits(delivered) {
        return None;
    }
    if let Some(plan) = plan {
        if !plan.international_prefix.is_empty()
            && let Some(rest) = delivered.strip_prefix(plan.international_prefix.as_str())
        {
            return e164(rest);
        }
        if !plan.national_prefix.is_empty()
            && let Some(rest) = delivered.strip_prefix(plan.national_prefix.as_str())
        {
            return (!rest.is_empty())
                .then(|| format!("{}{rest}", plan.country_code))
                .and_then(|number| e164(&number));
        }
    }
    // No country calling code starts with 0, so a number that does is a national one whose prefix the plan
    // does not know, or none is set: nothing here says which country it is in.
    let longest_extension = plan.map_or(DEFAULT_EXTENSION_DIGITS, |plan| plan.extension_digits);
    if delivered.len() > longest_extension && !delivered.starts_with('0') {
        return e164(delivered);
    }
    None
}

/// A number the call delivered, in the forms a call is read in: E.164 where it reads as one without guessing
/// (see [`delivered_e164`]), otherwise as delivered, beside its national form where the plan places it at home.
///
/// The one reading of a delivered number, shared by everything that puts one in front of a person or a flow:
/// a flow's `caller.number` and `caller.national`, and a voice bot's brief for both the calling and the called
/// number. So a carrier that leaves the `+` off cannot have a number read one way in a flow and another way to
/// a bot. Nothing for an empty or absent number.
pub fn delivered_forms(
    plan: Option<&NumberPlan>,
    delivered: Option<&str>,
) -> (Option<String>, Option<String>) {
    let Some(delivered) = delivered.filter(|delivered| !delivered.is_empty()) else {
        return (None, None);
    };
    let number = delivered_e164(plan, delivered).unwrap_or_else(|| delivered.to_owned());
    let national = plan.and_then(|plan| national_form(plan, &number));
    (Some(number), national)
}

/// The dialled digits as an international number without its `+`, when a prefix says which country
/// they belong to. Nothing is returned for digits that carry no such claim.
fn international_form(plan: &NumberPlan, digits: &str) -> Option<String> {
    if !plan.international_prefix.is_empty()
        && let Some(rest) = digits.strip_prefix(plan.international_prefix.as_str())
    {
        return (!rest.is_empty()).then(|| rest.to_owned());
    }
    if plan.national_prefix.is_empty() {
        // Where nothing is dialled before a number at home, a number too long to be an extension is
        // one: that is what makes such a plan workable.
        return (digits.len() > plan.extension_digits)
            .then(|| format!("{}{digits}", plan.country_code));
    }
    let rest = digits.strip_prefix(plan.national_prefix.as_str())?;
    (!rest.is_empty()).then(|| format!("{}{rest}", plan.country_code))
}

/// Whether `number` starts with any of `prefixes`. An empty prefix matches nothing, so a plan that
/// slipped one through cannot make every number premium.
fn starts_with_any(number: &str, prefixes: &[String]) -> bool {
    prefixes
        .iter()
        .any(|prefix| !prefix.is_empty() && number.starts_with(prefix.as_str()))
}

/// Whether every character is an ASCII digit. An empty string holds no non-digit, so it passes.
fn is_digits(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A North American plan, using the documentation range for its numbers.
    fn nanp() -> NumberPlan {
        NumberPlan {
            country_code: "1".to_owned(),
            national_prefix: "1".to_owned(),
            international_prefix: "011".to_owned(),
            emergency_numbers: vec!["911".to_owned()],
            premium_prefixes: vec!["900".to_owned()],
            extension_digits: DEFAULT_EXTENSION_DIGITS,
        }
    }

    /// A continental plan. Country code 99 is reserved and assigned to no country.
    fn continental() -> NumberPlan {
        NumberPlan {
            country_code: "99".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned(), "911".to_owned()],
            premium_prefixes: vec!["90".to_owned()],
            extension_digits: DEFAULT_EXTENSION_DIGITS,
        }
    }

    /// A plan for a country that has no national prefix, where a number at home is dialled whole.
    fn no_national_prefix() -> NumberPlan {
        NumberPlan {
            country_code: "99".to_owned(),
            national_prefix: String::new(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: vec![],
            extension_digits: DEFAULT_EXTENSION_DIGITS,
        }
    }

    fn check(plan: &NumberPlan, table: &[(&str, Option<&str>, Destination)]) {
        for (dialled, e164, destination) in table {
            let number = read(plan, dialled);
            assert_eq!(
                (number.e164.as_deref(), number.destination),
                (*e164, *destination),
                "reading {dialled:?}"
            );
        }
    }

    #[test]
    fn a_continental_plan_reads_each_way_of_dialling() {
        check(
            &continental(),
            &[
                // Already in E.164.
                ("+99343555010", Some("+99343555010"), Destination::National),
                ("+15550100", Some("+15550100"), Destination::International),
                // The national prefix means a number at home.
                ("0343555010", Some("+99343555010"), Destination::National),
                // The international prefix means a number abroad, and it is read before the
                // national one, which it starts with.
                ("0015550100", Some("+15550100"), Destination::International),
                // An extension.
                ("201", None, Destination::Internal),
                ("2", None, Destination::Other),
                // The emergency services, which are not an E.164 number.
                ("112", None, Destination::Emergency),
                ("911", None, Destination::Emergency),
                // A premium number, at home and dialled either way.
                ("0905550100", Some("+99905550100"), Destination::Premium),
                ("+99905550100", Some("+99905550100"), Destination::Premium),
                // A premium prefix in another country is that country's business, not ours.
                (
                    "00499055501",
                    Some("+499055501"),
                    Destination::International,
                ),
            ],
        );
    }

    #[test]
    fn a_north_american_plan_reads_each_way_of_dialling() {
        check(
            &nanp(),
            &[
                ("+15550100", Some("+15550100"), Destination::National),
                ("15550100", Some("+15550100"), Destination::National),
                ("0115550100", Some("+5550100"), Destination::International),
                ("911", None, Destination::Emergency),
                ("9005550100", None, Destination::Other),
                ("19005550100", Some("+19005550100"), Destination::Premium),
                ("204", None, Destination::Internal),
            ],
        );
    }

    #[test]
    fn a_country_with_no_national_prefix_dials_a_number_at_home_whole() {
        check(
            &no_national_prefix(),
            &[
                ("343555010", Some("+99343555010"), Destination::National),
                ("0015550100", Some("+15550100"), Destination::International),
                ("201", None, Destination::Internal),
                ("112", None, Destination::Emergency),
            ],
        );
    }

    #[test]
    fn separators_are_not_part_of_the_number() {
        let number = read(&continental(), " (0343) 555-010 ");
        assert_eq!(number.dialled, "0343555010");
        assert_eq!(number.e164.as_deref(), Some("+99343555010"));
        assert_eq!(number.destination, Destination::National);
    }

    #[test]
    fn what_is_not_a_number_reaches_nowhere_in_particular() {
        let plan = continental();
        for dialled in ["", "+", "0", "00", " ", "*97", "#", "abc", "+99abc", "++9"] {
            let number = read(&plan, dialled);
            assert_eq!(
                (number.e164.as_deref(), number.destination),
                (None, Destination::Other),
                "reading {dialled:?}"
            );
        }
    }

    #[test]
    fn an_e164_number_is_three_to_fifteen_digits() {
        let plan = continental();
        assert_eq!(
            read(&plan, "+123456789012345").destination,
            Destination::International
        );
        assert_eq!(
            read(&plan, "+1234567890123456").destination,
            Destination::Other
        );
        assert_eq!(read(&plan, "+1234567890123456").e164, None);
        assert_eq!(read(&plan, "+99").destination, Destination::Other);
    }

    #[test]
    fn the_dialled_digits_are_kept_as_dialled() {
        let plan = continental();
        assert_eq!(read(&plan, "0343555010").dialled, "0343555010");
        assert_eq!(read(&plan, "+99343555010").dialled, "+99343555010");
        assert_eq!(read(&plan, "201").dialled, "201");
    }

    #[test]
    fn a_number_goes_out_in_the_form_the_carrier_asked_for() {
        let plan = continental();
        let home = read(&plan, "0343555010");
        let abroad = read(&plan, "0015550100");
        assert_eq!(
            send_as(&plan, &home, &NumberForm::E164).as_deref(),
            Some("+99343555010")
        );
        assert_eq!(
            send_as(&plan, &home, &NumberForm::NationalDialling).as_deref(),
            Some("0343555010")
        );
        assert_eq!(
            send_as(&plan, &abroad, &NumberForm::NationalDialling).as_deref(),
            Some("0015550100")
        );
        assert_eq!(
            send_as(&plan, &abroad, &NumberForm::E164).as_deref(),
            Some("+15550100")
        );
        assert_eq!(
            send_as(&plan, &home, &NumberForm::AsDialled).as_deref(),
            Some("0343555010")
        );
    }

    #[test]
    fn a_carrier_that_wants_its_own_prefixes_gets_them() {
        let plan = continental();
        let home = read(&plan, "0343555010");
        let form = NumberForm::Digits {
            strip_prefix: "0".to_owned(),
            prepend: "+99".to_owned(),
        };
        assert_eq!(
            send_as(&plan, &home, &form).as_deref(),
            Some("+99343555010")
        );
        // A prefix that is not there strips nothing.
        let already = read(&plan, "+99343555010");
        assert_eq!(
            send_as(&plan, &already, &form).as_deref(),
            Some("+99+99343555010")
        );
    }

    #[test]
    fn a_number_that_does_not_normalise_has_no_international_form() {
        let plan = continental();
        let emergency = read(&plan, "112");
        assert_eq!(send_as(&plan, &emergency, &NumberForm::E164), None);
        assert_eq!(
            send_as(&plan, &emergency, &NumberForm::NationalDialling),
            None
        );
        assert_eq!(
            send_as(&plan, &emergency, &NumberForm::AsDialled).as_deref(),
            Some("112")
        );
    }

    #[test]
    fn a_plan_is_checked_before_it_is_used() {
        assert_eq!(continental().check(), Ok(()));
        assert_eq!(nanp().check(), Ok(()));
        assert_eq!(no_national_prefix().check(), Ok(()));

        let bad_country = NumberPlan {
            country_code: "abcd".to_owned(),
            ..continental()
        };
        assert_eq!(
            bad_country.check(),
            Err(NumberPlanError::InvalidCountryCode("abcd".to_owned()))
        );
        let too_long = NumberPlan {
            country_code: "1234".to_owned(),
            ..continental()
        };
        assert_eq!(
            too_long.check(),
            Err(NumberPlanError::InvalidCountryCode("1234".to_owned()))
        );
        let bad_national = NumberPlan {
            national_prefix: "0x".to_owned(),
            ..continental()
        };
        assert_eq!(
            bad_national.check(),
            Err(NumberPlanError::InvalidNationalPrefix("0x".to_owned()))
        );
        let no_international = NumberPlan {
            international_prefix: String::new(),
            ..continental()
        };
        assert_eq!(
            no_international.check(),
            Err(NumberPlanError::InvalidInternationalPrefix(String::new()))
        );
        let same = NumberPlan {
            national_prefix: "00".to_owned(),
            ..continental()
        };
        assert_eq!(
            same.check(),
            Err(NumberPlanError::PrefixesAreTheSame("00".to_owned()))
        );
        let bad_emergency = NumberPlan {
            emergency_numbers: vec!["11x".to_owned()],
            ..continental()
        };
        assert_eq!(
            bad_emergency.check(),
            Err(NumberPlanError::InvalidEmergencyNumber("11x".to_owned()))
        );
        let bad_premium = NumberPlan {
            premium_prefixes: vec![String::new()],
            ..continental()
        };
        assert_eq!(
            bad_premium.check(),
            Err(NumberPlanError::InvalidPremiumPrefix(String::new()))
        );
    }

    #[test]
    fn every_destination_has_a_name_of_its_own() {
        let mut names: Vec<&str> = Destination::ALL.iter().map(|kind| kind.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Destination::ALL.len());
        assert_eq!(Destination::Premium.to_string(), "premium");
    }

    #[test]
    fn a_delivered_number_reads_to_e164_only_where_a_prefix_or_its_length_says_so() {
        let plan = continental();
        for (delivered, expected) in [
            // Already E.164.
            ("+995550100", Some("+995550100")),
            // The international prefix, then the number after it.
            ("0015550100123", Some("+15550100123")),
            // The national prefix, then a number in the plan's own country.
            ("05550100", Some("+995550100")),
            // A full international number delivered with its `+` left off, which no prefix claims.
            ("15550100123", Some("+15550100123")),
            // An extension and a short code have no E.164 form, and neither does something that is not a
            // number at all.
            ("202", None),
            ("1234", None),
            ("*72", None),
            ("+", None),
            ("", None),
            ("+1 555 0100", None),
        ] {
            assert_eq!(
                delivered_e164(Some(&plan), delivered).as_deref(),
                expected,
                "{delivered}"
            );
        }
    }

    #[test]
    fn a_plan_with_no_national_prefix_does_not_claim_a_delivered_international_number() {
        // The case `read` is right to handle the other way: a person dialling a long number at home in such a
        // plan means a national number, while a carrier delivering one has given the full international
        // number without its `+`.
        let plan = NumberPlan {
            national_prefix: String::new(),
            ..continental()
        };
        assert_eq!(
            delivered_e164(Some(&plan), "15550100123").as_deref(),
            Some("+15550100123")
        );
        // The control: `read` takes the same digits as a number at home, which is why this is a separate
        // function rather than a call to it.
        assert_eq!(
            read(&plan, "15550100123").e164.as_deref(),
            Some("+9915550100123")
        );
        // And without a plan the length rule alone still applies.
        assert_eq!(
            delivered_e164(None, "15550100123").as_deref(),
            Some("+15550100123")
        );
        // A national number whose prefix no plan names says nothing about its country.
        assert_eq!(delivered_e164(None, "05550100"), None);
    }

    #[test]
    fn a_delivered_international_number_without_its_plus_goes_out_in_e164_and_national_form() {
        let plan = continental();
        // The number a carrier delivers with its `+` left off, to a number in the plan's own country.
        let delivered = "995550100";
        assert_eq!(
            outgoing_delivered(Some(&plan), delivered, &NumberForm::E164),
            Ok("+995550100".to_owned())
        );
        assert_eq!(
            outgoing_delivered(Some(&plan), delivered, &NumberForm::NationalDialling),
            Ok("05550100".to_owned())
        );
        // The control: the same digits read as dialled at a desk phone carry no prefix, so they have no E.164
        // form. That is the reading an inbound call's number must not be given.
        assert_eq!(
            outgoing(Some(&plan), delivered, &NumberForm::E164),
            Err(Unwritable::NoSuchForm)
        );
    }

    #[test]
    fn a_delivered_number_keeps_its_digits_in_the_forms_that_take_them_as_they_came() {
        let plan = continental();
        assert_eq!(
            outgoing_delivered(Some(&plan), "995550100", &NumberForm::AsDialled),
            Ok("995550100".to_owned())
        );
        assert_eq!(
            outgoing_delivered(
                Some(&plan),
                "995550100",
                &NumberForm::Digits {
                    strip_prefix: "99".to_owned(),
                    prepend: "0".to_owned(),
                }
            ),
            Ok("05550100".to_owned())
        );
    }

    #[test]
    fn a_delivered_number_with_no_e164_reading_is_refused_rather_than_guessed() {
        let plan = no_national_prefix();
        // `read` would place a long number starting with 0 at home in this plan; a carrier's `0` names no
        // country, so the delivered reading has nothing to send in E.164.
        assert_eq!(
            outgoing_delivered(Some(&plan), "05550100123", &NumberForm::E164),
            Err(Unwritable::NoSuchForm)
        );
        // A short code has no E.164 form either way.
        assert_eq!(
            outgoing_delivered(Some(&plan), "202", &NumberForm::E164),
            Err(Unwritable::NoSuchForm)
        );
        // Without a plan the national form cannot be written, and the reason says why.
        assert_eq!(
            outgoing_delivered(None, "995550100", &NumberForm::NationalDialling),
            Err(Unwritable::NoDiallingPlan)
        );
        // The positive control without a plan: the length rule still gives E.164.
        assert_eq!(
            outgoing_delivered(None, "995550100", &NumberForm::E164),
            Ok("+995550100".to_owned())
        );
    }

    #[test]
    fn a_destination_serialises_as_its_name() {
        let json = serde_json::to_string(&Destination::International).expect("serialize");
        assert_eq!(json, "\"international\"");
        let back: Destination = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, Destination::International);
    }

    #[test]
    fn without_a_plan_the_forms_that_never_needed_one_still_write_the_number() {
        let digits = NumberForm::Digits {
            strip_prefix: "0".to_owned(),
            prepend: "99".to_owned(),
        };
        for (dialled, form, expected) in [
            ("15550188", NumberForm::AsDialled, "15550188"),
            ("0555 010 188", NumberForm::AsDialled, "0555010188"),
            ("0555010188", digits, "99555010188"),
            ("+15550188", NumberForm::E164, "+15550188"),
        ] {
            assert_eq!(
                outgoing(None, dialled, &form),
                Ok(expected.to_owned()),
                "{dialled:?} as {form:?}"
            );
        }
    }

    #[test]
    fn without_a_plan_a_form_that_needs_the_country_says_the_plan_is_what_is_missing() {
        for (dialled, form) in [
            ("15550188", NumberForm::E164),
            ("0555010188", NumberForm::E164),
            ("+15550188", NumberForm::NationalDialling),
        ] {
            assert_eq!(
                outgoing(None, dialled, &form),
                Err(Unwritable::NoDiallingPlan),
                "{dialled:?} as {form:?}"
            );
        }
        // The positive control: the same numbers in the same forms, once the plan is there.
        assert_eq!(
            outgoing(Some(&continental()), "0555010188", &NumberForm::E164),
            Ok("+99555010188".to_owned())
        );
        assert_eq!(
            outgoing(
                Some(&continental()),
                "+15550188",
                &NumberForm::NationalDialling
            ),
            Ok("0015550188".to_owned())
        );
    }

    #[test]
    fn with_a_plan_a_number_that_has_no_such_form_is_not_blamed_on_the_plan() {
        // An extension has no E.164 form whatever the plan says.
        assert_eq!(
            outgoing(Some(&continental()), "201", &NumberForm::E164),
            Err(Unwritable::NoSuchForm)
        );
    }

    #[test]
    fn with_a_plan_outgoing_writes_what_send_as_writes() {
        let plan = continental();
        for dialled in ["0343555010", "0015550100", "+15550100", "201"] {
            for form in [
                NumberForm::E164,
                NumberForm::NationalDialling,
                NumberForm::AsDialled,
            ] {
                assert_eq!(
                    outgoing(Some(&plan), dialled, &form).ok(),
                    send_as(&plan, &read(&plan, dialled), &form),
                    "{dialled:?} as {form:?}"
                );
            }
        }
    }

    #[test]
    fn a_number_at_home_has_a_national_form_with_the_national_prefix() {
        assert_eq!(
            national_form(&continental(), "+995550100").as_deref(),
            Some("05550100")
        );
        assert_eq!(
            national_form(&nanp(), "+15550142").as_deref(),
            Some("15550142")
        );
    }

    #[test]
    fn a_number_in_another_country_has_no_national_form() {
        let plan = continental();
        for abroad in ["+15550142", "+15550100", "+15550199"] {
            assert_eq!(national_form(&plan, abroad), None, "{abroad:?}");
        }
        // The positive control: a number at home, under the same plan.
        assert_eq!(
            national_form(&plan, "+995550142").as_deref(),
            Some("05550142")
        );
    }

    #[test]
    fn where_the_plan_has_no_national_prefix_the_national_form_is_the_number_dialled_whole() {
        let plan = no_national_prefix();
        assert_eq!(
            national_form(&plan, "+995550100").as_deref(),
            Some("5550100")
        );
        // And a number abroad still has none.
        assert_eq!(national_form(&plan, "+15550100"), None);
    }

    #[test]
    fn a_number_that_is_not_e164_has_no_national_form() {
        let plan = continental();
        for not_e164 in [
            "05550100",
            "995550100",
            "202",
            "+99555o100",
            "+99 5550100",
            "+",
            "+99",
            "+9955501001234567",
            "",
        ] {
            assert_eq!(national_form(&plan, not_e164), None, "{not_e164:?}");
        }
        // The positive control: the same number written in E.164.
        assert_eq!(
            national_form(&plan, "+995550100").as_deref(),
            Some("05550100")
        );
    }

    #[test]
    fn a_plan_stored_without_an_extension_length_reads_numbers_as_it_always_did() {
        let stored = r#"{"country_code":"99","national_prefix":"0","international_prefix":"00"}"#;
        let plan: NumberPlan = serde_json::from_str(stored).expect("an older plan still parses");
        assert_eq!(plan.extension_digits, 6);
        assert_eq!(read(&plan, "250").destination, Destination::Internal);
        assert_eq!(read(&plan, "123456").destination, Destination::Internal);
    }

    #[test]
    fn a_four_digit_number_is_an_extension_only_while_the_plan_allows_extensions_that_long() {
        let long = continental();
        assert_eq!(read(&long, "4567").destination, Destination::Internal);
        let short = NumberPlan {
            extension_digits: 3,
            ..continental()
        };
        assert_eq!(read(&short, "4567").destination, Destination::Other);
        // The control: a three-digit number is still an extension under the short plan.
        assert_eq!(read(&short, "456").destination, Destination::Internal);
    }

    #[test]
    fn a_short_plan_reads_a_number_too_long_for_an_extension_as_a_number_at_home() {
        let plan = NumberPlan {
            national_prefix: String::new(),
            extension_digits: 3,
            ..continental()
        };
        let number = read(&plan, "4567");
        assert_eq!(number.e164.as_deref(), Some("+994567"));
        assert_eq!(number.destination, Destination::National);
        // The control: at the default length the same digits are an extension.
        let default_plan = NumberPlan {
            national_prefix: String::new(),
            ..continental()
        };
        assert_eq!(
            read(&default_plan, "4567").destination,
            Destination::Internal
        );
    }

    #[test]
    fn an_emergency_number_stays_an_emergency_under_any_extension_length() {
        let plan = NumberPlan {
            extension_digits: 3,
            ..continental()
        };
        assert_eq!(read(&plan, "112").destination, Destination::Emergency);
    }

    #[test]
    fn a_delivered_number_longer_than_the_plans_extensions_reads_as_international() {
        let plan = NumberPlan {
            extension_digits: 3,
            ..continental()
        };
        assert_eq!(
            delivered_e164(Some(&plan), "15550").as_deref(),
            Some("+15550")
        );
        // The control: at the default length the same digits are too short to be a number.
        assert_eq!(delivered_e164(Some(&continental()), "15550"), None);
    }

    #[test]
    fn an_extension_length_outside_the_numbering_rule_is_refused() {
        for digits in [0, 1, 7, 12] {
            let plan = NumberPlan {
                extension_digits: digits,
                ..continental()
            };
            assert_eq!(
                plan.check(),
                Err(NumberPlanError::InvalidExtensionDigits(digits)),
                "{digits}"
            );
        }
        for digits in 2..=6 {
            let plan = NumberPlan {
                extension_digits: digits,
                ..continental()
            };
            assert_eq!(plan.check(), Ok(()), "{digits}");
        }
    }

    #[test]
    fn a_plan_with_no_country_code_places_no_number_at_home() {
        let plan = NumberPlan {
            country_code: String::new(),
            ..continental()
        };
        assert_eq!(national_form(&plan, "+995550100"), None);
        // The control: the same number under the plan with its country code.
        assert_eq!(
            national_form(&continental(), "+995550100").as_deref(),
            Some("05550100")
        );
    }

    #[test]
    fn the_national_form_is_what_a_carrier_asking_for_national_dialling_is_sent_for_a_number_at_home()
     {
        let plan = continental();
        let home = read(&plan, "0343555010");
        assert_eq!(
            national_form(&plan, home.e164.as_deref().expect("e164")),
            send_as(&plan, &home, &NumberForm::NationalDialling)
        );
    }
}
