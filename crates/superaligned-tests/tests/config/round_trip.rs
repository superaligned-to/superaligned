use serde_json::Value;
use superaligned_engine::core::compat::Env;
use superaligned_engine::service::config::{
    self, expand_tilde_in, home_config_path, is_loopback_host, load_config_file, parse_config,
};
use superaligned_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/config/config-cases.json");
const FIXTURE_HOME: &str = "/fixture-home";

fn fixture() -> Value {
    match serde_json::from_str::<Value>(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

#[test]
fn the_recorded_tilde_and_host_cases_hold() {
    let fixture = fixture();
    let home = config::default_home();
    for case in array(&fixture, "tilde") {
        let input = text(case, "input");
        let expected = text(case, "expected").replace("<HOME>", &home);
        assert_eq!(expand_tilde_in(input, &home), expected, "{input:?}");
    }
    for case in array(&fixture, "hosts") {
        let host = text(case, "host");
        assert_eq!(
            is_loopback_host(host),
            field(case, "loopback").as_bool().unwrap_or(false),
            "{host}: loopback"
        );
    }
    assert_eq!(
        home_config_path(FIXTURE_HOME),
        format!("{FIXTURE_HOME}/.superaligned/config.toml"),
        "the home config path names config.toml under ~/.superaligned"
    );
}

#[test]
fn a_rust_written_config_reads_back_identically() {
    let empty = Env::new();
    let raw = serde_json::from_str::<Value>(
        r#"{
            "listen_port": "9090",
            "database_url": "postgres://user@host/db"
        }"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let config = parse_config(&raw, &empty).unwrap_or_else(|error| panic!("{error}"));
    let dir = temp_dir("superaligned-config-rust-");
    let file = dir.path().join("config.toml");
    std::fs::write(
        &file,
        superaligned_engine::core::toml_json::to_string(&config.to_json_value()),
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let reread = load_config_file(&file.to_string_lossy(), &empty, false)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        reread, config,
        "the file written by the Rust reader does not round-trip"
    );
}
