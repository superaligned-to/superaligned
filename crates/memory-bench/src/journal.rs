//! The request-journal format.
//!
//! A journal is a list of named HTTP requests with, optionally, the response
//! the Node oracle recorded for each one. Two artefacts use it:
//!
//! - **Fixture corpora** (`fixtures/wire/*.json`): every entry carries the
//!   recorded response. The Node recorder (`apps/server/test/golden/`) writes
//!   them; the runner replays the requests against a live engine and diffs the
//!   answer against the recording ([`crate::diff`]).
//! - **Synthetic journeys** (`memory-bench workload --journey-out`): entries
//!   carry no response. The runner sends the same requests to two engines and
//!   diffs their answers against each other (the differential shadow shape).
//!
//! # Volatility
//!
//! Values that differ between two runs of the same engine (ids the server
//! generates, timestamps, cursors, tokens) must not make a fixture unstable or
//! a comparison false. Two mechanisms express that, and only these two:
//!
//! - **Placeholders** in a recorded body: the string `"<volatile:id>"`,
//!   `"<volatile:timestamp>"`, `"<volatile:token>"`, `"<volatile:string>"`,
//!   `"<volatile:number>"`, `"<volatile:boolean>"`, `"<volatile:null>"`,
//!   `"<volatile:array>"` or `"<volatile:object>"`. The recorder replaces the
//!   volatile value with the placeholder when it writes the fixture, which is
//!   also what keeps a fixture byte-stable across regenerations and free of
//!   real ids, timestamps and credentials. The
//!   comparator accepts any value of the placeholder's class.
//! - **Declared paths** (`normalize.volatile` / `normalize.unordered`): body
//!   paths at which both sides are compared by shape (a journey has no
//!   recorded body to place a placeholder in). Path syntax below.
//!
//! # Body paths
//!
//! Paths are dot-separated segments relative to the response body:
//! `nextCursor`, `items[*].id`, `trace[0].score`. `*` matches any one segment;
//! a trailing `[*]` matches any array index. Keys containing `.` are not
//! addressable; no field of the wire contract needs that.
//!
//! # Secrets
//!
//! A recorded request may carry `"<secret:name>"` in a header value, the path
//! or a string in the body instead of a credential. The replayer substitutes
//! the value it was given for `name` (`--secret name=value`); a fixture never
//! holds the credential itself. A `<secret:...>` reference that survives into
//! a request the replayer cannot resolve is a hard error, never an empty
//! value.

use std::fmt;

use memory_core::js_json::JsonValue;

/// The format version this module reads and writes.
pub const JOURNAL_VERSION: u32 = 1;

/// The class a `"<volatile:CLASS>"` placeholder asserts. The recorder's writer
/// and this reader agree on exactly this set; `fixtures/README.md` documents it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceholderClass {
    /// Any non-empty string: a generated id.
    Id,
    /// Any non-empty string: a credential or other token that must not be recorded.
    Token,
    /// A string shaped like an ISO-8601 timestamp.
    Timestamp,
    /// Any string.
    String,
    /// Any JSON number.
    Number,
    /// Any JSON boolean.
    Boolean,
    /// JSON null.
    Null,
    /// Any array.
    Array,
    /// Any object.
    Object,
}

impl PlaceholderClass {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            PlaceholderClass::Id => "id",
            PlaceholderClass::Token => "token",
            PlaceholderClass::Timestamp => "timestamp",
            PlaceholderClass::String => "string",
            PlaceholderClass::Number => "number",
            PlaceholderClass::Boolean => "boolean",
            PlaceholderClass::Null => "null",
            PlaceholderClass::Array => "array",
            PlaceholderClass::Object => "object",
        }
    }

    /// The class a `"<volatile:NAME>"` string names, if it is one.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "id" => Some(PlaceholderClass::Id),
            "token" => Some(PlaceholderClass::Token),
            "timestamp" => Some(PlaceholderClass::Timestamp),
            "string" => Some(PlaceholderClass::String),
            "number" => Some(PlaceholderClass::Number),
            "boolean" => Some(PlaceholderClass::Boolean),
            "null" => Some(PlaceholderClass::Null),
            "array" => Some(PlaceholderClass::Array),
            "object" => Some(PlaceholderClass::Object),
            _ => None,
        }
    }

    /// Whether `value` is an acceptable instance of the class. The message
    /// names what was expected and what arrived, because the caller's diff
    /// carries it to the failing lane.
    pub fn accepts(self, value: &JsonValue) -> Result<(), String> {
        let ok = match self {
            PlaceholderClass::Id | PlaceholderClass::Token => matches!(
                value,
                JsonValue::String(text) if !text.is_empty()
            ),
            PlaceholderClass::Timestamp => matches!(
                value,
                JsonValue::String(text) if is_iso_timestamp(text)
            ),
            PlaceholderClass::String => matches!(value, JsonValue::String(_)),
            PlaceholderClass::Number => matches!(value, JsonValue::Number(_)),
            PlaceholderClass::Boolean => matches!(value, JsonValue::Bool(_)),
            PlaceholderClass::Null => matches!(value, JsonValue::Null),
            PlaceholderClass::Array => matches!(value, JsonValue::Array(_)),
            PlaceholderClass::Object => matches!(value, JsonValue::Object(_)),
        };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "expected <volatile:{}>, got {}",
                self.name(),
                kind_of(value)
            ))
        }
    }
}

/// The class of a value written as `"<volatile:CLASS>"`, if the string is one.
#[must_use]
pub fn placeholder_class(text: &str) -> Option<PlaceholderClass> {
    let inner = text.strip_prefix("<volatile:")?.strip_suffix('>')?;
    PlaceholderClass::parse(inner)
}

/// `class` as a placeholder string, the exact form the recorder writes.
#[must_use]
pub fn placeholder_text(class: PlaceholderClass) -> String {
    format!("<volatile:{}>", class.name())
}

/// The value's JSON kind, named the way a report reads.
#[must_use]
pub fn kind_of(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

/// Whether `text` looks like the timestamps the servers emit (`…Z` or an
/// offset, seconds and an optional fractional part). A shape check, not a
/// calendar: its job is to catch a field changing class, not to be a parser.
#[must_use]
pub fn is_iso_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    // YYYY-MM-DDTHH:MM:SS
    let fixed = b"0000-00-00T00:00:00";
    if bytes.len() < fixed.len() {
        return false;
    }
    for (index, expected) in fixed.iter().enumerate() {
        let actual = bytes[index];
        if *expected == b'0' {
            if !actual.is_ascii_digit() {
                return false;
            }
        } else if actual != *expected {
            return false;
        }
    }
    let mut rest = &text[fixed.len()..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.len()
            - fraction
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        if digits == 0 {
            return false;
        }
        rest = &fraction[digits..];
    }
    if rest == "Z" {
        return true;
    }
    // ±HH:MM
    if rest.len() == 6 {
        let signs = rest.as_bytes()[0];
        if signs == b'+' || signs == b'-' {
            let tail = &rest[1..];
            return tail.as_bytes().iter().enumerate().all(|(index, byte)| {
                if index == 2 {
                    *byte == b':'
                } else {
                    byte.is_ascii_digit()
                }
            });
        }
    }
    false
}

/// Whether `pattern` (a body path, `*` and `[*]` allowed) matches `path`.
#[must_use]
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.split('.').collect();
    let path_segments: Vec<&str> = path.split('.').collect();
    pattern_segments.len() == path_segments.len()
        && pattern_segments
            .iter()
            .zip(path_segments.iter())
            .all(|(pattern, path)| segment_matches(pattern, path))
}

fn segment_matches(pattern: &str, path: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(name) = pattern.strip_suffix("[*]") {
        return path
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('[') && rest.ends_with(']') && rest.len() > 2);
    }
    pattern == path
}

/// Finds the first `<secret:NAME>` reference in `text`.
#[must_use]
pub fn find_secret_ref(text: &str) -> Option<String> {
    let start = text.find("<secret:")?;
    let rest = &text[start + "<secret:".len()..];
    let end = rest.find('>')?;
    Some(rest[..end].to_owned())
}

/// Replaces every `<secret:NAME>` in `text` with the value `lookup` returns
/// for `NAME`. A reference with no value is an error: a replay that cannot
/// present the recorded credential must fail loudly, never quietly send the
/// placeholder.
pub fn substitute_secrets<E>(
    text: &str,
    lookup: &mut impl FnMut(&str) -> Result<String, E>,
) -> Result<String, String>
where
    E: fmt::Display,
{
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<secret:") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<secret:".len()..];
        let Some(end) = after.find('>') else {
            return Err(format!("unterminated secret reference in {text:?}"));
        };
        let name = &after[..end];
        let value = lookup(name)
            .map_err(|error| format!("no value supplied for <secret:{name}> ({error})"))?;
        out.push_str(&value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// One recorded HTTP request.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    /// The headers the scenario cares about, in recorded order. Names are
    /// lowercase; values may carry `<secret:NAME>`.
    pub headers: Vec<(String, String)>,
    /// A JSON body, or `None` when the request sent no body.
    pub body: Option<JsonValue>,
}

/// A response body: exactly one of empty, parsed JSON or raw text.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Empty,
    Json(JsonValue),
    Text(String),
}

impl Body {
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Body::Empty => "empty",
            Body::Json(_) => "json",
            Body::Text(_) => "text",
        }
    }
}

/// The recorded (or live) answer to a [`Request`].
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    /// The named header set this journal asserts, in recorded order.
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

/// Normalization a journey declares (fixtures express the same thing with
/// placeholders inside the recorded body). Paths are body-relative.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Normalize {
    pub volatile: Vec<String>,
    pub unordered: Vec<String>,
    /// Float paths compared within `ulp` units in the last place. The two
    /// engines' `ln` implementations disagree in the last mantissa bit, so a
    /// ranking score is asserted within one ULP — never wider, so a real score
    /// change still fails.
    pub tolerance: Vec<Tolerance>,
}

/// One float tolerance rule: at `path`, numbers within `ulp` are equal.
#[derive(Clone, Debug, PartialEq)]
pub struct Tolerance {
    pub path: String,
    pub ulp: u64,
}

/// One journal entry: a request, the recorded answer when there is one, and
/// the normalization the comparison applies.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub request: Request,
    /// `Some` in a recorded fixture, `None` in a journey.
    pub response: Option<Response>,
    pub normalize: Normalize,
}

/// Oracle provenance: which Node implementation recorded the fixture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Oracle {
    pub commit: Option<String>,
    pub node: Option<String>,
}

/// Corpus provenance: the seeded workload the fixture was recorded against.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Corpus {
    pub name: Option<String>,
    pub seed: Option<f64>,
    pub records: Option<f64>,
}

/// A parsed journal.
#[derive(Clone, Debug, PartialEq)]
pub struct Journal {
    pub version: u32,
    pub generated_by: String,
    pub scenario: String,
    pub oracle: Oracle,
    pub corpus: Corpus,
    pub entries: Vec<Entry>,
}

/// A journal that cannot be read, with the path of the offending field.
#[derive(Clone, Debug)]
pub struct JournalError {
    message: String,
}

impl JournalError {
    fn at(path: &str, message: impl fmt::Display) -> Self {
        JournalError {
            message: format!("{path}: {message}"),
        }
    }
}

impl fmt::Display for JournalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for JournalError {}

fn field<'a>(value: &'a JsonValue, key: &str, path: &str) -> Result<&'a JsonValue, JournalError> {
    value
        .get(key)
        .ok_or_else(|| JournalError::at(path, format!("missing {key}")))
}

fn string(value: &JsonValue, path: &str) -> Result<String, JournalError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| JournalError::at(path, "expected a string"))
}

fn array<'a>(value: &'a JsonValue, path: &str) -> Result<&'a [JsonValue], JournalError> {
    value
        .as_array()
        .ok_or_else(|| JournalError::at(path, "expected an array"))
}

fn number(value: &JsonValue, path: &str) -> Result<f64, JournalError> {
    value
        .as_f64()
        .ok_or_else(|| JournalError::at(path, "expected a number"))
}

fn optional_string(value: &JsonValue, path: &str) -> Result<Option<String>, JournalError> {
    match value {
        JsonValue::Null => Ok(None),
        JsonValue::String(text) => Ok(Some(text.clone())),
        _ => Err(JournalError::at(path, "expected a string or null")),
    }
}

fn header_list(value: &JsonValue, path: &str) -> Result<Vec<(String, String)>, JournalError> {
    let mut headers = Vec::new();
    for (index, pair) in array(value, path)?.iter().enumerate() {
        let at = format!("{path}[{index}]");
        let pair = array(pair, &at)?;
        if pair.len() != 2 {
            return Err(JournalError::at(&at, "a header is a [name, value] pair"));
        }
        headers.push((
            string(&pair[0], &format!("{at}[0]"))?.to_lowercase(),
            string(&pair[1], &format!("{at}[1]"))?,
        ));
    }
    Ok(headers)
}

fn string_list(value: &JsonValue, path: &str) -> Result<Vec<String>, JournalError> {
    array(value, path)?
        .iter()
        .enumerate()
        .map(|(index, item)| string(item, &format!("{path}[{index}]")))
        .collect()
}

fn parse_body(value: &JsonValue, path: &str) -> Result<Body, JournalError> {
    let kind = string(field(value, "type", path)?, &format!("{path}.type"))?;
    match kind.as_str() {
        "empty" => Ok(Body::Empty),
        "json" => Ok(Body::Json(field(value, "value", path)?.clone())),
        "text" => Ok(Body::Text(string(
            field(value, "value", path)?,
            &format!("{path}.value"),
        )?)),
        other => Err(JournalError::at(
            &format!("{path}.type"),
            format!("unknown body type {other:?} (empty|json|text)"),
        )),
    }
}

fn parse_request(value: &JsonValue, path: &str) -> Result<Request, JournalError> {
    Ok(Request {
        method: string(field(value, "method", path)?, &format!("{path}.method"))?.to_uppercase(),
        path: string(field(value, "path", path)?, &format!("{path}.path"))?,
        headers: header_list(field(value, "headers", path)?, &format!("{path}.headers"))?,
        body: match value.get("body") {
            None | Some(JsonValue::Null) => None,
            Some(body) => Some(body.clone()),
        },
    })
}

fn parse_response(value: &JsonValue, path: &str) -> Result<Response, JournalError> {
    let status = number(field(value, "status", path)?, &format!("{path}.status"))?;
    if !(0.0..=999.0).contains(&status) || status.fract() != 0.0 {
        return Err(JournalError::at(
            &format!("{path}.status"),
            "expected an integer HTTP status",
        ));
    }
    Ok(Response {
        status: status as u16,
        headers: header_list(field(value, "headers", path)?, &format!("{path}.headers"))?,
        body: parse_body(field(value, "body", path)?, &format!("{path}.body"))?,
    })
}

fn parse_normalize(value: &JsonValue, path: &str) -> Result<Normalize, JournalError> {
    let list = |key: &str| -> Result<Vec<String>, JournalError> {
        match value.get(key) {
            None | Some(JsonValue::Null) => Ok(Vec::new()),
            Some(found) => string_list(found, &format!("{path}.{key}")),
        }
    };
    let tolerance = match value.get("tolerance") {
        None | Some(JsonValue::Null) => Vec::new(),
        Some(found) => array(found, &format!("{path}.tolerance"))?
            .iter()
            .enumerate()
            .map(|(index, rule)| {
                let at = format!("{path}.tolerance[{index}]");
                let ulp = number(field(rule, "ulp", &at)?, &format!("{at}.ulp"))?;
                if ulp < 0.0 || ulp.fract() != 0.0 {
                    return Err(JournalError::at(
                        &format!("{at}.ulp"),
                        "expected a non-negative integer",
                    ));
                }
                Ok(Tolerance {
                    path: string(field(rule, "path", &at)?, &format!("{at}.path"))?,
                    ulp: ulp as u64,
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(Normalize {
        volatile: list("volatile")?,
        unordered: list("unordered")?,
        tolerance,
    })
}

fn parse_entry(value: &JsonValue, path: &str) -> Result<Entry, JournalError> {
    Ok(Entry {
        name: string(field(value, "name", path)?, &format!("{path}.name"))?,
        request: parse_request(field(value, "request", path)?, &format!("{path}.request"))?,
        response: match value.get("response") {
            None | Some(JsonValue::Null) => None,
            Some(response) => Some(parse_response(response, &format!("{path}.response"))?),
        },
        normalize: match value.get("normalize") {
            None | Some(JsonValue::Null) => Normalize::default(),
            Some(found) => parse_normalize(found, &format!("{path}.normalize"))?,
        },
    })
}

impl Journal {
    /// Parses the JSON text of a journal. Unknown fields are ignored: the
    /// recorder may add provenance without breaking older runners.
    pub fn from_json_str(text: &str) -> Result<Self, JournalError> {
        let value = JsonValue::from_json_str(text)
            .map_err(|error| JournalError::at("journal", format!("not valid JSON: {error}")))?;
        Self::from_json_value(&value)
    }

    /// Parses an already-decoded journal value.
    pub fn from_json_value(value: &JsonValue) -> Result<Self, JournalError> {
        let version = number(field(value, "version", "journal")?, "journal.version")?;
        if version != f64::from(JOURNAL_VERSION) {
            return Err(JournalError::at(
                "journal.version",
                format!(
                    "unsupported journal version {version} (this runner reads {JOURNAL_VERSION})"
                ),
            ));
        }
        let oracle = match value.get("oracle") {
            None | Some(JsonValue::Null) => Oracle::default(),
            Some(oracle) => Oracle {
                commit: match oracle.get("commit") {
                    Some(found) => optional_string(found, "journal.oracle.commit")?,
                    None => None,
                },
                node: match oracle.get("node") {
                    Some(found) => optional_string(found, "journal.oracle.node")?,
                    None => None,
                },
            },
        };
        let corpus = match value.get("corpus") {
            None | Some(JsonValue::Null) => Corpus::default(),
            Some(corpus) => Corpus {
                name: match corpus.get("name") {
                    Some(found) => optional_string(found, "journal.corpus.name")?,
                    None => None,
                },
                seed: match corpus.get("seed") {
                    Some(found) if !matches!(found, JsonValue::Null) => {
                        Some(number(found, "journal.corpus.seed")?)
                    }
                    _ => None,
                },
                records: match corpus.get("records") {
                    Some(found) if !matches!(found, JsonValue::Null) => {
                        Some(number(found, "journal.corpus.records")?)
                    }
                    _ => None,
                },
            },
        };
        let entries = array(field(value, "requests", "journal")?, "journal.requests")?
            .iter()
            .enumerate()
            .map(|(index, entry)| parse_entry(entry, &format!("journal.requests[{index}]")))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Journal {
            version: JOURNAL_VERSION,
            generated_by: string(
                field(value, "generatedBy", "journal")?,
                "journal.generatedBy",
            )?,
            scenario: string(field(value, "scenario", "journal")?, "journal.scenario")?,
            oracle,
            corpus,
            entries,
        })
    }

    /// Reads a journal from disk, naming the file in every error.
    pub fn from_file(path: &std::path::Path) -> Result<Self, JournalError> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            JournalError::at(
                &path.display().to_string(),
                format!("could not read: {error}"),
            )
        })?;
        Self::from_json_str(&text)
            .map_err(|error| JournalError::at(&path.display().to_string(), error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_journal(entries: &str) -> String {
        format!(r#"{{"version":1,"generatedBy":"t","scenario":"s","requests":[{entries}]}}"#)
    }

    const A_REQUEST: &str = r#"{"name":"GET /healthz","request":{"method":"get","path":"/healthz","headers":[["accept","application/json"]],"body":null},"response":{"status":200,"headers":[["content-type","application/json"]],"body":{"type":"json","value":{"ok":true}}}}"#;

    #[test]
    fn a_minimal_journal_parses_with_its_request_and_response() {
        let journal = Journal::from_json_str(&minimal_journal(A_REQUEST))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(journal.version, JOURNAL_VERSION);
        assert_eq!(journal.entries.len(), 1);
        let entry = &journal.entries[0];
        assert_eq!(entry.name, "GET /healthz");
        assert_eq!(
            entry.request.method, "GET",
            "methods normalize to uppercase"
        );
        assert_eq!(entry.request.headers[0].0, "accept");
        assert!(entry.request.body.is_none());
        let response = entry
            .response
            .as_ref()
            .unwrap_or_else(|| panic!("no response"));
        assert_eq!(response.status, 200);
        assert_eq!(response.body.kind(), "json");
        assert!(entry.normalize.volatile.is_empty());
    }

    #[test]
    fn a_journey_entry_may_omit_the_response() {
        let journal = Journal::from_json_str(&minimal_journal(
            r#"{"name":"j","request":{"method":"GET","path":"/v1/health","headers":[]}}"#,
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        assert!(journal.entries[0].response.is_none());
    }

    #[test]
    fn a_journey_can_declare_volatile_and_unordered_paths() {
        let journal = Journal::from_json_str(&minimal_journal(
            r#"{"name":"j","request":{"method":"GET","path":"/x","headers":[]},"normalize":{"volatile":["createdAt","items[*].id"],"unordered":["items"]}}"#,
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        let normalize = &journal.entries[0].normalize;
        assert_eq!(normalize.volatile, ["createdAt", "items[*].id"]);
        assert_eq!(normalize.unordered, ["items"]);
    }

    #[test]
    fn a_corrupt_journal_names_the_offending_field() {
        let cases = [
            (
                minimal_journal(r#"{"name":"x","request":{"method":"GET","headers":[]}}"#),
                "journal.requests[0].request: missing path",
            ),
            (
                minimal_journal(r#"{"name":"x","request":{"method":"GET","path":"/x"}}"#),
                "journal.requests[0].request: missing headers",
            ),
            (
                minimal_journal(
                    r#"{"name":"x","request":{"method":"GET","path":"/x","headers":[]},"response":{"status":200,"headers":[],"body":{"type":"wat"}}}"#,
                ),
                "journal.requests[0].response.body.type",
            ),
            (
                r#"{"version":9,"generatedBy":"t","scenario":"s","requests":[]}"#.to_owned(),
                "journal.version",
            ),
            ("not json".to_owned(), "not valid JSON"),
        ];
        for (text, expected) in cases {
            let error = Journal::from_json_str(&text).err().unwrap_or_else(|| {
                panic!("expected a parse failure for {text}");
            });
            assert!(
                error.to_string().contains(expected),
                "error {error} must name {expected}"
            );
        }
    }

    #[test]
    fn a_missing_fixture_file_is_refused_with_its_path() {
        let missing = std::path::Path::new("/nonexistent/memory-fixture.json");
        let error = Journal::from_file(missing)
            .err()
            .unwrap_or_else(|| panic!("a missing fixture must be refused"));
        let message = error.to_string();
        assert!(message.contains("memory-fixture.json"), "{message}");
        assert!(message.contains("could not read"), "{message}");
    }

    #[test]
    fn placeholder_classes_round_trip_and_validate() {
        for class in [
            PlaceholderClass::Id,
            PlaceholderClass::Token,
            PlaceholderClass::Timestamp,
            PlaceholderClass::String,
            PlaceholderClass::Number,
            PlaceholderClass::Boolean,
            PlaceholderClass::Null,
            PlaceholderClass::Array,
            PlaceholderClass::Object,
        ] {
            let text = placeholder_text(class);
            assert_eq!(placeholder_class(&text), Some(class));
        }
        assert_eq!(placeholder_class("<volatile:uuid>"), None);
        assert_eq!(placeholder_class("plain"), None);

        assert!(
            PlaceholderClass::Id
                .accepts(&JsonValue::from("mem-1"))
                .is_ok()
        );
        assert!(
            PlaceholderClass::Id
                .accepts(&JsonValue::from(3_i64))
                .is_err(),
            "a number is not an id"
        );
        assert!(
            PlaceholderClass::Id.accepts(&JsonValue::from("")).is_err(),
            "an empty string is not an id"
        );
        assert!(
            PlaceholderClass::Timestamp
                .accepts(&JsonValue::from("2026-03-01T00:00:00.000Z"))
                .is_ok()
        );
        assert!(
            PlaceholderClass::Timestamp
                .accepts(&JsonValue::from("2026-03-01T00:00:00+02:00"))
                .is_ok()
        );
        assert!(
            PlaceholderClass::Timestamp
                .accepts(&JsonValue::from("yesterday"))
                .is_err()
        );
        assert!(
            PlaceholderClass::Number
                .accepts(&JsonValue::Number(0.5))
                .is_ok()
        );
    }

    #[test]
    fn body_paths_support_wildcards() {
        assert!(path_matches("nextCursor", "nextCursor"));
        assert!(!path_matches("nextCursor", "cursor"));
        assert!(path_matches("items[*].id", "items[0].id"));
        assert!(path_matches("items[*].id", "items[12].id"));
        assert!(!path_matches("items[*].id", "items.id"));
        assert!(!path_matches("items[*].id", "items[0].name"));
        assert!(path_matches("a.*.c", "a.0.c"));
        assert!(!path_matches("a.b", "a.b.c"));
    }

    #[test]
    fn a_secret_reference_is_substituted_and_an_unknown_one_is_an_error() {
        let mut lookup = |name: &str| -> Result<String, String> {
            match name {
                "cookie.agent" => Ok("session=abc".to_owned()),
                _ => Err("not provided".to_owned()),
            }
        };
        let substituted = substitute_secrets("/x <secret:cookie.agent> y", &mut lookup)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(substituted, "/x session=abc y");

        let error = substitute_secrets("/x <secret:cookie.admin>", &mut lookup)
            .err()
            .unwrap_or_else(|| panic!("an unknown secret must fail"));
        assert!(error.contains("cookie.admin"), "{error}");
        assert_eq!(find_secret_ref("a <secret:n> b"), Some("n".to_owned()));
        assert_eq!(find_secret_ref("nothing"), None);
    }
}
