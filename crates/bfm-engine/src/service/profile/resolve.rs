//! Resolving a profile by id from presets and the user directory, with inheritance.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

use crate::core::vocab::EdgeRole;

use super::{
    Category, EntityType, FILE_MAX_BYTES, Instructions, Preset, Profile, ProfileError, Vocabulary,
    parse_profile, valid_id,
};

pub(super) fn resolve(
    ids: &[String],
    presets: &[Preset],
    user_dir: Option<&Path>,
) -> Result<Vocabulary, ProfileError> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut profiles: Vec<Profile> = Vec::with_capacity(ids.len());

    for id in ids {
        if !seen.insert(id.as_str()) {
            return Err(ProfileError::message(format!(
                "profile '{id}' is listed twice"
            )));
        }

        profiles.push(load(id, presets, user_dir)?);
    }

    merge(&profiles)
}

fn load(id: &str, presets: &[Preset], user_dir: Option<&Path>) -> Result<Profile, ProfileError> {
    if !valid_id(id) {
        return Err(ProfileError::message(format!(
            "profile id '{id}' must use lowercase letters, digits, '.', '_' and '-'"
        )));
    }

    let preset = presets.iter().find(|p| p.id == id);
    let file = user_dir.map(|dir| dir.join(format!("{id}.toml")));
    let user = file.as_deref().filter(|p| p.is_file());

    match (preset, user) {
        (Some(_), Some(path)) => Err(ProfileError::message(format!(
            "profile '{id}': {} reuses the id of a preset",
            path.display()
        ))),
        (Some(p), None) => {
            parse_profile(p.text, Some(id)).map_err(|err| within(&format!("preset '{id}'"), &err))
        }
        (None, Some(path)) => read(path, id),
        (None, None) => Err(ProfileError::message(format!(
            "unknown profile '{id}': no preset with that id{}",
            match &file {
                Some(p) => format!(" and no file {}", p.display()),
                None => String::new(),
            }
        ))),
    }
}

fn read(path: &Path, id: &str) -> Result<Profile, ProfileError> {
    let at = format!("profile '{id}' ({})", path.display());

    let fail = |err: std::io::Error| ProfileError::message(format!("{at}: {err}"));
    let meta = std::fs::symlink_metadata(path).map_err(fail)?;

    if !meta.is_file() {
        return Err(ProfileError::message(format!(
            "{at}: must be a regular file, not a link or device"
        )));
    }

    if meta.len() > FILE_MAX_BYTES {
        return Err(ProfileError::message(format!(
            "{at}: is {} bytes, the limit is {FILE_MAX_BYTES}",
            meta.len()
        )));
    }

    let mut text = String::new();

    std::fs::File::open(path)
        .and_then(|f| f.take(FILE_MAX_BYTES + 1).read_to_string(&mut text))
        .map_err(fail)?;

    if text.len() as u64 > FILE_MAX_BYTES {
        return Err(ProfileError::message(format!(
            "{at}: is over the limit of {FILE_MAX_BYTES} bytes"
        )));
    }

    parse_profile(&text, Some(id)).map_err(|err| within(&at, &err))
}

fn within(at: &str, err: &ProfileError) -> ProfileError {
    ProfileError::message(format!("{at}: {err}"))
}

fn merge(profiles: &[Profile]) -> Result<Vocabulary, ProfileError> {
    let mut vocab = Vocabulary::default();
    let mut extract: Vec<&str> = Vec::new();
    let mut judge: Vec<&str> = Vec::new();

    for p in profiles {
        for t in &p.entity_types {
            upsert(&mut vocab.entity_types, t.clone(), |x: &EntityType| {
                &x.prefix
            });
        }

        for c in &p.categories {
            upsert(&mut vocab.categories, c.clone(), |x: &Category| &x.name);
        }

        for e in &p.edge_types {
            let mut def = e.clone();
            if def.role.is_none() {
                def.role = vocab
                    .edge_types
                    .iter()
                    .find(|x| x.name == def.name && x.role != Some(EdgeRole::Label))
                    .and_then(|x| x.role);
                if def.role.is_none() {
                    return Err(ProfileError::message(format!(
                        "profile '{}': edge type '{}' needs a role or entity endpoints",
                        p.id, def.name
                    )));
                }
            }
            if let Some(index) = vocab.edge_types.iter().position(|x| {
                x.name == def.name
                    && (x.role == Some(EdgeRole::Label)) == (def.role == Some(EdgeRole::Label))
            }) {
                vocab.edge_types[index] = def;
            } else {
                vocab.edge_types.push(def);
            }
        }

        extract.extend(p.instructions.extract.as_deref());
        judge.extend(p.instructions.judge.as_deref());
    }

    check_endpoints(profiles, &vocab)?;

    vocab.instructions = Instructions {
        extract: joined(&extract),
        judge: joined(&judge),
    };

    Ok(vocab)
}

fn upsert<T>(into: &mut Vec<T>, val: T, key: impl Fn(&T) -> &String) {
    match into.iter().position(|x| key(x) == key(&val)) {
        Some(i) => into[i] = val,
        None => into.push(val),
    }
}

fn check_endpoints(profiles: &[Profile], vocab: &Vocabulary) -> Result<(), ProfileError> {
    let known = |p: &str| vocab.entity_types.iter().any(|t| t.prefix == p);

    for e in &vocab.edge_types {
        if e.role != Some(EdgeRole::Label) {
            continue;
        }
        let origin = profiles
            .iter()
            .rev()
            .find(|p| {
                p.edge_types
                    .iter()
                    .any(|x| x.name == e.name && x.role == e.role)
            })
            .map_or("", |p| p.id.as_str());

        for side in [("from", &e.from), ("to", &e.to)] {
            if let Some(p) = side.1.iter().find(|p| !known(p)) {
                return Err(ProfileError::message(format!(
                    "profile '{origin}': edge type '{}' {} '{p}', which no listed profile defines",
                    e.name, side.0
                )));
            }
        }
    }

    Ok(())
}

fn joined(parts: &[&str]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }

    Some(parts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::test_support::temp_dir;

    const CODING: &str = r#"
id = "coding"
[instructions]
extract = "coding extract"
judge = "coding judge"
[[entity_types]]
prefix = "module"
desc = "A module"
[[entity_types]]
prefix = "ticket"
desc = "A ticket"
[[categories]]
name = "fix_pattern"
desc = "A fix"
base_importance = 0.7
[[edge_types]]
name = "depends_on"
desc = "Needs"
from = ["module"]
to = ["module"]
weight = 0.6
"#;

    const PRODUCT: &str = r#"
id = "product"
[instructions]
extract = "product extract"
[[entity_types]]
prefix = "goal"
desc = "A goal"
[[entity_types]]
prefix = "ticket"
desc = "A work item, product flavour"
[[edge_types]]
name = "serves"
desc = "Serves"
from = ["goal"]
to = ["goal"]
weight = 0.5
"#;

    fn presets() -> Vec<Preset> {
        vec![
            Preset {
                id: "coding",
                text: CODING,
            },
            Preset {
                id: "product",
                text: PRODUCT,
            },
        ]
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn run(list: &[&str]) -> Result<Vocabulary, ProfileError> {
        resolve(&ids(list), &presets(), None)
    }

    fn err(res: Result<Vocabulary, ProfileError>) -> String {
        match res {
            Ok(_) => String::new(),
            Err(e) => e.text().to_owned(),
        }
    }

    #[test]
    fn no_profiles_resolve_to_an_empty_vocabulary() {
        assert_eq!(
            run(&[]).unwrap_or_else(|e| panic!("{e}")),
            Vocabulary::default()
        );
    }

    #[test]
    fn one_profile_adds_its_types_and_instructions() {
        let v = run(&["coding"]).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(v.entity_types.len(), 2);
        assert_eq!(v.categories[0].name, "fix_pattern");
        assert_eq!(v.edge_types[0].name, "depends_on");
        assert_eq!(v.instructions.extract.as_deref(), Some("coding extract"));
        assert_eq!(v.instructions.judge.as_deref(), Some("coding judge"));
    }

    #[test]
    fn profiles_union_and_fragments_append_in_the_listed_order() {
        let v = run(&["coding", "product"]).unwrap_or_else(|e| panic!("{e}"));
        let prefixes: Vec<&str> = v.entity_types.iter().map(|t| t.prefix.as_str()).collect();

        assert_eq!(prefixes, ["module", "ticket", "goal"]);
        assert_eq!(
            v.instructions.extract.as_deref(),
            Some("coding extract\nproduct extract")
        );
        assert_eq!(v.instructions.judge.as_deref(), Some("coding judge"));

        let r = run(&["product", "coding"]).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            r.instructions.extract.as_deref(),
            Some("product extract\ncoding extract")
        );
    }

    #[test]
    fn a_later_profile_wins_on_a_same_name_type_and_keeps_its_position() {
        let v = run(&["coding", "product"]).unwrap_or_else(|e| panic!("{e}"));
        let ticket = v.entity_types.iter().find(|t| t.prefix == "ticket");

        assert_eq!(
            ticket.map(|t| t.desc.as_str()),
            Some("A work item, product flavour")
        );
        assert_eq!(
            v.entity_types
                .iter()
                .filter(|t| t.prefix == "ticket")
                .count(),
            1
        );

        let r = run(&["product", "coding"]).unwrap_or_else(|e| panic!("{e}"));
        let ticket = r.entity_types.iter().find(|t| t.prefix == "ticket");

        assert_eq!(ticket.map(|t| t.desc.as_str()), Some("A ticket"));
    }

    #[test]
    fn defaults_can_be_redefined() {
        let overlay = r#"id = "custom"
[[entity_types]]
prefix = "person"
desc = "A contact"
[[categories]]
name = "fact"
desc = "A verified claim"
base_importance = 0.8
[[edge_types]]
name = "about"
desc = "Connects to a topic"
weight = 0.25
"#;
        let mut presets = crate::service::profile::PRESETS.to_vec();
        presets.push(Preset {
            id: "custom",
            text: overlay,
        });
        let vocab =
            resolve(&ids(&["default", "custom"]), &presets, None).unwrap_or_else(|e| panic!("{e}"));
        let compiled = crate::service::profile::compile(&vocab).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(compiled.base_importance("fact"), 0.8);
        assert!(!compiled.is_actor("person"));
        assert_eq!(compiled.weight("about"), 0.25);
        assert_eq!(
            compiled
                .edge_for(EdgeRole::Mention)
                .map(|def| def.name.as_str()),
            Some("about")
        );
    }

    #[test]
    fn an_edge_endpoint_that_nothing_defines_is_an_error() {
        let text = "id = \"x\"\n[[edge_types]]\nname = \"e\"\ndesc = \"d\"\nfrom = [\"ghost\"]\nto = [\"ghost\"]\nweight = 0.5";
        let res = resolve(&ids(&["x"]), &[Preset { id: "x", text }], None);

        assert_eq!(
            err(res),
            "profile 'x': edge type 'e' from 'ghost', which no listed profile defines"
        );
    }

    #[test]
    fn an_endpoint_may_come_from_another_profile() {
        let text = "id = \"x\"\n[[edge_types]]\nname = \"e\"\ndesc = \"d\"\nfrom = [\"goal\"]\nto = [\"person\"]\nweight = 0.5";
        let mut ps = presets();
        ps.push(crate::service::profile::PRESETS[0]);
        ps.push(Preset { id: "x", text });

        assert!(err(resolve(&ids(&["default", "product", "x"]), &ps, None)).is_empty());
        assert!(err(resolve(&ids(&["x"]), &ps, None)).contains("'goal'"));
    }

    #[test]
    fn an_unknown_duplicate_or_malformed_id_is_an_error() {
        assert_eq!(
            err(run(&["nope"])),
            "unknown profile 'nope': no preset with that id"
        );
        assert_eq!(
            err(run(&["coding", "coding"])),
            "profile 'coding' is listed twice"
        );
        assert!(err(run(&["../etc/passwd"])).contains("must use lowercase letters"));
        assert!(err(run(&["Coding"])).contains("must use lowercase letters"));
    }

    #[test]
    fn a_user_profile_loads_from_the_user_directory() {
        let dir = temp_dir("memory-profile-user-");

        std::fs::write(
            dir.path().join("acme.toml"),
            "id = \"acme\"\n[[entity_types]]\nprefix = \"queue\"\ndesc = \"A queue\"",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let v = resolve(&ids(&["coding", "acme"]), &presets(), Some(dir.path()))
            .unwrap_or_else(|e| panic!("{e}"));

        assert!(v.entity_types.iter().any(|t| t.prefix == "queue"));
        assert!(v.entity_types.iter().any(|t| t.prefix == "module"));
    }

    #[test]
    fn a_user_profile_cannot_reuse_a_preset_id() {
        let dir = temp_dir("memory-profile-reuse-");

        std::fs::write(dir.path().join("coding.toml"), "id = \"coding\"")
            .unwrap_or_else(|e| panic!("{e}"));

        let res = resolve(&ids(&["coding"]), &presets(), Some(dir.path()));

        assert!(err(res).contains("reuses the id of a preset"));
    }

    #[test]
    fn a_user_file_whose_id_disagrees_with_its_name_is_an_error() {
        let dir = temp_dir("memory-profile-mismatch-");

        std::fs::write(dir.path().join("acme.toml"), "id = \"other\"")
            .unwrap_or_else(|e| panic!("{e}"));

        let res = resolve(&ids(&["acme"]), &[], Some(dir.path()));
        let msg = err(res);

        assert!(msg.contains("acme.toml"));
        assert!(msg.contains("'other' does not match the profile name 'acme'"));
    }

    #[test]
    fn a_user_file_over_the_size_cap_is_refused_unread() {
        let dir = temp_dir("memory-profile-big-");
        let body = format!("id = \"big\"\n# {}", "x".repeat(FILE_MAX_BYTES as usize));

        std::fs::write(dir.path().join("big.toml"), body).unwrap_or_else(|e| panic!("{e}"));

        let res = resolve(&ids(&["big"]), &[], Some(dir.path()));

        assert!(err(res).contains("the limit is 65536"));
    }

    #[cfg(unix)]
    #[test]
    fn a_user_file_that_is_a_symlink_is_refused() {
        let dir = temp_dir("memory-profile-link-");
        let real = dir.path().join("real.txt");

        std::fs::write(&real, "id = \"linked\"").unwrap_or_else(|e| panic!("{e}"));
        std::os::unix::fs::symlink(&real, dir.path().join("linked.toml"))
            .unwrap_or_else(|e| panic!("{e}"));

        let res = resolve(&ids(&["linked"]), &[], Some(dir.path()));

        assert!(err(res).contains("must be a regular file"));
    }

    #[test]
    fn a_parse_error_names_the_file_and_the_key_path() {
        let dir = temp_dir("memory-profile-bad-");

        std::fs::write(dir.path().join("acme.toml"), "id = \"acme\"\nnope = 1")
            .unwrap_or_else(|e| panic!("{e}"));

        let res = resolve(&ids(&["acme"]), &[], Some(dir.path()));
        let msg = err(res);

        assert!(msg.contains("acme.toml"));
        assert!(msg.ends_with("<root>: unknown key 'nope'"));
    }

    #[test]
    fn a_missing_user_directory_only_fails_for_a_listed_unknown_id() {
        let dir = temp_dir("memory-profile-empty-");
        let missing = dir.path().join("none");

        assert!(err(resolve(&[], &[], Some(&missing))).is_empty());
        assert!(err(resolve(&ids(&["x"]), &[], Some(&missing))).contains("unknown profile 'x'"));
    }
}
