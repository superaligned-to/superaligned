#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod args;
pub mod commands;
pub mod daemon;
pub mod dispatch;
pub mod harness;
pub mod http;
pub mod install_paths;
pub use bfm_engine::llm;
pub mod mcp_bridge;
pub use bfm_engine::pg as pg_embedded;
pub mod platform;
pub mod private_file;
pub mod result;
pub mod server_guard;
pub mod sys;

use std::io::Write as _;

use result::CommandResult;

pub async fn run(argv: &[String]) -> i32 {
    bfm_engine::service::tls::install_crypto_provider();
    let sys = sys::Sys::process();
    if argv.first().map(String::as_str) == Some("mcp-bridge") {
        let mut stderr = std::io::stderr().lock();
        return mcp_bridge::run_args(
            &argv[1..],
            tokio::io::BufReader::new(tokio::io::stdin()),
            std::io::stdout(),
            &mut stderr,
            &sys.env,
            &sys.home,
        )
        .await;
    }
    let res = dispatch::main_fn(argv, &sys).await;
    emit(&res);
    if res.linger {
        std::future::pending::<()>().await;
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
