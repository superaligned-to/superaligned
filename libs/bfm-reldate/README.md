# bfm-reldate

Turns "last Sunday" into a date, given the day it was said.

English only, rule-based, and narrow on purpose: days, weekends, weeks, months,
years and seasons, absolute or relative (`yesterday`, `next Friday`,
`3 weeks ago`, `May 2023`, `last summer`). Anything else returns `None` instead
of a guess. No NLP and no time zones, and `chrono` is the only dependency.

```rust
use bfm_reldate::chrono::NaiveDate;
use bfm_reldate::{Granularity, resolve};

let said = NaiveDate::from_ymd_opt(2023, 5, 25).unwrap();
let r = resolve("last Sunday", said).unwrap();
assert_eq!(r.granularity, Granularity::Day);
assert_eq!(r.absolute, "Sunday 21 May 2023");
assert_eq!(r.relative.as_deref(), Some("the Sunday before 25 May 2023"));
assert!(resolve("soon", said).is_none());
```

BFM uses it to pin dates in extracted memories. If you need full natural
language dates, use something bigger.

Tags: `bfm-reldate-vX.Y.Z`.
