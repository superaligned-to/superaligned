use serde_json::{Map, Value, json};

use crate::routes::{EE_ROUTES, ROUTES};

const OPERATIONS: &str = include_str!("../openapi/operations.json");
const SCHEMAS: &str = include_str!("../openapi/schemas.json");

pub const COMMITTED: &str = include_str!("../../../docs/openapi.json");

const ERRORS: [(u16, &str, &str); 8] = [
    (
        400,
        "InvalidRequest",
        "The request is malformed, a value is out of range, or a body was sent without Content-Type: application/json. Code invalid_request or cursor_invalid.",
    ),
    (
        401,
        "Unauthenticated",
        "A bearer token is required or was refused. Code unauthenticated.",
    ),
    (
        403,
        "Forbidden",
        "The caller may not do this. Code forbidden.",
    ),
    (
        404,
        "NotFound",
        "No such record or namespace, or the route is not served by this edition. Code not_found or not_available_on_edition.",
    ),
    (
        409,
        "Conflict",
        "The record changed or is busy. Code conflict.",
    ),
    (
        413,
        "TooLarge",
        "The body or batch is over the limit. Code too_large.",
    ),
    (
        429,
        "RateLimited",
        "The queue or a rate limit is full. Code rate_limited. Retry after the Retry-After header.",
    ),
    (
        503,
        "Unavailable",
        "A dependency is not ready, such as the embedding provider. Code unavailable.",
    ),
];

const INFO: &str = "The HTTP API of a BFM server. Every error is {\"error\": {\"code\", \"message\"}}. Pick a namespace with ?namespace=; without it the default namespace applies, and a namespace that is not in the server config answers 404 not_found. A request with a body needs Content-Type: application/json; requests without a body, such as DELETE, do not. A bearer token is sent only when the server requires one: the local server on loopback needs none. Routes marked x-edition: ee are served by the enterprise edition and answer 404 not_available_on_edition here.";

fn status_text(status: &str) -> &'static str {
    match status {
        "200" => "OK",
        "202" => "Accepted",
        "207" => "Some items were rejected",
        "422" => "Every item was rejected",
        _ => "Response",
    }
}

fn schema_of(spec: &Value) -> Result<Value, String> {
    if let Some(one) = spec.get("oneOf").and_then(Value::as_array) {
        let refs = one
            .iter()
            .filter_map(Value::as_str)
            .map(|n| json!({"$ref": format!("#/components/schemas/{n}")}))
            .collect::<Vec<_>>();
        return Ok(json!({"oneOf": refs}));
    }
    let name = spec
        .get("ref")
        .and_then(Value::as_str)
        .ok_or("a body or response needs ref or oneOf")?;
    let one = json!({"$ref": format!("#/components/schemas/{name}")});
    match spec.get("alsoOneOf").and_then(Value::as_str) {
        Some(other) => {
            Ok(json!({"oneOf": [one, {"$ref": format!("#/components/schemas/{other}")}]}))
        }
        None => Ok(one),
    }
}

fn content_of(spec: &Value) -> Result<Value, String> {
    let kind = spec
        .get("contentType")
        .and_then(Value::as_str)
        .unwrap_or("application/json");
    let mut media = Map::new();
    media.insert("schema".to_owned(), schema_of(spec)?);
    if let Some(example) = spec.get("example") {
        media.insert("example".to_owned(), example.clone());
    }
    let mut out = Map::new();
    out.insert(kind.to_owned(), Value::Object(media));
    Ok(Value::Object(out))
}

fn param_of(spec: &Value) -> Value {
    let mut schema = Map::new();
    for key in ["type", "enum"] {
        if let Some(v) = spec.get(key) {
            schema.insert(key.to_owned(), v.clone());
        }
    }
    let mut out = Map::new();
    out.insert("name".to_owned(), spec["name"].clone());
    out.insert("in".to_owned(), json!("query"));
    out.insert("schema".to_owned(), Value::Object(schema));
    if let Some(d) = spec.get("description") {
        out.insert("description".to_owned(), d.clone());
    }
    Value::Object(out)
}

fn operation(key: &str, spec: &Value) -> Result<Value, String> {
    let (_, path) = key
        .split_once(' ')
        .ok_or_else(|| format!("{key}: a route key is METHOD /path"))?;
    let mut op = Map::new();
    let text = |k: &str| spec.get(k).and_then(Value::as_str);
    let need = |field: &str| text(field).ok_or_else(|| format!("{key}: {field} is missing"));
    op.insert("operationId".to_owned(), json!(need("operationId")?));
    op.insert("tags".to_owned(), json!([need("tag")?]));
    op.insert("summary".to_owned(), json!(need("summary")?));
    let mut description = text("description").unwrap_or_default().to_owned();
    if spec.get("edition").and_then(Value::as_str) == Some("ee") {
        description.push_str(" Served by the enterprise edition; the open-source edition answers 404 not_available_on_edition.");
    }
    if !description.trim().is_empty() {
        op.insert("description".to_owned(), json!(description.trim()));
    }
    let mut params = Vec::new();
    if path.contains("{id}") {
        params.push(
            json!({"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}),
        );
    }
    if spec.get("ns") != Some(&json!(false)) {
        params.push(json!({"$ref": "#/components/parameters/Namespace"}));
    }
    for q in spec
        .get("query")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        params.push(param_of(q));
    }
    if !params.is_empty() {
        op.insert("parameters".to_owned(), Value::Array(params));
    }
    if let Some(body) = spec.get("body") {
        let required = body
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        op.insert(
            "requestBody".to_owned(),
            json!({"required": required, "content": content_of(body).map_err(|e| format!("{key}: {e}"))?}),
        );
    }
    let mut responses = Map::new();
    for (status, res) in spec
        .get("responses")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{key}: responses is missing"))?
    {
        let content = content_of(res).map_err(|e| format!("{key} {status}: {e}"))?;
        responses.insert(
            status.clone(),
            json!({"description": status_text(status), "content": content}),
        );
    }
    let mut codes: Vec<u64> = spec
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    if spec.get("edition").and_then(Value::as_str) == Some("ee") {
        codes.push(404);
    }
    codes.sort_unstable();
    codes.dedup();
    for code in codes {
        let name = ERRORS
            .iter()
            .find(|(c, _, _)| u64::from(*c) == code)
            .map(|(_, n, _)| *n)
            .ok_or_else(|| format!("{key}: no error response for {code}"))?;
        responses.insert(
            code.to_string(),
            json!({"$ref": format!("#/components/responses/{name}")}),
        );
    }
    op.insert("responses".to_owned(), Value::Object(responses));
    if let Some(edition) = text("edition") {
        op.insert("x-edition".to_owned(), json!(edition));
    }
    op.insert("x-coverage".to_owned(), json!(need("coverage")?));
    Ok(Value::Object(op))
}

fn refs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match (k.as_str(), x.as_str()) {
                    ("$ref", Some(r)) => out.push(r.to_owned()),
                    _ => refs(x, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
        _ => {}
    }
}

/// The OpenAPI document for the route table, or what is wrong with the
/// descriptions next to it.
///
/// # Errors
/// A route without a description, a description without a route, or a
/// reference that names no schema.
pub fn document() -> Result<Value, String> {
    let ops: Map<String, Value> =
        serde_json::from_str(OPERATIONS).map_err(|e| format!("operations.json: {e}"))?;
    let schemas: Map<String, Value> =
        serde_json::from_str(SCHEMAS).map_err(|e| format!("schemas.json: {e}"))?;
    let keys: Vec<&str> = ROUTES.iter().chain(EE_ROUTES.iter()).copied().collect();
    for k in ops.keys() {
        if !keys.contains(&k.as_str()) {
            return Err(format!("{k} is described but is not in the route table"));
        }
    }
    let mut paths: Map<String, Value> = Map::new();
    let mut tags: Vec<String> = Vec::new();
    for key in &keys {
        let spec = ops
            .get(*key)
            .ok_or_else(|| format!("{key} is in the route table but has no description"))?;
        let (method, path) = key
            .split_once(' ')
            .ok_or_else(|| format!("{key}: a route key is METHOD /path"))?;
        let op = operation(key, spec).map_err(|e| format!("{key}: {e}"))?;
        if let Some(t) = op["tags"][0].as_str()
            && !tags.iter().any(|x| x == t)
        {
            tags.push(t.to_owned());
        }
        let entry = paths
            .entry(path.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(m) = entry {
            m.insert(method.to_lowercase(), op);
        }
    }
    tags.sort();
    let mut responses = Map::new();
    for (code, name, text) in ERRORS {
        let mut res = json!({
            "description": text,
            "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}
        });
        if code == 429 {
            res["headers"] = json!({"Retry-After": {"description": "Seconds to wait.", "schema": {"type": "integer"}}});
        }
        responses.insert(name.to_owned(), res);
    }
    let doc = json!({
        "openapi": "3.1.0",
        "info": {
            "title": "BFM HTTP API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": INFO,
            "license": {"name": "MIT"}
        },
        "servers": [{"url": "http://127.0.0.1:8787", "description": "A local server"}],
        "security": [{}, {"bearerAuth": []}],
        "tags": tags.iter().map(|t| json!({"name": t})).collect::<Vec<_>>(),
        "paths": Value::Object(paths),
        "components": {
            "securitySchemes": {"bearerAuth": {"type": "http", "scheme": "bearer"}},
            "parameters": {"Namespace": {
                "name": "namespace", "in": "query", "required": false,
                "description": "The namespace to act in. Defaults to the server's default namespace.",
                "schema": {"type": "string"}
            }},
            "responses": Value::Object(responses),
            "schemas": Value::Object(schemas.clone())
        }
    });
    let mut found = Vec::new();
    refs(&doc, &mut found);
    for r in found {
        let ok = r
            .strip_prefix("#/components/schemas/")
            .is_some_and(|n| schemas.contains_key(n))
            || r.strip_prefix("#/components/responses/")
                .is_some_and(|n| doc["components"]["responses"].get(n).is_some())
            || r.strip_prefix("#/components/parameters/")
                .is_some_and(|n| doc["components"]["parameters"].get(n).is_some());
        if !ok {
            return Err(format!("{r} names nothing"));
        }
    }
    Ok(doc)
}

/// The committed form: two-space JSON and a trailing newline.
///
/// # Errors
/// As [`document`].
pub fn render() -> Result<String, String> {
    let doc = document()?;
    let mut text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Value {
        document().unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn every_route_has_a_description_and_every_description_a_route() {
        let d = doc();
        let paths = d["paths"].as_object().unwrap_or_else(|| panic!("paths"));
        let n: usize = paths
            .values()
            .filter_map(Value::as_object)
            .map(Map::len)
            .sum();
        assert_eq!(n, ROUTES.len() + EE_ROUTES.len());
    }

    #[test]
    fn the_committed_file_is_what_the_route_table_generates() {
        let fresh = render().unwrap_or_else(|e| panic!("{e}"));
        assert!(
            COMMITTED == fresh,
            "docs/openapi.json is stale: run `bfm openapi --write docs/openapi.json`"
        );
    }

    #[test]
    fn enterprise_routes_are_marked_and_the_others_are_not() {
        let d = doc();
        for key in ROUTES {
            let (m, p) = key.split_once(' ').unwrap_or_else(|| panic!("{key}"));
            assert!(
                d["paths"][p][m.to_lowercase()].get("x-edition").is_none(),
                "{key}"
            );
        }
        for key in EE_ROUTES {
            let (m, p) = key.split_once(' ').unwrap_or_else(|| panic!("{key}"));
            assert_eq!(d["paths"][p][m.to_lowercase()]["x-edition"], "ee", "{key}");
        }
    }

    #[test]
    fn the_error_codes_match_what_the_server_emits() {
        let d = doc();
        let listed: Vec<&str> = d["components"]["schemas"]["Error"]["properties"]["error"]["properties"]["code"]["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("enum"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for status in [400, 401, 403, 404, 409, 413, 429, 503, 500] {
            let code = crate::seam::code_of(status);
            assert!(listed.contains(&code), "{code}");
        }
        for code in [
            crate::seam::CURSOR_INVALID,
            crate::seam::NOT_AVAILABLE_ON_EDITION,
        ] {
            assert!(listed.contains(&code), "{code}");
        }
    }
}
