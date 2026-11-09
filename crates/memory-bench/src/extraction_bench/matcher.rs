use std::collections::BTreeSet;

use super::fixture::Gold;

const SUFFIXES: [&str; 3] = ["ing", "ed", "s"];
const MIN_STEM: usize = 3;

pub fn tokens_of(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| stem(&w.to_lowercase()))
        .collect()
}

pub fn covers(text: &str, gold: &Gold) -> bool {
    let have = tokens_of(text);

    gold.terms
        .iter()
        .all(|alts| alts.iter().any(|a| have.contains(&stem(&a.to_lowercase()))))
}

fn stem(word: &str) -> String {
    let stripped = strip_suffix(word);

    match stripped.strip_suffix('e') {
        Some(rest) if rest.len() >= MIN_STEM => rest.to_owned(),
        _ => stripped,
    }
}

fn strip_suffix(word: &str) -> String {
    for suffix in SUFFIXES {
        if let Some(rest) = word.strip_suffix(suffix)
            && rest.len() >= MIN_STEM
        {
            return rest.to_owned();
        }
    }

    word.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gold(terms: &[&[&str]]) -> Gold {
        Gold {
            name: "g".to_owned(),
            terms: terms
                .iter()
                .map(|alts| alts.iter().map(|a| (*a).to_owned()).collect())
                .collect(),
        }
    }

    #[test]
    fn case_and_punctuation_do_not_matter() {
        let g = gold(&[&["postgres"], &["transactions"]]);

        assert!(covers("Chose POSTGRES, for its Transactions!", &g));
    }

    #[test]
    fn inflections_meet_in_the_middle() {
        assert_eq!(tokens_of("expiring"), tokens_of("expire"));
        assert_eq!(tokens_of("minutes"), tokens_of("minute"));
        assert_eq!(tokens_of("fixes"), tokens_of("fixed"));
        assert_eq!(tokens_of("fixing"), tokens_of("fix"));
    }

    #[test]
    fn a_short_word_is_not_cut_below_three_letters() {
        assert!(tokens_of("prs").contains("prs"));
        assert!(tokens_of("pr").contains("pr"));
        assert!(tokens_of("use").contains("use"));
    }

    #[test]
    fn every_term_must_be_present_and_any_alternative_will_do() {
        let g = gold(&[&["refund", "refunds"], &["token"], &["15"]]);

        assert!(covers(
            "refunds fail when the token lives under 15 minutes",
            &g
        ));
        assert!(!covers("refunds fail when the token expires", &g));
        assert!(!covers("the token lives 15 minutes", &g));
    }

    #[test]
    fn a_hyphenated_word_counts_as_its_parts() {
        let g = gold(&[&["libsqlite3"], &["deny"]]);

        assert!(covers("cargo deny flags libsqlite3-sys", &g));
    }

    #[test]
    fn digits_match_exactly() {
        let g = gold(&[&["8080"]]);

        assert!(covers("the dev server uses port 8080", &g));
        assert!(!covers("the dev server uses port 80800", &g));
    }
}
