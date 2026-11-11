#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.get(1).map(String::as_str) == Some("--selftest") {
        let prompt = args.get(2).map_or("memory", String::as_str);

        std::process::exit(if memory_desktop::selftest(prompt) {
            0
        } else {
            1
        });
    }

    memory_desktop::run();
}
