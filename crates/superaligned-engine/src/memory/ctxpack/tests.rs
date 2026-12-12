use super::*;

const B: Budget = Budget {
    chars: 2000,
    tokens: 500,
};

fn atomic(key: u8, title: &str, items: Vec<Item>) -> Section<u8> {
    Section {
        key,
        title: title.to_owned(),
        fill: Fill::Atomic,
        cap: None,
        reserve: false,
        items,
    }
}

fn trunc(key: u8, title: &str, cap: Option<usize>, text: &str) -> Section<u8> {
    Section {
        key,
        title: title.to_owned(),
        fill: Fill::Truncate,
        cap,
        reserve: false,
        items: vec![Item::new(text)],
    }
}

fn items(texts: &[&str]) -> Vec<Item> {
    texts.iter().map(|t| Item::new(*t)).collect()
}

#[test]
fn estimate_is_four_latin_chars_per_token_and_one_per_wide_char() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("a"), 1);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens("日本語"), 3);
    assert_eq!(estimate_tokens("\u{ff21}"), 1);
}

#[test]
fn an_atomic_item_is_never_partial() {
    let long = "z".repeat(300);
    let r = pack(
        &[atomic(0, "M", items(&[&long]))],
        Budget {
            chars: 120,
            tokens: 100,
        },
        &Heuristic,
    );
    assert!(!r.text.contains(&"z".repeat(50)));
    assert!(r.truncated);
    assert!(r.included.is_empty());
}

#[test]
fn an_oversized_item_is_skipped_and_a_later_smaller_one_fits() {
    let big = "z".repeat(500);
    let r = pack(
        &[atomic(0, "M", items(&[&big, "fits fine"]))],
        Budget {
            chars: 200,
            tokens: 100,
        },
        &Heuristic,
    );
    assert!(r.text.contains("fits fine"));
    assert!(!r.text.contains("zzz"));
    assert!(r.truncated);
    assert_eq!(r.included, [(0, 1)]);
}

#[test]
fn a_zero_budget_omits_every_section() {
    for b in [
        Budget {
            chars: 0,
            tokens: 100,
        },
        Budget {
            chars: 500,
            tokens: 0,
        },
    ] {
        let r = pack(
            &[atomic(0, "M", items(&["x"])), atomic(1, "N", Vec::new())],
            b,
            &Heuristic,
        );
        assert_eq!(r.text, "");
        assert!(r.truncated);
        assert_eq!(r.omitted, [0]);
    }
}

#[test]
fn output_stays_under_both_budgets() {
    let p = "p".repeat(5000);
    let a = "a".repeat(400);
    let b = "b".repeat(400);
    let r = pack(
        &[trunc(0, "P", None, &p), atomic(1, "M", items(&[&a, &b]))],
        Budget {
            chars: 900,
            tokens: 200,
        },
        &Heuristic,
    );
    assert!(r.text.chars().count() <= 900);
    assert!(estimate_tokens(&r.text) <= 200);
}

#[test]
fn sections_keep_the_given_order_and_empty_ones_cost_nothing() {
    let r = pack(
        &[
            atomic(0, "A", Vec::new()),
            atomic(1, "B", items(&["one"])),
            atomic(2, "C", items(&["two"])),
        ],
        B,
        &Heuristic,
    );
    assert_eq!(r.text, "## B\n\none\n\n---\n\n## C\n\ntwo");
    let only = pack(&[atomic(1, "B", items(&["one"]))], B, &Heuristic);
    assert!(!only.text.contains("---"));
    assert!(r.omitted.is_empty());
}

#[test]
fn the_reserve_keeps_one_whole_item_behind_a_fat_section() {
    let text = "the staging cluster runs on port 3000";
    let fat = "p".repeat(10000);
    let mut m = atomic(1, "Relevant memories", items(&[text]));
    m.reserve = true;
    let r = pack(
        &[trunc(0, "P", None, &fat), m],
        Budget {
            chars: 400,
            tokens: 120,
        },
        &Heuristic,
    );
    assert!(r.text.contains(text));
    assert_eq!(r.included, [(1, 0)]);
}

#[test]
fn without_a_reserve_a_fat_section_takes_the_room() {
    let text = "the staging cluster runs on port 3000";
    let fat = "p".repeat(10000);
    let r = pack(
        &[trunc(0, "P", None, &fat), atomic(1, "M", items(&[text]))],
        Budget {
            chars: 400,
            tokens: 120,
        },
        &Heuristic,
    );
    assert!(!r.text.contains(text));
    assert_eq!(r.omitted, [1]);
}

#[test]
fn groups_sort_by_key_and_charge_the_heading_on_first_use() {
    let g = |k: &str, l: &str| Group::new(k, l);
    let r = pack(
        &[atomic(
            0,
            "M",
            vec![
                Item::new("- late").grouped(g("2023-06-01", "June")),
                Item::new("- none").grouped(g("~", "Undated")),
                Item::new("- early").grouped(g("2023-05-08", "May")),
                Item::new("- late two").grouped(g("2023-06-01", "June")),
            ],
        )],
        B,
        &Heuristic,
    );
    assert_eq!(r.included, [(0, 0), (0, 1), (0, 2), (0, 3)]);
    assert!(r.text.ends_with(
        "### May\n\n- early\n\n### June\n\n- late\n\n- late two\n\n### Undated\n\n- none"
    ));

    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let one = "## M\n\n".chars().count() + 40 + 2 + "### May".chars().count() + 2;
    let r = pack(
        &[atomic(
            0,
            "M",
            vec![
                Item::new(a).grouped(g("1", "May")),
                Item::new(b).grouped(g("2", "June")),
            ],
        )],
        Budget {
            chars: one + 10,
            tokens: 1000,
        },
        &Heuristic,
    );
    assert_eq!(r.included, [(0, 0)]);
    assert!(r.truncated);
    assert!(r.text.chars().count() <= one + 10);
}

#[test]
fn truncate_cuts_with_a_marker_and_honours_the_cap() {
    let r = pack(
        &[trunc(0, "P", None, &"p".repeat(400))],
        Budget {
            chars: 200,
            tokens: 100,
        },
        &Heuristic,
    );
    assert!(r.text.contains("...(trimmed)"));
    assert!(r.truncated);

    let r = pack(
        &[trunc(0, "P", Some(1200), &"p".repeat(5000))],
        Budget {
            chars: 100_000,
            tokens: 100_000,
        },
        &Heuristic,
    );
    assert!(r.text.chars().count() < 2000);
    assert!(r.truncated);
}

#[test]
fn a_closure_can_estimate() {
    let one_per_char = |t: &str| t.chars().count();
    let r = pack(
        &[atomic(0, "M", items(&["aaaa", "bbbb"]))],
        Budget {
            chars: 1000,
            tokens: 10,
        },
        &one_per_char,
    );
    assert_eq!(r.included, [(0, 0)]);
    assert!(r.truncated);
}

#[test]
fn the_golden_shape_is_stable_and_deterministic() {
    let s = [
        trunc(0, "User profile", None, "prefers terse answers"),
        atomic(
            1,
            "Relevant memories",
            items(&["- staging runs on port 3000"]),
        ),
    ];
    let r = pack(&s, B, &Heuristic);
    assert_eq!(
        r.text,
        "## User profile\n\nprefers terse answers\n\n---\n\n## Relevant memories\n\n- staging runs on port 3000"
    );
    assert!(!r.truncated);
    assert_eq!(r, pack(&s, B, &Heuristic));
}
