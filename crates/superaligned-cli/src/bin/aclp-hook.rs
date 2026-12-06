#![forbid(unsafe_code)]
#![recursion_limit = "512"]

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!("aclp-hook {}", aclp_hooks::VERSION);
        return;
    }
    let mut argv = vec!["hook".to_owned()];
    argv.extend(args);
    let code = superaligned_cli::run(&argv).await;
    std::process::exit(code);
}
