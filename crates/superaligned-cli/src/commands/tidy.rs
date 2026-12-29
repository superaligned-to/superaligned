use serde_json::{Value, json};

use crate::args::{last_of, parse_mixed, without};
use crate::result::CommandResult;
use crate::sys::Sys;

use super::consolidate::{format_consolidate, run_consolidate};
use super::gc;
use super::init_wizard::{confirmed, is_interactive};
use super::memory::resolve_graph;
use super::playbooks::{format_duplicates, run_duplicates, run_merge};
use super::tool::{HELP, JSON_OUT};

const DRY_RUN: &str = "--dry-run";
const MERGE: &str = "--merge";
const YES: &str = "--yes";
const LEFTOVERS: [&str; 6] = [
    "orphan_turns_pruned",
    "co_occurs_edges_removed",
    "duplicate_nodes_merged",
    "prefixed_nodes_normalized",
    "memories_promoted",
    "empty_memories_closed",
];

fn json_of(res: CommandResult) -> Result<Value, CommandResult> {
    if res.exit_code != 0 {
        return Err(res);
    }
    serde_json::from_str(&res.out.join("\n"))
        .map_err(|e| CommandResult::fail(vec![format!("the server sent no valid JSON: {e}")]))
}

fn cleanup_count(gc: &Value) -> u64 {
    LEFTOVERS
        .iter()
        .filter_map(|k| gc.get(k).and_then(Value::as_u64))
        .sum()
}

fn pairs(duplicates: &Value) -> Vec<[(String, String); 2]> {
    let list = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut out = Vec::new();
    for group in list(duplicates, "groups") {
        let books: Vec<(String, String)> = list(&group, "playbooks")
            .iter()
            .map(|p| (text(p, "id"), text(p, "name")))
            .collect();
        let keep_id = text(&group, "keepId");
        let Some(keep) = books.iter().find(|(id, _)| *id == keep_id) else {
            continue;
        };
        for dup in books.iter().filter(|(id, _)| *id != keep_id) {
            out.push([keep.clone(), dup.clone()]);
        }
    }
    out
}

pub async fn run(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let asks = is_interactive(&sys.env).then_some(confirmed as fn(&str) -> bool);
    run_with(rest, explicit_config, sys, asks).await
}

async fn run_with(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
    ask: Option<impl Fn(&str) -> bool>,
) -> CommandResult {
    let hint = || "see superaligned tidy --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--graph", "--limit", "--url"],
        &[DRY_RUN, MERGE, YES, JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let has = |name: &str| flags.iter().any(|(k, _)| k == name);
    if has(HELP) {
        return CommandResult::ok(crate::help::for_topic("tidy"));
    }
    if has(MERGE) {
        if has(DRY_RUN) {
            return CommandResult::fail(vec!["--merge has no dry run".to_owned(), hint()]);
        }
        let args = without(&without(rest, MERGE), YES);
        return run_merge(&args, explicit_config, sys).await;
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned tidy takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let args_with = |extra: &[&str]| {
        let mut args = vec!["--graph".to_owned(), graph.clone(), JSON_OUT.to_owned()];
        if let Some(url) = last_of(&flags, "--url") {
            args.extend(["--url".to_owned(), url.to_owned()]);
        }
        args.extend(extra.iter().map(|a| (*a).to_owned()));
        args
    };
    let dry_run = has(DRY_RUN);
    let want_json = has(JSON_OUT);
    let ask = ask.filter(|_| !dry_run && !want_json && !has(YES));

    let mut pass = Vec::new();
    if dry_run {
        pass.push(DRY_RUN);
    }
    if let Some(limit) = last_of(&flags, "--limit") {
        pass.extend(["--limit", limit]);
    }
    let memories = match json_of(run_consolidate(&args_with(&pass), explicit_config, sys).await) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let mut out = format_consolidate(&memories, &graph);

    let mut leftovers = match json_of(gc::run(&args_with(&[DRY_RUN]), explicit_config, sys).await) {
        Ok(v) => v,
        Err(res) => return CommandResult { out, ..res },
    };
    let count = cleanup_count(&leftovers);
    let cleans = !dry_run
        && count > 0
        && (has(YES)
            || ask.as_ref().is_some_and(|ask| {
                ask(&format!("Clean up {count} leftovers in {graph} for good?"))
            }));
    if cleans {
        leftovers = match json_of(gc::run(&args_with(&[]), explicit_config, sys).await) {
            Ok(v) => v,
            Err(res) => return CommandResult { out, ..res },
        };
    }
    out.extend(gc::format_gc(&leftovers.to_string(), &graph));
    if count > 0 && !cleans && !dry_run {
        out.push("  nothing was erased; add --yes to clean this up for good".to_owned());
    }

    let playbooks = match json_of(run_duplicates(&args_with(&[]), explicit_config, sys).await) {
        Ok(v) => v,
        Err(res) => return CommandResult { out, ..res },
    };
    let mut merged = Vec::new();
    if let Some(ask) = &ask {
        for [(keep, keep_name), (dup, dup_name)] in pairs(&playbooks) {
            if !ask(&format!(
                "Merge playbook \"{dup_name}\" into \"{keep_name}\"?"
            )) {
                continue;
            }
            let res = run_merge(&args_with(&[&keep, &dup]), explicit_config, sys).await;
            if res.exit_code != 0 {
                return CommandResult { out, ..res };
            }
            merged.push(format!("merged playbook {dup} into {keep}"));
        }
    }
    if merged.is_empty() && playbooks.get("enabled") != Some(&Value::Bool(false)) {
        out.extend(format_duplicates(&graph, &playbooks));
    }
    out.extend(merged);
    if want_json {
        let doc = json!({
            "graph": graph,
            "dry_run": dry_run,
            "memories": memories,
            "leftovers": leftovers,
            "playbooks": playbooks,
        });
        out = vec![serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())];
    }
    CommandResult::ok(out)
}

#[cfg(test)]
mod tests {
    use superaligned_engine::core::compat::Env;

    use super::*;
    use crate::args::strs;
    use crate::commands::test_http::{Stub, serve};

    fn sys() -> Sys {
        let dir = std::env::temp_dir().join(format!("sa-tidy-{}", uuid::Uuid::new_v4()));
        let home = dir.to_string_lossy().into_owned();
        Sys {
            home: home.clone(),
            cwd: home,
            env: Env::new(),
        }
    }

    async fn server() -> Stub {
        serve(|req| {
            let doc = if req.contains("/consolidate") {
                json!({"graph": "default", "promoted": 1})
            } else if req.contains("/playbooks/duplicates") {
                json!({"enabled": true, "threshold": 0.5, "groups": [{
                    "score": 0.8,
                    "keepId": "pb_1",
                    "playbooks": [
                        {"id": "pb_1", "name": "Deploy"},
                        {"id": "pb_2", "name": "Deploy again"}
                    ]
                }]})
            } else if req.contains("/playbooks/pb_1/merge") {
                json!({"ok": true, "merged": "pb_2", "playbook": {"id": "pb_1"}})
            } else {
                let dry_run = req.contains("\"dry_run\":true");
                let text =
                    json!({"graph": "default", "dry_run": dry_run, "orphan_turns_pruned": 3})
                        .to_string();
                json!({"jsonrpc": "2.0", "id": 1, "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": false
                }})
            };
            (200, doc.to_string())
        })
        .await
    }

    fn sent(stub: &Stub, part: &str) -> usize {
        stub.reqs
            .lock()
            .map(|reqs| reqs.iter().filter(|r| r.contains(part)).count())
            .unwrap_or(0)
    }

    async fn tidy(stub: &Stub, args: &[&str], answer: Option<bool>) -> CommandResult {
        let mut argv = strs(args);
        argv.extend(["--url".to_owned(), stub.url.clone()]);
        run_with(&argv, None, &sys(), answer.map(|yes| move |_: &str| yes)).await
    }

    #[tokio::test]
    async fn without_a_terminal_nothing_is_erased_or_merged() {
        let stub = server().await;
        let res = tidy(&stub, &[], None).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert_eq!(sent(&stub, "\"dry_run\":true"), 1);
        assert_eq!(sent(&stub, "graph_gc"), 1);
        assert_eq!(sent(&stub, "/merge"), 0);
        let out = res.out.join("\n");
        assert!(out.contains("add --yes"), "{out}");
        assert!(out.contains("tidy --merge pb_1 pb_2"), "{out}");
    }

    #[tokio::test]
    async fn yes_erases_leftovers_and_still_merges_nothing() {
        let stub = server().await;
        let res = tidy(&stub, &["--yes"], Some(true)).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert_eq!(sent(&stub, "graph_gc"), 2);
        assert_eq!(sent(&stub, "/merge"), 0);
    }

    #[tokio::test]
    async fn a_question_decides_about_leftovers_and_playbooks() {
        for (answer, gc_calls, merges) in [(true, 2, 1), (false, 1, 0)] {
            let stub = server().await;
            let res = tidy(&stub, &[], Some(answer)).await;
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
            assert_eq!(sent(&stub, "graph_gc"), gc_calls);
            assert_eq!(sent(&stub, "/playbooks/pb_1/merge"), merges);
        }
    }

    #[tokio::test]
    async fn a_dry_run_changes_nothing_even_with_yes() {
        let stub = server().await;
        let res = tidy(&stub, &["--dry-run", "--yes", "--json"], Some(true)).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert_eq!(sent(&stub, "graph_gc"), 1);
        assert_eq!(sent(&stub, "\"dry_run\":true"), 1);
        assert_eq!(sent(&stub, "\"dryRun\":true"), 1);
        assert_eq!(sent(&stub, "/merge"), 0);
        let doc: Value = serde_json::from_str(&res.out.join("\n")).unwrap_or_default();
        assert_eq!(doc["dry_run"], json!(true));
        assert_eq!(doc["leftovers"]["orphan_turns_pruned"], json!(3));
    }

    #[tokio::test]
    async fn merge_joins_the_named_pair_only() {
        let stub = server().await;
        let res = tidy(&stub, &["--merge", "pb_1", "pb_2"], None).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert_eq!(sent(&stub, "/playbooks/pb_1/merge"), 1);
        assert_eq!(sent(&stub, "graph_gc"), 0);
        assert_eq!(sent(&stub, "/consolidate"), 0);
    }
}
