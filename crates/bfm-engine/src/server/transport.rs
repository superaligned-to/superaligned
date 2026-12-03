use std::collections::BTreeSet;

use crate::service::config::Config;

#[must_use]
pub fn is_api_path(pathname: &str) -> bool {
    pathname == "/v1"
        || pathname.starts_with("/v1/")
        || pathname == "/mcp"
        || pathname.starts_with("/mcp/")
}

#[derive(Clone, Debug, Default)]
pub struct GuardPolicy {
    pub hosts: BTreeSet<String>,
}

const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

#[must_use]
pub fn guard_policy_for(config: &Config) -> GuardPolicy {
    let mut hosts: BTreeSet<String> = LOOPBACK_HOSTS
        .iter()
        .map(|host| (*host).to_owned())
        .collect();
    let bind = config.listen_address.trim();
    if !bind.is_empty() && !is_wildcard_bind(bind) {
        hosts.insert(bare_hostname(bind));
    }
    let public = config
        .public_url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok());
    if let Some(host) = public.as_ref().and_then(url::Url::host_str) {
        hosts.insert(bare_hostname(host));
    }
    if let Some(allowed) = config.allowed_hosts.as_deref() {
        for raw in allowed.split(',') {
            let trimmed = raw.trim();
            if let Some(host) = hostname_of(Some(trimmed)) {
                hosts.insert(bare_hostname(&host));
            }
        }
    }
    GuardPolicy { hosts }
}

#[must_use]
pub fn hostname_of(host: Option<&str>) -> Option<String> {
    let value = host?.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(inner) = value.strip_prefix('[') {
        let end = inner.find(']')?;
        if end == 0 {
            return None;
        }
        let rest = &inner[end + 1..];
        if !rest.is_empty() && !is_port_suffix(rest) {
            return None;
        }
        return Some(inner[..end].to_lowercase());
    }
    match value.find(':') {
        None => Some(value.to_lowercase()),
        Some(colon) => {
            let name = &value[..colon];
            let port = &value[colon + 1..];
            if name.is_empty() || name.contains(':') || !is_port_digits(port) {
                return None;
            }
            Some(name.to_lowercase())
        }
    }
}

#[must_use]
pub fn host_refusal(host: Option<&str>, policy: &GuardPolicy) -> Option<String> {
    let Some(host) = host else {
        return Some("requests must carry a Host header".to_owned());
    };
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Some("requests must carry a Host header".to_owned());
    }
    let Some(hostname) = hostname_of(Some(host)) else {
        return Some(format!("Host {trimmed} is not a host this server serves"));
    };
    if policy.hosts.contains(&hostname) {
        return None;
    }
    Some(format!("Host {trimmed} is not a host this server serves"))
}

#[must_use]
pub fn absolute_form_host(target: &str) -> Option<String> {
    let lower = target.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let parsed = url::Url::parse(target).ok()?;
    Some(bare_hostname(parsed.host_str()?))
}

#[derive(Clone, Debug, Default)]
pub struct BrowserGuardInput {
    pub method: String,
    pub origin: Option<String>,
    pub host: Option<String>,
    pub sec_fetch_site: Option<String>,
}

#[must_use]
pub fn browser_guard_refusal(input: &BrowserGuardInput) -> Option<String> {
    let mutation = input.method != "GET" && input.method != "HEAD";
    if let Some(origin) = &input.origin
        && !same_origin(origin, input.host.as_deref())
    {
        return Some(format!("Origin {origin} is not this server's own origin"));
    }
    if let Some(site) = &input.sec_fetch_site {
        let site = site.trim().to_lowercase();
        if site != "same-origin" && !(site == "none" && !mutation) {
            return Some(if mutation {
                format!("Sec-Fetch-Site {site} is not same-origin; mutations may not be cross-site")
            } else {
                format!("Sec-Fetch-Site {site} is not a value this server serves")
            });
        }
    }
    None
}

#[must_use]
pub fn is_json_content_type(value: Option<&str>) -> bool {
    value
        .and_then(|value| value.split(';').next())
        .is_some_and(|head| head.trim().eq_ignore_ascii_case("application/json"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub pathname: String,
    pub search: String,
    params: Vec<(String, String)>,
}

impl ParsedUrl {
    #[must_use]
    pub fn parse(path: &str, query: &str) -> Option<Self> {
        let raw = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let parsed = url::Url::parse(&format!("http://memory.invalid{raw}")).ok()?;
        let params = parsed
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let raw_search = if query.is_empty() {
            parsed.query().unwrap_or_default()
        } else {
            query
        };
        Some(Self {
            pathname: parsed.path().to_owned(),
            search: if raw_search.is_empty() {
                String::new()
            } else {
                format!("?{raw_search}")
            },
            params,
        })
    }

    #[must_use]
    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn same_origin(origin: &str, host: Option<&str>) -> bool {
    let Ok(parsed) = url::Url::parse(origin.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    let Some(name) = parsed.host_str() else {
        return false;
    };
    let authority = match parsed.port() {
        Some(port) => format!("{name}:{port}"),
        None => name.to_owned(),
    };
    host.is_some_and(|h| h.trim().eq_ignore_ascii_case(&authority))
}

fn bare_hostname(value: &str) -> String {
    value
        .strip_prefix('[')
        .unwrap_or(value)
        .strip_suffix(']')
        .unwrap_or_else(|| value.strip_prefix('[').unwrap_or(value))
        .to_lowercase()
}

fn is_wildcard_bind(address: &str) -> bool {
    matches!(
        address
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_lowercase()
            .as_str(),
        "0.0.0.0" | "::" | "::0"
    )
}

fn is_port_suffix(value: &str) -> bool {
    value.strip_prefix(':').is_some_and(is_port_digits)
}

fn is_port_digits(port: &str) -> bool {
    (1..=5).contains(&port.len()) && port.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::{
        BrowserGuardInput, ParsedUrl, browser_guard_refusal, guard_policy_for, host_refusal,
        is_api_path,
    };

    #[test]
    fn an_origin_passes_only_when_it_is_the_host_the_request_names() {
        let of = |origin: &str, host: &str| {
            browser_guard_refusal(&BrowserGuardInput {
                method: "GET".to_owned(),
                origin: Some(origin.to_owned()),
                host: Some(host.to_owned()),
                sec_fetch_site: None,
            })
        };
        assert_eq!(of("https://bfm.test", "bfm.test"), None);
        assert_eq!(of("http://[::1]:8787", "[::1]:8787"), None);
        for (origin, host) in [
            ("http://localhost:3000", "localhost:8787"),
            ("http://127.0.0.1:8787", "localhost:8787"),
            ("https://evil.test", "bfm.test"),
            ("http://user:pw@bfm.test", "bfm.test"),
            ("null", "bfm.test"),
        ] {
            assert!(of(origin, host).is_some(), "{origin} {host}");
        }
    }

    #[test]
    fn the_public_url_admits_its_host() {
        let raw = crate::core::toml_json::parse(
            "listen_address = \"127.0.0.1\"\nauth_mode = \"tokens\"\npublic_url = \"https://bfm.test:8443\"\n",
        )
        .unwrap_or(serde_json::Value::Null);
        let cfg = crate::service::config::parse_config(&raw, &crate::core::compat::Env::new())
            .unwrap_or_else(|e| panic!("{e}"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("bfm.test:8443"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());
    }

    #[test]
    fn allowed_hosts_admits_internal_service_hosts() {
        let raw = crate::core::toml_json::parse(
            "listen_address = \"0.0.0.0\"\nauth_mode = \"tokens\"\nallowed_hosts = \"bfm, superaligned.internal:8787\"\n",
        )
        .unwrap_or(serde_json::Value::Null);
        let cfg = crate::service::config::parse_config(&raw, &crate::core::compat::Env::new())
            .unwrap_or_else(|e| panic!("{e}"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("bfm:8787"), &policy).is_none());
        assert!(host_refusal(Some("superaligned.internal:8787"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());
    }

    #[test]
    fn parses_request_url_and_classifies_local_routes() {
        let url = ParsedUrl::parse("/v1/graphs/default/nodes", "limit=10")
            .unwrap_or_else(|| panic!("valid request URL"));
        assert_eq!(url.pathname, "/v1/graphs/default/nodes");
        assert_eq!(url.get("limit"), Some("10"));
        assert!(is_api_path("/mcp"));
        assert!(is_api_path("/v1/graphs/default/nodes"));
        assert!(!is_api_path("/"));
        assert!(!is_api_path("/v1x"));
    }
}
