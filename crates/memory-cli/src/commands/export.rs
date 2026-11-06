use memory_core::js_json::JsonValue;
use memory_core::temporal::{is_indexable, iso_instant, parse_instant};
use memory_service::config::Config;
use memory_service::correction_ledger::read_corrections;
use memory_service::ingest_journal::read_journal;
use memory_service::recall_feedback::read_recall_feedback;
use memory_service::recall_journal::read_recall_journal;
use memory_service::rule_proposals::read_rule_proposals;
use memory_store::filesystem::FsStorage;
use memory_store::port::StorageLike;
use std::path::Path;

use super::store_write::{now_iso, obj, str_val};
use crate::args::{last_of, parse_long};
use crate::backend::{Backend, Storage};
use crate::result::CommandResult;

pub const EXPORT_STREAMS: [&str; 6] = [
    "memories",
    "ingest-journal",
    "recall-journal",
    "feedback",
    "proposals",
    "corrections",
];

pub const EXPORT_FORMAT_VERSION: u32 = 1;

const STREAM_FLAGS: [(&str, &str); 6] = [
    ("--memories", "memories"),
    ("--ingest-journal", "ingest-journal"),
    ("--recall-journal", "recall-journal"),
    ("--feedback", "feedback"),
    ("--proposals", "proposals"),
    ("--corrections", "corrections"),
];

pub const EXPORT_USAGE: &str = "usage: memory export [--namespace <ns>] [--since <iso>] [--until <iso>] [--memories] [--ingest-journal] [--recall-journal] [--feedback] [--proposals] [--corrections] [--out <file>]\n       memory export --format markdown --out <dir> [--namespace <ns>] [--since <iso>] [--until <iso>]";

fn bad(msg: String) -> CommandResult {
    CommandResult::fail(vec![msg, EXPORT_USAGE.to_owned()])
}

#[derive(Clone, Copy)]
struct Bounds {
    since: Option<f64>,
    until: Option<f64>,
}

fn in_window(at: &str, b: Bounds) -> bool {
    if b.since.is_none() && b.until.is_none() {
        return true;
    }
    let Some(t) = parse_instant(at) else {
        return false;
    };
    !(b.since.is_some_and(|s| t < s) || b.until.is_some_and(|u| t > u))
}

fn json_of<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

async fn read_stream<S: StorageLike>(
    stream: &str,
    cfg: &Config,
    storage: &S,
    ns: &str,
    b: Bounds,
) -> Result<Vec<String>, String> {
    let dir = Path::new(&cfg.data_dir);
    let e = |x: memory_store::port::StoreError| x.to_string();
    Ok(match stream {
        "memories" => storage
            .read_all_memories(Some(ns))
            .await
            .map_err(e)?
            .iter()
            .filter(|f| {
                in_window(
                    f.frontmatter
                        .get("updated")
                        .and_then(JsonValue::as_str)
                        .unwrap_or(""),
                    b,
                )
            })
            .map(|f| {
                let mut m: Vec<(String, JsonValue)> = f
                    .frontmatter
                    .entries()
                    .filter(|(k, _)| *k != "current" && *k != "content")
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect();
                m.push((
                    "current".to_owned(),
                    JsonValue::Bool(is_indexable(&f.frontmatter)),
                ));
                m.push(("content".to_owned(), str_val(&f.content)));
                JsonValue::Object(m).to_json_string()
            })
            .collect(),
        "ingest-journal" => {
            let mut entries = read_journal(dir, ns, usize::MAX).await.map_err(e)?;
            entries.reverse();
            entries
                .into_iter()
                .filter(|x| in_window(&x.at, b))
                .map(|x| json_of(&x))
                .collect()
        }
        "recall-journal" => {
            let mut entries = read_recall_journal(dir, ns).await.map_err(e)?;
            entries.reverse();
            entries
                .into_iter()
                .filter(|x| in_window(&x.at, b))
                .map(|x| json_of(&x))
                .collect()
        }
        "feedback" => read_recall_feedback(dir)
            .await
            .map_err(e)?
            .into_iter()
            .filter(|x| x.namespace == ns && in_window(&x.at, b))
            .map(|x| json_of(&x))
            .collect(),
        "proposals" => read_rule_proposals(dir)
            .await
            .map_err(e)?
            .into_iter()
            .filter(|x| x.namespace == ns && in_window(&x.at, b))
            .map(|x| json_of(&x))
            .collect(),
        _ => read_corrections(dir)
            .await
            .map_err(e)?
            .into_iter()
            .filter(|x| x.namespace == ns && in_window(&x.at, b))
            .map(|x| json_of(&x))
            .collect(),
    })
}

fn ns_arr(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| str_val(s)).collect())
}

pub async fn run_export_with<S: StorageLike>(
    cfg: &Config,
    argv: &[String],
    storage: &S,
) -> CommandResult {
    let valued = vec![
        "--namespace",
        "--since",
        "--until",
        "--out",
        "--config",
        "--format",
    ];
    let bare: Vec<&str> = STREAM_FLAGS.iter().map(|(f, _)| *f).collect();
    let parsed = match parse_long(argv, &valued, &bare) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let mut streams: Vec<String> = Vec::new();
    for (k, _) in &parsed {
        if let Some((_, s)) = STREAM_FLAGS.iter().find(|(f, _)| f == k)
            && !streams.iter().any(|x| x == s)
        {
            streams.push((*s).to_owned());
        }
    }
    let bound = |name: &str, key: &str| -> Result<Option<f64>, String> {
        match last_of(&parsed, name) {
            None => Ok(None),
            Some(raw) => parse_instant(raw)
                .map(Some)
                .ok_or_else(|| format!("--{key} takes an ISO timestamp")),
        }
    };
    let (since, until) = match (bound("--since", "since"), bound("--until", "until")) {
        (Ok(s), Ok(u)) => (s, u),
        (Err(e), _) | (_, Err(e)) => return bad(e),
    };
    if let (Some(s), Some(u)) = (since, until)
        && u < s
    {
        return bad("--until is before --since".to_owned());
    }
    let b = Bounds { since, until };
    match last_of(&parsed, "--format") {
        None | Some("jsonl") => {}
        Some("markdown") => {
            if !streams.iter().all(|s| s == "memories") {
                return bad("--format markdown writes memories only".to_owned());
            }
            let Some(out) = last_of(&parsed, "--out") else {
                return bad("--format markdown needs --out <dir>".to_owned());
            };
            return export_markdown(storage, last_of(&parsed, "--namespace"), b, out).await;
        }
        Some(f) => return bad(format!("unknown --format {f}; use jsonl or markdown")),
    }
    let ns = last_of(&parsed, "--namespace")
        .unwrap_or(&cfg.default_namespace)
        .to_owned();
    if streams.is_empty() {
        streams.push("memories".to_owned());
    }
    let at = now_iso();
    let mut records: Vec<Vec<String>> = Vec::new();
    for s in &streams {
        match read_stream(s, cfg, storage, &ns, b).await {
            Ok(r) => records.push(r),
            Err(e) => return CommandResult::fail(vec![format!("export failed reading {s}: {e}")]),
        }
    }
    let mut counts: Vec<(String, JsonValue)> = Vec::new();
    let mut total = 0usize;
    for (s, r) in streams.iter().zip(&records) {
        counts.push((s.clone(), JsonValue::Number(r.len() as f64)));
        total += r.len();
    }
    let iso = |v: Option<f64>| {
        v.and_then(iso_instant)
            .map_or(JsonValue::Null, |s| str_val(&s))
    };
    let header = obj(vec![
        ("type", str_val("export-header")),
        ("tool", str_val("memory")),
        (
            "version",
            JsonValue::Number(f64::from(EXPORT_FORMAT_VERSION)),
        ),
        ("at", str_val(&at)),
        ("namespace", str_val(&ns)),
        ("streams", ns_arr(&streams)),
        (
            "window",
            obj(vec![("since", iso(since)), ("until", iso(until))]),
        ),
        (
            "coverage",
            obj(vec![
                ("records", JsonValue::Number(total as f64)),
                ("streams", JsonValue::Object(counts)),
                (
                    "note",
                    str_val("expired lines and purged records are absent"),
                ),
            ]),
        ),
    ]);
    let mut lines = vec![header.to_json_string()];
    for r in records {
        lines.extend(r);
    }
    let Some(out) = last_of(&parsed, "--out") else {
        return CommandResult::ok(lines);
    };
    let tmp = format!("{out}.{}.tmp", uuid::Uuid::new_v4());
    let body = format!("{}\n", lines.join("\n"));
    match write_private(&tmp, &body).and_then(|()| std::fs::rename(&tmp, out)) {
        Ok(()) => CommandResult::ok(Vec::new()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            CommandResult::fail(vec![format!("could not write {out}: {e}")])
        }
    }
}

/// Writes each memory through the filesystem driver, so the tree is the one
/// that driver keeps: `<ns>/memories/<date>/<id>.md`.
async fn export_markdown<S: StorageLike>(
    storage: &S,
    ns: Option<&str>,
    b: Bounds,
    out: &str,
) -> CommandResult {
    let dir = Path::new(out);
    if std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()) {
        return CommandResult::fail(vec![format!(
            "{out} is not empty; export into a new directory"
        )]);
    }
    let files = match storage.read_all_memories(ns).await {
        Ok(f) => f,
        Err(e) => return CommandResult::fail(vec![format!("export failed reading memories: {e}")]),
    };
    let kept: Vec<_> = files
        .into_iter()
        .filter(|f| {
            in_window(
                f.frontmatter
                    .get("updated")
                    .and_then(JsonValue::as_str)
                    .unwrap_or(""),
                b,
            )
        })
        .collect();
    let count = kept.len();
    let namespace_count = kept
        .iter()
        .map(|f| {
            f.frontmatter
                .get("namespace")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
        })
        .collect::<std::collections::HashSet<_>>()
        .len();
    let fs = FsStorage::new(dir);
    for f in kept {
        let w = memory_core::types::MemoryWrite {
            frontmatter: f.frontmatter,
            content: f.content,
        };
        if let Err(e) = fs.write_memory(w).await {
            return CommandResult::fail(vec![format!("could not write into {out}: {e}")]);
        }
    }
    CommandResult::ok(vec![format!(
        "wrote {} memories in {} namespace(s) to {out}",
        count, namespace_count
    )])
}

fn write_private(path: &str, body: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(body.as_bytes())
}

pub async fn run_export(cfg: &Config, argv: &[String], backend: Option<&Backend>) -> CommandResult {
    match backend.map(|b| &b.storage) {
        Some(Storage::Pg(s)) => run_export_with(cfg, argv, s).await,
        Some(Storage::Fs(s)) => run_export_with(cfg, argv, s).await,
        Some(Storage::Sqlite(s)) => run_export_with(cfg, argv, s).await,
        None => run_export_with(cfg, argv, &FsStorage::new(Path::new(&cfg.data_dir))).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};

    fn tree(root: &Path, acc: &mut Vec<(String, Vec<u8>)>, dir: &Path) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                tree(root, acc, &p);
            } else if let Ok(rel) = p.strip_prefix(root) {
                acc.push((
                    rel.to_string_lossy().into_owned(),
                    std::fs::read(&p).unwrap_or_default(),
                ));
            }
        }
    }

    fn files(root: &Path, sub: &str) -> Vec<(String, Vec<u8>)> {
        let mut acc = Vec::new();
        tree(root, &mut acc, &root.join(sub));
        acc.sort();
        acc
    }

    #[tokio::test]
    async fn export_markdown_reproduces_the_files_driver_tree() {
        let root = std::env::temp_dir().join(format!("nm-export-md-{}", uuid::Uuid::new_v4()));
        let (data, out) = (root.join("data"), root.join("out"));
        let s = FsStorage::new(&data);
        for (id, ns, day) in [
            ("a1", "team", "01"),
            ("a2", "team", "02"),
            ("b1", "ops", "03"),
        ] {
            let at = format!("2026-03-{day}T00:00:00.000Z");
            let fm = MemoryFrontmatter::new(id, MemoryCategory::Fact, &at, &at, "test", ns);
            let w = MemoryWrite {
                frontmatter: fm,
                content: format!("body of {id}"),
            };
            assert!(s.write_memory(w).await.is_ok());
        }
        let mut cfg = crate::commands::init_plan::schema_defaults();
        cfg.data_dir = data.to_string_lossy().into_owned();
        let o = out.to_string_lossy().into_owned();
        let argv: Vec<String> = ["--format", "markdown", "--out", &o]
            .iter()
            .map(|x| (*x).to_owned())
            .collect();
        let r = run_export_with(&cfg, &argv, &s).await;
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert_eq!(
            r.out,
            vec![format!("wrote 3 memories in 2 namespace(s) to {o}")]
        );
        for ns in ["team", "ops"] {
            let sub = format!("{ns}/memories");
            assert_eq!(files(&data, &sub), files(&out, &sub));
            assert!(!files(&out, &sub).is_empty());
        }
        let again = run_export_with(&cfg, &argv, &s).await;
        assert_eq!(again.exit_code, 1);
        let bad: Vec<String> = ["--format", "markdown", "--out", &o, "--recall-journal"]
            .iter()
            .map(|x| (*x).to_owned())
            .collect();
        assert_eq!(run_export_with(&cfg, &bad, &s).await.exit_code, 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
