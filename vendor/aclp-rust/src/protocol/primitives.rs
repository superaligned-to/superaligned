use std::fmt;
use std::ops::Deref;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value};

pub const PROTOCOL_VERSION: &str = "0.1";
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
pub const ID_MAX_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValueError {
    #[error("string must not be empty")]
    Empty,
    #[error("ID exceeds 128 bytes")]
    IdTooLong,
    #[error("integer is outside 0..=9007199254740991")]
    CounterRange,
    #[error("counter must be at least one")]
    NotPositive,
    #[error("relevance must be within 0..=1")]
    Relevance,
    #[error("list must not be empty")]
    EmptyList,
    #[error("authorization_server must be https, or http on a loopback host")]
    AuthorizationServer,
    #[error("{0}")]
    Refinement(&'static str),
}

pub(crate) fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

pub(crate) fn safe_integer(n: &Number) -> Option<i64> {
    if let Some(v) = n.as_i64() {
        return (v.unsigned_abs() <= MAX_SAFE_INTEGER).then_some(v);
    }
    if n.is_u64() {
        return None;
    }
    let f = n.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= MAX_SAFE_INTEGER as f64).then_some(f as i64)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(String);

impl Id {
    pub fn new(val: impl Into<String>) -> Result<Self, ValueError> {
        let val = val.into();
        if val.is_empty() {
            return Err(ValueError::Empty);
        }
        if val.len() > ID_MAX_BYTES {
            return Err(ValueError::IdTooLong);
        }
        Ok(Self(val))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NonEmptyString(String);

impl NonEmptyString {
    pub fn new(val: impl Into<String>) -> Result<Self, ValueError> {
        let val = val.into();
        if val.is_empty() {
            return Err(ValueError::Empty);
        }
        Ok(Self(val))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

macro_rules! string_newtype {
    ($t:ident) => {
        impl Deref for $t {
            type Target = str;

            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $t {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl PartialEq<str> for $t {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $t {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl TryFrom<String> for $t {
            type Error = ValueError;

            fn try_from(val: String) -> Result<Self, ValueError> {
                Self::new(val)
            }
        }

        impl TryFrom<&str> for $t {
            type Error = ValueError;

            fn try_from(val: &str) -> Result<Self, ValueError> {
                Self::new(val)
            }
        }

        impl From<$t> for String {
            fn from(val: $t) -> String {
                val.0
            }
        }

        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Self::new(String::deserialize(d)?).map_err(D::Error::custom)
            }
        }
    };
}

string_newtype!(Id);
string_newtype!(NonEmptyString);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Counter(u64);

impl Counter {
    pub const ZERO: Self = Self(0);

    pub fn new(val: u64) -> Result<Self, ValueError> {
        if val > MAX_SAFE_INTEGER {
            return Err(ValueError::CounterRange);
        }
        Ok(Self(val))
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn increment(self) -> Result<PositiveCounter, ValueError> {
        PositiveCounter::new(self.0 + 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PositiveCounter(u64);

impl PositiveCounter {
    pub const ONE: Self = Self(1);

    pub fn new(val: u64) -> Result<Self, ValueError> {
        if val == 0 {
            return Err(ValueError::NotPositive);
        }
        Counter::new(val).map(|c| Self(c.0))
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn increment(self) -> Result<Self, ValueError> {
        Self::new(self.0 + 1)
    }
}

macro_rules! counter_newtype {
    ($t:ident) => {
        impl TryFrom<u64> for $t {
            type Error = ValueError;

            fn try_from(val: u64) -> Result<Self, ValueError> {
                Self::new(val)
            }
        }

        impl From<$t> for u64 {
            fn from(val: $t) -> u64 {
                val.0
            }
        }

        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_u64(self.0)
            }
        }

        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let n = Number::deserialize(d)?;
                let v = safe_integer(&n)
                    .and_then(|v| u64::try_from(v).ok())
                    .ok_or(ValueError::CounterRange)
                    .map_err(D::Error::custom)?;
                Self::new(v).map_err(D::Error::custom)
            }
        }
    };
}

counter_newtype!(Counter);
counter_newtype!(PositiveCounter);

pub fn increment_counter(val: Counter) -> Result<PositiveCounter, ValueError> {
    val.increment()
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Relevance(f64);

impl Relevance {
    pub fn new(val: f64) -> Result<Self, ValueError> {
        if !(0.0..=1.0).contains(&val) {
            return Err(ValueError::Relevance);
        }
        Ok(Self(val))
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl Serialize for Relevance {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(self.0)
    }
}

impl<'de> Deserialize<'de> for Relevance {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(f64::deserialize(d)?).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NonEmptyVec<T>(Vec<T>);

impl<T> NonEmptyVec<T> {
    pub fn new(val: Vec<T>) -> Result<Self, ValueError> {
        if val.is_empty() {
            return Err(ValueError::EmptyList);
        }
        Ok(Self(val))
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T> Deref for NonEmptyVec<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<T> TryFrom<Vec<T>> for NonEmptyVec<T> {
    type Error = ValueError;

    fn try_from(val: Vec<T>) -> Result<Self, ValueError> {
        Self::new(val)
    }
}

impl<T: Serialize> Serialize for NonEmptyVec<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for NonEmptyVec<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(Vec::deserialize(d)?).map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Session,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Scope {
    pub kind: ScopeKind,
    pub id: Id,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    pub label: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenizerIdentity {
    pub id: NonEmptyString,
    pub revision: NonEmptyString,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Profile {
    #[serde(rename = "events-v1")]
    EventsV1,
    #[serde(rename = "changes-v1")]
    ChangesV1,
    #[serde(rename = "auth-v1")]
    AuthV1,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EventsV1 => "events-v1",
            Self::ChangesV1 => "changes-v1",
            Self::AuthV1 => "auth-v1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Boundary {
    #[serde(rename = "model.before_request")]
    ModelBeforeRequest,
}

impl Boundary {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModelBeforeRequest => "model.before_request",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventType {
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "message.received")]
    MessageReceived,
    #[serde(rename = "tool.started")]
    ToolStarted,
    #[serde(rename = "tool.completed")]
    ToolCompleted,
    #[serde(rename = "context.compacted")]
    ContextCompacted,
    #[serde(rename = "session.ended")]
    SessionEnded,
}

impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStarted => "session.started",
            Self::MessageReceived => "message.received",
            Self::ToolStarted => "tool.started",
            Self::ToolCompleted => "tool.completed",
            Self::ContextCompacted => "context.compacted",
            Self::SessionEnded => "session.ended",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputField {
    CurrentTask,
    MessageText,
    ToolName,
    ToolArguments,
    ToolResult,
    ToolCallIds,
    CompactionSummary,
}

impl InputField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CurrentTask => "current_task",
            Self::MessageText => "message_text",
            Self::ToolName => "tool_name",
            Self::ToolArguments => "tool_arguments",
            Self::ToolResult => "tool_result",
            Self::ToolCallIds => "tool_call_ids",
            Self::CompactionSummary => "compaction_summary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Input {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub current_task: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub message_text: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub tool_name: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub tool_arguments: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub tool_result: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub tool_call_ids: Option<Vec<Id>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub compaction_summary: Option<String>,
}

impl Input {
    pub fn fields(&self) -> Vec<InputField> {
        [
            (self.current_task.is_some(), InputField::CurrentTask),
            (self.message_text.is_some(), InputField::MessageText),
            (self.tool_name.is_some(), InputField::ToolName),
            (self.tool_arguments.is_some(), InputField::ToolArguments),
            (self.tool_result.is_some(), InputField::ToolResult),
            (self.tool_call_ids.is_some(), InputField::ToolCallIds),
            (
                self.compaction_summary.is_some(),
                InputField::CompactionSummary,
            ),
        ]
        .into_iter()
        .filter_map(|(p, f)| p.then_some(f))
        .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationReason {
    ByteLimit,
    Policy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Truncation {
    pub field: InputField,
    pub reason: TruncationReason,
}
