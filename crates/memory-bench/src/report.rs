//! The comparison-report generator for the "Performance Comparison
//! Methodology" protocol.
//!
//! This module owns the protocol scaffolding, not the load generator or the
//! numbers. The load-generator choice (k6 vs `oha`) and the measurements are
//! deferred to a run on stated hardware. What this module owns is the shape
//! the results must arrive in — and the discipline that no protocol scenario
//! may quietly disappear:
//!
//! - every scenario in the protocol (S1–S10) gets a section whether or not a
//!   measurement exists; a scenario with no rows is printed as `unmeasured`,
//!   because "unmeasured" is a finding and omission is not;
//! - expected-versus-measured for each hypothesis (H1–H6): a verdict is
//!   `pending` until the results file carries one;
//! - the win definition is computed, not asserted: a delta within 10%
//!   or within the larger inter-run spread counts as parity, a bigger one is
//!   named an improvement or a regression;
//! - raw artifact paths travel with the rows that produced them.
//!
//! The results document is JSON (recorded next to the report under
//! `docs/research/`), so the numbers stay machine-readable and the markdown is
//! regenerable.

use std::fmt;

use memory_core::js_json::JsonValue;

use crate::diff::canonical_text;

/// The scenario list, in protocol order. The report always renders all of them.
pub const SCENARIOS: [(&str, &str); 10] = [
    ("S1", "startup: cold process to `GET /healthz` 200"),
    (
        "S2",
        "recall: `POST /v1/recall` over the 1k-query set, concurrency 8 and 32",
    ),
    (
        "S3",
        "list/search paging: 10k requests with cursors exercised",
    ),
    ("S4", "graph: `GET /v1/graph` over a 5k-node namespace"),
    ("S5", "MCP session: initialize plus a 5-`tools/call` mix"),
    (
        "S6",
        "hook turn: spawn, two HTTP calls, one stdout line, 500 runs",
    ),
    (
        "S7",
        "write path: `POST /v1/observe` against a local stub provider, 1k turns",
    ),
    (
        "S8",
        "maintenance: one janitor/maintain pass over the corpus",
    ),
    ("S9", "memory: peak RSS at S2 steady state and after S7"),
    (
        "S10",
        "mixed workload: 60/25/10/5 for 10 minutes (the stability row)",
    ),
];

/// The hypotheses, with their expected verdicts stated before measuring.
pub const HYPOTHESES: [(&str, &str); 6] = [
    ("H1", "Startup: Rust reaches `/healthz` faster than Node."),
    (
        "H2",
        "Memory: steady-state RSS is lower for the same workload.",
    ),
    (
        "H3",
        "Latency: dominated by storage, JSON and ranking, so parity (+/-10%) is expected.",
    ),
    (
        "H4",
        "Throughput: a modest improvement at fixed high concurrency; short-circuited if p99 worsens.",
    ),
    (
        "H5",
        "Hook turn: end-to-end hook latency improves (the per-prompt cost users feel most).",
    ),
    (
        "H6",
        "None of H1-H5 may be claimed from the language; H3 is expected to be a null result.",
    ),
];

/// Where a measurement came from and what it says. One row per engine.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub scenario: String,
    pub engine: String,
    pub unit: String,
    pub runs: Option<f64>,
    pub median: Option<f64>,
    pub p95: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub spread_pct: Option<f64>,
    pub note: Option<String>,
    pub raw: Vec<String>,
}

/// A report that cannot be rendered.
#[derive(Clone, Debug)]
pub struct ReportError {
    message: String,
}

impl fmt::Display for ReportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ReportError {}

fn error(message: impl Into<String>) -> ReportError {
    ReportError {
        message: message.into(),
    }
}

fn text(value: &JsonValue, key: &str, path: &str) -> Result<String, ReportError> {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| error(format!("{path}.{key} is missing or not a string")))
}

fn number(value: &JsonValue, key: &str) -> Option<f64> {
    value.get(key).and_then(JsonValue::as_f64)
}

/// Parses the `scenarios` array of a results document.
pub fn rows_from_results(results: &JsonValue) -> Result<Vec<Row>, ReportError> {
    let scenarios = results
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| error("results.scenarios is missing or not an array"))?;
    scenarios
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let path = format!("results.scenarios[{index}]");
            Ok(Row {
                scenario: text(entry, "id", &path)?,
                engine: text(entry, "engine", &path)?,
                unit: text(entry, "unit", &path)?,
                runs: number(entry, "runs"),
                median: number(entry, "median"),
                p95: number(entry, "p95"),
                min: number(entry, "min"),
                max: number(entry, "max"),
                spread_pct: number(entry, "spreadPct"),
                note: entry
                    .get("note")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
                raw: entry
                    .get("raw")
                    .and_then(JsonValue::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(JsonValue::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

fn format_number(value: Option<f64>) -> String {
    match value {
        None => "-".to_owned(),
        Some(number) if number.fract() == 0.0 => format!("{number:.0}"),
        Some(number) => format!("{number:.3}"),
    }
}

/// The win definition, applied to one scenario's two engines: a delta
/// within 10% of the Node median, or within the larger inter-run spread,
/// counts as parity.
#[must_use]
pub fn parity_verdict(node: &Row, rust: &Row) -> &'static str {
    let (Some(node_median), Some(rust_median)) = (node.median, rust.median) else {
        return "unmeasured";
    };
    if node_median == 0.0 {
        return "unmeasured";
    }
    let relative = (rust_median - node_median).abs() / node_median.abs();
    let spread = node
        .spread_pct
        .unwrap_or(0.0)
        .max(rust.spread_pct.unwrap_or(0.0))
        / 100.0;
    if relative <= spread.max(0.10) {
        "parity"
    } else if rust_median < node_median {
        "improvement"
    } else {
        "regression"
    }
}

/// Renders the markdown report. Every protocol scenario appears; a scenario
/// with no rows is printed as unmeasured with the reason named.
pub fn render(results: &JsonValue) -> Result<String, ReportError> {
    let rows = rows_from_results(results)?;
    let title = results
        .get("title")
        .and_then(JsonValue::as_str)
        .unwrap_or("Memory engine comparison");
    let mut out = String::new();
    out.push_str(&format!("# {title}\n\n"));

    // Provenance: node commit, toolchain, hosts, corpus. All optional; what is
    // absent simply does not print, and the report never implies it was there.
    if let Some(commit) = results.get("nodeCommit").and_then(JsonValue::as_str) {
        out.push_str(&format!(
            "- Node implementation under measurement: `{commit}`\n"
        ));
    }
    if let Some(toolchain) = results.get("toolchain") {
        let node = toolchain.get("node").and_then(JsonValue::as_str);
        let rust = toolchain.get("rustc").and_then(JsonValue::as_str);
        out.push_str(&format!(
            "- Toolchain: node {} / rustc {}\n",
            node.unwrap_or("(unrecorded)"),
            rust.unwrap_or("(unrecorded)")
        ));
    }
    if let Some(hosts) = results.get("hosts").and_then(JsonValue::as_array) {
        for host in hosts {
            out.push_str(&format!("- Host: {}\n", canonical_text(host)));
        }
    }
    if let Some(corpus) = results.get("corpus") {
        out.push_str(&format!("- Corpus: {}\n", canonical_text(corpus)));
    }
    out.push('\n');
    out.push_str(
        "Parity tolerance (the plan's win definition): a delta within 10% or within the larger \
         inter-run spread, whichever is larger. Correctness floors are pass/fail and unchanged.\n\n",
    );

    out.push_str("## Per-scenario measurements\n\n");
    let mut unmeasured: Vec<&str> = Vec::new();
    for (id, description) in SCENARIOS {
        out.push_str(&format!("### {id} {description}\n\n"));
        let scenario_rows: Vec<&Row> = rows.iter().filter(|row| row.scenario == id).collect();
        if scenario_rows.is_empty() {
            unmeasured.push(id);
            out.push_str("unmeasured - no measurement recorded.\n\n");
            continue;
        }
        let unit = &scenario_rows[0].unit;
        out.push_str(
            "| engine | unit | runs | median | p95 | min | max | spread | verdict |\n|---|---|---:|---:|---:|---:|---:|---:|---|\n",
        );
        let node = scenario_rows.iter().find(|row| row.engine == "node");
        for row in &scenario_rows {
            let verdict = match (node, row.engine.as_str()) {
                (Some(node), "rust") => parity_verdict(node, row),
                _ => "-",
            };
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                row.engine,
                unit,
                format_number(row.runs),
                format_number(row.median),
                format_number(row.p95),
                format_number(row.min),
                format_number(row.max),
                row.spread_pct
                    .map(|spread| format!("{spread:.1}%"))
                    .unwrap_or_else(|| "-".to_owned()),
                verdict,
            ));
        }
        for row in &scenario_rows {
            if let Some(note) = &row.note {
                out.push_str(&format!("\n- {}: {note}\n", row.engine));
            }
            for artifact in &row.raw {
                out.push_str(&format!("\n- raw ({}): `{artifact}`\n", row.engine));
            }
        }
        out.push('\n');
    }
    if !unmeasured.is_empty() {
        out.push_str(&format!(
            "Unmeasured scenarios: {}.\n\n",
            unmeasured.join(", ")
        ));
    }

    out.push_str("## Hypotheses\n\n");
    let verdicts: Vec<JsonValue> = results
        .get("hypotheses")
        .and_then(JsonValue::as_array)
        .unwrap_or_default()
        .to_vec();
    for (id, statement) in HYPOTHESES {
        let recorded = verdicts
            .iter()
            .find(|entry| entry.get("id").and_then(JsonValue::as_str) == Some(id));
        let verdict = recorded
            .and_then(|entry| entry.get("verdict"))
            .and_then(JsonValue::as_str)
            .unwrap_or("pending");
        out.push_str(&format!("- **{id}** ({verdict}): {statement}\n"));
        if let Some(note) = recorded
            .and_then(|entry| entry.get("note"))
            .and_then(JsonValue::as_str)
        {
            out.push_str(&format!("  - {note}\n"));
        }
    }
    out.push('\n');
    out.push_str(
        "Results that contradict a hypothesis are findings and are reported like any other; unmeasured \
         scenarios are listed as unmeasured, never omitted.\n",
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results() -> JsonValue {
        JsonValue::from_json_str(
            r#"{
              "title": "Memory engine comparison 2026-10-20",
              "nodeCommit": "2ec9265",
              "toolchain": {"node": "v22.22.0", "rustc": "1.98.0"},
              "hosts": [{"name": "hetzner", "cpu": "2 vCPU", "memoryGb": 4}],
              "corpus": {"name": "workload", "seed": 20261016, "records": 50000},
              "scenarios": [
                {"id":"S1","engine":"node","unit":"ms","runs":20,"median":412,"p95":520,"min":400,"max":560,"spreadPct":3.1,"raw":["docs/research/s1-node.json"]},
                {"id":"S1","engine":"rust","unit":"ms","runs":20,"median":118,"p95":140,"min":110,"max":150,"spreadPct":2.0},
                {"id":"S2","engine":"node","unit":"ms","runs":1000,"median":31,"p95":48,"min":20,"max":90,"spreadPct":4.0},
                {"id":"S2","engine":"rust","unit":"ms","runs":1000,"median":32,"p95":47,"min":19,"max":88,"spreadPct":4.2},
                {"id":"S3","engine":"node","unit":"ms","runs":10000,"median":12,"p95":30,"min":8,"max":80,"spreadPct":5.0},
                {"id":"S3","engine":"rust","unit":"ms","runs":10000,"median":14,"p95":33,"min":9,"max":85,"spreadPct":5.0},
                {"id":"S2","engine":"rust","unit":"ms","runs":1000,"median":80,"p95":120,"min":70,"max":200,"spreadPct":9.0,"note":"second placement, older build","raw":["docs/research/s2-rust.json"]}
              ],
              "hypotheses": [
                {"id":"H1","verdict":"confirmed","note":"118 ms vs 412 ms"},
                {"id":"H3","verdict":"null-result","note":"within tolerance on S2 and S3"}
              ]
            }"#,
        )
        .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn every_protocol_scenario_is_rendered_and_absent_ones_are_unmeasured() {
        let markdown = render(&results()).unwrap_or_else(|error| panic!("{error}"));
        for (id, _) in SCENARIOS {
            assert!(
                markdown.contains(&format!("### {id} ")),
                "{id} section missing"
            );
        }
        assert!(markdown.contains("Unmeasured scenarios: S4, S5, S6, S7, S8, S9, S10"));
        assert!(markdown.contains("unmeasured - no measurement recorded."));
        assert!(markdown.contains("| node | ms | 20 | 412 | 520 | 400 | 560 | 3.1% | - |"));
        assert!(markdown.contains("docs/research/s1-node.json"));
    }

    #[test]
    fn the_win_definition_names_parity_and_regressions() {
        let rows = rows_from_results(&results()).unwrap_or_else(|error| panic!("{error}"));
        let find = |scenario: &str, engine: &str, median: f64| Row {
            scenario: scenario.to_owned(),
            engine: engine.to_owned(),
            unit: "ms".to_owned(),
            runs: None,
            median: Some(median),
            p95: None,
            min: None,
            max: None,
            spread_pct: Some(4.0),
            note: None,
            raw: Vec::new(),
        };
        assert_eq!(
            parity_verdict(&find("S2", "node", 31.0), &find("S2", "rust", 32.0)),
            "parity"
        );
        // 12 -> 13.0 is inside 10%; 12 -> 16 is not, and is a regression.
        assert_eq!(
            parity_verdict(&find("S3", "node", 12.0), &find("S3", "rust", 13.0)),
            "parity"
        );
        assert_eq!(
            parity_verdict(&find("S3", "node", 12.0), &find("S3", "rust", 16.0)),
            "regression"
        );
        assert_eq!(
            parity_verdict(&find("S1", "node", 412.0), &find("S1", "rust", 118.0)),
            "improvement"
        );
        // A wider spread widens the tolerance: 12 -> 13.5 with 20% spread.
        let mut wide = find("S3", "node", 12.0);
        wide.spread_pct = Some(20.0);
        assert_eq!(parity_verdict(&wide, &find("S3", "rust", 13.5)), "parity");
        assert_eq!(rows.len(), 7);
    }

    #[test]
    fn hypotheses_default_to_pending_and_recorded_verdicts_show() {
        let markdown = render(&results()).unwrap_or_else(|error| panic!("{error}"));
        assert!(markdown.contains("**H1** (confirmed)"));
        assert!(markdown.contains("**H2** (pending)"));
        assert!(markdown.contains("**H6** (pending)"));
    }

    #[test]
    fn a_results_document_without_scenarios_is_refused() {
        let value =
            JsonValue::from_json_str(r#"{"title":"x"}"#).unwrap_or_else(|error| panic!("{error}"));
        let error = render(&value)
            .err()
            .unwrap_or_else(|| panic!("a results document without scenarios must be refused"));
        assert!(error.to_string().contains("scenarios"), "{error}");
    }

    #[test]
    fn a_row_with_a_missing_field_names_it() {
        let value = JsonValue::from_json_str(
            r#"{"scenarios":[{"id":"S1","engine":"node","unit":"ms","median":"fast"}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        // `median` is tolerated (optional), but a missing unit is not.
        let rows = rows_from_results(&value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].median, None);

        let value = JsonValue::from_json_str(r#"{"scenarios":[{"id":"S1","engine":"node"}]}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        let error = rows_from_results(&value)
            .err()
            .unwrap_or_else(|| panic!("a row without a unit must be refused"));
        assert!(
            error.to_string().contains("results.scenarios[0].unit"),
            "{error}"
        );
    }
}
