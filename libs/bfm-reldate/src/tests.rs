use chrono::NaiveDate;

use super::{Granularity, english_date, english_day, resolve};

fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, dd).unwrap_or_else(|| panic!("{y}-{m}-{dd}"))
}

#[test]
fn phrases_resolve_against_the_date_they_were_said() {
    let thu = d(2023, 5, 25);
    let sun = d(2023, 5, 21);
    let cases: &[(&str, NaiveDate, NaiveDate, Granularity)] = &[
        ("yesterday", thu, d(2023, 5, 24), Granularity::Day),
        ("today", thu, thu, Granularity::Day),
        ("tomorrow", thu, d(2023, 5, 26), Granularity::Day),
        (
            "the day before yesterday",
            thu,
            d(2023, 5, 23),
            Granularity::Day,
        ),
        ("last Sunday", thu, d(2023, 5, 21), Granularity::Day),
        ("the Sunday before", thu, d(2023, 5, 21), Granularity::Day),
        ("last Sunday", sun, d(2023, 5, 14), Granularity::Day),
        ("on Friday", thu, d(2023, 5, 19), Granularity::Day),
        ("next Sunday", sun, d(2023, 5, 28), Granularity::Day),
        ("next Friday", thu, d(2023, 5, 26), Granularity::Day),
        ("this Monday", thu, d(2023, 5, 22), Granularity::Day),
        (
            "the Friday before 15 July 2023",
            thu,
            d(2023, 7, 14),
            Granularity::Day,
        ),
        (
            "the Saturday after 25 May",
            thu,
            d(2023, 5, 27),
            Granularity::Day,
        ),
        ("two weeks ago", thu, d(2023, 5, 11), Granularity::Week),
        (
            "3 days ago",
            d(2023, 3, 1),
            d(2023, 2, 26),
            Granularity::Day,
        ),
        (
            "3 days ago",
            d(2024, 3, 1),
            d(2024, 2, 27),
            Granularity::Day,
        ),
        ("a week ago", thu, d(2023, 5, 18), Granularity::Week),
        ("a few days ago", thu, d(2023, 5, 22), Granularity::Day),
        (
            "a couple of months ago",
            thu,
            d(2023, 3, 25),
            Granularity::Month,
        ),
        (
            "two years ago",
            d(2024, 2, 29),
            d(2022, 2, 28),
            Granularity::Year,
        ),
        ("in two weeks", thu, d(2023, 6, 8), Granularity::Week),
        ("last week", thu, d(2023, 5, 15), Granularity::Week),
        ("next week", thu, d(2023, 5, 29), Granularity::Week),
        ("last weekend", thu, d(2023, 5, 20), Granularity::Weekend),
        (
            "last weekend",
            d(2023, 5, 28),
            d(2023, 5, 20),
            Granularity::Weekend,
        ),
        ("this weekend", thu, d(2023, 5, 27), Granularity::Weekend),
        (
            "last month",
            d(2023, 1, 10),
            d(2022, 12, 1),
            Granularity::Month,
        ),
        (
            "next month",
            d(2023, 12, 10),
            d(2024, 1, 1),
            Granularity::Month,
        ),
        ("last year", thu, d(2022, 1, 1), Granularity::Year),
        ("last summer", thu, d(2022, 6, 1), Granularity::Season),
        (
            "last summer",
            d(2023, 7, 1),
            d(2022, 6, 1),
            Granularity::Season,
        ),
        ("last winter", thu, d(2022, 12, 1), Granularity::Season),
        (
            "last winter",
            d(2023, 1, 15),
            d(2021, 12, 1),
            Granularity::Season,
        ),
        (
            "next winter",
            d(2023, 1, 15),
            d(2023, 12, 1),
            Granularity::Season,
        ),
        ("this summer", thu, d(2023, 6, 1), Granularity::Season),
        ("in May", thu, d(2023, 5, 1), Granularity::Month),
        ("in August", thu, d(2022, 8, 1), Granularity::Month),
        ("May 2022", thu, d(2022, 5, 1), Granularity::Month),
        ("on 8 May", thu, d(2023, 5, 8), Granularity::Day),
        (
            "on 30 December",
            d(2023, 1, 2),
            d(2022, 12, 30),
            Granularity::Day,
        ),
        ("May 8th, 2021", thu, d(2021, 5, 8), Granularity::Day),
        ("2023-05-08", thu, d(2023, 5, 8), Granularity::Day),
        (
            "29 February",
            d(2024, 3, 1),
            d(2024, 2, 29),
            Granularity::Day,
        ),
        ("in 2020", thu, d(2020, 1, 1), Granularity::Year),
    ];
    for (phrase, base, want, gran) in cases {
        let got = resolve(phrase, *base).unwrap_or_else(|| panic!("{phrase} unresolved"));
        assert_eq!(
            (got.start, got.granularity),
            (*want, *gran),
            "{phrase} said {base}"
        );
    }
}

#[test]
fn a_resolved_day_names_both_the_date_and_the_phrase_it_came_from() {
    let r = resolve("last Sunday", d(2023, 5, 25)).unwrap_or_else(|| panic!("unresolved"));
    assert_eq!(r.absolute, "Sunday 21 May 2023");
    assert_eq!(r.relative.as_deref(), Some("the Sunday before 25 May 2023"));
}

#[test]
fn phrases_it_does_not_understand_resolve_to_nothing() {
    for phrase in [
        "a while back",
        "when she was young",
        "soon",
        "",
        "30 February",
    ] {
        assert_eq!(resolve(phrase, d(2023, 5, 25)), None, "{phrase}");
    }
}

#[test]
fn english_day_pins_its_exact_string() {
    assert_eq!(english_day(d(2023, 5, 25)), "Thursday 25 May 2023");
}

#[test]
fn english_date_pins_its_exact_string() {
    assert_eq!(english_date(d(2023, 5, 8)), "8 May 2023");
}
