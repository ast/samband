//! Chooses the bitrate profile from the loss the peer reports.
//!
//! Sustained loss means the path cannot carry the current rate, so step
//! down. A clean stretch earns one careful step up; if that step brings
//! loss back, it is undone and the next attempt waits twice as long.
//!
//! Loss that is not caused by our own rate (a noisy radio hop) will also
//! walk the profile down. That costs quality but not the call.

use crate::profile::{PROFILES, Profile};

/// Reported loss at or above this (percent) counts against the current rate.
const BAD_LOSS: f32 = 10.0;
/// Reported loss at or below this counts as a clean report.
const GOOD_LOSS: f32 = 2.0;
/// Consecutive bad reports before stepping down.
const DOWN_AFTER: u32 = 2;
/// Clean reports needed before trying a step up: initial and maximum.
const UP_AFTER_MIN: u32 = 5;
const UP_AFTER_MAX: u32 = 40;
/// Reports after a step up during which loss undoes it at once.
const PROBE_REPORTS: u32 = 3;

pub struct RateController {
    cap: usize,
    current: usize,
    good: u32,
    bad: u32,
    up_after: u32,
    probing: u32,
}

fn index(profile: &Profile) -> usize {
    PROFILES.iter().position(|p| p.name == profile.name).unwrap_or(0)
}

impl RateController {
    /// Starts two steps below the cap and works its way up.
    pub fn new(cap: &'static Profile) -> Self {
        let cap = index(cap);
        RateController { cap, current: cap.saturating_sub(2), good: 0, bad: 0, up_after: UP_AFTER_MIN, probing: 0 }
    }

    pub fn profile(&self) -> &'static Profile {
        &PROFILES[self.current]
    }

    pub fn cap(&self) -> &'static Profile {
        &PROFILES[self.cap]
    }

    /// Take in the loss (percent) of one receiver report. Returns the new
    /// profile when it changes.
    pub fn on_report(&mut self, loss_percent: f32) -> Option<&'static Profile> {
        let before = self.current;
        if loss_percent >= BAD_LOSS {
            self.good = 0;
            self.bad += 1;
            if self.probing > 0 {
                // The step up was too much: undo it and be slower to retry.
                self.up_after = (self.up_after * 2).min(UP_AFTER_MAX);
                self.step_down();
            } else if self.bad >= DOWN_AFTER {
                self.step_down();
            }
        } else if loss_percent <= GOOD_LOSS {
            self.bad = 0;
            self.good += 1;
            if self.probing > 0 {
                self.probing -= 1;
                if self.probing == 0 {
                    // The higher rate holds.
                    self.up_after = UP_AFTER_MIN;
                }
            }
            if self.good >= self.up_after && self.current < self.cap {
                self.current += 1;
                self.good = 0;
                self.probing = PROBE_REPORTS;
            }
        } else {
            // In between: neither evidence for more nor against the current rate.
            self.bad = 0;
            self.good = 0;
        }
        (self.current != before).then(|| self.profile())
    }

    fn step_down(&mut self) {
        self.current = self.current.saturating_sub(1);
        self.bad = 0;
        self.probing = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(c: &mut RateController, loss: f32, reports: u32) {
        for _ in 0..reports {
            c.on_report(loss);
        }
    }

    #[test]
    fn climbs_to_the_cap_on_a_clean_link_and_stops_there() {
        let mut c = RateController::new(&PROFILES[4]);
        assert_eq!(c.profile().name, "p2");
        feed(&mut c, 0.0, UP_AFTER_MIN);
        assert_eq!(c.profile().name, "p3");
        feed(&mut c, 0.0, 100);
        assert_eq!(c.profile().name, "p4");
    }

    #[test]
    fn steps_down_on_sustained_loss_but_not_on_one_bad_report() {
        let mut c = RateController::new(&PROFILES[5]);
        assert_eq!(c.profile().name, "p3");
        feed(&mut c, 30.0, 1);
        feed(&mut c, 5.0, 1);
        feed(&mut c, 30.0, 1);
        assert_eq!(c.profile().name, "p3");
        feed(&mut c, 30.0, 2);
        assert_eq!(c.profile().name, "p2");
        feed(&mut c, 30.0, 20);
        assert_eq!(c.profile().name, "p0");
    }

    #[test]
    fn a_failed_step_up_is_undone_and_retried_more_slowly() {
        // A link that carries p2 but not p3.
        let mut c = RateController::new(&PROFILES[5]);
        feed(&mut c, 30.0, 2);
        assert_eq!(c.profile().name, "p2");
        let mut steps_up = Vec::new();
        for report in 0..120u32 {
            let loss = if c.profile().name == "p3" { 30.0 } else { 0.0 };
            if c.on_report(loss).is_some_and(|p| p.name == "p3") {
                steps_up.push(report);
            }
        }
        // Each retry waits about twice as long as the one before.
        assert!(steps_up.len() >= 3, "{steps_up:?}");
        let gaps: Vec<u32> = steps_up.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.windows(2).all(|g| g[1] >= g[0]), "{gaps:?}");
        assert!(gaps.last().is_some_and(|&g| g > UP_AFTER_MIN * 2), "{gaps:?}");
        assert_ne!(c.profile().name, "p4");
    }
}
