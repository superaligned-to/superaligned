#![forbid(unsafe_code)]
#![recursion_limit = "512"]

pub mod aclp_bridge;
pub mod args;
pub mod backend;
pub mod commands;
pub mod daemon;
pub mod dispatch;
pub mod harness;
pub mod http;
pub mod install_paths;
pub mod mcp_bridge;
pub mod native_hooks;
pub mod pg_embedded;
pub mod private_file;
pub mod prompt;
pub mod result;
pub mod server_guard;
pub mod sys;

use std::io::Write as _;

use result::CommandResult;

pub async fn run(argv: &[String]) -> i32 {
    memory_service::tls::install_crypto_provider();
    let sys = sys::Sys::process();
    if argv.len() == 2 && argv[0] == "aclp" && argv[1] == "serve" {
        let mut stderr = std::io::stderr().lock();
        return aclp_bridge::run(
            tokio::io::stdin(),
            tokio::io::stdout(),
            &mut stderr,
            &sys.env,
            &sys.home,
        )
        .await;
    }
    // The stdio MCP entry the harness installers write: it forwards JSON-RPC to
    // the server's /mcp with this machine's hook credential, because a hosted
    // install's MCP endpoint is bearer-only and a harness config must not carry
    // a token.
    if argv.len() == 1 && argv[0] == "mcp-bridge" {
        let mut stderr = std::io::stderr().lock();
        return mcp_bridge::run(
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
