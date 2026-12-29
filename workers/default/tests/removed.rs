#![forbid(unsafe_code)]

use aclp_hooks::process::command;

#[test]
fn removed_metrics_settings_are_named_in_one_line_and_do_not_stop_the_worker() {
    let home = std::env::temp_dir().join(format!("sa_removed_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    let cfg = home.join("worker.toml");
    std::fs::write(
        &cfg,
        "metrics_address = \"127.0.0.1:9465\"\n\n[telemetry]\nservice_name = \"w\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let out = command(env!("CARGO_BIN_EXE_superaligned-worker"))
        .args(["install", "claude-code", "--dry-run"])
        .args(["--metrics-listen", "127.0.0.1:9465", "--config"])
        .arg(&cfg)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("SUPERALIGNED_HOME", home.join("sa"))
        .env("SUPERALIGNED_WORKER_METRICS_ADDRESS", "127.0.0.1:9465")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let lines: Vec<&str> = err.lines().filter(|l| l.contains("ignored")).collect();
    assert_eq!(lines.len(), 1, "{err}");
    for name in [
        "telemetry",
        "metrics_address",
        "SUPERALIGNED_WORKER_METRICS_ADDRESS",
        "--metrics-listen",
    ] {
        assert!(lines[0].contains(name), "{err}");
    }
    let _ = std::fs::remove_dir_all(&home);
}
