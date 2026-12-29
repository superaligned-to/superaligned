use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;
use superaligned_migrate::{
    EndpointConfig, MigrateError, MigrateEvent, MigrateOptions, MigrationPlan, MigrationReport,
    RetryPolicy, default_checkpoint_dir, execute, find_latest_incomplete_checkpoint,
    load_checkpoint, plan, resume, validate_endpoint_url,
};

use crate::args::{has, parse_bool_value};
use crate::cloud::{self, Bearer};
use crate::commands::use_mode::{CloudSwitchOptions, local_base_url, switch_to_cloud};
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn migrate_usage() -> Vec<String> {
    crate::help::for_topic("migrate")
}

pub fn migrate_cloud_usage() -> Vec<String> {
    crate::help::for_topic("migrate cloud")
}

#[derive(Clone, Debug, Default)]
struct MigrateCloudArgs {
    dry_run: bool,
    graphs: Vec<String>,
    all: bool,
    include_candidates: bool,
    include_history: bool,
    scrub_pii: bool,
    resume: bool,
    resume_run_id: Option<String>,
    switch: bool,
    keep_local: bool,
    json_out: bool,
    ndjson_out: bool,
    cloud_url: Option<String>,
    cloud_token: Option<String>,
    local_url: Option<String>,
}

fn parse_migrate_cloud_args(argv: &[String]) -> Result<MigrateCloudArgs, String> {
    let mut args = MigrateCloudArgs {
        keep_local: true,
        ..MigrateCloudArgs::default()
    };
    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if !tok.starts_with("--") {
            return Err(format!("unexpected argument: {tok}"));
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        match name {
            "--dry-run" => {
                if eq.is_some() {
                    return Err("--dry-run takes no value".to_owned());
                }
                args.dry_run = true;
            }
            "--all" => {
                if eq.is_some() {
                    return Err("--all takes no value".to_owned());
                }
                args.all = true;
            }
            "--include-candidates" => {
                if eq.is_some() {
                    return Err("--include-candidates takes no value".to_owned());
                }
                args.include_candidates = true;
            }
            "--include-history" => {
                if eq.is_some() {
                    return Err("--include-history takes no value".to_owned());
                }
                args.include_history = true;
            }
            "--remove-personal-data" => {
                if eq.is_some() {
                    return Err("--remove-personal-data takes no value".to_owned());
                }
                args.scrub_pii = true;
            }
            "--switch" => {
                args.switch = match eq {
                    Some(idx) => parse_bool_value("--switch", &tok[idx + 1..])?,
                    None => true,
                };
            }
            "--no-switch" => {
                if eq.is_some() {
                    return Err("--no-switch takes no value".to_owned());
                }
                args.switch = false;
            }
            "--keep-local" => {
                args.keep_local = match eq {
                    Some(idx) => parse_bool_value("--keep-local", &tok[idx + 1..])?,
                    None => true,
                };
            }
            "--json" => {
                if eq.is_some() {
                    return Err("--json takes no value".to_owned());
                }
                args.json_out = true;
            }
            "--ndjson" => {
                if eq.is_some() {
                    return Err("--ndjson takes no value".to_owned());
                }
                args.ndjson_out = true;
            }
            "--resume" => {
                args.resume = true;
                match eq {
                    Some(idx) => {
                        let val = tok[idx + 1..].trim();
                        if val.is_empty() {
                            return Err("--resume= requires a run id".to_owned());
                        }
                        args.resume_run_id = Some(val.to_owned());
                    }
                    None => {
                        if let Some(next) = argv.get(i)
                            && !next.starts_with('-')
                        {
                            args.resume_run_id = Some(next.clone());
                            i += 1;
                        }
                    }
                }
            }
            "--graphs" | "--url" | "--token" | "--local-url" => {
                let val = match eq {
                    Some(idx) => Some(tok[idx + 1..].to_owned()),
                    None => match argv.get(i) {
                        Some(next) if !next.starts_with("--") => {
                            i += 1;
                            Some(next.clone())
                        }
                        _ => None,
                    },
                };
                let Some(v) = val.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
                    return Err(format!("{name} requires a value"));
                };
                match name {
                    "--graphs" => {
                        for item in v.split(',') {
                            let trimmed = item.trim();
                            if !trimmed.is_empty() && !args.graphs.iter().any(|g| g == trimmed) {
                                args.graphs.push(trimmed.to_owned());
                            }
                        }
                    }
                    "--url" => args.cloud_url = Some(v),
                    "--token" => args.cloud_token = Some(v),
                    "--local-url" => args.local_url = Some(v),
                    _ => {}
                }
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }

    if args.json_out && args.ndjson_out {
        return Err("cannot combine --json and --ndjson".to_owned());
    }
    if args.all && !args.graphs.is_empty() {
        return Err("cannot combine --all and --graphs".to_owned());
    }
    if !args.keep_local {
        return Err(
            "local database deletion is disabled; local data is always preserved".to_owned(),
        );
    }
    Ok(args)
}

fn resolve_local_token(sys: &Sys) -> Option<String> {
    sys.env
        .get("SUPERALIGNED_LOCAL_TOKEN")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(crate) async fn with_token<T>(
    bearer: &Bearer,
    run: impl AsyncFnMut(Option<String>) -> Result<T, MigrateError>,
) -> Result<T, MigrateError> {
    rerun_on_401(bearer, &Cell::new(true), run).await
}

async fn rerun_on_401<T>(
    bearer: &Bearer,
    may_rerun: &Cell<bool>,
    mut run: impl AsyncFnMut(Option<String>) -> Result<T, MigrateError>,
) -> Result<T, MigrateError> {
    let failed = |message| MigrateError::Unauthorized {
        status: 401,
        message,
    };
    let mut token = bearer.token(None).await.map_err(failed)?;
    loop {
        let res = run(token.clone()).await;
        let refused = matches!(res, Err(MigrateError::Unauthorized { status: 401, .. }));
        if !refused || !may_rerun.replace(false) {
            return res;
        }
        let next = bearer.token(token.as_deref()).await.map_err(failed)?;
        if next == token {
            return res;
        }
        token = next;
    }
}

async fn migrate_with_token(
    bearer: &Bearer,
    mut on_event: impl FnMut(MigrateEvent),
    mut run: impl AsyncFnMut(
        Option<String>,
        &mut dyn FnMut(MigrateEvent),
    ) -> Result<MigrationReport, MigrateError>,
) -> Result<MigrationReport, MigrateError> {
    let may_rerun = Cell::new(true);
    let mut track = |ev: MigrateEvent| {
        if matches!(
            ev,
            MigrateEvent::OntologySynced { .. }
                | MigrateEvent::BatchProgress { .. }
                | MigrateEvent::GraphVerified { .. }
        ) {
            may_rerun.set(true);
        }
        on_event(ev);
    };
    rerun_on_401(bearer, &may_rerun, async |token| {
        run(token, &mut track).await
    })
    .await
}

fn push_event(lines: &mut Vec<String>, ev: &MigrateEvent) {
    if !matches!(ev, MigrateEvent::Error { .. })
        && let Ok(line) = serde_json::to_string(ev)
    {
        lines.push(line);
    }
}

async fn execute_with_token(
    migration_plan: &mut MigrationPlan,
    bearer: &Bearer,
    checkpoint_dir: &Path,
    local_token: Option<String>,
    on_event: impl FnMut(MigrateEvent),
) -> Result<MigrationReport, MigrateError> {
    let mut started = false;
    migrate_with_token(bearer, on_event, async |token, on_event| {
        if started {
            return resume(
                checkpoint_dir,
                Some(&migration_plan.run_id),
                local_token.clone(),
                token,
                migration_plan.scrub_pii,
                migration_plan.retry_policy,
                None,
                on_event,
            )
            .await;
        }
        started = true;
        migration_plan.target.token = token;
        execute(migration_plan, None, on_event).await
    })
    .await
}

fn resolve_cloud_target(
    url_override: Option<&str>,
    token_override: Option<&str>,
    sys: &Sys,
) -> Result<(String, Bearer), MigrateError> {
    let saved = cloud::load(&sys.home);
    let raw_url = url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| saved.as_ref().map(cloud::CloudProfile::settled_url))
        .ok_or_else(|| MigrateError::InvalidArgument {
            message: "not signed in to Superaligned Cloud; run `superaligned login` or pass --url <cloud-url>".to_owned(),
        })?;
    let url = validate_endpoint_url(&raw_url)?;
    let bearer = match token_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(key) => Bearer::Key(key.to_owned()),
        None => cloud::bearer_for_url(&sys.home, &sys.env, &url),
    };
    Ok((url, bearer))
}

fn counted(types: &BTreeMap<String, usize>) -> String {
    types
        .iter()
        .map(|(name, n)| format!("{name} ({n})"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_dry_run_human(p: &MigrationPlan) -> Vec<String> {
    let mut out = vec![
        format!("migration plan ({}) [dry-run]", p.run_id),
        format!("source: {}", p.source.url),
        format!("target: {}", p.target.url),
        format!(
            "quotas: graphs {}/{} (+{} new), memories {}/{} (+{} new)",
            p.existing_cloud_graphs,
            p.graph_limit,
            p.total_new_graphs(),
            p.existing_cloud_memories,
            p.memory_limit,
            p.total_new_memories(),
        ),
    ];
    for g in &p.graphs {
        let s = &g.summary;
        let kind_tag = if s.is_custom_ontology {
            "custom-schema"
        } else if s.exists_on_cloud {
            "existing"
        } else {
            "new"
        };
        let alias = if s.local_graph == s.cloud_graph {
            s.local_graph.clone()
        } else {
            format!("{} -> {}", s.local_graph, s.cloud_graph)
        };
        out.push(format!(
            "  {alias} [{kind_tag}]: +{} entities ({} synced), +{} memories ({} synced), +{} edges ({} synced)",
            s.new_entities,
            s.already_on_cloud_entities,
            s.new_memories,
            s.already_on_cloud_memories,
            s.new_edges,
            s.already_on_cloud_edges,
        ));
        if !s.unknown_node_types.is_empty() {
            out.push(format!(
                "    warning: the cloud schema has no type {}; the migration stops when it reaches them",
                counted(&s.unknown_node_types)
            ));
        }
        if !s.unknown_edge_types.is_empty() {
            out.push(format!(
                "    warning: the cloud schema has no edge type {}; these edges are left out",
                counted(&s.unknown_edge_types)
            ));
        }
    }
    out.push("dry run: no changes were written to target".to_owned());
    out
}

fn format_report_human(
    report: &MigrationReport,
    switched: Option<(&str, &[String])>,
) -> Vec<String> {
    let mut out = vec![
        format!("migration complete ({})", report.run_id),
        format!("source: {}", report.source_url),
        format!("target: {}", report.target_url),
    ];
    for g in &report.graphs {
        let alias = if g.local_graph == g.cloud_graph {
            g.local_graph.clone()
        } else {
            format!("{} -> {}", g.local_graph, g.cloud_graph)
        };
        if g.is_custom_ontology {
            out.push(format!(
                "  {alias} [custom-schema]: imported={}",
                g.ontology_imported
            ));
        } else {
            out.push(format!(
                "  {alias}: entities +{} ({} dedup), memories +{} ({} dedup), edges +{} ({} dedup), verified {}/{} nodes/edges",
                g.stats.entities_created,
                g.stats.entities_deduplicated,
                g.stats.memories_created,
                g.stats.memories_deduplicated,
                g.stats.edges_created,
                g.stats.edges_deduplicated,
                g.stats.target_nodes_verified,
                g.stats.target_edges_verified,
            ));
        }
    }
    out.push(format!(
        "totals: {} graphs, +{} entities ({} dedup), +{} memories ({} dedup), +{} edges ({} dedup)",
        report.graphs.len(),
        report.entities_created,
        report.entities_deduplicated,
        report.memories_created,
        report.memories_deduplicated,
        report.edges_created,
        report.edges_deduplicated,
    ));
    if let Some(ref cp) = report.checkpoint_path {
        out.push(format!("checkpoint: {cp}"));
    }
    match switched {
        Some((url, reconnected)) => {
            out.push(format!("mode: cloud  {url}"));
            if !reconnected.is_empty() {
                out.push(format!("reconnected: {}", reconnected.join(", ")));
            }
        }
        None => {
            out.push(
                "local database preserved. Next: run `superaligned use cloud` (or pass --switch) to switch active mode."
                    .to_owned(),
            );
        }
    }
    out
}

fn fail_migrate(
    err: &MigrateError,
    run_id: Option<&str>,
    ndjson_out: bool,
    ndjson_lines: Vec<String>,
) -> CommandResult {
    if ndjson_out {
        let mut out = ndjson_lines;
        let ev = MigrateEvent::Error {
            code: err.code().to_owned(),
            message: err.to_string(),
            run_id: run_id.map(str::to_owned),
            resumable: err.is_resumable(),
        };
        if let Ok(line) = serde_json::to_string(&ev)
            && out.last().map(String::as_str) != Some(line.as_str())
        {
            out.push(line);
        }
        return CommandResult {
            exit_code: 1,
            out,
            err: vec![err.to_string()],
        };
    }
    CommandResult::fail(vec![err.to_string()])
}

pub async fn run_migrate(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    if argv.is_empty() {
        return CommandResult {
            exit_code: 1,
            out: migrate_usage(),
            err: Vec::new(),
        };
    }
    if argv[0] == "--help" || argv[0] == "-h" {
        return CommandResult::ok(migrate_usage());
    }
    match argv[0].as_str() {
        "cloud" => run_migrate_cloud(&argv[1..], explicit_config, sys).await,
        other => {
            let mut err = vec![format!(
                "unknown migrate target: {other} (expected `cloud`)"
            )];
            err.extend(migrate_usage());
            CommandResult::fail(err)
        }
    }
}

async fn run_migrate_cloud(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(migrate_cloud_usage());
    }
    let wants_ndjson = has(argv, "--ndjson");
    let parsed = match parse_migrate_cloud_args(argv) {
        Ok(a) => a,
        Err(e) => {
            if wants_ndjson && !has(argv, "--json") {
                let err = MigrateError::InvalidArgument { message: e };
                return fail_migrate(&err, None, true, Vec::new());
            }
            let mut err = vec![e];
            err.extend(migrate_cloud_usage());
            return CommandResult::fail(err);
        }
    };

    let local_token = resolve_local_token(sys);
    let checkpoint_dir = default_checkpoint_dir(&sys.home);
    let mut ndjson_lines: Vec<String> = Vec::new();

    if parsed.resume {
        let cp = match parsed.resume_run_id.as_deref() {
            Some(id) => load_checkpoint(&checkpoint_dir, id),
            None => match find_latest_incomplete_checkpoint(&checkpoint_dir) {
                Ok(Some((_, c))) => Ok(c),
                Ok(None) => Err(MigrateError::CheckpointNotFound {
                    message: format!(
                        "no incomplete migration checkpoints found in {}",
                        checkpoint_dir.display()
                    ),
                }),
                Err(e) => Err(e),
            },
        };
        let cp = match cp {
            Ok(c) => c,
            Err(e) => return fail_migrate(&e, None, parsed.ndjson_out, ndjson_lines),
        };

        let cp_source_url = match validate_endpoint_url(&cp.source_url) {
            Ok(u) => u,
            Err(e) => {
                return fail_migrate(&e, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
            }
        };
        let cp_target_url = match validate_endpoint_url(&cp.target_url) {
            Ok(u) => u,
            Err(e) => {
                return fail_migrate(&e, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
            }
        };

        if let Some(ref flag_url) = parsed.cloud_url {
            let valid_flag = match validate_endpoint_url(flag_url) {
                Ok(u) => u,
                Err(e) => {
                    return fail_migrate(&e, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
                }
            };
            if cloud::canonical_cloud_url(&valid_flag) != cloud::canonical_cloud_url(&cp_target_url)
            {
                let err = MigrateError::InvalidArgument {
                    message: format!(
                        "--url {valid_flag} does not match checkpoint target {cp_target_url}"
                    ),
                };
                return fail_migrate(&err, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
            }
        }
        if let Some(ref flag_local) = parsed.local_url {
            let valid_local = match validate_endpoint_url(flag_local) {
                Ok(u) => u,
                Err(e) => {
                    return fail_migrate(&e, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
                }
            };
            if valid_local != cp_source_url {
                let err = MigrateError::InvalidArgument {
                    message: format!(
                        "--local-url {valid_local} does not match checkpoint source {cp_source_url}"
                    ),
                };
                return fail_migrate(&err, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
            }
        }

        let (_, bearer) = match resolve_cloud_target(
            Some(cp_target_url.as_str()),
            parsed.cloud_token.as_deref(),
            sys,
        ) {
            Ok(target) => target,
            Err(e) => {
                return fail_migrate(&e, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines);
            }
        };

        if parsed.dry_run {
            let remaining: Vec<String> = cp
                .graphs
                .iter()
                .filter(|g| !g.verified)
                .map(|g| format!("{} -> {}", g.local_graph, g.cloud_graph))
                .collect();
            if parsed.ndjson_out {
                let preflight_ev = MigrateEvent::Preflight {
                    stage: "resume".to_owned(),
                    message: format!(
                        "checkpoint {} ({} remaining graphs)",
                        cp.run_id,
                        remaining.len()
                    ),
                };
                if let Ok(line) = serde_json::to_string(&preflight_ev) {
                    ndjson_lines.push(line);
                }
                let done_ev = MigrateEvent::Done {
                    run_id: cp.run_id.clone(),
                    dry_run: true,
                    graphs_migrated: cp.graphs.len().saturating_sub(remaining.len()),
                    entities_created: 0,
                    entities_deduplicated: 0,
                    memories_created: 0,
                    memories_deduplicated: 0,
                    edges_created: 0,
                    edges_deduplicated: 0,
                    checkpoint_path: Some(
                        superaligned_migrate::checkpoint_path(&checkpoint_dir, &cp.run_id)
                            .display()
                            .to_string(),
                    ),
                };
                if let Ok(line) = serde_json::to_string(&done_ev) {
                    ndjson_lines.push(line);
                }
                return CommandResult::ok(ndjson_lines);
            }
            if parsed.json_out {
                let payload = json!({
                    "run_id": cp.run_id,
                    "dry_run": true,
                    "resume": true,
                    "completed": cp.completed,
                    "remaining_graphs": remaining,
                });
                let text =
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                return CommandResult::ok(vec![text]);
            }
            return CommandResult::ok(vec![
                format!("checkpoint: {} (completed={})", cp.run_id, cp.completed),
                format!("remaining graphs: {}", remaining.len()),
                "dry run: no changes were written to target".to_owned(),
            ]);
        }

        let report = match migrate_with_token(
            &bearer,
            |ev| {
                if parsed.ndjson_out {
                    push_event(&mut ndjson_lines, &ev);
                }
            },
            async |token, on_event| {
                resume(
                    &checkpoint_dir,
                    Some(&cp.run_id),
                    local_token.clone(),
                    token,
                    parsed.scrub_pii,
                    RetryPolicy::default(),
                    None,
                    on_event,
                )
                .await
            },
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return fail_migrate(&e, Some(&cp.run_id), parsed.ndjson_out, ndjson_lines),
        };

        return finish_with_optional_switch(
            report,
            parsed.switch,
            Some(cp_target_url),
            parsed.cloud_token.clone(),
            parsed.json_out,
            parsed.ndjson_out,
            ndjson_lines,
            explicit_config,
            sys,
        )
        .await;
    }

    let raw_local_url = parsed
        .local_url
        .clone()
        .unwrap_or_else(|| local_base_url(explicit_config, sys));
    let local_url = match validate_endpoint_url(&raw_local_url) {
        Ok(u) => u,
        Err(e) => return fail_migrate(&e, None, parsed.ndjson_out, ndjson_lines),
    };
    let (target_url, bearer) = match resolve_cloud_target(
        parsed.cloud_url.as_deref(),
        parsed.cloud_token.as_deref(),
        sys,
    ) {
        Ok(target) => target,
        Err(e) => return fail_migrate(&e, None, parsed.ndjson_out, ndjson_lines),
    };

    let mut opts = MigrateOptions::new(
        EndpointConfig::new(local_url, local_token.clone()),
        EndpointConfig::new(target_url, None),
    );
    opts.graphs = parsed.graphs.clone();
    opts.include_candidates = parsed.include_candidates;
    opts.include_history = parsed.include_history;
    opts.scrub_pii = parsed.scrub_pii;
    opts.checkpoint_dir = Some(checkpoint_dir.clone());

    let mut migration_plan = match with_token(&bearer, async |token| {
        opts.target.token = token;
        plan(&opts, |ev| {
            if parsed.ndjson_out {
                push_event(&mut ndjson_lines, &ev);
            }
        })
        .await
    })
    .await
    {
        Ok(p) => p,
        Err(e) => return fail_migrate(&e, None, parsed.ndjson_out, ndjson_lines),
    };

    if parsed.dry_run {
        if parsed.ndjson_out {
            let done_ev = MigrateEvent::Done {
                run_id: migration_plan.run_id.clone(),
                dry_run: true,
                graphs_migrated: migration_plan.graphs.len(),
                entities_created: 0,
                entities_deduplicated: 0,
                memories_created: 0,
                memories_deduplicated: 0,
                edges_created: 0,
                edges_deduplicated: 0,
                checkpoint_path: None,
            };
            if let Ok(line) = serde_json::to_string(&done_ev) {
                ndjson_lines.push(line);
            }
            return CommandResult::ok(ndjson_lines);
        }
        if parsed.json_out {
            let payload = json!({
                "run_id": migration_plan.run_id,
                "dry_run": true,
                "source_url": migration_plan.source.url,
                "target_url": migration_plan.target.url,
                "existing_cloud_graphs": migration_plan.existing_cloud_graphs,
                "existing_cloud_memories": migration_plan.existing_cloud_memories,
                "graph_limit": migration_plan.graph_limit,
                "memory_limit": migration_plan.memory_limit,
                "total_new_graphs": migration_plan.total_new_graphs(),
                "total_new_entities": migration_plan.total_new_entities(),
                "total_new_memories": migration_plan.total_new_memories(),
                "total_new_edges": migration_plan.total_new_edges(),
                "total_already_synced": migration_plan.total_already_synced(),
                "graphs": migration_plan.summaries(),
            });
            let text =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            return CommandResult::ok(vec![text]);
        }
        return CommandResult::ok(format_dry_run_human(&migration_plan));
    }

    let plan_run_id = migration_plan.run_id.clone();
    let report = match execute_with_token(
        &mut migration_plan,
        &bearer,
        &checkpoint_dir,
        local_token,
        |ev| {
            if parsed.ndjson_out {
                push_event(&mut ndjson_lines, &ev);
            }
        },
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return fail_migrate(&e, Some(&plan_run_id), parsed.ndjson_out, ndjson_lines);
        }
    };

    finish_with_optional_switch(
        report,
        parsed.switch,
        parsed.cloud_url,
        parsed.cloud_token,
        parsed.json_out,
        parsed.ndjson_out,
        ndjson_lines,
        explicit_config,
        sys,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "finalizes migration output and optional cloud mode switch"
)]
async fn finish_with_optional_switch(
    report: MigrationReport,
    do_switch: bool,
    cloud_url: Option<String>,
    cloud_token: Option<String>,
    json_out: bool,
    ndjson_out: bool,
    mut ndjson_lines: Vec<String>,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let mut switched_info: Option<(String, Vec<String>)> = None;

    if do_switch {
        let switch_opts = CloudSwitchOptions {
            url: cloud_url,
            token: cloud_token,
            token_stdin: false,
            no_browser: false,
            connect_all: false,
            no_connect: false,
            mcp_only: false,
            no_instructions: false,
            restart_worker: true,
            provider_choice: None,
            harness_model: None,
            force_worker_config: false,
        };
        let outcome = match switch_to_cloud(&switch_opts, explicit_config, sys).await {
            Ok(v) => v,
            Err(res) => return res,
        };
        if ndjson_out {
            let sw = MigrateEvent::Switched {
                mode: "cloud".to_owned(),
                url: outcome.profile.url.clone(),
                reconnected: outcome.reconnected.clone(),
            };
            if let Ok(line) = serde_json::to_string(&sw) {
                ndjson_lines.push(line);
            }
        }
        switched_info = Some((outcome.profile.url, outcome.reconnected));
    }

    if ndjson_out {
        return CommandResult::ok(ndjson_lines);
    }
    if json_out {
        let payload = json!({
            "report": report,
            "switched": switched_info.as_ref().map(|(u, r)| json!({
                "mode": "cloud",
                "url": u,
                "reconnected": r,
            })),
        });
        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
        return CommandResult::ok(vec![text]);
    }

    let sw_ref = switched_info
        .as_ref()
        .map(|(u, r)| (u.as_str(), r.as_slice()));
    CommandResult::ok(format_report_human(&report, sw_ref))
}

pub(crate) struct LocalToCloud {
    pub plan: MigrationPlan,
    bearer: Bearer,
    checkpoint_dir: PathBuf,
    local_token: Option<String>,
}

pub(crate) async fn plan_local_to_cloud(
    target_url: &str,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Result<LocalToCloud, String> {
    let local_url =
        validate_endpoint_url(&local_base_url(explicit_config, sys)).map_err(|e| e.to_string())?;
    let valid_target = validate_endpoint_url(target_url).map_err(|e| e.to_string())?;
    let local_token = resolve_local_token(sys);
    let bearer = Bearer::for_url(&sys.home, &valid_target);
    let checkpoint_dir = default_checkpoint_dir(&sys.home);
    let mut opts = MigrateOptions::new(
        EndpointConfig::new(local_url, local_token.clone()),
        EndpointConfig::new(valid_target, None),
    );
    opts.checkpoint_dir = Some(checkpoint_dir.clone());
    let plan = with_token(&bearer, async |token| {
        opts.target.token = token;
        plan(&opts, |_| {}).await
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(LocalToCloud {
        plan,
        bearer,
        checkpoint_dir,
        local_token,
    })
}

pub(crate) async fn migrate_local_to_cloud_for_use(
    target_url: &str,
    explicit_config: Option<&str>,
    sys: &Sys,
    on_event: impl FnMut(MigrateEvent),
) -> Result<MigrationReport, String> {
    let mut found = plan_local_to_cloud(target_url, explicit_config, sys).await?;
    execute_with_token(
        &mut found.plan,
        &found.bearer,
        &found.checkpoint_dir,
        found.local_token,
        on_event,
    )
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use aclp_hooks::cloud::now_secs;
    use serde_json::Value;
    use superaligned_engine::core::compat::Env;
    use superaligned_migrate::{CHECKPOINT_VERSION, MigrationCheckpoint, save_checkpoint};

    use super::*;
    use crate::args::strs;
    use crate::commands::test_cloud::{FakeCloud, bearer, sign_in, token_requests};
    use crate::commands::test_http::{Stub, serve};

    async fn local_graph() -> Stub {
        serve(|req| {
            let doc = if req.starts_with("GET /v1/graphs ") {
                json!({"graphs": [{"name": "default"}]})
            } else if req.starts_with("GET /v1/graphs/default/nodes") {
                let node = |n: u8| json!({"id": format!("m{n}"), "type": "fact", "content": format!("memory {n}")});
                json!({"nodes": [node(1), node(2), node(3)]})
            } else {
                json!({"edges": []})
            };
            (200, doc.to_string())
        })
        .await
    }

    fn signed_in(url: &str) -> (PathBuf, Bearer, PathBuf) {
        let home = std::env::temp_dir().join(format!("sa-migrate-{}", uuid::Uuid::new_v4()));
        sign_in(&home, url, "refresh-0", now_secs() + 3000);
        let session = Bearer::for_url(&home, url);
        let dir = default_checkpoint_dir(&home.to_string_lossy());
        (home, session, dir)
    }

    fn one_by_one(local: &Stub, cloud: &Stub, dir: &Path) -> MigrateOptions {
        let mut opts = MigrateOptions::new(
            EndpointConfig::new(&local.url, None),
            EndpointConfig::new(&cloud.url, Some("access-0".to_owned())),
        );
        opts.batch_size = 1;
        opts.checkpoint_dir = Some(dir.to_path_buf());
        opts
    }

    #[tokio::test]
    async fn a_migration_and_its_resume_outlive_any_number_of_tokens() {
        let local = local_graph().await;
        let (cloud, stub) = FakeCloud::start().await;
        let (home, session, dir) = signed_in(&stub.url);
        let opts = one_by_one(&local, &stub, &dir);
        let mut whole = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
        let halted = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
        cloud.ends_after_write.store(true, Ordering::SeqCst);

        let cancel = AtomicBool::new(false);
        let stopped = execute(&halted, Some(&cancel), |ev| {
            if matches!(ev, MigrateEvent::BatchProgress { .. }) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .await;
        assert!(matches!(stopped, Err(MigrateError::Cancelled { .. })));
        assert!(token_requests(&stub).is_empty());

        let sys = Sys {
            home: home.to_string_lossy().into_owned(),
            cwd: home.to_string_lossy().into_owned(),
            env: Env::new(),
        };
        let args = strs(&["cloud", "--resume", &halted.run_id, "--ndjson"]);
        let resumed = run_migrate(&args, None, &sys).await;
        assert_eq!(resumed.exit_code, 0, "{:?}", resumed.err);
        let done: Value = resumed
            .out
            .last()
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_default();
        assert_eq!(done["event"], "done");
        assert_eq!(done["memories_created"], 3);
        assert_eq!(token_requests(&stub).len(), 3);

        let report = execute_with_token(&mut whole, &session, &dir, None, |_| {})
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.memories_created, 3);
        assert_eq!(token_requests(&stub).len(), 6);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_migration_stops_when_a_new_token_is_refused_before_any_progress() {
        let local = local_graph().await;
        let (cloud, stub) = FakeCloud::start().await;
        let (home, session, dir) = signed_in(&stub.url);
        let mut planned = plan(&one_by_one(&local, &stub, &dir), |_| {})
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let failed = execute_with_token(&mut planned, &session, &dir, None, |ev| {
            if matches!(ev, MigrateEvent::GraphStart { .. }) {
                cloud.accept_only("revoked-again");
            }
        })
        .await;
        assert!(matches!(
            failed,
            Err(MigrateError::Unauthorized { status: 401, .. })
        ));
        assert_eq!(token_requests(&stub).len(), 1);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_401_during_a_migration_refreshes_once_and_resumes_after_the_finished_batch() {
        let local = local_graph().await;
        let (cloud, stub) = FakeCloud::start().await;
        let (home, session, dir) = signed_in(&stub.url);
        let mut opts = one_by_one(&local, &stub, &dir);

        cloud.accept_only("revoked-elsewhere");
        let mut planned = with_token(&session, async |token| {
            opts.target.token = token;
            plan(&opts, |_| {}).await
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(token_requests(&stub).len(), 1);

        let run_id = planned.run_id.clone();
        let mut batches = 0;
        let report = execute_with_token(&mut planned, &session, &dir, None, |ev| {
            if matches!(ev, MigrateEvent::BatchProgress { .. }) {
                batches += 1;
                if batches == 1 {
                    cloud.accept_only("revoked-again");
                }
            }
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.run_id, run_id);
        assert_eq!(report.memories_created, 3);
        assert_eq!(batches, 3);
        assert_eq!(token_requests(&stub).len(), 2);

        let sent = stub.requests();
        let writes: Vec<(String, Value)> = sent
            .iter()
            .filter(|r| r.starts_with("POST /v1/graphs/default/apply "))
            .map(|r| {
                let body = r.split_once("\r\n\r\n").map_or("", |(_, b)| b);
                let doc: Value = serde_json::from_str(body).unwrap_or_default();
                let ops = doc["operations"].as_array().cloned().unwrap_or_default();
                let suffix = format!(":{}", superaligned_migrate::operations_hash(&ops));
                let key = doc["idempotency_key"].as_str().unwrap_or_default();
                (bearer(r), json!(key.strip_suffix(&suffix)))
            })
            .collect();
        let key = |range: &str| json!(format!("migrate:{run_id}:default:memories:{range}"));
        assert_eq!(
            writes,
            [
                ("access-1".to_owned(), key("0_1")),
                ("access-1".to_owned(), key("1_2")),
                ("access-2".to_owned(), key("1_2")),
                ("access-2".to_owned(), key("2_3")),
            ]
        );
        let created = |r: &&String| r.starts_with("POST /v1/graphs ");
        assert_eq!(sent.iter().filter(created).count(), 1);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_resume_accepts_both_production_addresses_and_no_other() {
        let home = std::env::temp_dir().join(format!("sa-migrate-{}", uuid::Uuid::new_v4()));
        let sys = Sys {
            home: home.to_string_lossy().into_owned(),
            cwd: home.to_string_lossy().into_owned(),
            env: Env::new(),
        };
        let dir = default_checkpoint_dir(&sys.home);
        for saved in [cloud::LEGACY_CLOUD_URL, cloud::DEFAULT_CLOUD_URL] {
            let checkpoint = MigrationCheckpoint {
                version: CHECKPOINT_VERSION,
                run_id: "mig_address".to_owned(),
                created_at: "2026-12-01T00:00:00Z".to_owned(),
                updated_at: "2026-12-01T00:00:00Z".to_owned(),
                source_url: "http://127.0.0.1:8787".to_owned(),
                target_url: saved.to_owned(),
                include_candidates: false,
                include_history: false,
                scrub_pii: false,
                batch_size: 100,
                completed: false,
                graphs: Vec::new(),
            };
            save_checkpoint(&dir, &checkpoint).unwrap_or_else(|e| panic!("{e}"));
            for (url, exit_code) in [
                (cloud::LEGACY_CLOUD_URL, 0),
                (cloud::DEFAULT_CLOUD_URL, 0),
                ("https://staging.superaligned.to", 1),
                ("https://memory.example", 1),
            ] {
                let argv = strs(&["--resume", "--dry-run", "--url", url]);
                let res = run_migrate_cloud(&argv, None, &sys).await;
                assert_eq!(res.exit_code, exit_code, "{saved} {url}: {:?}", res.err);
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_migration_goes_to_the_address_of_the_sign_in() {
        for (token, url) in [
            ("sa_desktop_one", cloud::LEGACY_CLOUD_URL),
            ("sa_pat_one", cloud::DEFAULT_CLOUD_URL),
        ] {
            let home = std::env::temp_dir().join(format!("sa-migrate-{}", uuid::Uuid::new_v4()));
            let sys = Sys {
                home: home.to_string_lossy().into_owned(),
                cwd: home.to_string_lossy().into_owned(),
                env: Env::new(),
            };
            let path = cloud::cloud_config_path(&home);
            std::fs::create_dir_all(path.parent().unwrap_or(&home))
                .unwrap_or_else(|e| panic!("{e}"));
            let saved = json!({"url": cloud::LEGACY_CLOUD_URL, "token": token});
            std::fs::write(&path, saved.to_string()).unwrap_or_else(|e| panic!("{e}"));

            let (target, bearer) =
                resolve_cloud_target(None, None, &sys).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(target, url, "{token}");
            assert_eq!(bearer.stored().as_deref(), Some(token));
            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[tokio::test]
    async fn a_resume_sends_all_that_is_left_after_a_row_disappears_from_the_source() {
        for (batches_before, gone, left) in [
            (
                1,
                "a1",
                &["Bob", "memory 1", "memory 2", "memory 3", "first", "second"][..],
            ),
            (3, "m1", &["memory 2", "memory 3", "second"]),
            (6, "e1", &["second"]),
        ] {
            let missing = Arc::new(Mutex::new(""));
            let hidden = Arc::clone(&missing);
            let local = serve(move |req| {
                let person = |id: &str, name: &str| json!({"id": id, "type": "person", "properties": {"name": name}});
                let memory = |n: u8| json!({"id": format!("m{n}"), "type": "fact", "content": format!("memory {n}")});
                let edge = |id: &str, kind: &str, from: &str, to: &str| json!({"id": id, "type": kind, "from": from, "to": to});
                let mut nodes = vec![person("a1", "Ada"), person("a2", "Bob"), memory(1), memory(2), memory(3)];
                let mut edges = vec![edge("e1", "first", "m1", "m2"), edge("e2", "second", "m2", "m3")];
                let hidden = *hidden.lock().unwrap_or_else(|e| panic!("{e}"));
                nodes.retain(|n| n["id"] != hidden);
                edges.retain(|e| e["id"] != hidden);
                let doc = if req.starts_with("GET /v1/graphs ") {
                    json!({"graphs": [{"name": "default"}]})
                } else if req.starts_with("GET /v1/graphs/default/nodes") {
                    json!({ "nodes": nodes })
                } else {
                    json!({ "edges": edges })
                };
                (200, doc.to_string())
            })
            .await;
            let (cloud, stub) = FakeCloud::start().await;
            let (home, session, dir) = signed_in(&stub.url);
            let mut planned = plan(&one_by_one(&local, &stub, &dir), |_| {})
                .await
                .unwrap_or_else(|e| panic!("{e}"));

            let mut batches = 0;
            execute_with_token(&mut planned, &session, &dir, None, |ev| {
                if matches!(ev, MigrateEvent::BatchProgress { .. }) {
                    batches += 1;
                    if batches == batches_before {
                        *missing.lock().unwrap_or_else(|e| panic!("{e}")) = gone;
                        cloud.accept_only("revoked");
                    }
                }
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));

            let sent: Vec<String> = stub
                .requests()
                .iter()
                .filter(|r| r.starts_with("POST /v1/graphs/default/apply "))
                .filter(|r| bearer(r) == "access-1")
                .map(|r| {
                    let body = r.split_once("\r\n\r\n").map_or("", |(_, b)| b);
                    let doc: Value = serde_json::from_str(body).unwrap_or_default();
                    let op = &doc["operations"][0];
                    [&op["content"], &op["properties"]["name"], &op["type"]]
                        .iter()
                        .find_map(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect();
            assert_eq!(sent, left, "{gone} disappears after {batches_before}");

            let _ = std::fs::remove_dir_all(&home);
        }
    }

    #[tokio::test]
    async fn the_plan_names_the_types_that_the_cloud_schema_does_not_have() {
        let local = serve(|req| {
            let doc = if req.starts_with("GET /v1/graphs ") {
                json!({"graphs": [{"name": "default"}]})
            } else if req.starts_with("GET /v1/graphs/default/nodes") {
                json!({"nodes": [
                    {"id": "s1", "type": "step", "properties": {"title": "Test"}},
                    {"id": "s2", "type": "step", "properties": {"title": "Ship"}},
                    {"id": "p1", "type": "person", "properties": {"name": "Ada"}},
                    {"id": "m1", "type": "fact", "content": "memory 1"},
                    {"id": "m2", "type": "gotcha", "content": "memory 2"},
                ]})
            } else {
                json!({"edges": [
                    {"id": "e1", "type": "next", "from": "s1", "to": "s2"},
                    {"id": "e2", "type": "about", "from": "m1", "to": "p1"},
                ]})
            };
            (200, doc.to_string())
        })
        .await;
        let schema = json!({
            "node_types": [
                {"name": "fact", "kind": "category"},
                {"name": "person", "kind": "entity"},
            ],
            "edge_types": [{"name": "about"}],
        });
        for (status, schema, found) in [
            (200, schema, true),
            (200, json!({"node_types": [], "edge_types": []}), false),
            (404, json!({}), false),
        ] {
            let cloud = serve(move |req| {
                if req.starts_with("GET /v1/graphs/default/ontology ") {
                    return (status, schema.to_string());
                }
                let doc = if req.starts_with("GET /v1/graphs ") {
                    json!({"graphs": [{"name": "default"}]})
                } else {
                    json!({"nodes": [], "edges": []})
                };
                (200, doc.to_string())
            })
            .await;
            let opts = MigrateOptions::new(
                EndpointConfig::new(&local.url, None),
                EndpointConfig::new(&cloud.url, None),
            );
            let planned = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
            let graphs = serde_json::to_value(planned.summaries()).unwrap_or_default();
            let text = format_dry_run_human(&planned).join("\n");
            if found {
                assert_eq!(
                    graphs[0]["unknown_node_types"],
                    json!({"gotcha": 1, "step": 2})
                );
                assert_eq!(graphs[0]["unknown_edge_types"], json!({"next": 1}));
                assert!(text.contains("gotcha (1), step (2)"), "{text}");
                assert!(text.contains("next (1)"), "{text}");
            } else {
                assert!(graphs[0].get("unknown_node_types").is_none(), "{graphs}");
                assert!(graphs[0].get("unknown_edge_types").is_none(), "{graphs}");
                assert!(!text.contains("warning"), "{text}");
            }
        }
    }

    #[test]
    fn parse_migrate_cloud_args_handles_all_flags_and_resume_variants() {
        let a = parse_migrate_cloud_args(&strs(&[
            "--dry-run",
            "--graphs",
            "default,work",
            "--include-candidates",
            "--include-history",
            "--remove-personal-data",
            "--switch",
            "--keep-local",
            "--ndjson",
            "--url",
            "https://cloud.example",
            "--local-url",
            "http://127.0.0.1:8787",
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(a.dry_run);
        assert_eq!(a.graphs, vec!["default".to_owned(), "work".to_owned()]);
        assert!(a.include_candidates);
        assert!(a.include_history);
        assert!(a.scrub_pii);
        assert!(a.switch);
        assert!(a.keep_local);
        assert!(a.ndjson_out);
        assert_eq!(a.cloud_url.as_deref(), Some("https://cloud.example"));
        assert_eq!(a.local_url.as_deref(), Some("http://127.0.0.1:8787"));

        let bare_resume = parse_migrate_cloud_args(&strs(&["--resume", "--no-switch"]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(bare_resume.resume);
        assert!(bare_resume.resume_run_id.is_none());
        assert!(!bare_resume.switch);

        let named_resume = parse_migrate_cloud_args(&strs(&["--resume", "mig-2026-abcd"]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(named_resume.resume);
        assert_eq!(named_resume.resume_run_id.as_deref(), Some("mig-2026-abcd"));

        let eq_resume =
            parse_migrate_cloud_args(&strs(&["--resume=mig-eq"])).unwrap_or_else(|e| panic!("{e}"));
        assert!(eq_resume.resume);
        assert_eq!(eq_resume.resume_run_id.as_deref(), Some("mig-eq"));

        assert!(parse_migrate_cloud_args(&strs(&["--json", "--ndjson"])).is_err());
        assert!(parse_migrate_cloud_args(&strs(&["--all", "--graphs", "default"])).is_err());
        assert!(parse_migrate_cloud_args(&strs(&["--bogus"])).is_err());
    }
}
