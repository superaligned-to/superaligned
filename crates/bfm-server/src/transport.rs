use std::collections::BTreeSet;

use bfm_service::config::Config;

#[must_use]
pub fn is_api_path(pathname: &str) -> bool {
    pathname == "/v1"
        || pathname.starts_with("/v1/")
        || pathname == "/mcp"
        || pathname.starts_with("/mcp/")
}

#[derive(Clone, Debug, Default)]
pub struct GuardPolicy {
    pub origins: BTreeSet<String>,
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
    let mut origins = BTreeSet::new();
    for origin in &config.ui_origins {
        if let Some((origin, hostname)) = origin_parts(origin) {
            origins.insert(origin);
            hosts.insert(hostname);
        }
    }
    GuardPolicy { origins, hosts }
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
    pub sec_fetch_site: Option<String>,
}

#[must_use]
pub fn browser_guard_refusal(input: &BrowserGuardInput, policy: &GuardPolicy) -> Option<String> {
    let mutation = input.method != "GET" && input.method != "HEAD";
    if let Some(origin) = &input.origin
        && !origin_allowed(origin, policy)
    {
        return Some(format!(
            "Origin {origin} is not an origin this server serves"
        ));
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

fn origin_allowed(origin: &str, policy: &GuardPolicy) -> bool {
    let value = origin.trim().to_lowercase();
    if value.is_empty() || value == "null" {
        return false;
    }
    if policy.origins.contains(&value) {
        return true;
    }
    let Ok(parsed) = url::Url::parse(&value) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some_and(is_loopback_host)
}

fn origin_parts(value: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(value).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some((
        parsed.origin().ascii_serialization().to_lowercase(),
        bare_hostname(parsed.host_str()?),
    ))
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

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[must_use]
pub fn is_exposed(listen_address: &str, container: bool) -> bool {
    container || !is_loopback_bind(listen_address)
}

#[must_use]
pub fn exposure_refusal(
    listen_address: &str,
    container: bool,
    acknowledged: bool,
) -> Option<String> {
    if !is_exposed(listen_address, container) || acknowledged {
        return None;
    }
    Some(format!(
        "refusing to serve without authentication on exposed listen address {listen_address}; bind to loopback or set BFM_AUTH_EXPOSURE_ACKNOWLEDGED=1 to acknowledge access by every reachable client"
    ))
}

#[must_use]
pub fn is_loopback_bind(address: &str) -> bool {
    let address = address.trim().trim_start_matches('[').trim_end_matches(']');
    if address.eq_ignore_ascii_case("localhost") {
        return true;
    }
    address
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::{
        BrowserGuardInput, GuardPolicy, ParsedUrl, browser_guard_refusal, exposure_refusal,
        guard_policy_for, host_refusal, is_api_path,
    };

    #[test]
    fn loopback_is_open_but_non_loopback_exposure_needs_acknowledgment() {
        assert_eq!(exposure_refusal("127.0.0.1", false, false), None);
        assert_eq!(exposure_refusal("::1", false, false), None);
        assert!(exposure_refusal("0.0.0.0", false, false).is_some());
        assert_eq!(exposure_refusal("0.0.0.0", false, true), None);
    }

    #[test]
    fn host_and_browser_guards_reject_untrusted_origins() {
        let policy = GuardPolicy::default();
        assert!(host_refusal(Some("attacker.example"), &policy).is_some());
        assert!(
            browser_guard_refusal(
                &BrowserGuardInput {
                    method: "POST".to_owned(),
                    origin: Some("https://attacker.example".to_owned()),
                    sec_fetch_site: Some("cross-site".to_owned()),
                },
                &policy,
            )
            .is_some()
        );
    }

    #[test]
    fn ui_origins_admit_their_host_and_origin() {
        let raw = bfm_core::toml_json::parse(
            "data_dir = \"/data\"\nlisten_address = \"127.0.0.1\"\nui_origins = [\"https://bfm.test:8443\"]\n",
        )
        .unwrap_or(bfm_core::js_json::JsonValue::Null);
        let cfg = bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/home/x")
            .unwrap_or_else(|e| panic!("{e}"));
        let policy = guard_policy_for(&cfg);
        assert!(host_refusal(Some("bfm.test:8443"), &policy).is_none());
        assert!(host_refusal(Some("evil.test"), &policy).is_some());
        assert!(policy.origins.contains("https://bfm.test:8443"));
    }

    #[test]
    fn parses_request_url_and_classifies_local_routes() {
        let url = ParsedUrl::parse("/v1/memories", "namespace=alpha")
            .unwrap_or_else(|| panic!("valid request URL"));
        assert_eq!(url.pathname, "/v1/memories");
        assert_eq!(url.get("namespace"), Some("alpha"));
        assert!(is_api_path("/mcp"));
        assert!(is_api_path("/v1/memories"));
        assert!(!is_api_path("/"));
        assert!(!is_api_path("/v1x"));
    }
}
