//! Recorded expenses: the operator-entered costs beside the metered ones.
//!
//! Ported from `apps/server/src/costs/expenses.ts`. The file is
//! `state/costs/expenses.json` (a JSON array), written under the same
//! read-modify-write lock as everything else in `state/costs/`.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_store::port::StoreError;
use memory_store::registry::{read_state, with_state_lock, write_state_file};

use super::now_iso;
use super::pricing::usd;

/// One expense row.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Expense {
    pub id: String,
    pub date: String,
    pub label: String,
    pub category: String,
    #[serde(rename = "amountUsd")]
    pub amount_usd: String,
    #[serde(rename = "amountPicoUsd")]
    pub amount_pico_usd: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "voidedAt", skip_serializing_if = "Option::is_none")]
    pub voided_at: Option<String>,
}

/// The refusal shape: Node's `RangeError` messages, verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpenseError {
    pub message: String,
}

impl std::fmt::Display for ExpenseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ExpenseError {}

impl From<StoreError> for ExpenseError {
    fn from(err: StoreError) -> Self {
        refuse(&err.to_string())
    }
}

fn refuse(message: &str) -> ExpenseError {
    ExpenseError {
        message: message.to_owned(),
    }
}

pub fn expenses_path(data_dir: &Path) -> PathBuf {
    super::ledger::costs_root(data_dir).join("expenses.json")
}

/// `readExpenses`.
pub async fn read_expenses(data_dir: &Path) -> Result<Vec<Expense>, ExpenseError> {
    let raw = read_state(&expenses_path(data_dir))
        .await
        .map_err(|error: StoreError| refuse(&error.to_string()))?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    serde_json::from_str(&raw).map_err(|error| refuse(&error.to_string()))
}

/// `^[a-zA-Z0-9-]{10,80}$`
fn valid_id(id: &str) -> bool {
    let length = id.chars().count();
    (10..=80).contains(&length) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `^\d{4}-\d{2}-\d{2}$` plus a real calendar date.
fn valid_date(date: &str) -> bool {
    if date.len() != 10 {
        return false;
    }
    let bytes = date.as_bytes();
    let digits = |slice: &[u8]| slice.iter().all(u8::is_ascii_digit);
    if !(digits(&bytes[0..4]) && digits(&bytes[5..7]) && digits(&bytes[8..10]))
        || bytes[4] != b'-'
        || bytes[7] != b'-'
    {
        return false;
    }
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

/// `^(0|[1-9]\d{0,8})(\.\d{1,12})?$`
fn valid_amount(amount: &str) -> bool {
    let (whole, fraction) = match amount.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (amount, None),
    };
    let whole_ok = (whole == "0"
        || (!whole.is_empty()
            && !whole.starts_with('0')
            && whole.len() <= 9
            && whole.chars().all(|c| c.is_ascii_digit())))
        && whole.chars().all(|c| c.is_ascii_digit());
    if !whole_ok {
        return false;
    }
    match fraction {
        None => true,
        Some(fraction) => {
            !fraction.is_empty()
                && fraction.len() <= 12
                && fraction.chars().all(|c| c.is_ascii_digit())
        }
    }
}

fn text_field<'a>(body: &'a JsonValue, key: &str) -> Option<&'a str> {
    body.get(key).and_then(JsonValue::as_str)
}

/// `addExpense`: validate, then the locked idempotent insert.
pub async fn add_expense(data_dir: &Path, body: &JsonValue) -> Result<Expense, ExpenseError> {
    let Some(id) = text_field(body, "id").filter(|id| valid_id(id)) else {
        return Err(refuse("A unique expense ID is required"));
    };
    let Some(date) = text_field(body, "date").filter(|date| valid_date(date)) else {
        return Err(refuse("Use a valid date: YYYY-MM-DD"));
    };
    let Some(label) = text_field(body, "label") else {
        return Err(refuse("Label must contain 1–120 characters"));
    };
    let trimmed_label = js_trim(label);
    if trimmed_label.is_empty() || label.chars().count() > 120 {
        return Err(refuse("Label must contain 1–120 characters"));
    }
    let Some(category) = text_field(body, "category") else {
        return Err(refuse("Unknown expense category"));
    };
    if !["hosting", "database", "cache", "subscription", "other"].contains(&category) {
        return Err(refuse("Unknown expense category"));
    }
    let Some(amount) = text_field(body, "amountUsd").filter(|amount| valid_amount(amount)) else {
        return Err(refuse(
            "Use a positive USD amount, with up to 12 decimal places",
        ));
    };
    let (whole, fraction) = match amount.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (amount, ""),
    };
    let whole: i128 = whole
        .parse()
        .map_err(|_| refuse("Use a positive USD amount, with up to 12 decimal places"))?;
    let mut padded = fraction.to_owned();
    while padded.len() < 12 {
        padded.push('0');
    }
    let fraction: i128 = if padded.is_empty() {
        0
    } else {
        padded.parse().unwrap_or(0)
    };
    let amount_pico = whole * 1_000_000_000_000 + fraction;
    if amount_pico == 0 {
        return Err(refuse("Amount must be greater than zero"));
    }
    let expense = Expense {
        id: id.to_owned(),
        date: date.to_owned(),
        label: trimmed_label.to_owned(),
        category: category.to_owned(),
        amount_usd: usd(&amount_pico.to_string()),
        amount_pico_usd: amount_pico.to_string(),
        created_at: now_iso(),
        voided_at: None,
    };
    let path = expenses_path(data_dir);
    let expense_for_task = expense.clone();
    with_state_lock(&path, || async {
        let entries = read_expenses(data_dir).await?;
        if let Some(existing) = entries.iter().find(|entry| entry.id == expense_for_task.id) {
            let same = existing.date == expense_for_task.date
                && existing.label == expense_for_task.label
                && existing.category == expense_for_task.category
                && existing.amount_pico_usd == expense_for_task.amount_pico_usd
                && existing.voided_at.is_none();
            if !same {
                return Err(refuse("Expense ID is already used"));
            }
            return Ok(existing.clone());
        }
        let mut next = entries;
        next.push(expense_for_task.clone());
        let body = serde_json::to_string(&next).map_err(|error| refuse(&error.to_string()))?;
        write_state_file(&path, &body)
            .await
            .map_err(|error| refuse(&error.to_string()))?;
        Ok(expense_for_task)
    })
    .await
}

/// `voidExpense`: stamps `voidedAt` once.
pub async fn void_expense(data_dir: &Path, id: &JsonValue) -> Result<(), ExpenseError> {
    let Some(id) = id.as_str() else {
        return Err(refuse("Expense ID is required"));
    };
    let id = id.to_owned();
    let path = expenses_path(data_dir);
    with_state_lock(&path, || async {
        let mut entries = read_expenses(data_dir).await?;
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return Err(refuse("Expense does not exist"));
        };
        if entry.voided_at.is_none() {
            entry.voided_at = Some(now_iso());
        }
        let body = serde_json::to_string(&entries).map_err(|error| refuse(&error.to_string()))?;
        write_state_file(&path, &body)
            .await
            .map_err(|error| refuse(&error.to_string()))?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error}"));
        path
    }

    fn body(id: &str, date: &str, label: &str, category: &str, amount: &str) -> JsonValue {
        JsonValue::from_json_str(&format!(
            r#"{{"id":"{id}","date":"{date}","label":"{label}","category":"{category}","amountUsd":"{amount}"}}"#
        ))
        .unwrap_or_else(|error| panic!("{error}"))
    }

    #[tokio::test]
    async fn expenses_accept_replay_and_void_like_the_recorded_cases() {
        let dir = temp_dir("memory-expenses-");
        let first = add_expense(
            &dir,
            &body(
                "exp-2026-03-01-a",
                "2026-03-01",
                "  Hetzner  ",
                "hosting",
                "12.5",
            ),
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(first.label, "Hetzner");
        assert_eq!(first.amount_usd, "12.500000000000");
        assert_eq!(first.amount_pico_usd, "12500000000000");
        // A replay with the same effective body is idempotent.
        let second = add_expense(
            &dir,
            &body(
                "exp-2026-03-01-a",
                "2026-03-01",
                "Hetzner",
                "hosting",
                "12.50",
            ),
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(second.created_at, first.created_at);
        // A conflicting replay is refused.
        let error = add_expense(
            &dir,
            &body(
                "exp-2026-03-01-a",
                "2026-03-02",
                "Hetzner",
                "hosting",
                "12.5",
            ),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "Expense ID is already used");
        for (case, message) in [
            ("short", "A unique expense ID is required"),
            ("exp-2026-02-30", "Use a valid date: YYYY-MM-DD"),
            ("exp-2026-03-01-x", "Unknown expense category"),
        ] {
            let error = match case {
                "short" => {
                    add_expense(&dir, &body("short", "2026-03-01", "x", "hosting", "1")).await
                }
                "exp-2026-02-30" => {
                    add_expense(&dir, &body("exp-2026-03-01-b", case, "x", "hosting", "1")).await
                }
                _ => add_expense(&dir, &body(case, "2026-03-01", "x", "office", "1")).await,
            }
            .err()
            .unwrap_or_else(|| panic!("{case} refused"));
            assert_eq!(error.message, message, "{case}");
        }
        void_expense(&dir, &JsonValue::String("exp-2026-03-01-a".to_owned()))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let entries = read_expenses(&dir)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(entries[0].voided_at.is_some());
        // A voided expense may not be replayed as the same body again.
        let error = add_expense(
            &dir,
            &body(
                "exp-2026-03-01-a",
                "2026-03-01",
                "Hetzner",
                "hosting",
                "12.5",
            ),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "Expense ID is already used");
        let error = void_expense(&dir, &JsonValue::String("nope".to_owned()))
            .await
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "Expense does not exist");
    }
}
