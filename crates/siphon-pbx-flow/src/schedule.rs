//! Time schedules: opening hours per weekday plus holidays, evaluated in the schedule's own zone.
//!
//! A schedule answers one question for an instant: is it inside hours, outside hours, or a holiday.
//! A holiday runs from its first local date to its last, and covers each of those days whole or only
//! between two clock times. It wins over opening hours while it covers the instant, so a half-day
//! holiday leaves the rest of the day to the opening hours. Opening hours are weekly rules with a
//! start and an end in local wall-clock time. A rule ends on the day it starts, at `24:00` at the
//! latest, so a night shift is two rules: one to `24:00` and one from `00:00` on the following day.
//!
//! A schedule can be overridden by hand (a "we are closed today" switch). The override either stays
//! until someone clears it, or lapses by itself at the schedule's next natural change, so a manual
//! close in the morning does not keep the office closed tomorrow.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

/// How far ahead [`Schedule::next_change_after`] looks before concluding a schedule never changes.
/// A year plus a week covers an annual holiday and a full weekly cycle after it.
const NEXT_CHANGE_HORIZON_DAYS: u32 = 373;

/// Minutes in a day; `24:00` is only valid as the end of a rule.
const MINUTES_PER_DAY: u16 = 24 * 60;

/// Errors from building or parsing a schedule.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleError {
    /// The time zone is not a known IANA zone name.
    #[error("unknown time zone {0:?}")]
    UnknownTimeZone(String),
    /// A clock time is not `HH:MM` within `00:00`-`24:00`.
    #[error("invalid clock time {0:?}: expected HH:MM between 00:00 and 24:00")]
    InvalidClockTime(String),
    /// A weekly rule names no days.
    #[error("a weekly rule must apply to at least one day")]
    NoDays,
    /// A weekly rule's end is not after its start. That includes a start of `24:00`, which nothing
    /// can end after.
    #[error(
        "a weekly rule ends on the day it starts, so it cannot run from {start} to {end}: 24:00 is the end of the day, and a night shift is two rules, the second from 00:00"
    )]
    EndNotAfterStart { start: ClockTime, end: ClockTime },
    /// A one-off holiday's last day is before its first.
    #[error(
        "a holiday cannot run from {from} to {to}: its last day is before its first, and only an annual holiday runs across New Year"
    )]
    HolidayEndsBeforeItStarts { from: Date, to: Date },
    /// A one-off holiday covers more days than a leap year has.
    #[error("a holiday cannot run from {from} to {to}: that is more than 366 days")]
    HolidayTooLong { from: Date, to: Date },
    /// An annual holiday's last day is a year or more after its first.
    #[error(
        "an annual holiday cannot run from {from} to {to}: repeated every year, it must be shorter than a year"
    )]
    AnnualHolidayTooLong { from: Date, to: Date },
    /// An annual holiday, taken by month and day, leaves no day of the year out.
    #[error(
        "an annual holiday cannot run from {from} to {to}: repeated every year, it would cover every day of the year"
    )]
    AnnualHolidayCoversTheYear { from: Date, to: Date },
    /// A holiday's hours do not end after they start.
    #[error(
        "a holiday's hours end on each of its days after they start, so they cannot run from {start} to {end}: 24:00 is the end of the day"
    )]
    HolidayHoursEndNotAfterStart { start: ClockTime, end: ClockTime },
}

/// What a schedule says about an instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleOutcome {
    /// Inside opening hours.
    Inside,
    /// Outside opening hours.
    Outside,
    /// A holiday covers the instant.
    Holiday,
}

impl fmt::Display for ScheduleOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Inside => "inside hours",
            Self::Outside => "outside hours",
            Self::Holiday => "holiday",
        })
    }
}

/// A day of the week, serialized as `"mon"` .. `"sun"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Day {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Day {
    fn index(self) -> usize {
        self as usize
    }

    fn short_name(self) -> &'static str {
        match self {
            Day::Mon => "Mon",
            Day::Tue => "Tue",
            Day::Wed => "Wed",
            Day::Thu => "Thu",
            Day::Fri => "Fri",
            Day::Sat => "Sat",
            Day::Sun => "Sun",
        }
    }
}

impl From<Weekday> for Day {
    fn from(weekday: Weekday) -> Self {
        match weekday {
            Weekday::Monday => Day::Mon,
            Weekday::Tuesday => Day::Tue,
            Weekday::Wednesday => Day::Wed,
            Weekday::Thursday => Day::Thu,
            Weekday::Friday => Day::Fri,
            Weekday::Saturday => Day::Sat,
            Weekday::Sunday => Day::Sun,
        }
    }
}

/// A local wall-clock time with minute precision, serialized as `"HH:MM"`. `"24:00"` is accepted so
/// a rule can run to the end of the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ClockTime {
    minute_of_day: u16,
}

impl ClockTime {
    /// A clock time from hours and minutes; `24:00` is allowed, anything later is not.
    pub fn new(hour: u16, minute: u16) -> Result<Self, ScheduleError> {
        let minute_of_day = hour * 60 + minute;
        if minute >= 60 || minute_of_day > MINUTES_PER_DAY {
            return Err(ScheduleError::InvalidClockTime(format!(
                "{hour:02}:{minute:02}"
            )));
        }
        Ok(Self { minute_of_day })
    }

    /// Minutes since local midnight, `0..=1440`.
    pub fn minute_of_day(self) -> u16 {
        self.minute_of_day
    }
}

impl std::str::FromStr for ClockTime {
    type Err = ScheduleError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || ScheduleError::InvalidClockTime(text.to_owned());
        let (hour, minute) = text.split_once(':').ok_or_else(invalid)?;
        if hour.len() != 2 || minute.len() != 2 {
            return Err(invalid());
        }
        let hour: u16 = hour.parse().map_err(|_| invalid())?;
        let minute: u16 = minute.parse().map_err(|_| invalid())?;
        Self::new(hour, minute).map_err(|_| invalid())
    }
}

impl TryFrom<String> for ClockTime {
    type Error = ScheduleError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<ClockTime> for String {
    fn from(time: ClockTime) -> Self {
        time.to_string()
    }
}

impl fmt::Display for ClockTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:02}:{:02}",
            self.minute_of_day / 60,
            self.minute_of_day % 60
        )
    }
}

/// Opening hours on some days of the week, ending later on the day they start. The end is exclusive,
/// and `24:00` runs to the end of the day. A night shift is two rules: Fri `22:00`-`24:00` and Sat
/// `00:00`-`06:00`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WeeklyRuleSpec", into = "WeeklyRuleSpec")]
pub struct WeeklyRule {
    days: Vec<Day>,
    start: ClockTime,
    end: ClockTime,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WeeklyRuleSpec {
    days: Vec<Day>,
    start: ClockTime,
    end: ClockTime,
}

impl WeeklyRule {
    /// A rule for `days` from `start` to a later `end` on the same day.
    pub fn new(days: Vec<Day>, start: ClockTime, end: ClockTime) -> Result<Self, ScheduleError> {
        if days.is_empty() {
            return Err(ScheduleError::NoDays);
        }
        if end <= start {
            return Err(ScheduleError::EndNotAfterStart { start, end });
        }
        let mut days = days;
        days.sort();
        days.dedup();
        Ok(Self { days, start, end })
    }

    /// Whether this rule covers local `minute` on `day`.
    fn covers(&self, day: Day, minute: u16) -> bool {
        self.days.contains(&day)
            && minute >= self.start.minute_of_day()
            && minute < self.end.minute_of_day()
    }

    /// `"Mon–Fri 08:30–17:30"`: consecutive days collapse into a range.
    pub fn describe(&self) -> String {
        let mut groups: Vec<(Day, Day)> = Vec::new();
        for &day in &self.days {
            match groups.last_mut() {
                Some((_, last)) if last.index() + 1 == day.index() => *last = day,
                _ => groups.push((day, day)),
            }
        }
        let days = groups
            .iter()
            .map(|&(first, last)| {
                if first == last {
                    first.short_name().to_owned()
                } else {
                    format!("{}–{}", first.short_name(), last.short_name())
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{days} {}–{}", self.start, self.end)
    }
}

impl TryFrom<WeeklyRuleSpec> for WeeklyRule {
    type Error = ScheduleError;

    fn try_from(spec: WeeklyRuleSpec) -> Result<Self, Self::Error> {
        Self::new(spec.days, spec.start, spec.end)
    }
}

impl From<WeeklyRule> for WeeklyRuleSpec {
    fn from(rule: WeeklyRule) -> Self {
        Self {
            days: rule.days,
            start: rule.start,
            end: rule.end,
        }
    }
}

/// The part of each of its days a holiday covers, in local wall-clock time. The end is exclusive and
/// after the start, and `24:00` runs to the end of the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HolidayHours {
    pub start: ClockTime,
    pub end: ClockTime,
}

/// A holiday from its first day to its last, both included, covering each of them whole or only its
/// `hours`. An `annual` holiday matches by month and day every year, whatever the years of its dates,
/// and runs across New Year when its last day's month and day come before its first's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "HolidaySpec", into = "HolidaySpec")]
pub struct Holiday {
    pub name: String,
    from: Date,
    to: Date,
    hours: Option<HolidayHours>,
    annual: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HolidaySpec {
    name: String,
    from: Date,
    to: Date,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hours: Option<HolidayHours>,
    #[serde(default)]
    annual: bool,
}

/// The most days a one-off holiday may cover: a leap year's.
const MAX_HOLIDAY_DAYS: i64 = 366;

/// The first day of a year without 29 February, to walk an annual holiday through a whole year.
const FIRST_DAY_OF_A_COMMON_YEAR: Date = jiff::civil::date(2001, 1, 1);

impl Holiday {
    /// A holiday from `from` to `to`, whole days or only `hours` of each. A one-off holiday ends on or
    /// after the day it starts and covers at most 366 days; an annual one may run across New Year, but
    /// is shorter than a year and does not cover the whole year.
    pub fn new(
        name: String,
        from: Date,
        to: Date,
        hours: Option<HolidayHours>,
        annual: bool,
    ) -> Result<Self, ScheduleError> {
        let holiday = Self {
            name,
            from,
            to,
            hours,
            annual,
        };
        if annual {
            if holiday.lasts_a_year_or_more() {
                return Err(ScheduleError::AnnualHolidayTooLong { from, to });
            }
            if holiday.covers_every_day_of_a_year() {
                return Err(ScheduleError::AnnualHolidayCoversTheYear { from, to });
            }
        } else if to < from {
            return Err(ScheduleError::HolidayEndsBeforeItStarts { from, to });
        } else if from.duration_until(to).as_hours() / 24 + 1 > MAX_HOLIDAY_DAYS {
            return Err(ScheduleError::HolidayTooLong { from, to });
        }
        if let Some(HolidayHours { start, end }) = hours.filter(|hours| hours.end <= hours.start) {
            return Err(ScheduleError::HolidayHoursEndNotAfterStart { start, end });
        }
        Ok(holiday)
    }

    /// Whether the last day is on or after the first day's month and day a year later. A year after
    /// 29 February is 28 February, since adding a year keeps to the last day of a shorter month. Only
    /// a first day in 9999 has no year after it, and no last day can come that late.
    fn lasts_a_year_or_more(&self) -> bool {
        self.from
            .checked_add(jiff::Span::new().years(1))
            .is_ok_and(|a_year_later| self.to >= a_year_later)
    }

    /// Whether `date` is one of the holiday's days, whatever its hours.
    fn covers_date(&self, date: Date) -> bool {
        if !self.annual {
            return (self.from..=self.to).contains(&date);
        }
        let day = (date.month(), date.day());
        let first = (self.from.month(), self.from.day());
        let last = (self.to.month(), self.to.day());
        if first <= last {
            (first..=last).contains(&day)
        } else {
            // Across New Year.
            day >= first || day <= last
        }
    }

    /// Whether the holiday covers local `minute` on `date`.
    fn covers(&self, date: Date, minute: u16) -> bool {
        self.covers_date(date)
            && self.hours.is_none_or(|hours| {
                (hours.start.minute_of_day()..hours.end.minute_of_day()).contains(&minute)
            })
    }

    /// Whether every day of a year without 29 February is one of the holiday's days. An annual holiday
    /// that leaves out only 29 February still covers three years in four whole.
    fn covers_every_day_of_a_year(&self) -> bool {
        let mut date = FIRST_DAY_OF_A_COMMON_YEAR;
        while self.covers_date(date) {
            match date.tomorrow() {
                Ok(next) if next.year() == date.year() => date = next,
                _ => return true,
            }
        }
        false
    }
}

impl TryFrom<HolidaySpec> for Holiday {
    type Error = ScheduleError;

    fn try_from(spec: HolidaySpec) -> Result<Self, Self::Error> {
        Self::new(spec.name, spec.from, spec.to, spec.hours, spec.annual)
    }
}

impl From<Holiday> for HolidaySpec {
    fn from(holiday: Holiday) -> Self {
        Self {
            name: holiday.name,
            from: holiday.from,
            to: holiday.to,
            hours: holiday.hours,
            annual: holiday.annual,
        }
    }
}

/// An IANA time zone name, checked against the bundled zone database when parsed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ZoneName {
    name: String,
    zone: TimeZone,
}

impl ZoneName {
    /// Look a zone up by its IANA name (`"Europe/Amsterdam"`).
    pub fn new(name: &str) -> Result<Self, ScheduleError> {
        let zone =
            TimeZone::get(name).map_err(|_| ScheduleError::UnknownTimeZone(name.to_owned()))?;
        Ok(Self {
            name: name.to_owned(),
            zone,
        })
    }

    /// The IANA name.
    pub fn as_str(&self) -> &str {
        &self.name
    }

    /// The instant a local wall-clock time in this zone stands for. A time skipped by a daylight
    /// saving change counts from after the change; a time that happens twice is the first one.
    pub fn instant(&self, local: DateTime) -> Result<Timestamp, jiff::Error> {
        Ok(local.to_zoned(self.zone.clone())?.timestamp())
    }
}

impl PartialEq for ZoneName {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for ZoneName {}

impl TryFrom<String> for ZoneName {
    type Error = ScheduleError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(&name)
    }
}

impl From<ZoneName> for String {
    fn from(zone: ZoneName) -> Self {
        zone.name
    }
}

/// Opening hours and holidays in one time zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub name: String,
    pub time_zone: ZoneName,
    #[serde(default)]
    pub weekly: Vec<WeeklyRule>,
    #[serde(default)]
    pub holidays: Vec<Holiday>,
}

/// Why a schedule produced its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Matched {
    /// This holiday covers the local time.
    Holiday { name: String },
    /// This weekly rule (by index into [`Schedule::weekly`]) covers the local time.
    Rule { index: usize },
    /// No rule covers the local time.
    NoRule,
    /// A manual override forced the outcome.
    Forced { reset: OverrideReset },
}

/// The result of evaluating a schedule at an instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub outcome: ScheduleOutcome,
    /// The instant in the schedule's local wall-clock time.
    pub local: DateTime,
    pub matched: Matched,
}

impl Schedule {
    /// What the schedule says at `at`, ignoring any override.
    pub fn evaluate(&self, at: Timestamp) -> Evaluation {
        let local = at.to_zoned(self.time_zone.zone.clone()).datetime();
        let date = local.date();
        let minute = u16::try_from(local.hour()).unwrap_or(0) * 60
            + u16::try_from(local.minute()).unwrap_or(0);
        if let Some(holiday) = self
            .holidays
            .iter()
            .find(|holiday| holiday.covers(date, minute))
        {
            return Evaluation {
                outcome: ScheduleOutcome::Holiday,
                local,
                matched: Matched::Holiday {
                    name: holiday.name.clone(),
                },
            };
        }
        let day = Day::from(date.weekday());
        match self.weekly.iter().position(|rule| rule.covers(day, minute)) {
            Some(index) => Evaluation {
                outcome: ScheduleOutcome::Inside,
                local,
                matched: Matched::Rule { index },
            },
            None => Evaluation {
                outcome: ScheduleOutcome::Outside,
                local,
                matched: Matched::NoRule,
            },
        }
    }

    /// The first instant after `after` at which the outcome differs from the outcome at `after`, or
    /// `None` if it does not change within about a year.
    pub fn next_change_after(&self, after: Timestamp) -> Option<Timestamp> {
        let current = self.evaluate(after).outcome;
        let weekly_boundaries: Vec<u16> = std::iter::once(0)
            .chain(
                self.weekly
                    .iter()
                    .flat_map(|rule| [rule.start.minute_of_day(), rule.end.minute_of_day()]),
            )
            .collect();

        let mut date = after.to_zoned(self.time_zone.zone.clone()).date();
        for _ in 0..=NEXT_CHANGE_HORIZON_DAYS {
            // A holiday's hours change the outcome only on its own days. The edges of its range are
            // midnights, which are boundaries already.
            let mut boundaries: Vec<u16> = weekly_boundaries
                .iter()
                .copied()
                .chain(
                    self.holidays
                        .iter()
                        .filter(|holiday| holiday.covers_date(date))
                        .filter_map(|holiday| holiday.hours)
                        .flat_map(|hours| [hours.start.minute_of_day(), hours.end.minute_of_day()]),
                )
                .filter(|&minute| minute < MINUTES_PER_DAY)
                .collect();
            boundaries.sort_unstable();
            boundaries.dedup();
            for &minute in &boundaries {
                let Ok(hour) = i8::try_from(minute / 60) else {
                    continue;
                };
                let Ok(minute) = i8::try_from(minute % 60) else {
                    continue;
                };
                let Ok(candidate) = date
                    .at(hour, minute, 0, 0)
                    .to_zoned(self.time_zone.zone.clone())
                else {
                    continue;
                };
                let candidate = candidate.timestamp();
                if candidate > after && self.evaluate(candidate).outcome != current {
                    return Some(candidate);
                }
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    /// Whether a manual override still decides the outcome at `at`. One that lasts until the next change
    /// stops at the hours' first change after it was set, and never if they do not change; a manual one
    /// holds until it is cleared.
    pub fn override_applies(&self, override_state: &ScheduleOverride, at: Timestamp) -> bool {
        match override_state.reset {
            OverrideReset::Manual => true,
            OverrideReset::NextChange => self
                .next_change_after(override_state.set_at)
                .is_none_or(|change| at < change),
        }
    }

    /// What the schedule says at `at` once a manual override, if any, is taken into account.
    pub fn effective(
        &self,
        at: Timestamp,
        override_state: Option<&ScheduleOverride>,
    ) -> Evaluation {
        let natural = self.evaluate(at);
        let Some(override_state) = override_state else {
            return natural;
        };
        if self.override_applies(override_state, at) {
            Evaluation {
                outcome: override_state.forced,
                local: natural.local,
                matched: Matched::Forced {
                    reset: override_state.reset,
                },
            }
        } else {
            natural
        }
    }

    /// A one-line explanation of an evaluation, for traces: `"Tue 17:28 · Mon–Fri 08:30–17:30"`.
    pub fn explain(&self, evaluation: &Evaluation) -> String {
        let day = Day::from(evaluation.local.date().weekday()).short_name();
        let local = format!(
            "{day} {:02}:{:02}",
            evaluation.local.hour(),
            evaluation.local.minute()
        );
        match &evaluation.matched {
            Matched::Holiday { name } => format!("{local} · holiday: {name}"),
            Matched::Rule { index } => match self.weekly.get(*index) {
                Some(rule) => format!("{local} · within {}", rule.describe()),
                None => local,
            },
            Matched::NoRule => format!("{local} · outside every opening rule"),
            Matched::Forced { reset } => match reset {
                OverrideReset::Manual => format!("{local} · forced until cleared"),
                OverrideReset::NextChange => {
                    format!("{local} · forced until the schedule next changes")
                }
            },
        }
    }
}

/// When a manual schedule override stops applying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverrideReset {
    /// Until someone clears it.
    Manual,
    /// Until the schedule's next natural change after the override was set.
    NextChange,
}

/// A manual override of a schedule: force an outcome from `set_at` until it resets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleOverride {
    pub forced: ScheduleOutcome,
    pub set_at: Timestamp,
    pub reset: OverrideReset,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("timestamp")
    }

    fn time(text: &str) -> ClockTime {
        text.parse().expect("clock time")
    }

    fn date(text: &str) -> Date {
        text.parse().expect("date")
    }

    fn hours(start: &str, end: &str) -> Option<HolidayHours> {
        Some(HolidayHours {
            start: time(start),
            end: time(end),
        })
    }

    fn holiday(
        name: &str,
        from: &str,
        to: &str,
        hours: Option<HolidayHours>,
        annual: bool,
    ) -> Holiday {
        Holiday::new(name.to_owned(), date(from), date(to), hours, annual).expect("holiday")
    }

    fn office_hours() -> Schedule {
        Schedule {
            name: "Office hours".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
            weekly: vec![
                WeeklyRule::new(
                    vec![Day::Mon, Day::Tue, Day::Wed, Day::Thu, Day::Fri],
                    time("08:30"),
                    time("17:30"),
                )
                .expect("rule"),
            ],
            holidays: vec![
                holiday("Christmas", "2026-12-25", "2026-12-25", None, true),
                holiday("Company day", "2026-09-21", "2026-09-21", None, false),
            ],
        }
    }

    fn office_hours_with(holidays: Vec<Holiday>) -> Schedule {
        let mut schedule = office_hours();
        schedule.holidays = holidays;
        schedule
    }

    // 2026-09-16 is a Wednesday; Amsterdam is UTC+2 in September.

    #[test]
    fn local_times_become_instants_across_daylight_saving_changes() {
        let zone = ZoneName::new("Europe/Amsterdam").expect("zone");
        let summer: DateTime = "2026-09-16T17:28:00".parse().expect("datetime");
        assert_eq!(
            zone.instant(summer).expect("instant"),
            at("2026-09-16T15:28:00Z")
        );
        // 02:30 on 29 March 2026 does not exist in Amsterdam: clocks jump from 02:00 to 03:00.
        let skipped: DateTime = "2026-03-29T02:30:00".parse().expect("datetime");
        assert_eq!(
            zone.instant(skipped).expect("instant"),
            at("2026-03-29T01:30:00Z")
        );
        // 02:30 on 25 October 2026 happens twice; the first is still summer time.
        let twice: DateTime = "2026-10-25T02:30:00".parse().expect("datetime");
        assert_eq!(
            zone.instant(twice).expect("instant"),
            at("2026-10-25T00:30:00Z")
        );
    }

    #[test]
    fn inside_during_opening_hours() {
        let schedule = office_hours();
        let evaluation = schedule.evaluate(at("2026-09-16T15:28:00Z"));
        assert_eq!(evaluation.outcome, ScheduleOutcome::Inside);
        assert_eq!(evaluation.matched, Matched::Rule { index: 0 });
    }

    #[test]
    fn start_is_inclusive_and_end_is_exclusive() {
        let schedule = office_hours();
        assert_eq!(
            schedule.evaluate(at("2026-09-16T06:30:00Z")).outcome,
            ScheduleOutcome::Inside
        );
        assert_eq!(
            schedule.evaluate(at("2026-09-16T06:29:59Z")).outcome,
            ScheduleOutcome::Outside
        );
        assert_eq!(
            schedule.evaluate(at("2026-09-16T15:30:00Z")).outcome,
            ScheduleOutcome::Outside
        );
    }

    #[test]
    fn weekend_is_outside() {
        let schedule = office_hours();
        let evaluation = schedule.evaluate(at("2026-09-19T10:00:00Z"));
        assert_eq!(evaluation.outcome, ScheduleOutcome::Outside);
        assert_eq!(evaluation.matched, Matched::NoRule);
    }

    #[test]
    fn a_one_off_holiday_wins_over_opening_hours() {
        let schedule = office_hours();
        let evaluation = schedule.evaluate(at("2026-09-21T10:00:00Z"));
        assert_eq!(evaluation.outcome, ScheduleOutcome::Holiday);
        assert_eq!(
            evaluation.matched,
            Matched::Holiday {
                name: "Company day".to_owned()
            }
        );
        assert_eq!(
            schedule.evaluate(at("2027-09-21T10:00:00Z")).outcome,
            ScheduleOutcome::Inside,
            "a one-off holiday does not repeat"
        );
    }

    #[test]
    fn an_annual_holiday_repeats_every_year() {
        let schedule = office_hours();
        assert_eq!(
            schedule.evaluate(at("2029-12-25T10:00:00Z")).outcome,
            ScheduleOutcome::Holiday
        );
    }

    #[test]
    fn holidays_are_judged_on_the_local_date() {
        let schedule = office_hours();
        // 23:30 UTC on the 24th is already 00:30 on the 25th in Amsterdam (UTC+1 in winter).
        assert_eq!(
            schedule.evaluate(at("2026-12-24T23:30:00Z")).outcome,
            ScheduleOutcome::Holiday
        );
    }

    #[test]
    fn a_holiday_range_covers_its_first_middle_and_last_day_and_nothing_either_side() {
        // Tuesday 4 to Thursday 6 August 2026; Amsterdam is UTC+2 in August.
        let schedule = office_hours_with(vec![holiday(
            "Summer closure",
            "2026-08-04",
            "2026-08-06",
            None,
            false,
        )]);
        use ScheduleOutcome::{Holiday, Inside, Outside};
        for (instant, outcome, what) in [
            ("2026-08-03T08:00:00Z", Inside, "Monday, the day before"),
            ("2026-08-03T21:59:00Z", Outside, "Monday 23:59"),
            (
                "2026-08-03T22:00:00Z",
                Holiday,
                "Tuesday 00:00, the first day",
            ),
            ("2026-08-04T08:00:00Z", Holiday, "Tuesday 10:00"),
            ("2026-08-05T08:00:00Z", Holiday, "Wednesday, the middle day"),
            ("2026-08-06T08:00:00Z", Holiday, "Thursday, the last day"),
            ("2026-08-06T21:59:00Z", Holiday, "Thursday 23:59"),
            ("2026-08-06T22:00:00Z", Outside, "Friday 00:00"),
            ("2026-08-07T08:00:00Z", Inside, "Friday, the day after"),
            (
                "2027-08-04T08:00:00Z",
                Inside,
                "a one-off range does not repeat",
            ),
        ] {
            assert_eq!(schedule.evaluate(at(instant)).outcome, outcome, "{what}");
        }
        assert_eq!(
            schedule.next_change_after(at("2026-08-04T08:00:00Z")),
            Some(at("2026-08-06T22:00:00Z")),
            "the range changes nothing until the midnight after its last day"
        );
    }

    #[test]
    fn an_annual_holiday_range_runs_across_new_year() {
        let across = office_hours_with(vec![holiday(
            "Winter closure",
            "2026-12-24",
            "2027-01-02",
            None,
            true,
        )]);
        use ScheduleOutcome::{Holiday, Inside};
        // Amsterdam is UTC+1 in winter. 2028-01-02 is a Sunday.
        for (instant, outcome, what) in [
            (
                "2027-12-23T10:00:00Z",
                Inside,
                "Thursday 23 Dec, the day before",
            ),
            ("2027-12-23T23:00:00Z", Holiday, "00:00 on 24 Dec"),
            ("2027-12-31T10:00:00Z", Holiday, "New Year's Eve"),
            ("2028-01-01T10:00:00Z", Holiday, "New Year's Day"),
            (
                "2028-01-02T22:59:00Z",
                Holiday,
                "23:59 on 2 Jan, the last day",
            ),
            (
                "2028-01-03T10:00:00Z",
                Inside,
                "Monday 3 Jan, the day after",
            ),
            ("2027-06-15T10:00:00Z", Inside, "June"),
            (
                "2026-01-01T10:00:00Z",
                Holiday,
                "every year, the one before too",
            ),
        ] {
            assert_eq!(across.evaluate(at(instant)).outcome, outcome, "{what}");
        }
        // Only the month and the day count, so the same range written within one year says the same.
        let same_year = office_hours_with(vec![holiday(
            "Winter closure",
            "2026-12-24",
            "2026-01-02",
            None,
            true,
        )]);
        for instant in [
            "2027-12-23T10:00:00Z",
            "2027-12-24T10:00:00Z",
            "2028-01-02T10:00:00Z",
            "2028-01-03T10:00:00Z",
        ] {
            assert_eq!(
                same_year.evaluate(at(instant)),
                across.evaluate(at(instant)),
                "{instant}"
            );
        }
    }

    #[test]
    fn a_holiday_with_hours_covers_only_that_part_of_its_day() {
        // Wednesday 16 September 2026, the afternoon from 13:00 to 17:00; the office is open until 17:30.
        let schedule = office_hours_with(vec![holiday(
            "Staff afternoon",
            "2026-09-16",
            "2026-09-16",
            hours("13:00", "17:00"),
            false,
        )]);
        use ScheduleOutcome::{Holiday, Inside, Outside};
        for (instant, outcome, what) in [
            ("2026-09-16T10:59:00Z", Inside, "12:59, before the hours"),
            ("2026-09-16T11:00:00Z", Holiday, "13:00, as the hours start"),
            ("2026-09-16T14:59:00Z", Holiday, "16:59"),
            (
                "2026-09-16T15:00:00Z",
                Inside,
                "17:00, the end of the hours",
            ),
            ("2026-09-16T15:30:00Z", Outside, "17:30, closing time"),
            ("2026-09-17T11:30:00Z", Inside, "13:30 the next day"),
        ] {
            assert_eq!(schedule.evaluate(at(instant)).outcome, outcome, "{what}");
        }
        let evaluation = schedule.evaluate(at("2026-09-16T11:00:00Z"));
        assert_eq!(
            evaluation.matched,
            Matched::Holiday {
                name: "Staff afternoon".to_owned()
            }
        );
        assert_eq!(
            schedule.explain(&evaluation),
            "Wed 13:00 · holiday: Staff afternoon"
        );

        let to_the_end_of_the_day = office_hours_with(vec![holiday(
            "Staff afternoon",
            "2026-09-16",
            "2026-09-16",
            hours("13:00", "24:00"),
            false,
        )]);
        assert_eq!(
            to_the_end_of_the_day
                .evaluate(at("2026-09-16T21:59:00Z"))
                .outcome,
            Holiday,
            "23:59"
        );
        assert_eq!(
            to_the_end_of_the_day
                .evaluate(at("2026-09-16T22:00:00Z"))
                .outcome,
            Outside,
            "00:00 on Thursday"
        );
    }

    #[test]
    fn next_change_stops_where_a_holidays_hours_start_and_end() {
        let schedule = office_hours_with(vec![
            holiday(
                "Staff afternoon",
                "2026-09-16",
                "2026-09-16",
                hours("13:00", "17:00"),
                false,
            ),
            holiday(
                "Evening event",
                "2026-09-17",
                "2026-09-17",
                hours("18:00", "20:00"),
                false,
            ),
        ]);
        for (after, change, what) in [
            (
                "2026-09-16T08:00:00Z",
                "2026-09-16T11:00:00Z",
                "10:00 to 13:00",
            ),
            (
                "2026-09-16T12:00:00Z",
                "2026-09-16T15:00:00Z",
                "14:00 to 17:00",
            ),
            (
                "2026-09-16T15:10:00Z",
                "2026-09-16T15:30:00Z",
                "17:10 to 17:30",
            ),
            (
                "2026-09-17T15:40:00Z",
                "2026-09-17T16:00:00Z",
                "closed at 17:40, a holiday from 18:00",
            ),
            (
                "2026-09-17T16:30:00Z",
                "2026-09-17T18:00:00Z",
                "18:30 to 20:00",
            ),
        ] {
            assert_eq!(
                schedule.next_change_after(at(after)),
                Some(at(change)),
                "{what}"
            );
        }
    }

    #[test]
    fn a_holiday_on_a_daylight_saving_change_follows_the_local_clock() {
        // Sunday 29 March 2026 is 23 hours long in Amsterdam: 00:00 is 23:00 UTC the day before, and
        // the next midnight 22:00 UTC.
        let spring = office_hours_with(vec![holiday(
            "Spring day",
            "2026-03-29",
            "2026-03-29",
            None,
            false,
        )]);
        use ScheduleOutcome::{Holiday, Outside};
        for (instant, outcome) in [
            ("2026-03-28T22:59:00Z", Outside),
            ("2026-03-28T23:00:00Z", Holiday),
            ("2026-03-29T21:59:00Z", Holiday),
            ("2026-03-29T22:00:00Z", Outside),
        ] {
            assert_eq!(spring.evaluate(at(instant)).outcome, outcome, "{instant}");
        }
        assert_eq!(
            spring.next_change_after(at("2026-03-28T20:00:00Z")),
            Some(at("2026-03-28T23:00:00Z"))
        );
        assert_eq!(
            spring.next_change_after(at("2026-03-29T12:00:00Z")),
            Some(at("2026-03-29T22:00:00Z"))
        );

        // Sunday 25 October 2026 is 25 hours long: from 00:00 (summer time, UTC+2) to 06:00 (winter
        // time, UTC+1) is seven hours.
        let autumn = office_hours_with(vec![holiday(
            "Early closure",
            "2026-10-25",
            "2026-10-25",
            hours("00:00", "06:00"),
            false,
        )]);
        for (instant, outcome) in [
            ("2026-10-24T21:59:00Z", Outside),
            ("2026-10-24T22:00:00Z", Holiday),
            ("2026-10-25T04:59:00Z", Holiday),
            ("2026-10-25T05:00:00Z", Outside),
        ] {
            assert_eq!(autumn.evaluate(at(instant)).outcome, outcome, "{instant}");
        }
        assert_eq!(
            autumn.next_change_after(at("2026-10-24T23:30:00Z")),
            Some(at("2026-10-25T05:00:00Z"))
        );
    }

    #[test]
    fn a_holiday_needs_its_last_day_on_or_after_its_first_and_hours_that_end_after_they_start() {
        let named = || "Company day".to_owned();
        assert_eq!(
            Holiday::new(named(), date("2026-09-22"), date("2026-09-21"), None, false),
            Err(ScheduleError::HolidayEndsBeforeItStarts {
                from: date("2026-09-22"),
                to: date("2026-09-21"),
            })
        );
        let message = Holiday::new(named(), date("2026-09-22"), date("2026-09-21"), None, false)
            .expect_err("a range ending before it starts")
            .to_string();
        assert!(
            message.contains("its last day is before its first"),
            "{message}"
        );
        assert!(message.contains("only an annual holiday"), "{message}");

        for (start, end) in [
            ("13:00", "13:00"),
            ("17:00", "09:00"),
            ("18:00", "00:00"),
            ("24:00", "24:00"),
        ] {
            assert_eq!(
                Holiday::new(
                    named(),
                    date("2026-09-21"),
                    date("2026-09-21"),
                    hours(start, end),
                    false
                ),
                Err(ScheduleError::HolidayHoursEndNotAfterStart {
                    start: time(start),
                    end: time(end)
                }),
                "{start} to {end}"
            );
        }
        let message = Holiday::new(
            named(),
            date("2026-09-21"),
            date("2026-09-21"),
            hours("17:00", "09:00"),
            true,
        )
        .expect_err("hours ending before they start")
        .to_string();
        assert!(message.contains("24:00 is the end of the day"), "{message}");

        assert!(
            Holiday::new(
                named(),
                date("2026-09-21"),
                date("2026-09-21"),
                hours("00:00", "24:00"),
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn a_holiday_covering_more_than_a_year_is_refused() {
        let one_off = |from: &str, to: &str| {
            Holiday::new("Closure".to_owned(), date(from), date(to), None, false)
        };
        // 2028 is a leap year: a one-off holiday may cover all 366 of its days, and no more.
        assert!(one_off("2028-01-01", "2028-12-31").is_ok());
        assert!(one_off("2027-01-01", "2028-01-01").is_ok());
        assert_eq!(
            one_off("2027-01-01", "2028-01-02"),
            Err(ScheduleError::HolidayTooLong {
                from: date("2027-01-01"),
                to: date("2028-01-02"),
            })
        );
        let message = one_off("2027-01-01", "2028-01-02")
            .expect_err("367 days")
            .to_string();
        assert!(message.contains("more than 366 days"), "{message}");

        let annual = |from: &str, to: &str| {
            Holiday::new("Closure".to_owned(), date(from), date(to), None, true)
        };
        for (from, to) in [
            ("2026-01-01", "2026-12-31"),
            ("2026-03-05", "2027-03-04"),
            ("2026-03-05", "2026-03-04"),
            // Every day but 29 February, which most years do not have.
            ("2026-03-01", "2027-02-28"),
            ("2028-02-29", "2028-02-28"),
        ] {
            assert_eq!(
                annual(from, to),
                Err(ScheduleError::AnnualHolidayCoversTheYear {
                    from: date(from),
                    to: date(to),
                }),
                "{from} to {to}"
            );
        }
        let message = annual("2026-01-01", "2026-12-31")
            .expect_err("the whole year")
            .to_string();
        assert!(message.contains("every day of the year"), "{message}");
        for (from, to) in [
            ("2026-01-01", "2026-12-30"),
            ("2026-12-24", "2027-01-02"),
            ("2026-03-05", "2027-03-03"),
            ("2028-02-29", "2028-02-29"),
        ] {
            assert!(annual(from, to).is_ok(), "{from} to {to}");
        }
    }

    #[test]
    fn an_annual_holiday_is_shorter_than_a_year() {
        let annual = |from: &str, to: &str| {
            Holiday::new("Closure".to_owned(), date(from), date(to), None, true)
        };
        for (from, to, what) in [
            ("2026-03-05", "2027-03-05", "exactly a year"),
            (
                "2026-12-20",
                "2028-01-05",
                "more than a year, across New Year",
            ),
            ("2026-03-05", "2031-03-04", "several years"),
            ("2027-03-01", "2028-03-01", "a year with 29 February in it"),
            // A year after 29 February is the last day of the next February, the 28th.
            ("2028-02-29", "2029-02-28", "a year from 29 February"),
            (
                "2028-02-29",
                "2029-03-01",
                "a year and a day from 29 February",
            ),
        ] {
            assert_eq!(
                annual(from, to),
                Err(ScheduleError::AnnualHolidayTooLong {
                    from: date(from),
                    to: date(to),
                }),
                "{what}: {from} to {to}"
            );
        }
        let message = annual("2026-12-20", "2028-01-05")
            .expect_err("more than a year")
            .to_string();
        assert!(message.contains("shorter than a year"), "{message}");

        for (from, to, what) in [
            ("2026-12-24", "2027-01-02", "across New Year"),
            ("2026-03-05", "2027-03-03", "two days short of a year"),
            (
                "2028-02-29",
                "2029-02-27",
                "a day short of a year from 29 February",
            ),
        ] {
            assert!(annual(from, to).is_ok(), "{what}: {from} to {to}");
        }
        // A day short of a year is not too long, but by month and day it leaves no day of the year out.
        assert_eq!(
            annual("2026-03-05", "2027-03-04"),
            Err(ScheduleError::AnnualHolidayCoversTheYear {
                from: date("2026-03-05"),
                to: date("2027-03-04"),
            })
        );

        let one_off = |from: &str, to: &str| {
            Holiday::new("Closure".to_owned(), date(from), date(to), None, false)
        };
        // Each of these is a year long and covers 366 days, the most a one-off holiday may.
        for (from, to) in [
            ("2026-03-05", "2027-03-05"),
            ("2027-01-01", "2028-01-01"),
            ("2028-02-29", "2029-02-28"),
        ] {
            assert!(one_off(from, to).is_ok(), "one-off {from} to {to}");
        }
    }

    #[test]
    fn the_same_instant_differs_by_time_zone() {
        let mut new_york = office_hours();
        new_york.time_zone = ZoneName::new("America/New_York").expect("zone");
        let instant = at("2026-09-16T15:28:00Z");
        assert_eq!(
            office_hours().evaluate(instant).outcome,
            ScheduleOutcome::Inside
        );
        assert_eq!(
            new_york.evaluate(instant).outcome,
            ScheduleOutcome::Inside,
            "11:28 in New York"
        );
        assert_eq!(
            new_york.evaluate(at("2026-09-16T12:00:00Z")).outcome,
            ScheduleOutcome::Outside,
            "08:00 in New York, before opening"
        );
    }

    #[test]
    fn a_night_shift_is_two_rules_either_side_of_midnight() {
        let schedule = Schedule {
            name: "Night desk".to_owned(),
            time_zone: ZoneName::new("UTC").expect("zone"),
            weekly: vec![
                WeeklyRule::new(vec![Day::Fri], time("22:00"), time("24:00")).expect("rule"),
                WeeklyRule::new(vec![Day::Sat], time("00:00"), time("06:00")).expect("rule"),
            ],
            holidays: vec![],
        };
        use ScheduleOutcome::{Inside, Outside};
        // 2026-09-18 is a Friday.
        for (instant, outcome, what) in [
            ("2026-09-18T21:59:00Z", Outside, "Friday before the shift"),
            ("2026-09-18T23:00:00Z", Inside, "Friday 23:00"),
            ("2026-09-18T23:59:00Z", Inside, "Friday 23:59"),
            ("2026-09-19T00:00:00Z", Inside, "Saturday 00:00"),
            ("2026-09-19T05:59:00Z", Inside, "Saturday 05:59"),
            ("2026-09-19T06:00:00Z", Outside, "Saturday 06:00"),
            ("2026-09-17T23:00:00Z", Outside, "Thursday night"),
            ("2026-09-18T01:00:00Z", Outside, "Friday 01:00"),
        ] {
            assert_eq!(schedule.evaluate(at(instant)).outcome, outcome, "{what}");
        }
        assert_eq!(
            schedule.next_change_after(at("2026-09-18T23:00:00Z")),
            Some(at("2026-09-19T06:00:00Z")),
            "the shift does not change at midnight"
        );
    }

    #[test]
    fn a_rule_can_run_to_the_end_of_the_day() {
        let schedule = Schedule {
            name: "All day Saturday".to_owned(),
            time_zone: ZoneName::new("UTC").expect("zone"),
            weekly: vec![
                WeeklyRule::new(vec![Day::Sat], time("00:00"), time("24:00")).expect("rule"),
            ],
            holidays: vec![],
        };
        assert_eq!(
            schedule.evaluate(at("2026-09-19T23:59:00Z")).outcome,
            ScheduleOutcome::Inside
        );
        assert_eq!(
            schedule.evaluate(at("2026-09-20T00:00:00Z")).outcome,
            ScheduleOutcome::Outside
        );
    }

    #[test]
    fn next_change_is_closing_time_during_the_day() {
        let schedule = office_hours();
        assert_eq!(
            schedule.next_change_after(at("2026-09-16T10:00:00Z")),
            Some(at("2026-09-16T15:30:00Z"))
        );
    }

    #[test]
    fn next_change_after_friday_close_is_monday_morning() {
        let schedule = office_hours();
        assert_eq!(
            schedule.next_change_after(at("2026-09-25T16:00:00Z")),
            Some(at("2026-09-28T06:30:00Z"))
        );
    }

    #[test]
    fn next_change_before_a_holiday_is_the_holidays_midnight() {
        let schedule = office_hours();
        // Friday 18 Sep after closing; Monday 21 Sep is the company day.
        assert_eq!(
            schedule.next_change_after(at("2026-09-18T16:00:00Z")),
            Some(at("2026-09-20T22:00:00Z")),
            "local midnight into Monday 21 Sep"
        );
    }

    #[test]
    fn a_schedule_with_nothing_in_it_never_changes() {
        let schedule = Schedule {
            name: "Always closed".to_owned(),
            time_zone: ZoneName::new("UTC").expect("zone"),
            weekly: vec![],
            holidays: vec![],
        };
        assert_eq!(schedule.next_change_after(at("2026-09-16T10:00:00Z")), None);
    }

    #[test]
    fn next_change_crosses_a_daylight_saving_switch() {
        let schedule = office_hours();
        // Friday 23 Oct 2026 after closing; clocks go back on Sunday 25 Oct, so Monday 08:30 local is
        // 07:30 UTC, not 06:30.
        assert_eq!(
            schedule.next_change_after(at("2026-10-23T16:00:00Z")),
            Some(at("2026-10-26T07:30:00Z"))
        );
    }

    #[test]
    fn a_manual_override_holds_until_cleared() {
        let schedule = office_hours();
        let forced_closed = ScheduleOverride {
            forced: ScheduleOutcome::Outside,
            set_at: at("2026-09-16T08:00:00Z"),
            reset: OverrideReset::Manual,
        };
        let evaluation = schedule.effective(at("2026-09-17T10:00:00Z"), Some(&forced_closed));
        assert_eq!(evaluation.outcome, ScheduleOutcome::Outside);
        assert_eq!(
            evaluation.matched,
            Matched::Forced {
                reset: OverrideReset::Manual
            }
        );
    }

    #[test]
    fn a_next_change_override_lapses_at_the_schedules_next_change() {
        let schedule = office_hours();
        let closed_today = ScheduleOverride {
            forced: ScheduleOutcome::Outside,
            set_at: at("2026-09-16T08:00:00Z"),
            reset: OverrideReset::NextChange,
        };
        assert_eq!(
            schedule
                .effective(at("2026-09-16T15:00:00Z"), Some(&closed_today))
                .outcome,
            ScheduleOutcome::Outside,
            "still forced before 17:30"
        );
        assert_eq!(
            schedule
                .effective(at("2026-09-17T08:00:00Z"), Some(&closed_today))
                .outcome,
            ScheduleOutcome::Inside,
            "lapsed at 17:30, so the next morning follows the schedule again"
        );
    }

    #[test]
    fn an_override_until_the_next_change_stops_applying_at_that_change_and_a_manual_one_never_does()
    {
        let schedule = office_hours();
        let until_the_next_change = ScheduleOverride {
            forced: ScheduleOutcome::Outside,
            set_at: at("2026-09-16T08:00:00Z"),
            reset: OverrideReset::NextChange,
        };
        let manual = ScheduleOverride {
            reset: OverrideReset::Manual,
            ..until_the_next_change.clone()
        };
        // Wednesday's closing time, 17:30 in Amsterdam.
        assert!(schedule.override_applies(&until_the_next_change, at("2026-09-16T15:29:59Z")));
        assert!(
            !schedule.override_applies(&until_the_next_change, at("2026-09-16T15:30:00Z")),
            "the change itself is the first instant it no longer applies"
        );
        assert!(schedule.override_applies(&manual, at("2027-09-16T15:30:00Z")));

        let always_closed = Schedule {
            name: "Always closed".to_owned(),
            time_zone: ZoneName::new("UTC").expect("zone"),
            weekly: vec![],
            holidays: vec![],
        };
        assert!(
            always_closed.override_applies(&until_the_next_change, at("2027-09-16T15:30:00Z")),
            "hours that never change never end it"
        );
    }

    #[test]
    fn no_override_is_the_natural_evaluation() {
        let schedule = office_hours();
        let instant = at("2026-09-16T10:00:00Z");
        assert_eq!(
            schedule.effective(instant, None),
            schedule.evaluate(instant)
        );
    }

    #[test]
    fn explain_names_the_rule_and_the_local_time() {
        let schedule = office_hours();
        let evaluation = schedule.evaluate(at("2026-09-16T15:28:00Z"));
        assert_eq!(
            schedule.explain(&evaluation),
            "Wed 17:28 · within Mon–Fri 08:30–17:30"
        );
        let holiday = schedule.evaluate(at("2026-12-25T10:00:00Z"));
        assert_eq!(schedule.explain(&holiday), "Fri 11:00 · holiday: Christmas");
    }

    #[test]
    fn describe_collapses_consecutive_days() {
        let rule = WeeklyRule::new(
            vec![Day::Sat, Day::Mon, Day::Tue, Day::Wed],
            time("09:00"),
            time("12:00"),
        )
        .expect("rule");
        assert_eq!(rule.describe(), "Mon–Wed, Sat 09:00–12:00");
    }

    #[test]
    fn clock_time_parses_and_prints_hh_mm() {
        assert_eq!(time("08:05").to_string(), "08:05");
        assert_eq!(time("24:00").minute_of_day(), 1440);
        assert!("24:01".parse::<ClockTime>().is_err());
        assert!("8:30".parse::<ClockTime>().is_err());
        assert!("08:60".parse::<ClockTime>().is_err());
        assert!("nonsense".parse::<ClockTime>().is_err());
    }

    #[test]
    fn a_rule_needs_days_and_an_end_after_its_start() {
        assert_eq!(
            WeeklyRule::new(vec![], time("08:00"), time("09:00")),
            Err(ScheduleError::NoDays)
        );
        for (start, end) in [
            ("08:00", "08:00"),
            ("22:00", "06:00"),
            ("18:00", "00:00"),
            ("24:00", "08:00"),
            ("24:00", "24:00"),
        ] {
            assert_eq!(
                WeeklyRule::new(vec![Day::Mon], time(start), time(end)),
                Err(ScheduleError::EndNotAfterStart {
                    start: time(start),
                    end: time(end)
                }),
                "{start} to {end}"
            );
        }
        let message = WeeklyRule::new(vec![Day::Fri], time("22:00"), time("06:00"))
            .expect_err("a rule past midnight")
            .to_string();
        assert!(message.contains("ends on the day it starts"), "{message}");
        assert!(message.contains("a night shift is two rules"), "{message}");
        assert!(WeeklyRule::new(vec![Day::Mon], time("00:00"), time("24:00")).is_ok());
    }

    #[test]
    fn schedules_round_trip_through_json_in_the_editor_shape() {
        let json = r#"{
            "name": "Office hours",
            "time_zone": "Europe/Amsterdam",
            "weekly": [{ "days": ["mon", "tue", "wed", "thu", "fri"], "start": "08:30", "end": "17:30" }],
            "holidays": [
                { "name": "Christmas", "from": "2026-12-25", "to": "2026-12-25", "annual": true },
                { "name": "Winter closure", "from": "2026-12-24", "to": "2027-01-02", "annual": true },
                { "name": "Staff afternoon", "from": "2026-09-16", "to": "2026-09-16",
                  "hours": { "start": "13:00", "end": "24:00" }, "annual": false }
            ]
        }"#;
        let schedule: Schedule = serde_json::from_str(json).expect("parse");
        assert_eq!(
            schedule,
            office_hours_with(vec![
                holiday("Christmas", "2026-12-25", "2026-12-25", None, true),
                holiday("Winter closure", "2026-12-24", "2027-01-02", None, true),
                holiday(
                    "Staff afternoon",
                    "2026-09-16",
                    "2026-09-16",
                    hours("13:00", "24:00"),
                    false
                ),
            ])
        );
        // Hours are written only for a holiday that has them.
        assert_eq!(
            serde_json::to_value(&schedule).expect("serialize"),
            serde_json::from_str::<serde_json::Value>(json).expect("json")
        );
        let back: Schedule =
            serde_json::from_str(&serde_json::to_string(&schedule).expect("serialize"))
                .expect("reparse");
        assert_eq!(back, schedule);
    }

    #[test]
    fn json_with_a_holiday_on_one_date_or_a_bad_range_is_refused_with_the_reason() {
        let holidays = |holiday: &str| {
            format!(r#"{{ "name": "x", "time_zone": "UTC", "holidays": [{holiday}] }}"#)
        };
        assert!(
            serde_json::from_str::<Schedule>(&holidays(
                r#"{ "name": "Christmas", "date": "2026-12-25", "annual": true }"#
            ))
            .is_err(),
            "a holiday is a range now, not a date"
        );
        for (holiday, reason) in [
            (
                r#"{ "name": "Closure", "from": "2026-09-22", "to": "2026-09-21" }"#,
                "its last day is before its first",
            ),
            (
                r#"{ "name": "Closure", "from": "2026-09-21", "to": "2026-09-21", "hours": { "start": "17:00", "end": "09:00" } }"#,
                "24:00 is the end of the day",
            ),
            (
                r#"{ "name": "Closure", "from": "2027-01-01", "to": "2028-01-02" }"#,
                "more than 366 days",
            ),
            (
                r#"{ "name": "Closure", "from": "2026-03-05", "to": "2026-03-04", "annual": true }"#,
                "every day of the year",
            ),
            (
                r#"{ "name": "Closure", "from": "2026-12-20", "to": "2028-01-05", "annual": true }"#,
                "shorter than a year",
            ),
        ] {
            let refused =
                serde_json::from_str::<Schedule>(&holidays(holiday)).expect_err("refused");
            assert!(refused.to_string().contains(reason), "{refused}");
        }
        let one_day: Schedule = serde_json::from_str(&holidays(
            r#"{ "name": "Company day", "from": "2026-09-21", "to": "2026-09-21" }"#,
        ))
        .expect("annual defaults to false");
        assert_eq!(
            one_day.holidays,
            vec![holiday(
                "Company day",
                "2026-09-21",
                "2026-09-21",
                None,
                false
            )]
        );
    }

    #[test]
    fn json_with_an_unknown_zone_or_bad_rule_is_refused() {
        let unknown_zone = r#"{ "name": "x", "time_zone": "Mars/Olympus", "weekly": [] }"#;
        assert!(serde_json::from_str::<Schedule>(unknown_zone).is_err());
        let empty_rule = r#"{ "name": "x", "time_zone": "UTC", "weekly": [{ "days": [], "start": "08:00", "end": "09:00" }] }"#;
        assert!(serde_json::from_str::<Schedule>(empty_rule).is_err());
        let bad_time = r#"{ "name": "x", "time_zone": "UTC", "weekly": [{ "days": ["mon"], "start": "25:00", "end": "26:00" }] }"#;
        assert!(serde_json::from_str::<Schedule>(bad_time).is_err());
    }

    #[test]
    fn json_with_a_rule_running_past_midnight_is_refused() {
        let night = r#"{ "name": "x", "time_zone": "UTC", "weekly": [{ "days": ["fri"], "start": "22:00", "end": "06:00" }] }"#;
        let refused = serde_json::from_str::<Schedule>(night).expect_err("refused");
        assert!(
            refused.to_string().contains("ends on the day it starts"),
            "{refused}"
        );
    }
}
