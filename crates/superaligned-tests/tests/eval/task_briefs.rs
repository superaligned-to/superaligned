use superaligned_engine::core::brief::is_task_brief;

const LEAKED: &str = include_str!("../../../../fixtures/briefs/leaked.txt");
const KEPT: &str = include_str!("../../../../fixtures/briefs/kept.txt");

fn lines(src: &str) -> Vec<&str> {
    src.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn every_leaked_brief_is_flagged() {
    let leaked = lines(LEAKED);
    assert!(leaked.len() >= 20, "need >= 20 leaked examples");
    let missed: Vec<&str> = leaked.into_iter().filter(|l| !is_task_brief(l)).collect();
    assert!(missed.is_empty(), "leaked briefs not flagged: {missed:#?}");
}

#[test]
fn no_kept_user_rule_is_flagged() {
    let kept = lines(KEPT);
    assert!(kept.len() >= 20, "need >= 20 kept rules");
    let flagged: Vec<&str> = kept.into_iter().filter(|l| is_task_brief(l)).collect();
    assert!(
        flagged.is_empty(),
        "user rules flagged as briefs: {flagged:#?}"
    );
}
