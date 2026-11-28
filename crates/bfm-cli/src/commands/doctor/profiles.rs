use bfm_engine::service::config::Config;
use bfm_engine::service::profile::{default_profile, directory, load_configured};

pub const TYPES_WARN_ABOVE: usize = 10;

pub fn check(cfg: &Config, home: &str, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    match load_configured(cfg, Some(&directory(home))) {
        Ok((vocab, _)) => {
            if cfg.default_ontology != "default" {
                out.push(format!("default ontology: {}", cfg.default_ontology));
            }
            if !cfg.profiles.is_empty() {
                out.push(format!("profiles: {}", cfg.profiles.join(", ")));
            }

            let default = default_profile();
            let entities = vocab
                .entity_types
                .iter()
                .filter(|t| {
                    !default
                        .entity_types
                        .iter()
                        .any(|def| def.prefix == t.prefix)
                })
                .count();
            let categories = vocab
                .categories
                .iter()
                .filter(|c| !default.categories.iter().any(|def| def.name == c.name))
                .count();
            let edges = vocab
                .edge_types
                .iter()
                .filter(|e| {
                    !default
                        .edge_types
                        .iter()
                        .any(|def| def.name == e.name && def.from.is_empty() == e.from.is_empty())
                })
                .count();
            for (kind, n) in [
                ("entity types", entities),
                ("categories", categories),
                ("edge types", edges),
            ] {
                if n > TYPES_WARN_ABOVE {
                    out.push(format!(
                        "warning: profiles add {n} {kind}, and extraction gets less reliable above {TYPES_WARN_ABOVE}"
                    ));
                }
            }
            false
        }
        Err(e) => {
            err.push(e);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bfm_engine::core::compat::Env;
    use bfm_engine::service::config::parse_config;
    use serde_json::Value;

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
        let raw = serde_json::from_str::<Value>(&format!(r#"{{"profiles":[{profiles}]}}"#))
            .unwrap_or_else(|e| panic!("{e}"));

        parse_config(&raw, &Env::new(), "/fixture-home").unwrap_or_else(|e| panic!("{e}"))
    }

    fn write(home: &Path, id: &str, text: &str) {
        let dir = home.join(".bfm").join("profiles");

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
    fn no_profiles_prints_nothing() {
        let home = temp_dir("memory-doctor-profiles-none-");
        let raw = serde_json::from_str::<Value>(r#"{}"#).unwrap_or_else(|e| panic!("{e}"));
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
        assert_eq!(out, ["profiles: acme"]);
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
        assert!(out[1].starts_with("warning: profiles add 11 entity types"));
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
    fn the_base_is_checked_without_overlays() {
        let home = temp_dir("memory-doctor-ontology-");
        let mut cfg = cfg_with("");
        cfg.default_ontology = "missing".to_owned();

        let (failed, out, err) = run(&cfg, home.path());
        assert!(failed);
        assert!(out.is_empty());
        assert!(err[0].starts_with("profiles: unknown profile 'missing'"));

        cfg.default_ontology = "none".to_owned();
        let (failed, out, err) = run(&cfg, home.path());
        assert!(!failed);
        assert_eq!(out, ["default ontology: none"]);
        assert!(err.is_empty());
    }

    #[test]
    fn an_unknown_or_invalid_profile_fails_the_check() {
        let home = temp_dir("memory-doctor-profiles-bad-");

        write(home.path(), "broken", "id = \"broken\"\nnope = 1");

        let (failed, out, err) = run(&cfg_with("\"missing\""), home.path());

        assert!(failed);
        assert!(out.is_empty());
        assert!(err[0].starts_with("profiles: unknown profile 'missing'"));

        let (failed, _, err) = run(&cfg_with("\"broken\""), home.path());

        assert!(failed);
        assert!(err[0].ends_with("<root>: unknown key 'nope'"));
    }
}
