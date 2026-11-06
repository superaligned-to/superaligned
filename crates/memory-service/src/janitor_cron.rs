//! Cron validity, the two rules the settings schema adds on top of the
//! parser, and the janitor's clock arithmetic.
//!
//! `valid_cron` accepts five fields and no `H` (randomized) expressions,
//! checked against the `cron` crate.
//!
//! `cron_slot` and `next_cron_runs` port `cron-parser`'s `prev`
//! and `next` as `janitor-cron.ts` uses them. Both are evaluated as *instants*:
//! a matching wall-clock time is resolved in the zone and every instant it
//! names (one, or two inside a fall-back fold; none inside a spring-forward
//! gap) is a candidate. `cronSlot` is the latest matching instant strictly
//! before `now + 1 ms` — the scheduler's live path, verified against the
//! recorded corpus down to the fold's second resolution (a fire whose wall
//! time occurs twice resolves to whichever instant is on the correct side of
//! the bound). `nextCronRuns` is the *earliest* matching instant after `now`.
//!
//! The wall-candidate enumeration runs through the `cron` crate in UTC — a
//! zone with no transitions — because the crate's timezone-aware `prev_from`
//! resolves ambiguous wall times to one instant and can therefore neither
//! express "the latest instant at or before the bound" nor the fold's second
//! instant. `nextCronRuns` deliberately diverges from `cron-parser` in the one
//! case the recorded fixture pins: inside the repeated hour,
//! `cron-parser`'s forward walk skips an occurrence that the instant model
//! returns (probe: `5,30 1 * * *` at `2026-11-01T05:45Z` in `America/New_York`
//! — oracle `2026-11-02T06:05Z`, instant model `2026-11-01T06:05Z`). The
//! oracle's answer shows a run that never fires in between; the instant model
//! reports the fire that does. The divergence list is asserted exactly, and
//! confined to fold rows, by `crates/memory-tests/tests/schedule/dst.rs`.

use std::str::FromStr as _;

use chrono::{DateTime, Duration, NaiveDateTime, Offset as _, TimeZone as _, Timelike as _, Utc};
use chrono_tz::Tz;
use cron::Schedule;

/// The zone offset a wall time can carry, with slack: real offsets stay
/// within ±14 h, and a fold adds at most its own displacement.
const MARGIN_MS: f64 = 26.0 * 3_600_000.0;
/// A candidate scan that outruns this is a schedule this port will not chase
/// (the oracle's own loop limit is 10 000 field steps).
const SCAN_CAP: usize = 200_000;

/// Minute precision matches the scheduler's tick; randomized expressions are
/// not reproducible.
#[must_use]
pub fn valid_cron(expression: &str) -> bool {
    if expression.split_whitespace().count() != 5 || has_random_marker(expression) {
        return false;
    }
    Schedule::from_str(&translate(expression)).is_ok()
}

/// `cronSlot`: the instant of the latest fire strictly before `now + 1 ms`,
/// when it is inside the window.
#[must_use]
pub fn cron_slot(expression: &str, now_ms: f64, window_minutes: f64, zone: Tz) -> Option<String> {
    let at = previous_instant(expression, now_ms + 1.0, zone)?;
    if now_ms >= at && now_ms - at < window_minutes * 60_000.0 {
        crate::iso_instant(at)
    } else {
        None
    }
}

/// `nextCronRuns`: the next `count` fires after `now`, in order.
#[must_use]
pub fn next_cron_runs(expression: &str, now_ms: f64, count: usize, zone: Tz) -> Vec<String> {
    let Some(schedule) = parse_schedule(expression) else {
        return Vec::new();
    };
    let Some(start_wall) = wall_floor_of_instant(now_ms, zone) else {
        return Vec::new();
    };
    // No transition near the bound means wall order is instant order, and the
    // scan can start at the bound's own wall second (the second's *other* fold
    // instant is the one case that reaches back).
    let anchor = if transition_within(zone, now_ms) {
        start_wall
            - Duration::milliseconds(MARGIN_MS as i64)
            - Duration::seconds(1)
            - Duration::milliseconds(1)
    } else {
        start_wall - Duration::seconds(1) - Duration::milliseconds(1)
    };
    let mut iter = schedule.after(&Utc.from_utc_datetime(&anchor));
    let mut found: Vec<f64> = Vec::new();
    for _ in 0..SCAN_CAP {
        let Some(candidate) = iter.next() else {
            break;
        };
        let wall = candidate.naive_utc();
        for at in instants_of(wall, zone) {
            if at > now_ms && !found.iter().any(|held| (*held - at).abs() < 0.5) {
                found.push(at);
            }
        }
        if found.len() >= count {
            found.sort_by(|left, right| {
                left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
            });
            found.truncate(count);
            let last = found.last().copied().unwrap_or(f64::MAX);
            if candidate.timestamp_millis() as f64 - MARGIN_MS > last {
                break;
            }
        }
    }
    found.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    found.truncate(count);
    found.into_iter().filter_map(crate::iso_instant).collect()
}

/// The latest matching instant strictly before `bound_ms`.
fn previous_instant(expression: &str, bound_ms: f64, zone: Tz) -> Option<f64> {
    let schedule = parse_schedule(expression)?;
    let bound = instant(bound_ms, zone)?;
    let floor = wall_floor_of(bound)?;
    // A fire inside the repeated hour has wall times *after* the bound's own
    // wall minute whose earlier instant is still before the bound; near a
    // transition the scan therefore starts above the bound's wall second.
    let anchor = if transition_within(zone, bound_ms) {
        floor + Duration::milliseconds(MARGIN_MS as i64) + Duration::seconds(1)
    } else {
        floor + Duration::seconds(1)
    };
    let mut iter = schedule.after(&Utc.from_utc_datetime(&anchor));
    let mut best: Option<f64> = None;
    for _ in 0..SCAN_CAP {
        let Some(candidate) = iter.next_back() else {
            break;
        };
        let wall = candidate.naive_utc();
        for at in instants_of(wall, zone) {
            if at < bound_ms && best.is_none_or(|held| at > held) {
                best = Some(at);
            }
        }
        if let Some(best) = best
            && candidate.timestamp_millis() as f64 + MARGIN_MS < best
        {
            break;
        }
    }
    best
}

/// Whether the zone changes offset within a day of `ms`: the fold and gap
/// cases are the only ones where wall order stops matching instant order.
fn transition_within(zone: Tz, ms: f64) -> bool {
    let offset = |at: f64| instant(at, zone).map(|at| at.offset().fix().local_minus_utc());
    match (offset(ms - MARGIN_MS), offset(ms), offset(ms + MARGIN_MS)) {
        (Some(before), Some(now), Some(after)) => before != now || now != after,
        _ => true,
    }
}

fn parse_schedule(expression: &str) -> Option<Schedule> {
    Schedule::from_str(&translate(expression)).ok()
}

/// The wall seconds of `at`, floored (the enumeration's wall grid).
fn wall_floor_of(at: DateTime<Tz>) -> Option<NaiveDateTime> {
    let wall = at.naive_local();
    wall.with_nanosecond(0)
}

/// The wall seconds of an instant in the zone, floored.
fn wall_floor_of_instant(ms: f64, zone: Tz) -> Option<NaiveDateTime> {
    wall_floor_of(instant(ms, zone)?)
}

/// Every instant a wall time names in the zone: one, two inside a fall-back
/// fold (earlier first), none inside a spring-forward gap.
fn instants_of(wall: NaiveDateTime, zone: Tz) -> Vec<f64> {
    match zone.from_local_datetime(&wall) {
        chrono::LocalResult::Single(at) => vec![at.timestamp_millis() as f64],
        chrono::LocalResult::Ambiguous(earlier, later) => vec![
            earlier.timestamp_millis() as f64,
            later.timestamp_millis() as f64,
        ],
        chrono::LocalResult::None => Vec::new(),
    }
}

fn instant(ms: f64, zone: Tz) -> Option<DateTime<Tz>> {
    if !ms.is_finite() {
        return None;
    }
    DateTime::<Utc>::from_timestamp_millis(ms.floor() as i64).map(|utc| utc.with_timezone(&zone))
}

/// The two engines number the days of the week differently: `cron-parser`
/// counts Sunday as 0 (and accepts 7 for it), the `cron` crate counts Sunday
/// as 1 and Saturday as 7. The seconds field is added here too. Names (`MON`),
/// `*` and steps need no translation.
fn translate(expression: &str) -> String {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    let day_of_week = fields
        .get(4)
        .map(|field| translate_days_of_week(field))
        .unwrap_or_else(|| "*".to_owned());
    format!(
        "0 {} {} {} {} {day_of_week}",
        fields[0], fields[1], fields[2], fields[3]
    )
}

fn translate_days_of_week(field: &str) -> String {
    field
        .split(',')
        .map(translate_days_of_week_term)
        .collect::<Vec<String>>()
        .join(",")
}

fn translate_days_of_week_term(term: &str) -> String {
    let (base, step) = match term.split_once('/') {
        Some((base, step)) => (base, Some(step)),
        None => (term, None),
    };
    let translated = if base == "*" || base == "?" {
        base.to_owned()
    } else if let Some((from, to)) = base.split_once('-') {
        match (weekday(from), weekday(to)) {
            (Some(from), Some(to)) if from <= to => format!("{from}-{to}"),
            // A wrapped range (`FRI-SUN`) is two ranges for the crate.
            (Some(from), Some(to)) => format!("{from}-7,1-{to}"),
            _ => base.to_owned(),
        }
    } else if let Some(day) = weekday(base) {
        day.to_string()
    } else {
        base.to_owned()
    };
    match step {
        Some(step) => format!("{translated}/{step}"),
        None => translated,
    }
}

/// A JavaScript day-of-week number (0 and 7 are Sunday) as the crate's (1-7).
fn weekday(value: &str) -> Option<u8> {
    let number: u8 = value.trim().parse().ok()?;
    if number > 7 {
        return None;
    }
    Some(if number == 0 || number == 7 {
        1
    } else {
        number + 1
    })
}

/// `/\bH(?:\W|$)/u`: an `H` that starts at a word boundary and is followed by
/// a non-word character or the end.
fn has_random_marker(expression: &str) -> bool {
    let bytes = expression.as_bytes();
    let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    bytes.iter().enumerate().any(|(index, byte)| {
        if *byte != b'H' {
            return false;
        }
        let left = index == 0 || !is_word(bytes[index - 1]);
        let right = bytes.get(index + 1).is_none_or(|next| !is_word(*next));
        left && right
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use chrono_tz::America::New_York;

    fn at(iso: &str) -> f64 {
        crate::parse_instant(iso).unwrap_or_else(|| panic!("{iso}"))
    }

    #[test]
    fn the_field_count_and_the_h_rule_are_checked_before_the_parser() {
        assert!(!valid_cron("0 3 * *"));
        assert!(!valid_cron("0 3 * * * *"));
        assert!(!valid_cron("H 3 * * *"));
        assert!(!valid_cron("0 3 * * H"));
        // An H inside a word is not the marker.
        assert!(valid_cron("0 3 * * MON"));
    }

    #[test]
    fn valid_five_field_expressions_parse() {
        assert!(valid_cron("0 3 * * *"));
        assert!(valid_cron("*/15 0 1,15 * 1-5"));
        assert!(valid_cron("0 0 29 2 *"));
    }

    #[test]
    fn nonsense_is_refused() {
        assert!(!valid_cron("every day at three"));
        assert!(!valid_cron("61 * * * *"));
        assert!(!valid_cron("0 24 * * *"));
    }

    #[test]
    fn a_slot_is_the_fire_inside_the_window_and_the_bounds_are_exclusive() {
        let zone = chrono_tz::UTC;
        assert_eq!(
            cron_slot("0 3 * * *", at("2026-06-15T03:00:00.000Z"), 1.0, zone).as_deref(),
            Some("2026-06-15T03:00:00.000Z")
        );
        assert_eq!(
            cron_slot("0 3 * * *", at("2026-06-15T03:01:00.000Z"), 1.0, zone),
            None
        );
        assert_eq!(
            cron_slot("0 3 * * *", at("2026-06-15T03:00:59.999Z"), 1.0, zone).as_deref(),
            Some("2026-06-15T03:00:00.000Z")
        );
        assert_eq!(
            cron_slot("0 3 * * *", at("2026-06-15T02:59:59.999Z"), 1.0, zone),
            None
        );
    }

    #[test]
    fn the_fold_resolves_a_fire_to_the_instant_on_the_bound_s_side() {
        // The repeated 01:30: before 06:30Z the latest instant at or before
        // the bound is the EDT one; at 06:31Z it is the EST one.
        assert_eq!(
            cron_slot("30 1 * * *", at("2026-11-01T06:29:00.000Z"), 60.0, New_York).as_deref(),
            Some("2026-11-01T05:30:00.000Z")
        );
        assert_eq!(
            cron_slot("30 1 * * *", at("2026-11-01T06:31:00.000Z"), 2.0, New_York).as_deref(),
            Some("2026-11-01T06:30:00.000Z")
        );
        // A wall time whose later instant is still ahead resolves to the
        // earlier one.
        assert_eq!(
            cron_slot(
                "5,30 1 * * *",
                at("2026-11-01T06:29:00.000Z"),
                30.0,
                New_York
            )
            .as_deref(),
            Some("2026-11-01T06:05:00.000Z")
        );
    }

    #[test]
    fn a_gap_fire_is_skipped_to_the_previous_day() {
        assert_eq!(
            cron_slot(
                "30 2 * * *",
                at("2026-03-08T07:10:00.000Z"),
                25.0 * 60.0,
                New_York
            )
            .as_deref(),
            Some("2026-03-07T07:30:00.000Z")
        );
        // The day-of fire does not exist: there is nothing inside a one-hour
        // window.
        assert_eq!(
            cron_slot("30 2 * * *", at("2026-03-08T07:10:00.000Z"), 60.0, New_York),
            None
        );
    }

    #[test]
    fn the_next_runs_are_ordered_and_skip_a_gap() {
        let runs = next_cron_runs("* * * * *", at("2026-11-01T05:59:00.000Z"), 3, New_York);
        assert_eq!(
            runs,
            vec![
                "2026-11-01T06:00:00.000Z",
                "2026-11-01T06:01:00.000Z",
                "2026-11-01T06:02:00.000Z"
            ]
        );
        // 02:30 does not exist on the spring-forward day.
        let runs = next_cron_runs("30 2 * * *", at("2026-03-08T06:00:00.000Z"), 1, New_York);
        assert_eq!(runs, vec!["2026-03-09T06:30:00.000Z"]);
    }
}
