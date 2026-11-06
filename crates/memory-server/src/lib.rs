#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod aclp;
pub mod log;
pub mod pipeline;
pub mod reply;
pub mod routes;
pub mod seam;
pub mod serve;
pub mod static_ui;
pub mod transport;

pub use pipeline::{Server, ServerCfg};
pub use reply::Reply;
pub use seam::{Backend, Call, Fail, Fut, McpCall, Out};
pub use serve::{listen, serve};

pub mod backend;
pub mod boot;
mod boot_llm;
mod boot_maint;
mod boot_observe;
pub mod mcp;
