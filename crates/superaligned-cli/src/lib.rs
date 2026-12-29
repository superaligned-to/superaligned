#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod args;
pub mod cloud;
pub mod commands;
pub mod daemon;
pub mod desktop;
pub mod dispatch;
pub mod graph_state;
pub mod harness;
pub mod help;
pub mod http;
pub mod install_paths;
pub mod paint;
pub mod pg;
pub mod platform;
pub mod private_file;
pub mod renamed;
pub mod result;
pub mod sys;

use std::io::{IsTerminal as _, Write as _};

use result::CommandResult;

pub async fn run(argv: &[String]) -> i32 {
    superaligned_engine::service::tls::install_crypto_provider();
    let sys = sys::Sys::process();
    let has_terminal = std::io::stderr().is_terminal();
    let check = commands::update::start_passive_check(argv, &sys, has_terminal);
    let res = dispatch::main_fn(argv, &sys).await;
    emit(&res);
    if has_terminal && let Some(line) = renamed::notice(argv) {
        eprintln!("{line}");
    }
    if let Some(notice) =
        commands::update::finish_passive_check(check, env!("CARGO_PKG_VERSION"), || {
            commands::update::current_provenance(&sys.home)
        })
        .await
    {
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "{notice}");
        let _ = err.flush();
    }
    let interactive = commands::init_wizard::is_interactive(&sys.env);
    if let Some(hint) =
        commands::star_hint::star_hint(argv, i64::from(res.exit_code), interactive, &sys)
    {
        println!("\n{hint}");
    }
    i32::try_from(res.exit_code).unwrap_or(1)
}

pub fn emit(res: &CommandResult) {
    let mut out = std::io::stdout().lock();
    for line in &res.out {
        let _ = writeln!(out, "{line}");
    }
    let _ = out.flush();
    let mut err = std::io::stderr().lock();
    for line in &res.err {
        let _ = writeln!(err, "{line}");
    }
    let _ = err.flush();
}
