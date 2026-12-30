#![forbid(unsafe_code)]

pub mod alias;
pub mod checkpoint;
pub mod engine;
pub mod error;
pub mod events;
pub mod hash;
pub mod http;
pub mod ops;
pub mod pack;

pub use alias::{
    DEFAULT_GRAPH_NAME, DEFAULT_ONTOLOGY_GRAPH, METAMODEL_GRAPH, cloud_graph_alias,
    is_custom_ontology_graph, is_old_space_graph, is_system_ontology_graph,
    is_valid_cloud_graph_name, normalize_cloud_ontology_binding,
};
pub use checkpoint::{
    CHECKPOINT_VERSION, GraphCheckpoint, MAX_CHECKPOINT_BYTES, MigrationCheckpoint,
    checkpoint_path, default_checkpoint_dir, find_latest_incomplete_checkpoint, load_checkpoint,
    load_checkpoint_file, read_bounded_file, save_checkpoint, validate_run_id,
};
pub use engine::{
    DEFAULT_BATCH_SIZE, GraphMigrationResult, GraphSnapshot, MAX_GRAPHS_PER_USER,
    MAX_MEMORIES_PER_USER, MigrateOptions, MigrationPlan, MigrationReport, execute, plan, resume,
};
pub use error::MigrateError;
pub use events::{GraphExecutionStats, GraphPlanSummary, MigrateEvent, MigratePhase};
pub use hash::{compute_content_hash, normalize_content, operations_hash, sha256_hex};
pub use http::{
    EndpointConfig, MigrateHttpClient, RetryPolicy, SCRUB_PII_HEADER, encode_segment,
    validate_endpoint_url,
};
pub use ops::MAX_BATCH_BYTES;
pub use pack::{
    ContextPack, ExportNode, PACK_VERSION, PACK_VERSION_V1, PackImportReport,
    compute_pack_checksum, compute_pack_checksum_v2, export_pack, fetch_export_nodes, import_pack,
    normalize_export_node, render_jsonl, render_markdown, verify_pack,
};
