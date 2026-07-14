//! Phase C: pure stateless helpers for weekly-shift math.
//!
//! Time math is in minutes-since-week-start (1 week = 10080 min). The week
//! starts at Monday 00:00. Given a schedule (`Vec<DayWindow>`), these helpers
//! determine whether a clock time falls inside any window and, if not, how
//! far forward to snap.

use simulator_domain::sim_io::WeeklySchedule;

pub const MINUTES_PER_WEEK: f64 = 10_080.0;
pub const MINUTES_PER_DAY: f64 = 1_440.0;

/// Convert an absolute minute timestamp into (week_index, minute_of_week).
fn split_week(t_min: f64) -> (u32, f64) {
    let weeks = (t_min / MINUTES_PER_WEEK).floor() as u32;
    let mow = t_min - (weeks as f64) * MINUTES_PER_WEEK;
    (weeks, mow)
}

/// True if the given absolute minute is inside any of the schedule's windows.
/// Empty schedule (or empty Vec) returns true (always available).
pub fn is_in_shift(t_min: f64, schedule: &WeeklySchedule) -> bool {
    if schedule.is_empty() {
        return true;
    }
    let (_, mow) = split_week(t_min);
    for w in schedule {
        let day_start = (w.day.offset_from_monday() as f64) * MINUTES_PER_DAY;
        let win_start = day_start + w.start_min;
        let win_end = day_start + w.end_min;
        if mow >= win_start && mow < win_end {
            return true;
        }
    }
    false
}

/// Snap `t_min` forward to the next instant inside any of the schedule's windows.
/// If already inside a window, returns `t_min` unchanged. Empty schedule returns
/// `t_min` unchanged (always available).
pub fn next_in_shift_after(t_min: f64, schedule: &WeeklySchedule) -> f64 {
    if schedule.is_empty() || is_in_shift(t_min, schedule) {
        return t_min;
    }
    // Search up to 2 weeks forward (covers next-week-Monday wrap with margin).
    let (week_idx, mow) = split_week(t_min);
    let mut best: Option<f64> = None;
    for week_offset in 0..=1u32 {
        for w in schedule {
            let day_start = (w.day.offset_from_monday() as f64) * MINUTES_PER_DAY;
            let win_end_mow = day_start + w.end_min;
            // Skip windows that are entirely in the past within this week.
            if week_offset == 0 && mow >= win_end_mow {
                continue;
            }
            let win_start_abs =
                ((week_idx + week_offset) as f64) * MINUTES_PER_WEEK + day_start + w.start_min;
            if win_start_abs >= t_min {
                best = Some(match best {
                    Some(prev) => prev.min(win_start_abs),
                    None => win_start_abs,
                });
            }
        }
    }
    best.unwrap_or(t_min)
}

/// True if a task starting at `start_min` with duration `duration_min` fits
/// entirely within a single shift window. Used by ResourceTimeline to decide
/// whether to defer the task to the next shift instead of letting it cross a
/// shift boundary.
pub fn fits_within_shift(start_min: f64, duration_min: f64, schedule: &WeeklySchedule) -> bool {
    if schedule.is_empty() {
        return true;
    }
    let end = start_min + duration_min;
    let (start_week, _) = split_week(start_min);
    // Find the window containing start_min, then verify end_min is also inside it.
    for w in schedule {
        let day_start = (w.day.offset_from_monday() as f64) * MINUTES_PER_DAY;
        let win_start_abs = (start_week as f64) * MINUTES_PER_WEEK + day_start + w.start_min;
        let win_end_abs = (start_week as f64) * MINUTES_PER_WEEK + day_start + w.end_min;
        if start_min >= win_start_abs && start_min < win_end_abs {
            return end <= win_end_abs;
        }
    }
    // start_min is not in any window — caller should snap first.
    false
}

/// Find the end of the shift window that contains `start_min`.
/// Returns `None` if `start_min` is not in any window (caller should snap first).
pub fn window_end_containing(start_min: f64, schedule: &WeeklySchedule) -> Option<f64> {
    if schedule.is_empty() {
        return None;
    }
    let (start_week, _) = split_week(start_min);
    for w in schedule {
        let day_start = (w.day.offset_from_monday() as f64) * MINUTES_PER_DAY;
        let win_start_abs = (start_week as f64) * MINUTES_PER_WEEK + day_start + w.start_min;
        let win_end_abs = (start_week as f64) * MINUTES_PER_WEEK + day_start + w.end_min;
        if start_min >= win_start_abs && start_min < win_end_abs {
            return Some(win_end_abs);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::sim_io::{DayWindow, Weekday};

    fn weekdays_9_to_5() -> WeeklySchedule {
        [
            Weekday::Monday,
            Weekday::Tuesday,
            Weekday::Wednesday,
            Weekday::Thursday,
            Weekday::Friday,
        ]
        .iter()
        .map(|d| DayWindow {
            day: *d,
            start_min: 540.0,
            end_min: 1020.0,
        })
        .collect()
    }

    #[test]
    fn is_in_shift_mid_window() {
        assert!(is_in_shift(600.0, &weekdays_9_to_5())); // Mon 10:00
    }

    #[test]
    fn is_in_shift_at_start_inclusive() {
        assert!(is_in_shift(540.0, &weekdays_9_to_5())); // Mon 09:00 exactly
    }

    #[test]
    fn is_in_shift_at_end_exclusive() {
        assert!(!is_in_shift(1020.0, &weekdays_9_to_5())); // Mon 17:00 exactly = window-end
    }

    #[test]
    fn next_in_shift_already_in_shift_no_snap() {
        assert_eq!(next_in_shift_after(600.0, &weekdays_9_to_5()), 600.0);
    }

    #[test]
    fn next_in_shift_evening_snaps_to_tomorrow_morning() {
        // Mon 18:20 (1100) → Tue 09:00 (1440+540 = 1980)
        assert_eq!(next_in_shift_after(1100.0, &weekdays_9_to_5()), 1980.0);
    }

    #[test]
    fn next_in_shift_friday_evening_skips_weekend_to_monday() {
        // Fri 18:00 (4*1440 + 1080 = 6840) → next Mon 09:00 (10080 + 540 = 10620)
        assert_eq!(next_in_shift_after(6840.0, &weekdays_9_to_5()), 10620.0);
    }

    #[test]
    fn fits_within_shift_yes() {
        // Mon 09:00 + 60min = Mon 10:00 — both inside Mon 09-17.
        assert!(fits_within_shift(540.0, 60.0, &weekdays_9_to_5()));
    }

    #[test]
    fn fits_within_shift_crosses_boundary() {
        // Mon 16:30 + 60min = Mon 17:30 — crosses Mon-17:00 boundary.
        assert!(!fits_within_shift(990.0, 60.0, &weekdays_9_to_5()));
    }

    #[test]
    fn empty_schedule_is_always_available() {
        let empty = WeeklySchedule::new();
        assert!(is_in_shift(0.0, &empty));
        assert!(is_in_shift(1234.5, &empty));
        assert_eq!(next_in_shift_after(1234.5, &empty), 1234.5);
        assert!(fits_within_shift(0.0, 100.0, &empty));
    }
}
