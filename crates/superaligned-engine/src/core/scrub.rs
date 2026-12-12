const KEPT_PREFIX: usize = 6;
const MIN_MASKED_LEN: usize = 16;
const MIN_RUN: usize = 32;
const MIN_SUFFIX: usize = 16;
const MIN_SEG: usize = 4;
const PREFIXES: [&str; 7] = ["sk-", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];
const SECRET_KEYS: [&str; 25] = [
    "token",
    "authtoken",
    "authorization",
    "apikey",
    "secret",
    "password",
    "credential",
    "bearer",
    "accesstoken",
    "refreshtoken",
    "idtoken",
    "devicetoken",
    "usertoken",
    "csrftoken",
    "authorizationcode",
    "devicecode",
    "usercode",
    "codeverifier",
    "clientsecret",
    "sessionid",
    "nonce",
    "assertion",
    "cookie",
    "jwt",
    "pkce",
];

fn is_tok(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn ends_value(c: char) -> bool {
    c.is_whitespace() || matches!(c, '&' | ',' | ';' | '"' | '\'')
}

fn run_end(s: &str, i: usize) -> usize {
    s[i..].find(|c| !is_tok(c)).map_or(s.len(), |n| i + n)
}

fn value_end(s: &str, i: usize) -> usize {
    s[i..].find(ends_value).map_or(s.len(), |n| i + n)
}

#[must_use]
pub fn mask_token(tok: &str) -> String {
    if tok.chars().count() < MIN_MASKED_LEN {
        return "\u{2026}".to_string();
    }
    let pre: String = tok.chars().take(KEPT_PREFIX).collect();
    format!("{pre}\u{2026}")
}

#[must_use]
pub fn is_secret_key(key: &str) -> bool {
    let k: String = key
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect();
    SECRET_KEYS.contains(&k.as_str())
}

fn jws_end(s: &str, i: usize, first_end: usize) -> Option<usize> {
    if !s[i..first_end].starts_with("eyJ") || first_end - i < MIN_SEG {
        return None;
    }
    let mut end = first_end;
    for _ in 0..2 {
        if !s[end..].starts_with('.') {
            return None;
        }
        let e = run_end(s, end + 1);
        if e - (end + 1) < MIN_SEG {
            return None;
        }
        end = e;
    }
    Some(end)
}

fn is_token_shape(run: &str) -> bool {
    run.len() >= MIN_RUN
        || PREFIXES
            .iter()
            .any(|p| run.starts_with(p) && run.len() - p.len() >= MIN_SUFFIX)
}

fn userinfo_end(s: &str, i: usize) -> Option<usize> {
    let n = s[i..].find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@'))?;
    s[i + n..].starts_with('@').then_some(i + n)
}

#[must_use]
pub fn scrub_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let Some(c) = text[i..].chars().next() else {
            break;
        };
        if !is_tok(c) {
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        let end = run_end(text, i);
        let run = &text[i..end];
        let rest = &text[end..];
        i = end;

        if run.eq_ignore_ascii_case("bearer") {
            let ws = rest.len() - rest.trim_start().len();
            let vs = end + ws;
            let ve = value_end(text, vs);
            if ws > 0 && ve > vs {
                out.push_str(run);
                out.push_str(&text[end..vs]);
                out.push_str(&mask_token(&text[vs..ve]));
                i = ve;
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("://") {
            let us = end + 3;
            if let Some(at) = userinfo_end(text, us)
                && let Some(colon) = after[..at - us].find(':')
            {
                out.push_str(run);
                out.push_str("://");
                out.push_str(&text[us..us + colon]);
                out.push_str(":\u{2026}");
                i = at;
                continue;
            }
        }
        if rest.starts_with('=') && is_secret_key(run) {
            let vs = end + 1;
            let ve = value_end(text, vs);
            if ve > vs {
                out.push_str(run);
                out.push('=');
                out.push_str(&mask_token(&text[vs..ve]));
                i = ve;
                continue;
            }
        }
        if let Some(je) = jws_end(text, end - run.len(), end) {
            out.push_str(&mask_token(&text[end - run.len()..je]));
            i = je;
            continue;
        }
        if is_token_shape(run) {
            out.push_str(&mask_token(run));
        } else {
            out.push_str(run);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: &str = "\u{2026}";

    #[test]
    fn token_shapes_are_masked_with_their_prefix() {
        assert_eq!(
            scrub_text("key sk-abcdefghij0123456789xy here"),
            format!("key sk-abc{E} here")
        );
        assert_eq!(
            scrub_text("bearer mn_0123456789abcdef0123456789abcdef01234567"),
            format!("bearer mn_012{E}")
        );
        assert_eq!(scrub_text("abc123"), "abc123");
        let masked =
            scrub_text("sk-abcdefghij0123456789xy and mn_0123456789abcdef0123456789abcdef01234567");
        assert_eq!(masked.matches(E).count(), 2);
    }

    #[test]
    fn the_key_rules_name_the_shapes() {
        assert!(is_secret_key("apiKey"));
        assert!(is_secret_key("api_key"));
        assert!(is_secret_key("api-key"));
        assert!(is_secret_key("refresh_token"));
        assert!(is_secret_key("refreshtoken"));
        assert!(is_secret_key("Authorization"));
        assert!(is_secret_key("session_id"));
        assert!(!is_secret_key("tokenId"));
        assert!(!is_secret_key("namespace"));
    }

    #[test]
    fn bearer_values_are_masked() {
        assert_eq!(
            scrub_text("Authorization: Bearer abcdefghijklmnopqrstuvwx.yz+/="),
            format!("Authorization: Bearer abcdef{E}")
        );
        assert_eq!(scrub_text("bEaReR abc"), format!("bEaReR {E}"));
        assert_eq!(scrub_text("bearer"), "bearer");
    }

    #[test]
    fn provider_keys_are_masked() {
        assert_eq!(scrub_text("ghp_0123456789abcdef0123"), format!("ghp_01{E}"));
        assert_eq!(
            scrub_text("github_pat_0123456789abcdef"),
            format!("github{E}")
        );
        assert_eq!(scrub_text("ghp_short"), "ghp_short");
        assert_eq!(
            scrub_text("(sk-abcdefghij0123456789xy)"),
            format!("(sk-abc{E})")
        );
        assert_eq!(scrub_text("sk-short"), "sk-short");
    }

    #[test]
    fn url_passwords_are_masked() {
        assert_eq!(
            scrub_text("https://user:hunter2@host/x"),
            format!("https://user:{E}@host/x")
        );
        assert_eq!(
            scrub_text("postgres://superaligned:s3cret@db:5432/superaligned?sslmode=require"),
            format!("postgres://superaligned:{E}@db:5432/superaligned?sslmode=require")
        );
        assert_eq!(scrub_text("https://host/x@y"), "https://host/x@y");
        assert_eq!(scrub_text("https://user@host/x"), "https://user@host/x");
    }

    #[test]
    fn secret_key_values_are_masked() {
        assert_eq!(
            scrub_text("host=db user=superaligned password=hunter2 dbname=superaligned"),
            format!("host=db user=superaligned password={E} dbname=superaligned")
        );
        assert_eq!(
            scrub_text("https://x/y?api_key=abc&x=1"),
            format!("https://x/y?api_key={E}&x=1")
        );
        assert_eq!(scrub_text("name=bob"), "name=bob");
        assert_eq!(scrub_text("password="), "password=");
        assert_eq!(scrub_text("token=abc,x"), format!("token={E},x"));
    }

    #[test]
    fn compact_jws_is_masked() {
        assert_eq!(
            scrub_text("jwt eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl end"),
            format!("jwt eyJhbG{E} end")
        );
        assert_eq!(scrub_text("eyJab.cde.ghij"), "eyJab.cde.ghij");
    }

    #[test]
    fn long_runs_are_masked() {
        let run = "A".repeat(32);
        assert_eq!(scrub_text(&run), format!("AAAAAA{E}"));
        assert_eq!(scrub_text(&"A".repeat(31)), "A".repeat(31));
    }

    #[test]
    fn prose_and_unicode_pass_through() {
        let s = "the quick brown fox, a naïve café — 日本語 and a-b_c.";
        assert_eq!(scrub_text(s), s);
        assert_eq!(
            scrub_text("日本 password=ключ 日本"),
            format!("日本 password={E} 日本")
        );
    }

    #[test]
    fn mask_token_keeps_a_prefix_only_for_long_tokens() {
        assert_eq!(mask_token("0123456789abcdef"), format!("012345{E}"));
        assert_eq!(mask_token("0123456789abcde"), E);
    }
}
