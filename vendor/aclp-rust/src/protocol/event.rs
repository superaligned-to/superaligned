use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use super::primitives::{EventType, Id, Input, PositiveCounter, Truncation, ValueError, present};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Success,
    Failure,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EventData {
    pub input: Input,
    pub outcome: Option<ToolOutcome>,
}

impl Serialize for EventData {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = match serde_json::to_value(&self.input).map_err(S::Error::custom)? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        if let Some(outcome) = self.outcome {
            map.insert(
                "outcome".to_owned(),
                serde_json::to_value(outcome).map_err(S::Error::custom)?,
            );
        }
        map.serialize(s)
    }
}

impl<'de> Deserialize<'de> for EventData {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut map = Map::<String, Value>::deserialize(d)?;
        let outcome = map
            .remove("outcome")
            .map(serde_json::from_value)
            .transpose()
            .map_err(D::Error::custom)?;
        let input = serde_json::from_value(Value::Object(map)).map_err(D::Error::custom)?;
        Ok(Self { input, outcome })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct Event {
    pub event_id: Id,
    pub session_id: Id,
    pub sequence: PositiveCounter,
    #[serde(rename = "type")]
    pub event_type: EventType,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub tool_call_id: Option<Id>,
    pub data: EventData,
    pub truncations: Vec<Truncation>,
}

impl Event {
    pub fn validate(&self) -> Result<(), ValueError> {
        let tool = matches!(
            self.event_type,
            EventType::ToolStarted | EventType::ToolCompleted
        );
        if tool != self.tool_call_id.is_some() {
            return Err(ValueError::Refinement(
                "tool_call_id is required exactly for tool events",
            ));
        }
        if (self.event_type == EventType::ToolCompleted) != self.data.outcome.is_some() {
            return Err(ValueError::Refinement(
                "outcome is required exactly for tool.completed",
            ));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let val = Self::deserialize(d)?;
        val.validate().map_err(D::Error::custom)?;
        Ok(val)
    }
}

impl Serialize for Event {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventParams {
    pub connection_id: Id,
    pub event: Event,
}
