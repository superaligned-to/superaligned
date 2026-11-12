use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::page::{Page, Paging};
use crate::transport::Call;

/// The namespace calls of a [`Client`], from [`Client::namespaces`].
#[derive(Debug, Clone, Copy)]
pub struct Namespaces<'a> {
    client: &'a Client,
}

impl Client {
    /// The namespace calls.
    pub fn namespaces(&self) -> Namespaces<'_> {
        Namespaces { client: self }
    }
}

impl Namespaces<'_> {
    /// List the namespaces the caller may use.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list(&self, paging: &Paging) -> Result<Page<String>, Error> {
        let mut query = Vec::new();
        paging.push_query(&mut query);
        self.client
            .send(
                Call::new(ops::NAMESPACES_LIST)
                    .without_namespace()
                    .query(query),
            )
            .await
    }
}
