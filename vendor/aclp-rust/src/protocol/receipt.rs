use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::primitives::{Counter, Id, NonEmptyString, TokenizerIdentity, ValueError, present};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmitReason {
    Budget,
    Redundancy,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    Invalid,
    Scope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemStatus {
    Included,
    Omitted(OmitReason),
    Rejected(RejectReason),
    Unknown,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StatusName {
    Included,
    Omitted,
    Rejected,
    Unknown,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
enum Reason {
    Omit(OmitReason),
    Reject(RejectReason),
}

#[derive(Serialize, Deserialize)]
struct WireReceipt {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    id: Option<Id>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    response_index: Option<Counter>,
    status: StatusName,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    reason: Option<Reason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemReceipt {
    pub id: Option<Id>,
    pub response_index: Option<Counter>,
    pub status: ItemStatus,
}

impl ItemReceipt {
    pub fn validate(&self) -> Result<(), ValueError> {
        if self.id.is_none() && self.response_index.is_none() {
            return Err(ValueError::Refinement("Item identity required"));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for ItemReceipt {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let w = WireReceipt::deserialize(d)?;
        let status = match (w.status, w.reason) {
            (StatusName::Included, None) => ItemStatus::Included,
            (StatusName::Unknown, None) => ItemStatus::Unknown,
            (StatusName::Omitted, Some(Reason::Omit(r))) => ItemStatus::Omitted(r),
            (StatusName::Rejected, Some(Reason::Reject(r))) => ItemStatus::Rejected(r),
            _ => return Err(D::Error::custom("reason does not match status")),
        };
        let val = Self {
            id: w.id,
            response_index: w.response_index,
            status,
        };
        val.validate().map_err(D::Error::custom)?;
        Ok(val)
    }
}

impl Serialize for ItemReceipt {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let (status, reason) = match self.status {
            ItemStatus::Included => (StatusName::Included, None),
            ItemStatus::Unknown => (StatusName::Unknown, None),
            ItemStatus::Omitted(r) => (StatusName::Omitted, Some(Reason::Omit(r))),
            ItemStatus::Rejected(r) => (StatusName::Rejected, Some(Reason::Reject(r))),
        };
        WireReceipt {
            id: self.id.clone(),
            response_index: self.response_index,
            status,
            reason,
        }
        .serialize(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accounting {
    pub tokenizer: TokenizerIdentity,
    pub renderer_revision: NonEmptyString,
    pub provider_block_tokens: Counter,
    pub context_container_tokens: Counter,
    pub full_input_tokens: Counter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptOutcome {
    Dispatched,
    Aborted,
    Unknown,
    NoContext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct ReceiptParams {
    pub receipt_id: Id,
    pub connection_id: Id,
    pub session_id: Id,
    pub model_request_id: Id,
    pub resolve_request_id: Id,
    pub outcome: ReceiptOutcome,
    pub items: Vec<ItemReceipt>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub accounting: Option<Accounting>,
}

impl ReceiptParams {
    pub fn validate(&self) -> Result<(), ValueError> {
        let consistent = self.items.iter().all(|i| {
            (i.status != ItemStatus::Included || self.outcome == ReceiptOutcome::Dispatched)
                && (i.status != ItemStatus::Unknown || self.outcome == ReceiptOutcome::Unknown)
        });
        if !consistent {
            return Err(ValueError::Refinement(
                "Receipt outcome contradicts item submission",
            ));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for ReceiptParams {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let val = Self::deserialize(d)?;
        val.validate().map_err(D::Error::custom)?;
        Ok(val)
    }
}

impl Serialize for ReceiptParams {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}
