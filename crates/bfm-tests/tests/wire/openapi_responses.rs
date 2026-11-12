#![recursion_limit = "256"]

use std::collections::BTreeSet;

use bfm_core::compat::Env;
use bfm_core::js_json::JsonValue;
use bfm_server::boot::{BootOpts, boot};
use bfm_server::routes::{EE_ROUTES, ROUTES};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::temp_dir;
use serde_json::{Value, json};

fn doc() -> Value {
    serde_json::from_str(bfm_server::openapi::COMMITTED).unwrap_or_else(|e| panic!("{e}"))
}

fn resolve<'a>(doc: &'a Value, schema: &'a Value) -> &'a Value {
    match schema.get("$ref").and_then(Value::as_str) {
        Some(r) => {
            let mut cur = doc;
            for part in r.trim_start_matches("#/").split('/') {
                cur = &cur[part];
            }
            resolve(doc, cur)
        }
        None => schema,
    }
}

fn type_ok(want: &str, v: &Value) -> bool {
    match want {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        _ => false,
    }
}

fn check(doc: &Value, schema: &Value, v: &Value, at: &str, out: &mut Vec<String>) {
    let schema = resolve(doc, schema);
    if let Some(any) = schema.get("oneOf").and_then(Value::as_array) {
        let fits = any.iter().any(|s| {
            let mut probe = Vec::new();
            check(doc, s, v, at, &mut probe);
            probe.is_empty()
        });
        if !fits {
            out.push(format!("{at}: matches none of oneOf"));
        }
        return;
    }
    match schema.get("type") {
        Some(Value::String(t)) if !type_ok(t, v) => {
            out.push(format!("{at}: expected {t}, got {v}"));
            return;
        }
        Some(Value::Array(ts)) if !ts.iter().filter_map(Value::as_str).any(|t| type_ok(t, v)) => {
            out.push(format!("{at}: expected one of {ts:?}, got {v}"));
            return;
        }
        _ => {}
    }
    if let Some(en) = schema.get("enum").and_then(Value::as_array)
        && !en.contains(v)
    {
        out.push(format!("{at}: {v} is not in {en:?}"));
    }
    if let (Some(obj), Some(props)) = (
        v.as_object(),
        schema.get("properties").and_then(Value::as_object),
    ) {
        for req in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(k) = req.as_str()
                && !obj.contains_key(k)
            {
                out.push(format!("{at}: missing {k}"));
            }
        }
        for (k, x) in obj {
            match props.get(k) {
                Some(s) => check(doc, s, x, &format!("{at}.{k}"), out),
                None => match schema.get("additionalProperties") {
                    Some(Value::Bool(false)) => out.push(format!("{at}: unexpected {k}")),
                    Some(s @ Value::Object(_)) => check(doc, s, x, &format!("{at}.{k}"), out),
                    _ => {}
                },
            }
        }
    } else if let (Some(obj), Some(s @ Value::Object(_))) =
        (v.as_object(), schema.get("additionalProperties"))
    {
        for (k, x) in obj {
            check(doc, s, x, &format!("{at}.{k}"), out);
        }
    }
    if let (Some(items), Some(s)) = (v.as_array(), schema.get("items")) {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
            && (items.len() as u64) < min
        {
            out.push(format!("{at}: fewer than {min} items"));
        }
        for (i, x) in items.iter().enumerate() {
            check(doc, s, x, &format!("{at}[{i}]"), out);
        }
    }
}

fn media<'a>(doc: &'a Value, res: &'a Value) -> Option<&'a Value> {
    let res = resolve(doc, res);
    let content = res.get("content")?.as_object()?;
    content.values().next()?.get("schema")
}

struct Seen {
    status: u16,
    body: Value,
}

async fn call(port: u16, method: &str, target: &str, body: Option<&Value>) -> Seen {
    let host = format!("127.0.0.1:{port}");
    let mut spec = json!({"method": method, "target": target, "headers": [["Host", "{host}"]]});
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    let raw = exchange(port, wire(&spec, &host)).await;
    let res = parse(&raw, &host);
    Seen {
        status: res.status,
        body: serde_json::from_str(&res.body).unwrap_or(Value::Null),
    }
}

async fn start() -> (bfm_server::boot::Booted, bfm_tests::TempDir) {
    let dir = temp_dir("openapi-rec-");
    let cfg = json!({
        "data_dir": dir.path().to_string_lossy(),
        "storage_driver": "sqlite",
        "embedding_driver": "none",
        "listen_address": "127.0.0.1",
        "default_namespace": "alpha",
        "namespaces": [{"name": "alpha"}],
    });
    let raw = JsonValue::from_json_str(&cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));
    let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn real_responses_match_their_documented_schemas() {
    let d = doc();
    let (live, _dir) = start().await;
    let port = live.port();
    let empty = json!({});
    let mut covered: BTreeSet<String> = BTreeSet::new();
    let mut problems: Vec<String> = Vec::new();

    let mut run = |key: &str, got: Seen, d: &Value| {
        let (method, path) = key.split_once(' ').unwrap_or_else(|| panic!("{key}"));
        let op = &d["paths"][path][method.to_lowercase()];
        assert!(op.is_object(), "{key} is not documented");
        let status = got.status.to_string();
        let Some(res) = op["responses"].get(&status) else {
            problems.push(format!(
                "{key}: status {status} is not documented: {}",
                got.body
            ));
            return;
        };
        let Some(schema) = media(d, res) else {
            problems.push(format!("{key}: {status} has no schema"));
            return;
        };
        let mut errs = Vec::new();
        check(d, schema, &got.body, key, &mut errs);
        problems.extend(errs);
        covered.insert(key.to_owned());
    };

    run(
        "GET /v1/capabilities",
        call(port, "GET", "/v1/capabilities", None).await,
        &d,
    );
    run(
        "GET /v1/health",
        call(port, "GET", "/v1/health", None).await,
        &d,
    );
    run(
        "GET /v1/diagnostics",
        call(port, "GET", "/v1/diagnostics", None).await,
        &d,
    );
    run(
        "GET /v1/settings",
        call(port, "GET", "/v1/settings", None).await,
        &d,
    );
    run(
        "GET /v1/namespaces",
        call(port, "GET", "/v1/namespaces", None).await,
        &d,
    );
    let written = call(
        port,
        "POST",
        "/v1/memories",
        Some(&json!({"content": "Use PostgreSQL for the project datastore.", "category": "decision"})),
    )
    .await;
    let id = written.body["id"].as_str().unwrap_or_default().to_owned();
    run("POST /v1/memories", written, &d);
    run(
        "GET /v1/memories",
        call(port, "GET", "/v1/memories", None).await,
        &d,
    );
    run(
        "GET /v1/memories",
        call(port, "GET", "/v1/memories?q=datastore&verbose=true", None).await,
        &d,
    );
    run(
        "GET /v1/memories",
        call(port, "GET", &format!("/v1/memories?ids={id}"), None).await,
        &d,
    );
    run(
        "GET /v1/memories",
        call(port, "GET", "/v1/memories?limit=bad", None).await,
        &d,
    );
    run(
        "GET /v1/memories/{id}",
        call(port, "GET", &format!("/v1/memories/{id}"), None).await,
        &d,
    );
    run(
        "GET /v1/memories/counts",
        call(port, "GET", "/v1/memories/counts?groupBy=category", None).await,
        &d,
    );
    run(
        "GET /v1/memories/changes",
        call(port, "GET", "/v1/memories/changes", None).await,
        &d,
    );
    run(
        "POST /v1/memories/confirm",
        call(
            port,
            "POST",
            "/v1/memories/confirm",
            Some(&json!({"ids": [id]})),
        )
        .await,
        &d,
    );
    run(
        "POST /v1/recalls",
        call(
            port,
            "POST",
            "/v1/recalls",
            Some(&json!({"prompt": "Which datastore?", "trace": true, "withMemories": true})),
        )
        .await,
        &d,
    );
    run(
        "POST /v1/recalls",
        call(
            port,
            "POST",
            "/v1/recalls",
            Some(&json!({"prompt": "Which datastore?"})),
        )
        .await,
        &d,
    );
    run(
        "GET /v1/recalls",
        call(port, "GET", "/v1/recalls", None).await,
        &d,
    );
    run(
        "GET /v1/recalls",
        call(port, "GET", "/v1/recalls?view=summary", None).await,
        &d,
    );
    run(
        "POST /v1/recalls/feedback",
        call(
            port,
            "POST",
            "/v1/recalls/feedback",
            Some(&json!({"memoryIds": [id], "verdict": "used"})),
        )
        .await,
        &d,
    );
    run(
        "POST /v1/recalls/diagnoses",
        call(
            port,
            "POST",
            "/v1/recalls/diagnoses",
            Some(&json!({"prompt": "Which datastore?", "mode": "explain"})),
        )
        .await,
        &d,
    );
    run(
        "GET /v1/recalls/diagnoses/{id}",
        call(port, "GET", "/v1/recalls/diagnoses/nope", None).await,
        &d,
    );
    run(
        "POST /v1/turns",
        call(
            port,
            "POST",
            "/v1/turns",
            Some(&json!({"sessionKey": "s1", "role": "user", "content": "we chose sqlite for the cache"})),
        )
        .await,
        &d,
    );
    run(
        "POST /v1/ingest",
        call(
            port,
            "POST",
            "/v1/ingest",
            Some(&json!({"items": [
                {"source": "bot", "kind": "turn", "externalId": "t1", "session": "s2", "payload": {"role": "user", "content": "Reset my password please"}},
                {"source": "bot", "kind": "event", "externalId": "e1", "payload": {"text": "login"}},
                {"source": "bot", "kind": "bogus", "payload": {}}
            ]})),
        )
        .await,
        &d,
    );
    run(
        "POST /v1/ingest",
        call(
            port,
            "POST",
            "/v1/ingest",
            Some(&json!({"source": "bot", "kind": "event", "externalId": "e1", "payload": {"text": "login"}})),
        )
        .await,
        &d,
    );
    run(
        "POST /v1/ingest",
        call(
            port,
            "POST",
            "/v1/ingest",
            Some(&json!({"source": "bot", "kind": "bogus", "payload": {}})),
        )
        .await,
        &d,
    );
    run(
        "GET /v1/ingest-log",
        call(port, "GET", "/v1/ingest-log", None).await,
        &d,
    );
    run(
        "GET /v1/ingest-log/health",
        call(port, "GET", "/v1/ingest-log/health", None).await,
        &d,
    );
    run(
        "GET /v1/ingest-queue",
        call(port, "GET", "/v1/ingest-queue", None).await,
        &d,
    );
    run(
        "GET /v1/ingest-queue/stats",
        call(port, "GET", "/v1/ingest-queue/stats", None).await,
        &d,
    );
    run(
        "POST /v1/ingest-queue/retry",
        call(port, "POST", "/v1/ingest-queue/retry", Some(&empty)).await,
        &d,
    );
    run(
        "GET /v1/activity",
        call(port, "GET", "/v1/activity", None).await,
        &d,
    );
    run(
        "GET /v1/overview",
        call(port, "GET", "/v1/overview", None).await,
        &d,
    );
    run(
        "GET /v1/graph",
        call(port, "GET", "/v1/graph", None).await,
        &d,
    );
    run(
        "GET /v1/documents",
        call(port, "GET", "/v1/documents", None).await,
        &d,
    );
    let started = call(
        port,
        "POST",
        "/v1/imports",
        Some(&json!({"slug": "doc-1", "text": "The cache is sqlite. Deploys run on Fridays.", "title": "Notes"})),
    )
    .await;
    let job = started.body["jobId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    run("POST /v1/imports", started, &d);
    run(
        "GET /v1/imports/{id}",
        call(port, "GET", &format!("/v1/imports/{job}"), None).await,
        &d,
    );
    run(
        "POST /v1/purges",
        call(port, "POST", "/v1/purges", Some(&empty)).await,
        &d,
    );
    run(
        "POST /v1/corrections/{id}/undo",
        call(port, "POST", "/v1/corrections/nope/undo", Some(&empty)).await,
        &d,
    );
    run(
        "POST /v1/settings/connection-tests",
        call(
            port,
            "POST",
            "/v1/settings/connection-tests",
            Some(&json!({"target": "bogus"})),
        )
        .await,
        &d,
    );
    run(
        "PATCH /v1/settings",
        call(
            port,
            "PATCH",
            "/v1/settings",
            Some(&json!({"recall_token_budget": 3000})),
        )
        .await,
        &d,
    );
    run(
        "DELETE /v1/memories/{id}",
        call(port, "DELETE", &format!("/v1/memories/{id}"), Some(&empty)).await,
        &d,
    );

    let stream = {
        let host = format!("127.0.0.1:{port}");
        let lines = ["{\"source\":\"ci\",\"kind\":\"event\",\"externalId\":\"s-1\",\"payload\":{\"text\":\"a\"}}", "not json", "{\"source\":\"ci\",\"kind\":\"event\",\"externalId\":\"s-1\",\"payload\":{\"text\":\"a\"}}"]
            .join("\n");
        let spec = json!({"method": "POST", "target": "/v1/ingest/stream", "headers": [["Host", "{host}"], ["Content-Type", "application/x-ndjson"]], "body": lines});
        parse(&exchange(port, wire(&spec, &host)).await, &host)
    };
    assert_eq!(stream.status, 200, "{}", stream.body);
    let schema = &d["components"]["schemas"]["IngestStreamLine"];
    let mut n = 0;
    for line in stream.body.lines().filter(|l| !l.is_empty()) {
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        check(&d, schema, &v, "POST /v1/ingest/stream", &mut problems);
        n += 1;
    }
    assert!(n >= 4, "{}", stream.body);
    covered.insert("POST /v1/ingest/stream".to_owned());

    let missing: Vec<&str> = ROUTES
        .iter()
        .copied()
        .filter(|r| !covered.contains(*r))
        .collect();
    assert!(missing.is_empty(), "no live check for {missing:?}");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enterprise_routes_answer_not_available_on_this_edition() {
    let d = doc();
    let (live, _dir) = start().await;
    let port = live.port();
    let empty = json!({});
    for key in EE_ROUTES {
        let (method, path) = key.split_once(' ').unwrap_or_else(|| panic!("{key}"));
        let target = path.replace("{id}", "x");
        let body = (method != "GET").then_some(&empty);
        let got = call(port, method, &target, body).await;
        assert_eq!(got.status, 404, "{key}: {}", got.body);
        let op = &d["paths"][path][method.to_lowercase()];
        assert!(op["responses"].get("404").is_some(), "{key}");
        let mut errs = Vec::new();
        check(
            &d,
            &d["components"]["schemas"]["Error"],
            &got.body,
            key,
            &mut errs,
        );
        assert!(errs.is_empty(), "{errs:?}");
    }
    live.stop().await;
}

#[test]
fn every_example_matches_its_schema() {
    let d = doc();
    let mut problems = Vec::new();
    let mut seen = 0;
    for (path, methods) in d["paths"].as_object().unwrap_or_else(|| panic!("paths")) {
        for (method, op) in methods.as_object().unwrap_or_else(|| panic!("methods")) {
            let key = format!("{method} {path}");
            if let Some(m) = op["requestBody"]["content"]
                .as_object()
                .and_then(|c| c.values().next())
                && let Some(example) = m.get("example")
            {
                seen += 1;
                check(
                    &d,
                    &m["schema"],
                    example,
                    &format!("{key} request"),
                    &mut problems,
                );
            }
            for (status, res) in op["responses"]
                .as_object()
                .unwrap_or_else(|| panic!("responses"))
            {
                if let Some(m) = res["content"].as_object().and_then(|c| c.values().next())
                    && let Some(example) = m.get("example")
                {
                    seen += 1;
                    check(
                        &d,
                        &m["schema"],
                        example,
                        &format!("{key} {status}"),
                        &mut problems,
                    );
                }
            }
        }
    }
    assert!(seen >= 8, "only {seen} examples");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    for key in [
        "POST /v1/recalls",
        "POST /v1/memories",
        "POST /v1/turns",
        "POST /v1/ingest",
    ] {
        let (method, path) = key.split_once(' ').unwrap_or_else(|| panic!("{key}"));
        let op = &d["paths"][path][method.to_lowercase()];
        let has_req = op["requestBody"]["content"]["application/json"]
            .get("example")
            .is_some();
        assert!(has_req, "{key} has no request example");
    }
}

#[test]
fn the_checker_rejects_a_wrong_shape() {
    let d = doc();
    let schema = &d["components"]["schemas"]["IngestResult"];
    let mut errs = Vec::new();
    let bad = json!({"results": [{"index": "0", "status": "maybe"}], "accepted": 1});
    check(&d, schema, &bad, "x", &mut errs);
    let text = errs.join("\n");
    assert!(text.contains("expected integer"), "{text}");
    assert!(text.contains("not in"), "{text}");
    assert!(text.contains("missing duplicate"), "{text}");
}
