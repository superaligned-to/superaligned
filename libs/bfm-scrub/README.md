# bfm-scrub

Masks credential-shaped text before it reaches a log line. It has no
dependencies and uses no regex.

```rust
use bfm_scrub::scrub_text;

assert_eq!(
    scrub_text("postgres://bfm:s3cret@db/bfm password=hunter2"),
    "postgres://bfm:\u{2026}@db/bfm password=\u{2026}"
);
```

`mask_token` keeps a 6-character prefix and `…` for tokens of 16 or more
characters, and returns `…` alone for shorter ones. `is_secret_key` tells
whether a key names credential material, ignoring case, `-` and `_`.

## Rules

A token run is a maximal run of `[A-Za-z0-9_-]`. The scan is left to right and
masks each byte at most once.

- A run of 32 or more characters.
- `sk-`, `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_` or `github_pat_` followed by 16
  or more characters.
- A compact JWS: `eyJ` and three dot-separated segments of 4 or more.
- The value after `Bearer` and whitespace, in any case.
- The password in `scheme://user:pass@`; the output is `user:…@`.
- The value of `key=value` when `is_secret_key(key)` is true. The value ends at
  whitespace or one of `& , ; " '`.

## Not detected

Short secrets without a secret key name, secrets in `key: value` or JSON form,
URL passwords with no `user:`, and shapes from other providers.

## Releases

Tags use the prefix `bfm-scrub-v`, such as `bfm-scrub-v0.1.0`.
