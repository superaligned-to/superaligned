pub const MIN_RUNS: usize = 3;
pub const MIN_RECALL_GAIN: f64 = 0.05;
pub const MAX_PRECISION_DROP: f64 = 0.02;
pub const MODELS_TOTAL: usize = 3;
pub const MODELS_REQUIRED: usize = 2;

const EPS: f64 = 1e-9;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunStats {
    pub precision: f64,
    pub recall: f64,
    pub calls_per_batch: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub model: String,
    pub base: Vec<RunStats>,
    pub arm: Vec<RunStats>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Beats,
    DoesNotBeat,
    Insufficient,
}

pub fn beats_default_on(cmp: &Comparison) -> Option<bool> {
    if cmp.base.len() < MIN_RUNS || cmp.arm.len() < MIN_RUNS {
        return None;
    }

    let recall_gain = mean(&cmp.arm, |s| s.recall) - mean(&cmp.base, |s| s.recall);
    let precision_drop = mean(&cmp.base, |s| s.precision) - mean(&cmp.arm, |s| s.precision);
    let extra_calls =
        mean(&cmp.arm, |s| s.calls_per_batch) - mean(&cmp.base, |s| s.calls_per_batch);

    Some(
        recall_gain >= MIN_RECALL_GAIN - EPS
            && precision_drop <= MAX_PRECISION_DROP + EPS
            && extra_calls <= EPS,
    )
}

pub fn beats_default(cmps: &[Comparison]) -> Verdict {
    let results: Vec<Option<bool>> = cmps.iter().map(beats_default_on).collect();
    let passed = results.iter().filter(|r| **r == Some(true)).count();
    let failed = results.iter().filter(|r| **r == Some(false)).count();

    if passed >= MODELS_REQUIRED {
        return Verdict::Beats;
    }

    if failed > MODELS_TOTAL - MODELS_REQUIRED {
        return Verdict::DoesNotBeat;
    }

    Verdict::Insufficient
}

pub fn describe() -> String {
    format!(
        "an arm beats its reference (the JSON baseline for a tool loop, the tool loop for a profile arm) when its mean recall rises by at least {:.1} points, its mean precision drops by at most {:.1} points and its mean calls per batch do not rise, over at least {MIN_RUNS} runs, in at least {MODELS_REQUIRED} of {MODELS_TOTAL} model configurations",
        MIN_RECALL_GAIN * 100.0,
        MAX_PRECISION_DROP * 100.0,
    )
}

fn mean(runs: &[RunStats], pick: impl Fn(&RunStats) -> f64) -> f64 {
    runs.iter().map(pick).sum::<f64>() / runs.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(precision: f64, recall: f64, calls: f64) -> RunStats {
        RunStats {
            precision,
            recall,
            calls_per_batch: calls,
        }
    }

    fn runs(n: usize, precision: f64, recall: f64, calls: f64) -> Vec<RunStats> {
        vec![stats(precision, recall, calls); n]
    }

    fn cmp(base: Vec<RunStats>, arm: Vec<RunStats>) -> Comparison {
        Comparison {
            model: "m".to_owned(),
            base,
            arm,
        }
    }

    fn win() -> Comparison {
        cmp(runs(3, 0.80, 0.60, 1.0), runs(3, 0.80, 0.66, 1.0))
    }

    fn loss() -> Comparison {
        cmp(runs(3, 0.80, 0.60, 1.0), runs(3, 0.80, 0.61, 1.0))
    }

    #[test]
    fn the_thresholds_are_the_written_ones() {
        assert_eq!(MIN_RUNS, 3);
        assert!((MIN_RECALL_GAIN - 0.05).abs() < 1e-12);
        assert!((MAX_PRECISION_DROP - 0.02).abs() < 1e-12);
        assert_eq!((MODELS_REQUIRED, MODELS_TOTAL), (2, 3));
    }

    #[test]
    fn five_points_of_recall_is_enough_and_four_is_not() {
        let exact = cmp(runs(3, 0.8, 0.60, 1.0), runs(3, 0.8, 0.65, 1.0));
        let short = cmp(runs(3, 0.8, 0.60, 1.0), runs(3, 0.8, 0.64, 1.0));

        assert_eq!(beats_default_on(&exact), Some(true));
        assert_eq!(beats_default_on(&short), Some(false));
    }

    #[test]
    fn two_points_of_precision_may_go_and_three_may_not() {
        let allowed = cmp(runs(3, 0.80, 0.6, 1.0), runs(3, 0.78, 0.7, 1.0));
        let too_much = cmp(runs(3, 0.80, 0.6, 1.0), runs(3, 0.77, 0.7, 1.0));

        assert_eq!(beats_default_on(&allowed), Some(true));
        assert_eq!(beats_default_on(&too_much), Some(false));
    }

    #[test]
    fn more_calls_per_batch_fails_and_fewer_or_equal_passes() {
        let more = cmp(runs(3, 0.8, 0.6, 1.0), runs(3, 0.8, 0.7, 1.5));
        let fewer = cmp(runs(3, 0.8, 0.6, 2.0), runs(3, 0.8, 0.7, 1.0));

        assert_eq!(beats_default_on(&more), Some(false));
        assert_eq!(beats_default_on(&fewer), Some(true));
    }

    #[test]
    fn fewer_than_three_runs_on_either_side_cannot_decide() {
        let few_arm = cmp(runs(3, 0.8, 0.6, 1.0), runs(2, 0.8, 0.9, 1.0));
        let few_base = cmp(runs(2, 0.8, 0.6, 1.0), runs(3, 0.8, 0.9, 1.0));

        assert_eq!(beats_default_on(&few_arm), None);
        assert_eq!(beats_default_on(&few_base), None);
    }

    #[test]
    fn runs_are_compared_by_their_mean() {
        let base = vec![
            stats(0.8, 0.50, 1.0),
            stats(0.8, 0.70, 1.0),
            stats(0.8, 0.60, 1.0),
        ];
        let arm = vec![
            stats(0.8, 0.60, 1.0),
            stats(0.8, 0.70, 1.0),
            stats(0.8, 0.71, 1.0),
        ];

        assert_eq!(beats_default_on(&cmp(base, arm)), Some(true));
    }

    #[test]
    fn two_of_three_models_is_a_win() {
        assert_eq!(beats_default(&[win(), win(), loss()]), Verdict::Beats);
        assert_eq!(beats_default(&[loss(), win(), win()]), Verdict::Beats);
        assert_eq!(beats_default(&[win(), win()]), Verdict::Beats);
    }

    #[test]
    fn one_win_of_three_is_not_a_win_and_two_losses_end_it() {
        assert_eq!(
            beats_default(&[win(), loss(), loss()]),
            Verdict::DoesNotBeat
        );
        assert_eq!(beats_default(&[loss(), loss()]), Verdict::DoesNotBeat);
    }

    #[test]
    fn too_little_evidence_is_insufficient_not_a_failure() {
        assert_eq!(beats_default(&[]), Verdict::Insufficient);
        assert_eq!(beats_default(&[win()]), Verdict::Insufficient);
        assert_eq!(beats_default(&[win(), loss()]), Verdict::Insufficient);
        let unmeasured = cmp(runs(1, 0.8, 0.6, 1.0), runs(1, 0.8, 0.9, 1.0));
        assert_eq!(
            beats_default(&[unmeasured.clone(), unmeasured.clone(), unmeasured]),
            Verdict::Insufficient
        );
    }

    #[test]
    fn the_description_states_every_threshold() {
        let d = describe();

        assert!(d.contains("5.0 points"));
        assert!(d.contains("2.0 points"));
        assert!(d.contains("at least 3 runs"));
        assert!(d.contains("2 of 3 model configurations"));
    }
}
