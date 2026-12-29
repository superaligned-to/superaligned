pub mod adapters;
pub mod cloud;
pub mod credentials;
pub mod edits;
pub mod error;
pub mod files;
pub mod harness;
pub mod health;
pub mod hook_binary;
pub mod hook_log;
pub mod http;
pub mod install;
pub mod paths;
pub mod process;
pub mod registry;
pub mod run;
pub mod toml_ops;
pub mod transcript;
pub mod types;
pub mod yaml_ops;

pub use adapters::opencode::refresh_opencode_plugin;
pub use adapters::{Adapter, adapter_for, all_adapters, detect, detect_all};
pub use credentials::{
    Credential, delete_file_credential, read_file_credential, save_file_credential,
};
pub use edits::{Change, ChangeAction, MANAGED, has_legacy_command, owns_command};
pub use error::HookError;
pub use health::{load_health, record_health};
pub use hook_binary::{ensure_hook_binary, install_hook_binary};
pub use hook_log::{HookLogEntry, HookRunOutcome, log_hook};
pub use install::{describe, install, status, uninstall, validate};
pub use paths::{HookEnv, Platform};
pub use registry::{
    HarnessScope, OnError, REGISTRY_VERSION, Registry, ServerAuth, ServerEntry, add_server,
    find_server, list_servers, load_registry, remove_server, save_registry, servers_for_harness,
    validate_endpoint, validate_name,
};
pub use run::{
    ContextItem, ContextReply, DispatchOptions, MAX_STDIN_BYTES, MEMORY_READ_ONLY_ENV, RunOptions,
    ToolDecision, ToolGuardReply, VERSION, context_result_schema, dispatch, is_memory_read_only,
    run_hook, tool_guard_result_schema,
};
pub use types::{
    ALL_HARNESSES, AclpEvent, BlockEdit, Edit, FileEdit, HarnessId, HookMessage, HookOutput,
    HookRuntime, HooksEdit, JsonEdit, OpenclawPluginConfig, Outcome, Plan, PlanOptions, Scope,
    Support, TomlEdit, YamlListEdit,
};

#[must_use]
pub fn plan(harness: HarnessId, env: &HookEnv, opts: &PlanOptions) -> Plan {
    adapter_for(harness).plan(env, opts)
}
