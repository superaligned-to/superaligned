use serde::Deserialize;

/// One page of a list, with the cursor for the next page.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Page<T> {
    /// The items on this page.
    pub items: Vec<T>,
    /// Pass this to [`Paging::cursor`] for the next page; `None` on the last page.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// The total number of matches, when the server counts them.
    #[serde(default)]
    pub total: Option<u64>,
}

/// How many items to ask for and where to continue from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Paging {
    limit: Option<u32>,
    cursor: Option<String>,
}

impl Paging {
    /// Start from the server's default page size and the first page.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask for at most this many items.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Continue from the `next_cursor` of a previous page. Cursors are opaque.
    pub fn cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    pub(crate) fn push_query(&self, query: &mut Vec<(&'static str, String)>) {
        if let Some(limit) = self.limit {
            query.push(("limit", limit.to_string()));
        }
        if let Some(cursor) = &self.cursor {
            query.push(("cursor", cursor.clone()));
        }
    }
}
