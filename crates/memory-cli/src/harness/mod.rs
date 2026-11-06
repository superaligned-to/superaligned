pub mod aclp;
pub mod credential;
pub mod install;
pub mod legacy;
pub mod native;
pub mod openclaw;
pub mod plan;
pub mod settings;
pub mod templates;

pub use plan::{
    HARNESS_IDS, InstallError, InstallOpts, InstallPlan, InstallTarget, Merge, plan_for,
};

pub fn http_client() -> Option<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().build().ok()
}
