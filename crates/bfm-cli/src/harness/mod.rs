pub mod detect;
pub mod install;
pub mod plan;
pub mod settings;

pub use detect::{
    Detected, HarnessStatus, Probe, detect_all, detect_harness, display_name, login_path, probe_of,
    status_all,
};
pub use install::{ApplyResult, apply, connect, disconnect};
pub use plan::{
    HARNESS_IDS, InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, is_harness_id,
    mcp_config_path, mcp_config_path_in, mcp_snippet, plan_for, plan_for_env,
};

#[must_use]
pub fn http_client() -> Option<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().build().ok()
}
