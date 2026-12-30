use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::Value;

const KNOWN: [(&str, &str); 14] = [
    (
        r"(?s)-----BEGIN [A-Z ]{0,40}PRIVATE KEY-----.+?-----END [A-Z ]{0,40}PRIVATE KEY-----",
        "[REDACTED_PRIVATE_KEY]",
    ),
    (
        r"(?i)(?-u:\b)([a-z][a-z0-9+.-]{1,20}://[^\s:/@]{0,200}):[^\s/@]{1,500}@",
        "${1}:[REDACTED_PASSWORD]@",
    ),
    (r"(?-u:\b)sk-[A-Za-z0-9_-]{20,}", "[REDACTED_API_KEY]"),
    (r"(?-u:\b)AIza[A-Za-z0-9_-]{35}", "[REDACTED_API_KEY]"),
    (
        r"(?-u:\b)xox[a-z]-[A-Za-z0-9-]{10,}",
        "[REDACTED_SLACK_TOKEN]",
    ),
    (
        r"(?-u:\b)glpat-[A-Za-z0-9_-]{20,}",
        "[REDACTED_GITLAB_TOKEN]",
    ),
    (
        r"(?-u:\b)(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}(?-u:\b)",
        "[REDACTED_STRIPE_KEY]",
    ),
    (
        r"(?-u:\b)gh[pousr]_[A-Za-z0-9]{20,}(?-u:\b)",
        "[REDACTED_GITHUB_TOKEN]",
    ),
    (
        r"(?-u:\b)github_pat_[A-Za-z0-9_]{20,}(?-u:\b)",
        "[REDACTED_GITHUB_TOKEN]",
    ),
    (r"(?-u:\b)AKIA[0-9A-Z]{16}(?-u:\b)", "[REDACTED_AWS_KEY]"),
    (
        r"(?-u:\b)sa_(?:pat|rt|admin|desktop|worker)_[A-Za-z0-9_-]{20,}",
        "[REDACTED_SUPERALIGNED_TOKEN]",
    ),
    (
        r"(?i)(?-u:\b)Bearer\s+[A-Za-z0-9._~+/-]{20,}=*",
        "Bearer [REDACTED_TOKEN]",
    ),
    (
        r"(^|[^A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        "${1}[REDACTED_JWT]",
    ),
    (
        r"(?-u:\b)[0-9]{3}-[0-9]{2}-[0-9]{4}(?-u:\b)",
        "[REDACTED_SSN]",
    ),
];
const ENV_VAR: &str = r#"(?-u:\b)([A-Z][A-Z0-9_]{0,60}(?:PASSWORD|PASSWD|SECRET|TOKEN|(?:API|ACCESS|SECRET|PRIVATE)_?KEY)\s?=\s?["']?)([^\s"']{6,})"#;
const FIELD: &str = r#"(?i)(?-u:\b)((?:[a-z0-9]{1,30}[_-]){0,5}(?:password|passwd|secret|token|(?:api|access|secret|private)[_-]?key)["']?\s?[:=]\s?["']?)([^\s"',;]{8,})"#;
const CARD: &str = r"(?-u:\b)(?:[0-9]{13,19}|[0-9]{4} [0-9]{4} [0-9]{4} [0-9]{1,7}|[0-9]{4}-[0-9]{4}-[0-9]{4}-[0-9]{1,7}|[0-9]{4} [0-9]{6} [0-9]{5}|[0-9]{4}-[0-9]{6}-[0-9]{5})(?-u:\b)";
const CARD_GROUP: usize = 5;

struct Rules {
    known: Vec<(Regex, &'static str)>,
    env_var: Regex,
    field: Regex,
    card: Regex,
}

fn compile() -> Result<Rules, regex::Error> {
    Ok(Rules {
        known: KNOWN
            .iter()
            .map(|(re, to)| Ok((Regex::new(re)?, *to)))
            .collect::<Result<_, regex::Error>>()?,
        env_var: Regex::new(ENV_VAR)?,
        field: Regex::new(FIELD)?,
        card: Regex::new(CARD)?,
    })
}

static RULES: LazyLock<Option<Rules>> = LazyLock::new(|| compile().ok());

fn is_reference(val: &str) -> bool {
    let low = val.to_ascii_lowercase();
    ["op:", "arn:", "process.", "$"]
        .iter()
        .any(|p| low.starts_with(p))
        || val.contains(['(', '['])
}

fn masked(caps: &Captures<'_>, is_secret: fn(&str) -> bool) -> String {
    if is_secret(&caps[2]) {
        format!("{}[REDACTED_SECRET]", &caps[1])
    } else {
        caps[0].to_owned()
    }
}

fn is_card(candidate: &str) -> bool {
    let digits: Vec<u32> = candidate.chars().filter_map(|c| c.to_digit(10)).collect();
    let head = |n: usize| digits.iter().take(n).fold(0, |acc, d| acc * 10 + d);
    let issued = matches!(head(1), 4)
        || matches!(head(2), 22..=27 | 30 | 33..=38 | 51..=55 | 65)
        || matches!(head(3), 644..=649)
        || head(4) == 6011;
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| match (i % 2, d * 2) {
            (1, twice) if twice > 9 => twice - 9,
            (1, twice) => twice,
            _ => *d,
        })
        .sum();
    issued && sum.is_multiple_of(10)
}

fn redact_cards(card: &Regex, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut last, mut at) = (0, 0);
    while let Some(m) = card.find_at(text, at) {
        if is_card(m.as_str()) {
            out.push_str(&text[last..m.start()]);
            out.push_str("[REDACTED_CARD]");
            last = m.end();
            at = m.end();
        } else if m.as_str().contains([' ', '-']) {
            at = m.start() + CARD_GROUP;
        } else {
            at = m.end();
        }
    }
    out.push_str(&text[last..]);
    out
}

#[must_use]
pub fn redact_secrets(text: &str) -> String {
    let Some(rules) = RULES.as_ref() else {
        return text.to_owned();
    };
    let mut out = text.to_owned();
    for (re, to) in &rules.known {
        out = re.replace_all(&out, *to).into_owned();
    }
    out = rules
        .env_var
        .replace_all(&out, |c: &Captures<'_>| masked(c, |v| !is_reference(v)))
        .into_owned();
    out = rules
        .field
        .replace_all(&out, |c: &Captures<'_>| {
            masked(c, |v| {
                !is_reference(v) && v.bytes().any(|b| b.is_ascii_digit())
            })
        })
        .into_owned();
    redact_cards(&rules.card, &out)
}

fn redact_in(val: &mut Value) {
    match val {
        Value::String(s) => *s = redact_secrets(s),
        Value::Array(items) => items.iter_mut().for_each(redact_in),
        Value::Object(map) => map.values_mut().for_each(redact_in),
        _ => {}
    }
}

#[must_use]
pub fn without_secrets(val: &Value) -> Option<Value> {
    let mut out = val.clone();
    redact_in(&mut out);
    (out != *val).then_some(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn known_keys_and_cards_are_removed_and_the_rest_of_the_text_stays() {
        let pem = ["BEGIN", "END"]
            .map(|x| format!("-----{x} RSA PRIVATE KEY-----"))
            .join(&format!("\n{}\n", "AB12".repeat(20)));
        let jwt = format!("eyJ{0}.{0}.{0}", "a1B2".repeat(4));
        let cases = [
            (
                format!("key sk-{} here", "a1B2".repeat(8)),
                "key [REDACTED_API_KEY] here",
            ),
            (
                format!("key AIza{}", "a1B2c3D".repeat(5)),
                "key [REDACTED_API_KEY]",
            ),
            (
                format!("use xoxb-{}-abc", "1234567890"),
                "use [REDACTED_SLACK_TOKEN]",
            ),
            (
                format!("use glpat-{}", "abcde".repeat(4)),
                "use [REDACTED_GITLAB_TOKEN]",
            ),
            (
                format!("use ghp_{}", "abcde".repeat(5)),
                "use [REDACTED_GITHUB_TOKEN]",
            ),
            (
                format!("use sa_pat_{}", "aB3_-".repeat(6)),
                "use [REDACTED_SUPERALIGNED_TOKEN]",
            ),
            (format!("sent {jwt}."), "sent [REDACTED_JWT]."),
            (pem, "[REDACTED_PRIVATE_KEY]"),
            (
                "postgres://app:s3cr3t-pw@db:5432/app".to_owned(),
                "postgres://app:[REDACTED_PASSWORD]@db:5432/app",
            ),
            (
                "DB_PASSWORD=hunterhunter".to_owned(),
                "DB_PASSWORD=[REDACTED_SECRET]",
            ),
            (
                "password: hunter22hunter".to_owned(),
                "password: [REDACTED_SECRET]",
            ),
            (
                "{\"api_key\": \"abc12345\"}".to_owned(),
                "{\"api_key\": \"[REDACTED_SECRET]\"}",
            ),
            (
                "card 4111 1111 1111 1111 123 exp".to_owned(),
                "card [REDACTED_CARD] 123 exp",
            ),
            (
                "1234 5555 5555 5555 4444".to_owned(),
                "1234 [REDACTED_CARD]",
            ),
            ("amex 3782 822463 10005".to_owned(), "amex [REDACTED_CARD]"),
        ];
        for (text, want) in cases {
            assert_eq!(redact_secrets(&text), want);
            assert_eq!(redact_secrets(want), want);
        }
    }

    #[test]
    fn ordinary_text_is_never_changed() {
        for text in [
            "Mail ada@example.test or call +1 415 555 0132",
            "created at 1765978191922",
            "order 4111111111111112",
            "password: string",
            "max_tokens: 8192",
            "the token expired",
            "https://a.test:8080/x@y",
            "API_KEY = process.env.OPENAI_API_KEY_2",
            "password: z.string().min(8)",
            "token: op://Shared/github-ci-2/credential",
            "commit 21fc5e54d1a8b3c4e5f60718293a4b5c6d7e8f90",
            "naïve café 🦀 über",
        ] {
            assert_eq!(redact_secrets(text), text);
        }
    }

    #[test]
    fn every_text_in_the_arguments_is_checked() {
        let key = format!("sk-{}", "a1B2".repeat(8));
        let args =
            json!({"operations": [{"op": "write", "content": key, "n": 1}, {"tags": [key]}]});
        assert_eq!(
            without_secrets(&args),
            Some(json!({"operations": [
                {"op": "write", "content": "[REDACTED_API_KEY]", "n": 1},
                {"tags": ["[REDACTED_API_KEY]"]},
            ]}))
        );
        assert_eq!(without_secrets(&json!({"content": "plain"})), None);
    }
}
