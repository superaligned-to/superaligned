//! The memory service: its dependencies, clock and the id checks, split by use case.

mod admin_reads;
mod agent;
mod clock;
mod deps;
mod diagnose;
mod graph;
mod ids;
mod ops;
mod policy;
pub mod projection;
mod queue_admin;
mod rank;
mod read;
mod recall;
mod recall_json;
mod recorder;
mod scoped;
mod settings;
mod sources;
mod vectors;
mod warm;
mod write;

pub use crate::fault::{Fault, ServiceCode};
pub use admin_reads::{IngestLogIn, RecallLogIn};
pub use agent::{
    OBSERVE_EVENTS, RecallOverrides, ResolvedSettings, graph_options_of, recall_settings,
};
pub use clock::{Clock, MsFn, NowFn};
pub use deps::{LogSink, MemoryService, ServiceDeps};
pub use ids::{assert_safe_id, memory_id_shape, require_text};
pub(crate) use ops::FeedbackWindows;
pub use ops::{ConfirmRequest, PurgeRequest};
pub use policy::IngestPolicy;
pub(crate) use policy::{PolicyReader, SEMANTIC_DEDUP_THRESHOLD};
pub use queue_admin::IngestQueueIn;
pub use rank::{Laps, RankIn, RankOut, Stages, TurnHits};
pub use read::{CountRequest, ListRequest, SearchRequest};
pub use recall::{RecallIn, RecallOut};
pub(crate) use settings::Eff;
pub use sources::TurnIndex;
pub use vectors::{ArmedSearch, VectorHalf, arm_one, read_set_vectors, snapshot};
pub use write::{WriteRequest, Written, tag_of};
