use std::path::Path;

use memory_service::config::Config;
use memory_service::profile::{DEFAULT_RESERVED, PRESETS, resolve};

pub const TYPES_WARN_ABOVE: usize = 10;

pub fn check(cfg: &Config, home: &str, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    let dir = Path::new(&memory_core::compat::state_dir(home)).join("profiles");
    let mut failed = false;

    for ns in cfg.namespaces.iter().filter(|n| !n.profiles.is_empty()) {
        match resolve(&ns.profiles, &DEFAULT_RESERVED, PRESETS, Some(&dir)) {
            Ok(v) => {
                out.push(format!(
                    "profiles for namespace {}: {}",
                    ns.name,
                    ns.profiles.join(", ")
                ));

                for (kind, n) in [
                    ("entity types", v.entity_types.len()),
                    ("categories", v.categories.len()),
                    ("edge types", v.edge_types.len()),
                ] {
                    if n > TYPES_WARN_ABOVE {
                        out.push(format!(
                            "warning: namespace {} adds {n} {kind}, and extraction gets less reliable above {TYPES_WARN_ABOVE}",
                            ns.name
                        ));
                    }
                }
            }
            Err(e) => {
                err.push(format!("profiles for namespace {}: {e}", ns.name));
                failed = true;
            }
        }
    }

    failed
}

#[cfg(test)]
mod tests {
    use memory_core::compat::Env;
    use memory_core::js_json::JsonValue;
    use memory_service::config::parse_config;

    use super::*;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("{tag}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
        Dir(p)
    }

    fn cfg_with(profiles: &str) -> Config {
        let raw = JsonValue::from_json_str(&format!(
            r#"{{"namespaces":[{{"name":"work","profiles":[{profiles}]}}]}}"#
        ))
        .unwrap_or_else(|e| panic!("{e}"));

        parse_config(&raw, &Env::new(), "/fixture-home").unwrap_or_else(|e| panic!("{e}"))
    }

    fn write(home: &Path, id: &str, text: &str) {
        let dir = home.join(".memory").join("profiles");

        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join(format!("{id}.toml")), text).unwrap_or_else(|e| panic!("{e}"));
    }

    fn run(cfg: &Config, home: &Path) -> (bool, Vec<String>, Vec<String>) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let failed = check(cfg, &home.to_string_lossy(), &mut out, &mut err);

        (failed, out, err)
    }

    #[test]
    fn a_namespace_with_no_profiles_prints_nothing() {
        let home = temp_dir("memory-doctor-profiles-none-");
        let raw = JsonValue::from_json_str(r#"{"namespaces":[{"name":"work"}]}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg =
            parse_config(&raw, &Env::new(), "/fixture-home").unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(run(&cfg, home.path()), (false, Vec::new(), Vec::new()));
    }

    #[test]
    fn a_resolvable_profile_is_listed_without_a_warning() {
        let home = temp_dir("memory-doctor-profiles-ok-");

        write(
            home.path(),
            "acme",
            "id = \"acme\"\n[[entity_types]]\nprefix = \"queue\"\ndesc = \"A queue\"",
        );

        let (failed, out, err) = run(&cfg_with("\"acme\""), home.path());

        assert!(!failed);
        assert_eq!(out, ["profiles for namespace work: acme"]);
        assert!(err.is_empty());
    }

    #[test]
    fn more_than_ten_added_types_of_one_kind_warns() {
        let home = temp_dir("memory-doctor-profiles-many-");
        let mut text = String::from("id = \"big\"\n");

        for i in 0..=TYPES_WARN_ABOVE {
            text.push_str(&format!(
                "[[entity_types]]\nprefix = \"t{i}\"\ndesc = \"d\"\n"
            ));
        }

        write(home.path(), "big", &text);

        let (failed, out, _) = run(&cfg_with("\"big\""), home.path());

        assert!(!failed);
        assert_eq!(out.len(), 2);
        assert!(out[1].starts_with("warning: namespace work adds 11 entity types"));
    }

    #[test]
    fn exactly_ten_added_types_do_not_warn() {
        let home = temp_dir("memory-doctor-profiles-ten-");
        let mut text = String::from("id = \"ten\"\n");

        for i in 0..TYPES_WARN_ABOVE {
            text.push_str(&format!(
                "[[entity_types]]\nprefix = \"t{i}\"\ndesc = \"d\"\n"
            ));
        }

        write(home.path(), "ten", &text);

        let (_, out, _) = run(&cfg_with("\"ten\""), home.path());

        assert_eq!(out.len(), 1);
    }

    #[test]
    fn an_unknown_or_invalid_profile_fails_the_check() {
        let home = temp_dir("memory-doctor-profiles-bad-");

        write(home.path(), "broken", "id = \"broken\"\nnope = 1");

        let (failed, out, err) = run(&cfg_with("\"missing\""), home.path());

        assert!(failed);
        assert!(out.is_empty());
        assert!(err[0].starts_with("profiles for namespace work: unknown profile 'missing'"));

        let (failed, _, err) = run(&cfg_with("\"broken\""), home.path());

        assert!(failed);
        assert!(err[0].ends_with("<root>: unknown key 'nope'"));
    }
}
