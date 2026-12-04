//! Timer coalescing and background throttling (PERF-11, ADR 0119).
//!
//! HTML lets a user agent run a timer later than its timeout ("wait an
//! implementation-defined length of time", timer initialization steps
//! 15–16) as long as timers of one global with a timeout no larger, started
//! earlier, run first. Rustic uses that slack to wake less:
//!
//! - **Visible documents** run timers when due. The host coalesces wakeups
//!   across documents ([`TimerPolicy::foreground_slack`], 0 by default, so
//!   foreground timing is exactly as before).
//! - **Hidden documents** (a background tab, a minimized window) align every
//!   timer deadline up to the next multiple of
//!   [`TimerPolicy::background_alignment`] (1 s) on the document clock, so
//!   every timer of every hidden page that falls in one second wakes the
//!   process once.
//! - **Long-hidden documents**: after
//!   [`TimerPolicy::intensive_after`] (5 min) hidden, chained timers (nesting
//!   level above 5, the ones that clamp to 4 ms) align to
//!   [`TimerPolicy::intensive_alignment`] (1 min).
//! - **CPU budget**: a hidden document's timer tasks draw on a budget that
//!   refills at [`TimerPolicy::budget_rate`] (1% of wall time) up to
//!   [`TimerPolicy::budget_max`]. While the budget is negative no timer of
//!   the document runs; it waits until the budget is back to zero. A page
//!   that does a little work on a timer is never delayed by more than the
//!   alignment; a page burning CPU in the background gets about 1% of a
//!   core, and one long task delays its timers by at most a minute
//!   ([`TimerPolicy::budget_floor`]).
//!
//! Aligning maps deadlines through a non-decreasing function and the queue
//! orders timers by (aligned deadline, original deadline, sequence), so a
//! timer that was due no later and queued earlier still runs first: the
//! HTML ordering guarantee holds, and the nested-timer 4 ms clamp is applied
//! before alignment, unchanged.

use std::time::Duration;

/// How a document's timers are throttled. The defaults are the browser's
/// policy; tests and hosts with other needs set their own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimerPolicy {
    /// Alignment of a visible document's timers (0: none).
    pub foreground_slack: Duration,
    /// Alignment of a hidden document's timers.
    pub background_alignment: Duration,
    /// How long a document stays hidden before chained timers align to
    /// [`Self::intensive_alignment`].
    pub intensive_after: Duration,
    /// Alignment of a long-hidden document's chained timers.
    pub intensive_alignment: Duration,
    /// The nesting level above which a timer counts as chained.
    pub intensive_nesting: u8,
    /// The fraction of wall time a hidden document's timers may use.
    pub budget_rate: f64,
    /// The most budget a hidden document banks.
    pub budget_max: Duration,
    /// The deepest a hidden document's budget goes negative: one runaway
    /// task delays the page's timers by at most this over the rate (600 ms
    /// at 1%: one minute).
    pub budget_floor: Duration,
}

impl Default for TimerPolicy {
    fn default() -> Self {
        Self {
            foreground_slack: Duration::ZERO,
            background_alignment: Duration::from_secs(1),
            intensive_after: Duration::from_secs(5 * 60),
            intensive_alignment: Duration::from_secs(60),
            intensive_nesting: 5,
            budget_rate: 0.01,
            budget_max: Duration::from_millis(100),
            budget_floor: Duration::from_millis(600),
        }
    }
}

/// Whether the document is shown (HTML visibility state).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Visibility {
    /// Shown: `document.visibilityState` is `"visible"`.
    #[default]
    Visible,
    /// Not shown: a background tab or a minimized window.
    Hidden,
}

/// One document's throttling state: the policy, when it was hidden and the
/// CPU budget of its timers. Times are on the document's clock.
#[derive(Clone, Debug)]
pub(crate) struct Throttle {
    policy: TimerPolicy,
    hidden_since: Option<Duration>,
    /// Budget in microseconds at `updated` (negative when overdrawn).
    budget_us: i64,
    updated: Duration,
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

/// `value` rounded up to a multiple of `step` (unchanged for a zero step).
fn align_up(value: Duration, step: Duration) -> Duration {
    let step_ns = step.as_nanos();
    if step_ns == 0 {
        return value;
    }
    let ns = value.as_nanos();
    let aligned = ns.div_ceil(step_ns).saturating_mul(step_ns);
    // A deadline past `Duration::MAX` cannot be represented; keep it.
    u64::try_from(aligned / 1_000_000_000)
        .ok()
        .map_or(value, |secs| {
            Duration::new(secs, (aligned % 1_000_000_000) as u32)
        })
}

impl Throttle {
    pub(crate) fn new(policy: TimerPolicy) -> Self {
        Self {
            policy,
            hidden_since: None,
            budget_us: micros(policy.budget_max),
            updated: Duration::ZERO,
        }
    }

    pub(crate) fn policy(&self) -> TimerPolicy {
        self.policy
    }

    pub(crate) fn set_policy(&mut self, policy: TimerPolicy) {
        self.policy = policy;
        self.budget_us = self.budget_us.min(micros(policy.budget_max));
    }

    pub(crate) fn visibility(&self) -> Visibility {
        if self.hidden_since.is_some() {
            Visibility::Hidden
        } else {
            Visibility::Visible
        }
    }

    /// Change visibility at `now`; returns whether it changed. Showing the
    /// document refills its budget.
    pub(crate) fn set_visibility(&mut self, visibility: Visibility, now: Duration) -> bool {
        match (visibility, self.hidden_since) {
            (Visibility::Hidden, None) => {
                self.hidden_since = Some(now);
                self.budget_us = micros(self.policy.budget_max);
                self.updated = now;
                true
            }
            (Visibility::Visible, Some(_)) => {
                self.hidden_since = None;
                self.budget_us = micros(self.policy.budget_max);
                self.updated = now;
                true
            }
            _ => false,
        }
    }

    /// The deadline a timer due at `due`, of nesting level `nesting`,
    /// published at `now`, is held to.
    pub(crate) fn align(&self, due: Duration, nesting: u8, now: Duration) -> Duration {
        let step = match self.hidden_since {
            None => self.policy.foreground_slack,
            Some(since)
                if nesting > self.policy.intensive_nesting
                    && now.saturating_sub(since) >= self.policy.intensive_after =>
            {
                self.policy.intensive_alignment
            }
            Some(_) => self.policy.background_alignment,
        };
        align_up(due, step)
    }

    fn refill(&mut self, now: Duration) {
        if now <= self.updated {
            return;
        }
        let gained =
            now.saturating_sub(self.updated).as_secs_f64() * 1_000_000.0 * self.policy.budget_rate;
        // Bounded by budget_max below; the float only loses sub-microseconds.
        let gained = gained.min(i64::MAX as f64) as i64;
        self.budget_us = self
            .budget_us
            .saturating_add(gained)
            .min(micros(self.policy.budget_max));
        self.updated = now;
    }

    /// Charge `cost` of timer work run at `now` (hidden documents only).
    pub(crate) fn charge(&mut self, cost: Duration, now: Duration) {
        if self.hidden_since.is_none() {
            return;
        }
        self.refill(now);
        self.budget_us = self
            .budget_us
            .saturating_sub(micros(cost))
            .max(-micros(self.policy.budget_floor));
    }

    /// The earliest time at or after `now` when a timer may run, given the
    /// budget: `now` itself unless the budget is overdrawn.
    pub(crate) fn ready_at(&self, now: Duration) -> Duration {
        if self.hidden_since.is_none() || self.policy.budget_rate <= 0.0 {
            return now;
        }
        let elapsed = now.saturating_sub(self.updated).as_secs_f64();
        let budget = self.budget_us as f64 + elapsed * 1_000_000.0 * self.policy.budget_rate;
        if budget >= 0.0 {
            return now;
        }
        let wait = -budget / (1_000_000.0 * self.policy.budget_rate);
        now.saturating_add(Duration::from_secs_f64(wait.min(1.0e9)))
    }

    /// The budget at `now`, in microseconds (for reports and tests).
    pub(crate) fn budget_us(&self, now: Duration) -> i64 {
        let mut copy = self.clone();
        copy.refill(now);
        copy.budget_us
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn alignment_rounds_up_and_is_monotonic() {
        let s = Duration::from_secs(1);
        assert_eq!(align_up(Duration::ZERO, s), Duration::ZERO);
        assert_eq!(align_up(MS, s), s);
        assert_eq!(align_up(s, s), s);
        assert_eq!(align_up(s + MS, s), 2 * s);
        assert_eq!(align_up(7 * MS, Duration::ZERO), 7 * MS);
        let mut last = Duration::ZERO;
        for ms in 0..5_000 {
            let aligned = align_up(ms * MS, s);
            assert!(aligned >= ms * MS && aligned >= last);
            last = aligned;
        }
        assert_eq!(align_up(Duration::MAX, s), Duration::MAX);
    }

    #[test]
    fn visible_documents_are_not_aligned_hidden_ones_are() {
        let mut throttle = Throttle::new(TimerPolicy::default());
        assert_eq!(throttle.align(1234 * MS, 0, Duration::ZERO), 1234 * MS);
        assert!(throttle.set_visibility(Visibility::Hidden, Duration::ZERO));
        assert!(!throttle.set_visibility(Visibility::Hidden, MS));
        assert_eq!(
            throttle.align(1234 * MS, 0, Duration::ZERO),
            Duration::from_secs(2)
        );
        assert!(throttle.set_visibility(Visibility::Visible, 10 * MS));
        assert_eq!(throttle.visibility(), Visibility::Visible);
        assert_eq!(throttle.align(1234 * MS, 0, 10 * MS), 1234 * MS);
    }

    #[test]
    fn long_hidden_chained_timers_align_to_a_minute() {
        let mut throttle = Throttle::new(TimerPolicy::default());
        throttle.set_visibility(Visibility::Hidden, Duration::ZERO);
        let late = Duration::from_secs(301);
        // Not chained: one-second alignment.
        assert_eq!(throttle.align(late, 5, late), Duration::from_secs(301));
        // Chained, hidden five minutes: one-minute alignment.
        assert_eq!(throttle.align(late, 6, late), Duration::from_secs(360));
        // Chained, hidden less than five minutes.
        let early = Duration::from_secs(299);
        assert_eq!(throttle.align(early, 6, early), early);
    }

    #[test]
    fn budget_overdraft_delays_until_refilled_and_showing_refills() {
        let mut throttle = Throttle::new(TimerPolicy::default());
        let start = Duration::from_secs(10);
        throttle.set_visibility(Visibility::Hidden, start);
        assert_eq!(throttle.budget_us(start), 100_000);
        assert_eq!(throttle.ready_at(start), start);
        // 300 ms of work leaves the budget 200 ms overdrawn: at 1% that
        // takes 20 s to repay.
        throttle.charge(300 * MS, start);
        assert_eq!(throttle.budget_us(start), -200_000);
        let ready = throttle.ready_at(start);
        assert!((ready - start).as_secs_f64() > 19.99 && (ready - start).as_secs_f64() < 20.01);
        assert_eq!(
            throttle.ready_at(start + Duration::from_secs(21)),
            start + Duration::from_secs(21)
        );
        // Never more than the floor, never more than the max.
        throttle.charge(Duration::from_secs(3600), start);
        assert_eq!(throttle.budget_us(start), -600_000);
        assert_eq!(
            throttle.budget_us(start + Duration::from_secs(100_000)),
            100_000
        );
        throttle.set_visibility(Visibility::Visible, start + MS);
        assert_eq!(throttle.ready_at(start + MS), start + MS);
        // Visible work is not charged.
        throttle.charge(Duration::from_secs(5), start + MS);
        assert_eq!(throttle.budget_us(start + MS), 100_000);
    }
}
