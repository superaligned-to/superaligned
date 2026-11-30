use bfm_engine::core::compat::Env;
use bfm_engine::service::config::parse_config;
use bfm_engine::service::embeddings::{EmbeddingError, EmbeddingSpace};
use bfm_engine::service::http::TransportFuture;
use serde_json::Value;

use super::*;

struct Emb(Result<Vec<f64>, EmbeddingError>);

impl Embeddings for Emb {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Err(EmbeddingError::rejected("unused"))
    }

    fn embed<'a>(
        &'a self,
        _texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        let r = self.0.clone().map(|v| vec![v]);
        Box::pin(async move { r })
    }
}

fn cfg(extra: &str) -> Config {
    let raw = format!(
        "data_dir = \"/tmp/nm-verify-none\"\nembedding_driver = \"openai-compatible\"\nembedding_model = \"e1\"\n{extra}"
    );
    let v = bfm_engine::core::toml_json::parse(&raw).unwrap_or(Value::Null);
    match parse_config(&v, &Env::new(), "/home/x") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    }
}

fn kind(r: &Outcome) -> Kind {
    match r {
        Outcome::Failed { kind, .. } => *kind,
        o => panic!("{o:?}"),
    }
}

#[tokio::test]
async fn a_vector_of_the_configured_width_is_verified() {
    let c = cfg("embedding_dimensions = 4\n");
    let r = run(&c, Some(&Emb(Ok(vec![0.1; 4])))).await;
    assert_eq!(r, Outcome::Verified("4 dimensions".to_owned()));
    assert_eq!(line(&c, &r), "embeddings e1: verified (4 dimensions)");
}

#[tokio::test]
async fn a_dimension_mismatch_is_incompatible() {
    let c = cfg("embedding_dimensions = 1536\n");
    let r = run(&c, Some(&Emb(Ok(vec![0.1; 768])))).await;
    assert_eq!(kind(&r), Kind::Incompatible);
    let Outcome::Failed { detail, .. } = r else {
        panic!("not failed");
    };
    assert!(
        detail.contains("768") && detail.contains("1536"),
        "{detail}"
    );
}

#[tokio::test]
async fn failures_are_classified() {
    let c = cfg("");
    let status = |s: u16| {
        let mut e = EmbeddingError::rejected("refused");
        e.status = Some(s);
        e
    };
    let cases = [
        (status(401), Kind::Credentials),
        (status(404), Kind::Config),
        (status(429), Kind::Throttled),
        (status(503), Kind::Unavailable),
        (
            EmbeddingError::unreachable("connection refused", "os error 61"),
            Kind::Unavailable,
        ),
        (
            EmbeddingError::rejected("HTTP 401: invalid api key"),
            Kind::Credentials,
        ),
        (
            EmbeddingError::rejected("the model `x` does not exist"),
            Kind::Config,
        ),
        (EmbeddingError::malformed("bad body"), Kind::Incompatible),
    ];
    for (e, want) in cases {
        let msg = e.message.clone();
        assert_eq!(kind(&run(&c, Some(&Emb(Err(e)))).await), want, "{msg}");
    }
    assert_eq!(kind(&run(&c, None).await), Kind::Config);
}

#[tokio::test]
async fn a_token_in_a_provider_error_never_reaches_the_output() {
    let token = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
    let c = cfg("");
    let e = EmbeddingError::rejected(format!("HTTP 401: bad key {token}"));
    let text = line(&c, &run(&c, Some(&Emb(Err(e)))).await);
    assert!(!text.contains(token), "{text}");
    assert!(text.contains("failed (credentials)"), "{text}");
}

#[test]
fn the_disclosure_names_destination_and_billing() {
    let c = cfg("embedding_base_url = \"https://api.openai.com/v1\"\nembedding_api_key = \"k\"\n");
    assert_eq!(
        disclose(&c),
        "embeddings e1: 1 call to remote (api.openai.com), billing: API key"
    );
    let c = cfg("embedding_base_url = \"http://127.0.0.1:11434/v1\"\n");
    assert_eq!(
        disclose(&c),
        "embeddings e1: 1 call to local (127.0.0.1), billing: none"
    );
}

#[test]
fn an_unverified_route_reads_configured_not_verified() {
    assert_eq!(
        line(&cfg(""), &Outcome::Skipped),
        "embeddings e1: configured, not verified (run bfm doctor --verify)"
    );
}
