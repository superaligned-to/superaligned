use memory_core::js_json::JsonValue;
use memory_core::js_text::{is_js_whitespace, js_trim};

use super::eff::{n, obj, s};
use crate::embeddings::Embeddings;
use crate::llm::{CompleteRequest, LlmClient, Tier, user_message};

const TEST_TIMEOUT_MS: u64 = 20_000;
const TEST_PROMPT: &str = "Reply with the single word: ok";
const TEST_TEXT: &str = "memory connection test";
const DETAIL_LIMIT: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionTarget {
    Provider,
    Embeddings,
    All,
}

pub struct ConnectionTestDeps<'a> {
    pub client: &'a LlmClient,
    pub embeddings: Option<&'a dyn Embeddings>,
    pub provider: String,
    pub model_fast: String,
    pub model_deep: String,
    pub now_ms: &'a (dyn Fn() -> f64 + Sync),
}

fn clipped(text: &str) -> String {
    let mut collapsed = String::new();
    let mut gap = false;
    for ch in js_trim(text).chars() {
        if is_js_whitespace(ch) {
            gap = true;
            continue;
        }
        if gap && !collapsed.is_empty() {
            collapsed.push(' ');
        }
        gap = false;
        collapsed.push(ch);
    }
    let units: usize = collapsed.chars().map(char::len_utf16).sum();
    if units <= DETAIL_LIMIT {
        return collapsed;
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in collapsed.chars() {
        used += ch.len_utf16();
        if used > DETAIL_LIMIT - 1 {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn check(
    target: &str,
    name: String,
    ok: bool,
    skipped: bool,
    detail: String,
    latency: Option<f64>,
) -> JsonValue {
    let mut f = vec![
        ("target", s(target)),
        ("name", s(name)),
        ("ok", JsonValue::Bool(ok)),
        ("skipped", JsonValue::Bool(skipped)),
        ("detail", s(detail)),
    ];
    if let Some(l) = latency {
        f.push(("latencyMs", n(l)));
    }
    obj(f)
}

async fn provider_check(deps: &ConnectionTestDeps<'_>, tier: Tier, model: &str) -> JsonValue {
    let label = if tier == Tier::Fast { "fast" } else { "deep" };
    let name = format!("{} · {model} ({label})", deps.provider);
    let started = (deps.now_ms)();
    let req = CompleteRequest {
        tier,
        messages: vec![user_message(TEST_PROMPT)],
        timeout_ms: Some(TEST_TIMEOUT_MS),
        signal: None,
    };
    match deps.client.complete(&req).await {
        Ok(res) => {
            let latency = (deps.now_ms)() - started;
            let reply = clipped(&res.content);
            let detail = if reply.is_empty() {
                format!("answered in {} ms", fmt_num(latency))
            } else {
                format!("replied “{reply}” in {} ms", fmt_num(latency))
            };
            check("provider", name, true, false, detail, Some(latency))
        }
        Err(err) => check(
            "provider",
            name,
            false,
            false,
            clipped(&err.message),
            Some((deps.now_ms)() - started),
        ),
    }
}

fn fmt_num(v: f64) -> String {
    JsonValue::Number(v).to_display_string()
}

async fn embeddings_check(deps: &ConnectionTestDeps<'_>) -> JsonValue {
    let Some(emb) = deps.embeddings else {
        return check(
            "embeddings",
            "embeddings".to_owned(),
            false,
            true,
            "no embedding endpoint is configured; recall runs without vector search".to_owned(),
            None,
        );
    };
    let space = emb
        .space()
        .map_or_else(|_| "embedding endpoint".to_owned(), |sp| sp.id);
    let started = (deps.now_ms)();
    let texts = [TEST_TEXT.to_owned()];
    match emb
        .embed(&texts, crate::embeddings::EmbedOpts::default())
        .await
    {
        Ok(vectors) => {
            let latency = (deps.now_ms)() - started;
            let width = vectors.first().map_or(0, Vec::len);
            check(
                "embeddings",
                space,
                true,
                false,
                format!("embedded {width} dimensions in {} ms", fmt_num(latency)),
                Some(latency),
            )
        }
        Err(err) => check(
            "embeddings",
            space,
            false,
            false,
            clipped(&err.message),
            Some((deps.now_ms)() - started),
        ),
    }
}

pub async fn test_connections(
    deps: &ConnectionTestDeps<'_>,
    target: ConnectionTarget,
) -> JsonValue {
    let mut checks: Vec<JsonValue> = Vec::new();
    if matches!(target, ConnectionTarget::Provider | ConnectionTarget::All) {
        checks.push(provider_check(deps, Tier::Fast, &deps.model_fast).await);
        if deps.model_deep != deps.model_fast {
            checks.push(provider_check(deps, Tier::Deep, &deps.model_deep).await);
        }
    }
    if matches!(target, ConnectionTarget::Embeddings | ConnectionTarget::All) {
        checks.push(embeddings_check(deps).await);
    }
    let ok = checks.iter().all(|c| {
        c.get("ok").and_then(JsonValue::as_bool) == Some(true)
            || c.get("skipped").and_then(JsonValue::as_bool) == Some(true)
    });
    obj(vec![
        ("ok", JsonValue::Bool(ok)),
        ("checks", JsonValue::Array(checks)),
    ])
}
