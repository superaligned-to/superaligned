use memory_service::extraction::ExtractionOutput;

use super::fixture::Conversation;
use super::matcher::covers;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub extracted: usize,
    pub right: usize,
    pub tolerated: usize,
    pub gold: usize,
    pub recalled: usize,
}

impl Totals {
    pub fn add(&mut self, other: &Totals) {
        self.extracted += other.extracted;
        self.right += other.right;
        self.tolerated += other.tolerated;
        self.gold += other.gold;
        self.recalled += other.recalled;
    }

    pub fn wrong(&self) -> usize {
        self.extracted - self.right - self.tolerated
    }

    pub fn precision(&self) -> f64 {
        ratio(self.right, self.right + self.wrong())
    }

    pub fn recall(&self) -> f64 {
        ratio(self.recalled, self.gold)
    }
}

fn ratio(num: usize, den: usize) -> f64 {
    if den == 0 {
        return 1.0;
    }

    num as f64 / den as f64
}

pub fn scored_texts(out: &ExtractionOutput) -> Vec<&str> {
    let facts = out.facts.iter().map(|f| f.content.as_str());
    let corrections = out
        .corrections
        .iter()
        .map(|c| c.corrected_assertion.as_str());

    facts.chain(corrections).collect()
}

pub fn score(conv: &Conversation, texts: &[&str]) -> Totals {
    let right = texts
        .iter()
        .filter(|t| conv.gold.iter().any(|g| covers(t, g)))
        .count();

    let tolerated = texts
        .iter()
        .filter(|t| !conv.gold.iter().any(|g| covers(t, g)))
        .filter(|t| conv.allowed.iter().any(|g| covers(t, g)))
        .count();

    let recalled = conv
        .gold
        .iter()
        .filter(|g| texts.iter().any(|t| covers(t, g)))
        .count();

    Totals {
        extracted: texts.len(),
        right,
        tolerated,
        gold: conv.gold.len(),
        recalled,
    }
}

#[cfg(test)]
mod tests {
    use memory_service::buffer::{Role, Turn};

    use super::*;
    use crate::extraction_bench::fixture::Gold;

    fn gold(name: &str, terms: &[&[&str]]) -> Gold {
        Gold {
            name: name.to_owned(),
            terms: terms
                .iter()
                .map(|alts| alts.iter().map(|a| (*a).to_owned()).collect())
                .collect(),
        }
    }

    fn conv(gold: Vec<Gold>, allowed: Vec<Gold>) -> Conversation {
        Conversation {
            id: "c".to_owned(),
            at: "2026-10-05T10:00:00.000Z".to_owned(),
            turns: vec![Turn {
                role: Role::User,
                content: "x".to_owned(),
                at: "2026-10-05T10:00:00.000Z".to_owned(),
                token_id: None,
            }],
            gold,
            allowed,
        }
    }

    fn two_gold() -> Conversation {
        conv(
            vec![
                gold("a", &[&["postgres"], &["transactions"]]),
                gold("b", &[&["sqlite"]]),
            ],
            vec![gold("x", &[&["billing"]])],
        )
    }

    #[test]
    fn a_perfect_extraction_scores_one_and_one() {
        let t = score(
            &two_gold(),
            &["postgres for transactions", "sqlite locally"],
        );

        assert_eq!((t.right, t.recalled, t.gold, t.wrong()), (2, 2, 2, 0));
        assert!((t.precision() - 1.0).abs() < 1e-9);
        assert!((t.recall() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn an_unmatched_fact_costs_precision_but_not_recall() {
        let t = score(
            &two_gold(),
            &[
                "postgres for transactions",
                "sqlite locally",
                "the sky is blue",
            ],
        );

        assert_eq!(t.wrong(), 1);
        assert!((t.precision() - 2.0 / 3.0).abs() < 1e-9);
        assert!((t.recall() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn an_allowed_fact_is_neither_right_nor_wrong() {
        let t = score(
            &two_gold(),
            &["postgres for transactions", "billing runs nightly"],
        );

        assert_eq!((t.right, t.tolerated, t.wrong()), (1, 1, 0));
        assert!((t.precision() - 1.0).abs() < 1e-9);
        assert!((t.recall() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn two_facts_for_one_gold_count_right_twice_and_recall_once() {
        let t = score(&two_gold(), &["sqlite is local", "we use sqlite"]);

        assert_eq!((t.right, t.recalled), (2, 1));
    }

    #[test]
    fn a_fact_that_matches_gold_and_allowed_counts_as_right() {
        let c = conv(
            vec![gold("a", &[&["billing"]])],
            vec![gold("x", &[&["billing"]])],
        );
        let t = score(&c, &["billing"]);

        assert_eq!((t.right, t.tolerated), (1, 0));
    }

    #[test]
    fn nothing_to_remember_and_nothing_extracted_is_perfect() {
        let t = score(&conv(vec![], vec![]), &[]);

        assert!((t.precision() - 1.0).abs() < 1e-9);
        assert!((t.recall() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_fact_where_nothing_belongs_scores_zero_precision() {
        let t = score(&conv(vec![], vec![]), &["small talk"]);

        assert!((t.precision() - 0.0).abs() < 1e-9);
        assert!((t.recall() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn totals_add_up_by_counts_not_by_averaging_ratios() {
        let mut sum = Totals::default();
        sum.add(&Totals {
            extracted: 1,
            right: 1,
            tolerated: 0,
            gold: 1,
            recalled: 1,
        });
        sum.add(&Totals {
            extracted: 3,
            right: 1,
            tolerated: 0,
            gold: 3,
            recalled: 1,
        });

        assert!((sum.precision() - 0.5).abs() < 1e-9);
        assert!((sum.recall() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn corrections_are_scored_as_the_text_they_assert() {
        use memory_service::extraction::{ExtractedCorrection, ExtractionOutput};

        let out = ExtractionOutput {
            facts: vec![],
            corrections: vec![ExtractedCorrection {
                target_hint: "port".to_owned(),
                corrected_assertion: "the server runs on 8080".to_owned(),
                polarity: "update".to_owned(),
            }],
        };

        assert_eq!(scored_texts(&out), vec!["the server runs on 8080"]);
    }
}
