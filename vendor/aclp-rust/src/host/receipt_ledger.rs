use std::collections::{HashMap, HashSet};

use super::model_adapter::DispatchDisposition;
use super::select_items::Prepared;
use crate::client::ResolveOutcome;
use crate::client::fresh_id;
use crate::protocol::{
    Accounting, Counter, Id, Item, ItemReceipt, ItemStatus, OmitReason, ReceiptOutcome,
    ReceiptParams,
};

#[derive(Debug)]
pub(crate) struct Contribution {
    pub(crate) provider: usize,
    pub(crate) installation_id: Id,
    pub(crate) result: ResolveOutcome,
    pub(crate) statuses: HashMap<usize, ItemStatus>,
    pub(crate) abandoned: bool,
}

impl Contribution {
    pub(crate) fn items(&self) -> &[Item] {
        match &self.result {
            ResolveOutcome::Resolved { items, .. } => items,
            _ => &[],
        }
    }
}

pub(crate) fn make_receipt(
    c: &Contribution,
    session_id: &Id,
    model_request_id: &Id,
    disposition: &DispatchDisposition,
    prepared: Option<&Prepared>,
) -> Option<ReceiptParams> {
    let selected: &[Item] = prepared
        .and_then(|p| {
            p.input
                .blocks
                .iter()
                .find(|b| b.installation_id == c.installation_id)
        })
        .map_or(&[], |b| &b.items);
    let included: HashSet<&Id> = selected.iter().map(|i| &i.id).collect();
    let withheld = c.abandoned || matches!(disposition, DispatchDisposition::NotSubmitted { .. });
    let unknown = matches!(disposition, DispatchDisposition::Unknown { .. });

    let (request_id, connection_id, items) = match &c.result {
        ResolveOutcome::NotIssued { .. } => return None,
        ResolveOutcome::Resolved {
            request_id,
            connection_id,
            items,
        } => {
            let receipts = items
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    let status = c.statuses.get(&idx).copied().unwrap_or(
                        match (included.contains(&item.id), withheld, unknown) {
                            (false, _, _) => ItemStatus::Omitted(OmitReason::Budget),
                            (true, true, _) => ItemStatus::Omitted(OmitReason::Aborted),
                            (true, false, true) => ItemStatus::Unknown,
                            (true, false, false) => ItemStatus::Included,
                        },
                    );
                    ItemReceipt {
                        id: Some(item.id.clone()),
                        response_index: None,
                        status,
                    }
                })
                .collect();
            (request_id, connection_id, receipts)
        }
        ResolveOutcome::Failed {
            request_id,
            connection_id,
            rejected_items,
            ..
        } => (request_id, connection_id, rejected_items.clone()),
    };

    let outcome = if withheld {
        ReceiptOutcome::Aborted
    } else if unknown {
        ReceiptOutcome::Unknown
    } else if selected.is_empty() {
        ReceiptOutcome::NoContext
    } else {
        ReceiptOutcome::Dispatched
    };

    let accounting = prepared.filter(|p| p.exact).map(|p| Accounting {
        tokenizer: p.measurement.tokenizer.clone(),
        renderer_revision: p.measurement.renderer_revision.clone(),
        provider_block_tokens: p
            .measurement
            .provider_block_tokens
            .get(&c.installation_id)
            .copied()
            .unwrap_or(Counter::ZERO),
        context_container_tokens: p.measurement.context_container_tokens,
        full_input_tokens: p.measurement.full_input_tokens,
    });

    Some(ReceiptParams {
        receipt_id: fresh_id(),
        connection_id: connection_id.clone(),
        session_id: session_id.clone(),
        model_request_id: model_request_id.clone(),
        resolve_request_id: request_id.clone(),
        outcome,
        items,
        accounting,
    })
}
