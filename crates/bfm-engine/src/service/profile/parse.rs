//! Parsing a profile TOML file into a `Profile`.

use std::collections::HashSet;

use crate::core::toml_json;
use crate::core::vocab::{EdgeRole, NAME_MAX, valid_name};
use serde_json::{Map, Value};

use super::{
    Category, DESC_MAX, EXTRACT_MAX, EdgeType, EntityType, Instructions, JUDGE_MAX, Profile,
    ProfileError, valid_id,
};

type Entries = Map<String, Value>;
type ItemParser<T> = fn(&Entries, &str) -> Result<(String, T), ProfileError>;

pub(crate) fn parse_profile(text: &str, expect_id: Option<&str>) -> Result<Profile, ProfileError> {
    let root = toml_json::parse(text)
        .map_err(|err| ProfileError::message(format!("not valid TOML: {err}")))?;
    let top = table(&root, "<root>")?;

    only_keys(
        top,
        &[
            "id",
            "instructions",
            "entity_types",
            "categories",
            "edge_types",
        ],
        "<root>",
    )?;

    let id = req_text(top, "id", "id", 64)?;

    if !valid_id(&id) {
        return fail(
            "id",
            format!("'{id}' must use lowercase letters, digits, '.', '_' and '-'"),
        );
    }

    if let Some(want) = expect_id
        && want != id
    {
        return fail(
            "id",
            format!("'{id}' does not match the profile name '{want}'"),
        );
    }

    Ok(Profile {
        id,
        instructions: instructions(top)?,
        entity_types: list(top, "entity_types", entity_type)?,
        categories: list(top, "categories", category)?,
        edge_types: list(top, "edge_types", edge_type)?,
    })
}

fn instructions(top: &Entries) -> Result<Instructions, ProfileError> {
    let Some(val) = get(top, "instructions") else {
        return Ok(Instructions::default());
    };

    let ent = table(val, "instructions")?;

    only_keys(ent, &["extract", "judge", "rerank"], "instructions")?;

    Ok(Instructions {
        extract: opt_text(ent, "extract", "instructions.extract", EXTRACT_MAX)?,
        judge: opt_text(ent, "judge", "instructions.judge", JUDGE_MAX)?,
    })
}

fn list<T>(top: &Entries, key: &str, item: ItemParser<T>) -> Result<Vec<T>, ProfileError> {
    let Some(val) = get(top, key) else {
        return Ok(Vec::new());
    };

    let Some(items) = val.as_array() else {
        return fail(key, "expected an array of tables");
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(items.len());

    for (i, it) in items.iter().enumerate() {
        let path = format!("{key}.{i}");
        let (name, parsed) = item(table(it, &path)?, &path)?;

        if !seen.insert(name.clone()) {
            return fail(&path, format!("'{name}' is defined twice"));
        }

        out.push(parsed);
    }

    Ok(out)
}

fn entity_type(ent: &Entries, path: &str) -> Result<(String, EntityType), ProfileError> {
    only_keys(ent, &["prefix", "desc", "actor", "dashed", "extract"], path)?;

    let prefix = name_of(ent, "prefix", path)?;

    let val = EntityType {
        prefix: prefix.clone(),
        desc: req_text(ent, "desc", path, DESC_MAX)?,
        actor: boolean(ent, "actor", path, false)?,
        dashed: boolean(ent, "dashed", path, false)?,
        extract: boolean(ent, "extract", path, true)?,
    };

    Ok((prefix, val))
}

fn category(ent: &Entries, path: &str) -> Result<(String, Category), ProfileError> {
    only_keys(ent, &["name", "desc", "base_importance", "extract"], path)?;

    let name = name_of(ent, "name", path)?;

    let val = Category {
        name: name.clone(),
        desc: req_text(ent, "desc", path, DESC_MAX)?,
        base_importance: unit(ent, "base_importance", path)?,
        extract: boolean(ent, "extract", path, true)?,
    };

    Ok((name, val))
}

fn edge_type(ent: &Entries, path: &str) -> Result<(String, EdgeType), ProfileError> {
    only_keys(
        ent,
        &["name", "desc", "from", "to", "weight", "timeless", "role"],
        path,
    )?;

    let name = name_of(ent, "name", path)?;

    let role = match get(ent, "role") {
        None => None,
        Some(value) => Some(match value.as_str() {
            Some("mention") => EdgeRole::Mention,
            Some("thread") => EdgeRole::Thread,
            Some("contradiction") => EdgeRole::Contradiction,
            Some("link") => EdgeRole::Link,
            Some("label") => EdgeRole::Label,
            _ => {
                return fail(
                    &format!("{path}.role"),
                    "must be mention, thread, contradiction, link or label",
                );
            }
        }),
    };
    let endpoints = get(ent, "from").is_some() || get(ent, "to").is_some();
    let (from, to, role) = if role == Some(EdgeRole::Label) || (role.is_none() && endpoints) {
        (
            prefixes(ent, "from", path)?,
            prefixes(ent, "to", path)?,
            Some(EdgeRole::Label),
        )
    } else if endpoints {
        return fail(path, "only a labelled edge takes entity endpoints");
    } else {
        (Vec::new(), Vec::new(), role)
    };

    let val = EdgeType {
        name: name.clone(),
        desc: req_text(ent, "desc", path, DESC_MAX)?,
        from,
        to,
        weight: unit(ent, "weight", path)?,
        timeless: boolean(ent, "timeless", path, false)?,
        role,
    };

    Ok((name, val))
}

fn prefixes(ent: &Entries, key: &str, path: &str) -> Result<Vec<String>, ProfileError> {
    let here = format!("{path}.{key}");

    let Some(items) = get(ent, key).and_then(Value::as_array) else {
        return fail(&here, "Required, as an array of entity prefixes");
    };

    if items.is_empty() {
        return fail(&here, "must name at least one entity prefix");
    }

    let mut out = Vec::with_capacity(items.len());

    for (i, it) in items.iter().enumerate() {
        match it.as_str() {
            Some(p) if valid_name(p, NAME_MAX) => out.push(p.to_owned()),
            _ => {
                return fail(
                    &format!("{here}.{i}"),
                    "must be an entity prefix such as module",
                );
            }
        }
    }

    Ok(out)
}

fn name_of(ent: &Entries, key: &str, path: &str) -> Result<String, ProfileError> {
    let val = req_text(ent, key, path, NAME_MAX)?;

    if valid_name(&val, NAME_MAX) {
        return Ok(val);
    }

    fail(
        &format!("{path}.{key}"),
        format!(
            "'{val}' must start with a lowercase letter and use lowercase letters, digits and '_'"
        ),
    )
}

fn unit(ent: &Entries, key: &str, path: &str) -> Result<f64, ProfileError> {
    let here = format!("{path}.{key}");

    match get(ent, key).and_then(Value::as_f64) {
        Some(n) if n.is_finite() && (0.0..=1.0).contains(&n) => Ok(n),
        Some(_) => fail(&here, "must be a number from 0 to 1"),
        None => fail(&here, "Required, as a number from 0 to 1"),
    }
}

fn boolean(ent: &Entries, key: &str, path: &str, default: bool) -> Result<bool, ProfileError> {
    match get(ent, key) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => fail(&format!("{path}.{key}"), "must be true or false"),
    }
}

fn req_text(ent: &Entries, key: &str, path: &str, max: usize) -> Result<String, ProfileError> {
    let here = if path == key {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    };

    match opt_text(ent, key, &here, max)? {
        Some(s) => Ok(s),
        None => fail(&here, "Required"),
    }
}

fn opt_text(
    ent: &Entries,
    key: &str,
    path: &str,
    max: usize,
) -> Result<Option<String>, ProfileError> {
    let Some(val) = get(ent, key) else {
        return Ok(None);
    };

    let Some(s) = val.as_str() else {
        return fail(path, "must be a string");
    };

    let s = s.trim();

    if s.is_empty() {
        return fail(path, "must not be empty");
    }

    let n = s.chars().count();

    if n > max {
        return fail(path, format!("is {n} characters, the limit is {max}"));
    }

    Ok(Some(s.to_owned()))
}

fn table<'a>(val: &'a Value, path: &str) -> Result<&'a Entries, ProfileError> {
    match val.as_object() {
        Some(ent) => Ok(ent),
        None => fail(path, "expected a table"),
    }
}

fn only_keys(ent: &Entries, allowed: &[&str], path: &str) -> Result<(), ProfileError> {
    for (k, _) in ent {
        if !allowed.contains(&k.as_str()) {
            return fail(path, format!("unknown key '{k}'"));
        }
    }

    Ok(())
}

fn get<'a>(ent: &'a Entries, key: &str) -> Option<&'a Value> {
    ent.get_key_value(key).map(|(_, v)| v)
}

fn fail<T>(path: &str, msg: impl AsRef<str>) -> Result<T, ProfileError> {
    Err(ProfileError::message(format!("{path}: {}", msg.as_ref())))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r##"
id = "coding"

[instructions]
extract = "Record the reason."
judge = "Keep decisions."

[[entity_types]]
prefix = "module"
desc = "A crate"
actor = false

[[categories]]
name = "fix_pattern"
desc = "A symptom, cause and fix"
base_importance = 0.7

[[edge_types]]
name = "depends_on"
desc = "Needs the target"
from = ["module"]
to = ["module", "library"]
weight = 0.6
timeless = true
"##;

    fn err_of(text: &str) -> String {
        match parse_profile(text, None) {
            Ok(_) => String::new(),
            Err(e) => e.text().to_owned(),
        }
    }

    #[test]
    fn a_full_profile_parses_into_every_field() {
        let p = parse_profile(FULL, Some("coding")).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(p.id, "coding");
        assert_eq!(
            p.instructions.extract.as_deref(),
            Some("Record the reason.")
        );
        assert_eq!(p.instructions.judge.as_deref(), Some("Keep decisions."));
        assert_eq!(p.entity_types.len(), 1);
        assert!(!p.entity_types[0].actor);
        assert_eq!(p.categories[0].base_importance, 0.7);
        assert_eq!(p.edge_types[0].from, ["module"]);
        assert_eq!(p.edge_types[0].to, ["module", "library"]);
        assert!(p.edge_types[0].timeless);
        assert_eq!(p.edge_types[0].role, Some(EdgeRole::Label));
    }

    #[test]
    fn a_profile_with_only_an_id_is_empty() {
        let p = parse_profile("id = \"bare\"", None).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(p.instructions, Instructions::default());
        assert!(p.entity_types.is_empty());
        assert!(p.categories.is_empty());
        assert!(p.edge_types.is_empty());
    }

    #[test]
    fn malformed_toml_is_refused() {
        assert!(err_of("id = ").starts_with("not valid TOML"));
    }

    #[test]
    fn the_id_is_required_valid_and_matches_the_file_name() {
        assert_eq!(err_of("x = 1"), "<root>: unknown key 'x'");
        assert_eq!(err_of("[instructions]"), "id: Required");
        assert!(err_of("id = \"Bad Id\"").contains("lowercase letters"));
        assert!(err_of("id = \"../x\"").contains("lowercase letters"));

        let e = parse_profile("id = \"a\"", Some("b"))
            .err()
            .map(|e| e.text().to_owned());

        assert_eq!(
            e.as_deref(),
            Some("id: 'a' does not match the profile name 'b'")
        );
    }

    #[test]
    fn unknown_keys_are_refused_at_every_level_with_the_path() {
        assert_eq!(
            err_of("id = \"a\"\n[instructions]\nnope = \"x\""),
            "instructions: unknown key 'nope'"
        );
        assert_eq!(
            err_of("id = \"a\"\n[[entity_types]]\nprefix = \"m\"\ndesc = \"d\"\nnope = 1"),
            "entity_types.0: unknown key 'nope'"
        );
        assert_eq!(
            err_of(
                "id = \"a\"\n[[categories]]\nname = \"m\"\ndesc = \"d\"\nbase_importance = 0.5\nnope = 1"
            ),
            "categories.0: unknown key 'nope'"
        );
        assert_eq!(
            err_of(
                "id = \"a\"\n[[edge_types]]\nname = \"m\"\ndesc = \"d\"\nfrom = [\"x\"]\nto = [\"y\"]\nweight = 0.5\nnope = 1"
            ),
            "edge_types.0: unknown key 'nope'"
        );
    }

    #[test]
    fn instruction_fragments_respect_their_length_caps() {
        let over = |key: &str, n: usize| {
            err_of(&format!(
                "id = \"a\"\n[instructions]\n{key} = \"{}\"",
                "x".repeat(n)
            ))
        };

        assert!(over("extract", EXTRACT_MAX).is_empty());
        assert_eq!(
            over("extract", EXTRACT_MAX + 1),
            format!(
                "instructions.extract: is {} characters, the limit is {EXTRACT_MAX}",
                EXTRACT_MAX + 1
            )
        );
        assert!(over("judge", JUDGE_MAX + 1).contains("the limit is 600"));
        assert_eq!(
            err_of("id = \"a\"\n[instructions]\nextract = \"  \""),
            "instructions.extract: must not be empty"
        );
        assert_eq!(
            err_of("id = \"a\"\n[instructions]\nextract = 3"),
            "instructions.extract: must be a string"
        );
    }

    #[test]
    fn entity_types_are_validated() {
        let one = |body: &str| err_of(&format!("id = \"a\"\n[[entity_types]]\n{body}"));

        assert_eq!(one("desc = \"d\""), "entity_types.0.prefix: Required");
        assert_eq!(one("prefix = \"m\""), "entity_types.0.desc: Required");
        assert!(
            one("prefix = \"Mod\"\ndesc = \"d\"").contains("must start with a lowercase letter")
        );
        assert_eq!(
            one("prefix = \"m\"\ndesc = \"d\"\ncolor = \"#aabbcc\""),
            "entity_types.0: unknown key 'color'"
        );
        assert_eq!(
            one("prefix = \"m\"\ndesc = \"d\"\nactor = \"yes\""),
            "entity_types.0.actor: must be true or false"
        );
        assert_eq!(
            err_of(
                "id = \"a\"\n[[entity_types]]\nprefix = \"m\"\ndesc = \"d\"\n[[entity_types]]\nprefix = \"m\"\ndesc = \"e\""
            ),
            "entity_types.1: 'm' is defined twice"
        );
    }

    #[test]
    fn categories_need_a_base_importance_from_zero_to_one() {
        let one = |body: &str| {
            err_of(&format!(
                "id = \"a\"\n[[categories]]\nname = \"c\"\ndesc = \"d\"\n{body}"
            ))
        };

        assert_eq!(
            one(""),
            "categories.0.base_importance: Required, as a number from 0 to 1"
        );
        assert_eq!(
            one("base_importance = 1.5"),
            "categories.0.base_importance: must be a number from 0 to 1"
        );
        assert_eq!(
            one("base_importance = -0.1"),
            "categories.0.base_importance: must be a number from 0 to 1"
        );
        assert!(one("base_importance = 0").is_empty());
        assert!(one("base_importance = 1").is_empty());
    }

    #[test]
    fn edge_types_need_endpoints_and_a_weight() {
        let one = |body: &str| {
            err_of(&format!(
                "id = \"a\"\n[[edge_types]]\nname = \"e\"\ndesc = \"d\"\n{body}"
            ))
        };
        let ok = "from = [\"a\"]\nto = [\"b\"]\nweight = 0.5";

        assert!(one(ok).is_empty());
        assert_eq!(
            one("to = [\"b\"]\nweight = 0.5"),
            "edge_types.0.from: Required, as an array of entity prefixes"
        );
        assert_eq!(
            one("from = []\nto = [\"b\"]\nweight = 0.5"),
            "edge_types.0.from: must name at least one entity prefix"
        );
        assert_eq!(
            one("from = [\"A\"]\nto = [\"b\"]\nweight = 0.5"),
            "edge_types.0.from.0: must be an entity prefix such as module"
        );
        assert_eq!(
            one("from = [\"a\"]\nto = [\"b\"]"),
            "edge_types.0.weight: Required, as a number from 0 to 1"
        );
        assert_eq!(
            one("from = [\"a\"]\nto = [\"b\"]\nweight = 2"),
            "edge_types.0.weight: must be a number from 0 to 1"
        );
    }

    #[test]
    fn a_list_that_is_not_an_array_of_tables_is_refused() {
        assert_eq!(
            err_of("id = \"a\"\nentity_types = 3"),
            "entity_types: expected an array of tables"
        );
        assert_eq!(
            err_of("id = \"a\"\nentity_types = [1]"),
            "entity_types.0: expected a table"
        );
    }
}
