use std::process::Command;

#[test]
fn version_flag_prints_the_crate_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_superaligned-server"))
        .arg("--version")
        .output()
        .map_err(|e| e.to_string());
    let out = out.as_ref().map(|o| String::from_utf8_lossy(&o.stdout));
    assert_eq!(
        out.as_deref(),
        Ok(concat!(
            "superaligned-server ",
            env!("CARGO_PKG_VERSION"),
            "\n"
        ))
    );
}
