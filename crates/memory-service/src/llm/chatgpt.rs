use std::sync::Arc;

use super::chatgpt_auth::AccessToken;
use super::{CompletionResult, LlmError, Transport, TransportFuture, TransportRequest};

pub struct ChatGptTransport {
    _tokens: Arc<dyn AccessToken>,
    _base_url: String,
    _client: reqwest::Client,
}

impl ChatGptTransport {
    #[must_use]
    pub fn new(tokens: Arc<dyn AccessToken>, base_url: String, client: reqwest::Client) -> Self {
        Self {
            _tokens: tokens,
            _base_url: base_url,
            _client: client,
        }
    }
}

impl Transport for ChatGptTransport {
    fn complete<'a>(
        &'a self,
        _request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async { Err(LlmError::message("the ChatGPT transport is not built")) })
    }
}
