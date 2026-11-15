# bfm-reldate

Resolves an English relative date phrase against the date it was said on.
`resolve` returns the start date, a `Granularity`, and an English description of
the absolute date and of how the phrase relates to the base date. It returns
`None` for a phrase it does not understand.

## Grammar

A leading `on`, `in`, `during`, `around`, `about`, `back`, `at` or `over` is
ignored. Matching is case-insensitive.

| Phrase                                             | Granularity |
| -------------------------------------------------- | ----------- |
| `today`, `tonight`, `this morning`                 | Day         |
| `yesterday`, `last night`, `tomorrow`              | Day         |
| `the day before yesterday`                         | Day         |
| `last Sunday`, `next Friday`, `this Monday`, `Tue` | Day         |
| `the Monday before 8 May 2023`                     | Day         |
| `8 May 2023`, `May 8`, `2023-05-08`                | Day         |
| `2 days ago`, `a couple of days ago`, `in 3 days`  | Day         |
| `last weekend`, `this weekend`, `next weekend`     | Weekend     |
| `last week`, `this week`, `next week`              | Week        |
| `3 weeks ago`, `a week later`                      | Week        |
| `last month`, `May 2023`, `2 months ago`           | Month       |
| `last year`, `2023`, `a year from now`             | Year        |
| `last summer`, `this winter`, `next spring`        | Season      |

## Examples

```rust
use bfm_reldate::{Granularity, resolve};
use chrono::NaiveDate;

let said = NaiveDate::from_ymd_opt(2023, 5, 25).unwrap();
let r = resolve("last Sunday", said).unwrap();
assert_eq!(r.granularity, Granularity::Day);
assert_eq!(r.absolute, "Sunday 21 May 2023");
assert_eq!(r.relative.as_deref(), Some("the Sunday before 25 May 2023"));
```

```rust
use bfm_reldate::{english_date, english_day, resolve};
use chrono::NaiveDate;

let d = NaiveDate::from_ymd_opt(2023, 5, 25).unwrap();
assert_eq!(english_day(d), "Thursday 25 May 2023");
assert_eq!(english_date(d), "25 May 2023");
assert!(resolve("soon", d).is_none());
```

## Releases

Versioned on its own. Tags use the prefix `bfm-reldate-v`.
