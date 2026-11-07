use memory_core::recall::{
    GraphRecallOptions, RecallDeps, RecallError, RecallRequest, RecallResult, SeedOutcome,
    assembly_stage, cap_of, seed_stage_width, seed_width,
};

const KNOBS: [&str; 5] = ["maxHops", "beamWidth", "minScore", "hopDecay", "maxNodes"];

#[derive(Clone, Debug, PartialEq)]
pub struct Combination {
    pub id: String,
    pub limit: i64,
    pub budget_tokens: i64,
    pub graph_options: GraphRecallOptions,
    pub mmr_lambda: f64,
}

impl Combination {
    #[must_use]
    pub fn width(&self) -> i64 {
        seed_width(cap_of(self.limit), self.budget_tokens)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CombinationResult {
    pub id: String,
    pub combination: Combination,
    pub result: RecallResult,
    pub clamped: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KnobInfluence {
    pub knob: String,
    pub influential: bool,
    pub comparisons: usize,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SweepReport {
    pub searches: usize,
    pub combinations: Vec<CombinationResult>,
    pub influence: Vec<KnobInfluence>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SweepRequest {
    pub prompt: String,
    pub namespace: String,
    pub as_of_ms: Option<f64>,
}

fn selected_ids(res: &RecallResult) -> String {
    let mut ids: Vec<&str> = res
        .included_memories
        .iter()
        .map(|mem| mem.id.as_str())
        .collect();
    ids.sort_unstable();
    ids.join("|")
}

fn slice_for(outcome: &SeedOutcome, combo: &Combination) -> SeedOutcome {
    let k = usize::try_from(combo.width()).unwrap_or(0);
    SeedOutcome {
        lexical: outcome.lexical.iter().take(k).cloned().collect(),
        vector: outcome.vector.iter().take(k).cloned().collect(),
        ..outcome.clone()
    }
}

fn knob_val(opts: &GraphRecallOptions, idx: usize) -> f64 {
    match idx {
        0 => opts.max_hops as f64,
        1 => opts.beam_width as f64,
        2 => opts.min_score,
        3 => opts.hop_decay,
        _ => opts.max_nodes as f64,
    }
}

fn influence_of(results: &[CombinationResult]) -> Vec<KnobInfluence> {
    KNOBS
        .iter()
        .enumerate()
        .map(|(knob_idx, knob)| {
            let mut comparisons = 0;
            let mut changed = 0;
            for (i, a) in results.iter().enumerate() {
                for b in &results[i + 1..] {
                    if a.combination.limit != b.combination.limit
                        || a.combination.budget_tokens != b.combination.budget_tokens
                        || a.combination.mmr_lambda != b.combination.mmr_lambda
                    {
                        continue;
                    }
                    let differing: Vec<usize> = (0..KNOBS.len())
                        .filter(|&k| {
                            knob_val(&a.combination.graph_options, k)
                                != knob_val(&b.combination.graph_options, k)
                        })
                        .collect();
                    if differing != [knob_idx] {
                        continue;
                    }
                    comparisons += 1;
                    if selected_ids(&a.result) != selected_ids(&b.result) {
                        changed += 1;
                    }
                }
            }
            let detail = if comparisons == 0 {
                "no comparable pair varied this knob alone".to_owned()
            } else if changed > 0 {
                format!("changed the selected set in {changed} of {comparisons} comparisons")
            } else {
                format!("no effect across {comparisons} comparisons")
            };
            KnobInfluence {
                knob: (*knob).to_owned(),
                influential: changed > 0,
                comparisons,
                detail,
            }
        })
        .collect()
}

pub fn run_sweep(
    deps: &mut RecallDeps<'_>,
    req: &SweepRequest,
    combinations: &[Combination],
    mut on_search: Option<&mut dyn FnMut()>,
) -> Result<SweepReport, RecallError> {
    let Some(widest) = combinations.iter().map(Combination::width).max() else {
        return Ok(SweepReport {
            searches: 0,
            combinations: Vec::new(),
            influence: Vec::new(),
        });
    };
    if let Some(hook) = on_search.as_mut() {
        hook();
    }
    let mut seed_req = RecallRequest::new(req.prompt.clone(), req.namespace.clone());
    seed_req.as_of_ms = req.as_of_ms;
    let outcome = seed_stage_width(deps, &seed_req, widest)?;

    let prev_lambda = deps.mmr_lambda;
    let prev_graph = deps.graph_options;
    let run = assemble_all(deps, req, combinations, &outcome);
    deps.mmr_lambda = prev_lambda;
    deps.graph_options = prev_graph;
    let results = run?;
    let influence = influence_of(&results);
    Ok(SweepReport {
        searches: 1,
        combinations: results,
        influence,
    })
}

pub fn seed_widest(
    deps: &mut RecallDeps<'_>,
    req: &SweepRequest,
    widest: i64,
) -> Result<SeedOutcome, RecallError> {
    let mut seed_req = RecallRequest::new(req.prompt.clone(), req.namespace.clone());
    seed_req.as_of_ms = req.as_of_ms;
    seed_stage_width(deps, &seed_req, widest)
}

pub fn assemble_one(
    deps: &mut RecallDeps<'_>,
    req: &SweepRequest,
    combo: &Combination,
    outcome: &SeedOutcome,
) -> Result<CombinationResult, RecallError> {
    let sliced = slice_for(outcome, combo);
    let wanted = usize::try_from(combo.width()).unwrap_or(0);
    deps.mmr_lambda = combo.mmr_lambda;
    deps.graph_options = Some(combo.graph_options);
    let mut asm_req = RecallRequest::new(req.prompt.clone(), req.namespace.clone());
    asm_req.as_of_ms = req.as_of_ms;
    asm_req.limit = cap_of(combo.limit);
    asm_req.budget_chars = combo.budget_tokens * 4;
    asm_req.budget_tokens = combo.budget_tokens;
    asm_req.bind = true;
    let result = assembly_stage(deps, &asm_req, &sliced)?;
    Ok(CombinationResult {
        id: combo.id.clone(),
        combination: combo.clone(),
        result,
        clamped: outcome.lexical.len() < wanted && outcome.vector.len() < wanted,
    })
}

#[must_use]
pub fn influence_report(results: &[CombinationResult]) -> Vec<KnobInfluence> {
    influence_of(results)
}

fn assemble_all(
    deps: &mut RecallDeps<'_>,
    req: &SweepRequest,
    combinations: &[Combination],
    outcome: &SeedOutcome,
) -> Result<Vec<CombinationResult>, RecallError> {
    let mut results = Vec::with_capacity(combinations.len());
    for combo in combinations {
        let sliced = slice_for(outcome, combo);
        let wanted = usize::try_from(combo.width()).unwrap_or(0);
        deps.mmr_lambda = combo.mmr_lambda;
        deps.graph_options = Some(combo.graph_options);
        let mut asm_req = RecallRequest::new(req.prompt.clone(), req.namespace.clone());
        asm_req.as_of_ms = req.as_of_ms;
        asm_req.limit = cap_of(combo.limit);
        asm_req.budget_chars = combo.budget_tokens * 4;
        asm_req.budget_tokens = combo.budget_tokens;
        asm_req.bind = true;
        let result = assembly_stage(deps, &asm_req, &sliced)?;
        results.push(CombinationResult {
            id: combo.id.clone(),
            combination: combo.clone(),
            result,
            clamped: outcome.lexical.len() < wanted && outcome.vector.len() < wanted,
        });
    }
    Ok(results)
}
