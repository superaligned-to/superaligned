use bfm_engine::server::boot::{BootOpts, boot};
use bfm_engine::service::config::Config;

use crate::result::CommandResult;

pub async fn run_serve(cfg: &Config) -> CommandResult {
    bfm_engine::core::log::set_level(
        bfm_engine::core::log::Level::parse(cfg.log_level.as_str())
            .unwrap_or(bfm_engine::core::log::Level::Info),
    );
    match boot(cfg.clone(), BootOpts::default()).await {
        Ok(booted) => {
            println!(
                "BFM listening on {}:{}",
                cfg.listen_address, cfg.listen_port
            );
            booted.wait_for_signal().await;
            CommandResult::ok(Vec::new())
        }
        Err(e) => CommandResult::fail(vec![e.0]),
    }
}
