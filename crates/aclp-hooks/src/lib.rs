pub mod adapters;
pub mod credentials;
pub mod edits;
pub mod error;
pub mod files;
pub mod harness;
pub mod health;
pub mod hook_binary;
pub mod hook_log;
pub mod install;
pub mod paths;
pub mod registry;
pub mod run;
pub mod toml_ops;
pub mod transcript;
pub mod types;
pub mod yaml_ops;

pub use adapters::{Adapter, adapter_for, all_adapters, detect, detect_all};
pub use credentials::{
    Credential, delete_file_credential, read_file_credential, save_file_credential,
};
pub use edits::{Change, ChangeAction, MANAGED, has_legacy_command, owns_command};
pub use error::HookError;
pub use health::{HealthEntry, load_health, record_health, record_server_health};
pub use hook_binary::{ensure_hook_binary, install_hook_binary, sibling_hook_binary};
pub use hook_log::{HookLogEntry, HookRunOutcome, MAX_LOG_BYTES, log_hook};
pub use install::{InstallStatus, describe, install, status, uninstall};
pub use paths::{
    HookEnv, Platform, appdata_dir, config_dir, credentials_path, health_path, hook_log_path,
    registry_path, xdg_config_dir,
};
pub use registry::{
    HarnessScope, OnError, REGISTRY_VERSION, Registry, ServerAuth, ServerEntry, add_server,
    find_server, list_servers, load_registry, remove_server, save_registry, servers_for,
    servers_for_harness, validate_endpoint, validate_name,
};
pub use run::{
    CLIENT_NAME, ContextItem, ContextReply, DispatchOptions, HARNESS_MARGIN_MS, MAX_CONTEXT_BYTES,
    MAX_STDIN_BYTES, MIN_TIMEOUT_MS, NOTIFY_TIMEOUT_MS, REQUEST_TIMEOUT_MS, RunOptions,
    ToolDecision, ToolGuardReply, VERSION, client_info, context_result_schema, dispatch, fire,
    run_hook, tool_guard_result_schema,
};
pub use types::{
    ALL_HARNESSES, AclpEvent, BlockEdit, Edit, FileEdit, HarnessId, HookMessage, HookOutput,
    HookRuntime, HooksEdit, JsonEdit, Outcome, Plan, PlanOptions, SUPPORTED_EVENTS, Scope, Support,
    TomlEdit, YamlListEdit,
};

#[must_use]
pub fn plan(harness: HarnessId, env: &HookEnv, opts: &PlanOptions) -> Plan {
    adapter_for(harness).plan(env, opts)
}
