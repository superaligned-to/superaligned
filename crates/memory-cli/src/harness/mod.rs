pub mod aclp_cli;
pub mod aclp_registry;
pub mod hook_command;
pub mod install;
pub mod native;
pub mod openclaw;
pub mod plan;
pub mod settings;

pub use plan::{
    HARNESS_IDS, InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, plan_for,
};

pub fn http_client() -> Option<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().build().ok()
}
