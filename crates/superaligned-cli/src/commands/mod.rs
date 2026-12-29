pub mod auth;
mod auth_page;
#[cfg(any(unix, test))]
pub mod cloud_wizard;
pub mod config;
pub mod consolidate;
pub mod doctor;
pub mod embeddings;
pub mod entity;
pub mod events;
pub mod export;
pub mod gc;
pub mod hook;
pub mod import;
pub mod init;
pub mod init_wizard;
pub mod install;
pub mod mcp;
pub mod memory;
pub mod migrate;
pub mod ontology;
pub mod playbooks;
pub mod serve;
pub mod service;
pub mod star_hint;
pub mod stats;
pub mod systemd;
#[cfg(test)]
pub mod test_cloud;
#[cfg(test)]
pub mod test_http;
pub mod tidy;
pub mod tool;
pub mod uninstall;
pub mod update;
pub mod use_mode;
pub mod windows_service;
pub mod worker;
