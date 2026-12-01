//! The memory service: its dependencies, clock and the id checks, split by use case.

mod agent;
mod batch;
mod clock;
mod deps;
pub mod graph_ops;
mod graphs;
mod ids;
mod ops;
mod policy;
pub mod projection;
mod rank;
mod read;
mod recorder;
mod settings;
mod vectors;
mod warm;
mod write;

pub use crate::service::fault::{Fault, ServiceCode};
pub use agent::clamp;
pub use batch::{
    ApplyOutcome, ApplyRequest, BatchAddEdgeOp, BatchAddLinksOp, BatchAddNodeOp, BatchCloseEdgeOp,
    BatchCloseNodeOp, BatchOp, BatchOpResult, BatchRetractOp, BatchSetEdgeOp, BatchSetNodeOp,
    BatchUpdateAttributesOp, BatchWriteOp, WriteCondition,
};
pub use clock::{Clock, MsFn, NowFn};
pub use deps::{MemoryService, ServiceDeps};
pub use graph_ops::{GraphTraverseOutcome, GraphTraverseRequest};
pub use graphs::{GraphServices, OntologyImportOutcome};
pub use ids::{assert_safe_id, memory_id_shape, require_text};
pub(crate) use policy::SEMANTIC_DEDUP_THRESHOLD;
pub use policy::WritePolicy;
pub use rank::{Laps, RankIn, RankOut, Stages};
pub use read::{CountRequest, ListRequest, NodeQuery, NodeView};
pub(crate) use settings::Eff;
pub use vectors::{
    ArmedSearch, HybridQuery, Probe, Ranked, Ranking, VectorHalf, arm_one, snapshot,
};
pub use write::tag_of;
