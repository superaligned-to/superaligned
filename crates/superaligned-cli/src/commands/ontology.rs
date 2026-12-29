use std::io::Read as _;
use std::path::Path;

use serde_json::{Map, Value, json};
use superaligned_engine::core::access::GraphName;
use superaligned_engine::core::ontology::{CreateGraphOntology, OntologyDocument};
use superaligned_engine::service::ontology::{
    DEFAULT_ONTOLOGY_GRAPH, compile_document, parse_ontology_spec,
};

use crate::args::{last_of, parse_mixed};
use crate::cloud::Bearer;
use crate::graph_state::{active_graph, parse_graph_name, write_saved_graph};
use crate::result::CommandResult;
use crate::sys::Sys;

use super::tool::{
    ALL_FLAG, DEFAULT_PAGE_LIMIT, HELP, JSON_OUT, McpCallError, USE_FLAG, base_of, call_mcp_raw,
    graph_create_help, pagination_hint, parse_limit_flag, parse_offset_flag, pretty_body, text_of,
    token_of,
};

pub(crate) const SCHEMA_FLAG: &str = "--schema";
const OLD_SCHEMA_FLAG: &str = "--ontology";
const BOTH_FLAGS: &str = "cannot use both --schema and --ontology";

#[derive(Debug)]
enum SchemaArg {
    Spec(Value),
    Doc(OntologyDocument),
}

pub(crate) fn schema_label(graph: &str) -> &str {
    if graph == DEFAULT_ONTOLOGY_GRAPH {
        "default"
    } else {
        graph
    }
}

fn parse_schema_arg(raw: &str, allow_metamodel: bool) -> Result<SchemaArg, String> {
    let path = raw.strip_prefix('@').unwrap_or(raw);
    let is_file = path != raw || raw == "-" || Path::new(raw).metadata().is_ok_and(|m| !m.is_dir());
    if is_file {
        let text = read_text_source(path)?;
        return match parse_and_validate_doc(&text, path) {
            Ok(doc) => Ok(SchemaArg::Doc(doc)),
            Err(e) => parse_spec(&text, allow_metamodel)
                .map(SchemaArg::Spec)
                .map_err(|_| e),
        };
    }
    if !raw.trim_start().starts_with(['{', '"']) && raw.contains(['/', '\\', '.']) {
        return Err(format!(
            "{raw}: no such file; pass a schema YAML file, default, none, <profile>, <profile>@<rev>, or a JSON object"
        ));
    }
    parse_spec(raw, allow_metamodel).map(SchemaArg::Spec)
}

pub(crate) fn parse_ontology_value(raw: &str, allow_metamodel: bool) -> Result<Value, String> {
    parse_spec(&text_of(raw)?, allow_metamodel)
}

fn parse_spec(text: &str, allow_metamodel: bool) -> Result<Value, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("--schema requires a value".to_owned());
    }
    if trimmed.starts_with('{') || trimmed.starts_with('"') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("--schema takes JSON or a profile spec: {e}"))?;
        return match val {
            Value::String(s) => spec_to_value(&s, allow_metamodel),
            Value::Object(map) => {
                let graph = map
                    .get("graph")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "schema.graph must be a non-empty string".to_owned())?;
                if GraphName::parse(graph).is_none() {
                    return Err(format!("invalid schema graph name: {graph}"));
                }
                if let Some(rev_val) = map.get("revision").filter(|v| !v.is_null()) {
                    let rev = rev_val
                        .as_i64()
                        .ok_or_else(|| "schema.revision must be an integer".to_owned())?;
                    if rev < 0 {
                        return Err("schema.revision must be non-negative".to_owned());
                    }
                }
                Ok(Value::Object(map))
            }
            _ => Err(
                "--schema expects default, none, <profile>, <profile>@<rev>, or a JSON object"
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
        serde_yaml_ng::from_str(raw).map_err(|e| format!("{label}: invalid schema YAML: {e}"))?;
    let Some(obj) = val.as_object() else {
        return Err(format!("{label}: schema document must be a YAML mapping"));
    };
    if !obj.contains_key("node_types") && !obj.contains_key("edge_types") {
        return Err(format!(
            "{label}: schema document must include node_types or edge_types"
        ));
    }
    let doc: OntologyDocument = serde_json::from_value(val)
        .map_err(|e| format!("{label}: invalid schema document: {e}"))?;
    compile_document(&doc).map_err(|e| format!("{label}: invalid schema: {e}"))?;
    Ok(doc)
}

pub(crate) fn ontology_help() -> Vec<String> {
    crate::help::for_topic("graph schema")
}

fn list_help() -> Vec<String> {
    crate::help::for_topic("graph schema list")
}

fn create_help() -> Vec<String> {
    crate::help::for_topic("graph schema create")
}

fn get_help() -> Vec<String> {
    crate::help::for_topic("graph schema get")
}

fn import_help() -> Vec<String> {
    crate::help::for_topic("graph schema import")
}

fn bind_help() -> Vec<String> {
    crate::help::for_topic("graph schema bind")
}

async fn import_doc_to_profile(
    base: &str,
    token: &Bearer,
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
    call_mcp_raw(base, token, "ontology_import", args)
        .await
        .map_err(|e| e.into_message())
}

fn format_import_result(
    prefix: &str,
    graph: &str,
    import_body: &str,
    want_json: bool,
) -> CommandResult {
    if want_json {
        return CommandResult::ok(vec![pretty_body(import_body)]);
    }
    let parsed: Value = serde_json::from_str(import_body).unwrap_or(Value::Null);
    let rev = parsed.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let nt = parsed
        .get("node_types")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let et = parsed
        .get("edge_types")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    CommandResult::ok(vec![format!(
        "{prefix} {} at rev {rev} ({nt} node types, {et} edge types)",
        schema_label(graph)
    )])
}

struct PairedProfile {
    name: String,
    created: bool,
    binding: Value,
}

async fn import_paired_profile(
    base: &str,
    token: &Bearer,
    graph: &str,
    doc: &OntologyDocument,
    reuse: bool,
) -> Result<PairedProfile, String> {
    let name = format!("{graph}_schema");
    parse_graph_name(&name)
        .map_err(|e| format!("cannot derive paired schema profile name '{name}': {e}"))?;
    let exists = reuse && {
        let mut args = Map::new();
        args.insert("graph".to_owned(), Value::String(name.clone()));
        match call_mcp_raw(base, token, "graph_get", args).await {
            Ok(_) => true,
            Err(McpCallError::NotFound(_)) => false,
            Err(e) => return Err(e.into_message()),
        }
    };
    if !exists {
        let mut args = Map::new();
        args.insert("name".to_owned(), Value::String(name.clone()));
        args.insert("ontology".to_owned(), Value::String("metamodel".to_owned()));
        call_mcp_raw(base, token, "graph_create", args)
            .await
            .map_err(McpCallError::into_message)?;
    }
    let body = match import_doc_to_profile(base, token, &name, doc).await {
        Ok(b) => b,
        Err(e) => {
            if !exists {
                delete_graph_quietly(base, token, &name).await;
            }
            return Err(e);
        }
    };
    let rev = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("revision").and_then(Value::as_i64));
    let binding = match rev {
        Some(r) => json!({ "graph": name, "revision": r }),
        None => json!({ "graph": name }),
    };
    Ok(PairedProfile {
        name,
        created: !exists,
        binding,
    })
}

async fn delete_graph_quietly(base: &str, token: &Bearer, graph: &str) {
    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph.to_owned()));
    let _ = call_mcp_raw(base, token, "graph_delete", args).await;
}

async fn run_list(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) = match parse_mixed(
        rest,
        &["--limit", "--offset", "--url"],
        &[ALL_FLAG, JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                "see superaligned graph schema list --help".to_owned(),
            ]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(list_help());
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned graph schema list takes no positional argument".to_owned(),
            "see superaligned graph schema list --help".to_owned(),
        ]);
    }
    let show_all = flags.iter().any(|(k, _)| k == ALL_FLAG);
    let limit_raw = last_of(&flags, "--limit");
    if show_all && limit_raw.is_some() {
        return CommandResult::fail(vec!["--all cannot be combined with --limit".to_owned()]);
    }
    let limit = match limit_raw {
        Some(raw) => match parse_limit_flag(raw) {
            Ok(n) => n,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => DEFAULT_PAGE_LIMIT,
    };
    let offset = match last_of(&flags, "--offset") {
        Some(raw) => match parse_offset_flag(raw) {
            Ok(n) => n,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => 0,
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let body = match call_mcp_raw(&base, &token, "graph_list", Map::new()).await {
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
    let metamodels: Vec<&Value> = graphs
        .iter()
        .filter(|g| {
            g.pointer("/ontology/mode").and_then(Value::as_str) == Some("metamodel")
                && g.get("name").and_then(Value::as_str).is_some()
        })
        .collect();
    let total = metamodels.len();
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
    let selected: Vec<&Value> = if show_all {
        metamodels.into_iter().skip(start).collect()
    } else {
        let cap = usize::try_from(limit).unwrap_or(usize::MAX);
        metamodels.into_iter().skip(start).take(cap).collect()
    };
    let has_more = !show_all && start.saturating_add(selected.len()) < total;
    let next_offset = has_more.then(|| offset.saturating_add(selected.len() as u64));

    let mut profiles: Vec<(String, i64)> = Vec::with_capacity(selected.len());
    for g in selected {
        let Some(name) = g.get("name").and_then(Value::as_str) else {
            continue;
        };
        let rev = match g.get("revision").and_then(Value::as_i64) {
            Some(r) => r,
            None => {
                let mut get_args = Map::new();
                get_args.insert("graph".to_owned(), Value::String(name.to_owned()));
                let detail = match call_mcp_raw(&base, &token, "graph_get", get_args).await {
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

    let mut err = Vec::new();
    if let Some(next) = next_offset {
        err.push(pagination_hint(
            profiles.len(),
            "schema profiles",
            offset,
            next,
        ));
    }
    if want_json {
        let items: Vec<Value> = profiles
            .iter()
            .map(|(name, rev)| json!({ "name": name, "revision": rev }))
            .collect();
        let mut doc = Map::new();
        doc.insert("schemas".to_owned(), Value::Array(items.clone()));
        doc.insert("ontologies".to_owned(), Value::Array(items));
        doc.insert("has_more".to_owned(), Value::Bool(has_more));
        if let Some(next) = next_offset {
            doc.insert("next_offset".to_owned(), Value::from(next));
        }
        let rendered =
            serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_else(|_| "{}".to_owned());
        return CommandResult {
            exit_code: 0,
            out: vec![rendered],
            err,
        };
    }
    if profiles.is_empty() {
        return CommandResult::ok(vec!["No schema profiles found.".to_owned()]);
    }
    let width = profiles
        .iter()
        .map(|(n, _)| schema_label(n).len())
        .max()
        .unwrap_or(0)
        .max(16);
    let lines: Vec<String> = profiles
        .into_iter()
        .map(|(name, rev)| format!("{:<width$}  rev {rev}", schema_label(&name)))
        .collect();
    CommandResult {
        exit_code: 0,
        out: lines,
        err,
    }
}

async fn run_create(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) = match parse_mixed(rest, &["--file", "--from", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                "see superaligned graph schema create --help".to_owned(),
            ]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(create_help());
    }
    if pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned graph schema create requires <profile>".to_owned(),
            "see superaligned graph schema create --help".to_owned(),
        ]);
    }
    if pos.len() > 1 {
        return CommandResult::fail(vec![
            "superaligned graph schema create takes at most <profile>".to_owned(),
            "see superaligned graph schema create --help".to_owned(),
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
    let token = token_of(&base, sys);

    if let Some(src) = validated_from {
        let mut get_args = Map::new();
        get_args.insert("graph".to_owned(), Value::String(src.clone()));
        let raw = match call_mcp_raw(&base, &token, "ontology_get", get_args).await {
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
    let created_body = match call_mcp_raw(&base, &token, "graph_create", create_args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };

    if let Some(doc) = seed_doc {
        let import_body = match import_doc_to_profile(&base, &token, &profile, &doc).await {
            Ok(b) => b,
            Err(e) => {
                delete_graph_quietly(&base, &token, &profile).await;
                return CommandResult::fail(vec![e]);
            }
        };
        return format_import_result("created schema profile", &profile, &import_body, want_json);
    }

    if want_json {
        return CommandResult::ok(vec![pretty_body(&created_body)]);
    }
    CommandResult::ok(vec![format!("created schema profile {profile} at rev 0")])
}

async fn run_bind(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) = match parse_mixed(
        rest,
        &["--graph", SCHEMA_FLAG, OLD_SCHEMA_FLAG, "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                "see superaligned graph schema use --help".to_owned(),
            ]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(bind_help());
    }

    let flag_graph = last_of(&flags, "--graph");
    let flag_old = last_of(&flags, OLD_SCHEMA_FLAG);
    let flag_schema = last_of(&flags, SCHEMA_FLAG);
    if flag_schema.is_some() && flag_old.is_some() {
        return CommandResult::fail(vec![BOTH_FLAGS.to_owned()]);
    }
    let (graph_raw, schema_raw) = match (pos.as_slice(), flag_graph, flag_schema.or(flag_old)) {
        ([], _, None) => {
            return CommandResult::fail(vec![
                "superaligned graph schema use requires a schema".to_owned(),
                "see superaligned graph schema use --help".to_owned(),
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
                "schema specified both positionally and with --schema".to_owned(),
            ]);
        }
        _ => {
            return CommandResult::fail(vec![
                "superaligned graph schema use takes at most [graph] <schema>".to_owned(),
                "see superaligned graph schema use --help".to_owned(),
            ]);
        }
    };

    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let parsed = if flag_old.is_some() {
        parse_ontology_value(&schema_raw, false).map(SchemaArg::Spec)
    } else {
        parse_schema_arg(&schema_raw, false)
    };
    let schema = match parsed {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);

    let (binding, created) = match schema {
        SchemaArg::Spec(v) => (v, None),
        SchemaArg::Doc(doc) => {
            match import_paired_profile(&base, &token, &graph, &doc, true).await {
                Ok(p) => (p.binding, p.created.then_some(p.name)),
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
    };
    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph.clone()));
    args.insert("ontology".to_owned(), binding);
    let body = match call_mcp_raw(&base, &token, "ontology_bind", args).await {
        Ok(b) => b,
        Err(e) => {
            if let Some(profile) = created {
                delete_graph_quietly(&base, &token, &profile).await;
            }
            return CommandResult::fail(vec![e.into_message()]);
        }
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
            format!("bound graph {graph} to {}@{rev}", schema_label(og))
        }
        Some("none") => format!("bound graph {graph} to none"),
        _ => pretty_body(&body),
    };
    CommandResult::ok(vec![line])
}

async fn run_get(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) =
        match parse_mixed(rest, &["--graph", "--revision", "--url"], &[JSON_OUT, HELP]) {
            Ok(v) => v,
            Err(e) => {
                return CommandResult::fail(vec![
                    e,
                    "see superaligned graph schema show --help".to_owned(),
                ]);
            }
        };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(get_help());
    }
    let flag_graph = last_of(&flags, "--graph");
    let graph_raw = match (pos.as_slice(), flag_graph) {
        ([], Some(g)) => g.to_owned(),
        ([], None) => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        ([p], None) => p.clone(),
        ([_], Some(_)) => {
            return CommandResult::fail(vec![
                "graph specified both positionally and with --graph".to_owned(),
            ]);
        }
        _ => {
            return CommandResult::fail(vec![
                "superaligned graph schema show takes at most [graph]".to_owned(),
                "see superaligned graph schema show --help".to_owned(),
            ]);
        }
    };
    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let revision = match last_of(&flags, "--revision") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(rev) if rev >= 0 => Some(rev),
            _ => {
                return CommandResult::fail(vec![
                    "--revision takes a non-negative integer".to_owned(),
                ]);
            }
        },
        None => None,
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);

    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph));
    if let Some(rev) = revision {
        args.insert("revision".to_owned(), Value::from(rev));
    }
    let body = match call_mcp_raw(&base, &token, "ontology_get", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let parsed: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![format!("invalid schema response: {e}")]);
        }
    };
    let rendered = match serde_yaml_ng::to_string(&parsed) {
        Ok(y) => y.trim_end_matches('\n').to_owned(),
        Err(e) => {
            return CommandResult::fail(vec![format!("failed to render schema YAML: {e}")]);
        }
    };
    CommandResult::ok(vec![rendered])
}

async fn run_import(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let (pos, flags) = match parse_mixed(
        rest,
        &["--graph", "--file", "--input", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![
                e,
                "see superaligned graph schema import --help".to_owned(),
            ]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(import_help());
    }
    let flag_graph = last_of(&flags, "--graph");
    let explicit_graph = match (pos.as_slice(), flag_graph) {
        ([], Some(g)) => Some(g.to_owned()),
        ([], None) => None,
        ([p], None) => Some(p.clone()),
        ([_], Some(_)) => {
            return CommandResult::fail(vec![
                "graph specified both positionally and with --graph".to_owned(),
            ]);
        }
        _ => {
            return CommandResult::fail(vec![
                "superaligned graph schema import takes at most [graph]".to_owned(),
                "see superaligned graph schema import --help".to_owned(),
            ]);
        }
    };
    let file_path = last_of(&flags, "--file");
    let input_raw = last_of(&flags, "--input");
    let (raw, label) = match (file_path, input_raw) {
        (Some(_), Some(_)) => {
            return CommandResult::fail(vec!["cannot use both --file and --input".to_owned()]);
        }
        (Some(path), None) => match read_text_source(path) {
            Ok(text) => (text, path.to_owned()),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        (None, Some(raw_arg)) => match text_of(raw_arg) {
            Ok(text) => (
                text,
                raw_arg.strip_prefix('@').unwrap_or("--input").to_owned(),
            ),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        (None, None) => {
            return CommandResult::fail(vec![
                "superaligned graph schema import requires --file or --input".to_owned(),
                "see superaligned graph schema import --help".to_owned(),
            ]);
        }
    };
    let doc = match parse_and_validate_doc(&raw, &label) {
        Ok(d) => d,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let inline_graph = if explicit_graph.is_none() && input_raw.is_some() {
        serde_yaml_ng::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("graph").and_then(Value::as_str).map(str::to_owned))
    } else {
        None
    };
    let graph_raw = match explicit_graph.or(inline_graph) {
        Some(g) => g,
        None => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let import_body = match import_doc_to_profile(&base, &token, &graph, &doc).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    format_import_result("imported schema into", &graph, &import_body, want_json)
}

pub async fn run(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    match rest.first().map(String::as_str) {
        None => CommandResult {
            exit_code: 1,
            out: ontology_help(),
            err: Vec::new(),
        },
        Some("--help" | "-h") => CommandResult::ok(ontology_help()),
        Some("list") => run_list(&rest[1..], explicit_config, sys).await,
        Some("create") => run_create(&rest[1..], explicit_config, sys).await,
        Some("use" | "bind") => run_bind(&rest[1..], explicit_config, sys).await,
        Some("show" | "get") => run_get(&rest[1..], explicit_config, sys).await,
        Some("import") => run_import(&rest[1..], explicit_config, sys).await,
        Some(other) => {
            let mut err = vec![format!("unknown graph schema command: {other}")];
            err.extend(ontology_help());
            CommandResult::fail(err)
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
        &["--name", SCHEMA_FLAG, OLD_SCHEMA_FLAG, "--input", "--url"],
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
    if let Some(input) = args.remove("schema").filter(|v| !v.is_null()) {
        let old = args.insert("ontology".to_owned(), input.clone());
        if old.is_some_and(|v| !v.is_null() && v != input) {
            return CommandResult::fail(vec![
                "schema and ontology must match when both are given".to_owned(),
            ]);
        }
    }
    let flag_schema = last_of(&flags, SCHEMA_FLAG);
    let flag_old = last_of(&flags, OLD_SCHEMA_FLAG);
    if flag_schema.is_some() && flag_old.is_some() {
        return CommandResult::fail(vec![BOTH_FLAGS.to_owned()]);
    }
    if flag_schema.is_some() && args.contains_key("ontology") {
        return CommandResult::fail(vec![
            "cannot use both --schema and a schema in --input".to_owned(),
        ]);
    }
    let parsed = match (flag_schema, flag_old) {
        (Some(raw), _) => Some(parse_schema_arg(raw, true)),
        (None, Some(raw)) => Some(parse_ontology_value(raw, true).map(SchemaArg::Spec)),
        (None, None) => None,
    };
    let doc = match parsed.transpose() {
        Ok(Some(SchemaArg::Doc(doc))) => Some(doc),
        Ok(Some(SchemaArg::Spec(v))) => {
            args.insert("ontology".to_owned(), v);
            None
        }
        Ok(None) => None,
        Err(e) => return CommandResult::fail(vec![e]),
    };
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
    let token = token_of(&base, sys);

    if let Some(doc) = doc {
        let valid_name = match parse_graph_name(&name) {
            Ok(g) => g.as_str().to_owned(),
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let paired = match import_paired_profile(&base, &token, &valid_name, &doc, false).await {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        args.insert("ontology".to_owned(), paired.binding);

        let body = match call_mcp_raw(&base, &token, "graph_create", args).await {
            Ok(b) => b,
            Err(e) => {
                delete_graph_quietly(&base, &token, &paired.name).await;
                return CommandResult::fail(vec![e.into_message()]);
            }
        };
        if use_after && let Err(e) = write_saved_graph(&sys.home, &valid_name) {
            return CommandResult::fail(vec![e]);
        }
        return CommandResult::ok(vec![pretty_body(&body)]);
    }

    let body = match call_mcp_raw(&base, &token, "graph_create", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if use_after && let Err(e) = write_saved_graph(&sys.home, &name) {
        return CommandResult::fail(vec![e]);
    }
    CommandResult::ok(vec![pretty_body(&body)])
}

#[cfg(test)]
mod tests;
