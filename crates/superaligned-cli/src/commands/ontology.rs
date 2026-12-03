use std::io::Read as _;

use bfm_engine::core::access::GraphName;
use bfm_engine::core::ontology::{CreateGraphOntology, OntologyDocument};
use bfm_engine::service::ontology::{compile_document, parse_ontology_spec};
use serde_json::{Map, Value, json};

use crate::args::last_of;
use crate::graph_state::{active_graph, parse_graph_name, write_saved_graph};
use crate::harness::settings::read_settings;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::tool::{
    HELP, JSON_OUT, USE_FLAG, base_of, call_mcp_raw, graph_create_help, pretty_body, row, text_of,
};

pub(crate) const SCHEMA_FLAG: &str = "--schema";

pub(crate) fn parse_ontology_value(raw: &str, allow_metamodel: bool) -> Result<Value, String> {
    let text = text_of(raw)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("--ontology requires a value".to_owned());
    }
    if trimmed.starts_with('{') || trimmed.starts_with('"') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("--ontology takes JSON or a profile spec: {e}"))?;
        return match val {
            Value::String(s) => spec_to_value(&s, allow_metamodel),
            Value::Object(map) => {
                let graph = map
                    .get("graph")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "ontology.graph must be a non-empty string".to_owned())?;
                if GraphName::parse(graph).is_none() {
                    return Err(format!("invalid ontology graph name: {graph}"));
                }
                if let Some(rev_val) = map.get("revision").filter(|v| !v.is_null()) {
                    let rev = rev_val
                        .as_i64()
                        .ok_or_else(|| "ontology.revision must be an integer".to_owned())?;
                    if rev < 0 {
                        return Err("ontology.revision must be non-negative".to_owned());
                    }
                }
                Ok(Value::Object(map))
            }
            _ => Err(
                "--ontology expects default, none, <profile>, <profile>@<rev>, or a JSON object"
                    .to_owned(),
            ),
        };
    }
    spec_to_value(trimmed, allow_metamodel)
}

fn spec_to_value(raw: &str, allow_metamodel: bool) -> Result<Value, String> {
    match parse_ontology_spec(raw)? {
        CreateGraphOntology::Default => Ok(Value::String("default".to_owned())),
        CreateGraphOntology::None => Ok(Value::String("none".to_owned())),
        CreateGraphOntology::Metamodel => {
            if allow_metamodel {
                Ok(Value::String("metamodel".to_owned()))
            } else {
                Err("cannot bind an existing graph to metamodel".to_owned())
            }
        }
        CreateGraphOntology::Ref {
            graph,
            revision: None,
        } => Ok(json!({ "graph": graph })),
        CreateGraphOntology::Ref {
            graph,
            revision: Some(rev),
        } => Ok(json!({ "graph": graph, "revision": rev })),
    }
}

fn read_text_source(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("stdin: {e}"))?;
        return Ok(s);
    }
    std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
}

fn load_ontology_doc(path: &str) -> Result<OntologyDocument, String> {
    let raw = read_text_source(path)?;
    parse_and_validate_doc(&raw, path)
}

fn parse_and_validate_doc(raw: &str, label: &str) -> Result<OntologyDocument, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("{label}: invalid ontology JSON: {e}"))?;
    let Some(obj) = val.as_object() else {
        return Err(format!("{label}: ontology document must be a JSON object"));
    };
    if !obj.contains_key("node_types") && !obj.contains_key("edge_types") {
        return Err(format!(
            "{label}: ontology document must include node_types or edge_types"
        ));
    }
    let doc: OntologyDocument = serde_json::from_value(val)
        .map_err(|e| format!("{label}: invalid ontology document: {e}"))?;
    compile_document(&doc).map_err(|e| format!("{label}: invalid ontology: {e}"))?;
    Ok(doc)
}

type MixedArgs = (Vec<String>, Vec<(String, String)>);

fn parse_mixed(rest: &[String], valued: &[&str], bare: &[&str]) -> Result<MixedArgs, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut flags: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let tok = rest[i].as_str();
        i += 1;
        if tok == "-h" {
            flags.push((HELP.to_owned(), String::new()));
            continue;
        }
        if !tok.starts_with("--") {
            pos.push(tok.to_owned());
            continue;
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |e| &tok[..e]);
        let is_bare = bare.contains(&name);
        if !is_bare && !valued.contains(&name) {
            return Err(format!("unknown flag: {name}"));
        }
        if is_bare {
            if eq.is_some() {
                return Err(format!("{name} takes no value"));
            }
            flags.push((name.to_owned(), String::new()));
            continue;
        }
        let val = match eq {
            Some(e) => Some(tok[e + 1..].to_owned()),
            None => match rest.get(i) {
                Some(n) if !n.starts_with("--") => {
                    i += 1;
                    Some(n.clone())
                }
                _ => None,
            },
        };
        match val {
            Some(v) if !v.is_empty() => flags.push((name.to_owned(), v)),
            _ => return Err(format!("{name} requires a value")),
        }
    }
    Ok((pos, flags))
}

pub(crate) fn ontology_help() -> Vec<String> {
    vec![
        "usage: superaligned graph ontology <action> [arguments] [options]".to_owned(),
        String::new(),
        "Manage ontology profiles and graph bindings.".to_owned(),
        String::new(),
        row("list", "list ontology profiles and revisions"),
        row("create <profile>", "create an ontology profile"),
        row("bind [graph] <ontology>", "bind a graph to an ontology"),
        row("get", "inspect a graph's ontology"),
        row("import", "import an ontology document into a profile"),
    ]
}

fn list_help() -> Vec<String> {
    vec![
        "usage: superaligned graph ontology list [options]".to_owned(),
        String::new(),
        "List ontology profiles and their current revisions.".to_owned(),
        String::new(),
        row("--json", "print JSON output"),
        row("--url <base>", "server base URL"),
        row("--config <path>", "config file path"),
    ]
}

fn create_help() -> Vec<String> {
    vec![
        "usage: superaligned graph ontology create <profile> [options]".to_owned(),
        String::new(),
        "Create an ontology profile, optionally seeded from a file or graph.".to_owned(),
        String::new(),
        row("--file <path>", "import ontology JSON from a file or -"),
        row("--from <graph>", "clone the ontology of an existing graph"),
        row("--json", "print JSON output"),
        row("--url <base>", "server base URL"),
        row("--config <path>", "config file path"),
    ]
}

fn bind_help() -> Vec<String> {
    vec![
        "usage: superaligned graph ontology bind [graph] <ontology> [options]".to_owned(),
        String::new(),
        "Bind a graph to an ontology profile or schemaless mode.".to_owned(),
        String::new(),
        row(
            "--graph <name>",
            "target graph name (default: active graph)",
        ),
        row(
            "--ontology <spec>",
            "default, none, <profile>, <profile>@<rev>, or JSON",
        ),
        row("--json", "print JSON output"),
        row("--url <base>", "server base URL"),
        row("--config <path>", "config file path"),
    ]
}

async fn import_doc_to_profile(
    base: &str,
    token: Option<&str>,
    profile: &str,
    doc: &OntologyDocument,
) -> Result<String, String> {
    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(profile.to_owned()));
    args.insert(
        "name".to_owned(),
        Value::String(doc.name.clone().unwrap_or_else(|| profile.to_owned())),
    );
    let node_types = serde_json::to_value(&doc.node_types).map_err(|e| e.to_string())?;
    let edge_types = serde_json::to_value(&doc.edge_types).map_err(|e| e.to_string())?;
    args.insert("node_types".to_owned(), node_types);
    args.insert("edge_types".to_owned(), edge_types);
    call_mcp_raw(base, token, "graph_ontology_import", args)
        .await
        .map_err(|e| e.into_message())
}

async fn delete_graph_quietly(base: &str, token: Option<&str>, graph: &str) {
    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph.to_owned()));
    let _ = call_mcp_raw(base, token, "graph_delete", args).await;
}

async fn run_list(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) = match parse_mixed(rest, &["--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                "see superaligned graph ontology list --help".to_owned(),
            ]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(list_help());
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned graph ontology list takes no positional argument".to_owned(),
            "see superaligned graph ontology list --help".to_owned(),
        ]);
    }
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let body = match call_mcp_raw(&base, token.as_deref(), "graph_list", Map::new()).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    let parsed: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![format!("invalid graph_list response: {e}")]),
    };
    let graphs = parsed
        .get("graphs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut profiles: Vec<(String, i64)> = Vec::new();
    for g in graphs {
        if g.pointer("/ontology/mode").and_then(Value::as_str) != Some("metamodel") {
            continue;
        }
        let Some(name) = g.get("name").and_then(Value::as_str) else {
            continue;
        };
        let rev = match g.get("revision").and_then(Value::as_i64) {
            Some(r) => r,
            None => {
                let mut get_args = Map::new();
                get_args.insert("graph".to_owned(), Value::String(name.to_owned()));
                let detail =
                    match call_mcp_raw(&base, token.as_deref(), "graph_get", get_args).await {
                        Ok(b) => b,
                        Err(e) => return CommandResult::fail(vec![e.into_message()]),
                    };
                serde_json::from_str::<Value>(&detail)
                    .ok()
                    .and_then(|v| v.get("revision").and_then(Value::as_i64))
                    .unwrap_or(0)
            }
        };
        profiles.push((name.to_owned(), rev));
    }

    if want_json {
        let items: Vec<Value> = profiles
            .iter()
            .map(|(name, rev)| json!({ "name": name, "revision": rev }))
            .collect();
        let rendered = serde_json::to_string_pretty(&json!({ "ontologies": items }))
            .unwrap_or_else(|_| "{}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }
    if profiles.is_empty() {
        return CommandResult::ok(vec!["No ontology profiles found.".to_owned()]);
    }
    let width = profiles
        .iter()
        .map(|(n, _)| n.len())
        .max()
        .unwrap_or(0)
        .max(16);
    let lines: Vec<String> = profiles
        .into_iter()
        .map(|(name, rev)| format!("{name:<width$}  rev {rev}"))
        .collect();
    CommandResult::ok(lines)
}

async fn run_create(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) = match parse_mixed(rest, &["--file", "--from", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                "see superaligned graph ontology create --help".to_owned(),
            ]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(create_help());
    }
    if pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned graph ontology create requires <profile>".to_owned(),
            "see superaligned graph ontology create --help".to_owned(),
        ]);
    }
    if pos.len() > 1 {
        return CommandResult::fail(vec![
            "superaligned graph ontology create takes at most <profile>".to_owned(),
            "see superaligned graph ontology create --help".to_owned(),
        ]);
    }
    let profile = match parse_graph_name(&pos[0]) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let file_path = last_of(&flags, "--file");
    let from_graph = last_of(&flags, "--from");
    if file_path.is_some() && from_graph.is_some() {
        return CommandResult::fail(vec!["cannot use both --file and --from".to_owned()]);
    }
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut seed_doc: Option<OntologyDocument> = match file_path {
        Some(path) => match load_ontology_doc(path) {
            Ok(doc) => Some(doc),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => None,
    };
    let validated_from = match from_graph {
        Some(g) => match parse_graph_name(g) {
            Ok(gn) => Some(gn.as_str().to_owned()),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => None,
    };

    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;

    if let Some(src) = validated_from {
        let mut get_args = Map::new();
        get_args.insert("graph".to_owned(), Value::String(src.clone()));
        let raw = match call_mcp_raw(&base, token.as_deref(), "graph_ontology_get", get_args).await
        {
            Ok(b) => b,
            Err(e) => return CommandResult::fail(vec![e.into_message()]),
        };
        let mut doc = match parse_and_validate_doc(&raw, &src) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        doc.name = Some(profile.clone());
        seed_doc = Some(doc);
    }

    let mut create_args = Map::new();
    create_args.insert("name".to_owned(), Value::String(profile.clone()));
    create_args.insert("ontology".to_owned(), Value::String("metamodel".to_owned()));
    let created_body =
        match call_mcp_raw(&base, token.as_deref(), "graph_create", create_args).await {
            Ok(b) => b,
            Err(e) => return CommandResult::fail(vec![e.into_message()]),
        };

    if let Some(doc) = seed_doc {
        let import_body = match import_doc_to_profile(&base, token.as_deref(), &profile, &doc).await
        {
            Ok(b) => b,
            Err(e) => {
                delete_graph_quietly(&base, token.as_deref(), &profile).await;
                return CommandResult::fail(vec![e]);
            }
        };
        if want_json {
            return CommandResult::ok(vec![pretty_body(&import_body)]);
        }
        let parsed: Value = serde_json::from_str(&import_body).unwrap_or(Value::Null);
        let rev = parsed.get("revision").and_then(Value::as_i64).unwrap_or(0);
        let nt = parsed
            .get("node_types")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let et = parsed
            .get("edge_types")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        return CommandResult::ok(vec![format!(
            "created ontology profile {profile} at rev {rev} ({nt} node types, {et} edge types)"
        )]);
    }

    if want_json {
        return CommandResult::ok(vec![pretty_body(&created_body)]);
    }
    CommandResult::ok(vec![format!("created ontology profile {profile} at rev 0")])
}

async fn run_bind(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) =
        match parse_mixed(rest, &["--graph", "--ontology", "--url"], &[JSON_OUT, HELP]) {
            Ok(v) => v,
            Err(e) => {
                return CommandResult::fail(vec![
                    e,
                    "see superaligned graph ontology bind --help".to_owned(),
                ]);
            }
        };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(bind_help());
    }

    let flag_graph = last_of(&flags, "--graph");
    let flag_onto = last_of(&flags, "--ontology");
    let (graph_raw, onto_raw) = match (pos.as_slice(), flag_graph, flag_onto) {
        ([], _, None) => {
            return CommandResult::fail(vec![
                "superaligned graph ontology bind requires an ontology".to_owned(),
                "see superaligned graph ontology bind --help".to_owned(),
            ]);
        }
        ([], Some(g), Some(o)) => (g.to_owned(), o.to_owned()),
        ([], None, Some(o)) => match active_graph(sys) {
            Ok(g) => (g, o.to_owned()),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        ([p], None, Some(o)) => (p.clone(), o.to_owned()),
        ([_], Some(_), Some(_)) | ([_, _], Some(_), None) => {
            return CommandResult::fail(vec![
                "graph specified both positionally and with --graph".to_owned(),
            ]);
        }
        ([p], Some(g), None) => (g.to_owned(), p.clone()),
        ([p], None, None) => match active_graph(sys) {
            Ok(g) => (g, p.clone()),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        ([g, o], None, None) => (g.clone(), o.clone()),
        ([_, _], _, Some(_)) => {
            return CommandResult::fail(vec![
                "ontology specified both positionally and with --ontology".to_owned(),
            ]);
        }
        _ => {
            return CommandResult::fail(vec![
                "superaligned graph ontology bind takes at most [graph] <ontology>".to_owned(),
                "see superaligned graph ontology bind --help".to_owned(),
            ]);
        }
    };

    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let ontology_val = match parse_ontology_value(&onto_raw, false) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;

    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph.clone()));
    args.insert("ontology".to_owned(), ontology_val);
    let body = match call_mcp_raw(&base, token.as_deref(), "graph_ontology_bind", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let line = match parsed.pointer("/ontology/mode").and_then(Value::as_str) {
        Some("pinned") => {
            let og = parsed
                .pointer("/ontology/graph")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let rev = parsed
                .pointer("/ontology/revision")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            format!("bound graph {graph} to {og}@{rev}")
        }
        Some("none") => format!("bound graph {graph} to none"),
        _ => pretty_body(&body),
    };
    CommandResult::ok(vec![line])
}

pub async fn run(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Option<CommandResult> {
    match rest.first().map(String::as_str) {
        None => Some(CommandResult {
            exit_code: 1,
            out: ontology_help(),
            err: Vec::new(),
        }),
        Some("--help" | "-h") => Some(CommandResult::ok(ontology_help())),
        Some("list") => Some(run_list(&rest[1..], explicit_config, sys).await),
        Some("create") => Some(run_create(&rest[1..], explicit_config, sys).await),
        Some("bind") => Some(run_bind(&rest[1..], explicit_config, sys).await),
        Some("get" | "import") => None,
        Some(other) => {
            let mut err = vec![format!("unknown graph ontology command: {other}")];
            err.extend(ontology_help());
            Some(CommandResult::fail(err))
        }
    }
}

pub async fn run_graph_create(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let (pos, flags) = match parse_mixed(
        rest,
        &["--name", "--ontology", SCHEMA_FLAG, "--input", "--url"],
        &[USE_FLAG, HELP],
    ) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![e, "see superaligned graph create --help".to_owned()]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(graph_create_help());
    }
    if pos.len() > 1 {
        return CommandResult::fail(vec![
            "superaligned graph create takes at most <name> as positional arguments".to_owned(),
            "see superaligned graph create --help".to_owned(),
        ]);
    }

    let mut args = match last_of(&flags, "--input") {
        None => Map::new(),
        Some(raw) => match text_of(raw).and_then(|t| {
            serde_json::from_str::<Value>(&t).map_err(|_| "--input takes a JSON object".to_owned())
        }) {
            Ok(Value::Object(m)) => m,
            Ok(_) => return CommandResult::fail(vec!["--input takes a JSON object".to_owned()]),
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    if let Some(name) = pos.first() {
        args.insert("name".to_owned(), Value::String(name.clone()));
    }
    if let Some(name) = last_of(&flags, "--name") {
        args.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    let schema_path = last_of(&flags, SCHEMA_FLAG);
    let onto_flag = last_of(&flags, "--ontology");
    if schema_path.is_some() && (onto_flag.is_some() || args.contains_key("ontology")) {
        return CommandResult::fail(vec!["cannot use both --schema and --ontology".to_owned()]);
    }
    if let Some(onto_raw) = onto_flag {
        match parse_ontology_value(onto_raw, true) {
            Ok(v) => {
                args.insert("ontology".to_owned(), v);
            }
            Err(e) => return CommandResult::fail(vec![e]),
        }
    }
    let Some(name) = args
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return CommandResult::fail(vec![
            "superaligned graph create needs --name; see superaligned graph create --help"
                .to_owned(),
        ]);
    };

    let use_after = flags.iter().any(|(k, _)| k == USE_FLAG);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;

    if let Some(path) = schema_path {
        let valid_name = match parse_graph_name(&name) {
            Ok(g) => g.as_str().to_owned(),
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let profile = format!("{valid_name}_ontology");
        if let Err(e) = parse_graph_name(&profile) {
            return CommandResult::fail(vec![format!(
                "cannot derive paired ontology profile name '{profile}': {e}"
            )]);
        }
        let doc = match load_ontology_doc(path) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        };

        let mut profile_args = Map::new();
        profile_args.insert("name".to_owned(), Value::String(profile.clone()));
        profile_args.insert("ontology".to_owned(), Value::String("metamodel".to_owned()));
        if let Err(e) = call_mcp_raw(&base, token.as_deref(), "graph_create", profile_args).await {
            return CommandResult::fail(vec![e.into_message()]);
        }

        let import_body = match import_doc_to_profile(&base, token.as_deref(), &profile, &doc).await
        {
            Ok(b) => b,
            Err(e) => {
                delete_graph_quietly(&base, token.as_deref(), &profile).await;
                return CommandResult::fail(vec![e]);
            }
        };
        let rev = serde_json::from_str::<Value>(&import_body)
            .ok()
            .and_then(|v| v.get("revision").and_then(Value::as_i64));
        let binding = match rev {
            Some(r) => json!({ "graph": profile, "revision": r }),
            None => json!({ "graph": profile }),
        };
        args.insert("ontology".to_owned(), binding);

        let body = match call_mcp_raw(&base, token.as_deref(), "graph_create", args).await {
            Ok(b) => b,
            Err(e) => {
                delete_graph_quietly(&base, token.as_deref(), &profile).await;
                return CommandResult::fail(vec![e.into_message()]);
            }
        };
        if use_after && let Err(e) = write_saved_graph(&sys.home, &valid_name) {
            return CommandResult::fail(vec![e]);
        }
        return CommandResult::ok(vec![pretty_body(&body)]);
    }

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_create", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if use_after && let Err(e) = write_saved_graph(&sys.home, &name) {
        return CommandResult::fail(vec![e]);
    }
    CommandResult::ok(vec![pretty_body(&body)])
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bfm_engine::core::compat::Env;
    use serde_json::Value;

    use super::*;
    use crate::args::strs;
    use crate::commands::test_http::serve;
    use crate::commands::tool::run as run_tool_cli;
    use crate::graph_state::{read_saved_graph, write_saved_graph};

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-onto-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: Env::new(),
        }
    }

    fn ok_rpc(payload: Value) -> (u16, String) {
        (
            200,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "content": [{"type": "text", "text": payload.to_string()}],
                    "isError": false
                }
            })
            .to_string(),
        )
    }

    #[test]
    fn parse_ontology_value_accepts_shorthand_and_json_and_guards_metamodel() {
        assert_eq!(parse_ontology_value("default", true), Ok(json!("default")));
        assert_eq!(parse_ontology_value("none", false), Ok(json!("none")));
        assert_eq!(
            parse_ontology_value("metamodel", true),
            Ok(json!("metamodel"))
        );
        assert!(parse_ontology_value("metamodel", false).is_err());
        assert_eq!(
            parse_ontology_value("coding", false),
            Ok(json!({"graph": "coding"}))
        );
        assert_eq!(
            parse_ontology_value("coding@3", false),
            Ok(json!({"graph": "coding", "revision": 3}))
        );
        assert_eq!(
            parse_ontology_value(r#"{"graph":"team","revision":2}"#, false),
            Ok(json!({"graph": "team", "revision": 2}))
        );
        assert!(parse_ontology_value("Bad-Name", true).is_err());
        assert!(parse_ontology_value("coding@abc", true).is_err());
    }

    #[tokio::test]
    async fn help_commands_succeed_without_network() {
        let s = temp_sys("help");
        for argv in [
            &["graph", "ontology", "--help"][..],
            &["graph", "ontology", "list", "--help"],
            &["graph", "ontology", "create", "--help"],
            &["graph", "ontology", "bind", "--help"],
            &["graph", "create", "--help"],
        ] {
            let res = run_tool_cli(&strs(argv), None, &s)
                .await
                .unwrap_or_else(|| panic!("{argv:?} should resolve"));
            assert_eq!(res.exit_code, 0, "{argv:?}: {:?}", res.err);
            assert!(!res.out.is_empty(), "{argv:?}");
        }
        let bare = run_tool_cli(&strs(&["graph", "ontology"]), None, &s)
            .await
            .unwrap_or_else(|| panic!("bare"));
        assert_eq!(bare.exit_code, 1);
        assert!(bare.out[0].contains("superaligned graph ontology"));

        let create_help = run_tool_cli(&strs(&["graph", "create", "--help"]), None, &s)
            .await
            .unwrap_or_else(|| panic!("create help"))
            .out
            .join("\n");
        assert!(create_help.contains("--schema <file>"), "{create_help}");
        assert!(create_help.contains("--ontology <spec>"), "{create_help}");
        assert!(create_help.contains("--use"), "{create_help}");

        let _ = std::fs::remove_dir_all(&s.home);
    }

    #[tokio::test]
    async fn ontology_list_create_bind_and_graph_create_workflows_call_expected_tools() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_srv = Arc::clone(&calls);
        let stub = serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let tool = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let args = rpc
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            if let Ok(mut guard) = calls_srv.lock() {
                guard.push((tool.clone(), args.clone()));
            }
            match tool.as_str() {
                "graph_list" => ok_rpc(json!({
                    "graphs": [
                        {"name": "default", "ontology": {"mode": "pinned", "graph": "ontology_default", "revision": 1}},
                        {"name": "coding", "ontology": {"mode": "metamodel"}},
                        {"name": "ontology_default", "ontology": {"mode": "metamodel"}}
                    ]
                })),
                "graph_get" => {
                    let g = args["graph"].as_str().unwrap_or_default();
                    let rev = if g == "coding" { 2 } else { 1 };
                    ok_rpc(json!({"name": g, "ontology": {"mode": "metamodel"}, "revision": rev}))
                }
                "graph_ontology_get" => ok_rpc(json!({
                    "name": "default",
                    "node_types": [{"name": "fact", "kind": "category", "fallback": true}],
                    "edge_types": []
                })),
                "graph_create" => {
                    let name = args["name"].as_str().unwrap_or_default();
                    let onto = match args.get("ontology") {
                        Some(Value::String(s)) if s == "metamodel" => json!({"mode": "metamodel"}),
                        Some(Value::String(s)) if s == "none" => json!({"mode": "none"}),
                        Some(Value::Object(m)) => json!({
                            "mode": "pinned",
                            "graph": m.get("graph").cloned().unwrap_or(Value::Null),
                            "revision": m.get("revision").cloned().unwrap_or(json!(1))
                        }),
                        _ => json!({"mode": "pinned", "graph": "ontology_default", "revision": 1}),
                    };
                    ok_rpc(json!({"name": name, "ontology": onto, "revision": 0}))
                }
                "graph_ontology_import" => {
                    let g = args["graph"].as_str().unwrap_or_default();
                    let nt = args["node_types"].as_array().map_or(0, Vec::len);
                    let et = args["edge_types"].as_array().map_or(0, Vec::len);
                    ok_rpc(json!({"graph": g, "revision": 1, "node_types": nt, "edge_types": et}))
                }
                "graph_ontology_bind" => {
                    let g = args["graph"].as_str().unwrap_or_default();
                    let onto = match args.get("ontology") {
                        Some(Value::String(s)) if s == "none" => json!({"mode": "none"}),
                        Some(Value::Object(m)) => json!({
                            "mode": "pinned",
                            "graph": m.get("graph").cloned().unwrap_or(Value::Null),
                            "revision": m.get("revision").cloned().unwrap_or(json!(2))
                        }),
                        _ => json!({"mode": "pinned", "graph": "ontology_default", "revision": 1}),
                    };
                    ok_rpc(json!({"name": g, "ontology": onto, "revision": 0}))
                }
                _ => ok_rpc(json!({"ok": true})),
            }
        })
        .await;

        let s = temp_sys("workflow");
        write_saved_graph(&s.home, "eng").unwrap_or_else(|e| panic!("{e}"));

        let listed = run_tool_cli(
            &strs(&["graph", "ontology", "list", "--url", &stub.url]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("list"));
        assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
        let text = listed.out.join("\n");
        assert!(text.contains("coding") && text.contains("rev 2"), "{text}");
        assert!(
            text.contains("ontology_default") && text.contains("rev 1"),
            "{text}"
        );
        assert!(
            !listed.out.iter().any(|line| line.starts_with("default ")),
            "{text}"
        );

        let listed_json = run_tool_cli(
            &strs(&["graph", "ontology", "list", "--json", "--url", &stub.url]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("list json"));
        assert_eq!(listed_json.exit_code, 0, "{:?}", listed_json.err);
        let parsed: Value = serde_json::from_str(&listed_json.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["ontologies"].as_array().map(Vec::len), Some(2));

        let schema_path = format!("{}/schema.json", s.home);
        std::fs::write(
            &schema_path,
            json!({
                "name": "custom",
                "node_types": [
                    {"name": "fact", "kind": "category", "fallback": true},
                    {"name": "service", "properties": [{"name": "name", "value_type": "string", "required": true}]}
                ],
                "edge_types": [
                    {"name": "depends_on", "domain": ["service"], "range": ["service"]}
                ]
            })
            .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let both_err = run_tool_cli(
            &strs(&[
                "graph",
                "ontology",
                "create",
                "bad_both",
                "--file",
                &schema_path,
                "--from",
                "default",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("both"));
        assert_eq!(both_err.exit_code, 1);
        assert!(both_err.err[0].contains("cannot use both --file and --from"));

        let created_file = run_tool_cli(
            &strs(&[
                "graph",
                "ontology",
                "create",
                "my_onto",
                "--file",
                &schema_path,
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("create file"));
        assert_eq!(created_file.exit_code, 0, "{:?}", created_file.err);
        assert!(
            created_file.out[0].contains("created ontology profile my_onto at rev 1"),
            "{:?}",
            created_file.out
        );

        let created_from = run_tool_cli(
            &strs(&[
                "graph",
                "ontology",
                "create",
                "cloned_onto",
                "--from",
                "default",
                "--json",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("create from"));
        assert_eq!(created_from.exit_code, 0, "{:?}", created_from.err);
        let parsed: Value = serde_json::from_str(&created_from.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["graph"], "cloned_onto");

        let bound_active = run_tool_cli(
            &strs(&[
                "graph",
                "ontology",
                "bind",
                "--ontology",
                "coding@2",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("bind active"));
        assert_eq!(bound_active.exit_code, 0, "{:?}", bound_active.err);
        assert_eq!(bound_active.out, ["bound graph eng to coding@2"]);

        let bound_pos = run_tool_cli(
            &strs(&[
                "graph", "ontology", "bind", "ops", "none", "--url", &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("bind pos"));
        assert_eq!(bound_pos.exit_code, 0, "{:?}", bound_pos.err);
        assert_eq!(bound_pos.out, ["bound graph ops to none"]);

        let created_shorthand = run_tool_cli(
            &strs(&[
                "graph",
                "create",
                "svc_graph",
                "--ontology",
                "coding@2",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("create shorthand"));
        assert_eq!(
            created_shorthand.exit_code, 0,
            "{:?}",
            created_shorthand.err
        );

        let conflict_err = run_tool_cli(
            &strs(&[
                "graph",
                "create",
                "bad_combo",
                "--schema",
                &schema_path,
                "--ontology",
                "default",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("combo"));
        assert_eq!(conflict_err.exit_code, 1);
        assert!(conflict_err.err[0].contains("cannot use both --schema and --ontology"));

        let created_schema = run_tool_cli(
            &strs(&[
                "graph",
                "create",
                "crm",
                "--schema",
                &schema_path,
                "--use",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await
        .unwrap_or_else(|| panic!("create schema"));
        assert_eq!(created_schema.exit_code, 0, "{:?}", created_schema.err);
        assert_eq!(read_saved_graph(&s.home).as_deref(), Some("crm"));

        let recorded = calls.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(recorded.iter().any(|(name, args)| {
            name == "graph_create"
                && args["name"] == "svc_graph"
                && args["ontology"] == json!({"graph": "coding", "revision": 2})
        }));
        assert!(recorded.iter().any(|(name, args)| {
            name == "graph_create"
                && args["name"] == "crm_ontology"
                && args["ontology"] == "metamodel"
        }));
        assert!(recorded.iter().any(|(name, args)| {
            name == "graph_ontology_import" && args["graph"] == "crm_ontology"
        }));
        assert!(recorded.iter().any(|(name, args)| {
            name == "graph_create"
                && args["name"] == "crm"
                && args["ontology"] == json!({"graph": "crm_ontology", "revision": 1})
        }));
        assert!(recorded.iter().any(|(name, args)| {
            name == "graph_ontology_bind"
                && args["graph"] == "eng"
                && args["ontology"] == json!({"graph": "coding", "revision": 2})
        }));

        let _ = std::fs::remove_dir_all(&s.home);
    }
}
