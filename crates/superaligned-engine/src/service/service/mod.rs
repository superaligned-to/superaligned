use std::sync::Arc;

use crate::core::vocab::Vocabulary;

mod agent;
mod batch;
#[cfg(test)]
mod changed_facts_tests;
pub(crate) mod channels;
mod clock;
mod consolidate;
mod deps;
mod events;
pub mod graph_ops;
mod graphs;
mod ids;
mod ops;
pub(crate) mod playbooks;
pub mod projection;
mod rank;
mod read;
#[cfg(test)]
mod read_tests;
mod recorder;
mod rules;
mod search;
pub(crate) mod task_context;
mod warm;
mod write;

#[derive(Clone, Debug)]
pub struct WritePolicy {
    pub vocab: Arc<Vocabulary>,
}

pub use crate::service::fault::{Fault, ServiceCode};
pub use agent::clamp;
pub use batch::{
    ApplyOutcome, ApplyRequest, BatchAddEdgeOp, BatchAddLinksOp, BatchAddNodeOp, BatchCloseEdgeOp,
    BatchCloseNodeOp, BatchOp, BatchOpResult, BatchRetractOp, BatchSetEdgeOp, BatchSetNodeOp,
    BatchUpdateAttributesOp, BatchUpdateLifecycleOp, BatchWriteOp, EdgeCondition, MAX_BATCH_OPS,
    MAX_DEDUP_FIELD_NAME_LEN, MAX_DEDUP_FIELDS, NodeCondition, WriteCondition,
};
pub use channels::{
    ChannelStructuresView, StructureEdgeItemView, StructureEdgeSectionView, StructureListQuery,
    StructureView, StructuresResponse,
};
pub use clock::{Clock, MsFn};
pub use consolidate::{ConsolidateOptions, ConsolidateReport};
pub use deps::{MemoryService, ServiceDeps};
pub use events::{EmitEventRequest, EmitEventResponse, ListEventsQuery, ListEventsResponse};
pub use graph_ops::{GraphTraverseOutcome, GraphTraverseRequest};
pub use graphs::{DeriveHook, GraphServices, OntologyImportOutcome, OpenLimits, OpenTimings};
pub use ids::{memory_id_shape, require_text};
pub use playbooks::{
    AgentReuseView, CrossHarnessFlowView, DailyReuseView, PlaybookDependencyView,
    PlaybookDuplicateGroup, PlaybookDuplicateMember, PlaybookDuplicatesQuery,
    PlaybookDuplicatesResponse, PlaybookGuardInput, PlaybookGuardView, PlaybookListQuery,
    PlaybookReportRequest, PlaybookSchemaView, PlaybookStepView, PlaybookView, PlaybooksResponse,
    PlaybooksSummary, RecentTransferView, RetractionCandidateView, ReuseQuery, ReuseResponse,
    ReuseTotalsView,
};
pub use rank::{RankIn, RankOut, Stages};
pub use read::{NodeQuery, NodeView};
pub use search::{ArmedSearch, Ranked, Ranking, SearchTaskContext, snapshot};
pub use task_context::{
    MAX_ENTRIES_PER_ACTOR, MAX_TASK_PROMPT_CHARS, TASK_CONTEXT_TTL_MS, TASK_SLOT_EVERY,
    TaskContextRegistry, combine_query_with_task,
};
