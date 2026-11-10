use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use memory_service::config::Config;
use memory_service::llm::chatgpt_auth::{Endpoints, LoginOpts, Store, login, status};
use memory_service::llm::openai::http_client;

use crate::result::CommandResult;

const USAGE: &str = "usage: memory login chatgpt [--status] | memory logout chatgpt";

fn open(url: &str) {
    println!("open this URL to sign in:\n{url}");
    let _ = std::process::Command::new("open").arg(url).status();
}

pub async fn run_login(cfg: &Config, args: &[String]) -> CommandResult {
    if args.first().map(String::as_str) != Some("chatgpt") {
        return CommandResult::fail(vec![USAGE.to_owned()]);
    }
    let store = Store::in_dir(Path::new(&cfg.data_dir));
    if args.iter().any(|a| a == "--status") {
        return match store.load() {
            Ok(c) => CommandResult::ok(vec![status(c.as_ref())]),
            Err(e) => CommandResult::fail(vec![e.message]),
        };
    }
    memory_service::tls::install_crypto_provider();
    let http = match http_client() {
        Ok(h) => h,
        Err(e) => return CommandResult::fail(vec![e.message]),
    };
    let ep = Endpoints::default();
    let res = login(LoginOpts {
        store: &store,
        http: &http,
        ep: &ep,
        open: Arc::new(open),
        timeout: Duration::from_secs(300),
    })
    .await;
    match res {
        Ok(id) => CommandResult::ok(vec![format!(
            "signed in{}",
            id.email.map(|e| format!(" as {e}")).unwrap_or_default()
        )]),
        Err(e) => CommandResult::fail(vec![e.message]),
    }
}

pub fn run_logout(cfg: &Config, args: &[String]) -> CommandResult {
    if args.first().map(String::as_str) != Some("chatgpt") {
        return CommandResult::fail(vec![USAGE.to_owned()]);
    }
    match Store::in_dir(Path::new(&cfg.data_dir)).clear() {
        Ok(true) => CommandResult::ok(vec!["signed out".to_owned()]),
        Ok(false) => CommandResult::ok(vec!["was not signed in".to_owned()]),
        Err(e) => CommandResult::fail(vec![e.message]),
    }
}
