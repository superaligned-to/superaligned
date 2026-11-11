//! Config consumer contract tests for tilde expansion, host classification,
//! private file permissions and config round-tripping.

use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_service::config::{
    self, expand_tilde_in, home_config_path, is_loopback_host, is_private_host, load_config_file,
    parse_config,
};
use memory_service::env_compat::Env;
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/config/config-cases.json");
const FIXTURE_HOME: &str = "/fixture-home";

fn fixture() -> JsonValue {
    match JsonValue::from_json_str(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

#[allow(unused_variables)]
fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(path, permissions)
            .unwrap_or_else(|error| panic!("could not chmod {path:?}: {error}"));
    }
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
        assert_eq!(
            is_private_host(host),
            field(case, "private").as_bool().unwrap_or(false),
            "{host}: private"
        );
    }
    assert_eq!(
        home_config_path(FIXTURE_HOME),
        format!("{FIXTURE_HOME}/.memory/memory.toml"),
        "the home config path follows the renamed application"
    );
}

#[test]
fn a_rust_written_config_reads_back_identically() {
    let empty = Env::new();
    let raw = JsonValue::from_json_str(
        r#"{
            "default_namespace": "team",
            "namespaces": [{"name": "team", "profiles": ["coding", "product"]}, {"name": "home"}],
            "listen_port": "9090",
            "backup_pg_dump": "off",
            "storage_driver": "postgres",
            "database_url": "postgres://user@host/db",
            "mmr_lambda": 0.5,
            "codex_home": "~/codex"
        }"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let config = parse_config(&raw, &empty, FIXTURE_HOME).unwrap_or_else(|error| panic!("{error}"));
    let dir = temp_dir("memory-config-rust-");
    let file = dir.path().join("memory.toml");
    std::fs::write(
        &file,
        memory_core::toml_json::to_string(&config.to_json_value()),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    set_mode(&file, 0o600);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file)
            .unwrap_or_else(|error| panic!("could not stat {file:?}: {error}"))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "config file permissions are private");
    }

    let reread = load_config_file(&file.to_string_lossy(), &empty, FIXTURE_HOME, true)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        reread.to_json_value(),
        config.to_json_value(),
        "the file written by the Rust reader does not round-trip"
    );
}
