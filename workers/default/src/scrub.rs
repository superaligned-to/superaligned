pub const REDACTED: &str = "[REDACTED]";
pub const REDACTED_PRIVATE_KEY: &str = "[REDACTED_PRIVATE_KEY]";

const MIN_SEG: usize = 4;

const EXACT_SECRET_KEYS: &[&str] = &[
    "token",
    "authtoken",
    "authorization",
    "proxyauthorization",
    "orization",
    "apikey",
    "xapikey",
    "xauthtoken",
    "secret",
    "password",
    "passwd",
    "passphrase",
    "pgpass",
    "pgpassword",
    "credential",
    "credentials",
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
    "setcookie",
    "jwt",
    "pkce",
    "privatekey",
    "masterkey",
    "saltkey",
    "secretkey",
    "accesskey",
    "signingkey",
    "encryptionkey",
    "awsaccesskeyid",
];

const SECRET_KEY_SUFFIXES: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "apikey",
    "masterkey",
    "saltkey",
    "privatekey",
    "secretkey",
    "accesskey",
    "signingkey",
    "encryptionkey",
    "authkey",
    "webhookkey",
    "clientkey",
    "servicekey",
    "credential",
    "credentials",
    "authorization",
    "cookie",
];

const AUTH_HEADER_KEYS: &[&str] = &["authorization", "proxyauthorization"];

const ALWAYS_REDACT_HEADER_KEYS: &[&str] = &[
    "authorization",
    "proxyauthorization",
    "xapikey",
    "xauthtoken",
    "xaccesstoken",
    "xsecretkey",
];

const STANDARD_PREFIXES: &[(&str, usize)] = &[
    ("sk-", 12),
    ("sk_live_", 12),
    ("sk_test_", 12),
    ("rk_live_", 12),
    ("rk_test_", 12),
    ("github_pat_", 12),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxa-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("xapp-", 10),
    ("AIza", 16),
    ("glpat-", 12),
    ("pypi-", 16),
    ("sa_pat_", 20),
    ("sa_rt_", 20),
    ("sa_admin_", 20),
    ("sa_worker_", 20),
    ("sa_desktop_", 20),
];

const ALNUM_ONLY_PREFIXES: &[(&str, usize)] = &[
    ("ghp_", 12),
    ("gho_", 12),
    ("ghu_", 12),
    ("ghs_", 12),
    ("ghr_", 12),
    ("npm_", 16),
    ("hf_", 16),
];

const BEARER_PROSE_WORDS: &[&str] = &[
    "token",
    "tokens",
    "auth",
    "authentication",
    "authorization",
    "header",
    "headers",
    "scheme",
    "flow",
    "credential",
    "credentials",
    "prefix",
    "of",
    "mode",
];

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

#[must_use]
pub fn is_secret_key(key: &str) -> bool {
    let k = normalize_key(key);
    EXACT_SECRET_KEYS.contains(&k.as_str())
        || SECRET_KEY_SUFFIXES.iter().any(|suffix| k.ends_with(suffix))
}

fn is_auth_header_key(key: &str) -> bool {
    let k = normalize_key(key);
    AUTH_HEADER_KEYS.contains(&k.as_str())
}

fn is_always_redact_header_key(key: &str) -> bool {
    let k = normalize_key(key);
    ALWAYS_REDACT_HEADER_KEYS.contains(&k.as_str())
}

fn is_tok(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn ends_value(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '&' | ',' | ';' | '"' | '\'' | ')' | ']' | '}' | '>' | '`'
        )
}

fn ends_auth_value(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '>' | '\\' | '`'
        )
}

fn run_end(s: &str, i: usize) -> usize {
    s[i..].find(|c| !is_tok(c)).map_or(s.len(), |n| i + n)
}

fn value_end(s: &str, i: usize) -> usize {
    if s[i..].starts_with("${") {
        let rest = &s[i + 2..];
        let mut offset = 0;
        for (idx, ch) in rest.char_indices() {
            if ch == '}' {
                return i + 2 + idx + 1;
            }
            if ch.is_whitespace() || matches!(ch, '"' | '\'' | ';' | '&' | ',' | '`') {
                return i + 2 + idx;
            }
            offset = idx + ch.len_utf8();
        }
        return i + 2 + offset;
    }
    s[i..].find(ends_value).map_or(s.len(), |n| i + n)
}

fn auth_value_end(s: &str, i: usize) -> usize {
    s[i..].find(ends_auth_value).map_or(s.len(), |n| i + n)
}

fn is_already_redacted(s: &str) -> bool {
    s.starts_with(REDACTED) || s.starts_with(REDACTED_PRIVATE_KEY) || s == "***"
}

fn is_posix_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_env_var_ref(val: &str) -> bool {
    if let Some(inner) = val.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        is_posix_ident(inner)
    } else if let Some(rest) = val.strip_prefix('$') {
        is_posix_ident(rest)
    } else {
        false
    }
}

fn is_non_secret_literal(val: &str) -> bool {
    matches!(
        val.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "none" | "nil" | "undefined" | "0" | "1"
    )
}

fn is_title_case_word(val: &str) -> bool {
    let mut bytes = val.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_uppercase() && bytes.len() > 0 && bytes.all(|b| b.is_ascii_lowercase())
}

fn looks_like_credential(val: &str) -> bool {
    if val.len() >= 16 {
        return true;
    }
    let has_digit = val.bytes().any(|b| b.is_ascii_digit());
    let has_upper = val.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = val.bytes().any(|b| b.is_ascii_lowercase());
    let has_symbol = val
        .bytes()
        .any(|b| matches!(b, b'+' | b'/' | b'=' | b'_' | b'-' | b'.' | b':' | b'@'));
    let mixed_case = has_upper && has_lower && !is_title_case_word(val);
    has_digit || mixed_case || has_symbol
}

fn skip_hspace(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

fn find_closing_quote(s: &str, start: usize, quote: u8) -> (usize, bool) {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return (i, false);
        }
        if quote == b'"' && b == b'\\' {
            if i + 1 < bytes.len() && bytes[i + 1] != b'\n' && bytes[i + 1] != b'\r' {
                i += 2;
                continue;
            }
            return (i + 1, false);
        }
        if b == quote {
            return (i, true);
        }
        i += 1;
    }
    (bytes.len(), false)
}

fn find_escaped_closing_quote(s: &str, start: usize) -> (usize, bool) {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            return (i, false);
        }
        if bytes[i] == b'\\' {
            let mut k = 0;
            while i + k < bytes.len() && bytes[i + k] == b'\\' {
                k += 1;
            }
            if bytes.get(i + k) == Some(&b'"') {
                if k % 4 == 1 {
                    return (i + k - 1, true);
                }
                if k % 2 == 0 {
                    return (i + k, false);
                }
                i += k + 1;
                continue;
            }
            i += k;
            continue;
        }
        i += 1;
    }
    (bytes.len(), false)
}

fn strip_auth_scheme(s: &str) -> Option<&str> {
    for scheme in ["bearer", "basic", "token", "digest"] {
        if s.len() > scheme.len()
            && s.is_char_boundary(scheme.len())
            && s[..scheme.len()].eq_ignore_ascii_case(scheme)
        {
            let rest = &s[scheme.len()..];
            if rest.starts_with([' ', '\t']) {
                let ws_end = skip_hspace(rest, 0);
                return Some(&s[..scheme.len() + ws_end]);
            }
        }
    }
    None
}

fn is_base64_bytes(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
}

fn is_pem_body_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("Proc-Type:") || trimmed.starts_with("DEK-Info:") {
        return true;
    }
    trimmed.len() >= 16 && is_base64_bytes(trimmed)
}

fn is_short_pem_tail_line(line: &str, saw_body: bool) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() >= 16 || !is_base64_bytes(trimmed) {
        return false;
    }
    if trimmed.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    saw_body
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_digit() || matches!(b, b'+' | b'/' | b'='))
}

fn find_escaped_pem_end(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if bytes.get(i + 1) == Some(&b'"') {
                return Some(i);
            }
            if i + 1 < bytes.len() {
                i += 2;
                continue;
            }
        }
        if matches!(b, b'"' | b'\'' | b'}' | b']' | b')') {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn consume_truncated_pem_body(input: &str, body_start: usize) -> usize {
    let mut cursor = body_start;
    let mut saw_body = false;
    let mut last_body_end = body_start;

    while cursor < input.len() {
        let (line, next_cursor, has_nl) = match input[cursor..].find('\n') {
            Some(nl_rel) => (&input[cursor..cursor + nl_rel], cursor + nl_rel + 1, true),
            None => (&input[cursor..], input.len(), false),
        };
        let line_no_cr = line.strip_suffix('\r').unwrap_or(line);

        if cursor == body_start && line_no_cr.trim().is_empty() && has_nl {
            cursor = next_cursor;
            continue;
        }
        if is_pem_body_line(line_no_cr) {
            saw_body = true;
            last_body_end = cursor + line.len();
            cursor = next_cursor;
            continue;
        }
        if is_short_pem_tail_line(line_no_cr, saw_body) {
            saw_body = true;
            last_body_end = cursor + line.len();
            cursor = next_cursor;
            continue;
        }
        if line_no_cr.contains("\\n") || (cursor == body_start && !line_no_cr.trim().is_empty()) {
            if let Some(delim) = find_escaped_pem_end(line_no_cr) {
                let prefix = &line_no_cr[..delim];
                if prefix.contains("\\n")
                    || is_pem_body_line(prefix)
                    || is_short_pem_tail_line(prefix, saw_body)
                {
                    return cursor + delim;
                }
            } else if line_no_cr.contains("\\n") {
                return cursor + line.len();
            }
        }
        break;
    }

    if saw_body { last_body_end } else { body_start }
}

fn scrub_pem_private_keys(input: &str) -> String {
    if !input.contains("-----BEGIN ") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut no_more_end = false;
    while i < input.len() {
        let Some(rel) = input[i..].find("-----BEGIN ") else {
            out.push_str(&input[i..]);
            break;
        };
        let start = i + rel;
        out.push_str(&input[i..start]);
        let after_begin = start + "-----BEGIN ".len();
        let header_limit = (after_begin + 96).min(input.len());
        let mut header_end_limit = header_limit;
        while header_end_limit < input.len() && !input.is_char_boundary(header_end_limit) {
            header_end_limit += 1;
        }
        let header_window = &input[after_begin..header_end_limit];
        let Some(dash_rel) = header_window.find("-----") else {
            out.push_str("-----BEGIN ");
            i = after_begin;
            continue;
        };
        let label = &header_window[..dash_rel];
        if label.contains('\n') || !label.to_ascii_uppercase().contains("PRIVATE KEY") {
            let end_hdr = after_begin + dash_rel + 5;
            out.push_str(&input[start..end_hdr]);
            i = end_hdr;
            continue;
        }
        let body_start = after_begin + dash_rel + 5;
        let mut end_pos = None;
        if !no_more_end {
            let mut search = body_start;
            while let Some(end_rel) = input[search..].find("-----END ") {
                let end_begin = search + end_rel;
                let after_end = end_begin + "-----END ".len();
                let tail_limit = (after_end + 96).min(input.len());
                let mut end_limit = tail_limit;
                while end_limit < input.len() && !input.is_char_boundary(end_limit) {
                    end_limit += 1;
                }
                if let Some(end_dash) = input[after_end..end_limit].find("-----") {
                    let end_label = &input[after_end..after_end + end_dash];
                    if !end_label.contains('\n')
                        && end_label.to_ascii_uppercase().contains("PRIVATE KEY")
                    {
                        end_pos = Some(after_end + end_dash + 5);
                        break;
                    }
                }
                search = after_end;
            }
            if end_pos.is_none() {
                no_more_end = true;
            }
        }
        out.push_str(REDACTED_PRIVATE_KEY);
        if let Some(pos) = end_pos {
            i = pos;
            continue;
        }
        i = consume_truncated_pem_body(input, body_start);
    }
    out
}

fn uri_password_span(s: &str, us: usize) -> Option<(usize, usize)> {
    let auth_len = s[us..]
        .find(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '/' | '?' | '#' | '"' | '\'' | ')' | ']' | '}' | '>' | '<' | ',' | ';' | '`'
                )
        })
        .unwrap_or(s.len() - us);
    let authority = &s[us..us + auth_len];
    let at_rel = authority.rfind('@')?;
    let userinfo = &authority[..at_rel];
    let colon_rel = userinfo.find(':')?;
    Some((us + colon_rel + 1, us + at_rel))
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

fn sendgrid_end(s: &str, first_end: usize) -> Option<usize> {
    if !s[first_end..].starts_with('.') {
        return None;
    }
    let seg1_end = run_end(s, first_end + 1);
    if seg1_end - (first_end + 1) < 12 {
        return None;
    }
    if !s[seg1_end..].starts_with('.') {
        return None;
    }
    let seg2_end = run_end(s, seg1_end + 1);
    if seg2_end - (seg1_end + 1) < 12 {
        return None;
    }
    Some(seg2_end)
}

fn extend_dot_segments(s: &str, mut end: usize) -> usize {
    while s[end..].starts_with('.') {
        let next = run_end(s, end + 1);
        if next - (end + 1) < MIN_SEG {
            break;
        }
        end = next;
    }
    end
}

fn extend_base64_chars(s: &str, mut end: usize) -> usize {
    let bytes = s.as_bytes();
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric()
            || matches!(bytes[end], b'+' | b'/' | b'=' | b'_' | b'-'))
    {
        end += 1;
    }
    end
}

fn provider_secret_end(s: &str, start: usize, run: &str, end: usize) -> Option<usize> {
    if let Some(suffix) = run
        .strip_prefix("AKIA")
        .or_else(|| run.strip_prefix("ASIA"))
        && suffix.len() >= 16
        && suffix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Some(end);
    }
    if run.starts_with("whsec_") {
        let full_end = extend_base64_chars(s, end);
        if full_end - (start + 6) >= 12 {
            return Some(full_end);
        }
        return None;
    }
    if run.starts_with("op_") {
        let full_end = extend_dot_segments(s, end);
        let full_suffix = &s[start + 3..full_end];
        if full_suffix.len() >= 12
            && !full_suffix.contains('_')
            && full_suffix.bytes().any(|b| b.is_ascii_digit())
        {
            return Some(full_end);
        }
        return None;
    }
    if run.starts_with("ops_") {
        let full_end = extend_dot_segments(s, end);
        if full_end - (start + 4) >= 12 {
            return Some(full_end);
        }
        return None;
    }
    for &(prefix, min_suffix) in ALNUM_ONLY_PREFIXES {
        if let Some(suffix) = run.strip_prefix(prefix)
            && suffix.len() >= min_suffix
            && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Some(end);
        }
    }
    for &(prefix, min_suffix) in STANDARD_PREFIXES {
        if let Some(suffix) = run.strip_prefix(prefix)
            && suffix.len() >= min_suffix
        {
            return Some(end);
        }
    }
    None
}

fn try_scrub_secret_assignment(
    text: &str,
    key_start: usize,
    key_end: usize,
    key: &str,
    out: &mut String,
) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut j = key_end;
    let mut key_was_quoted = false;
    let mut escaped_json = false;

    if key_start > 0 {
        let prev = bytes[key_start - 1];
        if prev == b'"' || prev == b'\'' {
            if key_start >= 2 && bytes[key_start - 2] == b'\\' && prev == b'"' {
                if j + 1 < bytes.len() && bytes[j] == b'\\' && bytes[j + 1] == b'"' {
                    j += 2;
                    key_was_quoted = true;
                    escaped_json = true;
                }
            } else if j < bytes.len() && bytes[j] == prev {
                j += 1;
                key_was_quoted = true;
            }
        }
    }

    let pre_sep_end = j;
    j = skip_hspace(text, j);
    if j >= bytes.len() {
        return None;
    }
    let sep_pos = j;
    let sep = bytes[j];
    if sep == b'=' {
        if j + 1 < bytes.len() && bytes[j + 1] == b'=' {
            return None;
        }
    } else if sep == b':' {
        if j + 1 < bytes.len() && bytes[j + 1] == b':' {
            return None;
        }
    } else {
        return None;
    }

    let after_sep = sep_pos + 1;
    j = skip_hspace(text, after_sep);
    if j >= bytes.len() {
        return None;
    }
    if sep == b'=' && sep_pos == pre_sep_end && j > after_sep {
        return None;
    }

    if escaped_json && j + 1 < bytes.len() && bytes[j] == b'\\' && bytes[j + 1] == b'"' {
        let val_start = j + 2;
        let (close, found_close) = find_escaped_closing_quote(text, val_start);
        let inner = &text[val_start..close];
        if inner.is_empty() || is_already_redacted(inner) || is_env_var_ref(inner) {
            return None;
        }
        if is_auth_header_key(key)
            && let Some(scheme_prefix) = strip_auth_scheme(inner)
        {
            let rest = &inner[scheme_prefix.len()..];
            if rest.is_empty() || is_already_redacted(rest) || is_env_var_ref(rest) {
                return None;
            }
            out.push_str(&text[key_start..val_start]);
            out.push_str(scheme_prefix);
            out.push_str(REDACTED);
            if found_close {
                out.push_str("\\\"");
                return Some(close + 2);
            }
            return Some(close);
        }
        out.push_str(&text[key_start..val_start]);
        out.push_str(REDACTED);
        if found_close {
            out.push_str("\\\"");
            return Some(close + 2);
        }
        return Some(close);
    }

    if matches!(bytes[j], b'"' | b'\'') {
        let quote = bytes[j];
        let val_start = j + 1;
        let (close, found_close) = find_closing_quote(text, val_start, quote);
        let inner = &text[val_start..close];
        if inner.is_empty() || is_already_redacted(inner) || is_env_var_ref(inner) {
            return None;
        }
        if is_auth_header_key(key)
            && let Some(scheme_prefix) = strip_auth_scheme(inner)
        {
            let rest = &inner[scheme_prefix.len()..];
            if rest.is_empty() || is_already_redacted(rest) || is_env_var_ref(rest) {
                return None;
            }
            out.push_str(&text[key_start..val_start]);
            out.push_str(scheme_prefix);
            out.push_str(REDACTED);
            if found_close {
                out.push(char::from(quote));
                return Some(close + 1);
            }
            return Some(close);
        }
        out.push_str(&text[key_start..val_start]);
        out.push_str(REDACTED);
        if found_close {
            out.push(char::from(quote));
            return Some(close + 1);
        }
        return Some(close);
    }

    if is_auth_header_key(key) {
        let mut vs = j;
        if let Some(scheme_prefix) = strip_auth_scheme(&text[vs..]) {
            vs += scheme_prefix.len();
        }
        if vs >= text.len() || is_already_redacted(&text[vs..]) {
            return None;
        }
        if matches!(bytes[vs], b'"' | b'\'') {
            let quote = bytes[vs];
            let val_start = vs + 1;
            let (close, found_close) = find_closing_quote(text, val_start, quote);
            let inner = &text[val_start..close];
            if inner.is_empty() || is_already_redacted(inner) || is_env_var_ref(inner) {
                return None;
            }
            out.push_str(&text[key_start..val_start]);
            out.push_str(REDACTED);
            if found_close {
                out.push(char::from(quote));
                return Some(close + 1);
            }
            return Some(close);
        }
        let ve = auth_value_end(text, vs);
        let val = &text[vs..ve];
        if val.is_empty() || is_already_redacted(val) || is_env_var_ref(val) {
            return None;
        }
        out.push_str(&text[key_start..vs]);
        out.push_str(REDACTED);
        return Some(ve);
    }

    if is_already_redacted(&text[j..]) {
        return None;
    }

    let ve = value_end(text, j);
    let val = &text[j..ve];
    if val.is_empty()
        || is_already_redacted(val)
        || is_env_var_ref(val)
        || is_non_secret_literal(val)
    {
        return None;
    }

    if sep == b':' && !key_was_quoted && !is_always_redact_header_key(key) {
        let is_compound = key.contains('_') || key.contains('-');
        let after = skip_hspace(text, ve);
        let at_item_end = text[after..].chars().next().is_none_or(|ch| {
            matches!(
                ch,
                '\n' | '\r' | ',' | ';' | '}' | ']' | ')' | '"' | '\'' | '`'
            )
        });
        if !is_compound && !at_item_end && !looks_like_credential(val) {
            return None;
        }
    }

    out.push_str(&text[key_start..j]);
    out.push_str(REDACTED);
    Some(ve)
}

#[must_use]
pub fn scrub_text(text: &str) -> String {
    let pem_scrubbed = scrub_pem_private_keys(text);
    let text = pem_scrubbed.as_str();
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
        let start = i;
        let end = run_end(text, i);
        let run = &text[start..end];
        let rest = &text[end..];
        i = end;

        if rest.starts_with("://") {
            let us = end + 3;
            if let Some((pw_start, at_pos)) = uri_password_span(text, us) {
                let pw = &text[pw_start..at_pos];
                if !pw.is_empty() && !is_already_redacted(pw) && !is_env_var_ref(pw) {
                    out.push_str(&text[start..pw_start]);
                    out.push_str(REDACTED);
                    i = at_pos;
                    continue;
                }
            }
        }

        if is_secret_key(run)
            && let Some(next_i) = try_scrub_secret_assignment(text, start, end, run, &mut out)
        {
            i = next_i;
            continue;
        }

        if run.eq_ignore_ascii_case("bearer") {
            let vs = skip_hspace(text, end);
            if vs > end
                && vs < text.len()
                && !text[vs..].starts_with(['=', ':'])
                && !is_already_redacted(&text[vs..])
            {
                let first_byte = text.as_bytes()[vs];
                if matches!(first_byte, b'"' | b'\'') {
                    let val_start = vs + 1;
                    let (close, found_close) = find_closing_quote(text, val_start, first_byte);
                    let inner = &text[val_start..close];
                    if !inner.is_empty() && !is_already_redacted(inner) && !is_env_var_ref(inner) {
                        out.push_str(&text[start..val_start]);
                        out.push_str(REDACTED);
                        if found_close {
                            out.push(char::from(first_byte));
                            i = close + 1;
                        } else {
                            i = close;
                        }
                        continue;
                    }
                } else {
                    let ve = auth_value_end(text, vs);
                    let val = &text[vs..ve];
                    let is_prose = BEARER_PROSE_WORDS
                        .iter()
                        .any(|w| val.eq_ignore_ascii_case(w));
                    if !val.is_empty()
                        && !is_prose
                        && !is_already_redacted(val)
                        && !is_env_var_ref(val)
                    {
                        out.push_str(&text[start..vs]);
                        out.push_str(REDACTED);
                        i = ve;
                        continue;
                    }
                }
            }
        }

        if let Some(je) = jws_end(text, start, end) {
            out.push_str(REDACTED);
            i = je;
            continue;
        }

        if run == "SG"
            && let Some(se) = sendgrid_end(text, end)
        {
            out.push_str(REDACTED);
            i = se;
            continue;
        }

        if let Some(pe) = provider_secret_end(text, start, run, end) {
            out.push_str(REDACTED);
            i = pe;
            continue;
        }

        out.push_str(run);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_standard_and_compound_secret_keys_without_false_positives() {
        for key in [
            "apiKey",
            "api_key",
            "api-key",
            "OPENAI_API_KEY",
            "X-Api-Key",
            "X-Auth-Token",
            "VARCO_MASTER_KEY",
            "master_key",
            "salt_key",
            "SALT_KEY",
            "DB_PASSWORD",
            "POSTGRES_PASSWORD",
            "refresh_token",
            "GITHUB_TOKEN",
            "SUPERALIGNED_ADMIN_TOKEN",
            "STRIPE_WEBHOOK_SECRET",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY_ID",
            "Authorization",
            "Proxy-Authorization",
            "session_id",
            "PRIVATE_KEY",
        ] {
            assert!(is_secret_key(key), "expected secret key: {key}");
        }

        for key in [
            "tokenId",
            "token_id",
            "max_tokens",
            "input_tokens",
            "output_tokens",
            "session_key",
            "idempotency_key",
            "public_key",
            "namespace",
            "key",
            "name",
            "host",
            "user",
            "password_policy",
            "secret_count",
        ] {
            assert!(!is_secret_key(key), "unexpected secret key match: {key}");
        }
    }

    #[test]
    fn redacts_bearer_auth_headers_api_keys_uri_creds_assignments_and_pem_keys() {
        let sk_key = format!("{}{}", "sk-", "abcdefghij0123456789xy");
        let ghp_key = format!("{}{}", "ghp_", "0123456789abcdef0123");
        let gho_key = format!("{}{}", "gho_", "0123456789abcdef0123");
        let gh_pat = format!("{}{}", "github_pat_", "0123456789abcdef");
        let slack_bot = format!("{}{}", "xoxb-", "1234567890-abcdef123456");
        let slack_user = format!("{}{}", "xoxp-", "1234567890-abcdef123456");
        let slack_app = format!("{}{}", "xapp-", "1-A12345-67890-abcdef");
        let google_key = format!("{}{}", "AIza", "Sy0123456789abcdef0123456789abcdef0");
        let aws_key = format!("{}{}", "AKIA", "0123456789ABCDEF");
        let gitlab_pat = format!("{}{}", "glpat-", "1234567890abcdef1234");
        let own = ["pat", "rt", "admin", "desktop"]
            .map(|kind| format!("sa_{kind}_{}", "aB3_-".repeat(6)))
            .join(" ");
        let op_tok = format!("{}{}", "op_", "1234567890abcdef");
        let ops_tok = format!(
            "{}{}.{}.{}",
            "ops_", "eyJhbGciOi", "eyJzdWIiOi", "c2lnbmF0dXJl"
        );
        let jws_tok = format!("{}.{}.{}", "eyJhbGciOi", "eyJzdWIiOi", "c2lnbmF0dXJl");
        let rsa_begin = format!("-----BEGIN {}-----", "RSA PRIVATE KEY");
        let rsa_end = format!("-----END {}-----", "RSA PRIVATE KEY");
        let ssh_begin = format!("-----BEGIN {}-----", "OPENSSH PRIVATE KEY");
        let ssh_end = format!("-----END {}-----", "OPENSSH PRIVATE KEY");
        let pk_begin = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let pk_end = format!("-----END {}-----", "PRIVATE KEY");

        let pg_val = "s3cret";
        let web_val = "hunter2";
        let redis_val = "r3disval";
        let pg_uri =
            format!("postgres://superaligned:{pg_val}@db:5432/superaligned?sslmode=require");
        let multi_uri =
            format!("https://user:{web_val}@host/x and redis://:{redis_val}@cache:6379/0");

        let cases = [
            (
                format!(
                    "Authorization: Bearer {}{}",
                    "sk-", "live-secret-token-12345"
                ),
                "Authorization: Bearer [REDACTED]",
            ),
            (
                "Authorization: Basic dXNlcjpwYXNz".to_owned(),
                "Authorization: Basic [REDACTED]",
            ),
            (
                "{\"Authorization\": \"Bearer live-bearer-9911\"}".to_owned(),
                "{\"Authorization\": \"Bearer [REDACTED]\"}",
            ),
            ("bEaReR abc123".to_owned(), "bEaReR [REDACTED]"),
            (format!("key {sk_key} here"), "key [REDACTED] here"),
            (
                format!("{ghp_key} and {gho_key} and {gh_pat}"),
                "[REDACTED] and [REDACTED] and [REDACTED]",
            ),
            (
                format!("{slack_bot} {slack_user} {slack_app}"),
                "[REDACTED] [REDACTED] [REDACTED]",
            ),
            (
                format!("{google_key} {aws_key} {gitlab_pat}"),
                "[REDACTED] [REDACTED] [REDACTED]",
            ),
            (
                format!("use {own}, or sa_pat_ as a prefix"),
                "use [REDACTED] [REDACTED] [REDACTED] [REDACTED], or sa_pat_ as a prefix",
            ),
            (
                format!("{op_tok} and {ops_tok}"),
                "[REDACTED] and [REDACTED]",
            ),
            (format!("jwt {jws_tok} end"), "jwt [REDACTED] end"),
            (
                pg_uri,
                "postgres://superaligned:[REDACTED]@db:5432/superaligned?sslmode=require",
            ),
            (
                multi_uri,
                "https://user:[REDACTED]@host/x and redis://:[REDACTED]@cache:6379/0",
            ),
            (
                "VARCO_MASTER_KEY=mk_super_secret_val_99".to_owned(),
                "VARCO_MASTER_KEY=[REDACTED]",
            ),
            (
                "VARCO_MASTER_KEY=\"mk super secret val 99\"".to_owned(),
                "VARCO_MASTER_KEY=\"[REDACTED]\"",
            ),
            (
                "master_key = \"toml-secret-42\"".to_owned(),
                "master_key = \"[REDACTED]\"",
            ),
            (
                "host=db user=superaligned password=hunter2 dbname=superaligned".to_owned(),
                "host=db user=superaligned password=[REDACTED] dbname=superaligned",
            ),
            (
                "https://x/y?api_key=abc&x=1".to_owned(),
                "https://x/y?api_key=[REDACTED]&x=1",
            ),
            (
                "{\"api_key\": \"raw-key-value\", \"session_key\": \"s-1\"}".to_owned(),
                "{\"api_key\": \"[REDACTED]\", \"session_key\": \"s-1\"}",
            ),
            (
                "{\"password\": \"abc\\\"def\"}".to_owned(),
                "{\"password\": \"[REDACTED]\"}",
            ),
            (
                format!("\"{pk_begin}\\nMIIEvQIBADANBgkqh\\n{pk_end}\""),
                "\"[REDACTED_PRIVATE_KEY]\"",
            ),
            (
                "X-Api-Key: custom-header-key-99".to_owned(),
                "X-Api-Key: [REDACTED]",
            ),
            (
                format!("key:\n{rsa_begin}\nMIIEpAIBAAKCAQEA1234567890\nabcdef==\n{rsa_end}\ndone"),
                "key:\n[REDACTED_PRIVATE_KEY]\ndone",
            ),
            (
                format!("{ssh_begin}\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n{ssh_end}"),
                "[REDACTED_PRIVATE_KEY]",
            ),
            (
                format!(
                    "truncated:\n{pk_begin}\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\nggSjAgEAAoIBAQC7"
                ),
                "truncated:\n[REDACTED_PRIVATE_KEY]",
            ),
            (
                "日本 password=ключ 日本".to_owned(),
                "日本 password=[REDACTED] 日本",
            ),
        ];

        for (input, expected) in cases {
            let scrubbed = scrub_text(&input);
            assert_eq!(scrubbed, expected, "input: {input}");
            assert_eq!(
                scrub_text(&scrubbed),
                scrubbed,
                "scrub_text must be idempotent for: {input}"
            );
        }
    }

    #[test]
    fn preserves_normal_prose_code_identifiers_git_shas_and_non_secret_urls() {
        for safe in [
            "the quick brown fox, a naïve café — 日本語 and a-b_c.",
            "https://host/x@y and https://user@host/x",
            "name=bob password= token=",
            "sk-short ghp_short eyJab.cde.ghij",
            "op_write_batch_memories_and_sync_graph",
            "op_createGraphNode op_v2_migration_step op_sha256_digest",
            "npm_lifecycle_script npm_config_user_agent hf_hub_enable_hf_transfer",
            "non_openclaw_subagent_id_never_synthesizes_openclaw_dm_workspace",
            "commit 52b0e990c99f8e872ce37ee04dc30a89f3d5cb1b fixes workspace routing",
            "session_key=s1 idempotency_key=abc max_tokens=4096",
            "if token == expected && bearer == expected && secret::check() { return true; }",
            "The secret: we deploy on Fridays after tests pass.",
            "The secret: We deploy on Fridays after tests pass.",
            "The bearer of bad news arrived early.",
            "Use bearer token auth and Bearer token for the engine.",
            "Bearer header and Bearer scheme and bearer authentication mode.",
            "export API_KEY=$OPENAI_API_KEY and DB_PASSWORD=${POSTGRES_PASSWORD}",
            "use_password=false has_token=true",
            "-----BEGIN CERTIFICATE-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END CERTIFICATE-----",
        ] {
            assert_eq!(scrub_text(safe), safe, "should not alter: {safe}");
        }
    }

    #[test]
    fn redacts_edge_case_quotes_spaced_bearer_env_fallbacks_pem_truncation_and_whsec_base64() {
        let pk_begin = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let whsec_b64 = format!("{}{}", "whsec_", "AbCdEf012345+xyz/789==");
        let npm_tok = format!("{}{}", "npm_", "0123456789abcdef0123");
        let hf_tok = format!("{}{}", "hf_", "0123456789abcdef0123");

        let cases = [
            (
                "password='trailing_bs\\'".to_owned(),
                "password='[REDACTED]'",
            ),
            (
                "password=\"line1_secret\nline2_prose\"".to_owned(),
                "password=\"[REDACTED]\nline2_prose\"",
            ),
            (
                "password=\"truncated_secret_at_eof".to_owned(),
                "password=\"[REDACTED]",
            ),
            (
                "{\\\"password\\\": \\\"abc\\\\\\\"def\\\"}".to_owned(),
                "{\\\"password\\\": \\\"[REDACTED]\\\"}",
            ),
            (
                "{\\\"password\\\": \\\"abc\\\\\\\\\\\"}".to_owned(),
                "{\\\"password\\\": \\\"[REDACTED]\\\"}",
            ),
            (
                "{\\\"password\\\": \\\"truncated_escaped_val".to_owned(),
                "{\\\"password\\\": \\\"[REDACTED]",
            ),
            (
                "bearer = spaced_secret_val_1".to_owned(),
                "bearer = [REDACTED]",
            ),
            (
                "bearer : spaced_secret_val_2".to_owned(),
                "bearer : [REDACTED]",
            ),
            (
                "Authorization: Bearer 'single_quoted_tok'".to_owned(),
                "Authorization: Bearer '[REDACTED]'",
            ),
            (
                "Authorization: Bearer \"double_quoted_tok\"".to_owned(),
                "Authorization: Bearer \"[REDACTED]\"",
            ),
            (
                "Bearer \"standalone_quoted_tok\"".to_owned(),
                "Bearer \"[REDACTED]\"",
            ),
            (
                "Bearer 'standalone_single_tok'".to_owned(),
                "Bearer '[REDACTED]'",
            ),
            (
                "API_KEY=${VAR:-hardcoded_secret_99}".to_owned(),
                "API_KEY=[REDACTED]",
            ),
            ("API_KEY=$123badident".to_owned(), "API_KEY=[REDACTED]"),
            (
                format!("{{\"key\": \"{pk_begin}\\nMIIEvQIBADANBgkqh\\nMIIE\"}}\nnext line"),
                "{\"key\": \"[REDACTED_PRIVATE_KEY]\"}\nnext line",
            ),
            (
                format!(
                    "truncated:\n{pk_begin}\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\nggSjAg==\nnext step"
                ),
                "truncated:\n[REDACTED_PRIVATE_KEY]\nnext step",
            ),
            (format!("hook {whsec_b64} end"), "hook [REDACTED] end"),
            (format!("{npm_tok} {hf_tok}"), "[REDACTED] [REDACTED]"),
        ];

        for (input, expected) in cases {
            let scrubbed = scrub_text(&input);
            assert_eq!(scrubbed, expected, "input: {input}");
            assert_eq!(
                scrub_text(&scrubbed),
                scrubbed,
                "scrub_text must be idempotent for: {input}"
            );
        }

        let repeated_unclosed = format!("{pk_begin}\n").repeat(2000);
        let scrubbed_repeated = scrub_text(&repeated_unclosed);
        assert_eq!(
            scrubbed_repeated.matches(REDACTED_PRIVATE_KEY).count(),
            2000
        );
    }
}
