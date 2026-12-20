pub mod local;
pub mod metrics_server;
pub mod openapi;
pub mod pipeline;
pub mod reply;
pub mod routes;
pub mod seam;
pub mod serve;
pub mod startup;
pub mod token;
pub mod transport;

pub use local::LocalAuth;
pub use pipeline::{Head, Server, ServerCfg};
pub use reply::Reply;
pub use seam::{Admitted, Auth, Backend, Call, Fail, Fut, McpCall, Out};
pub use serve::{listen, serve};

pub mod backend;
pub mod boot;
pub mod mcp;
