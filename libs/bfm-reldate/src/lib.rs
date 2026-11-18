#![doc = include_str!("../README.md")]

pub use chrono;

use chrono::{Datelike, Duration, Months, NaiveDate, Weekday};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granularity {
    Day,
    Weekend,
    Week,
    Month,
    Season,
    Year,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub start: NaiveDate,
    pub granularity: Granularity,
    pub absolute: String,
    pub relative: Option<String>,
}

const WEEKDAYS: [(&str, Weekday); 7] = [
    ("monday", Weekday::Mon),
    ("tuesday", Weekday::Tue),
    ("wednesday", Weekday::Wed),
    ("thursday", Weekday::Thu),
    ("friday", Weekday::Fri),
    ("saturday", Weekday::Sat),
    ("sunday", Weekday::Sun),
];

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const NUMBERS: [(&str, i64); 14] = [
    ("a", 1),
    ("an", 1),
    ("one", 1),
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
    ("ten", 10),
    ("eleven", 11),
    ("twelve", 12),
];

#[must_use]
pub fn english_day(d: NaiveDate) -> String {
    format!(
        "{} {} {} {}",
        weekday_name(d.weekday()),
        d.day(),
        month_name(d.month()),
        d.year()
    )
}

#[must_use]
pub fn english_date(d: NaiveDate) -> String {
    format!("{} {} {}", d.day(), month_name(d.month()), d.year())
}

fn weekday_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

fn month_name(m: u32) -> String {
    let name = MONTHS[(m - 1) as usize];
    let mut cs = name.chars();
    cs.next()
        .map(|c| c.to_ascii_uppercase().to_string() + cs.as_str())
        .unwrap_or_default()
}

fn weekday_of(word: &str) -> Option<Weekday> {
    let w = word.trim_end_matches('s');
    WEEKDAYS
        .iter()
        .find(|(name, _)| *name == w || (w.len() >= 3 && name.starts_with(w) && w.len() == 3))
        .map(|(_, d)| *d)
}

fn month_of(word: &str) -> Option<u32> {
    let w = word.trim_end_matches('.');
    MONTHS
        .iter()
        .position(|m| *m == w || (w.len() >= 3 && m.starts_with(w)))
        .map(|i| i as u32 + 1)
}

fn number_of(word: &str) -> Option<i64> {
    word.parse::<i64>()
        .ok()
        .filter(|n| (1..=1000).contains(n))
        .or_else(|| NUMBERS.iter().find(|(w, _)| *w == word).map(|(_, n)| *n))
}

fn before(d: NaiveDate, w: Weekday) -> NaiveDate {
    let back = (7 + d.weekday().num_days_from_monday() - w.num_days_from_monday()) % 7;
    d - Duration::days(if back == 0 { 7 } else { i64::from(back) })
}

fn after(d: NaiveDate, w: Weekday) -> NaiveDate {
    let ahead = (7 + w.num_days_from_monday() - d.weekday().num_days_from_monday()) % 7;
    d + Duration::days(if ahead == 0 { 7 } else { i64::from(ahead) })
}

fn monday(d: NaiveDate) -> NaiveDate {
    d - Duration::days(i64::from(d.weekday().num_days_from_monday()))
}

fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

fn shift_months(d: NaiveDate, n: i64) -> NaiveDate {
    if n >= 0 {
        d.checked_add_months(Months::new(n as u32)).unwrap_or(d)
    } else {
        d.checked_sub_months(Months::new((-n) as u32)).unwrap_or(d)
    }
}

fn year_start(y: i32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, 1, 1).unwrap_or(NaiveDate::MIN)
}

fn season_of(word: &str) -> Option<(&'static str, u32)> {
    match word {
        "spring" => Some(("spring", 3)),
        "summer" => Some(("summer", 6)),
        "autumn" | "fall" => Some(("autumn", 9)),
        "winter" => Some(("winter", 12)),
        _ => None,
    }
}

fn season_start(year: i32, month: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(NaiveDate::MIN)
}

fn season_containing(d: NaiveDate) -> NaiveDate {
    let (y, m) = (d.year(), d.month());
    match m {
        3..=5 => season_start(y, 3),
        6..=8 => season_start(y, 6),
        9..=11 => season_start(y, 9),
        12 => season_start(y, 12),
        _ => season_start(y - 1, 12),
    }
}

fn season_label(start: NaiveDate, name: &str) -> String {
    if name == "winter" {
        format!("winter {}/{}", start.year(), (start.year() + 1) % 100)
    } else {
        format!("{name} {}", start.year())
    }
}

fn day(start: NaiveDate, relative: Option<String>) -> Resolved {
    Resolved {
        start,
        granularity: Granularity::Day,
        absolute: english_day(start),
        relative,
    }
}

fn tokens(phrase: &str) -> Vec<String> {
    phrase
        .to_lowercase()
        .replace([',', '.', '!', '?'], " ")
        .replace("'s", "")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn strip_lead(mut t: &[String]) -> &[String] {
    while let Some(first) = t.first() {
        if [
            "on", "in", "during", "around", "about", "back", "at", "over",
        ]
        .contains(&first.as_str())
        {
            t = &t[1..];
        } else {
            break;
        }
    }
    t
}

fn day_of_month(word: &str) -> Option<u32> {
    let w = word
        .trim_end_matches("st")
        .trim_end_matches("nd")
        .trim_end_matches("rd")
        .trim_end_matches("th");
    w.parse::<u32>().ok().filter(|d| (1..=31).contains(d))
}

fn year_of(word: &str) -> Option<i32> {
    word.parse::<i32>()
        .ok()
        .filter(|y| (1900..=2200).contains(y))
}

/// `8 May [2023]`, `May 8[, 2023]`, `2023-05-08`; the year, when missing, is the latest not after `base`.
fn explicit_date(t: &[String], base: NaiveDate) -> Option<(NaiveDate, usize)> {
    if let Some(first) = t.first()
        && let Ok(d) = NaiveDate::parse_from_str(first, "%Y-%m-%d")
    {
        return Some((d, 1));
    }
    let (dd, mm, used) = match (t.first(), t.get(1)) {
        (Some(a), Some(b)) => match (day_of_month(a), month_of(b), month_of(a), day_of_month(b)) {
            (Some(d), Some(m), _, _) => (d, m, 2),
            (_, _, Some(m), Some(d)) => (d, m, 2),
            _ => return None,
        },
        _ => return None,
    };
    let (year, used) = match t.get(used).and_then(|w| year_of(w)) {
        Some(y) => (y, used + 1),
        None => {
            let this = NaiveDate::from_ymd_opt(base.year(), mm, dd)?;
            (
                if this > base {
                    base.year() - 1
                } else {
                    base.year()
                },
                used,
            )
        }
    };
    NaiveDate::from_ymd_opt(year, mm, dd).map(|d| (d, used))
}

fn unit_back(n: i64, unit: &str, base: NaiveDate, sign: i64) -> Option<Resolved> {
    let unit = unit.trim_end_matches('s');
    let dir = if sign < 0 { "before" } else { "after" };
    let count = match n {
        1 => format!("a {unit}"),
        _ => format!("{n} {unit}s"),
    };
    let relative = Some(format!("{count} {dir} {}", english_date(base)));
    let (start, granularity) = match unit {
        "day" => (base + Duration::days(sign * n), Granularity::Day),
        "week" => (base + Duration::days(sign * 7 * n), Granularity::Week),
        "month" => (shift_months(base, sign * n), Granularity::Month),
        "year" => (shift_months(base, sign * 12 * n), Granularity::Year),
        _ => return None,
    };
    let absolute = match granularity {
        Granularity::Day => english_day(start),
        Granularity::Week => format!("around {}", english_date(start)),
        Granularity::Month => format!("{} {}", month_name(start.month()), start.year()),
        _ => start.year().to_string(),
    };
    Some(Resolved {
        start,
        granularity,
        absolute,
        relative,
    })
}

/// Resolves a time phrase as it was said, against the date it was said on. `None` when the
/// phrase is not one this understands; the caller then keeps whatever it had.
#[must_use]
pub fn resolve(phrase: &str, base: NaiveDate) -> Option<Resolved> {
    let all = tokens(phrase);
    let t = strip_lead(&all);
    let words: Vec<&str> = t.iter().map(String::as_str).collect();
    let based = english_date(base);
    match words.as_slice() {
        ["today"] | ["tonight"] | ["this", "morning" | "afternoon" | "evening"] => {
            return Some(day(base, None));
        }
        ["yesterday"] | ["last", "night"] => {
            return Some(day(
                base - Duration::days(1),
                Some(format!("the day before {based}")),
            ));
        }
        ["the", "day", "before", "yesterday"] => {
            return Some(day(
                base - Duration::days(2),
                Some(format!("two days before {based}")),
            ));
        }
        ["tomorrow"] => {
            return Some(day(
                base + Duration::days(1),
                Some(format!("the day after {based}")),
            ));
        }
        ["last" | "past", "weekend"] | ["this", "past", "weekend"] => {
            let start = monday(base) - Duration::days(2);
            return Some(Resolved {
                start,
                granularity: Granularity::Weekend,
                absolute: format!("the weekend of {}", english_date(start)),
                relative: Some(format!("the weekend before {based}")),
            });
        }
        ["this", "weekend"] | ["next", "weekend"] => {
            let start = monday(base) + Duration::days(if words[0] == "this" { 5 } else { 12 });
            return Some(Resolved {
                start,
                granularity: Granularity::Weekend,
                absolute: format!("the weekend of {}", english_date(start)),
                relative: Some(format!(
                    "the weekend {} {based}",
                    if words[0] == "this" {
                        "of the week of"
                    } else {
                        "after"
                    }
                )),
            });
        }
        [rel @ ("last" | "this" | "next"), "week"] => {
            let shift = match *rel {
                "last" => -7,
                "next" => 7,
                _ => 0,
            };
            let start = monday(base) + Duration::days(shift);
            return Some(Resolved {
                start,
                granularity: Granularity::Week,
                absolute: format!("the week of {}", english_date(start)),
                relative: Some(match *rel {
                    "last" => format!("the week before {based}"),
                    "next" => format!("the week after {based}"),
                    _ => format!("the week of {based}"),
                }),
            });
        }
        [rel @ ("last" | "this" | "next"), "month"] => {
            let shift = match *rel {
                "last" => -1,
                "next" => 1,
                _ => 0,
            };
            let start = shift_months(first_of_month(base), shift);
            return Some(Resolved {
                start,
                granularity: Granularity::Month,
                absolute: format!("{} {}", month_name(start.month()), start.year()),
                relative: Some(match *rel {
                    "last" => format!("the month before {based}"),
                    "next" => format!("the month after {based}"),
                    _ => format!("the month of {based}"),
                }),
            });
        }
        [rel @ ("last" | "this" | "next"), "year"] => {
            let y = base.year()
                + match *rel {
                    "last" => -1,
                    "next" => 1,
                    _ => 0,
                };
            return Some(Resolved {
                start: year_start(y),
                granularity: Granularity::Year,
                absolute: y.to_string(),
                relative: Some(match *rel {
                    "last" => format!("the year before {}", base.year()),
                    "next" => format!("the year after {}", base.year()),
                    _ => format!("the year of {based}"),
                }),
            });
        }
        _ => {}
    }

    if let [rel @ ("last" | "this" | "next" | "past"), season] = words.as_slice()
        && let Some((name, _)) = season_of(season)
    {
        let current = season_containing(base);
        let named_start = |y: i32| {
            let (_, m) = season_of(name).unwrap_or(("", 1));
            season_start(y, m)
        };
        let start = match *rel {
            "this" => {
                if name == "winter" && base.month() <= 2 {
                    named_start(base.year() - 1)
                } else {
                    named_start(base.year())
                }
            }
            "next" => {
                let s = named_start(base.year());
                if s > base {
                    s
                } else {
                    named_start(base.year() + 1)
                }
            }
            _ => {
                let mut s = named_start(base.year());
                while s >= current {
                    s = named_start(s.year() - 1);
                }
                s
            }
        };
        let verb = match *rel {
            "next" => "next",
            "this" => "this",
            _ => "last",
        };
        return Some(Resolved {
            start,
            granularity: Granularity::Season,
            absolute: season_label(start, name),
            relative: Some(format!("{verb} {name}, said {based}")),
        });
    }

    if let [rel @ ("last" | "this" | "next" | "past"), wd] = words.as_slice()
        && let Some(w) = weekday_of(wd)
    {
        let name = weekday_name(w);
        return Some(match *rel {
            "next" => day(after(base, w), Some(format!("the {name} after {based}"))),
            "this" => {
                let d = monday(base) + Duration::days(i64::from(w.num_days_from_monday()));
                day(d, Some(format!("the {name} of the week of {based}")))
            }
            _ => day(before(base, w), Some(format!("the {name} before {based}"))),
        });
    }

    if let ["the", wd, dir @ ("before" | "after"), rest @ ..] = words.as_slice()
        && let Some(w) = weekday_of(wd)
    {
        let rest: Vec<String> = rest.iter().map(|s| (*s).to_owned()).collect();
        let anchor = if rest.is_empty() {
            Some(base)
        } else {
            explicit_date(&rest, base).map(|(d, _)| d)
        };
        let anchor = anchor?;
        let name = weekday_name(w);
        let d = if *dir == "before" {
            before(anchor, w)
        } else {
            after(anchor, w)
        };
        return Some(day(
            d,
            Some(format!("the {name} {dir} {}", english_date(anchor))),
        ));
    }

    if let [wd] = words.as_slice()
        && let Some(w) = weekday_of(wd)
    {
        let name = weekday_name(w);
        return Some(day(
            before(base, w),
            Some(format!("the {name} before {based}")),
        ));
    }

    if let [n, unit, dir @ ("ago" | "before" | "earlier")] = words.as_slice()
        && let Some(n) = number_of(n)
    {
        let _ = dir;
        return unit_back(n, unit, base, -1);
    }
    if let ["a", "couple" | "few", ..] = words.as_slice() {
        let n = if words[1] == "couple" { 2 } else { 3 };
        let rest: Vec<&str> = words
            .iter()
            .skip(2)
            .filter(|w| **w != "of")
            .copied()
            .collect();
        if let [unit, "ago"] = rest.as_slice() {
            return unit_back(n, unit, base, -1);
        }
    }
    let ahead = matches!(all.first().map(String::as_str), Some("in" | "within"));
    if let [n, unit, "from", "now"] | [n, unit, "later"] = words.as_slice()
        && let Some(n) = number_of(n)
    {
        return unit_back(n, unit, base, 1);
    }
    if ahead
        && let [n, unit] = words.as_slice()
        && let Some(n) = number_of(n)
    {
        return unit_back(n, unit, base, 1);
    }

    if let Some((d, used)) = explicit_date(t, base)
        && used == t.len()
    {
        return Some(day(d, None));
    }

    match words.as_slice() {
        [m] | [m, _] if month_of(m).is_some() => {
            let month = month_of(m)?;
            let year = match words.get(1) {
                Some(y) => year_of(y)?,
                None => {
                    if month <= base.month() {
                        base.year()
                    } else {
                        base.year() - 1
                    }
                }
            };
            let start = NaiveDate::from_ymd_opt(year, month, 1)?;
            Some(Resolved {
                start,
                granularity: Granularity::Month,
                absolute: format!("{} {}", month_name(month), year),
                relative: None,
            })
        }
        [y] if year_of(y).is_some() => {
            let y = year_of(y)?;
            Some(Resolved {
                start: year_start(y),
                granularity: Granularity::Year,
                absolute: y.to_string(),
                relative: None,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
