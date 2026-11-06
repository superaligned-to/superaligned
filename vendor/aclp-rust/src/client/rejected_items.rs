use serde::Deserialize;
use serde_json::Value;

use crate::protocol::{
    Counter, Id, Item, ItemReceipt, ItemStatus, RejectReason, ResolveParams, item_scope_authorized,
};

pub(crate) fn rejected_items(val: &Value, req: &ResolveParams) -> Vec<ItemReceipt> {
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };

    items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let out_of_scope = Item::deserialize(item)
                .is_ok_and(|parsed| !item_scope_authorized(&parsed.scope, req));
            ItemReceipt {
                id: item.get("id").and_then(|v| Id::deserialize(v).ok()),
                response_index: Counter::new(idx as u64).ok(),
                status: ItemStatus::Rejected(if out_of_scope {
                    RejectReason::Scope
                } else {
                    RejectReason::Invalid
                }),
            }
        })
        .collect()
}
