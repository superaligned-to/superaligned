use super::rule::{Comparison, Verdict, beats_default_on, describe};
use super::run::{ArmRun, CallStats};
use super::score::Totals;

pub fn render_not_built(model: &str, arm: &str) -> String {
    format!("arm {arm} [{model}]: not built yet\n")
}

pub fn render_skipped(model: &str, arm: &str, why: &str) -> String {
    format!("arm {arm} [{model}]: skipped, {why}\n")
}

pub fn render_rule() -> String {
    format!("rule: {}\n", describe())
}

pub fn render_table(model: &str, arm: &str, runs: &[ArmRun]) -> String {
    let mut out = format!("== arm {arm} [{model}] ==\n");

    out.push_str(&format!(
        "{:<30} {:>4} {:>4} {:>5} {:>8} {:>9} {:>7} {:>6} {:>8} {:>8} {:>7}\n",
        "conversation",
        "got",
        "ok",
        "gold",
        "recalled",
        "precision",
        "recall",
        "calls",
        "ms",
        "in tok",
        "out tok"
    ));

    let Some(first) = runs.first() else {
        out.push_str("no runs\n");
        return out;
    };

    for (i, row) in first.rows.iter().enumerate() {
        let mut totals = Totals::default();
        let mut stats = CallStats::default();
        let mut failed = false;

        for run in runs {
            if let Some(r) = run.rows.get(i) {
                totals.add(&r.totals);
                add_stats(&mut stats, &r.stats);
                failed |= r.error.is_some();
            }
        }

        out.push_str(&line(&row.id, &totals, &stats, runs.len()));

        if failed {
            out.push_str("  (at least one run failed this batch; counted as nothing extracted)\n");
        }
    }

    let mut totals = Totals::default();
    let mut stats = CallStats::default();
    for run in runs {
        totals.add(&run.totals());
        add_stats(&mut stats, &run.stats());
    }

    out.push_str(&line("total", &totals, &stats, runs.len()));
    out.push_str(&format!(
        "runs: {}   failed batches: {}\n",
        runs.len(),
        runs.iter().map(ArmRun::failures).sum::<usize>()
    ));
    out.push_str(&format!(
        "  recall by run:    {}\n",
        per_run(runs, |r| r.recall)
    ));
    out.push_str(&format!(
        "  precision by run: {}\n",
        per_run(runs, |r| r.precision)
    ));
    out.push_str(&format!(
        "  calls per batch by run: {}\n",
        per_run(runs, |r| r.calls_per_batch)
    ));

    out
}

pub fn render_verdict(arm: &str, cmps: &[Comparison], verdict: Verdict) -> String {
    let mut out = format!("== arm {arm} against baseline ==\n");

    for c in cmps {
        let word = match beats_default_on(c) {
            Some(true) => "beats the baseline",
            Some(false) => "does not beat the baseline",
            None => "not enough runs to say",
        };

        out.push_str(&format!(
            "  {}: {word} ({} baseline runs, {} arm runs)\n",
            c.model,
            c.base.len(),
            c.arm.len()
        ));
    }

    let word = match verdict {
        Verdict::Beats => "beats the baseline",
        Verdict::DoesNotBeat => "does not beat the baseline",
        Verdict::Insufficient => "not enough evidence yet",
    };
    out.push_str(&format!("verdict: {word}\n"));

    out
}

fn line(id: &str, t: &Totals, s: &CallStats, runs: usize) -> String {
    let n = runs.max(1) as f64;

    format!(
        "{:<30} {:>4} {:>4} {:>5} {:>8} {:>9.2} {:>7.2} {:>6.1} {:>8.0} {:>8.0} {:>7.0}\n",
        id,
        t.extracted,
        t.right,
        t.gold,
        t.recalled,
        t.precision(),
        t.recall(),
        s.calls as f64 / n,
        s.latency_ms / n,
        s.input_tokens / n,
        s.output_tokens / n,
    )
}

fn add_stats(sum: &mut CallStats, s: &CallStats) {
    sum.calls += s.calls;
    sum.latency_ms += s.latency_ms;
    sum.input_tokens += s.input_tokens;
    sum.output_tokens += s.output_tokens;
}

fn per_run(runs: &[ArmRun], pick: impl Fn(&super::rule::RunStats) -> f64) -> String {
    runs.iter()
        .map(|r| format!("{:.2}", pick(&r.run_stats())))
        .collect::<Vec<String>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extraction_bench::rule::RunStats;
    use crate::extraction_bench::run::ConversationRun;

    fn row(id: &str, right: usize, gold: usize, error: Option<&str>) -> ConversationRun {
        ConversationRun {
            id: id.to_owned(),
            totals: Totals {
                extracted: right,
                right,
                tolerated: 0,
                gold,
                recalled: right,
            },
            stats: CallStats {
                calls: 1,
                latency_ms: 100.0,
                input_tokens: 50.0,
                output_tokens: 5.0,
            },
            error: error.map(str::to_owned),
        }
    }

    fn run(rows: Vec<ConversationRun>) -> ArmRun {
        ArmRun {
            arm: "baseline",
            model: "fake".to_owned(),
            rows,
        }
    }

    #[test]
    fn the_table_has_a_row_per_conversation_a_total_and_the_per_run_figures() {
        let runs = vec![
            run(vec![row("c1", 1, 1, None), row("c2", 0, 2, None)]),
            run(vec![row("c1", 1, 1, None), row("c2", 1, 2, None)]),
        ];
        let table = render_table("fake", "baseline", &runs);

        assert!(table.contains("== arm baseline [fake] =="));
        assert!(table.contains("c1"));
        assert!(table.contains("c2"));
        assert!(table.contains("total"));
        assert!(table.contains("runs: 2"));
        assert!(table.contains("recall by run:    0.33 0.67"));
        assert!(table.contains("calls per batch by run: 1.00 1.00"));
    }

    #[test]
    fn a_failed_batch_is_flagged_in_the_table() {
        let runs = vec![run(vec![row("c1", 0, 1, Some("boom"))])];
        let table = render_table("fake", "baseline", &runs);

        assert!(table.contains("failed batches: 1"));
        assert!(table.contains("at least one run failed"));
    }

    #[test]
    fn an_arm_that_is_not_built_says_so() {
        assert_eq!(
            render_not_built("fake", "coding-edges"),
            "arm coding-edges [fake]: not built yet\n"
        );
    }

    #[test]
    fn the_rule_is_printed_with_its_thresholds() {
        let text = render_rule();

        assert!(text.starts_with("rule: "));
        assert!(text.contains("5.0 points"));
    }

    #[test]
    fn the_verdict_lists_each_model_and_the_overall_answer() {
        let stats = |recall: f64| RunStats {
            precision: 0.8,
            recall,
            calls_per_batch: 1.0,
        };
        let cmps = vec![
            Comparison {
                model: "hosted".to_owned(),
                base: vec![stats(0.5); 3],
                arm: vec![stats(0.7); 3],
            },
            Comparison {
                model: "local".to_owned(),
                base: vec![stats(0.5)],
                arm: vec![stats(0.7)],
            },
        ];
        let text = render_verdict("coding-instructions", &cmps, Verdict::Insufficient);

        assert!(text.contains("hosted: beats the baseline (3 baseline runs, 3 arm runs)"));
        assert!(text.contains("local: not enough runs to say"));
        assert!(text.contains("verdict: not enough evidence yet"));
    }
}
