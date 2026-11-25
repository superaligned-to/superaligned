//! Embeddings: the client, the vector store and the rebuild after a model change.

mod client;
pub mod rebuild;
pub mod vector_store;

pub use client::{
    CachedEmbeddings, EmbedOpts, EmbeddingConfig, EmbeddingError, EmbeddingFailure, EmbeddingSpace,
    EmbeddingSpaceError, Embeddings, MAX_RETRIES, OpenAiEmbeddingConfig, OpenAiEmbeddings,
    assert_same_space, assert_uniform_width, backoff_ms, build_headers, cosine, create_embeddings,
    describe_embeddings, describe_failure, describe_space, embeddings_url, is_retryable,
    make_space, read_vectors, retry_after_ms, same_space, space_id,
};
