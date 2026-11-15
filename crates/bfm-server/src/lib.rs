#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod aclp;
pub mod local;
pub mod log;
pub mod metrics;
pub mod openapi;
pub mod pipeline;
pub mod reply;
pub mod routes;
pub mod seam;
pub mod serve;
pub mod stream;
pub mod swr;
pub mod transport;

pub use local::LocalGate;
pub use pipeline::{Head, IngestLimits, Server, ServerCfg};
pub use reply::Reply;
pub use seam::{AccessRequest, Admitted, Backend, Call, Fail, Fut, Gate, Grant, McpCall, Out};
pub use serve::{listen, serve};

pub mod backend;
pub mod boot;
mod boot_llm;
mod boot_observe;
pub mod mcp;
