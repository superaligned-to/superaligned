use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySummaryItem {
    pub id: String,
    pub preview: String,
    pub created: String,
    pub access_count: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MemorySummaryFeedback {
    pub used: u64,
    pub irrelevant: u64,
    pub wrong: u64,
    pub records: u64,
    pub memories: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgeBucket {
    pub label: &'static str,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySummary {
    pub total_stored: usize,
    pub current: usize,
    pub inactive: usize,
    pub accessed: u64,
    pub no_recorded_access: u64,
    pub accessed_last7_days: u64,
    pub recorded_accesses: f64,
    pub average_age_days: Option<f64>,
    pub unknown_age: u64,
    pub subject_attributed: u64,
    pub subject_fill_pct: f64,
    pub feedback: MemorySummaryFeedback,
    pub age_buckets: Vec<AgeBucket>,
    pub oldest: Vec<MemorySummaryItem>,
    pub newest: Vec<MemorySummaryItem>,
}
