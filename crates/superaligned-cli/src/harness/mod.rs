pub mod aclp;
pub mod detect;
pub mod install;
pub mod instructions;
pub mod openclaw_cli;
pub mod plan;
pub mod settings;
pub mod yaml;

pub use detect::{HarnessStatus, Probe, detect_all, detect_harness, display_name, status_all};
pub use install::{apply, connect, disconnect};
pub use plan::{
    HARNESS_IDS, InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, is_harness_id,
    is_toml_harness, is_yaml_harness, mcp_config_path_in, plan_for_env,
};
