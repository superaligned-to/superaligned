use std::sync::{Arc, Mutex};

use serde_json::Value;
use superaligned_engine::core::compat::Env;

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

async fn cli(argv: &[&str], s: &Sys) -> CommandResult {
    run_tool_cli(&strs(argv), None, s)
        .await
        .unwrap_or_else(|| panic!("{argv:?} should resolve"))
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

#[test]
fn parse_and_validate_doc_accepts_yaml_and_json_and_rejects_invalid() {
    let yaml_doc = "name: sample\nnode_types:\n  - name: fact\n    kind: category\n    fallback: true\n  - name: service\n    properties:\n      - name: name\n        value_type: string\n        required: true\nedge_types:\n  - name: depends_on\n    domain:\n      - service\n    range:\n      - service\n";
    let parsed_yaml =
        parse_and_validate_doc(yaml_doc, "sample.yaml").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed_yaml.name.as_deref(), Some("sample"));
    assert_eq!(parsed_yaml.node_types.len(), 2);
    assert_eq!(parsed_yaml.edge_types.len(), 1);

    let json_doc = json!({
        "name": "compat",
        "node_types": [{"name": "fact", "kind": "category", "fallback": true}],
        "edge_types": []
    })
    .to_string();
    let parsed_json =
        parse_and_validate_doc(&json_doc, "compat.json").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed_json.name.as_deref(), Some("compat"));

    for (label, raw) in [
        (
            "default-ontology.yaml",
            include_str!("../../../../superaligned-engine/src/service/default-ontology.yaml"),
        ),
        (
            "coding.yaml",
            include_str!("../../../../../docs/schemas/coding.yaml"),
        ),
        (
            "personal.yaml",
            include_str!("../../../../../docs/schemas/personal.yaml"),
        ),
        (
            "team.yaml",
            include_str!("../../../../../docs/schemas/team.yaml"),
        ),
    ] {
        let doc = parse_and_validate_doc(raw, label).unwrap_or_else(|e| panic!("{e}"));
        let rendered = serde_yaml_ng::to_string(&doc).unwrap_or_else(|e| panic!("{e}"));
        let reparsed = parse_and_validate_doc(&rendered, label).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(reparsed, doc, "{label}");
    }

    let bad_syntax = parse_and_validate_doc("node_types: [", "bad.yaml")
        .err()
        .unwrap_or_default();
    assert!(bad_syntax.contains("invalid schema YAML"), "{bad_syntax}");
    for non_map in ["", "- item\n", "42\n"] {
        let err = parse_and_validate_doc(non_map, "nonmap.yaml")
            .err()
            .unwrap_or_default();
        assert!(err.contains("must be a YAML mapping"), "{non_map:?}: {err}");
    }
    let missing = parse_and_validate_doc("name: empty\n", "empty.yaml")
        .err()
        .unwrap_or_default();
    assert!(
        missing.contains("must include node_types or edge_types"),
        "{missing}"
    );
}

#[tokio::test]
async fn help_commands_succeed_without_network() {
    let s = temp_sys("help");
    for argv in [
        &["graph", "schema", "--help"][..],
        &["graph", "schema", "list", "--help"],
        &["graph", "schema", "create", "--help"],
        &["graph", "schema", "bind", "--help"],
        &["graph", "schema", "get", "--help"],
        &["graph", "schema", "import", "--help"],
        &["graph", "create", "--help"],
    ] {
        let res = run_tool_cli(&strs(argv), None, &s)
            .await
            .unwrap_or_else(|| panic!("{argv:?} should resolve"));
        assert_eq!(res.exit_code, 0, "{argv:?}: {:?}", res.err);
        assert!(!res.out.is_empty(), "{argv:?}");
    }
    let bare = run_tool_cli(&strs(&["graph", "schema"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("bare"));
    assert_eq!(bare.exit_code, 1);
    assert!(bare.out.join("\n").contains("superaligned graph schema"));

    let create_help = run_tool_cli(&strs(&["graph", "create", "--help"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("create help"))
        .out
        .join("\n");
    assert!(
        create_help.contains("--schema <file|spec>"),
        "{create_help}"
    );
    assert!(create_help.contains("YAML"), "{create_help}");
    assert!(
        !create_help.to_lowercase().contains("ontology"),
        "{create_help}"
    );
    assert!(create_help.contains("--use"), "{create_help}");

    let _ = std::fs::remove_dir_all(&s.home);
}

#[tokio::test]
async fn schema_list_create_bind_and_graph_create_workflows_call_expected_tools() {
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
            "ontology_get" => ok_rpc(json!({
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
            "ontology_import" => {
                let g = args["graph"].as_str().unwrap_or_default();
                let nt = args["node_types"].as_array().map_or(0, Vec::len);
                let et = args["edge_types"].as_array().map_or(0, Vec::len);
                ok_rpc(json!({"graph": g, "revision": 1, "node_types": nt, "edge_types": et}))
            }
            "ontology_bind" => {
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
        &strs(&["graph", "schema", "list", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("list"));
    assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
    assert!(listed.err.is_empty());
    let text = listed.out.join("\n");
    assert!(text.contains("coding") && text.contains("rev 2"), "{text}");
    assert_eq!(listed.out.len(), 2, "{text}");
    assert!(
        listed.out[1].starts_with("default ") && listed.out[1].ends_with("rev 1"),
        "{text}"
    );

    let listed_json = run_tool_cli(
        &strs(&["graph", "schema", "list", "--json", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("list json"));
    assert_eq!(listed_json.exit_code, 0, "{:?}", listed_json.err);
    assert!(listed_json.err.is_empty());
    let parsed: Value = serde_json::from_str(&listed_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(parsed["schemas"].as_array().map(Vec::len), Some(2));
    assert_eq!(parsed["schemas"][1]["name"], "ontology_default");
    assert_eq!(parsed["ontologies"], parsed["schemas"]);
    assert_eq!(parsed["has_more"], false);

    let schema_path = format!("{}/schema.yaml", s.home);
    std::fs::write(
        &schema_path,
        "name: custom\nnode_types:\n  - name: fact\n    kind: category\n    fallback: true\n  - name: service\n    properties:\n      - name: name\n        value_type: string\n        required: true\nedge_types:\n  - name: depends_on\n    domain:\n      - service\n    range:\n      - service\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let json_schema_path = format!("{}/schema.json", s.home);
    std::fs::write(
        &json_schema_path,
        json!({
            "name": "legacy_json",
            "node_types": [{"name": "fact", "kind": "category", "fallback": true}],
            "edge_types": []
        })
        .to_string(),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let both_err = run_tool_cli(
        &strs(&[
            "graph",
            "schema",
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
            "schema",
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
        created_file.out[0].contains("created schema profile my_onto at rev 1"),
        "{:?}",
        created_file.out
    );

    let created_from = run_tool_cli(
        &strs(&[
            "graph",
            "schema",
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
            "graph", "schema", "bind", "--schema", "coding@2", "--url", &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("bind active"));
    assert_eq!(bound_active.exit_code, 0, "{:?}", bound_active.err);
    assert_eq!(bound_active.out, ["bound graph eng to coding@2"]);

    let bound_pos = run_tool_cli(
        &strs(&["graph", "schema", "bind", "ops", "none", "--url", &stub.url]),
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
            "--schema",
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

    let got_yaml = cli(
        &[
            "graph", "schema", "get", "--graph", "default", "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(got_yaml.exit_code, 0, "{:?}", got_yaml.err);
    assert!(
        !got_yaml.out[0].trim_start().starts_with('{'),
        "{}",
        got_yaml.out[0]
    );
    let exported_path = format!("{}/exported.yaml", s.home);
    std::fs::write(&exported_path, &got_yaml.out[0]).unwrap_or_else(|e| panic!("{e}"));
    let roundtrip_create = cli(
        &[
            "graph",
            "schema",
            "create",
            "rt_onto",
            "--file",
            &exported_path,
            "--url",
            &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(roundtrip_create.exit_code, 0, "{:?}", roundtrip_create.err);

    let got_json = cli(
        &[
            "graph",
            "schema",
            "get",
            "default",
            "--revision",
            "2",
            "--json",
            "--url",
            &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(got_json.exit_code, 0, "{:?}", got_json.err);
    let got_parsed: Value = serde_json::from_str(&got_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(got_parsed["name"], "default");

    let bad_rev = cli(&["graph", "schema", "get", "--revision", "-1"], &s).await;
    assert_eq!(bad_rev.exit_code, 1);

    let imported_yaml = cli(
        &[
            "graph",
            "schema",
            "import",
            "--graph",
            "coding",
            "--file",
            &schema_path,
            "--url",
            &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(imported_yaml.exit_code, 0, "{:?}", imported_yaml.err);
    assert!(
        imported_yaml.out[0].contains("imported schema into coding at rev 1"),
        "{:?}",
        imported_yaml.out
    );

    let at_json = format!("@{json_schema_path}");
    let imported_json_input = cli(
        &[
            "graph", "schema", "import", "--graph", "coding", "--input", &at_json, "--json",
            "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(
        imported_json_input.exit_code, 0,
        "{:?}",
        imported_json_input.err
    );
    let imp_parsed: Value =
        serde_json::from_str(&imported_json_input.out[0]).unwrap_or(Value::Null);
    assert_eq!(imp_parsed["graph"], "coding");

    let inline_yaml = "name: inline\nnode_types:\n  - name: fact\n    kind: category\n    fallback: true\nedge_types: []\n";
    let imported_inline = cli(
        &[
            "graph",
            "schema",
            "import",
            "coding",
            "--input",
            inline_yaml,
            "--url",
            &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(imported_inline.exit_code, 0, "{:?}", imported_inline.err);

    let import_conflict = cli(
        &[
            "graph",
            "schema",
            "import",
            "--graph",
            "coding",
            "--file",
            &schema_path,
            "--input",
            &at_json,
        ],
        &s,
    )
    .await;
    assert_eq!(import_conflict.exit_code, 1);
    assert!(import_conflict.err[0].contains("cannot use both --file and --input"));

    let import_missing = cli(&["graph", "schema", "import", "--graph", "coding"], &s).await;
    assert_eq!(import_missing.exit_code, 1);
    assert!(import_missing.err[0].contains("requires --file or --input"));

    let recorded = calls.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(recorded.iter().any(|(name, args)| {
        name == "ontology_get" && args["graph"] == "default" && args["revision"] == 2
    }));
    assert!(
        recorded
            .iter()
            .any(|(name, args)| { name == "ontology_import" && args["graph"] == "coding" })
    );
    assert!(recorded.iter().any(|(name, args)| {
        name == "graph_create"
            && args["name"] == "svc_graph"
            && args["ontology"] == json!({"graph": "coding", "revision": 2})
    }));
    assert!(recorded.iter().any(|(name, args)| {
        name == "graph_create" && args["name"] == "crm_schema" && args["ontology"] == "metamodel"
    }));
    assert!(
        recorded
            .iter()
            .any(|(name, args)| { name == "ontology_import" && args["graph"] == "crm_schema" })
    );
    assert!(recorded.iter().any(|(name, args)| {
        name == "graph_create"
            && args["name"] == "crm"
            && args["ontology"] == json!({"graph": "crm_schema", "revision": 1})
    }));
    assert!(recorded.iter().any(|(name, args)| {
        name == "ontology_bind"
            && args["graph"] == "eng"
            && args["ontology"] == json!({"graph": "coding", "revision": 2})
    }));

    let _ = std::fs::remove_dir_all(&s.home);
}

#[tokio::test]
async fn schema_list_supports_limit_offset_all_and_stderr_hint() {
    let fetched_gets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gets_srv = Arc::clone(&fetched_gets);
    let stub = serve(move |req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let tool = rpc
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = rpc
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or(Value::Null);
        match tool {
            "graph_list" => {
                let mut graphs = vec![json!({"name": "default", "ontology": {"mode": "none"}})];
                for i in 0..55 {
                    graphs.push(json!({
                        "name": format!("onto_{i:02}"),
                        "ontology": {"mode": "metamodel"}
                    }));
                }
                ok_rpc(json!({"graphs": graphs}))
            }
            "graph_get" => {
                let g = args["graph"].as_str().unwrap_or_default().to_owned();
                if let Ok(mut guard) = gets_srv.lock() {
                    guard.push(g.clone());
                }
                ok_rpc(json!({"name": g, "ontology": {"mode": "metamodel"}, "revision": 1}))
            }
            _ => ok_rpc(json!({})),
        }
    })
    .await;

    let s = temp_sys("onto-page");

    let conflict = cli(
        &[
            "graph", "schema", "list", "--all", "--limit", "5", "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(conflict.exit_code, 1);
    assert_eq!(conflict.err, ["--all cannot be combined with --limit"]);

    let page_human = cli(
        &[
            "graph", "schema", "list", "--limit", "2", "--offset", "1", "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(page_human.exit_code, 0);
    assert_eq!(page_human.out.len(), 2);
    assert!(page_human.out[0].starts_with("onto_01"));
    assert!(page_human.out[1].starts_with("onto_02"));
    assert_eq!(
        page_human.err,
        [
            "showing 2 schema profiles (offset 1); more available. Pass --offset 3 for the next page, --limit <n>, or --all for all results."
        ]
    );
    assert_eq!(
        fetched_gets.lock().map(|g| g.clone()).unwrap_or_default(),
        ["onto_01", "onto_02"]
    );

    let default_json = cli(
        &["graph", "schema", "list", "--json", "--url", &stub.url],
        &s,
    )
    .await;
    assert_eq!(default_json.exit_code, 0);
    let dj: Value = serde_json::from_str(&default_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(dj["schemas"].as_array().map(Vec::len), Some(50));
    assert_eq!(dj["has_more"], true);
    assert_eq!(dj["next_offset"], 50);
    assert_eq!(
        default_json.err,
        [
            "showing 50 schema profiles (offset 0); more available. Pass --offset 50 for the next page, --limit <n>, or --all for all results."
        ]
    );

    let tail_json = cli(
        &[
            "graph", "schema", "list", "--offset", "50", "--json", "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(tail_json.exit_code, 0);
    assert!(tail_json.err.is_empty());
    let tj: Value = serde_json::from_str(&tail_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(tj["schemas"].as_array().map(Vec::len), Some(5));
    assert_eq!(tj["has_more"], false);
    assert!(tj.get("next_offset").is_none());

    let all_json = cli(
        &[
            "graph", "schema", "list", "--all", "--json", "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(all_json.exit_code, 0);
    assert!(all_json.err.is_empty());
    let aj: Value = serde_json::from_str(&all_json.out[0]).unwrap_or(Value::Null);
    assert_eq!(aj["schemas"].as_array().map(Vec::len), Some(55));
    assert_eq!(aj["has_more"], false);
    assert!(aj.get("next_offset").is_none());

    let _ = std::fs::remove_dir_all(&s.home);
}

#[test]
fn a_schema_argument_is_a_file_when_it_names_one_and_a_spec_otherwise() {
    let s = temp_sys("schema-arg");
    let doc = format!("{}/doc.yaml", s.home);
    let spec = format!("{}/spec.json", s.home);
    let broken = format!("{}/broken.yaml", s.home);
    std::fs::write(&doc, "node_types:\n  - name: service\n").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(&spec, r#"{"graph": "team", "revision": 2}"#).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(&broken, "node_types: [").unwrap_or_else(|e| panic!("{e}"));

    for raw in [doc.clone(), format!("@{doc}")] {
        match parse_schema_arg(&raw, false) {
            Ok(SchemaArg::Doc(d)) => assert_eq!(d.node_types.len(), 1),
            other => panic!("{raw}: {other:?}"),
        }
    }
    for (raw, want) in [
        ("default", json!("default")),
        ("none", json!("none")),
        ("coding", json!({"graph": "coding"})),
        ("coding@3", json!({"graph": "coding", "revision": 3})),
        (
            "default@3",
            json!({"graph": "ontology_default", "revision": 3}),
        ),
        (
            r#"{"graph":"team","revision":2}"#,
            json!({"graph": "team", "revision": 2}),
        ),
        (&format!("@{spec}"), json!({"graph": "team", "revision": 2})),
    ] {
        match parse_schema_arg(raw, false) {
            Ok(SchemaArg::Spec(v)) => assert_eq!(v, want, "{raw}"),
            other => panic!("{raw}: {other:?}"),
        }
    }

    let missing = format!("{}/missing.yaml", s.home);
    for (raw, want) in [
        (missing.as_str(), "no such file"),
        (&format!("@{missing}"), "missing.yaml"),
        (broken.as_str(), "invalid schema YAML"),
        ("", "--schema requires a value"),
        ("metamodel", "cannot bind an existing graph to metamodel"),
    ] {
        let err = parse_schema_arg(raw, false)
            .err()
            .unwrap_or_else(|| panic!("{raw} should fail"));
        assert!(err.contains(want), "{raw}: {err}");
        assert!(!err.contains("ontology"), "{raw}: {err}");
    }

    let _ = std::fs::remove_dir_all(&s.home);
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

async fn recording_stub(
    profiles: &'static [&'static str],
) -> (crate::commands::test_http::Stub, Calls) {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let stub = serve(move |req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let tool = rpc["params"]["name"].as_str().unwrap_or_default().to_owned();
        let args = rpc["params"]["arguments"].clone();
        if let Ok(mut guard) = calls_srv.lock() {
            guard.push((tool.clone(), args.clone()));
        }
        let graph = args["graph"].as_str().unwrap_or_default();
        if tool == "graph_get" && !profiles.contains(&graph) {
            return (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": {"code": -32602, "message": format!("graph {graph} does not exist"), "data": {"code": "not_found"}}
                })
                .to_string(),
            );
        }
        if tool == "ontology_bind" && args["graph"] == "strict" {
            return (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": {"code": -32602, "message": "node n1 fails target schema"}
                })
                .to_string(),
            );
        }
        ok_rpc(match tool.as_str() {
            "ontology_import" => {
                json!({"graph": graph, "revision": 4, "node_types": 1, "edge_types": 0})
            }
            "ontology_bind" => {
                let binding = match &args["ontology"] {
                    Value::Object(m) => {
                        json!({"mode": "pinned", "graph": m["graph"], "revision": m.get("revision")})
                    }
                    Value::String(mode) if mode == "default" => {
                        json!({"mode": "pinned", "graph": "ontology_default", "revision": 3})
                    }
                    mode => json!({"mode": mode}),
                };
                json!({"name": graph, "ontology": binding, "revision": 1})
            }
            _ => json!({"name": args["name"], "revision": 0}),
        })
    })
    .await;
    (stub, calls)
}

fn names(calls: &Calls) -> Vec<String> {
    calls
        .lock()
        .map(|mut g| g.drain(..).map(|(name, _)| name).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn binding_a_file_imports_the_paired_profile_first() {
    let (stub, calls) = recording_stub(&["known_schema"]).await;
    let s = temp_sys("bind-file");
    let doc = format!("{}/doc.yaml", s.home);
    std::fs::write(&doc, "node_types:\n  - name: service\n").unwrap_or_else(|e| panic!("{e}"));

    let fresh = cli(
        &["graph", "schema", "bind", "eng", &doc, "--url", &stub.url],
        &s,
    )
    .await;
    assert_eq!(
        fresh.out,
        ["bound graph eng to eng_schema@4"],
        "{:?}",
        fresh.err
    );
    assert_eq!(
        names(&calls),
        [
            "graph_get",
            "graph_create",
            "ontology_import",
            "ontology_bind"
        ]
    );

    let known = cli(
        &[
            "graph", "schema", "bind", "--graph", "known", "--schema", &doc, "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(
        known.out,
        ["bound graph known to known_schema@4"],
        "{:?}",
        known.err
    );
    assert_eq!(
        names(&calls),
        ["graph_get", "ontology_import", "ontology_bind"]
    );

    let refused = cli(
        &[
            "graph", "schema", "bind", "strict", &doc, "--url", &stub.url,
        ],
        &s,
    )
    .await;
    assert_eq!(refused.exit_code, 1);
    assert_eq!(refused.err, ["node n1 fails target schema"]);
    assert_eq!(
        names(&calls),
        [
            "graph_get",
            "graph_create",
            "ontology_import",
            "ontology_bind",
            "graph_delete"
        ]
    );

    let _ = std::fs::remove_dir_all(&s.home);
}

#[tokio::test]
async fn the_old_ontology_command_and_flag_still_work() {
    let (stub, calls) = recording_stub(&[]).await;
    let s = temp_sys("old-names");
    let url = stub.url.as_str();

    let help = cli(&["graph", "ontology", "bind", "--help"], &s).await;
    assert_eq!(
        help.out,
        cli(&["graph", "schema", "bind", "--help"], &s).await.out
    );

    for argv in [
        &["graph", "ontology", "bind", "eng", "default", "--url", url][..],
        &[
            "graph",
            "ontology",
            "bind",
            "eng",
            "--ontology",
            "default",
            "--url",
            url,
        ],
        &[
            "graph",
            "schema",
            "bind",
            "eng",
            "--ontology",
            "default",
            "--url",
            url,
        ],
    ] {
        let res = cli(argv, &s).await;
        assert_eq!(
            res.out,
            ["bound graph eng to default@3"],
            "{argv:?}: {:?}",
            res.err
        );
    }
    let _ = names(&calls);

    for argv in [
        &["graph", "create", "ops", "--ontology", "none", "--url", url][..],
        &["graph", "create", "ops", "--schema", "none", "--url", url],
        &[
            "graph",
            "create",
            "ops",
            "--input",
            r#"{"schema": "none"}"#,
            "--url",
            url,
        ],
        &[
            "graph",
            "create",
            "ops",
            "--input",
            r#"{"ontology": "none"}"#,
            "--url",
            url,
        ],
    ] {
        let res = cli(argv, &s).await;
        assert_eq!(res.exit_code, 0, "{argv:?}: {:?}", res.err);
        let sent = calls
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        assert_eq!(
            sent,
            [(
                "graph_create".to_owned(),
                json!({"name": "ops", "ontology": "none"})
            )],
            "{argv:?}"
        );
    }

    for (argv, want) in [
        (
            &[
                "graph",
                "schema",
                "bind",
                "eng",
                "--schema",
                "none",
                "--ontology",
                "none",
            ][..],
            "cannot use both --schema and --ontology",
        ),
        (
            &[
                "graph",
                "create",
                "ops",
                "--input",
                r#"{"schema": "none", "ontology": "default"}"#,
            ],
            "schema and ontology must match when both are given",
        ),
        (
            &[
                "graph",
                "create",
                "ops",
                "--schema",
                "none",
                "--input",
                r#"{"schema": "default"}"#,
            ],
            "cannot use both --schema and a schema in --input",
        ),
    ] {
        let res = cli(argv, &s).await;
        assert_eq!(res.exit_code, 1, "{argv:?}");
        assert_eq!(res.err, [want], "{argv:?}");
    }
    assert!(names(&calls).is_empty());

    let _ = std::fs::remove_dir_all(&s.home);
}
