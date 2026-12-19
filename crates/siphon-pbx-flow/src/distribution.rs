//! Spreading a flow's calls over several members: by percentage, or by load.
//!
//! A *member* is whatever takes a call: a voice bot in a Voice bot block's pool today, a queue's agent
//! when a queue splits its calls by percentage. This module is the whole of the choice, and it is pure:
//! it is handed what each member's day looks like (calls taken so far, calls active now) and says which
//! one is next. It never reads a counter itself. The flow engine stays sans-IO because the backend
//! reads the numbers (the live adapter from Postgres, the simulator from [`Ledger`]) and passes them
//! in, and both backends call [`choose`], so a split that holds in the simulator holds on the wire.
//!
//! **Percentage is deterministic and has no random number in it.** Among the members that can take a
//! call, the one furthest below its share of the day's taken calls goes next, and a tie goes to the
//! member listed first. Ten calls at 70/30 end 7 and 3, every time, in the same order.
//!
//! **Weights are relative.** They need not add up to 100: a console shows each as a share of the
//! total ([`share_percent`]), and nothing else cares what they sum to.
//!
//! **A day is the organisation's local day**, named by [`Day`]. A count row is created the first time a
//! member is used that day, so "midnight" is the date changing under the counter and not a job that has
//! to run; [`Ledger::prune`] and the Postgres prune drop the days nobody will read again.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How a pool spreads its calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// Each member has a weight; the member furthest below its share of the day's taken calls goes next.
    Percentage,
    /// The member with the fewest calls active now goes next.
    Load,
}

impl Rule {
    /// The rule as stored and shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Percentage => "percentage",
            Self::Load => "load",
        }
    }
}

/// One member as a choice sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    /// The member's relative weight. Only [`Rule::Percentage`] reads it. Never zero where it matters: the
    /// validator refuses a zero weight, and a zero here simply never gets ahead of a positive one.
    pub weight: u32,
    /// Calls the member has taken today, **including calls it has been chosen for and is still
    /// connecting**, so two calls chosen a moment apart do not both see the same stale number and both go
    /// to the same member.
    pub taken: u64,
    /// Calls the member holds right now.
    pub active: u32,
    /// Whether the member may be chosen at all: not at its maximum, not already tried and failed.
    pub eligible: bool,
}

/// The index of the member that goes next, or `None` when no member is eligible.
///
/// Ineligible members still count towards the day's total and the sum of weights, because a share is a
/// share of everything the pool took, not of what happens to be free at this moment.
pub fn choose(rule: Rule, candidates: &[Candidate]) -> Option<usize> {
    match rule {
        Rule::Percentage => {
            let total_taken: i128 = candidates.iter().map(|c| i128::from(c.taken)).sum();
            let total_weight: i128 = candidates.iter().map(|c| i128::from(c.weight)).sum();
            // How far below its share a member is, scaled by the total weight so the comparison is in
            // whole numbers: `weight * total_taken - taken * total_weight`. The largest goes next.
            let mut best: Option<(usize, i128)> = None;
            for (index, candidate) in candidates.iter().enumerate() {
                if !candidate.eligible {
                    continue;
                }
                let deficit = i128::from(candidate.weight) * total_taken
                    - i128::from(candidate.taken) * total_weight;
                // Strictly greater, so a tie keeps the member listed first.
                if best.is_none_or(|(_, held)| deficit > held) {
                    best = Some((index, deficit));
                }
            }
            best.map(|(index, _)| index)
        }
        Rule::Load => {
            let mut best: Option<(usize, u32)> = None;
            for (index, candidate) in candidates.iter().enumerate() {
                if !candidate.eligible {
                    continue;
                }
                if best.is_none_or(|(_, held)| candidate.active < held) {
                    best = Some((index, candidate.active));
                }
            }
            best.map(|(index, _)| index)
        }
    }
}

/// What a console shows for each weight: its share of the total, in whole percent, the last member
/// taking the rounding so the shares add up to 100. Empty or all-zero weights give zeros.
pub fn share_percent(weights: &[u32]) -> Vec<u32> {
    let total: u64 = weights.iter().map(|weight| u64::from(*weight)).sum();
    if total == 0 {
        return vec![0; weights.len()];
    }
    let mut shares: Vec<u32> = weights
        .iter()
        .map(|weight| u32::try_from(u64::from(*weight) * 100 / total).unwrap_or(100))
        .collect();
    let given: u32 = shares.iter().sum();
    if let Some(last) = shares.last_mut() {
        *last += 100u32.saturating_sub(given);
    }
    shares
}

/// A local calendar day, as `YYYY-MM-DD`.
///
/// Text rather than a date type so the flow crate, the database and the simulator all hold the same
/// value and a day compares as a day. [`Day::of`] is the one place a moment becomes one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Day(String);

impl Day {
    /// The day `at` falls on in `zone` (an IANA name). A zone that is not known counts the day in UTC,
    /// which is a wrong day rather than a refused call; the organisation's zone is validated when it is
    /// saved, so this is the fallback and not an ordinary path.
    pub fn of(at: jiff::Timestamp, zone: &str) -> Self {
        let zone = jiff::tz::TimeZone::get(zone).unwrap_or(jiff::tz::TimeZone::UTC);
        Self(at.to_zoned(zone).date().to_string())
    }

    /// The day as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Day {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// How many calls a member took on a day and holds now: what a backend reads and hands to [`choose`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Standing {
    pub taken: u64,
    pub active: u32,
}

/// The counters a backend keeps: the in-memory twin of the Postgres tables, which the simulator uses so
/// a flow's split is tested with the same rule the live adapter applies.
///
/// A pool is named by an opaque identity (see `BotPool::identity`), so two blocks that name the same
/// members share their day's counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    taken: BTreeMap<(String, String, Day), u64>,
    active: BTreeMap<String, u32>,
}

impl Ledger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// `member`'s standing in `pool` on `day`.
    pub fn standing(&self, pool: &str, member: &str, day: &Day) -> Standing {
        Standing {
            taken: self
                .taken
                .get(&(pool.to_owned(), member.to_owned(), day.clone()))
                .copied()
                .unwrap_or(0),
            active: self.active.get(member).copied().unwrap_or(0),
        }
    }

    /// Record that `member` took a call of `pool` on `day`.
    pub fn take(&mut self, pool: &str, member: &str, day: &Day) {
        *self
            .taken
            .entry((pool.to_owned(), member.to_owned(), day.clone()))
            .or_insert(0) += 1;
    }

    /// Add `amount` to what `member` is counted as having taken in `pool` on `day`: a whole call is one for a
    /// voice bot pool, and a queue counts in the finer units of [`crate::queue::ANSWER_UNIT`].
    pub fn credit(&mut self, pool: &str, member: &str, day: &Day, amount: u64) {
        *self
            .taken
            .entry((pool.to_owned(), member.to_owned(), day.clone()))
            .or_insert(0) += amount;
    }

    /// `member` now holds one more call.
    pub fn occupy(&mut self, member: &str) {
        *self.active.entry(member.to_owned()).or_insert(0) += 1;
    }

    /// `member` holds one call fewer. A member that holds none stays at none.
    pub fn vacate(&mut self, member: &str) {
        if let Some(count) = self.active.get_mut(member) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.active.remove(member);
            }
        }
    }

    /// Set what `member` holds now, for a scenario that starts with a busy bot.
    pub fn set_active(&mut self, member: &str, count: u32) {
        if count == 0 {
            self.active.remove(member);
        } else {
            self.active.insert(member.to_owned(), count);
        }
    }

    /// Everything taken on `day`, by (pool, member): the day's counts a backend hands a directory.
    pub fn taken_on(&self, day: &Day) -> BTreeMap<(String, String), u64> {
        self.taken
            .iter()
            .filter(|((_, _, counted), _)| counted == day)
            .map(|((pool, member, _), taken)| ((pool.clone(), member.clone()), *taken))
            .collect()
    }

    /// Drop every day before `keep_from`. Returns how many counters went.
    pub fn prune(&mut self, keep_from: &Day) -> usize {
        let before = self.taken.len();
        self.taken.retain(|(_, _, day), _| day >= keep_from);
        before - self.taken.len()
    }

    /// How many day counters are held, for a leak test.
    pub fn counters(&self) -> usize {
        self.taken.len()
    }

    /// How many members hold a call, for a leak test.
    pub fn occupied(&self) -> usize {
        self.active.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(weight: u32, taken: u64, active: u32) -> Candidate {
        Candidate {
            weight,
            taken,
            active,
            eligible: true,
        }
    }

    #[test]
    fn ten_calls_at_seventy_thirty_end_seven_and_three_in_a_fixed_order() {
        let mut taken = [0u64, 0u64];
        let mut order = String::new();
        for _ in 0..10 {
            let index = choose(
                Rule::Percentage,
                &[candidate(70, taken[0], 0), candidate(30, taken[1], 0)],
            )
            .expect("both are eligible");
            taken[index] += 1;
            order.push(if index == 0 { 'a' } else { 'b' });
        }
        assert_eq!(taken, [7, 3]);
        assert_eq!(order, "abaabaabaa");
    }

    #[test]
    fn weights_that_do_not_add_up_to_a_hundred_split_by_their_ratio() {
        // 1:3 is 25/75 whatever the sum is.
        let mut taken = [0u64, 0u64];
        for _ in 0..8 {
            let index = choose(
                Rule::Percentage,
                &[candidate(1, taken[0], 0), candidate(3, taken[1], 0)],
            )
            .expect("both are eligible");
            taken[index] += 1;
        }
        assert_eq!(taken, [2, 6]);
    }

    #[test]
    fn a_tie_goes_to_the_member_listed_first() {
        let first = choose(
            Rule::Percentage,
            &[candidate(50, 0, 0), candidate(50, 0, 0)],
        );
        assert_eq!(first, Some(0));
        let still_first = choose(
            Rule::Percentage,
            &[candidate(50, 4, 0), candidate(50, 4, 0)],
        );
        assert_eq!(still_first, Some(0));
    }

    #[test]
    fn an_ineligible_member_is_skipped_and_still_counts_towards_the_total() {
        // A is far below its share but full; B is the only one that can take it.
        let mut full = candidate(70, 0, 5);
        full.eligible = false;
        let chosen = choose(Rule::Percentage, &[full, candidate(30, 9, 0)]);
        assert_eq!(chosen, Some(1));
        // The positive control: the same standing with A free goes to A.
        let chosen = choose(
            Rule::Percentage,
            &[candidate(70, 0, 5), candidate(30, 9, 0)],
        );
        assert_eq!(chosen, Some(0));
    }

    #[test]
    fn nothing_is_chosen_when_nothing_is_eligible() {
        let mut one = candidate(1, 0, 0);
        one.eligible = false;
        assert_eq!(choose(Rule::Percentage, &[one]), None);
        assert_eq!(choose(Rule::Load, &[one]), None);
        assert_eq!(choose(Rule::Load, &[]), None);
    }

    #[test]
    fn load_picks_the_fewest_active_and_a_tie_goes_to_the_first() {
        let chosen = choose(
            Rule::Load,
            &[candidate(1, 0, 3), candidate(1, 0, 1), candidate(1, 0, 1)],
        );
        assert_eq!(chosen, Some(1));
        let chosen = choose(Rule::Load, &[candidate(1, 0, 2), candidate(1, 0, 2)]);
        assert_eq!(chosen, Some(0));
    }

    #[test]
    fn shares_are_whole_percent_and_add_up_to_a_hundred() {
        assert_eq!(share_percent(&[70, 30]), vec![70, 30]);
        assert_eq!(share_percent(&[1, 1, 1]), vec![33, 33, 34]);
        assert_eq!(share_percent(&[1, 3]), vec![25, 75]);
        assert_eq!(share_percent(&[0, 0]), vec![0, 0]);
        assert_eq!(share_percent(&[]), Vec::<u32>::new());
    }

    #[test]
    fn a_day_is_the_organisations_local_day() {
        // 23:30 UTC on the 1st is already the 2nd in Amsterdam (winter, UTC+1).
        let at: jiff::Timestamp = "2026-01-01T23:30:00Z".parse().expect("a timestamp");
        assert_eq!(Day::of(at, "UTC").as_str(), "2026-01-01");
        assert_eq!(Day::of(at, "Europe/Amsterdam").as_str(), "2026-01-02");
        assert_eq!(Day::of(at, "America/New_York").as_str(), "2026-01-01");
    }

    #[test]
    fn the_ledger_counts_per_day_and_a_new_day_starts_at_zero() {
        let mut ledger = Ledger::new();
        let monday = Day::of("2026-03-02T10:00:00Z".parse().expect("time"), "UTC");
        let tuesday = Day::of("2026-03-03T10:00:00Z".parse().expect("time"), "UTC");
        ledger.take("pool", "a", &monday);
        ledger.take("pool", "a", &monday);
        assert_eq!(ledger.standing("pool", "a", &monday).taken, 2);
        assert_eq!(ledger.standing("pool", "a", &tuesday).taken, 0);
        // Another pool's count of the same member is its own.
        assert_eq!(ledger.standing("other", "a", &monday).taken, 0);
    }

    #[test]
    fn the_ledger_hands_out_one_days_counts_and_no_other() {
        let mut ledger = Ledger::new();
        let monday = Day::of("2026-03-02T10:00:00Z".parse().expect("time"), "UTC");
        let tuesday = Day::of("2026-03-03T10:00:00Z".parse().expect("time"), "UTC");
        ledger.take("pool", "a", &monday);
        ledger.take("pool", "a", &monday);
        ledger.take("pool", "b", &tuesday);
        let counts = ledger.taken_on(&monday);
        assert_eq!(counts.get(&("pool".to_owned(), "a".to_owned())), Some(&2));
        assert_eq!(counts.get(&("pool".to_owned(), "b".to_owned())), None);
        assert_eq!(ledger.taken_on(&tuesday).len(), 1);
    }

    #[test]
    fn the_ledger_prunes_old_days_and_drains_active_back_to_baseline() {
        let mut ledger = Ledger::new();
        let old = Day::of("2026-03-01T10:00:00Z".parse().expect("time"), "UTC");
        let new = Day::of("2026-03-05T10:00:00Z".parse().expect("time"), "UTC");
        ledger.take("pool", "a", &old);
        ledger.take("pool", "a", &new);
        ledger.occupy("a");
        ledger.occupy("a");
        assert_eq!(ledger.prune(&new), 1);
        assert_eq!(ledger.counters(), 1);
        assert_eq!(ledger.standing("pool", "a", &new).taken, 1);
        ledger.vacate("a");
        ledger.vacate("a");
        ledger.vacate("a");
        assert_eq!(ledger.occupied(), 0);
    }
}
