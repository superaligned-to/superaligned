#![forbid(unsafe_code)]
#![recursion_limit = "512"]

#[tokio::main]
async fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = superaligned_cli::run(&argv).await;
    std::process::exit(code);
}
